//! Backup status persistence, due-time scheduling, locks, background launches, and probes.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::fsperm;

use super::config::{load_targets, Target, Trigger};
use super::git::{git_failure, remote_command, repos_dir, run_git, Remote};
use super::machine::MACHINE_ID_FILE;
use super::redact::{redacted, target_error};
use super::{first_line, now_nanos, unix_secs, DAY_SECS};

/// Each target's last success, attempt, and error.
pub(super) const STATUS_FILE: &str = "backup-status.json";
/// Held by the one `backup run` working at a time.
pub(super) const RUN_LOCK_FILE: &str = "backup.lock";
/// Held by the one `backup run` waiting for the run lock; a third finds it taken and exits,
/// since the waiter reads the store only once it runs.
pub(super) const PENDING_LOCK_FILE: &str = "backup.pending.lock";
/// A background run records its trigger here before it looks for the waiter's slot, so the
/// waiter that runs instead of it also backs up what that trigger made due.
const TRIGGER_FLAG_PREFIX: &str = "backup.trigger-";
/// A detached probe writes what it found here (`backup.probe-<nonce>`) for the command waiting.
pub(super) const PROBE_FILE_PREFIX: &str = "backup.probe-";
/// How long `tsk backup add` and `setup` wait for the detached probe.
const PROBE_WAIT: Duration = Duration::from_secs(5);
pub(crate) const STATUS_TEMP_PREFIX: &str = ".backup-status.json.tmp.";

/// The board suggests a first backup target once, when the store holds this many tasks.
pub const NUDGE_AFTER_TASKS: usize = 10;
/// A failed daily backup is retried no sooner than this.
const RETRY_AFTER_SECS: u64 = 10 * 60;
/// Background backups between two packs of the clone's loose objects. Foreground runs tidy
/// every time; without this, `every = "save"` with no foreground run grows them unbounded.
pub(super) const REPACK_EVERY: u32 = 500;

/// Whether a state-directory entry belongs to backups and holds owner-only content.
pub(crate) fn is_private_state_name(name: &str) -> bool {
    name == STATUS_FILE
        || name == RUN_LOCK_FILE
        || name == PENDING_LOCK_FILE
        || name == MACHINE_ID_FILE
        || name.starts_with(TRIGGER_FLAG_PREFIX)
        || name.starts_with(PROBE_FILE_PREFIX)
        || name.starts_with(STATUS_TEMP_PREFIX)
}

/// One target's backup history, as `backup-status.json` keeps it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetStatus {
    /// Unix seconds of the last backup that reached the target, or found it up to date.
    #[serde(default)]
    pub last_success: Option<u64>,
    #[serde(default)]
    pub last_attempt: Option<u64>,
    #[serde(default)]
    pub last_error: Option<String>,
    /// FNV-1a of the bytes the last success wrote.
    #[serde(default)]
    pub last_hash: Option<String>,
    /// Backups written since the clone was last tidied. A background run packs its loose
    /// objects once this reaches [`REPACK_EVERY`].
    #[serde(default, skip_serializing_if = "is_zero")]
    pub commits_since_gc: u32,
}

