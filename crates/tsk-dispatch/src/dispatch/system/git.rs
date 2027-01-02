//! Real git repository, worktree, branch, and cleanup-inspection operations.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::domain::Dispatch;

use super::super::{
    batch::RepoProbeCache,
    claim::{ListedWorktree, WorktreeBy},
    cleanup::{
        BranchDeletion, BranchRetentionReason, CleanupInspection, MergeVerdict, RemovalState,
    },
    host::{herdr_worktree_directory, worktree_path},
    HostKind, SystemDispatchHost,
};
use super::{herdr::command_failure, platform::restore_checked_aside, REMOVAL_TIMEOUT};

/// Cleanup metadata queries (full untracked-file status, merge-base ancestry) read a real
/// checkout rather than a quick plumbing ref, so git_base's 250ms metadata deadline false-times
/// out on an ordinarily slow repo. Bounded finitely so an unusually stuck repo still converges
/// instead of hanging a `tsk clean`.
pub(in crate::dispatch) const CLEANUP_QUERY_TIMEOUT: Duration = Duration::from_secs(10);

#[cfg(debug_assertions)]
thread_local! {
    static TEST_CLEANUP_QUERY_TIMEOUT: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

/// Restores the calling thread's cleanup query timeout on drop.
#[doc(hidden)]
pub struct CleanupQueryTimeoutGuard {
    #[cfg(debug_assertions)]
    previous: Option<Duration>,
}

impl Drop for CleanupQueryTimeoutGuard {
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        TEST_CLEANUP_QUERY_TIMEOUT.with(|slot| slot.set(self.previous));
    }
}

/// Test hook: override [`CLEANUP_QUERY_TIMEOUT`] on the calling thread only (debug builds).
/// Release builds compile this to a no-op and always enforce the shipped 10s constant.
#[doc(hidden)]
pub fn cleanup_query_timeout_guard(timeout: Duration) -> CleanupQueryTimeoutGuard {
    #[cfg(debug_assertions)]
    {
        let previous = TEST_CLEANUP_QUERY_TIMEOUT.with(|slot| slot.replace(Some(timeout)));
        CleanupQueryTimeoutGuard { previous }
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = timeout;
        CleanupQueryTimeoutGuard {}
    }
}

fn cleanup_query_timeout() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(timeout) = TEST_CLEANUP_QUERY_TIMEOUT.with(std::cell::Cell::get) {
        return timeout;
    }
    CLEANUP_QUERY_TIMEOUT
}

#[cfg(test)]
thread_local! {
    /// Unit tests inject a deterministic timeout on one `cleanup_query` git subcommand without
    /// racing real fast git child exits against a zero deadline.
    static FORCE_CLEANUP_QUERY_TIMEOUT_ON: std::cell::Cell<Option<&'static str>> =
        const { std::cell::Cell::new(None) };
}

/// Dedicated timeout for cleanup's worktree listings, full untracked-file status and
/// ancestry checks, which can exceed the short board metadata deadline.
pub(super) fn cleanup_query(project: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    #[cfg(test)]
    if let Some(subcommand) = FORCE_CLEANUP_QUERY_TIMEOUT_ON.with(std::cell::Cell::get) {
        if args.first() == Some(&subcommand) {
            return Err("git timed out".into());
        }
    }
    crate::git_base::git_process_output_timeout(project, args, cleanup_query_timeout())
}

pub(super) fn cleanup_inspection_error(operation: &str, error: String) -> String {
    if error == "git timed out" {
        format!(
            "Git {operation} timed out after {}s; cleanup refused before removal",
            CLEANUP_QUERY_TIMEOUT.as_secs()
        )
    } else {
        error
    }
}

pub(in crate::dispatch) fn canonical_cleanup_path(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err("recorded worktree path is not absolute".into());
    }
    if path.exists() {
        return path
            .canonicalize()
            .map_err(|error| format!("could not resolve {}: {error}", path.display()));
    }
    let parent = path
        .parent()
        .ok_or_else(|| "recorded worktree has no parent".to_string())?
        .canonicalize()
        .map_err(|error| format!("could not resolve {}: {error}", path.display()))?;
    let name = path
        .file_name()
        .ok_or_else(|| "recorded worktree has no name".to_string())?;
    Ok(parent.join(name))
}

