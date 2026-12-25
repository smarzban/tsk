//! Machine identity, restorable version listing, repository inspection, and version reads.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::domain::EnvId;
use crate::fsperm;

use super::config::{load_targets, Target};
use super::git::{fetched_clone, git, git_ok, git_ok_up_to, read_blob, sync_clone, Fetch};
use super::redact::{shown_location, target_error};
use super::schedule::with_run_lock;
use super::{fnv1a, GIT_VERSIONS_SHOWN};

/// This machine's id, generated once.
pub(super) const MACHINE_ID_FILE: &str = "machine-id";

/// Commits one `git log` call lists: a history grows with every save, so it is read in pages
/// rather than in one answer that would pass any output limit in the end.
const LOG_PAGE: usize = 10_000;
/// Most bytes one page may print: over 6 KB a commit, where a backup's own take about 200.
const LOG_PAGE_LIMIT: usize = 64 * 1024 * 1024;

/// Every listed version, and each target that could not be reached or read with why. A target
/// out of reach can be in both: its versions are then those fetched before.
pub type Listing = (Vec<Version>, Vec<(Target, String)>);

/// This machine as a backup names it: the directory key and the name people read.
pub(super) struct Machine {
    pub(super) id: String,
    pub(super) hostname: String,
}

/// One restorable copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// Short id `tsk restore <id>` takes.
    pub id: String,
    /// Unix seconds the copy was made.
    pub at: u64,
    /// The host name the backup's commit records (the machine id's start when it has none).
    pub machine: String,
    /// The machine id: the directory under `machines/` the version came from.
    pub machine_id: String,
    /// The target's URL or path, as [`shown_location`] shows it.
    pub target: String,
    /// Tasks in the copy (notices and deleted tasks excluded); `None` when unreadable.
    pub tasks: Option<usize>,
    /// Orders versions made in the same second: the commit's place in history (newer is
    /// higher).
    order: u32,
    source: Source,
}

/// Where a version lives: a file at a commit of a target's clone.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Source {
    dir: PathBuf,
    commit: String,
    path: String,
    /// The target the clone belongs to, so a failed read is reported as [`target_error`].
    target: Target,
}

