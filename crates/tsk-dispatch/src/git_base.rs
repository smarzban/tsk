//! Branch-only dispatch bases, resolved in the task repository, never the caller's checkout.
use serde::{Deserialize, Serialize};
use std::path::Path;

use crate::domain::{DomainState, TaskScope};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedBase {
    pub reference: String,
    /// Exact branch namespace, independent of later remote configuration changes.
    pub full_ref: String,
    pub commit: Option<String>,
    pub remote: Option<String>,
    pub warning: Option<String>,
}

/// The repository on this machine that a task in `scope` runs in. A desk task has none, nor has a
/// project without a checkout here.
pub fn repository_here<'a>(
    state: &'a DomainState,
    scope: &'a TaskScope,
) -> Result<&'a Path, String> {
    if *scope == TaskScope::Global {
        return Err("base requires a project task".into());
    }
    state
        .checkout_for(scope, None)
        .map(Path::new)
        .ok_or_else(|| {
            "the project is only on another machine, so its branches are not known here".into()
        })
}

/// A task base names a branch in the task's own repository. Only what is on disk counts.
pub fn validate_task_base(
    state: &DomainState,
    scope: &TaskScope,
    base: &str,
) -> Result<(), String> {
    validate_branch(repository_here(state, scope)?, base)
}

/// Refresh the remote a task base names, and nothing else. The CLI runs this before taking the
/// store's lock, because a fetch is network I/O, then validates under the lock without fetching.
/// A failed fetch is not a refusal: validation reads whatever refs are on disk.
pub fn refresh_task_base(state: &DomainState, scope: &TaskScope, base: &str) {
    if let Ok(project) = repository_here(state, scope) {
        let _ = refresh_explicit_remote(project, base);
    }
}

/// Only exact local or remote branch names are accepted, not revisions or tags.
pub fn validate_branch(project: &Path, base: &str) -> Result<(), String> {
    branch_ref(project, base).map(|_| ())
}

/// CLI validation may refresh an explicitly named remote branch. Board saves use
/// `validate_branch` instead and never perform network I/O.
pub fn validate_branch_fresh(project: &Path, base: &str) -> Result<(), String> {
    let _ = refresh_explicit_remote(project, base);
    validate_branch(project, base)
}

fn refresh_explicit_remote(project: &Path, base: &str) -> Option<(String, Result<(), String>)> {
    let refs = base_refs(project, base);
    refresh_known(project, base, &refs, &mut Remotes::new(project))
        .map(|refreshed| (refreshed.remote, refreshed.result))
}

/// What refreshing a base's remote did. `moved` is false only when the fetch window was
/// still fresh, so refs read before the call still stand; a fetch run or joined may have
/// moved them.
struct Refreshed {
    remote: String,
    result: Result<(), String>,
    moved: bool,
}

/// Refresh the remote an explicit base names, given its refs as read from disk.
fn refresh_known(
    project: &Path,
    base: &str,
    refs: &BaseRefs,
    remotes: &mut Remotes<'_>,
) -> Option<Refreshed> {
    // Exact local branches retain precedence even when their names look remote.
    if !resolvable(base) || refs.local.is_some() {
        return None;
    }
    let remote = remotes.remote_for(base)?;
    // The fetch window only covers refs already on disk: a branch named before tsk has
    // seen it (pushed seconds ago) always gets a real fetch.
    let need = if refs.remote.is_some() {
        FetchNeed::Refs
    } else {
        FetchNeed::Now
    };
    let gated = gated_fetch_remote_detail(project, &remote, need);
    Some(Refreshed {
        moved: !matches!(gated, Ok(Gated::Window)),
        result: gated.map(drop),
        remote,
    })
}

/// Whether `name` is a branch name Git accepts, by the rules of
/// `git check-ref-format --branch`: no empty, `.`-leading or `.lock`-ending component, no
/// `..` or `@{`, no control character, space, `~ ^ : ? * [ \`, no leading `-` or `/`, no
/// trailing `/` or `.`, and not `HEAD`. (`@` alone is a valid branch name: Git's rule against
/// it applies to a whole refname, not to `refs/heads/@`.)
pub fn is_valid_branch_ref(name: &str) -> bool {
    if name.is_empty()
        || name.starts_with('-')
        || name == "HEAD"
        || name.contains("..")
        || name.contains("@{")
        || name.ends_with('.')
    {
        return false;
    }
    if name
        .bytes()
        .any(|byte| byte < 0x20 || byte == 0x7f || b" ~^:?*[\\".contains(&byte))
    {
        return false;
    }
    name.split('/').all(|component| {
        !component.is_empty() && !component.starts_with('.') && !component.ends_with(".lock")
    })
}

/// A name a base may take: a valid branch name that is not a remote's `HEAD`.
fn resolvable(base: &str) -> bool {
    is_valid_branch_ref(base) && !base.ends_with("/HEAD")
}

/// One ref as `git for-each-ref` reports it. A symbolic ref reports its target's object.
#[derive(Debug, Clone, Default)]
struct RefRow {
    name: String,
    symref: String,
    kind: String,
    object: String,
    upstream: String,
    upstream_remote: String,
}

/// Read exactly the refs named, in one Git call. A ref that is missing, dangling or
/// unreadable is absent. Names must be valid refnames: for-each-ref takes patterns, and
/// rows are kept only for exact names, so a prefix or glob match never counts.
fn read_refs(project: &Path, names: &[&str]) -> Vec<RefRow> {
    const FORMAT: &str = "--format=%(refname)%09%(symref)%09%(objecttype)%09%(objectname)%09%(upstream)%09%(upstream:remotename)";
    let mut args = vec!["for-each-ref", FORMAT];
    args.extend_from_slice(names);
    let Ok(text) = git_output(project, &args) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split('\t').map(str::to_string);
            let mut field = || fields.next().unwrap_or_default();
            let row = RefRow {
                name: field(),
                symref: field(),
                kind: field(),
                object: field(),
                upstream: field(),
                upstream_remote: field(),
            };
            names.contains(&row.name.as_str()).then_some(row)
        })
        .collect()
}

/// The two refs an explicit base may name, from one read.
#[derive(Debug, Default)]
struct BaseRefs {
    local: Option<RefRow>,
    remote: Option<RefRow>,
}

fn base_refs(project: &Path, base: &str) -> BaseRefs {
    if !resolvable(base) {
        return BaseRefs::default();
    }
    let (local, remote) = (format!("refs/heads/{base}"), format!("refs/remotes/{base}"));
    let mut refs = BaseRefs::default();
    for row in read_refs(project, &[&local, &remote]) {
        if row.name == local {
            refs.local = Some(row);
        } else {
            refs.remote = Some(row);
        }
    }
    refs
}

/// The branch a base names: the local branch first, then the remote-tracking one.
fn pick(base: &str, refs: BaseRefs) -> Result<RefRow, String> {
    refs.local
        .or(refs.remote)
        .ok_or_else(|| format!("unknown base branch {base}"))
}

/// `reference`'s commit: the read row's object when it is a commit, else Git's own answer
/// (and refusal) for `<reference>^{commit}`.
fn commit_of(project: &Path, reference: &str, row: Option<&RefRow>) -> Result<String, String> {
    match row.filter(|row| row.kind == "commit" && !row.object.is_empty()) {
        Some(row) => Ok(row.object.clone()),
        None => git_output(
            project,
            &["rev-parse", "--verify", &format!("{reference}^{{commit}}")],
        ),
    }
}

/// Whether the repository has a local or worktree remote with a non-empty address (including
/// local `[include]` / `[includeIf]` files). `git remote` also lists one that only has other
/// settings, and global Git config does not belong to this repo.
pub(crate) fn has_remote(project: &Path) -> Result<bool, String> {
    let addresses = [
        "config",
        "--local",
        "--includes",
        "--null",
        "--get-regexp",
        r"^remote\..*\.(url|pushurl)$",
    ];
    let output = git_process_output(project, &addresses)?;
    match output.status.code() {
        Some(0) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let has_address = stdout.split('\0').any(|entry| {
                entry
                    .split_once('\n')
                    .is_some_and(|(_, value)| !value.trim().is_empty())
            });
            if has_address {
                return Ok(true);
            }
        }
        Some(1) => {}
        _ => return Err(String::from_utf8_lossy(&output.stderr).trim().to_string()),
    }
    // Worktree-specific config (`extensions.worktreeConfig`) is separate from `--local` and
    // `--worktree` errors on linked worktrees when the extension is off, so inspect the
    // `worktree` scope via `--show-scope`.
    let scoped = [
        "config",
        "--show-scope",
        "--includes",
        "--null",
        "--get-regexp",
        r"^remote\..*\.(url|pushurl)$",
    ];
    let output = git_process_output(project, &scoped)?;
    match output.status.code() {
        Some(0) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let mut parts = stdout.split('\0');
            while let (Some(scope), Some(entry)) = (parts.next(), parts.next()) {
                if scope == "worktree"
                    && entry
                        .split_once('\n')
                        .is_some_and(|(_, value)| !value.trim().is_empty())
                {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        Some(1) => Ok(false),
        _ => Err(String::from_utf8_lossy(&output.stderr).trim().to_string()),
    }
}

/// Whether `remote` has a non-empty fetch URL in this repository's local or worktree config
/// (including local `[include]` / `[includeIf]` files, never global or system Git config).
fn has_local_fetch_url(project: &Path, remote: &str) -> bool {
    let key = format!("remote.{remote}.url");
    let Ok(output) = git_process_output(
        project,
        &[
            "config",
            "--show-scope",
            "--includes",
            "--null",
            "--get-all",
            &key,
        ],
    ) else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut parts = stdout.split('\0');
    while let (Some(scope), Some(value)) = (parts.next(), parts.next()) {
        if matches!(scope, "local" | "worktree") && !value.trim().is_empty() {
            return true;
        }
    }
    false
}

/// The configured remotes, listed once per resolution and only when a name needs them.
struct Remotes<'a> {
    project: &'a Path,
    names: Option<Option<Vec<String>>>,
}

impl<'a> Remotes<'a> {
    fn new(project: &'a Path) -> Self {
        Self {
            project,
            names: None,
        }
    }

    fn list(&mut self) -> Option<&[String]> {
        let project = self.project;
        self.names
            .get_or_insert_with(|| {
                git_output(project, &["remote"])
                    .ok()
                    .map(|text| text.lines().map(str::to_string).collect())
            })
            .as_deref()
    }

    /// As [`remote_for_ref`]. A name without `/` belongs to no remote, so asks Git nothing.
    fn remote_for(&mut self, reference: &str) -> Option<String> {
        let short = reference.strip_prefix("refs/remotes/").unwrap_or(reference);
        if !short.contains('/') {
            return None;
        }
        self.list()?
            .iter()
            .filter(|remote| short.starts_with(&format!("{remote}/")))
            .min_by_key(|remote| remote.len())
            .cloned()
    }
}