/// Whether two canonical cleanup paths name the same checkout. Windows compares them
/// case-insensitively and ignores separator style, a trailing separator, and the `\\?\`
/// prefix `canonicalize` adds, since Herdr, git, and the record each spell paths differently.
pub(in crate::dispatch) fn same_path(left: &Path, right: &Path) -> bool {
    if cfg!(windows) {
        normalize_windows_path(&left.to_string_lossy())
            == normalize_windows_path(&right.to_string_lossy())
    } else {
        left == right
    }
}

/// One spelling for a Windows path: `\` separators, no verbatim prefix, no trailing separator
/// (except on a drive root), lowercase.
pub fn normalize_windows_path(path: &str) -> String {
    let path = path.replace('/', "\\");
    let path = if let Some(unc) = path.strip_prefix("\\\\?\\UNC\\") {
        format!("\\\\{unc}")
    } else if let Some(local) = path.strip_prefix("\\\\?\\") {
        local.to_string()
    } else {
        path
    };
    let trimmed = path.trim_end_matches('\\');
    let path = if trimmed.ends_with(':') {
        format!("{trimmed}\\")
    } else {
        trimmed.to_string()
    };
    path.to_lowercase()
}

/// Canonical paths of every worktree git lists for the project. Prunable entries whose
/// directories are already gone (a leftover from another tool) can neither canonicalize
/// nor be the recorded target, so they are skipped instead of failing the whole listing:
/// one stale entry must not disable cleanup offers for unrelated tasks.
pub(in crate::dispatch) fn git_worktree_paths(project: &Path) -> Result<Vec<PathBuf>, String> {
    Ok(git_worktree_entries(project)?
        .into_iter()
        .filter_map(|(path, _)| path)
        .collect())
}

/// One worktree git lists: its canonical path (`None` for a stale entry whose directory is
/// gone) and the branch ref it has checked out.
type WorktreeEntry = (Option<PathBuf>, Option<String>);

/// Each worktree git lists for the project.
pub(in crate::dispatch) fn git_worktree_entries(
    project: &Path,
) -> Result<Vec<WorktreeEntry>, String> {
    let listed = cleanup_query(project, &["worktree", "list", "--porcelain"])
        .map_err(|error| cleanup_inspection_error("worktree listing", error))?;
    if !listed.status.success() {
        return Err(command_failure("git worktree list", &listed));
    }
    let mut entries: Vec<WorktreeEntry> = Vec::new();
    for line in String::from_utf8_lossy(&listed.stdout).lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            entries.push((canonical_cleanup_path(Path::new(path)).ok(), None));
        } else if let (Some(reference), Some(entry)) =
            (line.strip_prefix("branch "), entries.last_mut())
        {
            entry.1 = Some(reference.to_string());
        }
    }
    Ok(entries)
}

/// The worktree git lists for `by`, unless its directory is gone.
pub(super) fn find_listed_worktree(
    project: &Path,
    by: WorktreeBy<'_>,
) -> Result<Option<ListedWorktree>, String> {
    let listed = cleanup_query(project, &["worktree", "list", "--porcelain"])?;
    if !listed.status.success() {
        return Err(command_failure("git worktree list", &listed));
    }
    // One block per worktree, its path first.
    for block in String::from_utf8_lossy(&listed.stdout).split("\n\n") {
        let field = |name: &str| block.lines().find_map(|line| line.strip_prefix(name));
        // A stale entry's directory is gone.
        let Some(path) = field("worktree ")
            .and_then(|path| canonical_cleanup_path(Path::new(path)).ok())
            .filter(|path| path.is_dir())
        else {
            continue;
        };
        let on_branch = by
            .branch
            .is_none_or(|branch| field("branch refs/heads/") == Some(branch));
        if on_branch && canonical_cleanup_path(by.path).is_ok_and(|by| same_path(&by, &path)) {
            // `locked`, with the reason when git or a person gave one.
            let locked = field("locked").is_some();
            let head = field("HEAD ").map(str::to_owned);
            return Ok(Some(ListedWorktree { path, locked, head }));
        }
    }
    Ok(None)
}

