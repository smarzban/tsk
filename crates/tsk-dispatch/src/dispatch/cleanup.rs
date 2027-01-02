//! Cleanup types, inspection verdicts, preview/result models, and error taxonomy.

use serde::{Deserialize, Serialize};
mod engine;
mod job;
mod removal;

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::domain::{AgentHost, Dispatch};

use super::{
    route::other_host,
    system::{git::CLEANUP_QUERY_TIMEOUT, in_place::is_project_folder, REMOVAL_TIMEOUT},
};

pub(super) use engine::{clean_here, inspect_here};
pub use engine::{
    clean_planned_with_host, clean_with_host, cleanup_plan, close_orphaned_workspace,
    inspect_cleanup_cached_with_host, inspect_planned, join_warnings, untouched_workspace,
    CleanupPlanRow,
};
pub use job::{run_cleanup_job, run_cleanup_row, CleanupJob, CleanupSlot};
#[cfg(test)]
pub(super) use removal::removal_failure;
pub(super) use removal::remove_windows_worktree;
pub use removal::{RemovalBlock, RemovalState};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupInspection {
    /// The bounded fetch failed: why, for the caller to show.
    pub warning: Option<String>,
    /// The recorded base's remote could not be fetched (outside the fetch window), so the
    /// refs on disk may predate a force-push or reset: merged status is unconfirmed.
    pub unreachable_remote: Option<String>,
    /// Separate from ancestry: a vanished base must not block worktree removal.
    pub base_available: bool,
    pub worktree_exists: bool,
    pub dirty: bool,
    /// The uncommitted paths `git status` listed, in its order, for the card to name.
    pub dirty_files: Vec<String>,
    /// Another worktree has the dispatch branch checked out, so cleanup keeps the branch.
    pub checked_out_elsewhere: bool,
    pub branch_merged: bool,
    pub workspace_exists: bool,
    /// The recorded path is a non-root worktree registered to the project, and any Herdr
    /// workspace selected by id names that same checkout.
    pub target_matches: bool,
}

/// Longest a board `y` waits for its card's background merged check: the bounded fetch
/// plus the bounded ancestry query the check runs after it.
pub const MERGE_CHECK_TIMEOUT: Duration = Duration::from_secs(
    crate::git_base::NETWORK_TIMEOUT.as_secs() + CLEANUP_QUERY_TIMEOUT.as_secs(),
);

/// Which refs a cleanup trusts for the branch's merged status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CleanupRefs {
    /// Fetch the recorded base's remote first (the CLI).
    Fetch,
    /// The refs on disk now. The board's card already refreshed them off the event loop.
    Cached,
    /// The card's refresh never finished: remove a clean worktree, never the branch.
    Unconfirmed,
    /// The card's refresh could not fetch the recorded base: the cached refs may be stale,
    /// so remove a clean worktree, never the branch.
    Offline,
}

/// The base-dependent half of a cleanup inspection, recomputed after a background fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeVerdict {
    pub branch_merged: bool,
    pub base_available: bool,
    pub warning: Option<String>,
    /// False when the ancestry check itself errored or timed out: nothing was confirmed, so a
    /// cleanup must keep the branch even if the refs on disk later read as merged.
    pub confirmed: bool,
    /// The fetch before the ancestry check failed: the named remote's refs on disk may be
    /// stale, so the merge is unconfirmed and cleanup keeps the branch.
    pub unreachable_remote: Option<String>,
}

/// A board cleanup card's merged check running off the event loop. The host completes it
/// once; the board polls it on idle ticks and never waits on it except through `y`.
#[derive(Debug, Clone, Default)]
pub struct MergeCheck(std::sync::Arc<std::sync::Mutex<Option<MergeVerdict>>>);

/// Identity, not content: two handles are equal when they watch the same check.
impl PartialEq for MergeCheck {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for MergeCheck {}

impl MergeCheck {
    pub fn complete(&self, verdict: MergeVerdict) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = Some(verdict);
        }
    }

    pub fn take(&self) -> Option<MergeVerdict> {
        self.0.try_lock().ok().and_then(|mut slot| slot.take())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorktreeCleanup {
    Removed,
    Missing,
    /// The project's own folder, left as it is.
    ProjectFolder,
}

/// What cleanup did with the dispatch's Herdr workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkspaceCleanup {
    /// Closed by this cleanup.
    Removed,
    /// Left open: cleanup ran outside a host, or the host refused to close it (the cleanup's
    /// warning says why).
    Kept,
    /// Already closed when cleanup looked, for example by an earlier refused Windows cleanup.
    Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BranchCleanup {
    Removed,
    Kept,
}

/// Why a branch was retained, independently of the worktree cleanup outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BranchRetentionReason {
    NotMerged,
    BaseUnavailable,
    CheckedOutElsewhere,
    LatestTipNotMerged,
    Advanced,
    NoRecordedBase,
    MissingWorktree,
    BranchUnavailable,
    /// The worktree is already removed; a slow ancestry check must not block on it, but
    /// deleting the branch without a confirmed merge is never safe either.
    AncestryCheckTimedOut,
    WorktreeListingTimedOut,
    /// A board `y` queued behind the background merged check outlived its bound: without a
    /// completed check the merge is unconfirmed, so the branch stays.
    MergeCheckUnfinished,
    /// The recorded base's remote could not be fetched: cached refs may predate a
    /// force-push or reset that dropped the task's commits, so the merge is unconfirmed.
    RemoteUnreachable,
    /// GitHub merged the branch's PR (a squash or rebase), but the local branch tip is not
    /// the PR head it merged: the commits that differ were never merged.
    PrMergedNewerCommits,
    /// GitHub merged the branch's PR into another branch than the recorded base; the
    /// cleanup result's `remote` names that branch.
    PrMergedIntoOtherBase,
    /// The dispatch worked in the project's own folder, whose branches are the user's.
    InFolder,
}