/// Every version on every target, newest first, plus a failure per target that could not be
/// read. A git target lists [`GIT_VERSIONS_SHOWN`] versions per machine unless `all`.
pub fn list_versions(state_dir: &Path, all: bool) -> Result<Listing, String> {
    let targets = load_targets(state_dir)?;
    let mut versions = Vec::new();
    let mut failures = Vec::new();
    for target in targets {
        // The clone is shared with backup runs: never fetch it under one.
        let listed = with_run_lock(state_dir, true, || {
            Ok(git_versions(state_dir, &target, all))
        })
        .map_err(|error| error.to_string())
        .and_then(|listed| listed);
        let failure = match listed {
            Ok((found, unreachable)) => {
                versions.extend(found);
                unreachable
            }
            Err(error) => Some(error),
        };
        if let Some(error) = failure {
            let error = target_error(&target, error);
            failures.push((target, error));
        }
    }
    versions.sort_by(|a, b| {
        (b.at, b.order)
            .cmp(&(a.at, a.order))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok((versions, failures))
}

/// One target's versions and, when they are only those fetched before, why the target could
/// not be reached now.
fn git_versions(
    state_dir: &Path,
    target: &Target,
    all: bool,
) -> Result<(Vec<Version>, Option<String>), String> {
    let (clone, unreachable) = match sync_clone(state_dir, target, Fetch::Always) {
        Ok(clone) => (clone, None),
        // The clone holds every version fetched before, and no network is needed to restore one.
        Err(error) => match fetched_clone(state_dir, target) {
            Some(clone) => (
                clone,
                Some(format!("{error}; using the versions fetched before")),
            ),
            None => return Err(error),
        },
    };
    let remote = format!("refs/remotes/origin/{}", clone.branch);
    let tip = git(&clone.dir, &["rev-parse", "--verify", "--quiet", &remote])?;
    if !tip.status.success() {
        return Ok((Vec::new(), unreachable));
    }
    let tip = String::from_utf8_lossy(&tip.stdout).trim().to_string();
    let mut per_machine: BTreeMap<String, usize> = BTreeMap::new();
    let mut versions = Vec::new();
    // Newest first: the first record gets the highest order.
    let mut next_order = u32::MAX;
    backup_log(&clone.dir, &tip, LOG_PAGE, |record| {
        let order = next_order;
        next_order = next_order.saturating_sub(1);
        let Some((head, rest)) = record.split_once('\u{2}') else {
            return;
        };
        let Some((message, names)) = rest.split_once('\u{3}') else {
            return;
        };
        let Some((commit, time)) = head.trim().split_once(' ') else {
            return;
        };
        let Ok(at) = time.trim().parse::<u64>() else {
            return;
        };
        let field = |key: &str| {
            message.lines().find_map(|line| {
                line.strip_prefix(key)
                    .and_then(|rest| rest.strip_prefix(':'))
                    .map(|value| value.trim().to_string())
            })
        };
        let hostname = field("hostname");
        let tasks = field("tasks").and_then(|count| count.parse().ok());
        for path in names.lines().map(str::trim) {
            let Some(machine) = path
                .strip_prefix("machines/")
                .and_then(|rest| rest.strip_suffix("/tsk.json"))
                .filter(|machine| is_machine_id(machine))
            else {
                continue;
            };
            let shown = per_machine.entry(machine.to_string()).or_default();
            if !all && *shown >= GIT_VERSIONS_SHOWN {
                continue;
            }
            *shown += 1;
            let source = Source {
                dir: clone.dir.clone(),
                commit: commit.to_string(),
                path: path.to_string(),
                target: target.clone(),
            };
            versions.push(Version {
                id: version_id(target, machine, commit),
                at,
                machine: hostname.clone().unwrap_or_else(|| machine_label(machine)),
                machine_id: machine.to_string(),
                target: shown_location(&target.location),
                tasks,
                order,
                source,
            });
        }
    })?;
    Ok((versions, unreachable))
}

/// Hand `each` every commit up to `tip` that touched `machines/`, newest first, reading `page`
/// commits a call and keeping no more than that in memory. Each record is `<hash> <time>`, then
/// between control characters the message, which carries the host name and task count, then the
/// files it changed.
pub(super) fn backup_log(
    dir: &Path,
    tip: &str,
    page: usize,
    mut each: impl FnMut(&str),
) -> Result<(), String> {
    for skipped in (0..).step_by(page) {
        let log = git_ok_up_to(
            dir,
            &[
                "log",
                "--format=%x01%H %ct%x02%B%x03",
                "--name-only",
                &format!("--max-count={page}"),
                &format!("--skip={skipped}"),
                tip,
                "--",
                "machines",
            ],
            LOG_PAGE_LIMIT,
        )?;
        let mut read = 0;
        for record in log
            .split('\u{1}')
            .filter(|record| !record.trim().is_empty())
        {
            each(record);
            read += 1;
        }
        if read < page {
            break;
        }
    }
    Ok(())
}

/// The git command that prints the `config.toml` backed up with `version`, for people.
/// `None` when the version has none.
pub fn version_config(version: &Version) -> Option<String> {
    let Source {
        dir, commit, path, ..
    } = &version.source;
    let config = format!("{}/config.toml", path.rsplit_once('/')?.0);
    let spec = format!("{commit}:{config}");
    git(dir, &["cat-file", "-e", &spec])
        .ok()
        .filter(|output| output.status.success())
        .map(|_| format!("git -C \"{}\" show {spec}", dir.display()))
}

/// What a repository holds, for `tsk backup setup` deciding whether to reuse it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepoContents {
    Empty,
    /// It has `machines/`: backups from tsk.
    Backups,
    /// Anything else: someone else's repository.
    Other,
}

/// Clone (or fetch) `location` the way a backup would and say what its default branch holds.
pub fn repo_contents(state_dir: &Path, location: &str) -> Result<RepoContents, String> {
    let target = Target::new(location.to_string());
    with_run_lock(state_dir, true, || {
        Ok((|| {
            let clone = sync_clone(state_dir, &target, Fetch::Always)?;
            let remote = format!("refs/remotes/origin/{}", clone.branch);
            if !git(&clone.dir, &["rev-parse", "--verify", "--quiet", &remote])?
                .status
                .success()
            {
                return Ok(RepoContents::Empty);
            }
            let names = git_ok(&clone.dir, &["ls-tree", "--name-only", &remote])?;
            let names: Vec<&str> = names
                .lines()
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .collect();
            Ok(if names.is_empty() {
                RepoContents::Empty
            } else if names.contains(&"machines") {
                RepoContents::Backups
            } else {
                RepoContents::Other
            })
        })())
    })
    .map_err(|error| error.to_string())
    .and_then(|contents| contents)
    .map_err(|error| target_error(&target, error))
}

/// The bytes of one listed version.
pub fn read_version(version: &Version) -> Result<Vec<u8>, String> {
    read_source(&version.source).map_err(|error| target_error(&version.source.target, error))
}

fn read_source(source: &Source) -> Result<Vec<u8>, String> {
    read_blob(&source.dir, &format!("{}:{}", source.commit, source.path))
}

fn version_id(target: &Target, machine: &str, key: &str) -> String {
    let seed = format!("{}\0{machine}\0{key}", target.key());
    format!("{:016x}", fnv1a(seed.as_bytes()))[..8].to_string()
}

/// This state directory's machine id, generated once and kept in `machine-id` (never in
/// `tsk.json`, so a restored store does not carry another machine's id).
pub fn machine_id(state_dir: &Path) -> io::Result<String> {
    machine_id_with(state_dir, &hostname())
}

pub(super) fn machine_id_with(state_dir: &Path, host: &str) -> io::Result<String> {
    let path = state_dir.join(MACHINE_ID_FILE);
    if let Some(id) = read_machine_id(&path) {
        return Ok(id);
    }
    fsperm::ensure_private_dir(state_dir)?;
    let id = new_machine_id(host);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(&path) {
        Ok(mut file) => {
            file.write_all(format!("{id}\n").as_bytes())?;
            fsperm::sync_file(&file)?;
            Ok(id)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => read_machine_id(&path)
            .ok_or_else(|| io::Error::other("machine-id is being written; try again")),
        Err(error) => Err(error),
    }
}

/// The environment this state directory is, once it has a machine id. Only looks: a board that
/// never needed an id does not get one from being asked.
pub fn known_env_id(state_dir: &Path) -> Option<EnvId> {
    EnvId::parse(&read_machine_id(&state_dir.join(MACHINE_ID_FILE))?).ok()
}

fn read_machine_id(path: &Path) -> Option<String> {
    let id = fs::read_to_string(path).ok()?.trim().to_string();
    is_machine_id(&id).then_some(id)
}

/// A new machine id, `<host>-<8 random hex>`: readable in the repository, and fixed once
/// written, so a later host rename never moves the folder. Ids written before this form (32
/// hex) are kept as they are.
pub(super) fn new_machine_id(host: &str) -> String {
    let mut label = String::new();
    for c in host.chars().take(32) {
        let c = if c.is_ascii_lowercase() || c.is_ascii_digit() {
            c
        } else {
            '-'
        };
        if c != '-' || (!label.is_empty() && !label.ends_with('-')) {
            label.push(c);
        }
    }
    let label = label.trim_end_matches('-');
    let label = if label.is_empty() { "machine" } else { label };
    let random = uuid::Uuid::new_v4().simple().to_string();
    format!("{label}-{}", &random[..8])
}

/// The shape of a machine id, and so of every `machines/<id>/` directory tsk lists: anything
/// else in a shared repository is skipped, since its name ends up in a printed command.
/// An environment id of at least 8 characters, which both id forms satisfy.
pub(super) fn is_machine_id(id: &str) -> bool {
    id.len() >= 8 && EnvId::parse(id).is_ok()
}

/// How a version names its machine when the commit carries no host name: the readable id
/// itself, or the first 8 characters of an old 32-hex one.
pub(super) fn machine_label(id: &str) -> String {
    if id.contains('-') {
        id.to_string()
    } else {
        id.chars().take(8).collect()
    }
}

/// The host name's first label, lowercased, as letters, digits, and hyphens.
pub fn hostname() -> String {
    let raw = raw_hostname().unwrap_or_default();
    let label = raw.split('.').next().unwrap_or_default().to_lowercase();
    let cleaned: String = label
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .take(32)
        .collect();
    let cleaned = cleaned.trim_matches('-').to_string();
    if cleaned.is_empty() {
        "machine".to_string()
    } else {
        cleaned
    }
}

#[cfg(unix)]
fn raw_hostname() -> Option<String> {
    let mut buffer = [0u8; 256];
    // SAFETY: the buffer is writable for its full length, which is what we pass.
    let result = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    if result != 0 {
        return None;
    }
    let end = buffer
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(buffer.len());
    String::from_utf8(buffer[..end].to_vec()).ok()
}

#[cfg(not(unix))]
fn raw_hostname() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}