/// The branch is checked out in a worktree (or the listing timed out): a deletion keeps it.
pub(super) fn branch_checked_out(
    project: &Path,
    reference: &str,
) -> Result<Option<BranchDeletion>, String> {
    let listed = match cleanup_query(project, &["worktree", "list", "--porcelain"]) {
        Ok(output) => output,
        Err(error) if error == "git timed out" => {
            return Ok(Some(BranchDeletion::Kept(
                BranchRetentionReason::WorktreeListingTimedOut,
            )));
        }
        Err(error) => return Err(error),
    };
    if !listed.status.success() {
        return Err(command_failure("git worktree list", &listed));
    }
    Ok(String::from_utf8_lossy(&listed.stdout)
        .lines()
        .any(|line| line == format!("branch {reference}"))
        .then_some(BranchDeletion::Kept(
            BranchRetentionReason::CheckedOutElsewhere,
        )))
}

/// Delete `reference` only while it still points at `tip`.
pub(in crate::dispatch) fn delete_exact_tip(
    project: &Path,
    reference: &str,
    tip: &str,
) -> Result<BranchDeletion, String> {
    // update-ref compares the exact checked OID atomically. Git's -d instead
    // consults this checkout's stale HEAD for an untracked dispatch branch.
    let deleted = crate::git_base::git_process_output_timeout(
        project,
        &["update-ref", "--no-deref", "-d", reference, tip],
        Duration::from_secs(5),
    )?;
    if deleted.status.success() {
        return Ok(BranchDeletion::Removed);
    }
    let current = cleanup_query(project, &["rev-parse", "--verify", reference])?;
    if current.status.success() && String::from_utf8_lossy(&current.stdout).trim() != tip {
        return Ok(BranchDeletion::Kept(BranchRetentionReason::Advanced));
    }
    Err(command_failure("git update-ref", &deleted))
}

/// Cleanup inspection for the real host. `fetch` refreshes the recorded base's remote first
/// (through the shared fetch window); the board's card opens with it off.
pub(in crate::dispatch) fn system_inspect_cleanup(
    project: &Path,
    dispatch: &Dispatch,
    (host_kind, cli): (HostKind, &Path),
    fetch: bool,
    probes: Option<&RepoProbeCache>,
) -> Result<CleanupInspection, String> {
    let worktree = Path::new(&dispatch.worktree);
    restore_checked_aside(worktree)?;
    let project_path = canonical_cleanup_path(project)?;
    // A worktree deleted by hand may already be pruned from git's list, so a missing
    // directory converges to cleaned before the registration gate can refuse it. The
    // project root itself is never a removal target, present or not.
    let worktree_path = match canonical_cleanup_path(worktree) {
        Ok(path) if !same_path(&path, &project_path) => path,
        _ => {
            return Ok(CleanupInspection {
                worktree_exists: worktree.exists(),
                // Never checked, so never reported closed.
                workspace_exists: host_kind.is_hosted(),
                ..CleanupInspection::default()
            });
        }
    };
    if !worktree.exists() {
        // Nothing to remove, but the workspace it ran in may still be open: cleanup closes it.
        return Ok(CleanupInspection {
            target_matches: true,
            workspace_exists: host_kind.workspace_open_on(cli, &dispatch.session, &worktree_path),
            ..CleanupInspection::default()
        });
    }
    let entries = git_worktree_entries(project)?;
    let registered = entries.iter().any(|(listed, _)| {
        listed
            .as_ref()
            .is_some_and(|listed| same_path(listed, &worktree_path))
    });
    // Branch deletion keeps a branch any worktree has checked out: say so before cleanup.
    let branch_ref = format!("refs/heads/{}", dispatch.branch);
    let checked_out_elsewhere = entries.iter().any(|(listed, branch)| {
        branch.as_deref() == Some(branch_ref.as_str())
            && !listed
                .as_ref()
                .is_some_and(|listed| same_path(listed, &worktree_path))
    });
    if !registered {
        return Ok(CleanupInspection {
            worktree_exists: true,
            ..CleanupInspection::default()
        });
    }
    // Full untracked status on a real checkout, not a quick plumbing ref: give it cleanup's
    // longer deadline rather than git_base's 250ms metadata default. A timeout here returns
    // Err before any worktree or branch is touched below, so the refusal is always safe.
    let status = cleanup_query(
        worktree,
        &["status", "--porcelain", "--untracked-files=all"],
    )
    .map_err(|error| cleanup_inspection_error("status", error))?;
    if !status.status.success() {
        return Err(command_failure("git status", &status));
    }
    let fetch_failure = if fetch {
        dispatch.base_remote.clone().and_then(|remote| {
            crate::git_base::fetch_remote(project, &remote)
                .err()
                .map(|reason| (remote, reason))
        })
    } else {
        None
    };
    let MergeVerdict {
        branch_merged,
        base_available,
        warning,
        unreachable_remote,
        ..
    } = merge_verdict(project, dispatch, fetch_failure, probes)?;
    let (workspace_exists, workspace_matches) = host_kind.worktree_workspace(
        cli,
        project,
        (&dispatch.session, &dispatch.branch),
        &worktree_path,
    )?;
    Ok(CleanupInspection {
        warning,
        unreachable_remote,
        base_available,
        worktree_exists: true,
        dirty: !status.stdout.is_empty(),
        dirty_files: porcelain_paths(&status.stdout),
        checked_out_elsewhere,
        branch_merged,
        workspace_exists,
        target_matches: workspace_matches,
    })
}

