//! Shared project-path resolution for board and headless capture.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::context::InvocationSnapshot;
use crate::domain::{
    is_absolute_somewhere, is_windows_absolute, DomainState, EnvId, Task, TaskScope,
};

/// What a remote project key starts with.
const REMOTE_KEY_SCHEME: &str = "tsk-env://";
/// What a neutral project key starts with.
const NEUTRAL_KEY_SCHEME: &str = "tsk-proj://";

/// Whether a project key is a path on the board's own machine, the only kind its disk can be asked
/// about. The others are text: [remote](is_remote_project_key) and
/// [neutral](neutral_project_key) keys.
pub fn is_local_project_path(key: &str) -> bool {
    !is_remote_project_key(key) && !is_neutral_project_key(key)
}

/// The key of a project that belongs to no one machine (`tsk-proj://<uuid>`). Where it is on each
/// machine, the board's own included, is in its record alone.
pub fn neutral_project_key(id: Uuid) -> String {
    format!("{NEUTRAL_KEY_SCHEME}{}", id.hyphenated())
}

/// Whether a project key is a [neutral](neutral_project_key) one, well formed or not.
pub fn is_neutral_project_key(key: &str) -> bool {
    key.starts_with(NEUTRAL_KEY_SCHEME)
}

/// Whether a project key names a directory on another machine
/// (`tsk-env://<env-id>/<remote path>`). Such a key is compared as text only: this machine's
/// disk has nothing to say about it, and may hold a different directory at the same path.
pub fn is_remote_project_key(key: &str) -> bool {
    key.starts_with(REMOTE_KEY_SCHEME)
}

/// The key of a project that exists only on `env`, at the absolute path `path` there. The
/// path follows the id as in a URL: `tsk-env://box/home/a/repo`, `tsk-env://box/C:/repo`.
/// Trailing separators are dropped, so one directory has one key. `None` for a path that is
/// not absolute on any system, holds a control character, or would not read back as itself.
pub fn remote_project_key(env: &EnvId, path: &str) -> Option<String> {
    if !is_absolute_somewhere(path) || path.chars().any(char::is_control) {
        return None;
    }
    let trimmed = if is_windows_absolute(path) {
        path.trim_end_matches(['/', '\\'])
    } else {
        path.trim_end_matches('/')
    };
    // A root is all separator: trimming one leaves no absolute path.
    let path = if is_absolute_somewhere(trimmed) {
        trimmed
    } else {
        path
    };
    let slash = if path.starts_with('/') { "" } else { "/" };
    let key = format!("{REMOTE_KEY_SCHEME}{env}{slash}{path}");
    (parse_remote_project_key(&key) == Some((env.clone(), path))).then_some(key)
}

/// The environment and the path on it that a remote project key names, or `None` for a local
/// path or a malformed key.
pub fn parse_remote_project_key(key: &str) -> Option<(EnvId, &str)> {
    let rest = key.strip_prefix(REMOTE_KEY_SCHEME)?;
    let (env, after_slash) = rest.split_once('/')?;
    let path = if is_windows_absolute(after_slash) {
        after_slash
    } else {
        &rest[env.len()..]
    };
    Some((EnvId::parse(env).ok()?, path))
}

/// Whether two project keys are the same text, for a pair that is not two local paths: `None` when
/// it is. Case counts on every host, since only the remote machine knows better.
fn keys_equal_as_text(a: &str, b: &str) -> Option<bool> {
    (!is_local_project_path(a) || !is_local_project_path(b))
        .then(|| a.trim_end_matches('/') == b.trim_end_matches('/'))
}

/// Whether two project-path spellings name the same directory.
///
/// Comparison only: stored scope identity is never rewritten through this. When both
/// sides exist on disk they are compared canonically, so the same repository reached
/// as `/tmp/repo` and `/private/tmp/repo` (macOS) still matches. A missing or
/// nonexistent side falls back to platform lexical equality (case-insensitive on Windows),
/// so a stored path whose directory has not been created yet stays addressable. A key that is no
/// path here ([`is_local_project_path`]) equals only itself, with no disk lookup.
pub fn paths_equivalent(a: &str, b: &str) -> bool {
    count_comparison();
    if let Some(equal) = keys_equal_as_text(a, b) {
        return equal;
    }
    if lexical_path_eq(trim(a), trim(b)) {
        return true;
    }
    match (canonicalize(a), canonicalize(b)) {
        (Some(ca), Some(cb)) => lexical_path_eq(&ca.to_string_lossy(), &cb.to_string_lossy()),
        _ => false,
    }
}

thread_local! {
    static PROJECTS_ELSEWHERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `work` with every project path of this thread's board one of another machine
/// (`elsewhere`), or of this one. A path of another machine is only text here: the same path on
/// this disk is another directory, and a link here says nothing about it.
pub fn with_projects_elsewhere<T>(elsewhere: bool, work: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            PROJECTS_ELSEWHERE.with(|slot| slot.set(self.0));
        }
    }
    let _restore = Restore(PROJECTS_ELSEWHERE.with(|slot| slot.replace(elsewhere)));
    work()
}

/// Whether this thread's board has its projects on another machine.
pub fn projects_elsewhere() -> bool {
    PROJECTS_ELSEWHERE.with(std::cell::Cell::get)
}

/// The directory `path` names on disk, or `None` when it is not there. Several system calls:
/// a loop over tasks asks through [`PathIdentityCache`] or [`ArchivedProjects`] instead.
fn canonicalize(path: &str) -> Option<PathBuf> {
    if projects_elsewhere() {
        return None;
    }
    count_disk_lookup();
    std::fs::canonicalize(Path::new(path)).ok()
}

/// Whether `path` is a directory on this machine's disk.
fn is_local_directory(path: &Path) -> bool {
    count_disk_lookup();
    path.is_dir()
}

fn count_disk_lookup() {
    #[cfg(any(test, feature = "test-support"))]
    DISK_LOOKUPS.with(|count| count.set(count.get() + 1));
}

fn count_comparison() {
    #[cfg(any(test, feature = "test-support"))]
    COMPARISONS.with(|count| count.set(count.get() + 1));
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static DISK_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many times this thread compared two project paths, for tests that keep a pass over many
/// projects from comparing every pair.
#[cfg(any(test, feature = "test-support"))]
pub fn path_comparisons() -> usize {
    COMPARISONS.with(std::cell::Cell::get)
}

/// How many times this thread asked the disk about a project path, for tests that bound a
/// listing's or a picker's lookups.
#[cfg(any(test, feature = "test-support"))]
pub fn disk_lookups() -> usize {
    DISK_LOOKUPS.with(std::cell::Cell::get)
}

/// Whether a stored project-path set contains an equivalent spelling.
pub fn archived_path_contains(paths: &BTreeSet<String>, path: &str) -> bool {
    paths.iter().any(|stored| paths_equivalent(stored, path))
}

/// Bounded path identity memo used by one board query. It is intentionally owned by
/// the operation, never global, so aliases are refreshed on the next query and a
/// missing path cannot become permanently stale.
#[derive(Debug, Default)]
pub struct PathIdentityCache {
    canonical: RefCell<BTreeMap<String, Option<PathBuf>>>,
}

impl PathIdentityCache {
    /// A text that two paths share exactly when they are [`equivalent`](Self::equivalent), for
    /// grouping many of them without comparing each pair. Only good within this cache, and never
    /// a path to show or to store.
    pub fn identity_key(&self, path: &str) -> String {
        if !is_local_project_path(path) {
            return path_text(path);
        }
        match self.canonical_path(path) {
            Some(directory) => fold_case(&directory.to_string_lossy()),
            None => path_text(path),
        }
    }

    pub fn equivalent(&self, a: &str, b: &str) -> bool {
        count_comparison();
        if let Some(equal) = keys_equal_as_text(a, b) {
            return equal;
        }
        if lexical_path_eq(trim(a), trim(b)) {
            return true;
        }
        match (self.canonical_path(a), self.canonical_path(b)) {
            (Some(a), Some(b)) => lexical_path_eq(&a.to_string_lossy(), &b.to_string_lossy()),
            _ => false,
        }
    }

    fn canonical_path(&self, path: &str) -> Option<PathBuf> {
        let key = trim(path).to_string();
        if let Some(value) = self.canonical.borrow().get(&key) {
            return value.clone();
        }
        let value = canonicalize(&key);
        self.canonical.borrow_mut().insert(key, value.clone());
        value
    }

    pub(crate) fn contains(&self, paths: &BTreeSet<String>, path: &str) -> bool {
        paths.iter().any(|stored| self.equivalent(stored, path))
    }
}

/// Stored project keys, for finding which of them each of many paths means, by the rules of
/// [`paths_equivalent`]. No pair is compared: a path costs one lookup and is asked of the disk
/// once at most, and a key only when some path is not one of them as text. Owned by one pass,
/// like the [`PathIdentityCache`] inside it.
#[derive(Debug, Default)]
pub(crate) struct ProjectKeys<'a> {
    /// The keys that are paths on this machine.
    local: Vec<&'a str>,
    /// By what a key is as text. Of two that are equivalent the first one counts.
    texts: HashMap<String, &'a str>,
    /// By the directory a local key is on disk.
    directories: std::cell::OnceCell<HashMap<String, &'a str>>,
    identities: PathIdentityCache,
}