fn is_zero(count: &u32) -> bool {
    *count == 0
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct StatusFile {
    #[serde(default)]
    pub(super) targets: BTreeMap<String, TargetStatus>,
    /// The board already suggested adding a first target.
    #[serde(default)]
    pub(super) nudged: bool,
}

pub(super) fn load_status(state_dir: &Path) -> StatusFile {
    fs::read(state_dir.join(STATUS_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub(super) fn save_status(state_dir: &Path, status: &StatusFile) -> io::Result<()> {
    let data = serde_json::to_vec_pretty(status).map_err(io::Error::other)?;
    let tmp = state_dir.join(format!(
        "{STATUS_TEMP_PREFIX}{}.{}",
        std::process::id(),
        now_nanos()
    ));
    let result = (|| -> io::Result<()> {
        let mut file = fsperm::create_private_file(&tmp)?;
        file.write_all(&data)?;
        fsperm::sync_file(&file)?;
        drop(file);
        fsperm::replace_file(&tmp, &state_dir.join(STATUS_FILE))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Each target paired with its recorded status, for `tsk backup list`.
pub fn statuses(state_dir: &Path) -> Result<Vec<(Target, TargetStatus)>, String> {
    let targets = load_targets(state_dir)?;
    let status = load_status(state_dir);
    Ok(targets
        .into_iter()
        .map(|target| {
            let record = status
                .targets
                .get(&target.key())
                .cloned()
                .unwrap_or_default();
            (target, record)
        })
        .collect())
}

/// A broken `[[backup]]` configuration, which runs no backup at all, or else the first
/// failing target's error: for the status row of every full board open until it is fixed or
/// the target succeeds. Reads only: `backup-status.json` is replaced whole, so this never
/// waits for a run.
pub fn failure_message(state_dir: &Path) -> Option<String> {
    let targets = match load_targets(state_dir) {
        Ok(targets) => targets,
        Err(error) => return Some(format!("backup off: {}", redacted(first_line(&error)))),
    };
    // Most boards have no targets, and a target never run has no error yet.
    if targets.is_empty() || !state_dir.join(STATUS_FILE).exists() {
        return None;
    }
    let status = load_status(state_dir);
    targets.iter().find_map(|target| {
        let error = status.targets.get(&target.key())?.last_error.as_deref()?;
        Some(format!(
            "backup failed: {} (tsk backup list)",
            redacted(first_line(error))
        ))
    })
}

/// The one-time suggestion to add a first target: once the store holds
/// [`NUDGE_AFTER_TASKS`] tasks and no target is configured, the first call says so and records
/// it; every later call, and any call while a target exists or `config.toml` is broken, is
/// `None`. `None` too while a run holds the lock.
pub fn take_backup_nudge(state_dir: &Path, tasks: usize) -> Option<String> {
    if tasks < NUDGE_AFTER_TASKS
        || !matches!(load_targets(state_dir), Ok(targets) if targets.is_empty())
    {
        return None;
    }
    if load_status(state_dir).nudged {
        return None;
    }
    with_run_lock(state_dir, false, || {
        let mut status = load_status(state_dir);
        if status.nudged {
            return Ok(None);
        }
        status.nudged = true;
        save_status(state_dir, &status)?;
        Ok(Some("No backup yet: run tsk backup setup".to_string()))
    })
    .ok()
    .flatten()
}

/// Whether `target` should back up now. A `save` target follows saves; a `daily` one is due
/// on a save or a full board open once 24 hours have passed since its last success, and a
/// failed attempt is retried after ten minutes.
pub fn is_due(
    every: super::config::Every,
    trigger: Trigger,
    status: &TargetStatus,
    now: u64,
) -> bool {
    let interval = match every {
        super::config::Every::Save => return trigger == Trigger::Save,
        super::config::Every::Daily => DAY_SECS,
    };
    let stale = status
        .last_success
        .is_none_or(|last| now.saturating_sub(last) >= interval);
    let retrying_too_soon = status.last_error.is_some()
        && status
            .last_attempt
            .is_some_and(|attempt| now.saturating_sub(attempt) < RETRY_AFTER_SECS);
    stale && !retrying_too_soon
}

static BACKGROUND: AtomicBool = AtomicBool::new(false);

/// Let saves and board opens start background backups. Only the binary turns this on, so
/// in-process callers (tests, the library) never spawn a `tsk` child.
pub fn enable_background_backups() {
    BACKGROUND.store(true, Ordering::SeqCst);
}

/// After a durable save: start a detached `tsk backup run --on save` when a target is due.
/// Never fails and never waits.
pub(crate) fn after_save(state_dir: &Path) {
    start_background(state_dir, Trigger::Save);
}

/// On a full board open: start a detached `tsk backup run --on open` when a target is due.
pub fn after_open(state_dir: &Path) {
    start_background(state_dir, Trigger::Open);
}

fn start_background(state_dir: &Path, trigger: Trigger) {
    if !BACKGROUND.load(Ordering::SeqCst) {
        return;
    }
    if any_due(state_dir, trigger, unix_secs(SystemTime::now()))
        && !waiter_will_cover(state_dir, trigger)
    {
        let _ = spawn_run(state_dir, trigger);
    }
}

/// Record `trigger` for the run waiting behind the current one, and say whether such a
/// waiter exists. It reads the flags only after it lets go of its slot, so while the slot is
/// held this flag is still ahead of it, and a burst of saves starts one child, not one each.
fn waiter_will_cover(state_dir: &Path, trigger: Trigger) -> bool {
    if fs::write(trigger_flag(state_dir, trigger), b"").is_err() {
        return false;
    }
    let Ok(pending) = open_lock(state_dir, PENDING_LOCK_FILE) else {
        return false;
    };
    matches!(pending.try_lock(), Err(fs::TryLockError::WouldBlock))
}

/// Whether any configured target is due for `trigger`. A configuration error is never due.
pub fn any_due(state_dir: &Path, trigger: Trigger, now: u64) -> bool {
    let Ok(targets) = load_targets(state_dir) else {
        return false;
    };
    if targets.is_empty() {
        return false;
    }
    let status = load_status(state_dir);
    targets.iter().any(|target| {
        let record = status
            .targets
            .get(&target.key())
            .cloned()
            .unwrap_or_default();
        is_due(target.every, trigger, &record, now)
    })
}

/// Start `tsk backup run --on <trigger>` detached: no stdio, its own process group, no
/// console window. A thread reaps it so a long-lived board leaves no zombies.
fn spawn_run(state_dir: &Path, trigger: Trigger) -> io::Result<()> {
    spawn_detached(state_dir, &["--on", trigger.word()])
}

/// Start `tsk backup run <args>` the way the board does: detached, without stdio.
fn spawn_detached(state_dir: &Path, args: &[&str]) -> io::Result<()> {
    let executable = std::env::current_exe()?;
    let mut command = Command::new(executable);
    command
        .args(["backup", "run"])
        .args(args)
        .arg("--state-dir")
        .arg(state_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    let mut child = command.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// What a detached probe of a target found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// A detached `tsk backup run`, as the board starts one, reached the target.
    Reached,
    /// It could not; the string is git's reason.
    Failed(String),
    /// No answer within [`PROBE_WAIT`] (or it could not be started).
    NoAnswer,
}

/// Check that a background run can reach the target at `index` of `[[backup]]`: start a
/// detached `tsk backup run --probe` (no terminal, no stdin, its own process group, exactly
/// as a save starts one) and wait up to [`PROBE_WAIT`] for what it found. A foreground push
/// can succeed where this fails, for example when git needs a passphrase prompt.
pub fn probe_detached(state_dir: &Path, index: usize) -> Probe {
    sweep_late_probes(state_dir);
    let nonce = format!("{}-{}", std::process::id(), now_nanos());
    let file = state_dir.join(format!("{PROBE_FILE_PREFIX}{nonce}"));
    if spawn_detached(state_dir, &["--probe", &format!("{index}:{nonce}")]).is_err() {
        return Probe::NoAnswer;
    }
    let deadline = std::time::Instant::now() + PROBE_WAIT;
    while std::time::Instant::now() < deadline {
        if let Ok(found) = fs::read_to_string(&file) {
            if let Some(line) = found.strip_suffix('\n') {
                let _ = fs::remove_file(&file);
                return match line.strip_prefix("error: ") {
                    Some(error) => Probe::Failed(error.to_string()),
                    None => Probe::Reached,
                };
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    // A late answer is left to the next probe's sweep.
    Probe::NoAnswer
}

/// Remove probe answers no one waited for (older than a minute).
fn sweep_late_probes(state_dir: &Path) {
    let Ok(entries) = fs::read_dir(state_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let late = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > Duration::from_secs(60));
        if late
            && entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(PROBE_FILE_PREFIX))
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The detached half of [`probe_detached`]: `git ls-remote` the target and write the result
/// for the waiting command. Reads nothing else and touches no clone or lock.
pub fn run_probe(state_dir: &Path, spec: &str) -> Result<(), String> {
    let (index, nonce) = spec.split_once(':').ok_or("bad probe")?;
    if nonce.is_empty() || !nonce.chars().all(|c| c.is_ascii_digit() || c == '-') {
        return Err("bad probe".into());
    }
    let index: usize = index.parse().map_err(|_| "bad probe")?;
    let target = load_targets(state_dir)?
        .into_iter()
        .nth(index)
        .ok_or("no such target")?;
    let repos = repos_dir(state_dir);
    fsperm::ensure_private_dir(&repos).map_err(|error| error.to_string())?;
    let found = match Remote::of(&target.location).and_then(|remote| {
        let mut command = remote_command(&repos, &remote);
        command.args(["ls-remote", "--heads", "--", &remote.url]);
        run_git(command, PROBE_WAIT)
    }) {
        Ok(output) if output.status.success() => "reached\n".to_string(),
        Ok(output) => format!(
            "error: {}\n",
            target_error(&target, git_failure("ls-remote", &output))
        ),
        Err(error) => format!(
            "error: {}\n",
            target_error(&target, error.replace('\n', " / "))
        ),
    };
    // Written beside its name and renamed, so the waiter never reads half a line.
    let file = state_dir.join(format!("{PROBE_FILE_PREFIX}{nonce}"));
    let tmp = state_dir.join(format!("{PROBE_FILE_PREFIX}{nonce}.tmp"));
    let mut handle = fsperm::create_private_file(&tmp).map_err(|e| e.to_string())?;
    handle
        .write_all(found.as_bytes())
        .map_err(|e| e.to_string())?;
    drop(handle);
    fsperm::replace_file(&tmp, &file).map_err(|e| e.to_string())
}

pub(super) fn trigger_flag(state_dir: &Path, trigger: Trigger) -> PathBuf {
    state_dir.join(format!("{TRIGGER_FLAG_PREFIX}{}", trigger.word()))
}

pub(super) fn open_lock(state_dir: &Path, name: &str) -> io::Result<File> {
    let path = state_dir.join(name);
    let file = fsperm::open_lock_file(&path)?;
    fsperm::tighten_file(&path);
    Ok(file)
}

pub(super) struct LockGuard(pub(super) File);

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Run `body` under the run lock: waiting for it when `wait`, else failing when it is held.
pub(crate) fn with_run_lock<T>(
    state_dir: &Path,
    wait: bool,
    body: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    with_lock_file(state_dir, RUN_LOCK_FILE, wait, body)
}

/// How often a lock that is waited for until a moment is tried.
const LOCK_RETRY: std::time::Duration = std::time::Duration::from_millis(10);

/// [`with_lock_file`], waiting until `deadline` at most: then it fails with `TimedOut`, and `body`
/// did not run.
pub(crate) fn with_lock_file_until<T>(
    state_dir: &Path,
    name: &str,
    deadline: std::time::Instant,
    body: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    fsperm::ensure_private_dir(state_dir)?;
    let file = open_lock(state_dir, name)?;
    lock_until(deadline, || file.try_lock())?;
    let _guard = LockGuard(file);
    body()
}

/// Take a lock with `take` once it is free, or fail with `TimedOut` at `deadline`.
pub(crate) fn lock_until(
    deadline: std::time::Instant,
    take: impl Fn() -> Result<(), fs::TryLockError>,
) -> io::Result<()> {
    loop {
        // Before the lock is tried: one that comes free too late is not taken.
        if std::time::Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        match take() {
            Ok(()) => return Ok(()),
            Err(fs::TryLockError::WouldBlock) => std::thread::sleep(LOCK_RETRY),
            Err(fs::TryLockError::Error(error)) => return Err(error),
        }
    }
}

/// Run `body` holding the lock file `name` in `dir`, which is not made when it is gone.
pub(crate) fn with_lock_file_in<T>(
    dir: &Path,
    name: &str,
    body: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    let file = open_lock(dir, name)?;
    file.lock()?;
    let _guard = LockGuard(file);
    body()
}

/// Run `body` holding the lock file `name` in `state_dir`, or fail when it is taken and `wait`
/// is false.
pub(crate) fn with_lock_file<T>(
    state_dir: &Path,
    name: &str,
    wait: bool,
    body: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    // A new machine's first `tsk backup setup` may come before any store exists.
    fsperm::ensure_private_dir(state_dir)?;
    let file = open_lock(state_dir, name)?;
    if wait {
        file.lock()?;
    } else {
        file.try_lock().map_err(io::Error::from)?;
    }
    let _guard = LockGuard(file);
    body()
}