/// The paths in `git status --porcelain` output: the text after each two-letter status, and
/// a rename's new name.
fn porcelain_paths(stdout: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter_map(|line| line.get(3..))
        .map(|path| {
            path.rsplit_once(" -> ")
                .map_or(path, |(_, to)| to)
                .trim_matches('"')
                .to_string()
        })
        .filter(|path| !path.is_empty())
        .collect()
}

/// Ancestry against the recorded base from the refs on disk now. `fetch_failure` is the
/// remote whose preceding fetch failed and why: the refs on disk then confirm nothing.
pub(super) fn merge_verdict(
    project: &Path,
    dispatch: &Dispatch,
    fetch_failure: Option<(String, String)>,
    probes: Option<&RepoProbeCache>,
) -> Result<MergeVerdict, String> {
    let mut base_available = false;
    let branch_merged = if let Some(base_ref) = dispatch.base_ref.as_deref() {
        if base_ref_exists(project, base_ref, probes)
            .map_err(|error| cleanup_inspection_error("ref check", error))?
        {
            base_available = true;
            // Same deadline reasoning as the status read: this still runs before any
            // worktree or branch mutation, so a timeout here refuses safely too.
            let merged = cleanup_query(
                project,
                &[
                    "merge-base",
                    "--is-ancestor",
                    &format!("refs/heads/{}", dispatch.branch),
                    base_ref,
                ],
            )
            .map_err(|error| cleanup_inspection_error("ancestry check", error))?;
            match merged.status.code() {
                Some(0) => true,
                Some(1) => false,
                _ => return Err(command_failure("git merge-base", &merged)),
            }
        } else {
            // Fetch may have pruned the base, or a local base was deleted.
            // Removing a clean worktree is still safe, deleting its branch is not.
            false
        }
    } else {
        false
    };
    let (unreachable_remote, warning) = match fetch_failure {
        Some((remote, reason)) => {
            let warning = if base_available {
                format!("{reason}; merged status not confirmed, branch kept")
            } else {
                format!("fetch failed: {reason}; merged status unavailable because recorded base no longer available")
            };
            (Some(remote), Some(warning))
        }
        None => (None, None),
    };
    Ok(MergeVerdict {
        branch_merged,
        base_available,
        warning,
        confirmed: true,
        unreachable_remote,
    })
}

/// The recorded `base_ref`, verified verbatim. Missing bases are a retention reason, not a
/// failure to clean the worktree. A bulk cleanup asks once per repository and base.
pub(super) fn base_ref_exists(
    project: &Path,
    base_ref: &str,
    probes: Option<&RepoProbeCache>,
) -> Result<bool, String> {
    let probe = || {
        let output = cleanup_query(project, &["show-ref", "--quiet", "--verify", base_ref])?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(command_failure("git show-ref", &output)),
        }
    };
    match probes {
        Some(probes) => probes.base_ref(project, base_ref, probe),
        None => probe(),
    }
}