impl BranchRetentionReason {
    /// A few words for the status row; the card and the CLI carry [`Self::message`].
    pub fn short(self) -> &'static str {
        match self {
            Self::NotMerged | Self::LatestTipNotMerged => "not merged",
            Self::BaseUnavailable => "base unavailable",
            Self::CheckedOutElsewhere => "checked out elsewhere",
            Self::Advanced => "branch changed",
            Self::NoRecordedBase => "no recorded base",
            Self::MissingWorktree => "worktree already gone",
            Self::BranchUnavailable => "branch gone",
            Self::AncestryCheckTimedOut | Self::WorktreeListingTimedOut => "check timed out",
            Self::MergeCheckUnfinished => "merge unconfirmed",
            Self::RemoteUnreachable => "offline",
            Self::PrMergedNewerCommits => "newer commits",
            Self::PrMergedIntoOtherBase => "merged elsewhere",
            Self::InFolder => "in the project folder",
        }
    }

    pub fn message(self, base: Option<&str>, remote: Option<&str>) -> String {
        match self {
            Self::NotMerged => format!("not merged into {}; squash-merged? delete by hand", base.unwrap_or("recorded base")),
            Self::BaseUnavailable => "base no longer available; branch retained".into(),
            Self::CheckedOutElsewhere => "branch checked out in another worktree".into(),
            Self::LatestTipNotMerged => "latest branch tip is no longer merged into the recorded base; branch or base changed since inspection".into(),
            Self::Advanced => "branch changed during cleanup".into(),
            Self::NoRecordedBase => "no recorded base; branch retained".into(),
            Self::MissingWorktree => "worktree already missing; branch retained".into(),
            Self::InFolder => "cleanup changes nothing in the project folder".into(),
            Self::BranchUnavailable => "branch no longer available".into(),
            Self::AncestryCheckTimedOut => {
                "ancestry check timed out after the worktree was removed; branch retained".into()
            }
            Self::WorktreeListingTimedOut => "worktree listing timed out; branch retained".into(),
            Self::MergeCheckUnfinished => {
                "merged check did not finish; branch retained".into()
            }
            Self::RemoteUnreachable => format!(
                "could not reach {} to confirm the merge",
                remote.unwrap_or("the remote")
            ),
            Self::PrMergedNewerCommits => {
                "PR merged but the branch has newer commits; delete by hand".into()
            }
            Self::PrMergedIntoOtherBase => format!(
                "PR merged into {}, not {}; delete by hand",
                remote.unwrap_or("another branch"),
                base.unwrap_or("the recorded base")
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchDeletion {
    Removed,
    Kept(BranchRetentionReason),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupPreview {
    pub number: u64,
    pub title: String,
    pub project: PathBuf,
    pub record: Dispatch,
    pub inspection: CleanupInspection,
}

impl CleanupPreview {
    /// The dispatch works in the project's own folder: cleanup closes its workspace, and neither
    /// removes the folder nor deletes the branch. On another machine nothing does.
    pub fn in_folder(&self) -> bool {
        self.record.env.is_none()
            && is_project_folder(&self.project, Path::new(&self.record.worktree))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupResult {
    /// The bounded fetch failed: why.
    pub warning: Option<String>,
    /// Why Herdr kept open the workspace of a worktree already gone: it refused the close.
    pub workspace_warning: Option<String>,
    pub branch_reason: Option<BranchRetentionReason>,
    /// The remote a [`BranchRetentionReason::RemoteUnreachable`] names, or the branch a
    /// [`BranchRetentionReason::PrMergedIntoOtherBase`] PR merged into.
    pub remote: Option<String>,
    pub number: u64,
    pub title: String,
    pub worktree_path: String,
    pub branch_name: String,
    pub base: Option<String>,
    pub workspace_id: String,
    pub worktree: WorktreeCleanup,
    pub branch: BranchCleanup,
    pub workspace: WorkspaceCleanup,
}

impl CleanupResult {
    /// What this cleanup did, as the task's history records it.
    pub fn outcome(&self) -> crate::domain::CleanupOutcome {
        use crate::domain::CleanupOutcome;
        match (self.worktree, self.branch) {
            (WorktreeCleanup::ProjectFolder, _) => CleanupOutcome::ProjectFolder,
            (WorktreeCleanup::Missing, _) => CleanupOutcome::Missing,
            (WorktreeCleanup::Removed, BranchCleanup::Removed) => CleanupOutcome::Removed,
            (WorktreeCleanup::Removed, BranchCleanup::Kept) => CleanupOutcome::BranchKept,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CleanupError {
    UnknownTask,
    NotDispatched,
    AlreadyCleaned,
    DirtyWorktree,
    WorktreeMismatch,
    /// Board only: the task's dispatch is no longer the one its cleanup card inspected
    /// (another board or the CLI cleaned or relaunched it), so nothing is touched.
    DispatchChanged,
    /// Windows refused the removal because a process still holds files in the worktree.
    FilesInUse,
    /// Windows refused the removal because a path in the worktree exceeds MAX_PATH.
    PathTooLong,
    /// Windows: git's removal outlived its deadline with nothing deleted that matters.
    RemovalTimedOut,
    /// Windows: git's removal stopped partway. The message says what is left and how to
    /// finish by hand; the branch keeps every commit.
    PartlyRemoved(String),
    /// The dispatch belongs to another host: only that host can clean it up.
    OtherHost(AgentHost),
    /// A host (Herdr or Rex), git, or gh call failed (`host-failed`).
    Host(String),
    Store(String),
}

impl CleanupError {
    /// A few words for the status row; the card carries the full message.
    pub fn short(&self) -> &'static str {
        match self {
            Self::UnknownTask => "task gone",
            Self::NotDispatched => "no dispatch",
            Self::AlreadyCleaned => "already cleaned",
            Self::DirtyWorktree => "uncommitted changes",
            Self::WorktreeMismatch => "worktree mismatch",
            Self::DispatchChanged => "dispatch changed",
            Self::FilesInUse => "files in use",
            Self::PathTooLong => "path too long",
            Self::RemovalTimedOut => "removal timed out",
            Self::PartlyRemoved(_) => "partly removed",
            Self::OtherHost(_) => "other host",
            Self::Host(_) => "removal failed",
            Self::Store(_) => "save failed",
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownTask => "unknown-task",
            Self::NotDispatched => "not-dispatched",
            Self::AlreadyCleaned => "already-cleaned",
            Self::DirtyWorktree => "dirty-worktree",
            Self::WorktreeMismatch => "worktree-mismatch",
            Self::DispatchChanged => "dispatch-changed",
            Self::FilesInUse => "files-in-use",
            Self::PathTooLong => "path-too-long",
            Self::RemovalTimedOut => "removal-timed-out",
            Self::PartlyRemoved(_) => "partly-removed",
            Self::OtherHost(_) => "other-host",
            Self::Host(_) => "host-failed",
            Self::Store(_) => "store-error",
        }
    }
}

impl CleanupError {
    /// Why the worktree stayed, without the `kept:` lead the CLI prints: the board card
    /// writes its own.
    pub fn reason(&self) -> String {
        match self {
            Self::UnknownTask => "task is not on the board".into(),
            Self::NotDispatched => "task has no dispatch to clean".into(),
            Self::AlreadyCleaned => "dispatch is already cleaned".into(),
            Self::DirtyWorktree => "worktree has uncommitted changes".into(),
            Self::WorktreeMismatch => {
                "recorded worktree does not match the project or workspace".into()
            }
            Self::DispatchChanged => "changed since the card opened".into(),
            Self::FilesInUse => {
                "files in use (close what is running in the worktree and retry)".into()
            }
            Self::PathTooLong => {
                "path too long (run git config --global core.longpaths true and retry)".into()
            }
            Self::RemovalTimedOut => format!(
                "removal timed out after {} minutes (retry when the disk is less busy)",
                REMOVAL_TIMEOUT.as_secs() / 60
            ),
            Self::OtherHost(host) => other_host(*host, "clean it up"),
            Self::PartlyRemoved(reason) | Self::Host(reason) | Self::Store(reason) => {
                reason.clone()
            }
        }
    }
}

impl std::fmt::Display for CleanupError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FilesInUse | Self::PathTooLong | Self::RemovalTimedOut => {
                write!(formatter, "kept: {}", self.reason())
            }
            _ => write!(formatter, "{}", self.reason()),
        }
    }
}

impl std::error::Error for CleanupError {}
