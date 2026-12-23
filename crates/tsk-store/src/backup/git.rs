//! Git subprocess helpers, credential-helper login isolation, clone sync, push, and gc.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use crate::fsperm;

use super::config::Target;
use super::machine::Machine;
use super::redact::{percent_decoded, scheme_token, shown_location, without_credentials};
use super::run::{Payload, RunOutcome, Summary};
use super::{human_time, unix_secs};

/// Clones of git targets, one directory per target.
pub(super) const REPOS_DIR: &str = "backup-repos";
const GIT_TIMEOUT: Duration = Duration::from_secs(120);
/// A lock file in a clone this old belongs to a git that is gone. Git holds one for the moment
/// it writes a ref, the index or the config, never across the network, and tsk stops every
/// call at [`GIT_TIMEOUT`]; only a stopped or crashed git leaves one behind.
pub(super) const STALE_LOCK_AGE: Duration = Duration::from_secs(10 * 60);
/// Pushes a backup tries before recording the rejection as the target's error. Each retry
/// fetches and rebuilds the commit on the new remote head: a machine writes only its own
/// directory, so the rebuild is the conflict-free rebase.
const PUSH_ATTEMPTS: usize = 3;

pub(super) fn backup_to_git(
    state_dir: &Path,
    target: &Target,
    machine: &Machine,
    copy: &Payload<'_>,
    now: SystemTime,
    optimistic: bool,
) -> Result<RunOutcome, String> {
    // An optimistic first push: a clone that has already seen its branch pushes without
    // fetching, and only a push another machine raced fetches and rebuilds. That first,
    // unfetched push is not one of the `PUSH_ATTEMPTS`.
    let fetch = if optimistic {
        Fetch::WhenUnseen
    } else {
        Fetch::Always
    };
    let clone = sync_clone(state_dir, target, fetch)?;
    let base = format!("machines/{}", machine.id);
    let relative = format!("{base}/tsk.json");
    let config_relative = format!("{base}/config.toml");
    let machine_relative = format!("{base}/machine.toml");
    let remote = format!("refs/remotes/origin/{}", clone.branch);
    let mut last_error = String::new();
    let mut rejected = 0;
    let mut current = clone.fetched;
    for attempt in 0.. {
        let has_remote = if attempt == 0 {
            clone.tracked
        } else {
            current = true;
            remote_git_ok(&clone, &["fetch", "--quiet", "--prune", "origin"])?;
            git(&clone.dir, &["rev-parse", "--verify", "--quiet", &remote])?
                .status
                .success()
        };
        if has_remote {
            git_ok(
                &clone.dir,
                &["checkout", "--quiet", "-f", "-B", &clone.branch, &remote],
            )?;
        } else {
            git_ok(
                &clone.dir,
                &[
                    "symbolic-ref",
                    "HEAD",
                    &format!("refs/heads/{}", clone.branch),
                ],
            )?;
        }
        write_in_clone(&clone.dir, &relative, copy.store)?;
        let mut paths = vec![relative.as_str()];
        if let Some(config) = copy.config {
            write_in_clone(&clone.dir, &config_relative, config)?;
            paths.push(&config_relative);
        }
        write_in_clone(&clone.dir, &machine_relative, copy.machine_toml.as_bytes())?;
        paths.push(&machine_relative);
        let mut add = vec!["add", "--"];
        add.extend_from_slice(&paths);
        git_ok(&clone.dir, &add)?;
        let staged = git(
            &clone.dir,
            &[
                "diff",
                "--cached",
                "--quiet",
                "--",
                &relative,
                &config_relative,
                &machine_relative,
            ],
        )?;
        let committed = !staged.status.success();
        if committed {
            let message = commit_message(machine, &copy.summary, now);
            git_ok(
                &clone.dir,
                &[
                    "-c",
                    &format!("user.email=tsk@{}", machine.hostname),
                    "commit",
                    "--quiet",
                    "--no-verify",
                    "-m",
                    &message,
                ],
            )?;
        }
        // `checkout -B` put HEAD on the remote branch, so HEAD is ahead exactly when this run
        // committed. A branch the remote does not have yet may hold an earlier run's commit
        // whose push failed: it is ahead whenever it exists.
        let ahead = if has_remote {
            committed
        } else {
            git(&clone.dir, &["rev-parse", "--verify", "--quiet", "HEAD"])?
                .status
                .success()
        };
        if !ahead {
            return Ok(RunOutcome::UpToDate);
        }
        let push = remote_git(
            &clone,
            &[
                "push",
                "--quiet",
                "--no-verify",
                "origin",
                &format!("HEAD:refs/heads/{}", clone.branch),
            ],
        )?;
        if push.status.success() {
            return Ok(RunOutcome::Written(format!(
                "{} {relative}",
                shown_location(&target.location)
            )));
        }
        last_error = git_failure("push", &push);
        // Only a push another machine raced is worth another try; anything else (access,
        // a hook on the server) fails the same way again.
        let stderr = String::from_utf8_lossy(&push.stderr);
        let raced = [
            "non-fast-forward",
            "fetch first",
            "cannot lock ref",
            "reference already exists",
        ]
        .iter()
        .any(|sign| stderr.contains(sign));
        if !raced {
            return Err(last_error);
        }
        if current {
            rejected += 1;
            if rejected == PUSH_ATTEMPTS {
                break;
            }
        }
    }
    Err(format!(
        "push rejected {PUSH_ATTEMPTS} times (another machine kept pushing): {last_error}"
    ))
}