/// The first line of a started removal's mark. The process id of the Git that removes follows
/// on a line of its own; a mark from before tsk wrote one ends here.
pub(super) const REMOVAL_STARTED: &str = "git worktree remove started\n";

/// The process id a removal's mark names, if it names one, or `None` for a file that no started
/// removal wrote.
pub(super) fn marked_removal(content: &[u8]) -> Option<Option<u32>> {
    let rest = std::str::from_utf8(content)
        .ok()?
        .strip_prefix(REMOVAL_STARTED)?;
    if rest.is_empty() {
        return Some(None);
    }
    rest.strip_suffix('\n')?.parse().ok().map(Some)
}

/// `git worktree remove`. Its Git tree outlives tsk, because a removal stopped midway strands a
/// half-deleted checkout, and `started` gets Git's process id once it is running.
pub(in crate::dispatch) fn system_remove_git_worktree(
    project: &Path,
    worktree: &Path,
    started: Option<&mut dyn FnMut(u32)>,
) -> Result<(), String> {
    let worktree = worktree
        .to_str()
        .ok_or_else(|| "worktree path is not UTF-8".to_string())?;
    let args = ["worktree", "remove", worktree];
    let mut nothing = |_: u32| {};
    let output = crate::git_base::git_process_output_outliving_tsk(
        project,
        &args,
        REMOVAL_TIMEOUT,
        started.unwrap_or(&mut nothing),
    )?;
    if output.status.success() {
        Ok(())
    } else {
        Err(command_failure("git worktree remove", &output))
    }
}

/// What a removal left of the worktree. Git's removal deletes files without touching the
/// index, so only unstaged deletions of tracked files can be its doing; anything else
/// (modified, added, staged, renamed, untracked) is work, never a partial removal.
pub(super) fn leftover_state(project: &Path, worktree: &Path) -> Result<RemovalState, String> {
    if worktree.symlink_metadata().is_err() {
        return Ok(RemovalState::Gone);
    }
    let path = canonical_cleanup_path(worktree)?;
    if !git_worktree_paths(project)?
        .iter()
        .any(|listed| same_path(listed, &path))
    {
        return Ok(RemovalState::Partial { registered: false });
    }
    let status = cleanup_query(
        worktree,
        &["status", "--porcelain", "--untracked-files=all"],
    )
    .map_err(|error| cleanup_inspection_error("status", error))?;
    // A status that cannot run lost its `.git` file to the delete.
    if !status.status.success() {
        return Ok(RemovalState::Partial { registered: true });
    }
    let status = String::from_utf8_lossy(&status.stdout);
    Ok(if status.is_empty() {
        RemovalState::Intact
    } else if status.lines().all(|line| line.starts_with(" D ")) {
        RemovalState::Partial { registered: true }
    } else {
        RemovalState::Dirty
    })
}

/// Real-host name check: a local or remote-tracking branch, a registered worktree in the
/// directory dispatch derives from `branch`, or any entry already at the checkout path a
/// dispatch would take (`<root>/<repo>/<directory>`), registered or not.
pub(in crate::dispatch) fn system_branch_taken(
    project: &Path,
    branch: &str,
    root: Option<&Path>,
) -> Result<bool, String> {
    let local = format!("refs/heads/{branch}");
    let remote = format!("refs/remotes/*/{branch}");
    let output = crate::git_base::git_process_output_timeout(
        project,
        &["for-each-ref", "--format=%(refname)", &local, &remote],
        Duration::from_secs(5),
    )?;
    if !output.status.success() {
        return Err(command_failure("git for-each-ref", &output));
    }
    if !String::from_utf8_lossy(&output.stdout).trim().is_empty() {
        return Ok(true);
    }
    let output = crate::git_base::git_process_output_timeout(
        project,
        &["worktree", "list", "--porcelain"],
        Duration::from_secs(5),
    )?;
    if !output.status.success() {
        return Err(command_failure("git worktree list", &output));
    }
    let directory = herdr_worktree_directory(branch);
    if let Some(default) = root.and_then(|root| worktree_path(root, project, branch)) {
        if default.symlink_metadata().is_ok() {
            return Ok(true);
        }
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .any(|path| Path::new(path).file_name() == Some(directory.as_ref())))
}