impl<'a> ProjectKeys<'a> {
    pub(crate) fn new(keys: impl IntoIterator<Item = &'a str>) -> Self {
        let mut index = Self::default();
        for key in keys {
            index.texts.entry(path_text(key)).or_insert(key);
            if is_local_project_path(key) {
                index.local.push(key);
            }
        }
        index
    }

    /// The key that `path` is a spelling of.
    pub(crate) fn find(&self, path: &str) -> Option<&'a str> {
        if let Some(key) = self.texts.get(&path_text(path)) {
            return Some(key);
        }
        if self.local.is_empty() || !is_local_project_path(path) {
            return None;
        }
        let directories = self.directories.get_or_init(|| {
            let mut directories = HashMap::new();
            for key in &self.local {
                if let Some(directory) = self.directory(key) {
                    directories.entry(directory).or_insert(*key);
                }
            }
            directories
        });
        directories.get(&self.directory(path)?).copied()
    }

    /// Unlike [`PathIdentityCache::identity_key`], nothing for a path that is not on disk.
    fn directory(&self, path: &str) -> Option<String> {
        let directory = self.identities.canonical_path(path)?;
        Some(fold_case(&directory.to_string_lossy()))
    }
}

/// A project key as text, the same for every spelling that is equal without asking the disk.
fn path_text(path: &str) -> String {
    if !is_local_project_path(path) {
        path.trim_end_matches('/').to_string()
    } else {
        fold_case(trim(path))
    }
}

/// `path` with the case out of it where paths have none, letter by letter as
/// [`lexical_path_eq`] compares them.
fn fold_case(path: &str) -> String {
    if !cfg!(windows) {
        return path.to_string();
    }
    let upper = |letter: char| {
        let mut upper = letter.to_uppercase();
        match (upper.next(), upper.next()) {
            (Some(one), None) => one,
            _ => letter,
        }
    };
    path.chars().map(upper).collect()
}

/// The archived projects, for asking about many tasks: one answer per path spelling, and one
/// disk lookup per path. Owned by one query or one picker, never kept between them, like the
/// [`PathIdentityCache`] inside it.
#[derive(Debug)]
pub struct ArchivedProjects<'a> {
    paths: &'a BTreeSet<String>,
    identities: PathIdentityCache,
    answers: RefCell<BTreeMap<String, bool>>,
}

impl<'a> ArchivedProjects<'a> {
    pub fn new(paths: &'a BTreeSet<String>) -> Self {
        Self {
            paths,
            identities: PathIdentityCache::default(),
            answers: RefCell::default(),
        }
    }

    /// Whether the project at `path` is archived, under any spelling of its directory.
    pub fn contains(&self, path: &str) -> bool {
        if self.paths.is_empty() {
            return false;
        }
        if let Some(known) = self.answers.borrow().get(path) {
            return *known;
        }
        let found = self.paths.contains(path) || self.identities.contains(self.paths, path);
        self.answers.borrow_mut().insert(path.to_string(), found);
        found
    }

    /// The one hidden predicate every working lens filters on: the task is archived, or its
    /// project is. The same answer as [`DomainState::is_hidden`].
    pub fn hides(&self, task: &Task) -> bool {
        task.archived || matches!(&task.scope, TaskScope::Project { path } if self.contains(path))
    }
}

/// The folder name of a project path: its last non-empty component.
pub fn project_basename(path: &str) -> &str {
    last_component(path).unwrap_or(path)
}

fn last_component(path: &str) -> Option<&str> {
    path.rsplit(separator_of(path))
        .find(|component| !component.is_empty())
}

/// What separates the components of `path`: this system's separators, or for a remote key those
/// of the path on its own machine.
fn separator_of(path: &str) -> fn(char) -> bool {
    match parse_remote_project_key(path) {
        Some((_, remote)) if is_windows_absolute(remote) => {
            |character| matches!(character, '/' | '\\')
        }
        Some(_) => |character| character == '/',
        None => is_path_separator,
    }
}

/// The names projects show under: a titled project its title, every other project its
/// folder name. Built for one query or one paint from the store's titles; spellings that
/// alias a titled project's stored path resolve to its title too.
#[derive(Debug, Default)]
pub struct ProjectNames<'a> {
    titles: Option<&'a BTreeMap<String, String>>,
    identities: PathIdentityCache,
    resolved: RefCell<BTreeMap<String, Option<&'a str>>>,
}

impl<'a> ProjectNames<'a> {
    /// Names from `titles`, stored path to title.
    pub fn new(titles: &'a BTreeMap<String, String>) -> Self {
        Self {
            titles: Some(titles),
            ..Self::default()
        }
    }

    /// No project is titled: every project shows its folder name.
    pub fn untitled() -> Self {
        Self::default()
    }

    /// The title of the project at `path`, if it has one.
    pub fn title(&self, path: &str) -> Option<&'a str> {
        let titles = self.titles.filter(|titles| !titles.is_empty())?;
        if let Some(title) = titles.get(path) {
            return Some(title.as_str());
        }
        if let Some(known) = self.resolved.borrow().get(path) {
            return *known;
        }
        let found = titles
            .iter()
            .find(|(stored, _)| self.identities.equivalent(stored, path))
            .map(|(_, title)| title.as_str());
        self.resolved.borrow_mut().insert(path.to_string(), found);
        found
    }

    /// The name the project at `path` shows under: its title, else its folder name.
    pub fn name<'b>(&self, path: &'b str) -> &'b str
    where
        'a: 'b,
    {
        self.title(path).unwrap_or_else(|| project_basename(path))
    }
}

#[cfg(not(windows))]
fn lexical_path_eq(a: &str, b: &str) -> bool {
    a == b
}

#[cfg(windows)]
fn lexical_path_eq(a: &str, b: &str) -> bool {
    use windows_sys::Win32::Globalization::{CompareStringOrdinal, CSTR_EQUAL};

    let a = a.encode_utf16().collect::<Vec<_>>();
    let b = b.encode_utf16().collect::<Vec<_>>();
    let (Ok(a_len), Ok(b_len)) = (i32::try_from(a.len()), i32::try_from(b.len())) else {
        return false;
    };
    // SAFETY: the UTF-16 buffers remain valid for the call and their explicit lengths keep the
    // API from reading beyond them. CompareStringOrdinal retains no pointers.
    unsafe { CompareStringOrdinal(a.as_ptr(), a_len, b.as_ptr(), b_len, 1) == CSTR_EQUAL }
}