const LOCAL_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);
pub(crate) const NETWORK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Test suites run real Git on loaded machines, where a 250ms metadata query or a 5s local
/// fetch can overrun and silently flip a ref check. Debug builds let tests stretch the two
/// default deadlines above: unit tests always, integration suites through
/// `stretch_default_deadlines_for_tests`, and the debug binary they spawn through
/// `STRETCH_DEADLINES_ENV`. Release builds compile none of it: the hooks are no-ops and the
/// deadlines are the constants. Caller-chosen deadlines (`git_process_output_timeout`) are
/// never stretched.
#[doc(hidden)]
pub const STRETCH_DEADLINES_ENV: &str = "TSK_TEST_STRETCH_GIT_DEADLINES";

#[cfg(debug_assertions)]
mod test_deadlines {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::thread::LocalKey;
    use std::time::Duration;

    const SCALE: u32 = 20;
    static STRETCHED: AtomicU32 = AtomicU32::new(if cfg!(test) { SCALE } else { 1 });
    thread_local! {
        pub(super) static EXACT_LOCAL: Cell<bool> = const { Cell::new(false) };
        pub(super) static EXACT_FETCH: Cell<bool> = const { Cell::new(false) };
        pub(super) static TEST_FETCH_DEADLINE: Cell<Option<Duration>> = const { Cell::new(None) };
    }

    pub(super) fn stretch() {
        STRETCHED.store(SCALE, Ordering::Relaxed);
    }

    pub(super) fn deadline(base: Duration, exact: &'static LocalKey<Cell<bool>>) -> Duration {
        if exact.with(Cell::get) {
            return base;
        }
        static FROM_ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let from_env =
            *FROM_ENV.get_or_init(|| std::env::var_os(super::STRETCH_DEADLINES_ENV).is_some());
        let scale = STRETCHED.load(Ordering::Relaxed);
        base * if from_env { SCALE } else { scale }
    }
}

/// Test hook: stretch the default Git deadlines for this whole process (debug builds only).
#[doc(hidden)]
pub fn stretch_default_deadlines_for_tests() {
    #[cfg(debug_assertions)]
    test_deadlines::stretch();
}

/// Test hook: a test asserting the shipped 250ms metadata deadline (or that some query does
/// not use it) keeps that value on its own thread, whatever parallel tests stretched.
#[doc(hidden)]
pub fn exact_local_deadline_on_this_thread() {
    #[cfg(debug_assertions)]
    test_deadlines::EXACT_LOCAL.with(|exact| exact.set(true));
}

/// Test hook: as `exact_local_deadline_on_this_thread`, for the shipped 5s fetch deadline.
#[doc(hidden)]
pub fn exact_fetch_deadline_on_this_thread() {
    #[cfg(debug_assertions)]
    test_deadlines::EXACT_FETCH.with(|exact| exact.set(true));
}

#[cfg(debug_assertions)]
fn local_deadline() -> std::time::Duration {
    test_deadlines::deadline(LOCAL_TIMEOUT, &test_deadlines::EXACT_LOCAL)
}

#[cfg(not(debug_assertions))]
fn local_deadline() -> std::time::Duration {
    LOCAL_TIMEOUT
}

/// Restores the calling thread's fetch deadline override on drop.
#[doc(hidden)]
pub struct FetchDeadlineGuard {
    #[cfg(debug_assertions)]
    previous: Option<std::time::Duration>,
}

impl Drop for FetchDeadlineGuard {
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        test_deadlines::TEST_FETCH_DEADLINE.with(|slot| slot.set(self.previous));
    }
}

/// Test hook: override the fetch deadline on the calling thread only (debug builds).
/// Release builds compile this to a no-op and always enforce the shipped 5s constant.
#[doc(hidden)]
pub fn fetch_deadline_guard(timeout: std::time::Duration) -> FetchDeadlineGuard {
    #[cfg(debug_assertions)]
    {
        let previous = test_deadlines::TEST_FETCH_DEADLINE.with(|slot| slot.replace(Some(timeout)));
        FetchDeadlineGuard { previous }
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = timeout;
        FetchDeadlineGuard {}
    }
}

#[cfg(debug_assertions)]
fn fetch_deadline() -> std::time::Duration {
    if let Some(timeout) = test_deadlines::TEST_FETCH_DEADLINE.with(std::cell::Cell::get) {
        return timeout;
    }
    test_deadlines::deadline(NETWORK_TIMEOUT, &test_deadlines::EXACT_FETCH)
}

#[cfg(not(debug_assertions))]
fn fetch_deadline() -> std::time::Duration {
    NETWORK_TIMEOUT
}

fn run_git(
    project: &Path,
    args: &[&str],
    timeout: std::time::Duration,
    capture: bool,
) -> Result<std::process::Output, String> {
    run_git_env(project, args, &[], timeout, capture, None)
}

fn run_git_env(
    project: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    timeout: std::time::Duration,
    capture: bool,
    // Some: the Git tree outlives tsk, and the callback runs once it has started.
    outlive_tsk: Option<&mut dyn FnMut(u32)>,
) -> Result<std::process::Output, String> {
    #[cfg(test)]
    GIT_CALLS.with(|calls| calls.set(calls.get() + 1));
    let mut command = crate::process::git_command(project);
    command.args(args).envs(envs.iter().copied());
    crate::process::run(&mut command, "git", timeout, capture, outlive_tsk)
}

/// Any other program under the same bound as Git: captured output, and at `timeout` its
/// whole process tree is killed and reaped. Errors name `program`, such as `herdr timed out`.
pub fn bounded_process_output(
    mut command: std::process::Command,
    program: &str,
    timeout: std::time::Duration,
) -> Result<std::process::Output, String> {
    crate::process::output(&mut command, program, timeout)
}

/// Bounded, noninteractive local query, retaining output and nonzero status.
pub fn git_process_output(project: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    run_git(project, args, local_deadline(), true)
}

/// Captured Git work with a caller-selected finite deadline. Worktree operations
/// can use a longer deadline than metadata queries without reverting to unbounded I/O.
pub fn git_process_output_timeout(
    project: &Path,
    args: &[&str],
    timeout: std::time::Duration,
) -> Result<std::process::Output, String> {
    run_git(project, args, timeout, true)
}

/// Captured Git work that must never stop halfway because tsk exits: it still stops at
/// `timeout` while tsk waits, but if tsk exits first (a board quit outliving its bound) the
/// Git tree finishes on its own instead of dying with tsk's job handle. `started` gets Git's
/// process id once it is running. Git speaks English here whatever the locale: the caller tells its refusals
/// apart by their text.
pub fn git_process_output_outliving_tsk(
    project: &Path,
    args: &[&str],
    timeout: std::time::Duration,
    started: &mut dyn FnMut(u32),
) -> Result<std::process::Output, String> {
    run_git_env(
        project,
        args,
        &[("LC_ALL", "C")],
        timeout,
        true,
        Some(started),
    )
}

/// Bounded, noninteractive local query with deadlock-free output capture.
pub fn git_output(project: &Path, args: &[&str]) -> Result<String, String> {
    let output = git_process_output(project, args)?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    String::from_utf8(output.stdout)
        .map(|text| text.trim().to_string())
        .map_err(|error| format!("git returned invalid text: {error}"))
}

/// Bounded local status query, retaining nonzero status for ancestry/ref checks.
pub fn git_status(project: &Path, args: &[&str]) -> Result<std::process::ExitStatus, String> {
    run_git(project, args, local_deadline(), false).map(|output| output.status)
}

fn branch_ref(project: &Path, base: &str) -> Result<String, String> {
    pick(base, base_refs(project, base)).map(|row| row.name)
}

/// Local metadata only, safe to call from a background footer cache without a fetch.
pub fn default_branch_name(project: &Path) -> Option<String> {
    if let Some(name) = default_row(project)
        .map(|row| row.symref)
        .ok_or(())
        .or_else(|()| default_ref(project))
        .ok()
        .and_then(|reference| {
            reference
                .strip_prefix("refs/remotes/origin/")
                .map(str::to_string)
        })
    {
        return Some(name);
    }
    local_head_default(project)
        .and_then(|(reference, _)| reference.strip_prefix("refs/heads/").map(str::to_string))
}

/// Fallback default branch for a repository with no local Git remotes: the branch `HEAD`
/// names (`refs/heads/<branch>`), only when it already points at a commit. Detached or unborn
/// `HEAD`, or any repository with a local remote, returns `None` so callers keep the standard
/// refusal.
fn local_head_default(project: &Path) -> Option<(String, String)> {
    if !matches!(has_remote(project), Ok(false)) {
        return None;
    }
    let output = git_process_output(project, &["symbolic-ref", "--quiet", "HEAD"]).ok()?;
    if !output.status.success() {
        return None;
    }
    // Strip only Git's trailing line ending so branch names ending in Unicode whitespace stay intact.
    let reference = String::from_utf8(output.stdout)
        .ok()?
        .trim_end_matches(['\r', '\n'])
        .to_string();
    if !reference.starts_with("refs/heads/") {
        return None;
    }
    let rows = read_refs(project, &[&reference]);
    let row = rows
        .into_iter()
        .find(|row| row.kind == "commit" && !row.object.is_empty())?;
    Some((reference, row.object))
}

/// `refs/remotes/origin/HEAD` and the commit its target names, from one read. `None` when
/// it is missing, dangling or not symbolic: [`default_ref`] then gives the exact refusal.
fn default_row(project: &Path) -> Option<RefRow> {
    const HEAD: &str = "refs/remotes/origin/HEAD";
    read_refs(project, &[HEAD])
        .into_iter()
        .find(|row| !row.symref.is_empty())
}

fn default_ref(project: &Path) -> Result<String, String> {
    git_output(
        project,
        &["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"],
    )
    .map_err(|_| {
        "repo has no origin default branch; set origin/HEAD or choose an explicit base".into()
    })
}

/// The network path is bounded and cannot prompt in an unattended dispatch or picker.
fn bounded_git(project: &Path, args: &[&str]) -> Result<(), String> {
    bounded_git_env(project, args, &[])
}

fn bounded_git_env(project: &Path, args: &[&str], envs: &[(&str, &str)]) -> Result<(), String> {
    let output =
        run_git_env(project, args, envs, fetch_deadline(), false, None).map_err(|reason| {
            if reason == "git timed out" {
                "fetch timed out".into()
            } else {
                reason
            }
        })?;
    if output.status.success() {
        Ok(())
    } else {
        Err("fetch failed (offline or unavailable remote)".into())
    }
}

/// A remote tsk fetched successfully this recently is not fetched again: dispatch, the
/// branch picker and cleanup share one window, so back-to-back surfaces pay one round trip.
pub const FETCH_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