/// Let git repack the target's clone if it wants to (`gc --auto` with git's own threshold).
/// Only foreground runs (`tsk backup`, `add`, `setup`) call this, where the user is already
/// waiting; a failure only leaves loose objects for the next one.
pub(super) fn tidy_clone(state_dir: &Path, target: &Target) {
    let dir = repos_dir(state_dir).join(target.id());
    if dir.is_dir() {
        let _ = git(&dir, &["-c", "gc.auto=6700", "gc", "--auto", "--quiet"]);
    }
}

/// Pack the clone's loose objects into one new pack (`repack -d`, never `-a`), so its cost
/// stays proportional to the backups since the last pack, not to the clone's history. The
/// background path calls this every [`super::schedule::REPACK_EVERY`] backups; a failure retries then.
pub(super) fn pack_loose_objects(state_dir: &Path, target: &Target) {
    let dir = repos_dir(state_dir).join(target.id());
    if dir.is_dir() {
        let _ = git(&dir, &["repack", "-d", "-q"]);
    }
}

/// A backup commit's message: a readable subject, then `key: value` lines `tsk restore` reads.
fn commit_message(machine: &Machine, summary: &Summary, now: SystemTime) -> String {
    let mut message = format!(
        "tsk backup from {} at {}\n\nmachine: {}\nhostname: {}\ntsk: {}\n",
        machine.hostname,
        human_time(unix_secs(now)),
        machine.id,
        machine.hostname,
        env!("CARGO_PKG_VERSION")
    );
    if let Some(tasks) = summary.tasks {
        message.push_str(&format!("tasks: {tasks}\n"));
    }
    if let Some(format) = summary.format {
        message.push_str(&format!("format: {format}\n"));
    }
    message
}