pub(crate) fn is_path_separator(character: char) -> bool {
    character == '/' || (cfg!(windows) && character == '\\')
}

fn has_path_separator(path: &str) -> bool {
    path.chars().any(is_path_separator)
}

fn trim(path: &str) -> &str {
    trim_on(path, cfg!(windows))
}

/// [`trim`] by the separator rules of Windows or of every other system.
fn trim_on(path: &str, windows: bool) -> &str {
    let is_separator = |character: char| character == '/' || (windows && character == '\\');
    let trimmed = path.trim_end_matches(is_separator);
    if trimmed.is_empty() && path.starts_with(is_separator) {
        return &path[..1];
    }
    // Keep a Windows drive root absolute. Trimming `C:\\` to `C:` changes it into a
    // drive-relative path with different semantics.
    if windows
        && trimmed.len() == 2
        && trimmed.as_bytes()[1] == b':'
        && path
            .as_bytes()
            .get(2)
            .is_some_and(|byte| matches!(byte, b'/' | b'\\'))
    {
        return path;
    }
    trimmed
}

/// Whether two project keys are one spelling but for separators at the end, by the rules of
/// this system for local paths. A remote key never goes through those: a `\` that ends a name
/// on a Unix machine is part of the name.
fn same_spelling_on(a: &str, b: &str, windows: bool) -> bool {
    keys_equal_as_text(a, b).unwrap_or_else(|| trim_on(a, windows) == trim_on(b, windows))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn a_path_of_another_machine_is_never_looked_up_here() {
        let root = std::env::temp_dir().join(format!(
            "tsk-paths-elsewhere-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let (real, alias) = (root.join("real"), root.join("alias"));
        fs::create_dir_all(&real).expect("directory");
        symlink(&real, &alias).expect("alias");
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let (real, alias) = (text(&real), text(&alias));
        assert!(paths_equivalent(&real, &alias), "one directory here");

        let domain = DomainState::new();
        with_projects_elsewhere(true, || {
            let before = disk_lookups();
            assert!(!paths_equivalent(&real, &alias));
            assert!(!PathIdentityCache::default().equivalent(&real, &alias));
            assert!(paths_equivalent(&real, &format!("{real}/")));
            assert_eq!(
                resolve_project_path(&real, &domain, None),
                Err(ProjectResolveError::Unknown),
                "a directory of this machine is no project there"
            );
            assert_eq!(disk_lookups(), before);
        });
        assert!(paths_equivalent(&real, &alias), "back to this machine");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_neutral_key_is_text_and_names_only_a_project_the_board_has() {
        let key = neutral_project_key(Uuid::from_u128(7));
        assert_eq!(key, "tsk-proj://00000000-0000-0000-0000-000000000007");
        assert!(!is_local_project_path(&key) && !is_remote_project_key(&key));
        assert!(is_local_project_path("/w/app"));
        let mut domain = DomainState::new();
        let before = disk_lookups();
        assert!(paths_equivalent(&key, &format!("{key}/")));
        assert!(!paths_equivalent(&key, "/w/app"));
        let cache = PathIdentityCache::default();
        assert!(!cache.equivalent(&key, "/w/app"));
        assert_eq!(cache.identity_key(&key), key);
        let unknown = Err(ProjectResolveError::Unknown);
        assert_eq!(resolve_project_path(&key, &domain, None), unknown);
        let known = domain.add_neutral_project("App").expect("project");
        for token in [known.as_str(), "app"] {
            let found = resolve_project_path(token, &domain, None);
            assert_eq!(found.as_ref(), Ok(&known), "{token}");
        }
        assert_eq!(disk_lookups(), before);
    }

    /// Its key is no path, so the directory of its checkout has to lead back to it, or work there
    /// would start a second project.
    #[test]
    fn the_directory_of_a_checkout_is_its_project() {
        let root = std::env::temp_dir().join(format!(
            "tsk-checkout-project-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let (checkout, alias, own) = (root.join("app"), root.join("alias"), root.join("own"));
        fs::create_dir_all(&checkout).expect("checkout");
        fs::create_dir_all(&own).expect("own");
        symlink(&checkout, &alias).expect("alias");
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let (checkout, alias, own) = (text(&checkout), text(&alias), text(&own));
        let mut domain = DomainState::new();
        let key = domain.add_neutral_project("Shared").expect("project");
        let snapshot = |at: &str| InvocationSnapshot {
            default_scope: TaskScope::Project { path: at.into() },
            this_repo: Some(at.into()),
            title_prefill: None,
            provenance: crate::domain::ProvenanceOrigin::Capture,
        };
        let from = |domain: &DomainState, at: &str| {
            let mut snapshot = snapshot(at);
            adopt_stored_identity(&mut snapshot, domain);
            snapshot.default_scope
        };
        let in_project = |path: &str| TaskScope::Project { path: path.into() };
        assert_eq!(from(&domain, &checkout), in_project(&checkout), "not yet");

        assert_eq!(domain.add_checkout(&key, None, &checkout), Ok(true));
        for spelling in [&checkout, &alias, &format!("{checkout}/")] {
            let found = resolve_project_path(spelling, &domain, Some(&snapshot(spelling)));
            assert_eq!(found.as_ref(), Ok(&key), "{spelling}");
            let read = resolve_permissive_project_path(spelling, &domain, None);
            assert_eq!(read.as_ref(), Ok(&key), "{spelling}");
            assert_eq!(from(&domain, spelling), in_project(&key));
            let mut scope = in_project(spelling);
            adopt_checkout(&mut scope, &domain);
            assert_eq!(scope, in_project(&key));
        }
        let by_folder = resolve_project_path("app", &domain, Some(&snapshot(&checkout)));
        assert_eq!(by_folder.as_ref(), Ok(&key));

        // Any other directory, one that names a project of its own, and one of another machine
        // stay what they are.
        assert_eq!(resolve_project_path(&own, &domain, None), Ok(own.clone()));
        with_projects_elsewhere(true, || {
            let found = resolve_project_path(&checkout, &domain, None);
            assert_eq!(found, Err(ProjectResolveError::Unknown));
            let read = resolve_permissive_project_path(&checkout, &domain, None);
            assert_eq!(read.as_ref(), Ok(&checkout));
        });
        let origin = crate::domain::ProvenanceOrigin::Manual;
        let created = domain.create("t", None, in_project(&checkout), origin, None);
        created.expect("a task from before the checkout");
        let found = resolve_project_path(&checkout, &domain, None);
        assert_eq!(found.as_ref(), Ok(&checkout));
        let read = resolve_permissive_project_path(&alias, &domain, None);
        assert_eq!(read.as_ref(), Ok(&alias));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn path_identity_cache_preserves_root_and_refreshes_per_query() {
        let root = std::env::temp_dir().join(format!(
            "tsk-path-identities-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let first = root.join("first");
        let second = root.join("second");
        let alias = root.join("alias");
        fs::create_dir_all(&first).expect("first directory");
        fs::create_dir(&second).expect("second directory");
        let root_alias = root.join("root-alias");
        symlink("/", &root_alias).expect("root alias");
        symlink(&first, &alias).expect("first alias");

        let cache = PathIdentityCache::default();
        assert!(cache.equivalent("/", &root_alias.to_string_lossy()));
        assert!(!cache.equivalent(
            &root.join("missing").to_string_lossy(),
            &first.to_string_lossy()
        ));
        assert!(cache.equivalent(&alias.to_string_lossy(), &first.to_string_lossy()));

        // Two paths have one key exactly when they are equivalent.
        let mut paths: Vec<String> = [&first, &second, &alias, &root_alias, &root.join("missing")]
            .map(|path| path.to_string_lossy().into_owned())
            .into();
        paths.extend([format!("{}/", paths[0]), format!("{}/", paths[4])]);
        // The same path on another machine, and with another case there.
        paths.push(format!("tsk-env://vps-1{}", paths[0]));
        paths.push(format!("{}/", paths[7]));
        paths.push(
            paths[7]
                .to_uppercase()
                .replace("TSK-ENV://VPS-1", "tsk-env://vps-1"),
        );
        paths.extend(["/".to_string(), "legacy-name".to_string()]);
        for a in &paths {
            for b in &paths {
                let same = cache.identity_key(a) == cache.identity_key(b);
                assert_eq!(same, cache.equivalent(a, b), "{a} and {b}");
            }
        }

        fs::remove_file(&alias).expect("remove old alias");
        symlink(&second, &alias).expect("second alias");
        assert!(
            !cache.equivalent(&alias.to_string_lossy(), &second.to_string_lossy()),
            "one query keeps its original identity snapshot"
        );
        assert!(
            PathIdentityCache::default()
                .equivalent(&alias.to_string_lossy(), &second.to_string_lossy()),
            "a fresh query must observe the new alias target"
        );
        let _ = fs::remove_dir_all(root);
    }

    /// Many tasks in a few projects ask the disk once per path, and get the answer
    /// [`DomainState::is_hidden`] gives, aliases included.
    #[test]
    fn archived_projects_look_each_path_up_once_and_agree_with_the_domain() {
        let root = std::env::temp_dir().join(format!(
            "tsk-archived-projects-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let path = |name: &str| root.join(name).to_string_lossy().into_owned();
        for name in ["live", "filed-a", "filed-b"] {
            fs::create_dir_all(root.join(name)).expect("project directory");
        }
        symlink(root.join("filed-a"), root.join("alias")).expect("alias");
        let spellings = ["live", "filed-a", "filed-b", "alias", "missing"];
        let mut domain = DomainState::new();
        for index in 0..60 {
            domain
                .create(
                    "fixture",
                    None,
                    TaskScope::Project {
                        path: path(spellings[index % spellings.len()]),
                    },
                    crate::domain::ProvenanceOrigin::Manual,
                    None,
                )
                .expect("create");
        }
        for name in ["filed-a", "filed-b"] {
            assert_eq!(domain.archive_project(&path(name)), Ok(true));
        }

        let paths = domain.archived_projects();
        let archived = ArchivedProjects::new(&paths);
        let before = disk_lookups();
        let hidden: Vec<bool> = domain
            .tasks()
            .iter()
            .map(|task| archived.hides(task))
            .collect();
        assert!(
            disk_lookups() - before <= spellings.len(),
            "one lookup per path, not one per task: {}",
            disk_lookups() - before
        );
        for (task, hidden) in domain.tasks().iter().zip(hidden) {
            assert_eq!(hidden, domain.is_hidden(task), "{:?}", task.scope);
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn bare_project_names_resolve_once_or_refuse_unknown_and_ambiguous() {
        let mut domain = DomainState::new();
        for path in ["/a/Atlas", "/b/atlas"] {
            domain
                .create(
                    "fixture",
                    None,
                    TaskScope::Project { path: path.into() },
                    crate::domain::ProvenanceOrigin::Manual,
                    None,
                )
                .expect("create project fixture");
        }

        assert_eq!(
            resolve_project_path("missing", &domain, None),
            Err(ProjectResolveError::Unknown)
        );
        assert_eq!(
            resolve_project_path("ATLAS", &domain, None),
            Err(ProjectResolveError::Ambiguous(vec![
                "/a/Atlas".into(),
                "/b/atlas".into()
            ]))
        );
        let snapshot = InvocationSnapshot {
            default_scope: TaskScope::Global,
            this_repo: Some(PathBuf::from("/0/atlas")),
            title_prefill: None,
            provenance: crate::domain::ProvenanceOrigin::Capture,
        };
        assert_eq!(
            resolve_project_path("atlas", &domain, Some(&snapshot)),
            Err(ProjectResolveError::Ambiguous(vec![
                "/0/atlas".into(),
                "/a/Atlas".into(),
                "/b/atlas".into()
            ])),
            "ambiguous candidates stay sorted across stored and invocation sources"
        );
    }

    #[test]
    fn path_tokens_require_an_absolute_existing_directory() {
        let root = std::env::temp_dir().join(format!(
            "tsk-project-resolution-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let project = root.join("project");
        fs::create_dir_all(&project).expect("project directory");
        let missing = root.join("missing").to_string_lossy().into_owned();
        let domain = DomainState::new();

        assert_eq!(
            resolve_project_path("relative/project", &domain, None),
            Err(ProjectResolveError::NoDirectory("relative/project".into()))
        );
        assert_eq!(
            resolve_project_path(&missing, &domain, None),
            Err(ProjectResolveError::NoDirectory(missing))
        );
        assert_eq!(
            resolve_project_path(&project.to_string_lossy(), &domain, None),
            Ok(project.to_string_lossy().into_owned())
        );
        assert_eq!(
            expand_home_from("~/repo", Some(std::ffi::OsStr::new("/home/example"))),
            "/home/example/repo"
        );
        assert_eq!(
            expand_home_from("~//repo", Some(std::ffi::OsStr::new("/home/example"))),
            "/home/example/repo",
            "redundant separators must not replace the HOME prefix"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn equivalent_absolute_path_keeps_the_stored_project_spelling() {
        let root = std::env::temp_dir().join(format!(
            "tsk-project-alias-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let project = root.join("project");
        let stored_alias = root.join("z-alias");
        let invocation_alias = root.join("a-alias");
        fs::create_dir_all(&project).expect("project directory");
        symlink(&project, &stored_alias).expect("stored project alias");
        symlink(&project, &invocation_alias).expect("invocation project alias");
        let stored = stored_alias.to_string_lossy().into_owned();
        let invocation = invocation_alias.to_string_lossy().into_owned();
        let mut domain = DomainState::new();
        domain
            .create(
                "stored fixture",
                None,
                TaskScope::Project {
                    path: stored.clone(),
                },
                crate::domain::ProvenanceOrigin::Manual,
                None,
            )
            .expect("create stored project fixture");
        let snapshot = InvocationSnapshot {
            default_scope: TaskScope::Global,
            this_repo: Some(invocation_alias),
            title_prefill: None,
            provenance: crate::domain::ProvenanceOrigin::Capture,
        };

        assert_eq!(
            resolve_project_path(&project.to_string_lossy(), &domain, Some(&snapshot)),
            Ok(stored.clone()),
            "a stored identity wins over an equivalent invocation candidate"
        );

        domain
            .create(
                "second stored fixture",
                None,
                TaskScope::Project { path: invocation },
                crate::domain::ProvenanceOrigin::Manual,
                None,
            )
            .expect("create second stored project fixture");
        assert_eq!(
            resolve_project_path(&stored, &domain, Some(&snapshot)),
            Ok(stored),
            "an exact stored spelling wins among equivalent stored aliases"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn invocation_adopts_the_stored_spelling_of_an_aliased_project() {
        let root = std::env::temp_dir().join(format!(
            "tsk-project-adopt-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let project = root.join("project");
        let other = root.join("other");
        let alias = root.join("alias");
        fs::create_dir_all(&project).expect("project directory");
        fs::create_dir(&other).expect("other directory");
        symlink(&project, &alias).expect("stored alias");
        let stored = alias.to_string_lossy().into_owned();
        let mut domain = DomainState::new();
        domain
            .create(
                "stored fixture",
                None,
                TaskScope::Project {
                    path: stored.clone(),
                },
                crate::domain::ProvenanceOrigin::Manual,
                None,
            )
            .expect("create stored project fixture");

        let mut snapshot = InvocationSnapshot {
            default_scope: TaskScope::Project {
                path: project.to_string_lossy().into_owned(),
            },
            this_repo: Some(project.clone()),
            title_prefill: None,
            provenance: crate::domain::ProvenanceOrigin::Capture,
        };
        adopt_stored_identity(&mut snapshot, &domain);
        assert_eq!(
            snapshot.default_scope,
            TaskScope::Project {
                path: stored.clone()
            }
        );
        assert_eq!(
            snapshot.this_repo,
            Some(project.clone()),
            "the launch spelling stays a name candidate"
        );

        let mut fresh = InvocationSnapshot {
            default_scope: TaskScope::Project {
                path: other.to_string_lossy().into_owned(),
            },
            this_repo: Some(other.clone()),
            title_prefill: None,
            provenance: crate::domain::ProvenanceOrigin::Capture,
        };
        let before = fresh.clone();
        adopt_stored_identity(&mut fresh, &domain);
        assert_eq!(
            fresh, before,
            "a project with no stored alias keeps its spelling"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn bare_project_name_dedupes_equivalent_stored_and_invocation_aliases() {
        let root = std::env::temp_dir().join(format!(
            "tsk-project-bare-alias-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let project = root.join("project");
        let stored_parent = root.join("stored");
        let invocation_parent = root.join("invocation");
        fs::create_dir_all(&project).expect("project directory");
        fs::create_dir(&stored_parent).expect("stored parent");
        fs::create_dir(&invocation_parent).expect("invocation parent");
        let stored_alias = stored_parent.join("widget");
        let invocation_alias = invocation_parent.join("widget");
        symlink(&project, &stored_alias).expect("stored project alias");
        symlink(&project, &invocation_alias).expect("invocation project alias");
        let stored = stored_alias.to_string_lossy().into_owned();
        let mut domain = DomainState::new();
        domain
            .create(
                "stored fixture",
                None,
                TaskScope::Project {
                    path: stored.clone(),
                },
                crate::domain::ProvenanceOrigin::Manual,
                None,
            )
            .expect("create stored project fixture");
        let snapshot = InvocationSnapshot {
            default_scope: TaskScope::Global,
            this_repo: Some(invocation_alias),
            title_prefill: None,
            provenance: crate::domain::ProvenanceOrigin::Capture,
        };

        assert_eq!(
            resolve_project_path("widget", &domain, Some(&snapshot)),
            Ok(stored),
            "equivalent aliases are one project identity"
        );
        let _ = fs::remove_dir_all(root);
    }
}

/// Why a user-supplied project token cannot identify a capture destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectResolveError {
    /// A bare basename matches no known project.
    Unknown,
    /// A bare basename matches more than one known project, in sorted path order. A titled
    /// candidate reads `Title (path)`.
    Ambiguous(Vec<String>),
    /// A path token is relative or does not name an existing directory.
    NoDirectory(String),
}

impl ProjectResolveError {
    /// Human-facing refusal text. CLI callers add the stable `unknown-project` code.
    pub fn message(&self, token: &str) -> String {
        match self {
            Self::Unknown => format!("project {token} is not on the board"),
            Self::Ambiguous(paths) => {
                format!("project {token} is ambiguous: {}", paths.join(", "))
            }
            Self::NoDirectory(path) => format!("no directory at {path}"),
        }
    }
}

/// Resolve command-line project/global scope flags with the same default and basename
/// rules used by headless add.
pub fn resolve_flag_scope(
    project: Option<&str>,
    global: bool,
    domain: &DomainState,
    snapshot: &InvocationSnapshot,
) -> Result<TaskScope, ProjectResolveError> {
    match project {
        Some(project) => resolve_project_path(project, domain, Some(snapshot))
            .map(|path| TaskScope::Project { path }),
        None if global => Ok(TaskScope::Global),
        None => Ok(snapshot.default_scope.clone()),
    }
}

/// Resolve a project token against project titles, task, registered-project, and invocation
/// paths.
///
/// A project title matches first, ignoring case: titles are deliberate and unique.
/// Bare tokens must otherwise have one ASCII-case-insensitive basename match. Path tokens must be
/// absolute existing directories; `~/…` expands through `HOME`. An equivalent stored path
/// wins over a new spelling so capture never rewrites an existing project identity, and the
/// directory of a project's checkout is that project. A remote or
/// neutral key resolves only to itself, and only when the board already has that project. So does
/// a path of a board whose projects are on another machine.
pub fn resolve_project_path(
    token: &str,
    domain: &DomainState,
    snapshot: Option<&InvocationSnapshot>,
) -> Result<String, ProjectResolveError> {
    if let Some(resolved) = resolve_title(token, domain) {
        return resolved;
    }
    let candidates = project_candidates(domain, snapshot);
    if !is_local_project_path(token) {
        return candidates
            .preferred_equivalent(token)
            .ok_or(ProjectResolveError::Unknown);
    }
    if has_path_separator(token) || token == "~" {
        if projects_elsewhere() {
            return candidates
                .preferred_equivalent(token)
                .ok_or(ProjectResolveError::Unknown);
        }
        let expanded = expand_home(token);
        let path = Path::new(&expanded);
        if !path.is_absolute() || !is_local_directory(path) {
            return Err(ProjectResolveError::NoDirectory(expanded));
        }
        return Ok(candidates
            .preferred_equivalent(&expanded)
            .unwrap_or(expanded));
    }

    let matches = candidates.basename_matches(token);
    match matches.as_slice() {
        // A launch-repository match lands on the stored project it aliases, if any.
        [path] => Ok(stored_spelling(domain, path).unwrap_or_else(|| path.clone())),
        [] => Err(ProjectResolveError::Unknown),
        _ => Err(ProjectResolveError::Ambiguous(ambiguous_labels(
            domain, matches,
        ))),
    }
}

/// A title match decides the token: one project resolves, two or more (a title two writers
/// saved at once) refuse as ambiguous. `None` when no project carries the title.
fn resolve_title(token: &str, domain: &DomainState) -> Option<Result<String, ProjectResolveError>> {
    match domain.projects_with_title(token).as_slice() {
        [] => None,
        [path] => Some(Ok((*path).to_string())),
        paths => Some(Err(ProjectResolveError::Ambiguous(ambiguous_labels(
            domain,
            paths.iter().map(|path| path.to_string()).collect(),
        )))),
    }
}

/// Ambiguous candidates as a refusal lists them: a titled one as `Title (path)`.
fn ambiguous_labels(domain: &DomainState, paths: Vec<String>) -> Vec<String> {
    paths
        .into_iter()
        .map(|path| match domain.project_title(&path) {
            Some(title) => format!("{title} ({path})"),
            None => path,
        })
        .collect()
}

/// The stored spelling of a project equivalent to `path`, exact spelling first.
///
/// The OS reports a resolved cwd (`/private/tmp/repo` on macOS) while stored tasks keep
/// the spelling they were added with (`/tmp/repo`). Destinations go through this so an
/// alias never starts a second project; `None` when no stored project is equivalent.
pub fn stored_spelling(domain: &DomainState, path: &str) -> Option<String> {
    ProjectCandidates {
        domain,
        stored: stored_project_paths(domain),
        invocation: BTreeSet::new(),
    }
    .preferred_equivalent(path)
}

/// The project that has a checkout at `path` on this machine without being named by that path, as
/// a [neutral](neutral_project_key) one is. `None` for a board whose projects are on another
/// machine: its paths are not of this disk.
fn project_with_checkout(domain: &DomainState, path: &str) -> Option<String> {
    if projects_elsewhere() || !is_local_project_path(path) {
        return None;
    }
    domain.project_checked_out(None, path)
}

/// Rewrite a scope that is only read by, so the directory of a checkout means its project. Any
/// other path stays as it is spelled.
pub fn adopt_checkout(scope: &mut TaskScope, domain: &DomainState) {
    if let TaskScope::Project { path } = scope {
        if let Some(project) = checkout_of_no_other(domain, path) {
            *path = project;
        }
    }
}

/// [`project_with_checkout`], unless `path` names a project of its own.
fn checkout_of_no_other(domain: &DomainState, path: &str) -> Option<String> {
    let project = project_with_checkout(domain, path)?;
    let own = stored_project_paths(domain);
    (!archived_path_contains(&own, path)).then_some(project)
}

/// Rewrite an invocation's default destination to the stored project it aliases.
///
/// Only `default_scope` changes. `this_repo` keeps the launch spelling, because it is
/// also the "repository you launched from" name candidate: `-p alpha` from `/work/alpha`
/// must still resolve when the stored alias is `/links/beta`. A path with no stored
/// equivalent is left as-is, so a new project keeps the invocation spelling.
pub fn adopt_stored_identity(snapshot: &mut InvocationSnapshot, domain: &DomainState) {
    if let TaskScope::Project { path } = &mut snapshot.default_scope {
        if let Some(stored) = stored_spelling(domain, path) {
            *path = stored;
        }
    }
}

/// Resolve with the pre-T82 permissive rules used by read and project archive verbs.
/// Slash paths and bare names matching no project stay literal, so legacy relative
/// scopes and removed directories stay addressable, and only a checkout's directory reads as its
/// project. A bare name matching two or more
/// distinct projects refuses like `add` does, rather than silently matching nothing.
pub fn resolve_permissive_project_path(
    token: &str,
    domain: &DomainState,
    snapshot: Option<&InvocationSnapshot>,
) -> Result<String, ProjectResolveError> {
    if let Some(resolved) = resolve_title(token, domain) {
        return resolved;
    }
    if has_path_separator(token) {
        return Ok(checkout_of_no_other(domain, token).unwrap_or_else(|| token.to_string()));
    }
    let stored = stored_project_paths(domain);
    // A legacy bare scope (`atlas`) is addressable only by its own spelling, so an exact
    // stored match wins before a same-basename `/…/atlas` can make it ambiguous.
    if stored.contains(token) {
        return Ok(token.to_string());
    }
    let mut candidates = stored.clone();
    if let Some(snapshot) = snapshot {
        // Outside Git, the invocation directory was not historically a basename alias.
        if let TaskScope::Project { path } = &snapshot.default_scope {
            candidates.insert(path.clone());
            if let Some(this_repo) = snapshot.this_repo.as_deref() {
                candidates.insert(this_repo.to_string_lossy().into_owned());
            }
        }
    }
    // Stored spellings sort first among equivalents, so an alias collapses onto the
    // stored project rather than reading as an ambiguous second match.
    let mut ordered: Vec<String> = candidates
        .into_iter()
        .filter(|path| basename_matches(path, token))
        .collect();
    ordered.sort_by_key(|path| !stored.contains(path));
    let mut matches: Vec<String> = Vec::new();
    for path in ordered {
        if !matches.iter().any(|known| paths_equivalent(known, &path)) {
            matches.push(path);
        }
    }
    match matches.as_slice() {
        [path] => Ok(stored_spelling(domain, path).unwrap_or_else(|| path.clone())),
        [] => Ok(token.to_string()),
        _ => {
            matches.sort();
            Err(ProjectResolveError::Ambiguous(ambiguous_labels(
                domain, matches,
            )))
        }
    }
}

struct ProjectCandidates<'a> {
    domain: &'a DomainState,
    stored: BTreeSet<String>,
    invocation: BTreeSet<String>,
}

impl ProjectCandidates<'_> {
    fn preferred_equivalent(&self, path: &str) -> Option<String> {
        // Existing persisted identity wins over transient invocation spellings, a project named by
        // the path over one with a checkout there. Within each source, honor an exact spelling
        // before considering canonical aliases.
        Self::equivalent_in(&self.stored, path)
            .or_else(|| project_with_checkout(self.domain, path))
            .or_else(|| Self::equivalent_in(&self.invocation, path))
    }

    fn equivalent_in(candidates: &BTreeSet<String>, path: &str) -> Option<String> {
        if !is_local_project_path(path) && candidates.contains(path) {
            return Some(path.to_string());
        }
        if let Some(exact) = candidates
            .iter()
            .find(|candidate| same_spelling_on(candidate, path, cfg!(windows)))
        {
            return Some(exact.clone());
        }
        if let Some(equivalent) = candidates
            .iter()
            .find(|candidate| paths_equivalent(candidate, path))
        {
            return Some(equivalent.clone());
        }
        None
    }

    fn basename_matches(&self, token: &str) -> Vec<String> {
        let mut matches = Vec::<String>::new();
        for candidate in self.stored.iter().chain(&self.invocation) {
            if basename_matches(candidate, token)
                && !matches
                    .iter()
                    .any(|matched| paths_equivalent(matched, candidate))
            {
                matches.push(candidate.clone());
            }
        }
        matches.sort();
        matches
    }
}

fn project_candidates<'a>(
    domain: &'a DomainState,
    snapshot: Option<&InvocationSnapshot>,
) -> ProjectCandidates<'a> {
    let stored = stored_project_paths(domain);
    let mut invocation = BTreeSet::new();
    if let Some(snapshot) = snapshot {
        if let TaskScope::Project { path } = &snapshot.default_scope {
            invocation.insert(path.clone());
        }
        if let Some(this_repo) = snapshot.this_repo.as_deref() {
            invocation.insert(this_repo.to_string_lossy().into_owned());
        }
    }
    ProjectCandidates {
        domain,
        stored,
        invocation,
    }
}

fn stored_project_paths(domain: &DomainState) -> BTreeSet<String> {
    let mut paths = BTreeSet::new();
    for task in domain.tasks() {
        if let TaskScope::Project { path } = &task.scope {
            paths.insert(path.clone());
        }
    }
    // Archived projects keep resolvable names even when every task of theirs is hidden.
    paths.extend(domain.projects().keys().cloned());
    paths
}

fn basename_matches(path: &str, token: &str) -> bool {
    last_component(path).is_some_and(|basename| basename.eq_ignore_ascii_case(token))
}

pub fn expand_home(token: &str) -> String {
    let home = std::env::var_os("HOME").filter(|value| !value.is_empty());
    #[cfg(windows)]
    let home = home.or_else(|| std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()));
    expand_home_from(token, home.as_deref())
}

fn expand_home_from(token: &str, home: Option<&std::ffi::OsStr>) -> String {
    let remainder = if token == "~" {
        Some("")
    } else {
        token.strip_prefix("~/")
    };
    #[cfg(windows)]
    let remainder = remainder.or_else(|| token.strip_prefix("~\\"));
    let Some(remainder) = remainder else {
        return token.to_string();
    };
    let Some(home) = home else {
        return token.to_string();
    };
    let mut expanded = PathBuf::from(home);
    let remainder = remainder.trim_start_matches(is_path_separator);
    if !remainder.is_empty() {
        expanded.push(remainder);
    }
    expanded.to_string_lossy().into_owned()
}

/// One distinct label per scope (`None` is the desk): a titled project's title, else its
/// basename, widened to the shortest unique path suffix where names collide
/// (`site-a/wordpress/wp-content`). A title never widens: titles are unique.
pub fn distinct_scope_labels(
    scopes: impl IntoIterator<Item = Option<String>>,
    title_of: impl Fn(&str) -> Option<String>,
) -> BTreeMap<Option<String>, String> {
    let mut entries = Vec::new();
    let mut empty_projects = 0;
    for scope in scopes {
        if entries
            .iter()
            .any(|entry: &ScopeLabel| entry.scope == scope)
        {
            continue;
        }
        let empty_number = if scope.as_deref().is_some_and(|path| path.trim().is_empty()) {
            empty_projects += 1;
            empty_projects
        } else {
            0
        };
        let title = scope.as_deref().and_then(&title_of);
        entries.push(ScopeLabel::new(scope, empty_number, title));
    }

    loop {
        let mut labels = BTreeMap::<String, Vec<usize>>::new();
        for (index, entry) in entries.iter().enumerate() {
            labels
                .entry(crate::text::terminal_text(&entry.label()))
                .or_default()
                .push(index);
        }
        let duplicate_groups = labels
            .values()
            .filter(|indexes| indexes.len() > 1)
            .cloned()
            .collect::<Vec<_>>();
        if duplicate_groups.is_empty() {
            break;
        }

        let mut changed = false;
        for indexes in &duplicate_groups {
            for &index in indexes {
                changed |= entries[index].widen();
            }
        }
        if !changed {
            break;
        }
    }

    entries
        .into_iter()
        .map(|entry| {
            let label = entry.label();
            (entry.scope, label)
        })
        .collect()
}

struct ScopeLabel {
    scope: Option<String>,
    title: Option<String>,
    segments: Vec<String>,
    depth: usize,
    prefixed: bool,
    raw: bool,
    empty_number: usize,
}

impl ScopeLabel {
    fn new(scope: Option<String>, empty_number: usize, title: Option<String>) -> Self {
        let segments = scope
            .as_deref()
            .filter(|path| !path.trim().is_empty())
            .map(path_segments)
            .unwrap_or_default();
        Self {
            scope,
            title,
            depth: 1,
            segments,
            prefixed: false,
            raw: false,
            empty_number,
        }
    }

    fn label(&self) -> String {
        if let Some(title) = &self.title {
            return title.clone();
        }
        let mut label = match self.scope.as_deref() {
            None => "desk".into(),
            Some(path) if path.trim().is_empty() => {
                format!("project: <empty project {}>", self.empty_number)
            }
            Some(path) if self.raw => format!(
                "project: {}",
                serde_json::to_string(path).expect("scope path is serializable")
            ),
            Some(path) if self.segments.is_empty() => path.into(),
            Some(_) => {
                let start = self.segments.len().saturating_sub(self.depth);
                self.segments[start..].join("/")
            }
        };
        if self.prefixed && !self.raw {
            label = format!("project: {label}");
        }
        label
    }

    fn widen(&mut self) -> bool {
        if self.title.is_some()
            || self.scope.is_none()
            || self
                .scope
                .as_deref()
                .is_some_and(|path| path.trim().is_empty())
        {
            return false;
        }
        if self.depth < self.segments.len() {
            self.depth += 1;
            true
        } else if !self.prefixed {
            self.prefixed = true;
            true
        } else if !self.raw {
            self.raw = true;
            true
        } else {
            false
        }
    }
}

fn path_segments(path: &str) -> Vec<String> {
    path.split(separator_of(path))
        .filter(|segment| !segment.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod project_title_tests {
    use super::*;

    #[test]
    fn permissive_resolution_takes_a_title_first_and_labels_ambiguity() {
        let mut domain = DomainState::new();
        for path in ["/w/site-a/wp-content", "/w/site-b/wp-content", "/w/atlas"] {
            domain
                .create(
                    "seed",
                    None,
                    TaskScope::Project { path: path.into() },
                    crate::domain::ProvenanceOrigin::Manual,
                    None,
                )
                .expect("create");
        }
        domain
            .set_project_title("/w/site-b/wp-content", "Atlas")
            .expect("title");
        assert_eq!(
            resolve_permissive_project_path("atlas", &domain, None),
            Ok("/w/site-b/wp-content".to_string()),
            "the title beats /w/atlas's folder name"
        );
        assert_eq!(
            resolve_permissive_project_path("wp-content", &domain, None),
            Err(ProjectResolveError::Ambiguous(vec![
                "/w/site-a/wp-content".to_string(),
                "Atlas (/w/site-b/wp-content)".to_string(),
            ]))
        );
        assert_eq!(ProjectNames::untitled().name("/w/atlas/"), "atlas");

        let titles = domain.project_titles();
        let names = ProjectNames::new(&titles);
        assert_eq!(names.name("/w/site-b/wp-content"), "Atlas");
        assert_eq!(names.name("/w/site-a/wp-content"), "wp-content");
        // Two writers saving at once can both land one title: a name that matches both
        // refuses in either resolver instead of picking one.
        domain.restore_project_title("/w/site-a/wp-content", Some("atlas".into()));
        let both = Err(ProjectResolveError::Ambiguous(vec![
            "atlas (/w/site-a/wp-content)".to_string(),
            "Atlas (/w/site-b/wp-content)".to_string(),
        ]));
        assert_eq!(
            resolve_permissive_project_path("ATLAS", &domain, None),
            both
        );
        assert_eq!(resolve_project_path("atlas", &domain, None), both);
    }
}

#[cfg(test)]
mod portable_path_tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn windows_home_tokens_expand_with_either_separator() {
        let home = std::ffi::OsStr::new(r"C:\Users\example");
        assert_eq!(
            expand_home_from(r"~\code\app", Some(home)),
            PathBuf::from(home).join(r"code\app").to_string_lossy()
        );
        assert_eq!(
            expand_home_from("~/code/app", Some(home)),
            PathBuf::from(home).join("code/app").to_string_lossy()
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_drive_root_is_not_changed_to_a_drive_relative_path() {
        assert_eq!(trim(r"C:\"), r"C:\");
        assert!(basename_matches(r"C:\work\tsk\", "tsk"));
    }

    #[cfg(windows)]
    #[test]
    fn missing_windows_paths_compare_case_insensitively() {
        assert!(paths_equivalent(
            r"C:\Missing\RéPo\App",
            r"c:\missing\répo\app"
        ));
    }

    #[cfg(windows)]
    #[test]
    fn permissive_resolution_keeps_a_windows_path_literal() {
        let domain = DomainState::new();
        assert_eq!(
            resolve_permissive_project_path(r"C:\work\tsk", &domain, None),
            Ok(r"C:\work\tsk".to_string())
        );
    }

    fn domain_with_scopes(paths: &[&str]) -> DomainState {
        let mut domain = DomainState::new();
        for path in paths {
            domain
                .create(
                    "fixture",
                    None,
                    TaskScope::Project {
                        path: (*path).to_string(),
                    },
                    crate::domain::ProvenanceOrigin::Manual,
                    None,
                )
                .expect("create project fixture");
        }
        domain
    }

    #[test]
    fn permissive_resolution_keeps_a_legacy_bare_scope_addressable_beside_a_namesake() {
        let domain = domain_with_scopes(&["atlas", "/projects/tsk-missing-namesake/atlas"]);
        assert_eq!(
            resolve_permissive_project_path("atlas", &domain, None),
            Ok("atlas".to_string())
        );
    }

    #[test]
    fn permissive_resolution_refuses_a_basename_two_absolute_projects_share() {
        let domain = domain_with_scopes(&[
            "/projects/tsk-missing-b/atlas",
            "/projects/tsk-missing-a/atlas",
        ]);
        let error = resolve_permissive_project_path("atlas", &domain, None)
            .expect_err("two absolute namesakes are ambiguous");
        assert_eq!(
            error.message("atlas"),
            "project atlas is ambiguous: /projects/tsk-missing-a/atlas, /projects/tsk-missing-b/atlas"
        );
    }

    #[cfg(unix)]
    #[test]
    fn backslash_remains_a_literal_unix_filename_character() {
        assert_eq!(trim(r"/tmp/foo\"), r"/tmp/foo\");
        assert!(basename_matches(r"/tmp/foo\bar", r"foo\bar"));
        assert!(!has_path_separator(r"foo\bar"));
    }

    #[cfg(windows)]
    #[test]
    fn path_labels_split_windows_and_unix_separators() {
        assert_eq!(path_segments(r"C:\work\tsk"), ["C:", "work", "tsk"]);
        assert_eq!(path_segments("/work/tsk"), ["work", "tsk"]);
    }

    #[cfg(unix)]
    #[test]
    fn path_labels_keep_a_literal_unix_backslash() {
        assert_eq!(path_segments(r"/work/tsk\name"), ["work", r"tsk\name"]);
    }
}

#[cfg(test)]
mod remote_key_tests {
    use super::*;
    use crate::domain::ProvenanceOrigin;

    fn env(id: &str) -> EnvId {
        EnvId::parse(id).expect("env id")
    }

    fn key(id: &str, path: &str) -> String {
        remote_project_key(&env(id), path).expect("remote key")
    }

    #[test]
    fn a_key_reads_back_as_the_environment_and_path_it_was_made_from() {
        for (path, written, read) in [
            ("/home/a/repo", "tsk-env://box/home/a/repo", "/home/a/repo"),
            (
                "/home/a/repo//",
                "tsk-env://box/home/a/repo",
                "/home/a/repo",
            ),
            ("/", "tsk-env://box/", "/"),
            (
                r"C:\work\repo\",
                r"tsk-env://box/C:\work\repo",
                r"C:\work\repo",
            ),
            ("C:/work", "tsk-env://box/C:/work", "C:/work"),
            (r"C:\", r"tsk-env://box/C:\", r"C:\"),
            (r"\\srv\share", r"tsk-env://box/\\srv\share", r"\\srv\share"),
        ] {
            let key = key("box", path);
            assert_eq!(key, written);
            assert!(is_remote_project_key(&key));
            assert_eq!(parse_remote_project_key(&key), Some((env("box"), read)));
        }
        // The last is a POSIX path that would read back as a Windows one.
        for path in ["", "repo", "~/repo", "/a\nb", "/C:/work"] {
            assert_eq!(remote_project_key(&env("box"), path), None, "{path:?}");
        }
        for key in ["/home/a", "tsk-env://", "tsk-env://box", "tsk-env://Box/a"] {
            assert_eq!(parse_remote_project_key(key), None, "{key}");
        }
    }

    /// A directory of this test's own, removed with it, and named so that no other project in
    /// the test shares its folder name.
    struct SharedDirectory(PathBuf);

    impl SharedDirectory {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "tsk-remote-keys-{}-{}",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            // Not `create_dir_all`: a directory that was already there is not ours to remove.
            std::fs::create_dir(&root).expect("own root");
            std::fs::create_dir(root.join("shared")).expect("shared directory");
            Self(root)
        }

        fn path(&self) -> String {
            self.0.join("shared").to_string_lossy().into_owned()
        }
    }

    impl Drop for SharedDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn remote_keys_never_reach_the_local_disk() {
        // It exists here, and the same path is a project on another machine.
        let directory = SharedDirectory::new();
        let here = directory.path();
        let there = key("box", &here);
        let windows = key("win", r"C:\work\Api");
        let mut domain = DomainState::new();
        for path in [&there, &windows] {
            domain
                .create(
                    "remote",
                    None,
                    TaskScope::Project { path: path.clone() },
                    ProvenanceOrigin::Manual,
                    None,
                )
                .expect("create");
        }

        let before = disk_lookups();
        // Either side remote is enough, in either order.
        assert!(paths_equivalent(&there, &format!("{there}/")));
        for (a, b) in [
            (&there, &here),
            (&here, &there),
            (&there, &windows),
            (&windows, &windows.to_lowercase()),
        ] {
            assert!(!paths_equivalent(a, b), "{a} {b}");
            assert!(!PathIdentityCache::default().equivalent(a, b), "{a} {b}");
        }
        assert!(PathIdentityCache::default().equivalent(&there, &there));

        for key in [&there, &windows] {
            assert_eq!(resolve_project_path(key, &domain, None), Ok(key.clone()));
            assert_eq!(
                resolve_permissive_project_path(key, &domain, None),
                Ok(key.clone())
            );
            assert_eq!(stored_spelling(&domain, key), Some(key.clone()));
        }
        assert_eq!(
            resolve_project_path(&key("box", "/no/such"), &domain, None),
            Err(ProjectResolveError::Unknown)
        );
        assert_eq!(
            resolve_project_path("api", &domain, None),
            Ok(windows.clone()),
            "the folder name is split by the remote machine's separator"
        );

        assert_eq!(domain.archive_project(&there), Ok(true));
        assert!(domain.is_project_archived(&there));
        assert!(!domain.is_project_archived(&here));
        let archived = domain.archived_projects();
        let archived = ArchivedProjects::new(&archived);
        assert!(archived.contains(&there) && !archived.contains(&here));
        domain
            .set_project_title(&windows, "Api box")
            .expect("title");
        let titles = domain.project_titles();
        let names = ProjectNames::new(&titles);
        assert_eq!(names.name(&windows), "Api box");
        assert_eq!(names.title(&there), None);
        assert_eq!(disk_lookups(), before, "no key was looked up on this disk");

        // The counter does see a local path, so the zero above means something.
        assert_eq!(resolve_project_path(&here, &domain, None), Ok(here.clone()));
        assert!(disk_lookups() > before);
    }

    /// `/srv/api` and a directory whose name ends in a backslash, on one Unix machine.
    #[test]
    fn a_trailing_backslash_tells_two_unix_projects_apart_on_every_host() {
        let plain = key("box", "/srv/api");
        let slashed = key("box", r"/srv/api\");
        assert_eq!(slashed, r"tsk-env://box/srv/api\");
        for windows in [false, true] {
            assert!(!same_spelling_on(&plain, &slashed, windows), "{windows}");
            assert!(!same_spelling_on(&slashed, &plain, windows), "{windows}");
            assert!(same_spelling_on(&slashed, &format!("{slashed}/"), windows));
        }
        // The rule a remote key is kept from.
        assert!(same_spelling_on(r"D:\srv\api", r"D:\srv\api\", true));
        assert!(!same_spelling_on("/srv/api", r"/srv/api\", false));

        let domain = DomainState::new();
        let candidates = |stored: &[&String]| ProjectCandidates {
            domain: &domain,
            stored: stored.iter().map(|key| key.to_string()).collect(),
            invocation: BTreeSet::new(),
        };
        let before = disk_lookups();
        for (asked, other) in [(&plain, &slashed), (&slashed, &plain)] {
            assert_eq!(candidates(&[other]).preferred_equivalent(asked), None);
            assert_eq!(
                candidates(&[&plain, &slashed]).preferred_equivalent(asked),
                Some(asked.clone())
            );
        }
        // An exact spelling wins over an equivalent one that sorts first.
        let ending = format!("{plain}/");
        assert_eq!(
            candidates(&[&plain, &ending]).preferred_equivalent(&ending),
            Some(ending.clone())
        );
        assert_eq!(disk_lookups(), before);
    }

    #[test]
    fn a_remote_key_shows_its_folder_name_and_widens_like_a_path() {
        let windows = key("win", r"C:\work\repo");
        assert_eq!(project_basename(&windows), "repo");
        assert_eq!(project_basename(&key("box", r"/srv/a\b")), r"a\b");
        let labels = distinct_scope_labels(
            [Some(windows.clone()), Some(key("box", "/srv/repo"))],
            |_| None,
        );
        assert_eq!(labels[&Some(windows)], "work/repo");
    }
}