/// Picker row while a background fetch fails: the list stays on the cached refs.
pub const OFFLINE_BRANCHES: &str = "offline, showing cached branches";

const FETCH_STAMPS_FILE: &str = "fetch-stamps.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchOutcome {
    Fetched,
    /// The branches were fetched but `refs/remotes/<remote>/HEAD` could not be refreshed
    /// (only the pre-2.48 `remote set-head` fallback can fail separately).
    FetchedStaleHead,
    /// Inside the fetch window, or joined a fetch that finished while this caller waited.
    Reused,
}

/// What a caller needs fresh before it may skip the network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FetchNeed {
    /// Remote-tracking branches inside the window.
    Refs,
    /// Branches and the remote default (`<remote>/HEAD`): default-base resolution.
    RefsAndHead,
    /// Fetch now; only joining a fetch already running counts.
    Now,
}

#[derive(Debug, Default)]
struct FetchSlot {
    last_success: Option<std::time::SystemTime>,
    /// Last success that also refreshed the remote default.
    last_head: Option<std::time::SystemTime>,
    /// Ok(true) when that attempt refreshed the remote default too.
    last_attempt: Option<(std::time::Instant, Result<bool, String>)>,
}

type FetchKey = (std::path::PathBuf, String);

/// One slot per repository and remote. Holding the slot's lock for the whole fetch is what
/// serialises callers: a second surface waits for the running fetch and takes its result.
static FETCHES: std::sync::LazyLock<
    std::sync::Mutex<
        std::collections::HashMap<FetchKey, std::sync::Arc<std::sync::Mutex<FetchSlot>>>,
    >,
> = std::sync::LazyLock::new(Default::default);

/// State dir for the cross-process stamp file. Only the binary's entry points set it, so
/// in-process tests never write beside a real store.
static FETCH_STAMP_DIR: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);

/// Share the fetch window with later `tsk` processes through `fetch-stamps.json` in `dir`.
pub fn remember_fetches_in(dir: &Path) {
    if let Ok(mut slot) = FETCH_STAMP_DIR.lock() {
        *slot = Some(dir.to_path_buf());
    }
}

fn fetch_key(project: &Path, remote: &str) -> FetchKey {
    (
        project
            .canonicalize()
            .unwrap_or_else(|_| project.to_path_buf()),
        remote.to_string(),
    )
}

fn fetch_slot(key: &FetchKey) -> std::sync::Arc<std::sync::Mutex<FetchSlot>> {
    let mut slots = FETCHES.lock().unwrap_or_else(|poison| poison.into_inner());
    std::sync::Arc::clone(slots.entry(key.clone()).or_default())
}

fn within_window(stamp: std::time::SystemTime, now: std::time::SystemTime) -> bool {
    // A stamp from the future (clock moved back) is not trusted.
    now.duration_since(stamp)
        .is_ok_and(|age| age < FETCH_WINDOW)
}

fn stamp_name((project, remote): &FetchKey) -> String {
    format!("{}\n{remote}", project.display())
}

/// The remote default's own stamp: written only when that fetch refreshed `<remote>/HEAD`.
fn head_stamp_name(key: &FetchKey) -> String {
    format!("{}\nHEAD", stamp_name(key))
}