/// Write `bytes` at `relative` inside `clone` without following a link: every component
/// below the clone must be a real directory (or, for the last, absent or a regular file),
/// and the file is written beside its name and renamed over it, which replaces a link itself
/// rather than its target. Checkouts already run with `core.symlinks=false`; this holds even
/// for a link some other git put in the work tree.
fn write_in_clone(clone: &Path, relative: &str, bytes: &[u8]) -> Result<(), String> {
    let components: Vec<&str> = relative.split('/').collect();
    let mut path = clone.to_path_buf();
    for (index, component) in components.iter().enumerate() {
        path.push(component);
        let last = index + 1 == components.len();
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(format!(
                    "refusing to write through a link at {relative} in the backup repository"
                ))
            }
            Ok(metadata) if !last && !metadata.is_dir() => {
                return Err(format!(
                    "{relative} in the backup repository is not a directory"
                ))
            }
            Ok(metadata) if last && !metadata.is_file() => {
                return Err(format!("{relative} in the backup repository is not a file"))
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if !last {
                    fs::create_dir(&path).map_err(|error| error.to_string())?;
                }
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    let tmp = path.with_file_name(format!(".tsk-backup.tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let result = (|| -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        drop(file);
        fs::rename(&tmp, &path)
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&tmp);
        return Err(error.to_string());
    }
    Ok(())
}

/// A git target's local clone and the branch backups go to. `tracked`: the clone has the
/// remote's copy of that branch (`refs/remotes/origin/<branch>`).
pub(super) struct GitClone {
    pub(super) dir: PathBuf,
    pub(super) branch: String,
    remote: Remote,
    tracked: bool,
    /// Cloned or fetched by this call: its refs are the remote's as of now.
    fetched: bool,
}

/// When [`sync_clone`] fetches an existing clone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fetch {
    Always,
    /// Only when the clone has not seen its branch on the remote yet; a backup's first push
    /// then goes out without a fetch, and a rejected one fetches before it retries.
    WhenUnseen,
}

/// Where target clones live, absolute: git runs with `-C` in one directory and is handed
/// paths for another, so a relative state directory would resolve twice.
pub(super) fn repos_dir(state_dir: &Path) -> PathBuf {
    let repos = state_dir.join(REPOS_DIR);
    std::path::absolute(&repos).unwrap_or(repos)
}

/// Clone the target under `backup-repos/<id>` the first time, fetch it after as `fetch`
/// says. The branch is the remote's default, or `main` for an empty repository.
pub(super) fn sync_clone(
    state_dir: &Path,
    target: &Target,
    fetch: Fetch,
) -> Result<GitClone, String> {
    let repos = repos_dir(state_dir);
    fsperm::ensure_private_dir(&repos).map_err(|error| error.to_string())?;
    let dir = repos.join(target.id());
    let remote = Remote::of(&target.location)?;
    let existed = dir.join(".git").is_dir();
    let mut fetched = !existed;
    if existed {
        remove_stale_locks(&dir.join(".git"));
        // Also rewrites a clone made before credentials stayed out of `.git/config`.
        git_ok(&dir, &["remote", "set-url", "origin", "--", &remote.url])?;
        if fetch == Fetch::Always {
            fetch_clone(&dir, &remote)?;
            fetched = true;
        }
    } else {
        let _ = fs::remove_dir_all(&dir);
        let mut command = remote_command(&repos, &remote);
        command
            .args([
                "clone",
                "--quiet",
                "--no-checkout",
                "--config",
                "core.symlinks=false",
                "--",
                &remote.url,
            ])
            .arg(&dir);
        let output = run_git(command, GIT_TIMEOUT)?;
        if !output.status.success() {
            let _ = fs::remove_dir_all(&dir);
            return Err(git_failure("clone", &output));
        }
    }
    let mut found = clone_branch(&dir);
    if existed && fetch == Fetch::WhenUnseen && !found.as_ref().is_some_and(|(_, seen)| *seen) {
        fetch_clone(&dir, &remote)?;
        fetched = true;
        found = clone_branch(&dir);
    }
    let (branch, tracked) = found.unwrap_or_else(|| ("main".to_string(), false));
    Ok(GitClone {
        dir,
        branch,
        remote,
        tracked,
        fetched,
    })
}

/// The target's clone as it already is, for reading: no network and no write. `None` without
/// a clone that holds a copy of the remote's branch.
pub(super) fn fetched_clone(state_dir: &Path, target: &Target) -> Option<GitClone> {
    let dir = repos_dir(state_dir).join(target.id());
    if !dir.join(".git").is_dir() {
        return None;
    }
    let (branch, tracked) = clone_branch(&dir)?;
    tracked.then_some(GitClone {
        dir,
        branch,
        remote: Remote::of(&target.location).ok()?,
        tracked,
        fetched: false,
    })
}

