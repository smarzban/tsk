//! Marked git worktree removal, Windows guardrails, and interrupted/partial removal state.

use std::path::Path;

use crate::domain::Dispatch;

use super::super::{caps, HostPlatform};
use super::{CleanupError, CleanupPreview};

/// Why Windows would refuse to delete a worktree right now. Git deletes a worktree file by
/// file and unregisters it on the way, so a removal that fails midway leaves an unregistered,
/// half-deleted directory no later cleanup may touch: these are checked before anything is
/// deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovalBlock {
    /// A process holds a file or directory in the worktree open.
    FilesInUse,
    /// A path in the worktree exceeds MAX_PATH while Git's `core.longpaths` is off.
    PathTooLong,
}

/// Windows cleanup: close the workspace first (that ends its agent), make sure nothing still
/// holds the checkout (one brief retry while the agent exits), then let git remove it.
pub(in crate::dispatch) fn remove_windows_worktree(
    host: &mut (impl caps::GitBackend + caps::TerminalHost + caps::PlatformRuntime),
    preview: &CleanupPreview,
    close_workspace: bool,
) -> Result<(), CleanupError> {
    let (project, worktree) = (&preview.project, Path::new(&preview.record.worktree));
    if close_workspace {
        host.close_task_workspace(&preview.record.session, preview.number)
            .map_err(CleanupError::Host)?;
    }
    let mut blocked = host
        .removal_blocker(project, worktree)
        .map_err(CleanupError::Host)?;
    if blocked == Some(RemovalBlock::FilesInUse) {
        host.wait_before_retry();
        blocked = host
            .removal_blocker(project, worktree)
            .map_err(CleanupError::Host)?;
    }
    match blocked {
        Some(RemovalBlock::FilesInUse) => return Err(CleanupError::FilesInUse),
        Some(RemovalBlock::PathTooLong) => return Err(CleanupError::PathTooLong),
        None => {}
    }
    // The agent ran until the workspace closed and may have written after the inspection:
    // check again now that nothing else writes, before anything is marked or deleted.
    refuse_new_work(host, preview)?;
    remove_marked_worktree(host, preview)
}

/// Refuse a worktree that gained uncommitted work since the inspection, which may be a fetch
/// and several host calls old.
pub(in crate::dispatch) fn refuse_new_work(
    host: &mut (impl caps::GitBackend + caps::PlatformRuntime),
    preview: &CleanupPreview,
) -> Result<(), CleanupError> {
    match host.worktree_dirty(Path::new(&preview.record.worktree)) {
        Ok(false) => Ok(()),
        Ok(true) => Err(CleanupError::DirtyWorktree),
        Err(error) => Err(CleanupError::Host(error)),
    }
}

/// Remove the worktree with git and, when that fails, report what is left of it.
pub(in crate::dispatch) fn remove_marked_worktree(
    host: &mut (impl caps::GitBackend + caps::PlatformRuntime),
    preview: &CleanupPreview,
) -> Result<(), CleanupError> {
    let (project, worktree) = (&preview.project, Path::new(&preview.record.worktree));
    let on_windows = host.platform() == HostPlatform::Windows;
    // Marked once git starts and until the removal is known to have finished or touched
    // nothing: if tsk exits or git stops midway, the next inspection reads git's deletions
    // as a partial removal rather than as uncommitted work.
    let workspace = &preview.record.session;
    let Err(error) = host.remove_marked_worktree(project, worktree, workspace) else {
        return Ok(());
    };
    // Git checks the worktree itself before deleting anything: its dirty refusal means
    // something changed it after the last look, whatever the leftovers look like.
    if error.contains("contains modified or untracked files") {
        host.mark_removal(workspace, false);
        return Err(CleanupError::DirtyWorktree);
    }
    // Something opened a file after the check, or the delete outlived its deadline. Git may
    // have deleted part of the checkout and unregistered it: report what is actually left.
    match host
        .removal_state(project, worktree)
        .map_err(CleanupError::Host)?
    {
        RemovalState::Gone => Ok(()),
        RemovalState::Intact => {
            host.mark_removal(workspace, false);
            // Only on Windows do these messages mean a held file or a long path.
            let cause = removal_failure(&error).filter(|_| on_windows);
            Err(match cause {
                _ if error == "git timed out" => CleanupError::RemovalTimedOut,
                Some(RemovalBlock::FilesInUse) => CleanupError::FilesInUse,
                Some(RemovalBlock::PathTooLong) => CleanupError::PathTooLong,
                None => CleanupError::Host(error),
            })
        }
        RemovalState::Dirty => {
            host.mark_removal(workspace, false);
            Err(CleanupError::DirtyWorktree)
        }
        RemovalState::Partial { registered } => {
            // Again: a cleanup card opened meanwhile finds the checkout still whole, takes the
            // mark for an old one and clears it.
            host.mark_removal(workspace, true);
            Err(match partly_removed(&preview.record, registered) {
                // Elsewhere nothing but git's own words says why it stopped.
                CleanupError::PartlyRemoved(advice) if !on_windows => {
                    CleanupError::PartlyRemoved(format!("{advice} ({error})"))
                }
                refused => refused,
            })
        }
    }
}

/// What is left of a removal git stopped partway, and how to finish it by hand. Only
/// committed files are missing, so every commit is on the branch; the advice never deletes
/// anything without saying what it deletes.
pub(in crate::dispatch) fn partly_removed(record: &Dispatch, registered: bool) -> CleanupError {
    let (display, branch) = (&record.worktree, &record.branch);
    CleanupError::PartlyRemoved(if registered {
        format!(
            "partly removed: git deleted some committed files from {display} and stopped; \
             every commit is on {branch}. Close what holds it, then restore them with git -C \
             \"{display}\" restore . and clean again, or finish with git worktree remove \
             --force \"{display}\", which also deletes any uncommitted changes"
        )
    } else {
        format!(
            "partly removed: git unregistered the worktree and left part of {display}; every \
             commit is on {branch}. Check what is left; once nothing in it is needed, delete \
             the folder and clean again"
        )
    })
}

/// What a removal that failed left of the worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovalState {
    /// The directory is gone: the removal finished after all.
    Gone,
    /// Still registered with every tracked file in place: nothing that matters was deleted.
    Intact,
    /// Holds uncommitted work (modified, added, staged, renamed, or untracked): never a
    /// partial removal, whatever else is missing.
    Dirty,
    /// Git deleted part of it; `registered` says whether git still lists it.
    Partial { registered: bool },
}

/// Why git on Windows failed to remove a worktree, read from its error text.
pub(in crate::dispatch) fn removal_failure(error: &str) -> Option<RemovalBlock> {
    let error = error.to_ascii_lowercase();
    let any = |needles: &[&str]| needles.iter().any(|needle| error.contains(needle));
    if any(&[
        "filename too long",
        "file name too long",
        "path too long",
        "filename or extension is too long",
        "os error 206",
    ]) {
        Some(RemovalBlock::PathTooLong)
    } else if any(&[
        // Git for Windows reports a sharing violation while deleting as EINVAL or EACCES.
        "failed to delete",
        "being used by another process",
        "sharing violation",
        "os error 32",
        "permission denied",
        "access is denied",
        "directory not empty",
        "resource busy",
    ]) {
        Some(RemovalBlock::FilesInUse)
    } else {
        None
    }
}