fn read_stamps(dir: &Path) -> std::collections::BTreeMap<String, u64> {
    std::fs::read_to_string(dir.join(FETCH_STAMPS_FILE))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn unix_secs(time: std::time::SystemTime) -> u64 {
    time.duration_since(std::time::UNIX_EPOCH)
        .map(|age| age.as_secs())
        .unwrap_or(0)
}

fn stamp_fresh(dir: &Path, name: &str, now: std::time::SystemTime) -> bool {
    read_stamps(dir).get(name).is_some_and(|secs| {
        within_window(
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(*secs),
            now,
        )
    })
}

/// Best effort: a lost stamp only costs the next process one fetch.
fn write_stamp(dir: &Path, names: &[String], now: std::time::SystemTime) {
    let mut stamps = read_stamps(dir);
    stamps.retain(|_, secs| {
        within_window(
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(*secs),
            now,
        )
    });
    for name in names {
        stamps.insert(name.clone(), unix_secs(now));
    }
    let Ok(text) = serde_json::to_string(&stamps) else {
        return;
    };
    if crate::fsperm::ensure_private_dir(dir).is_err() {
        return;
    }
    let tmp = dir.join(format!(".{FETCH_STAMPS_FILE}.{}", uuid::Uuid::new_v4()));
    let written = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut file = crate::fsperm::create_private_file(&tmp)?;
        file.write_all(text.as_bytes())?;
        drop(file);
        crate::fsperm::replace_file(&tmp, &dir.join(FETCH_STAMPS_FILE))
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// How a gated fetch was served. `head`: the remote default was refreshed too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Gated {
    Fetched {
        head: bool,
    },
    /// Took the result of a fetch that finished while this caller waited.
    Joined,
    /// Inside the window: no fetch ran, refs on disk are as they were.
    Window,
}

impl Gated {
    fn outcome(self) -> FetchOutcome {
        match self {
            Self::Fetched { head: true } => FetchOutcome::Fetched,
            Self::Fetched { head: false } => FetchOutcome::FetchedStaleHead,
            Self::Joined | Self::Window => FetchOutcome::Reused,
        }
    }
}

/// The fetch window's decision, with the network call and clock injected for tests.
#[cfg(test)]
fn gated_fetch(
    key: &FetchKey,
    stamps: Option<&Path>,
    now: impl Fn() -> std::time::SystemTime,
    need: FetchNeed,
    fetch: impl FnOnce() -> Result<bool, String>,
) -> Result<FetchOutcome, String> {
    gated_fetch_detail(key, stamps, now, need, fetch).map(Gated::outcome)
}

fn gated_fetch_detail(
    key: &FetchKey,
    stamps: Option<&Path>,
    now: impl Fn() -> std::time::SystemTime,
    need: FetchNeed,
    fetch: impl FnOnce() -> Result<bool, String>,
) -> Result<Gated, String> {
    let arrived = std::time::Instant::now();
    let slot = fetch_slot(key);
    let mut slot = slot.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some((finished, result)) = &slot.last_attempt {
        if *finished >= arrived {
            match result {
                Err(reason) => return Err(reason.clone()),
                // A joined fetch that left the default stale does not serve a caller that
                // needs the default: it fetches again below.
                Ok(head) if *head || need != FetchNeed::RefsAndHead => return Ok(Gated::Joined),
                Ok(_) => {}
            }
        }
    }
    let fresh = match need {
        FetchNeed::Now => false,
        FetchNeed::Refs => {
            slot.last_success
                .is_some_and(|stamp| within_window(stamp, now()))
                || stamps.is_some_and(|dir| stamp_fresh(dir, &stamp_name(key), now()))
        }
        FetchNeed::RefsAndHead => {
            slot.last_head
                .is_some_and(|stamp| within_window(stamp, now()))
                || stamps.is_some_and(|dir| stamp_fresh(dir, &head_stamp_name(key), now()))
        }
    };
    if fresh {
        return Ok(Gated::Window);
    }
    let result = fetch();
    if let Ok(head) = result {
        let stamp = now();
        slot.last_success = Some(stamp);
        let mut names = vec![stamp_name(key)];
        if head {
            slot.last_head = Some(stamp);
            names.push(head_stamp_name(key));
        }
        if let Some(dir) = stamps {
            write_stamp(dir, &names, stamp);
        }
    }
    slot.last_attempt = Some((std::time::Instant::now(), result.clone()));
    result.map(|head| Gated::Fetched { head })
}

/// Whether `remote` needs no fetch now: it was fetched inside the window, or the repository
/// has no such remote to fetch. A fetch still running counts as not fresh.
pub fn fetch_is_fresh(project: &Path, remote: &str) -> bool {
    if !git_output(project, &["remote"])
        .is_ok_and(|remotes| remotes.lines().any(|name| name == remote))
    {
        return true;
    }
    let key = fetch_key(project, remote);
    let now = std::time::SystemTime::now();
    let slot = fetch_slot(&key);
    let Ok(slot) = slot.try_lock() else {
        return false;
    };
    slot.last_success
        .is_some_and(|stamp| within_window(stamp, now))
        || stamp_dir().is_some_and(|dir| stamp_fresh(&dir, &stamp_name(&key), now))
}

fn stamp_dir() -> Option<std::path::PathBuf> {
    FETCH_STAMP_DIR.lock().ok().and_then(|dir| dir.clone())
}

pub fn fetch_remote(project: &Path, remote: &str) -> Result<(), String> {
    fetch_remote_outcome(project, remote).map(|_| ())
}

/// Bounded fetch behind the shared fetch window. Failures are never remembered: the next
/// caller tries the network again, unless it was already waiting on that failed attempt.
pub fn fetch_remote_outcome(project: &Path, remote: &str) -> Result<FetchOutcome, String> {
    gated_fetch_remote(project, remote, FetchNeed::Refs)
}

/// Default-base resolution: the window counts only when its fetch also refreshed
/// `<remote>/HEAD`. Skips `git fetch` when `remote` has no local fetch URL so a remote-less
/// repository never spawns a fetch, fetches a local `./origin` directory, or fetches an
/// unrelated global `origin` entry.
fn fetch_remote_with_head(project: &Path, remote: &str) -> Result<FetchOutcome, String> {
    if remote.is_empty() || remote.starts_with('-') || remote == "." {
        return Err("invalid remote".into());
    }
    let key = fetch_key(project, remote);
    gated_fetch_detail(
        &key,
        stamp_dir().as_deref(),
        std::time::SystemTime::now,
        FetchNeed::RefsAndHead,
        || {
            if !has_local_fetch_url(project, remote) {
                return Err(format!("no remote named {remote}"));
            }
            fetch_with_remote_head(project, remote)
        },
    )
    .map(Gated::outcome)
}

fn gated_fetch_remote(
    project: &Path,
    remote: &str,
    need: FetchNeed,
) -> Result<FetchOutcome, String> {
    gated_fetch_remote_detail(project, remote, need).map(Gated::outcome)
}

fn gated_fetch_remote_detail(
    project: &Path,
    remote: &str,
    need: FetchNeed,
) -> Result<Gated, String> {
    if remote.is_empty() || remote.starts_with('-') || remote == "." {
        return Err("invalid remote".into());
    }
    let key = fetch_key(project, remote);
    gated_fetch_detail(
        &key,
        stamp_dir().as_deref(),
        std::time::SystemTime::now,
        need,
        || fetch_with_remote_head(project, remote),
    )
}

/// One fetch that also refreshes `refs/remotes/<remote>/HEAD`, so a fetch that fills the
/// window normally leaves the remote default as fresh as the branches. Returns whether the
/// default was refreshed: only then may default-base resolution reuse the window.
///
/// The setting goes through Git's environment config so the argv stays a plain `fetch`.
fn fetch_with_remote_head(project: &Path, remote: &str) -> Result<bool, String> {
    let fetch = [
        "fetch",
        "--quiet",
        "--no-tags",
        "--no-recurse-submodules",
        remote,
    ];
    let inherited = std::env::var_os("GIT_CONFIG_COUNT");
    let follow = follows_remote_head(project)
        .then(|| follow_head_env(inherited.as_deref(), remote))
        .flatten();
    if let Some(envs) = follow {
        let envs: Vec<(&str, &str)> = envs
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        bounded_git_env(project, &fetch, &envs)?;
        return Ok(true);
    }
    // Git before 2.48 (or a malformed inherited count we will not rewrite): ask the remote
    // separately. Its failure keeps the cached default and is reported, never certified.
    bounded_git(project, &fetch)?;
    Ok(bounded_git(project, &["remote", "set-head", remote, "--auto"]).is_ok())
}

/// `remote.<remote>.followRemoteHEAD=always` appended after any `GIT_CONFIG_*` entries the
/// caller's environment already carries (an absent or empty count is zero). A malformed
/// count is left alone: rewriting it would change how Git reads the caller's own entries
/// (Git itself rejects it), so the caller falls back to `remote set-head`.
fn follow_head_env(
    inherited: Option<&std::ffi::OsStr>,
    remote: &str,
) -> Option<[(String, String); 3]> {
    let index = match inherited.map(|count| count.to_str()) {
        None => 0,
        Some(Some("")) => 0,
        Some(Some(count)) => count.parse::<usize>().ok()?,
        Some(None) => return None,
    };
    Some([
        ("GIT_CONFIG_COUNT".into(), (index + 1).to_string()),
        (
            format!("GIT_CONFIG_KEY_{index}"),
            format!("remote.{remote}.followRemoteHEAD"),
        ),
        (format!("GIT_CONFIG_VALUE_{index}"), "always".into()),
    ])
}

#[cfg(test)]
thread_local! {
    /// Git processes this thread started, for tests that pin how many a resolution costs.
    static GIT_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// Tests force either remote-HEAD path regardless of the installed Git.
    static FOLLOWS_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn follows_remote_head(project: &Path) -> bool {
    #[cfg(test)]
    if let Some(forced) = FOLLOWS_OVERRIDE.with(std::cell::Cell::get) {
        return forced;
    }
    git_follows_remote_head(project)
}

fn parse_follows_remote_head(text: &str) -> bool {
    text.trim()
        .strip_prefix("git version ")
        .and_then(|version| {
            let mut parts = version.split('.');
            let major: u32 = parts.next()?.parse().ok()?;
            let minor: u32 = parts.next()?.parse().ok()?;
            Some((major, minor) >= (2, 48))
        })
        .unwrap_or(false)
}

fn git_follows_remote_head(project: &Path) -> bool {
    static FOLLOWS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FOLLOWS.get_or_init(|| {
        git_output(project, &["--version"])
            .ok()
            .is_some_and(|text| parse_follows_remote_head(&text))
    })
}

/// Test hook: whether the installed Git supports `remote.<r>.followRemoteHEAD=always` (>= 2.48).
#[doc(hidden)]
pub fn git_follows_remote_head_for_tests(project: &Path) -> bool {
    git_follows_remote_head(project)
}

/// Refresh picker branches, retaining an explicit cached-ref fallback warning.
pub fn list_branches_with_warning(project: &Path) -> Result<(Vec<String>, Option<String>), String> {
    let warning = fetch_remote(project, "origin")
        .err()
        .map(|_| OFFLINE_BRANCHES.to_string());
    list_cached_branches(project).map(|branches| (branches, warning))
}

/// Local and `origin/*` branches from the refs already on disk. Never touches the network.
pub fn list_cached_branches(project: &Path) -> Result<Vec<String>, String> {
    let text = git_output(
        project,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/heads",
            "refs/remotes/origin",
        ],
    )?;
    let mut branches = std::collections::BTreeSet::new();
    for reference in text.lines() {
        let name = reference
            .strip_prefix("refs/heads/")
            .or_else(|| reference.strip_prefix("refs/remotes/"));
        if let Some(name) = name.filter(|name| !name.ends_with("/HEAD")) {
            branches.insert(name.to_string());
        }
    }
    Ok(branches.into_iter().collect())
}

/// The configured remote a remote-tracking name belongs to, shortest prefix first.
pub fn remote_for_ref(project: &Path, reference: &str) -> Option<String> {
    let short = reference.strip_prefix("refs/remotes/").unwrap_or(reference);
    git_output(project, &["remote"])
        .ok()?
        .lines()
        .filter(|remote| short.starts_with(&format!("{remote}/")))
        .min_by_key(|remote| remote.len())
        .map(str::to_string)
}

pub fn resolve(project: &Path, explicit: Option<&str>) -> Result<ResolvedBase, String> {
    resolve_with(project, explicit, true)
}

/// [`resolve`] from the refs already fetched: the same names, no network.
pub fn resolve_cached(project: &Path, explicit: Option<&str>) -> Result<ResolvedBase, String> {
    resolve_with(project, explicit, false)
}

fn resolve_with(
    project: &Path,
    explicit: Option<&str>,
    fetch: bool,
) -> Result<ResolvedBase, String> {
    let mut warning = None;
    let mut remotes = Remotes::new(project);
    let selected_remote;
    // The commit is taken from the same read as the ref whenever no fetch ran after it.
    let (reference, commit) = if let Some(base) = explicit {
        let mut refs = base_refs(project, base);
        let refreshed = fetch
            .then(|| refresh_known(project, base, &refs, &mut remotes))
            .flatten();
        if let Some(refreshed) = &refreshed {
            if let Err(reason) = &refreshed.result {
                warning = Some(format!("{reason}; using cached {} ref", refreshed.remote));
            }
            if refreshed.moved {
                refs = base_refs(project, base);
            }
        }
        let row = pick(base, refs)?;
        let (upstream, remote) = if row.name.starts_with("refs/heads/") {
            let remote =
                Some(row.upstream_remote.clone()).filter(|value| !value.is_empty() && value != ".");
            match Some(row.upstream.clone())
                .filter(|reference| reference.starts_with("refs/remotes/"))
            {
                Some(upstream) if remote.is_some() => (Some(upstream), remote),
                _ => (None, None),
            }
        } else {
            (None, remotes.remote_for(&row.name))
        };
        selected_remote = remote;
        let mut moved = false;
        if let Some(remote) = selected_remote.as_deref().filter(|_| fetch) {
            if refreshed
                .as_ref()
                .is_none_or(|refreshed| refreshed.remote != remote)
            {
                match gated_fetch_remote_detail(project, remote, FetchNeed::Refs) {
                    Ok(gated) => moved = gated != Gated::Window,
                    Err(reason) => {
                        moved = true;
                        warning = Some(format!("{reason}; using cached {remote} ref"));
                    }
                }
            }
        }
        match upstream {
            Some(upstream) => {
                let read = read_refs(project, &[&upstream]);
                let commit = commit_of(project, &upstream, read.first())?;
                (upstream, commit)
            }
            None if moved => {
                let read = read_refs(project, &[&row.name]);
                let commit = commit_of(project, &row.name, read.first())?;
                (row.name, commit)
            }
            None => {
                let commit = commit_of(project, &row.name, Some(&row))?;
                (row.name, commit)
            }
        }
    } else {
        // Refresh origin/HEAD with the branches: an existing local symbolic ref can be stale
        // after the hosting service changes its default. The window is reused only when its
        // fetch refreshed the default too.
        match fetch.then(|| fetch_remote_with_head(project, "origin")) {
            None | Some(Ok(FetchOutcome::Fetched | FetchOutcome::Reused)) => {}
            Some(Err(reason)) => {
                warning = Some(format!("{reason}; using cached origin default ref"));
            }
            Some(Ok(FetchOutcome::FetchedStaleHead)) => {
                warning = Some("could not refresh origin/HEAD; using cached default ref".into());
            }
        }
        match default_row(project) {
            Some(row) => {
                selected_remote = Some("origin".into());
                let commit = commit_of(project, &row.symref, Some(&row))?;
                (row.symref, commit)
            }
            None => match default_ref(project) {
                Ok(reference) => {
                    selected_remote = Some("origin".into());
                    let commit = commit_of(project, &reference, None)?;
                    (reference, commit)
                }
                Err(refusal) => match local_head_default(project) {
                    Some((reference, commit)) => {
                        selected_remote = None;
                        warning = None;
                        (reference, commit)
                    }
                    None => return Err(refusal),
                },
            },
        }
    };
    let mut short = reference
        .strip_prefix("refs/heads/")
        .or_else(|| reference.strip_prefix("refs/remotes/"))
        .unwrap_or(&reference)
        .to_string();
    // Preserve an exact local namespace when its name could be mistaken for a remote
    // ref during cleanup (a local branch named origin/main is legal).
    if reference.starts_with("refs/heads/") && remotes.remote_for(&short).is_some() {
        short = reference.clone();
    }
    Ok(ResolvedBase {
        reference: short,
        full_ref: reference,
        commit: Some(commit),
        remote: selected_remote,
        warning,
    })
}

/// Template value: the short branch name, using the actual resolved remote.
pub fn short_name_for_remote(reference: &str, remote: Option<&str>) -> String {
    if let Some(local) = reference.strip_prefix("refs/heads/") {
        return local.to_string();
    }
    let reference = reference.strip_prefix("refs/remotes/").unwrap_or(reference);
    remote
        .and_then(|remote| reference.strip_prefix(&format!("{remote}/")))
        .unwrap_or(reference)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The child half of [`sleeper_exits_with_tsk`]:
    /// a test process that runs one long Git and is killed while it waits.
    #[cfg(windows)]
    #[test]
    #[ignore = "helper process, run by its parent test"]
    fn outliving_git_helper() {
        let (Some(dir), Some(alias)) = (
            std::env::var_os("TSK_OUTLIVE_DIR"),
            std::env::var("TSK_OUTLIVE_ALIAS").ok(),
        ) else {
            return;
        };
        let outlive = std::env::var("TSK_OUTLIVE").as_deref() == Ok("1");
        let mut started = |_: u32| {};
        let _ = run_git_env(
            Path::new(&dir),
            &["-c", &alias, "hang"],
            &[],
            std::time::Duration::from_secs(120),
            true,
            outlive.then_some(&mut started as &mut dyn FnMut(u32)),
        );
    }

    /// A Git alias whose shell starts a long-lived `sleep` grandchild and writes its Windows
    /// pid to `pid_file`. Git for Windows' shell starts a native `sleep` in milliseconds;
    /// PowerShell's start-up can stall past any deadline on a loaded runner. The pid is
    /// recorded only once the background child has exec'd `sleep`; before that it is a
    /// short-lived fork stub, so a child that never shows as `sleep` publishes nothing.
    #[cfg(windows)]
    fn sleeper_alias(pid_file: &Path) -> String {
        let pid_path = pid_file.to_string_lossy().replace('\\', "/");
        format!(
            "alias.hang=!sleep 120 & p=$!; i=0; \
             until grep -q sleep /proc/$p/exename 2>/dev/null || [ $i -ge 400 ]; \
             do i=$((i+1)); sleep 0.05; done; \
             grep -q sleep /proc/$p/exename 2>/dev/null || {{ kill $p; exit 3; }}; \
             cat /proc/$p/winpid > \"{pid_path}.tmp\" && mv \"{pid_path}.tmp\" \"{pid_path}\"; \
             wait"
        )
    }

    /// A board quit that outlives its bound ends tsk while a Windows worktree removal runs: the
    /// removal's Git must finish, never stop mid-delete.
    #[cfg(windows)]
    #[test]
    fn a_git_meant_to_outlive_tsk_survives_tsk_exiting() {
        // Long enough: Windows ends a job's processes as tsk's handles close, which is before
        // tsk itself reads as exited.
        assert!(!sleeper_exits_with_tsk(true, 2_000));
    }

    #[cfg(windows)]
    #[test]
    fn a_git_not_meant_to_outlive_tsk_dies_with_it() {
        assert!(sleeper_exits_with_tsk(false, 5_000));
    }

    /// Whether the grandchild of a running Git exits within `wait_ms` of tsk being killed.
    #[cfg(windows)]
    fn sleeper_exits_with_tsk(outlive: bool, wait_ms: u32) -> bool {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{
            OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
            PROCESS_TERMINATE,
        };
        let dir = std::env::temp_dir().join(format!(
            "tsk-git-outlive-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let pid_file = dir.join("pid.txt");
        let alias = sleeper_alias(&pid_file);
        let mut helper = std::process::Command::new(std::env::current_exe().expect("exe"))
            .args([
                "--exact",
                "git_base::tests::outliving_git_helper",
                "--ignored",
                "--test-threads=1",
            ])
            .env("TSK_OUTLIVE_DIR", &dir)
            .env("TSK_OUTLIVE_ALIAS", &alias)
            .env("TSK_OUTLIVE", if outlive { "1" } else { "0" })
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("helper");
        let started = std::time::Instant::now();
        let pid: u32 = loop {
            if let Some(pid) = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                break pid;
            }
            assert!(
                started.elapsed() < std::time::Duration::from_secs(60),
                "no grandchild"
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        };
        // Opened while tsk still runs, so the pid must name the live sleeper: a wrong pid
        // fails here instead of reading as "exited" below. The handle also pins the pid.
        // SAFETY: plain Win32 calls; the handle is closed once below.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, 0, pid) };
        assert!(
            !handle.is_null(),
            "recorded pid {pid} is not a running process"
        );
        // SAFETY: a zero-timeout wait on the handle opened above.
        let alive = unsafe { WaitForSingleObject(handle, 0) } == WAIT_TIMEOUT;
        // tsk exits mid-Git, as when a board quit outlives its bound.
        helper.kill().expect("kill helper");
        helper.wait().expect("reap helper");
        // SAFETY: as above; the handle is closed exactly once here.
        let exited = unsafe {
            let exited = WaitForSingleObject(handle, wait_ms) == WAIT_OBJECT_0;
            TerminateProcess(handle, 1);
            CloseHandle(handle);
            exited
        };
        assert!(alive, "recorded pid {pid} exited before tsk did");
        let _ = std::fs::remove_dir_all(dir);
        exited
    }

    /// A timed-out Git takes its whole process tree down, as the Unix process group does:
    /// here an alias whose shell starts a long-lived `sleep` grandchild.
    #[cfg(windows)]
    #[test]
    fn a_timed_out_git_kills_its_grandchildren_on_windows() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{
            OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
        };
        let dir = std::env::temp_dir().join(format!(
            "tsk-git-tree-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let pid_file = dir.join("pid.txt");
        let alias = sleeper_alias(&pid_file);
        // The bound for a sleeper slow to start. Once it is known to run, the test makes the
        // deadline fall.
        let deadline = std::time::Duration::from_secs(30);
        let expired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let git = {
            let (dir, expired) = (dir.clone(), Arc::clone(&expired));
            std::thread::spawn(move || {
                crate::process::expire_deadlines_on_this_thread_when(expired);
                git_process_output_timeout(&dir, &["-c", &alias, "hang"], deadline).map(|_| ())
            })
        };
        let started = std::time::Instant::now();
        let pid: u32 = loop {
            if let Some(pid) = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                break pid;
            }
            assert!(started.elapsed() < deadline, "the sleeper never started");
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        // SAFETY: plain Win32 calls; the handle is held across the deadline, so the pid cannot
        // be reused, and closed once below.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        assert!(
            !handle.is_null(),
            "recorded pid {pid} is not a running process"
        );
        // Negative control: before the deadline the recorded process is the live, long-lived
        // sleeper, so a wrong (already exited) pid fails here instead of passing vacuously.
        // SAFETY: a zero-timeout wait on the handle opened above.
        assert_eq!(
            unsafe { WaitForSingleObject(handle, 0) },
            WAIT_TIMEOUT,
            "recorded pid {pid} exited before the deadline"
        );
        expired.store(true, Ordering::SeqCst);
        assert_eq!(
            git.join().expect("git thread"),
            Err("git timed out".to_string())
        );
        // SAFETY: as above.
        let exited = unsafe {
            let waited = WaitForSingleObject(handle, 5_000);
            CloseHandle(handle);
            waited == WAIT_OBJECT_0
        };
        assert!(exited, "grandchild {pid} outlived the timed-out git");
        let _ = std::fs::remove_dir_all(dir);
    }
    use crate::git_fixture::{Fixture, FixtureGit};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, OnceLock};
    use std::time::{Duration, SystemTime};

    fn key(name: &str) -> FetchKey {
        (
            std::path::PathBuf::from(format!("/fetch-window/{name}/{}", uuid::Uuid::new_v4())),
            "origin".into(),
        )
    }

    #[test]
    fn fetch_window_skips_a_second_fetch_inside_sixty_seconds_and_fetches_after() {
        let key = key("window");
        let start = SystemTime::now();
        let count = AtomicUsize::new(0);
        let fetch = || {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        };
        assert_eq!(
            gated_fetch(&key, None, || start, FetchNeed::Refs, fetch),
            Ok(FetchOutcome::Fetched)
        );
        let later = start + Duration::from_secs(59);
        assert_eq!(
            gated_fetch(&key, None, || later, FetchNeed::Refs, fetch),
            Ok(FetchOutcome::Reused)
        );
        assert_eq!(count.load(Ordering::SeqCst), 1);
        let expired = start + FETCH_WINDOW;
        assert_eq!(
            gated_fetch(&key, None, || expired, FetchNeed::Refs, fetch),
            Ok(FetchOutcome::Fetched)
        );
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_ref_missing_from_disk_fetches_inside_the_window() {
        let key = key("forced");
        let now = SystemTime::now();
        let count = AtomicUsize::new(0);
        let fetch = || {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        };
        gated_fetch(&key, None, || now, FetchNeed::Refs, fetch).unwrap();
        assert_eq!(
            gated_fetch(&key, None, || now, FetchNeed::Now, fetch),
            Ok(FetchOutcome::Fetched)
        );
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn fetch_window_never_remembers_a_failure() {
        let key = key("failure");
        let now = SystemTime::now();
        let count = AtomicUsize::new(0);
        let fail = || {
            count.fetch_add(1, Ordering::SeqCst);
            Err("fetch failed".to_string())
        };
        assert!(gated_fetch(&key, None, || now, FetchNeed::Refs, fail).is_err());
        assert!(gated_fetch(&key, None, || now, FetchNeed::Refs, fail).is_err());
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_caller_arriving_during_a_fetch_waits_and_takes_its_result() {
        let key = key("join");
        let count = Arc::new(AtomicUsize::new(0));
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let first = {
            let key = key.clone();
            let count = Arc::clone(&count);
            std::thread::spawn(move || {
                gated_fetch(&key, None, SystemTime::now, FetchNeed::Refs, || {
                    count.fetch_add(1, Ordering::SeqCst);
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Err("offline".to_string())
                })
            })
        };
        started_rx.recv().unwrap();
        let second = {
            let key = key.clone();
            let count = Arc::clone(&count);
            std::thread::spawn(move || {
                gated_fetch(&key, None, SystemTime::now, FetchNeed::Refs, || {
                    count.fetch_add(1, Ordering::SeqCst);
                    Ok(true)
                })
            })
        };
        // The second caller is blocked behind the first fetch, not running its own.
        std::thread::sleep(Duration::from_millis(50));
        assert!(!second.is_finished());
        release_tx.send(()).unwrap();
        assert_eq!(first.join().unwrap(), Err("offline".into()));
        assert_eq!(second.join().unwrap(), Err("offline".into()));
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn fetch_stamps_share_the_window_across_processes() {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "tsk-fetch-stamps-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let key = key("stamps");
        let now = SystemTime::now();
        assert!(!stamp_fresh(&dir, &stamp_name(&key), now));
        write_stamp(&dir, &[stamp_name(&key)], now);
        assert!(stamp_fresh(
            &dir,
            &stamp_name(&key),
            now + Duration::from_secs(30)
        ));
        assert!(!stamp_fresh(&dir, &stamp_name(&key), now + FETCH_WINDOW));
        // A fresh in-memory slot for the same key (a new process) reuses the stamp.
        let other = key.clone();
        FETCHES.lock().unwrap().remove(&other);
        let count = AtomicUsize::new(0);
        let fetch = || {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        };
        assert_eq!(
            gated_fetch(&other, Some(&dir), || now, FetchNeed::Refs, fetch),
            Ok(FetchOutcome::Reused)
        );
        assert_eq!(count.load(Ordering::SeqCst), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fetch_that_left_the_default_stale_never_serves_default_resolution() {
        let key = key("stale-head");
        let now = SystemTime::now();
        let count = AtomicUsize::new(0);
        let refs_only = || {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(false)
        };
        assert_eq!(
            gated_fetch(&key, None, || now, FetchNeed::Refs, refs_only),
            Ok(FetchOutcome::FetchedStaleHead)
        );
        assert_eq!(
            gated_fetch(&key, None, || now, FetchNeed::Refs, refs_only),
            Ok(FetchOutcome::Reused),
            "branches are fresh"
        );
        assert_eq!(
            gated_fetch(&key, None, || now, FetchNeed::RefsAndHead, refs_only),
            Ok(FetchOutcome::FetchedStaleHead),
            "the default is not"
        );
        assert_eq!(count.load(Ordering::SeqCst), 2);
        let with_head = || {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        };
        gated_fetch(&key, None, || now, FetchNeed::RefsAndHead, with_head).unwrap();
        assert_eq!(
            gated_fetch(&key, None, || now, FetchNeed::RefsAndHead, with_head),
            Ok(FetchOutcome::Reused)
        );
        assert_eq!(count.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn a_stale_default_is_not_stamped_for_other_processes() {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "tsk-head-stamps-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let key = key("head-stamps");
        let now = SystemTime::now();
        gated_fetch(&key, Some(&dir), || now, FetchNeed::Refs, || Ok(false)).unwrap();
        FETCHES.lock().unwrap().remove(&key);
        let count = AtomicUsize::new(0);
        let fetch = || {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        };
        assert_eq!(
            gated_fetch(&key, Some(&dir), || now, FetchNeed::Refs, fetch),
            Ok(FetchOutcome::Reused)
        );
        assert_eq!(
            gated_fetch(&key, Some(&dir), || now, FetchNeed::RefsAndHead, fetch),
            Ok(FetchOutcome::Fetched)
        );
        assert_eq!(count.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn follow_head_config_appends_after_inherited_entries() {
        use std::ffi::OsStr;
        let entry = |inherited: Option<&OsStr>| follow_head_env(inherited, "origin");
        let expect = |index: usize| {
            Some([
                ("GIT_CONFIG_COUNT".to_string(), (index + 1).to_string()),
                (
                    format!("GIT_CONFIG_KEY_{index}"),
                    "remote.origin.followRemoteHEAD".to_string(),
                ),
                (format!("GIT_CONFIG_VALUE_{index}"), "always".to_string()),
            ])
        };
        assert_eq!(entry(None), expect(0));
        assert_eq!(entry(Some(OsStr::new(""))), expect(0));
        assert_eq!(entry(Some(OsStr::new("2"))), expect(2));
        // Malformed: leave the caller's environment alone and use `remote set-head`.
        assert_eq!(entry(Some(OsStr::new("two"))), None);
        assert_eq!(entry(Some(OsStr::new("-1"))), None);
    }

    struct Repos {
        root: std::path::PathBuf,
        local: std::path::PathBuf,
    }

    impl Drop for Repos {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    #[test]
    fn a_repository_has_a_remote_once_one_is_configured() {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "tsk-has-remote-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let repo = root.join("repo");
        let worktree = root.join("wt");
        let non_git = root.join("not-a-repo");
        let empty_global = root.join("empty-gitconfig");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&non_git).unwrap();
        std::fs::write(&empty_global, "").unwrap();
        let _repos = Repos {
            local: repo.clone(),
            root,
        };
        let git_iso = |dir: &Path, args: &[&str]| -> String {
            let output = crate::process::git_command(dir)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", &empty_global)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        };

        // Non-git directory returns Err (non-1 exit code).
        assert!(has_remote(&non_git).is_err(), "non-git dir must error");

        git_iso(&repo, &["init", "-q", "-b", "main"]);
        git_iso(&repo, &["config", "user.email", "test@example.com"]);
        git_iso(&repo, &["config", "user.name", "test"]);
        git_iso(&repo, &["commit", "-q", "--allow-empty", "-m", "initial"]);
        assert_eq!(has_remote(&repo), Ok(false));

        // Linked worktree reflects the repository's local remote config.
        git_iso(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "wt-branch",
                worktree.to_str().unwrap(),
            ],
        );
        assert_eq!(has_remote(&worktree), Ok(false));

        git_iso(
            &repo,
            &["remote", "add", "fork", "https://example.com/a/app.git"],
        );
        assert_eq!(has_remote(&repo), Ok(true), "any name counts");
        assert_eq!(has_remote(&worktree), Ok(true), "linked worktree sees it");

        // Empty url value must not count as a configured address.
        git_iso(&repo, &["config", "--local", "remote.fork.url", ""]);
        assert_eq!(has_remote(&repo), Ok(false), "empty url has no address");

        // A non-empty pushurl counts even when url is empty.
        git_iso(
            &repo,
            &[
                "config",
                "--local",
                "remote.fork.pushurl",
                "https://example.com/a/push.git",
            ],
        );
        assert_eq!(has_remote(&repo), Ok(true), "pushurl counts");

        // Unsetting both leaves only fetch; `git remote` still lists it, has_remote does not.
        git_iso(&repo, &["config", "--local", "--unset", "remote.fork.url"]);
        git_iso(
            &repo,
            &["config", "--local", "--unset", "remote.fork.pushurl"],
        );
        assert_eq!(git_iso(&repo, &["remote"]), "fork");
        assert_eq!(has_remote(&repo), Ok(false), "it has no address");
    }

    /// A clone whose remote default then moves to `trunk`, unseen by the clone.
    fn moved_default() -> Repos {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "tsk-head-repos-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        static BUILT: OnceLock<Fixture> = OnceLock::new();
        BUILT
            .get_or_init(|| {
                Fixture::build(|root, git| {
                    let (remote, local) = (root.join("remote"), root.join("local"));
                    std::fs::create_dir_all(&remote).unwrap();
                    git.run(&remote, &["init", "-q", "-b", "main"]);
                    git.run(&remote, &["config", "user.email", "test@example.com"]);
                    git.run(&remote, &["config", "user.name", "test"]);
                    git.run(&remote, &["commit", "-q", "--allow-empty", "-m", "initial"]);
                    git.run(
                        root,
                        &[
                            "clone",
                            "-q",
                            remote.to_str().unwrap(),
                            local.to_str().unwrap(),
                        ],
                    );
                    git.run(&remote, &["branch", "trunk"]);
                    git.run(&remote, &["symbolic-ref", "HEAD", "refs/heads/trunk"]);
                })
            })
            .write_to(&root);
        let local = root.join("local");
        Repos { root, local }
    }

    /// Route the clone's upload-pack through a wrapper that counts calls and fails every
    /// call after the first `ok_calls`.
    #[cfg(unix)]
    fn counted_upload_pack(repos: &Repos, ok_calls: usize) -> std::path::PathBuf {
        let counter = repos.root.join("upload-count");
        let wrapper = repos.root.join("upload-pack");
        crate::test_stub::write_stub(
            &wrapper,
            format!(
                "#!/bin/sh\nprintf 'x\\n' >> '{counter}'\nif [ $(wc -l < '{counter}') -gt {ok_calls} ]; then exit 1; fi\nexec git-upload-pack \"$@\"\n",
                counter = counter.display()
            ),
            0o700,
        );
        git(
            &repos.local,
            &[
                "config",
                "remote.origin.uploadpack",
                wrapper.to_str().unwrap(),
            ],
        );
        counter
    }

    #[cfg(unix)]
    fn calls(counter: &Path) -> usize {
        std::fs::read_to_string(counter)
            .map(|text| text.lines().count())
            .unwrap_or(0)
    }

    fn origin_head(repos: &Repos) -> String {
        git(&repos.local, &["symbolic-ref", "refs/remotes/origin/HEAD"])
    }

    #[test]
    fn the_legacy_path_refreshes_the_remote_default_with_set_head() {
        FOLLOWS_OVERRIDE.with(|forced| forced.set(Some(false)));
        let repos = moved_default();
        fetch_remote(&repos.local, "origin").unwrap();
        FOLLOWS_OVERRIDE.with(|forced| forced.set(None));
        assert_eq!(origin_head(&repos), "refs/remotes/origin/trunk");
        let base = resolve(&repos.local, None).unwrap();
        assert_eq!(base.reference, "origin/trunk");
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_legacy_set_head_is_reported_and_never_certifies_the_default() {
        FOLLOWS_OVERRIDE.with(|forced| forced.set(Some(false)));
        let repos = moved_default();
        // The fetch succeeds; set-head (the second upload-pack call) and later calls fail.
        let counter = counted_upload_pack(&repos, 1);
        fetch_remote(&repos.local, "origin").unwrap();
        assert_eq!(calls(&counter), 2);
        assert_eq!(origin_head(&repos), "refs/remotes/origin/main");
        let base = resolve(&repos.local, None).unwrap();
        FOLLOWS_OVERRIDE.with(|forced| forced.set(None));
        assert_eq!(
            calls(&counter),
            3,
            "default resolution fetches again instead of reusing a stale default"
        );
        assert!(base
            .warning
            .is_some_and(|warning| warning.contains("cached")));
    }

    #[cfg(unix)]
    #[test]
    fn the_follow_path_refreshes_the_remote_default_inside_the_fetch() {
        if !git_follows_remote_head(Path::new(".")) {
            return; // needs Git 2.48+; the legacy path has its own tests
        }
        FOLLOWS_OVERRIDE.with(|forced| forced.set(Some(true)));
        let repos = moved_default();
        let counter = counted_upload_pack(&repos, usize::MAX >> 1);
        let outcome = fetch_remote_outcome(&repos.local, "origin");
        FOLLOWS_OVERRIDE.with(|forced| forced.set(None));
        assert_eq!(outcome, Ok(FetchOutcome::Fetched));
        assert_eq!(calls(&counter), 1, "no separate set-head round trip");
        assert_eq!(origin_head(&repos), "refs/remotes/origin/trunk");
    }

    /// A clone whose names collide on purpose: a remote with `main` and `feature`, a local
    /// branch literally named `origin/feature` (on `main`'s commit), a local-only `solo`, a
    /// `dotted` branch whose upstream is the local `main` (remote `.`), and nested remotes
    /// `a` and `a/b`. Commits print as `c1` (main), `c2` (feature) and `c3` (solo).
    struct Characterized {
        repos: Repos,
        commits: Vec<(String, &'static str)>,
    }

    fn characterized() -> Characterized {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "tsk-resolve-repos-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        static BUILT: OnceLock<(Fixture, Vec<(String, &'static str)>)> = OnceLock::new();
        let (fixture, commits) = BUILT.get_or_init(|| {
            let mut commits = Vec::new();
            let fixture = Fixture::build(|root, git| commits = build_characterized(root, git));
            (fixture, commits)
        });
        fixture.write_to(&root);
        let local = root.join("local");
        Characterized {
            repos: Repos { root, local },
            commits: commits.clone(),
        }
    }

    /// Git makes the repositories [`characterized`] copies; returns their commits.
    fn build_characterized(root: &Path, git: &FixtureGit) -> Vec<(String, &'static str)> {
        let (remote, local) = (root.join("remote"), root.join("local"));
        std::fs::create_dir_all(&remote).unwrap();
        let commit = |dir: &Path, message: &str| {
            git.run(dir, &["commit", "-q", "--allow-empty", "-m", message]);
            git.run(dir, &["rev-parse", "HEAD"])
        };
        git.run(&remote, &["init", "-q", "-b", "main"]);
        git.run(&remote, &["config", "user.email", "test@example.com"]);
        git.run(&remote, &["config", "user.name", "test"]);
        let c1 = commit(&remote, "c1");
        git.run(&remote, &["checkout", "-q", "-b", "feature"]);
        let c2 = commit(&remote, "c2");
        git.run(&remote, &["checkout", "-q", "main"]);
        git.run(
            root,
            &[
                "clone",
                "-q",
                remote.to_str().unwrap(),
                local.to_str().unwrap(),
            ],
        );
        git.run(&local, &["config", "user.email", "test@example.com"]);
        git.run(&local, &["config", "user.name", "test"]);
        git.run(&local, &["checkout", "-q", "-b", "solo"]);
        let c3 = commit(&local, "c3");
        git.run(&local, &["checkout", "-q", "main"]);
        git.run(&local, &["branch", "--track", "dotted", "main"]);
        git.run(&local, &["branch", "origin/feature", "main"]);
        // `git remote add` refuses nested names; configuration takes them.
        for nested in ["a", "a/b"] {
            git.run(
                &local,
                &[
                    "config",
                    &format!("remote.{nested}.url"),
                    remote.to_str().unwrap(),
                ],
            );
            git.run(
                &local,
                &[
                    "config",
                    &format!("remote.{nested}.fetch"),
                    &format!("+refs/heads/*:refs/remotes/{nested}/*"),
                ],
            );
            git.run(&local, &["fetch", "-q", nested]);
        }
        vec![(c1, "c1"), (c2, "c2"), (c3, "c3")]
    }

    fn shown(result: Result<ResolvedBase, String>, commits: &[(String, &str)]) -> String {
        match result {
            Ok(base) => {
                let commit = base.commit.as_deref().map(|sha| {
                    commits
                        .iter()
                        .find(|(known, _)| known == sha)
                        .map_or(sha, |(_, name)| name)
                });
                format!(
                    "{} {} {} {} {}",
                    base.reference,
                    base.full_ref,
                    commit.unwrap_or("-"),
                    base.remote.as_deref().unwrap_or("-"),
                    base.warning.as_deref().unwrap_or("-")
                )
            }
            Err(error) => format!("error: {error}"),
        }
    }

    const RESOLVED: &[(Option<&str>, &str)] = &[
        (None, "origin/main refs/remotes/origin/main c1 origin -"),
        (
            Some("main"),
            "origin/main refs/remotes/origin/main c1 origin -",
        ),
        (
            Some("origin/main"),
            "origin/main refs/remotes/origin/main c1 origin -",
        ),
        (
            Some("origin/feature"),
            "refs/heads/origin/feature refs/heads/origin/feature c1 - -",
        ),
        (Some("solo"), "solo refs/heads/solo c3 - -"),
        (Some("dotted"), "dotted refs/heads/dotted c1 - -"),
        (Some("a/main"), "a/main refs/remotes/a/main c1 a -"),
        (Some("a/b/main"), "a/b/main refs/remotes/a/b/main c1 a -"),
        (
            Some("a/b/feature"),
            "a/b/feature refs/remotes/a/b/feature c2 a -",
        ),
        (Some("feature"), "error: unknown base branch feature"),
        (Some("nope"), "error: unknown base branch nope"),
        (
            Some("origin/nope"),
            "error: unknown base branch origin/nope",
        ),
        (Some(""), "error: unknown base branch "),
        (Some("-x"), "error: unknown base branch -x"),
        (Some("HEAD"), "error: unknown base branch HEAD"),
        (
            Some("origin/HEAD"),
            "error: unknown base branch origin/HEAD",
        ),
        (Some("bad..name"), "error: unknown base branch bad..name"),
        (Some("fo o"), "error: unknown base branch fo o"),
        (Some("main.lock"), "error: unknown base branch main.lock"),
        (Some("main/"), "error: unknown base branch main/"),
        (Some("@"), "error: unknown base branch @"),
        (Some("main@{1}"), "error: unknown base branch main@{1}"),
        (
            Some("origin/main^"),
            "error: unknown base branch origin/main^",
        ),
    ];

    /// Pins every field and refusal of the cached resolution, so a change to how refs are
    /// read cannot change what a dispatch is told.
    #[test]
    fn cached_resolution_keeps_its_fields_precedence_and_refusals() {
        let fixture = characterized();
        for (base, expected) in RESOLVED {
            assert_eq!(
                shown(
                    resolve_cached(&fixture.repos.local, *base),
                    &fixture.commits
                ),
                *expected,
                "base {base:?}"
            );
        }
    }

    /// The same names through the fetching path, against a reachable local remote: no
    /// warnings, and the same answers.
    #[test]
    fn fetching_resolution_gives_the_cached_answers() {
        let fixture = characterized();
        for (base, expected) in RESOLVED {
            assert_eq!(
                shown(resolve(&fixture.repos.local, *base), &fixture.commits),
                *expected,
                "base {base:?}"
            );
        }
    }

    #[test]
    fn a_dangling_or_missing_origin_head_keeps_its_refusal() {
        let fixture = characterized();
        let local = &fixture.repos.local;
        git(
            local,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/gone",
            ],
        );
        assert_eq!(
            shown(resolve_cached(local, None), &fixture.commits),
            "error: fatal: Needed a single revision"
        );
        assert_eq!(default_branch_name(local).as_deref(), Some("gone"));
        git(
            local,
            &["symbolic-ref", "--delete", "refs/remotes/origin/HEAD"],
        );
        let refusal =
            "error: repo has no origin default branch; set origin/HEAD or choose an explicit base";
        assert_eq!(
            shown(resolve_cached(local, None), &fixture.commits),
            refusal
        );
        assert_eq!(default_branch_name(local), None);
        // A plain ref where the symbolic one belongs is no default either.
        git(local, &["update-ref", "refs/remotes/origin/HEAD", "HEAD"]);
        assert_eq!(
            shown(resolve_cached(local, None), &fixture.commits),
            refusal
        );
    }

    /// What a resolution costs in Git processes, warm (inside the fetch window).
    #[test]
    fn resolution_process_counts() {
        let fixture = characterized();
        let local = &fixture.repos.local;
        let count = |base: Option<&str>, fetch: bool| {
            // Warm the fetch window first, as a picker or an earlier dispatch would.
            let _ = resolve_with(local, base, fetch);
            GIT_CALLS.with(|calls| calls.set(0));
            resolve_with(local, base, fetch).unwrap();
            GIT_CALLS.with(std::cell::Cell::get)
        };
        let counts = [
            count(Some("origin/main"), true),
            count(Some("origin/main"), false),
            count(None, true),
            count(None, false),
            count(Some("main"), true),
            count(Some("solo"), true),
        ];
        // origin/main: `for-each-ref` and `git remote`; the default base: one `for-each-ref`;
        // main: its row and its upstream's row; solo: one row, no remote lookup for a
        // name without `/`.
        assert_eq!(counts, [2, 2, 1, 1, 2, 1], "{counts:?}");
    }

    /// A branch pushed after the refs were first read is found: the fetch it forces moves
    /// refs on disk, so the resolution reads them again.
    #[test]
    fn a_branch_pushed_after_the_first_read_resolves_after_its_fetch() {
        let fixture = characterized();
        let local = &fixture.repos.local;
        resolve(local, Some("origin/main")).unwrap(); // fills the fetch window
        let remote = fixture.repos.root.join("remote");
        git(&remote, &["branch", "late", "feature"]);
        assert_eq!(
            shown(resolve(local, Some("origin/late")), &fixture.commits),
            "origin/late refs/remotes/origin/late c2 origin -"
        );
    }

    /// The pure-Rust check agrees with `git check-ref-format --branch` on every name here,
    /// run outside any repository so Git expands nothing.
    #[cfg(unix)]
    #[test]
    fn branch_name_validity_matches_git() {
        let outside = std::env::temp_dir().join(format!(
            "tsk-refname-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&outside).unwrap();
        let corpus = [
            "main",
            "feature/x",
            "a/b/c",
            "release-1.0",
            "v1.2.3",
            "fix_bug",
            "ünïcode/分支",
            "a.b",
            "a-",
            "a/-b",
            "x@y",
            "a@",
            "@a",
            "a{b}",
            "a}b",
            "a$b",
            "a#b",
            "a'b",
            "a\"b",
            "a!b",
            "a|b",
            "a;b",
            "a,b",
            "a=b",
            "a+b",
            "a%b",
            "a&b",
            "a(b)",
            "a<b>",
            "origin/HEAD",
            "HEADS",
            "refs/heads/x",
            "a.lock.b",
            "lock",
            "x/lockx",
            "a\u{a0}b",
            "a\u{3000}b",
            "@",
            "@{",
            "a@{b",
            "a@{-1}",
            "a..b",
            "..",
            "...",
            ".a",
            "a/.b",
            "a/./b",
            "a/../b",
            "a.",
            "a/b.",
            "a/",
            "/a",
            "/",
            "a//b",
            "a.lock",
            "a/b.lock",
            "a/b.lock/c",
            "a.lock/b",
            "a b",
            "a~1",
            "a^",
            "a^{}",
            "a:b",
            "a?",
            "a*",
            "a/*",
            "a[",
            "a]",
            "a\\b",
            "a\tb",
            "a\u{7f}b",
            "a\u{1}b",
            "-a",
            "--",
            "HEAD",
            "",
        ];
        let mut disagreements = Vec::new();
        for name in corpus {
            let git = std::process::Command::new("git")
                .args(["check-ref-format", "--branch", name])
                .current_dir(&outside)
                .env("GIT_CEILING_DIRECTORIES", &outside)
                .output()
                .unwrap()
                .status
                .success();
            if git != is_valid_branch_ref(name) {
                disagreements.push((name, git));
            }
        }
        let _ = std::fs::remove_dir_all(&outside);
        assert_eq!(
            disagreements,
            Vec::<(&str, bool)>::new(),
            "(name, git's answer)"
        );
    }

    #[test]
    fn shipped_git_deadline_constants_match_contract() {
        assert_eq!(LOCAL_TIMEOUT, std::time::Duration::from_millis(250));
        assert_eq!(NETWORK_TIMEOUT, std::time::Duration::from_secs(5));
        let (local, fetch, overridden, restored) = std::thread::spawn(|| {
            exact_local_deadline_on_this_thread();
            exact_fetch_deadline_on_this_thread();
            let local = local_deadline();
            let fetch = fetch_deadline();
            let guard = fetch_deadline_guard(std::time::Duration::from_millis(1500));
            let overridden = fetch_deadline();
            drop(guard);
            (local, fetch, overridden, fetch_deadline())
        })
        .join()
        .expect("deadline thread");
        assert_eq!(local, std::time::Duration::from_millis(250));
        assert_eq!(fetch, std::time::Duration::from_secs(5));
        #[cfg(debug_assertions)]
        assert_eq!(overridden, std::time::Duration::from_millis(1500));
        #[cfg(not(debug_assertions))]
        assert_eq!(overridden, std::time::Duration::from_secs(5));
        assert_eq!(restored, std::time::Duration::from_secs(5));
    }

    #[test]
    fn parse_follows_remote_head_matches_git_2_48_cutoff() {
        assert!(!parse_follows_remote_head("git version 2.43.0\n"));
        assert!(!parse_follows_remote_head("git version 2.47.9"));
        assert!(parse_follows_remote_head("git version 2.48.0\n"));
        assert!(parse_follows_remote_head("git version 2.48.0.windows.1"));
        assert!(parse_follows_remote_head(
            "git version 2.49.1 (Apple Git-155)"
        ));
        assert!(!parse_follows_remote_head("unexpected"));
    }

    #[test]
    fn remote_less_repo_resolves_committed_local_head_and_keeps_refusals() {
        let refusal =
            "repo has no origin default branch; set origin/HEAD or choose an explicit base";

        // 1. Committed local-only repos with main, master, and a custom branch name resolve
        //    on both the fetching and cached paths, with no remote and no fetch warning.
        for branch in ["main", "master", "develop/v2"] {
            let root = std::env::temp_dir().join(format!(
                "tsk-local-head-{}-{}",
                branch.replace('/', "-"),
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&root).unwrap();
            git(&root, &["init", "-q", "-b", branch]);
            git(&root, &["config", "user.name", "tsk-test"]);
            git(&root, &["config", "user.email", "tsk@example.test"]);
            git(&root, &["config", "commit.gpgsign", "false"]);
            git(
                &root,
                &[
                    "commit",
                    "--allow-empty",
                    "--no-gpg-sign",
                    "-q",
                    "-m",
                    "init",
                ],
            );
            let head_commit = git(&root, &["rev-parse", "HEAD"]);

            assert_eq!(default_branch_name(&root).as_deref(), Some(branch));
            for resolved in [
                resolve(&root, None).unwrap(),
                resolve_cached(&root, None).unwrap(),
            ] {
                assert_eq!(resolved.reference, branch);
                assert_eq!(resolved.full_ref, format!("refs/heads/{branch}"));
                assert_eq!(resolved.commit.as_deref(), Some(head_commit.as_str()));
                assert_eq!(resolved.remote, None);
                assert_eq!(resolved.warning, None);
            }

            // Explicit base still wins over HEAD in a remote-less repo.
            git(&root, &["branch", "other"]);
            let explicit = resolve(&root, Some("other")).unwrap();
            assert_eq!(explicit.reference, "other");
            assert_eq!(explicit.full_ref, "refs/heads/other");
            assert_eq!(explicit.remote, None);
            assert_eq!(explicit.warning, None);

            // Detached HEAD keeps the existing refusal verbatim.
            git(&root, &["checkout", "--detach", "-q", "HEAD"]);
            assert_eq!(default_branch_name(&root), None);
            assert_eq!(resolve(&root, None).unwrap_err(), refusal);
            assert_eq!(resolve_cached(&root, None).unwrap_err(), refusal);

            // Reattach, then add a non-origin remote: any configured remote disables the
            // remote-less fallback and restores the standard refusal.
            git(&root, &["checkout", "-q", branch]);
            git(
                &root,
                &[
                    "remote",
                    "add",
                    "upstream",
                    "https://example.invalid/repo.git",
                ],
            );
            assert_eq!(default_branch_name(&root), None);
            assert_eq!(resolve_cached(&root, None).unwrap_err(), refusal);
            let _ = std::fs::remove_dir_all(&root);
        }

        // 2. Unborn HEAD (git init with no commits yet) keeps the existing refusal verbatim.
        let unborn = std::env::temp_dir().join(format!("tsk-unborn-head-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&unborn).unwrap();
        git(&unborn, &["init", "-q", "-b", "main"]);
        assert_eq!(default_branch_name(&unborn), None);
        assert_eq!(resolve(&unborn, None).unwrap_err(), refusal);
        assert_eq!(resolve_cached(&unborn, None).unwrap_err(), refusal);
        let _ = std::fs::remove_dir_all(&unborn);

        // 3. A remote defined via local `include.path` in `.git/config` counts as a remote and
        //    keeps the refusal instead of starting from a feature branch.
        let included =
            std::env::temp_dir().join(format!("tsk-included-remote-{}", uuid::Uuid::new_v4()));
        let inc_repo = included.join("repo");
        let inc_file = included.join("remotes.gitconfig");
        std::fs::create_dir_all(&inc_repo).unwrap();
        std::fs::write(
            &inc_file,
            "[remote \"upstream\"]\n\turl = https://example.invalid/repo.git\n",
        )
        .unwrap();
        git(&inc_repo, &["init", "-q", "-b", "feature"]);
        git(&inc_repo, &["config", "user.name", "tsk-test"]);
        git(&inc_repo, &["config", "user.email", "tsk@example.test"]);
        git(&inc_repo, &["config", "commit.gpgsign", "false"]);
        git(
            &inc_repo,
            &[
                "commit",
                "--allow-empty",
                "--no-gpg-sign",
                "-q",
                "-m",
                "init",
            ],
        );
        let inc_path = inc_file.to_string_lossy().replace('\\', "/");
        git(&inc_repo, &["config", "--local", "include.path", &inc_path]);
        assert_eq!(has_remote(&inc_repo), Ok(true));
        assert_eq!(default_branch_name(&inc_repo), None);
        assert_eq!(resolve(&inc_repo, None).unwrap_err(), refusal);
        assert_eq!(resolve_cached(&inc_repo, None).unwrap_err(), refusal);
        let _ = std::fs::remove_dir_all(&included);

        // 4. A branch ending in Unicode whitespace (e.g. NBSP) keeps its exact ref and commit
        //    instead of being trimmed onto another branch of the shorter name.
        let nbsp_root =
            std::env::temp_dir().join(format!("tsk-nbsp-head-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&nbsp_root).unwrap();
        git(&nbsp_root, &["init", "-q", "-b", "main"]);
        git(&nbsp_root, &["config", "user.name", "tsk-test"]);
        git(&nbsp_root, &["config", "user.email", "tsk@example.test"]);
        git(&nbsp_root, &["config", "commit.gpgsign", "false"]);
        git(
            &nbsp_root,
            &[
                "commit",
                "--allow-empty",
                "--no-gpg-sign",
                "-q",
                "-m",
                "main commit",
            ],
        );
        let nbsp_branch = "main\u{00a0}";
        git(&nbsp_root, &["checkout", "-q", "-b", nbsp_branch]);
        git(
            &nbsp_root,
            &[
                "commit",
                "--allow-empty",
                "--no-gpg-sign",
                "-q",
                "-m",
                "nbsp commit",
            ],
        );
        let nbsp_commit = git(&nbsp_root, &["rev-parse", "HEAD"]);
        assert_eq!(
            default_branch_name(&nbsp_root).as_deref(),
            Some(nbsp_branch)
        );
        let resolved = resolve(&nbsp_root, None).unwrap();
        assert_eq!(resolved.reference, nbsp_branch);
        assert_eq!(resolved.full_ref, format!("refs/heads/{nbsp_branch}"));
        assert_eq!(resolved.commit.as_deref(), Some(nbsp_commit.as_str()));
        let _ = std::fs::remove_dir_all(&nbsp_root);

        // 5. Worktree-scoped remote config (`extensions.worktreeConfig` + `git config --worktree`):
        //    (a) a worktree-only `origin` URL is fetched and refreshes `origin/HEAD`, and
        //    (b) a worktree-only non-origin remote disables the remote-less fallback.
        let wt_root =
            std::env::temp_dir().join(format!("tsk-worktree-remote-{}", uuid::Uuid::new_v4()));
        let wt_upstream = wt_root.join("upstream");
        let wt_main = wt_root.join("main");
        let wt_linked = wt_root.join("linked");
        std::fs::create_dir_all(&wt_upstream).unwrap();
        git(&wt_upstream, &["init", "-q", "-b", "main"]);
        git(&wt_upstream, &["config", "user.name", "tsk-test"]);
        git(&wt_upstream, &["config", "user.email", "tsk@example.test"]);
        git(&wt_upstream, &["config", "commit.gpgsign", "false"]);
        git(
            &wt_upstream,
            &[
                "commit",
                "--allow-empty",
                "--no-gpg-sign",
                "-q",
                "-m",
                "initial",
            ],
        );
        git(
            &wt_root,
            &[
                "clone",
                "-q",
                wt_upstream.to_str().unwrap(),
                wt_main.to_str().unwrap(),
            ],
        );
        git(&wt_main, &["config", "extensions.worktreeConfig", "true"]);
        git(
            &wt_main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                wt_linked.to_str().unwrap(),
            ],
        );
        // Move `origin.url` from shared local config into `config.worktree` only.
        git(
            &wt_main,
            &["config", "--local", "--unset", "remote.origin.url"],
        );
        let wt_upstream_url = wt_upstream.to_string_lossy().replace('\\', "/");
        git(
            &wt_linked,
            &[
                "config",
                "--worktree",
                "remote.origin.url",
                &wt_upstream_url,
            ],
        );
        // Advance upstream so only a live fetch sees the new commit.
        git(
            &wt_upstream,
            &[
                "commit",
                "--allow-empty",
                "--no-gpg-sign",
                "-q",
                "-m",
                "advanced",
            ],
        );
        let advanced_commit = git(&wt_upstream, &["rev-parse", "HEAD"]);
        let wt_resolved = resolve(&wt_linked, None).unwrap();
        assert_eq!(wt_resolved.reference, "origin/main");
        assert_eq!(
            wt_resolved.commit.as_deref(),
            Some(advanced_commit.as_str()),
            "worktree-only origin URL must be fetched"
        );
        assert_eq!(wt_resolved.warning, None);

        // Worktree-only non-origin remote still counts as a remote and keeps the refusal.
        git(
            &wt_linked,
            &["config", "--worktree", "--unset", "remote.origin.url"],
        );
        git(
            &wt_linked,
            &["symbolic-ref", "--delete", "refs/remotes/origin/HEAD"],
        );
        git(
            &wt_linked,
            &[
                "config",
                "--worktree",
                "remote.upstream.url",
                "https://example.invalid/repo.git",
            ],
        );
        assert_eq!(has_remote(&wt_linked), Ok(true));
        assert_eq!(default_branch_name(&wt_linked), None);
        assert_eq!(resolve(&wt_linked, None).unwrap_err(), refusal);
        let _ = std::fs::remove_dir_all(&wt_root);
    }
}