impl SystemDispatchHost {
    pub(super) fn confirm_dispatch_impl(
        &mut self,
        project: &Path,
        record: &Dispatch,
    ) -> Result<(), String> {
        let by = WorktreeBy {
            path: Path::new(&record.worktree),
            branch: None,
        };
        let own = canonical_cleanup_path(project)?;
        let listed = find_listed_worktree(project, by)?.filter(|listed| {
            // Git lists the repository's own checkout too, whose `.git` is a directory.
            listed.path.join(".git").is_file() && !same_path(&listed.path, &own)
        });
        let Some(listed) = listed else {
            return Err(format!(
                "{} is not a worktree of {}; clean up the dispatch, then dispatch again",
                record.worktree,
                project.display()
            ));
        };
        self.kind
            .confirm_workspace(&self.herdr, &record.session, &listed.path)
    }

    pub(super) fn is_git_repo_impl(&mut self, project: &Path) -> Result<bool, String> {
        let probe = || {
            crate::git_base::git_process_output(project, &["rev-parse", "--show-toplevel"])
                .map(|output| output.status.success())
        };
        match &self.probes {
            Some(probes) => probes.git_repo(project, probe),
            None => probe(),
        }
    }

    /// When Git cannot answer, no: do not ask the agent to push without a known remote.
    /// Inside a batch, that conservative fallback is cached so every task in the same
    /// repository sees one answer without repeating a failing or stalled Git probe.
    pub(super) fn has_remote_impl(&mut self, project: &Path) -> bool {
        let probe = || crate::git_base::has_remote(project).unwrap_or(false);
        match &self.probes {
            Some(probes) => probes.has_remote(project, probe),
            None => probe(),
        }
    }

    pub(super) fn resolve_base_choice_impl(
        &mut self,
        project: &Path,
        explicit: Option<&str>,
    ) -> Result<crate::git_base::ResolvedBase, String> {
        let resolve = || crate::git_base::resolve(project, explicit);
        match &self.probes {
            Some(probes) => probes.base(project, explicit, resolve),
            None => resolve(),
        }
    }

    pub(super) fn resolve_base_cached_impl(
        &mut self,
        project: &Path,
        explicit: Option<&str>,
    ) -> Result<crate::git_base::ResolvedBase, String> {
        crate::git_base::resolve_cached(project, explicit)
    }

    pub(super) fn branch_taken_impl(
        &mut self,
        project: &Path,
        branch: &str,
    ) -> Result<bool, String> {
        let root = self.effective_worktree_root(project)?;
        system_branch_taken(project, branch, Some(&root))
    }

    pub(super) fn inspect_cleanup_impl(
        &mut self,
        project: &Path,
        dispatch: &Dispatch,
        host_kind: HostKind,
    ) -> Result<CleanupInspection, String> {
        // GitHub just showed this branch's pull request merged: the branch is deleted only at
        // that PR's head ([`pr::pr_merged_deletion`]), which needs no fresh remote refs.
        let fetch = !self.merge_noted_impl(project, &dispatch.branch);
        let probes = self.probes.as_ref();
        system_inspect_cleanup(
            project,
            dispatch,
            (host_kind, self.cli_of(host_kind)),
            fetch,
            probes,
        )
    }

    pub(super) fn inspect_cleanup_cached_impl(
        &mut self,
        project: &Path,
        dispatch: &Dispatch,
        host_kind: HostKind,
    ) -> Result<CleanupInspection, String> {
        let probes = self.probes.as_ref();
        system_inspect_cleanup(
            project,
            dispatch,
            (host_kind, self.cli_of(host_kind)),
            false,
            probes,
        )
    }

    pub(super) fn remove_git_worktree_impl(
        &mut self,
        project: &Path,
        worktree: &Path,
    ) -> Result<(), String> {
        system_remove_git_worktree(project, worktree, None)
    }