/// Remove the lock files a stopped git left in a clone: with one there, every later backup
/// fails. The caller holds the run lock, so no other tsk works in the clone, and
/// [`STALE_LOCK_AGE`] leaves alone a git that outlived the tsk that started it. No branch can
/// be named `*.lock`, so under `refs` the name is always a lock's.
fn remove_stale_locks(git_dir: &Path) {
    let mut pending = vec![(git_dir.to_path_buf(), false), (git_dir.join("refs"), true)];
    while let Some((directory, nested)) = pending.pop() {
        for entry in fs::read_dir(&directory).into_iter().flatten().flatten() {
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let path = entry.path();
            if metadata.is_dir() {
                if nested {
                    pending.push((path, true));
                }
            } else if path
                .extension()
                .is_some_and(|extension| extension == "lock")
                && metadata
                    .modified()
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .is_some_and(|age| age > STALE_LOCK_AGE)
            {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

fn fetch_clone(dir: &Path, remote: &Remote) -> Result<(), String> {
    let mut command = remote_command(dir, remote);
    command.args(["fetch", "--quiet", "--prune", "origin"]);
    let output = run_git(command, GIT_TIMEOUT)?;
    if output.status.success() {
        Ok(())
    } else {
        Err(git_failure("fetch", &output))
    }
}

/// The clone's `refs/remotes/origin/*`, each with the ref it points to when symbolic, from
/// one read. Unreadable refs read as none.
fn origin_refs(dir: &Path) -> Vec<(String, String)> {
    git_ok(
        dir,
        &[
            "for-each-ref",
            "--format=%(refname)%09%(symref)",
            "refs/remotes/origin/",
        ],
    )
    .map(|text| {
        text.lines()
            .map(|line| {
                let (name, symref) = line.split_once('\t').unwrap_or((line, ""));
                (name.to_string(), symref.to_string())
            })
            .collect()
    })
    .unwrap_or_default()
}

/// The branch backups go to, and whether the clone has the remote's copy of it: the
/// remote's default as the clone knows it (`origin/HEAD`, else `main` or `master`), from one
/// read of `refs/remotes/origin/*`. `None` when nothing names one.
fn clone_branch(dir: &Path) -> Option<(String, bool)> {
    let refs = origin_refs(dir);
    let has = |name: &str| {
        refs.iter()
            .any(|(reference, _)| *reference == format!("refs/remotes/origin/{name}"))
    };
    refs.iter()
        .find(|(reference, _)| reference == "refs/remotes/origin/HEAD")
        .and_then(|(_, symref)| symref.strip_prefix("refs/remotes/origin/"))
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .or_else(|| {
            ["main", "master"]
                .into_iter()
                .find(|name| has(name))
                .map(str::to_string)
        })
        // An empty remote: `git clone` set the clone's HEAD to the remote's unborn default
        // branch (`master` from a Git for Windows `init --bare`, `main` on GitHub), so the
        // first push lands where the remote's HEAD already points.
        .or_else(|| {
            git(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"])
                .ok()
                .filter(|output| output.status.success())
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
                .filter(|name| !name.is_empty())
        })
        .map(|name| {
            let seen = has(&name);
            (name, seen)
        })
}

/// Every git call a backup makes. It runs in a detached child with no terminal, so it must
/// never prompt and never depend on the user's global git setup: a fixed identity, no signing,
/// no hooks (an empty hooks directory), no interactive credential helper, and ssh in batch
/// mode unless the user chose their own `GIT_SSH_COMMAND`. A backup remote is not trusted to
/// plant links in the clone either: links are checked out as plain files.
pub(super) fn git_command(dir: &Path) -> Command {
    // `dir` is the repos directory or a clone inside it; the empty hooks directory lives there.
    let repos = if dir.file_name().is_some_and(|name| name == REPOS_DIR) {
        dir.to_path_buf()
    } else {
        dir.parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| dir.to_path_buf())
    };
    let hooks = repos.join(".no-hooks");
    let _ = fs::create_dir_all(&hooks);
    let mut command = crate::process::git_command(dir);
    for setting in [
        "core.symlinks=false".to_string(),
        "user.name=tsk".to_string(),
        "user.email=tsk@localhost".to_string(),
        "commit.gpgsign=false".to_string(),
        "tag.gpgsign=false".to_string(),
        format!("core.hooksPath={}", hooks.display()),
        "credential.interactive=never".to_string(),
        // A background run never stops for `gc --auto`: it can take seconds on a clone that
        // has collected thousands of backups. Foreground runs tidy instead (see
        // `tidy_clone`); a background run only packs new loose objects, every
        // `REPACK_EVERY` backups (see `pack_loose_objects`).
        "gc.auto=0".to_string(),
        "maintenance.auto=false".to_string(),
    ] {
        command.arg("-c").arg(setting);
    }
    #[cfg(test)]
    TEST_GIT.with(|test| {
        if let Some((config, _)) = test.borrow().as_ref() {
            for setting in config {
                command.arg("-c").arg(setting);
            }
        }
    });
    // Git's messages are matched (a raced push's "non-fast-forward"), so they must not be
    // translated.
    command.env("LC_ALL", "C");
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        command.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
    command
}

/// A shell credential helper that answers only for the target's host, with the user name and
/// password [`remote_command`] puts in its environment. It holds no secret itself: git's
/// command line is visible to every local user, its environment is not.
const CREDENTIAL_HELPER: &str = "!f() { test \"$1\" = get || return 0; h=; while IFS= read -r l; do case $l in host=*) h=${l#host=};; esac; done; if test \"$h\" = \"$TSK_BACKUP_HOST\"; then printf 'username=%s\\npassword=%s\\n' \"$TSK_BACKUP_USERNAME\" \"$TSK_BACKUP_PASSWORD\"; fi; }; f";

/// How git reaches a target: its URL without credentials, and the login the URL held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Remote {
    pub(super) url: String,
    pub(super) login: Option<Login>,
}

/// The user name and password of an http(s) URL, percent-decoded as git reads them, and the
/// host (with its port) they belong to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Login {
    pub(super) host: String,
    pub(super) username: String,
    pub(super) password: String,
}

impl Remote {
    /// A bare `https://TOKEN@host` logs in as `TOKEN` with an empty password, as git would.
    /// An ssh password is dropped: ssh never takes one from git. A login holding a line break
    /// or NUL is refused: git's credential protocol is line based, so the rest of it would
    /// read as another field or land in git's error message.
    pub(super) fn of(location: &str) -> Result<Self, String> {
        let Some(url) = without_credentials(location) else {
            return Ok(Self {
                url: location.to_string(),
                login: None,
            });
        };
        let login = location.split_once("://").and_then(|(scheme, rest)| {
            // The same scheme token [`super::redact`] reads, so a URL it strips keeps its login.
            let scheme = scheme_token(scheme);
            let http = scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https");
            let authority = rest.split(['/', '?', '#']).next()?;
            let (userinfo, host) = authority.rsplit_once('@')?;
            let (username, password) = userinfo.split_once(':').unwrap_or((userinfo, ""));
            (http && !userinfo.is_empty()).then(|| Login {
                host: host.to_string(),
                username: percent_decoded(username),
                password: percent_decoded(password),
            })
        });
        if login.as_ref().is_some_and(|login| {
            [&login.username, &login.password]
                .iter()
                .any(|part| part.contains(['\n', '\r', '\0']))
        }) {
            return Err(
                "the user name or password in the backup URL holds a line break or NUL, which git cannot take"
                    .into(),
            );
        }
        Ok(Self { url, login })
    }
}

/// [`git_command`] for a call that reaches `remote`. A login goes to git through
/// [`CREDENTIAL_HELPER`] and the environment, never the command line or the clone's
/// `.git/config`, and is the only helper git asks: the user's own helpers would offer
/// another account's login first, or store this one. Without a login the user's helpers
/// answer as usual.
pub(super) fn remote_command(dir: &Path, remote: &Remote) -> Command {
    let mut command = git_command(dir);
    if let Some(login) = &remote.login {
        command
            .args(["-c", "credential.helper="])
            .arg("-c")
            .arg(format!("credential.helper={CREDENTIAL_HELPER}"))
            .env("TSK_BACKUP_HOST", &login.host)
            .env("TSK_BACKUP_USERNAME", &login.username)
            .env("TSK_BACKUP_PASSWORD", &login.password);
    }
    command
}

/// `-c` settings a test adds to every git call, and each call's arguments.
#[cfg(test)]
type TestGit = (Vec<String>, Vec<Vec<String>>);

#[cfg(test)]
thread_local! {
    /// Set by a test for git calls on its own thread.
    pub(super) static TEST_GIT: std::cell::RefCell<Option<TestGit>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn run_git(command: Command, timeout: Duration) -> Result<std::process::Output, String> {
    run_git_up_to(command, timeout, crate::process::OUTPUT_LIMIT)
}

/// [`run_git`] keeping up to `limit` bytes of output.
fn run_git_up_to(
    mut command: Command,
    timeout: Duration,
    limit: usize,
) -> Result<std::process::Output, String> {
    #[cfg(test)]
    TEST_GIT.with(|test| {
        if let Some((_, calls)) = test.borrow_mut().as_mut() {
            calls.push(
                command
                    .get_args()
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect(),
            );
        }
    });
    crate::process::output_up_to(&mut command, "git", timeout, limit)
}

pub(super) fn git(dir: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    let mut command = git_command(dir);
    command.args(args);
    run_git(command, GIT_TIMEOUT)
}

pub(super) fn git_ok(dir: &Path, args: &[&str]) -> Result<String, String> {
    checked(args, git(dir, args)?)
}

/// [`git_ok`] for an answer that may pass [`crate::process::OUTPUT_LIMIT`], up to `limit`.
pub(super) fn git_ok_up_to(dir: &Path, args: &[&str], limit: usize) -> Result<String, String> {
    let mut command = git_command(dir);
    command.args(args);
    checked(args, run_git_up_to(command, GIT_TIMEOUT, limit)?)
}

/// The bytes of the file `spec` (`<commit>:<path>`) names, whatever its size. Git says the
/// size first, and that is all the call may print: a store grows for years, so no fixed limit
/// may stand between a backup and its restore.
pub(super) fn read_blob(dir: &Path, spec: &str) -> Result<Vec<u8>, String> {
    let size = git_ok(dir, &["cat-file", "-s", spec])?;
    let size: usize = size
        .trim()
        .parse()
        .map_err(|_| format!("git gave no size for {spec}"))?;
    let mut command = git_command(dir);
    command.args(["cat-file", "blob", spec]);
    let limit = size.max(crate::process::OUTPUT_LIMIT);
    let output = run_git_up_to(command, GIT_TIMEOUT, limit)?;
    if !output.status.success() {
        return Err(git_failure("cat-file", &output));
    }
    Ok(output.stdout)
}

/// [`git`] on `clone` for a call that reaches its remote (see [`remote_command`]).
fn remote_git(clone: &GitClone, args: &[&str]) -> Result<std::process::Output, String> {
    let mut command = remote_command(&clone.dir, &clone.remote);
    command.args(args);
    run_git(command, GIT_TIMEOUT)
}

fn remote_git_ok(clone: &GitClone, args: &[&str]) -> Result<String, String> {
    checked(args, remote_git(clone, args)?)
}

fn checked(args: &[&str], output: std::process::Output) -> Result<String, String> {
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(git_failure(args.first().copied().unwrap_or("git"), &output))
    }
}

pub(super) fn git_failure(verb: &str, output: &std::process::Output) -> String {
    // Git's whole message (its last few lines when long): one line alone can be a fragment.
    let stderr = String::from_utf8_lossy(&output.stderr);
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let detail = if lines.is_empty() {
        "no error output".to_string()
    } else {
        lines[lines.len().saturating_sub(4)..].join(" / ")
    };
    format!("git {verb} failed: {detail}")
}