    pub(super) fn delete_merged_branch_impl(
        &mut self,
        project: &Path,
        branch: &str,
        base_ref: &str,
    ) -> Result<BranchDeletion, String> {
        let reference = format!("refs/heads/{branch}");
        if let Some(kept) = branch_checked_out(project, &reference)? {
            return Ok(kept);
        }
        let tip = cleanup_query(project, &["rev-parse", "--verify", &reference])?;
        if !tip.status.success() {
            return Ok(BranchDeletion::Kept(
                BranchRetentionReason::BranchUnavailable,
            ));
        }
        let tip = String::from_utf8(tip.stdout).map_err(|error| error.to_string())?;
        let tip = tip.trim();
        match base_ref_exists(project, base_ref, self.probes.as_ref()) {
            Ok(true) => {}
            Ok(false) => return Ok(BranchDeletion::Kept(BranchRetentionReason::BaseUnavailable)),
            Err(error) if error == "git timed out" => {
                return Ok(BranchDeletion::Kept(
                    BranchRetentionReason::AncestryCheckTimedOut,
                ));
            }
            Err(error) => return Err(error),
        }
        // The worktree is already gone by the time this runs, so a timeout here must retain
        // the branch rather than surface a bare process error or a false merged/not-merged
        // reason: cleanup_query's longer deadline keeps this rare, but it must still resolve
        // to an honest, dedicated retention reason instead of an opaque failure.
        let merged = match cleanup_query(project, &["merge-base", "--is-ancestor", tip, base_ref]) {
            Ok(output) => output,
            Err(error) if error == "git timed out" => {
                return Ok(BranchDeletion::Kept(
                    BranchRetentionReason::AncestryCheckTimedOut,
                ));
            }
            Err(error) => return Err(error),
        };
        if merged.status.code() == Some(1) {
            return Ok(BranchDeletion::Kept(
                BranchRetentionReason::LatestTipNotMerged,
            ));
        }
        if !merged.status.success() {
            return Err(command_failure("git merge-base", &merged));
        }
        delete_exact_tip(project, &reference, tip)
    }

    pub(super) fn branch_tip_impl(
        &mut self,
        project: &Path,
        branch: &str,
    ) -> Result<Option<String>, String> {
        let tip = cleanup_query(
            project,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ],
        )?;
        Ok(tip
            .status
            .success()
            .then(|| String::from_utf8_lossy(&tip.stdout).trim().to_string()))
    }

    pub(super) fn delete_branch_at_tip_impl(
        &mut self,
        project: &Path,
        branch: &str,
        tip: &str,
    ) -> Result<BranchDeletion, String> {
        let reference = format!("refs/heads/{branch}");
        if let Some(kept) = branch_checked_out(project, &reference)? {
            return Ok(kept);
        }
        delete_exact_tip(project, &reference, tip)
    }

    pub(super) fn long_paths_enabled_impl(&mut self, project: &Path) -> Result<bool, String> {
        let output = cleanup_query(
            project,
            &["config", "--type=bool", "--get", "core.longpaths"],
        )
        .map_err(|error| cleanup_inspection_error("config check", error))?;
        match output.status.code() {
            Some(0) => Ok(String::from_utf8_lossy(&output.stdout).trim() == "true"),
            Some(1) => Ok(false),
            _ => Err(command_failure("git config", &output)),
        }
    }

    pub(super) fn worktree_dirty_impl(&mut self, worktree: &Path) -> Result<bool, String> {
        let status = cleanup_query(
            worktree,
            &["status", "--porcelain", "--untracked-files=all"],
        )
        .map_err(|error| cleanup_inspection_error("status", error))?;
        if !status.status.success() {
            return Err(command_failure("git status", &status));
        }
        Ok(!status.stdout.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_cleanup_query_timeout_matches_contract() {
        assert_eq!(CLEANUP_QUERY_TIMEOUT, Duration::from_secs(10));
        assert_eq!(cleanup_query_timeout(), Duration::from_secs(10));
        assert_eq!(
            crate::dispatch::cleanup::MERGE_CHECK_TIMEOUT,
            Duration::from_secs(15)
        );
        #[cfg(debug_assertions)]
        {
            let guard = cleanup_query_timeout_guard(Duration::from_millis(2500));
            assert_eq!(cleanup_query_timeout(), Duration::from_millis(2500));
            drop(guard);
            assert_eq!(cleanup_query_timeout(), Duration::from_secs(10));
        }
    }

    struct ForceTimeoutGuard(Option<&'static str>);

    impl ForceTimeoutGuard {
        fn on(subcommand: &'static str) -> Self {
            let previous =
                FORCE_CLEANUP_QUERY_TIMEOUT_ON.with(|slot| slot.replace(Some(subcommand)));
            Self(previous)
        }
    }

    impl Drop for ForceTimeoutGuard {
        fn drop(&mut self) {
            FORCE_CLEANUP_QUERY_TIMEOUT_ON.with(|slot| slot.set(self.0));
        }
    }

    fn init_repo_with_commit(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tsk-{label}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.name", "tsk-test"][..],
            &["config", "user.email", "tsk@example.test"][..],
            &["config", "commit.gpgsign", "false"][..],
            &[
                "commit",
                "--allow-empty",
                "--no-gpg-sign",
                "-q",
                "-m",
                "init",
            ][..],
            &["branch", "feature"][..],
        ] {
            let status = std::process::Command::new("git")
                .current_dir(&dir)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        }
        dir
    }

    #[test]
    fn cleanup_ref_and_config_queries_honor_cleanup_query_timeout() {
        let dir = init_repo_with_commit("cleanup-qtimeout");
        let dispatch = Dispatch {
            argv: vec![],
            worktree: dir.to_string_lossy().into_owned(),
            branch: "main".into(),
            base: Some("main".into()),
            base_ref: Some("refs/heads/main".into()),
            base_commit: None,
            base_remote: None,
            host: crate::domain::AgentHost::Herdr,
            session: "s1".into(),
            at: std::time::SystemTime::now(),
            cleaned: false,
            env: None,
            operation_id: None,
        };

        // Pre-removal inspection formats a show-ref timeout as "cleanup refused before removal".
        {
            let _guard = ForceTimeoutGuard::on("show-ref");
            let err = merge_verdict(&dir, &dispatch, None, None)
                .expect_err("merge_verdict must route base_ref_exists through cleanup_query");
            assert!(
                err.contains("Git ref check timed out after 10s; cleanup refused before removal"),
                "unexpected pre-removal ref timeout: {err}"
            );
        }

        // Post-removal branch deletion must NOT say "cleanup refused before removal" when the
        // worktree is already gone; it retains the branch with AncestryCheckTimedOut.
        {
            let mut host = SystemDispatchHost::in_state_dir(&dir);
            let _guard = ForceTimeoutGuard::on("show-ref");
            let kept = host
                .delete_merged_branch_impl(&dir, "feature", "refs/heads/main")
                .expect("post-removal ref timeout must retain branch, not error");
            assert_eq!(
                kept,
                BranchDeletion::Kept(BranchRetentionReason::AncestryCheckTimedOut)
            );
        }

        {
            let mut host = SystemDispatchHost::in_state_dir(&dir);
            let _guard = ForceTimeoutGuard::on("config");
            let cfg_err = host
                .long_paths_enabled_impl(&dir)
                .expect_err("long_paths_enabled_impl must use cleanup_query");
            assert!(
                cfg_err.contains("Git config check timed out after 10s"),
                "unexpected config check error: {cfg_err}"
            );
        }

        {
            let _guard = ForceTimeoutGuard::on("rev-parse");
            let tip_err = delete_exact_tip(
                &dir,
                "refs/heads/no-such-branch",
                "1111111111111111111111111111111111111111",
            )
            .expect_err("delete_exact_tip fallback rev-parse must use cleanup_query");
            assert_eq!(tip_err, "git timed out");

            let mut host = SystemDispatchHost::in_state_dir(&dir);
            let branch_err = host
                .branch_tip_impl(&dir, "main")
                .expect_err("branch_tip_impl must use cleanup_query");
            assert_eq!(branch_err, "git timed out");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
