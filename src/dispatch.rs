//! Dispatch a task to its configured agent profile through Herdr.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;
use uuid::Uuid;

use crate::agents::{AgentProfiles, MergeMethod, RenderContext};
use crate::app::worker_hub::{WorkerEvent, WorkerWaker};
use crate::domain::{AgentHost, Dispatch, DomainState, HumanStatus, Task, TaskScope};

mod host;
pub mod pr;
pub mod rex;

pub use host::HostKind;
use host::{herdr_worktree_directory, worktree_path};

pub use pr::{MergeError, MergeOutcome, MergeRow, PrLookup, PrLookupError, PrProbe, PullRequest};

/// Cleanup metadata queries (full untracked-file status, merge-base ancestry) read a real
/// checkout rather than a quick plumbing ref, so git_base's 250ms metadata deadline false-times
/// out on an ordinarily slow repo. Bounded finitely so an unusually stuck repo still converges
/// instead of hanging a `tsk clean`.
const CLEANUP_QUERY_TIMEOUT: Duration = Duration::from_secs(10);

/// Dedicated timeout for cleanup's worktree listings, full untracked-file status and
/// ancestry checks, which can exceed the short board metadata deadline.
fn cleanup_query(project: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    crate::git_base::git_process_output_timeout(project, args, CLEANUP_QUERY_TIMEOUT)
}

fn cleanup_inspection_error(operation: &str, error: String) -> String {
    if error == "git timed out" {
        format!(
            "Git {operation} timed out after {}s; cleanup refused before removal",
            CLEANUP_QUERY_TIMEOUT.as_secs()
        )
    } else {
        error
    }
}

pub const NO_ASSIGNEE: &str = "no agent assigned, use tsk edit T<n> --assignee <name>";
/// The board's wording of the same refusal: there `@` assigns, and with no profile it opens nothing.
pub const BOARD_NO_ASSIGNEE: &str = "no agent assigned: press @ or add a profile to config.toml";
pub const NO_HOST: &str = "dispatch works inside Herdr or Rex";
pub const NEEDS_GIT_PROJECT: &str = "dispatch needs a project in a git repo";
pub const UNSUPPORTED_PLATFORM: &str = "dispatch on Windows needs Windows PowerShell";
/// Said once per Windows dispatch whose repository leaves Git's long-path support off.
pub const LONG_PATHS_OFF: &str = "core.longpaths is off, so deep paths in the worktree may fail; enable it with git config --global core.longpaths true";

/// Which shell a host launches agents through and whose filesystem rules cleanup meets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostPlatform {
    /// A per-dispatch `sh` launcher script, run with `/bin/sh` and started in the login shell.
    Unix,
    /// A per-dispatch Windows PowerShell launcher script, run with `powershell -File`.
    Windows,
}

impl HostPlatform {
    pub fn native() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Unix
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorktreeCleanup {
    Removed,
    Missing,
}

/// What cleanup did with the dispatch's Herdr workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceCleanup {
    /// Closed by this cleanup.
    Removed,
    /// Left open: cleanup ran outside a host, or the host refused to close it (the cleanup's
    /// warning says why).
    Kept,
    /// Already closed when cleanup looked, for example by an earlier refused Windows cleanup.
    Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchCleanup {
    Removed,
    Kept,
}

/// Why a branch was retained, independently of the worktree cleanup outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

#[derive(Debug, Clone, PartialEq, Eq)]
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
            (WorktreeCleanup::Missing, _) => CleanupOutcome::Missing,
            (WorktreeCleanup::Removed, BranchCleanup::Removed) => CleanupOutcome::Removed,
            (WorktreeCleanup::Removed, BranchCleanup::Kept) => CleanupOutcome::BranchKept,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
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
                WINDOWS_REMOVAL_TIMEOUT.as_secs() / 60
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchResult {
    /// Fetch failures retain cached refs and are visible to the caller.
    pub warning: Option<String>,
    pub number: u64,
    pub title: String,
    pub assignee: String,
    pub record: Dispatch,
    /// The Herdr agent name to apply once the record is saved, or `None` when a relaunch found
    /// an agent already running in the reused pane.
    pub naming: Option<AgentNaming>,
    /// What to take back when the record cannot be saved.
    pub undo: LaunchUndo,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentNaming {
    pub pane_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchError {
    UnknownTask,
    NoAssignee,
    NoHost,
    /// Windows cannot launch here: no Windows PowerShell, or a path the pane's shell would
    /// rewrite.
    UnsupportedPlatform(String),
    /// Windows: the state directory holds a character the pane's shell would expand in the
    /// launch line.
    UnsafeStateDir(String),
    NeedsGitProject,
    DoneTask,
    ArchivedTask,
    SoftDeletedTask,
    AlreadyDispatched(String),
    /// A relaunch of a dispatch another host owns: only that host can relaunch it.
    OtherHost(AgentHost),
    UnknownAgent(String),
    UnknownBase(String),
    /// No base was given and the repository's default branch (`origin/HEAD`) is unresolved.
    NoDefaultBase(String),
    AgentConfig(String),
    /// A host (Herdr or Rex), git, or gh call failed (`host-failed`).
    Host(String),
    Store(String),
}

impl DispatchError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownTask => "unknown-task",
            Self::NoAssignee => "no-assignee",
            Self::NoHost => "no-host",
            Self::UnsupportedPlatform(_) => "unsupported-platform",
            Self::UnsafeStateDir(_) => "unsafe-state-dir",
            Self::NeedsGitProject => "needs-git-project",
            Self::DoneTask => "done-task",
            Self::ArchivedTask => "archived-task",
            Self::SoftDeletedTask => "soft-deleted-task",
            Self::AlreadyDispatched(_) => "already-dispatched",
            Self::OtherHost(_) => "other-host",
            Self::UnknownAgent(_) => "unknown-agent",
            Self::UnknownBase(_) => "unknown-base",
            Self::NoDefaultBase(_) => "no-default-base",
            Self::AgentConfig(_) => "agent-config",
            Self::Host(_) => "host-failed",
            Self::Store(_) => "store-error",
        }
    }

    /// The same refusal with `note` after its reason: what a failed launch left behind.
    pub fn noting(self, note: &str) -> Self {
        let note = |reason: String| format!("{reason}; {note}");
        match self {
            Self::UnsupportedPlatform(reason) => Self::UnsupportedPlatform(note(reason)),
            Self::UnsafeStateDir(reason) => Self::UnsafeStateDir(note(reason)),
            Self::AgentConfig(reason) => Self::AgentConfig(note(reason)),
            Self::Host(reason) => Self::Host(note(reason)),
            Self::Store(reason) => Self::Store(note(reason)),
            other => Self::Host(note(other.to_string())),
        }
    }
}

impl std::fmt::Display for DispatchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownTask => write!(formatter, "task is not on the board"),
            Self::NoAssignee => write!(formatter, "{NO_ASSIGNEE}"),
            Self::NoHost => write!(formatter, "{NO_HOST}"),
            Self::NeedsGitProject => write!(formatter, "{NEEDS_GIT_PROJECT}"),
            Self::DoneTask => write!(formatter, "completed tasks cannot be dispatched"),
            Self::ArchivedTask => write!(formatter, "archived tasks cannot be dispatched"),
            Self::SoftDeletedTask => write!(formatter, "deleted tasks cannot be dispatched"),
            Self::AlreadyDispatched(path) => write!(
                formatter,
                "already dispatched in {path}, use --again to relaunch"
            ),
            Self::OtherHost(host) => write!(formatter, "{}", other_host(*host, "relaunch it")),
            Self::UnknownAgent(name) => write!(formatter, "unknown agent {name}"),
            Self::UnknownBase(reason)
            | Self::NoDefaultBase(reason)
            | Self::UnsupportedPlatform(reason)
            | Self::UnsafeStateDir(reason)
            | Self::AgentConfig(reason)
            | Self::Host(reason)
            | Self::Store(reason) => {
                write!(formatter, "{reason}")
            }
        }
    }
}

impl std::error::Error for DispatchError {}

/// Why a workspace's root pane could not be found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootPaneError {
    /// Herdr answered that the workspace does not exist (`workspace_not_found`).
    WorkspaceGone(String),
    /// Anything else: Herdr could not run, exited non-zero, or answered something unreadable.
    /// This says nothing about whether the workspace or its agent is still there.
    Failed(String),
}

impl std::fmt::Display for RootPaneError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WorkspaceGone(reason) | Self::Failed(reason) => write!(formatter, "{reason}"),
        }
    }
}

impl From<String> for RootPaneError {
    fn from(reason: String) -> Self {
        Self::Failed(reason)
    }
}

/// Why [`DispatchHost::open_agent_session`] has no tab to hand back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenSessionError {
    /// No tab opened, or the one that opened was closed again.
    Failed(String),
    /// The host took the request but its answer names no tab: one may be open, running the
    /// agent in the worktree, so the checkout stays.
    Uncertain(String),
}

impl From<String> for OpenSessionError {
    fn from(reason: String) -> Self {
        Self::Failed(reason)
    }
}

impl From<&str> for RootPaneError {
    fn from(reason: &str) -> Self {
        Self::Failed(reason.to_string())
    }
}

/// Where a relaunch runs the agent in an open session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reuse {
    /// Type the launch line into this pane: it holds a bare shell in the worktree.
    Type(String),
    /// The agent in this pane exited and nothing runs there: open a new agent block beside it
    /// in the same session, then close this one ([`DispatchHost::replace_agent_pane`]).
    Replace(String),
    /// The agent's pane was closed and nothing else in the session could be the agent: open a
    /// new agent block beside this pane, closing nothing ([`DispatchHost::add_agent_pane`]).
    Add(String),
}

/// What Herdr reports in a pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneAgent {
    Absent,
    /// An agent, under its live Herdr name (`None` when unnamed).
    Present {
        name: Option<String>,
    },
}

/// A dispatched agent's pane, found by [`DispatchHost::find_agent`], with what the host
/// reports in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundAgent {
    pub pane: String,
    /// The pane's label, when the lookup that found the pane read one; `None` when it read
    /// none or did not read labels.
    pub label: Option<String>,
    pub agent: PaneAgent,
}

/// Why a prompt did not reach an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptError {
    /// The agent waits on a permission prompt or question (`agent_blocked`); nothing was sent.
    AgentBlocked,
    /// The pane no longer holds the named agent; nothing was sent.
    NotInPane,
    /// Anything else: Herdr could not run, the agent was not found, or Herdr failed.
    Failed(String),
}

/// What a pane carries that outlives its agent's name: the label tsk gave it and its working
/// directory. Herdr keeps a pane's label across a server restart, while an agent's name is
/// cleared even when Herdr resumes the agent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PaneAnchor {
    pub label: Option<String>,
    pub cwd: Option<String>,
}

/// Why naming the agent in a pane failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenameError {
    /// The host refused: another agent holds the name, or the pane holds no agent.
    Refused(String),
    /// The host could not answer.
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedWorktree {
    pub path: PathBuf,
    pub branch: String,
    pub workspace_id: String,
    pub root_pane_id: String,
}

/// Process seam for git and Herdr. Tests implement this without spawning either binary.
pub trait DispatchHost {
    fn is_git_repo(&mut self, project: &Path) -> Result<bool, String>;
    fn resolve_base(&mut self, _project: &Path) -> Result<String, String> {
        Err("dispatch base resolution is not supported".into())
    }
    fn resolve_base_choice(
        &mut self,
        project: &Path,
        explicit: Option<&str>,
    ) -> Result<crate::git_base::ResolvedBase, String> {
        let reference = match explicit {
            Some(base) => base.to_string(),
            None => self.resolve_base(project)?,
        };
        Ok(crate::git_base::ResolvedBase {
            full_ref: format!("refs/heads/{reference}"),
            reference,
            commit: None,
            remote: None,
            warning: None,
        })
    }
    /// [`Self::resolve_base_choice`] from refs already fetched, for a preview: no network.
    fn resolve_base_cached(
        &mut self,
        project: &Path,
        explicit: Option<&str>,
    ) -> Result<crate::git_base::ResolvedBase, String> {
        self.resolve_base_choice(project, explicit)
    }
    /// Whether a first dispatch must not take `branch`: a local or remote-tracking branch of that
    /// name, or a registered worktree in the directory dispatch would derive from it, exists.
    fn branch_taken(&mut self, _project: &Path, _branch: &str) -> Result<bool, String> {
        Ok(false)
    }
    /// The root a new worktree of `project` checks out under, as `<root>/<repo>/<directory>`:
    /// what `--show-prompt` predicts from. `None` when the host cannot tell; an error is a
    /// `config.toml` fault, checked before anything is created.
    fn worktree_root(&self, _project: &Path) -> Result<Option<PathBuf>, String> {
        Ok(None)
    }
    fn create_worktree(
        &mut self,
        project: &Path,
        branch: &str,
        base: Option<&str>,
        label: &str,
    ) -> Result<CreatedWorktree, String>;
    /// Open a Herdr workspace on an existing worktree: a relaunch whose workspace was closed.
    fn open_worktree(
        &mut self,
        _project: &Path,
        _worktree: &Path,
        _label: &str,
    ) -> Result<CreatedWorktree, String> {
        Err("reopening a worktree is not supported".into())
    }
    fn inspect_cleanup(
        &mut self,
        _project: &Path,
        _dispatch: &Dispatch,
        _host_kind: HostKind,
    ) -> Result<CleanupInspection, String> {
        Err("cleanup inspection is not supported".into())
    }
    /// Same inspection from the refs already on disk: the board's cleanup card opens on this
    /// without waiting for the network.
    fn inspect_cleanup_cached(
        &mut self,
        project: &Path,
        dispatch: &Dispatch,
        host_kind: HostKind,
    ) -> Result<CleanupInspection, String> {
        self.inspect_cleanup(project, dispatch, host_kind)
    }
    /// Start the recorded base's fetch and ancestry recheck off the event loop. `None` means
    /// the cached verdict is already current (no remote, or fetched inside the fetch window).
    fn begin_merge_check(&mut self, _project: &Path, _dispatch: &Dispatch) -> Option<MergeCheck> {
        None
    }
    fn remove_host_worktree(&mut self, _workspace_id: &str) -> Result<(), String> {
        Err("host worktree removal is not supported".into())
    }
    fn remove_git_worktree(&mut self, _project: &Path, _worktree: &Path) -> Result<(), String> {
        Err("git worktree removal is not supported".into())
    }
    fn delete_branch(&mut self, _project: &Path, _branch: &str) -> Result<(), String> {
        Err("git branch removal is not supported".into())
    }
    /// Recheck the latest tip after worktree removal, then delete only that exact tip.
    fn delete_merged_branch(
        &mut self,
        project: &Path,
        branch: &str,
        _base_ref: &str,
    ) -> Result<BranchDeletion, String> {
        self.delete_branch(project, branch)?;
        Ok(BranchDeletion::Removed)
    }
    /// The PR whose head is `branch`, through `gh pr view` in `project`. The default has no
    /// `gh`, so every caller behaves as before pull requests were known.
    fn pull_request(&mut self, _project: &Path, _branch: &str) -> PrLookup {
        Err(PrLookupError::Missing)
    }
    /// `gh pr merge <branch> --<method> --match-head-commit <head>`; gh's reason on failure.
    fn merge_pull_request(
        &mut self,
        _project: &Path,
        _branch: &str,
        _method: MergeMethod,
        _head: &str,
    ) -> Result<(), String> {
        Err(PrLookupError::Missing.message())
    }
    /// The local branch's tip commit; `None` when the branch is gone.
    fn branch_tip(&mut self, _project: &Path, _branch: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    /// Delete `branch` only while its tip is still `tip`, without an ancestry check: GitHub
    /// confirmed this exact tip merged. Never one checked out in another worktree.
    fn delete_branch_at_tip(
        &mut self,
        project: &Path,
        branch: &str,
        _tip: &str,
    ) -> Result<BranchDeletion, String> {
        self.delete_branch(project, branch)?;
        Ok(BranchDeletion::Removed)
    }
    /// Whether `branch` is still on `remote`, after a merge.
    fn remote_branch_exists(
        &mut self,
        _project: &Path,
        _remote: &str,
        _branch: &str,
    ) -> Result<bool, String> {
        Err("remote branch check is not supported".into())
    }
    /// Wait between remote-branch checks after a merge. Only the real host sleeps.
    fn pause(&mut self, _duration: Duration) {}
    /// Whether GitHub deletes a merged pull request's branch in `project`'s repository
    /// (`deleteBranchOnMerge`): `None` when the host cannot say.
    fn delete_branch_on_merge(&mut self, _project: &Path) -> Option<bool> {
        None
    }
    /// Keep `pr`, which GitHub just showed merged, for the next [`Self::pull_request`] of
    /// `branch` in `project`: the cleanup after a merge then needs neither a fetch nor gh.
    fn note_merged(&mut self, _project: &Path, _branch: &str, _pr: &PullRequest) {}
    /// Whether a merged pull request of `branch` waits for its cleanup ([`Self::note_merged`]).
    fn merge_noted(&self, _project: &Path, _branch: &str) -> bool {
        false
    }
    /// Start a cleanup card's PR lookup off the event loop. This default runs inline.
    fn begin_pr_probe(&mut self, project: &Path, branch: &str) -> PrProbe
    where
        Self: Sized,
    {
        let probe = PrProbe::default();
        probe.complete(pr::probe(self, project, branch));
        probe
    }
    /// Run a board `m`'s merges off the event loop, filling `job`. This default runs inline.
    fn begin_merges(&mut self, job: pr::MergeJob, rows: Vec<MergeRow>, method: MergeMethod)
    where
        Self: Sized,
    {
        pr::run_merge_job(&job, &rows, method, self);
    }
    /// Run a board cleanup's host work off the event loop, filling `job`: the board polls it
    /// and applies each row's outcome as it lands. This default runs inline.
    fn begin_cleanup(&mut self, job: CleanupJob, plan: Vec<CleanupPlanRow>, host_kind: HostKind)
    where
        Self: Sized,
    {
        run_cleanup_job(&job, &plan, host_kind, self);
    }
    /// The workspace's root pane. Only Herdr's own `workspace_not_found` is
    /// [`RootPaneError::WorkspaceGone`].
    fn root_pane(&mut self, workspace_id: &str) -> Result<String, RootPaneError>;
    /// Where a relaunch runs the agent in the recorded workspace on `worktree`: the pane it
    /// types into, or (a host that [`Self::launches_as_command`]) the exited agent's pane to
    /// [`Self::replace_agent_pane`]. Such a host types only into a bare shell there. A host
    /// that types answers [`Self::agent_pane`], the pane the start route checked.
    fn reusable_pane(
        &mut self,
        workspace_id: &str,
        agent: &str,
        _worktree: &Path,
    ) -> Result<Reuse, RootPaneError> {
        self.agent_pane(workspace_id, agent).map(Reuse::Type)
    }
    /// Open a new pane running `command` in `worktree`, labelled `label`, in the session of the
    /// exited agent's `pane_id`, then close that pane: `(new pane id, why the old pane stayed
    /// open)`. Nothing is closed when the new pane does not open.
    fn replace_agent_pane(
        &mut self,
        _pane_id: &str,
        _label: &str,
        _worktree: &Path,
        _command: &[String],
    ) -> Result<(String, Option<String>), String> {
        Err("this host cannot replace an agent pane".into())
    }
    /// Open a new pane running `command` in `worktree`, labelled `label`, beside `anchor` in its
    /// session, after the agent's own pane was closed: the new pane id. Nothing is closed.
    fn add_agent_pane(
        &mut self,
        _anchor: &str,
        _label: &str,
        _worktree: &Path,
        _command: &[String],
    ) -> Result<String, String> {
        Err("this host cannot add an agent pane".into())
    }
    /// The pane of the agent named `agent` (`t<n>-<assignee>`) in the recorded workspace. Hosts
    /// with one agent pane per workspace answer [`Self::root_pane`]; Rex matches the block by
    /// its label, never another task's; Herdr takes the pane labelled `agent`, else the root
    /// pane.
    fn agent_pane(&mut self, workspace_id: &str, _agent: &str) -> Result<String, RootPaneError> {
        self.root_pane(workspace_id)
    }
    /// The pane of the agent `agent` names in `workspace_id` ([`Self::agent_pane`], or
    /// [`Self::root_pane`] without a name) and what runs there ([`Self::pane_agent`]). A host
    /// reuses the listing that found the pane where it can; a failed agent read is
    /// [`RootPaneError::Failed`].
    fn find_agent(
        &mut self,
        workspace_id: &str,
        agent: Option<&str>,
    ) -> Result<FoundAgent, RootPaneError> {
        let pane = match agent {
            Some(agent) => self.agent_pane(workspace_id, agent)?,
            None => self.root_pane(workspace_id)?,
        };
        let agent = self.pane_agent(&pane).map_err(RootPaneError::Failed)?;
        Ok(FoundAgent {
            pane,
            label: None,
            agent,
        })
    }
    /// Label the agent's pane `label`. Rex labels the block before a relaunch types into it
    /// (the label liveness and replies match); Herdr labels the pane once the agent there
    /// carries that name, so the label outlives a server restart that clears the name.
    fn label_pane(&mut self, _pane_id: &str, _label: &str) -> Result<(), String> {
        Ok(())
    }
    /// The label and working directory of `pane_id`. Hosts that keep neither answer an empty
    /// anchor, which never lets [`deliver_reply`] rename an unnamed agent.
    fn pane_anchor(&mut self, _pane_id: &str) -> Result<PaneAnchor, String> {
        Ok(PaneAnchor::default())
    }
    /// One attempt to name the agent in `pane_id` `name` (`herdr agent rename`), never retried.
    fn rename_agent(&mut self, _pane_id: &str, _name: &str) -> Result<(), RenameError> {
        Err(RenameError::Refused(
            "this host cannot rename an agent".into(),
        ))
    }
    fn run_in_pane(&mut self, pane_id: &str, command: &str) -> Result<(), String>;
    /// Whether this host starts the agent as a new tab's command (Rex) rather than typing
    /// a launch line into the pane its worktree workspace opened with (Herdr). Such a host
    /// labels the agent at launch, so there is nothing to name afterwards.
    fn launches_as_command(&self) -> bool {
        false
    }
    /// Open the tab that runs `command` in `worktree`, labelled `label`: `(workspace id,
    /// pane id)`. `near` is the workspace a relaunch replaces, whose session the tab goes back
    /// to while it is open. Only a host that [`Self::launches_as_command`] has one.
    fn open_agent_session(
        &mut self,
        _near: Option<&str>,
        _label: &str,
        _worktree: &Path,
        _command: &[String],
    ) -> Result<(String, String), OpenSessionError> {
        Err(OpenSessionError::Failed(
            "this host cannot open an agent session".into(),
        ))
    }
    /// The platform whose launch line and cleanup rules apply. Test hosts default to Unix.
    fn platform(&self) -> HostPlatform {
        HostPlatform::Unix
    }
    /// Store a launcher script for the dispatch in `workspace_id` and return its path.
    /// It lives under the state dir, never inside the worktree, so it is never committed.
    /// Where the launcher for the dispatch in `workspace_id` goes: absolute, so the pane finds
    /// it from the worktree.
    fn launcher_path(&self, workspace_id: &str) -> Result<PathBuf, String> {
        unwritten_launcher(workspace_id)
    }
    /// The batch file a Windows profile's `program` resolves to when the launcher would find
    /// nothing else to run ([`crate::agents::batch_only_program`]), with the profile's `env`
    /// applied as the launcher applies it. `None` when it finds something it may run.
    fn batch_only_program(
        &self,
        _program: &str,
        _env: &std::collections::BTreeMap<String, String>,
    ) -> Option<PathBuf> {
        None
    }
    /// The trusted Windows PowerShell that runs launchers, never one found from the worktree.
    fn powershell_path(&self) -> Result<PathBuf, String> {
        Ok(PathBuf::from(
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
        ))
    }
    fn write_launcher(&mut self, workspace_id: &str, _script: &str) -> Result<PathBuf, String> {
        unwritten_launcher(workspace_id)
    }
    /// Delete a launcher the agent never ran (a launched one deletes itself). Best effort.
    fn remove_launcher(&mut self, _workspace_id: &str) {}
    /// Whether Git may create paths longer than Windows' MAX_PATH in `project`'s checkouts.
    fn long_paths_enabled(&mut self, _project: &Path) -> Result<bool, String> {
        Ok(true)
    }
    /// The pause before cleanup checks a worktree again that files still in use blocked: a
    /// closed workspace's agent may take a moment to exit.
    fn wait_before_retry(&mut self) {}
    /// Close a Herdr workspace without touching its checkout (Windows cleanup closes before it
    /// checks and removes).
    /// Close the workspace of task `number`'s dispatch, `workspace_id`. Rex needs the task to
    /// tell its agent from other work in a session a dispatch from before tabs opened.
    fn close_task_workspace(&mut self, workspace_id: &str, _number: u64) -> Result<(), String> {
        self.close_workspace(workspace_id)
    }
    fn close_workspace(&mut self, _workspace_id: &str) -> Result<(), String> {
        Err("workspace close is not supported by this host".into())
    }
    /// Record that a Windows removal of the worktree in `workspace_id` is under way (`true`)
    /// or settled (`false`). The mark outlives tsk.
    fn mark_removal(&mut self, _workspace_id: &str, _started: bool) {}
    /// What a marked removal that never settled left behind, or `None` when none is marked or
    /// the worktree holds changes other than the removal's deletions.
    fn interrupted_removal(
        &mut self,
        _project: &Path,
        _worktree: &Path,
        _workspace_id: &str,
    ) -> Result<Option<RemovalState>, String> {
        Ok(None)
    }
    /// Whether the worktree holds uncommitted work, untracked files included.
    fn worktree_dirty(&mut self, _worktree: &Path) -> Result<bool, String> {
        Ok(false)
    }
    /// Remove the worktree with git, marking the removal as started for the next run.
    fn remove_marked_worktree(
        &mut self,
        project: &Path,
        worktree: &Path,
        workspace_id: &str,
    ) -> Result<(), String> {
        self.mark_removal(workspace_id, true);
        self.remove_git_worktree(project, worktree)
    }
    /// What a failed Windows removal left behind.
    fn removal_state(&mut self, _project: &Path, _worktree: &Path) -> Result<RemovalState, String> {
        Ok(RemovalState::Intact)
    }
    /// Why removing `worktree` now would fail partway on Windows, if it would.
    fn removal_blocker(
        &mut self,
        _project: &Path,
        _worktree: &Path,
    ) -> Result<Option<RemovalBlock>, String> {
        Ok(None)
    }
    /// Whether Herdr currently detects an agent in `pane_id`.
    fn pane_has_agent(&mut self, _pane_id: &str) -> Result<bool, String> {
        Err("agent detection is not supported".into())
    }
    /// The agent Herdr detects in `pane_id`, with its live name. Hosts that only answer
    /// [`Self::pane_has_agent`] report an unnamed agent, which never receives a reply.
    fn pane_agent(&mut self, pane_id: &str) -> Result<PaneAgent, String> {
        self.pane_has_agent(pane_id).map(|present| {
            if present {
                PaneAgent::Present { name: None }
            } else {
                PaneAgent::Absent
            }
        })
    }
    /// Submit `text` to the agent in `pane_id` (`herdr agent prompt`), as one message. Herdr
    /// queues it behind a working turn; it refuses an agent waiting on a prompt.
    /// [`Self::prompt_agent`] for the agent named `name`, which a host that reads the name
    /// together with the agent's state checks once more right before it sends.
    fn prompt_named(&mut self, pane_id: &str, _name: &str, text: &str) -> Result<(), PromptError> {
        self.prompt_agent(pane_id, text)
    }
    fn prompt_agent(&mut self, _pane_id: &str, _text: &str) -> Result<(), PromptError> {
        Err(PromptError::Failed(
            "agent prompts are not supported".into(),
        ))
    }
    /// Read the agent in `pane` once more and submit `text` only while it is `name`, in one
    /// check: a gone agent or another name is [`PromptError::NotInPane`]. `None` when the host
    /// checks and sends in two steps ([`Self::pane_agent`], then [`Self::prompt_named`]), which
    /// [`deliver_reply`] then runs. Never used for a Herdr dispatch, which may need its agent
    /// named again between the check and the send.
    fn prompt_if_named(
        &mut self,
        _pane: &str,
        _name: &str,
        _text: &str,
    ) -> Option<Result<(), PromptError>> {
        None
    }
    /// Launch each task in order, off the event loop where the host can. Outcomes land on the
    /// returned batch one by one; nothing is recorded on any task here. The default runs every
    /// launch before returning (test hosts); the system host runs them on its own thread.
    fn begin_launches(&mut self, jobs: Vec<EligibleDispatch>) -> LaunchBatch
    where
        Self: Sized,
    {
        let batch = LaunchBatch::new(jobs.len());
        for job in jobs {
            let outcome = launch_bulk_job(&job, self);
            batch.land(job, outcome);
        }
        batch
    }
    /// Check which `projects` are git repositories, off the event loop where the host can. The
    /// default answers before returning (test hosts).
    fn begin_git_checks(&mut self, projects: Vec<PathBuf>) -> GitChecks
    where
        Self: Sized,
    {
        let checks = GitChecks::default();
        checks.finish(check_git_projects(projects, self));
        checks
    }
    /// Inspect each planned dispatch for a cleanup card, off the event loop where the host can.
    /// The default inspects every one before returning (test hosts).
    fn begin_cleanup_inspections(
        &mut self,
        plans: Vec<CleanupPlanRow>,
        host_kind: HostKind,
    ) -> InspectionBatch
    where
        Self: Sized,
    {
        let batch = InspectionBatch::new(plans.len());
        for (index, plan) in plans.iter().enumerate() {
            batch.land(index, inspect_planned(plan, host_kind, self));
        }
        batch
    }
    /// Send each reply or closing message to its running agent, off the event loop where the
    /// host can. The default sends every one before returning (test hosts).
    fn begin_replies(&mut self, jobs: Vec<ReplyJob>) -> ReplyBatch
    where
        Self: Sized,
    {
        let batch = ReplyBatch::default();
        batch.finish(run_reply_jobs(&jobs, self));
        batch
    }
}

/// One message owed to a running agent, with what sending it needs, so it can be sent off the
/// board's event loop.
#[derive(Debug, Clone)]
pub struct ReplyJob {
    /// The task as saved by the change that closed its record.
    pub task: Task,
    /// What the start route found before that save; `None` asks right before sending.
    pub check: Option<AgentCheck>,
    pub message: ClosingMessage,
    /// The status the status-row line names: `started` or `ready`.
    pub status: &'static str,
    pub host_kind: HostKind,
}

/// How one [`ReplyJob`] went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyOutcome {
    pub status: &'static str,
    pub assignee: String,
    pub message: ClosingMessage,
    pub delivery: Delivery,
}

/// Send each job in order; a job with nothing to send (no live dispatch) has no outcome.
pub fn run_reply_jobs(jobs: &[ReplyJob], host: &mut impl DispatchHost) -> Vec<ReplyOutcome> {
    jobs.iter()
        .filter_map(|job| {
            let assignee = job.task.agent_assignee()?.to_string();
            let check = match &job.check {
                Some(check) => check.clone(),
                None => start_route_checked(&job.task, crate::domain::OWNER, job.host_kind, host).1,
            };
            let text = job.message.text.as_deref();
            let delivery = deliver_reply(&job.task, &check, job.message.label, text, host)?;
            Some(ReplyOutcome {
                status: job.status,
                assignee,
                message: job.message.clone(),
                delivery,
            })
        })
        .collect()
}

/// A cleanup card's inspections running off the event loop, one slot per planned dispatch.
#[derive(Debug, Clone, Default)]
pub struct InspectionBatch(std::sync::Arc<std::sync::Mutex<InspectionSlots>>);

#[derive(Debug, Default)]
struct InspectionSlots {
    results: Vec<Option<Result<CleanupPreview, CleanupError>>>,
    waker: WorkerWaker,
}

impl InspectionBatch {
    pub fn new(plans: usize) -> Self {
        let batch = Self::default();
        batch.slots().results = vec![None; plans];
        batch
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, InspectionSlots> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Wake the board through `waker` whenever an inspection lands.
    pub fn wake_with(&self, waker: WorkerWaker) {
        self.slots().waker = waker;
    }

    pub fn land(&self, index: usize, result: Result<CleanupPreview, CleanupError>) {
        let waker = {
            let mut slots = self.slots();
            if let Some(slot) = slots.results.get_mut(index) {
                *slot = Some(result);
            }
            slots.waker.clone()
        };
        waker.wake(WorkerEvent::CleanupInspected);
    }

    /// Every inspection, in plan order, once all have landed.
    pub fn results(&self) -> Option<Vec<Result<CleanupPreview, CleanupError>>> {
        self.slots().results.iter().cloned().collect()
    }
}

/// Deliveries running off the event loop, filled in once every one is sent.
#[derive(Debug, Clone, Default)]
pub struct ReplyBatch(std::sync::Arc<std::sync::Mutex<Option<Vec<ReplyOutcome>>>>);

impl ReplyBatch {
    pub fn finish(&self, outcomes: Vec<ReplyOutcome>) {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(outcomes);
    }

    /// The outcomes once every delivery ran.
    pub fn take(&self) -> Option<Vec<ReplyOutcome>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }
}

/// The outcomes of a bulk launch, landing in launch order while the launches run.
#[derive(Debug, Clone)]
pub struct LaunchBatch(std::sync::Arc<std::sync::Mutex<LaunchBatchState>>);

type LandedLaunch = (EligibleDispatch, Result<Launched, DispatchError>);

#[derive(Debug, Default)]
struct LaunchBatchState {
    total: usize,
    landed: std::collections::VecDeque<LandedLaunch>,
    taken: usize,
}

impl LaunchBatch {
    pub fn new(total: usize) -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(
            LaunchBatchState {
                total,
                ..LaunchBatchState::default()
            },
        )))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, LaunchBatchState> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn land(&self, job: EligibleDispatch, outcome: Result<Launched, DispatchError>) {
        self.state().landed.push_back((job, outcome));
    }

    /// Every outcome landed since the last take, oldest first.
    pub fn take_landed(&self) -> Vec<LandedLaunch> {
        let mut state = self.state();
        let landed = state.landed.drain(..).collect::<Vec<_>>();
        state.taken += landed.len();
        landed
    }

    /// Outcomes already handed to the board.
    pub fn taken(&self) -> usize {
        self.state().taken
    }

    /// Every launch has landed, taken or not: a host that launches inline.
    pub fn all_landed(&self) -> bool {
        let state = self.state();
        state.taken + state.landed.len() >= state.total
    }

    /// Every launch has landed and been taken.
    pub fn finished(&self) -> bool {
        let state = self.state();
        state.taken >= state.total && state.landed.is_empty()
    }
}

/// How long dispatch waits for Herdr to detect the launched agent before leaving it unnamed.
/// Generous: an agent's first start can take many seconds (on Windows above all, or behind a
/// first-run prompt). Neither the board nor `tsk dispatch` waits on it: the board names from
/// a thread, the CLI from a detached helper process.
const AGENT_DETECTION_TIMEOUT: Duration = Duration::from_secs(30);
const AGENT_DETECTION_POLL: Duration = Duration::from_millis(250);
/// How long cleanup waits before its one retry of a removal refused by files in use.
const REMOVAL_RETRY_DELAY: Duration = Duration::from_secs(2);
/// How long a Windows `git worktree remove` may take. It deletes ignored build output too
/// (`target`, `node_modules`), file by file, so the bound is minutes; stopping it partway is
/// what this avoids, and [`RemovalState`] reports honestly when it happens anyway.
pub const WINDOWS_REMOVAL_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// The real host: git and Herdr processes. Launchers and removal marks go under
/// `state_dir`. There is no default: every host names the store it writes beside, so a test
/// cannot reach the real one.
#[derive(Debug, Clone)]
pub struct SystemDispatchHost {
    state_dir: PathBuf,
    /// The GitHub CLI: `gh` from PATH (`gh.exe` on Windows).
    gh: PathBuf,
    /// The terminal host the worktree, workspace, and agent calls go to. Herdr unless
    /// [`Self::on`] says otherwise, so a test host never reaches a live Rex.
    kind: HostKind,
    /// Rex worktrees this host created whose tab has not opened yet, by provisional
    /// workspace id: `(project, worktree)`, so a failed launch can take the worktree back.
    rex_pending: std::collections::HashMap<String, (PathBuf, PathBuf)>,
    /// The Rex CLI: `rex` from PATH. Tests point it at a stub.
    rex: PathBuf,
    /// Where in Rex tsk runs (`REX_BLOCK`, `REX_SESSION`): a dispatch opens its tab in that
    /// session.
    rex_here: rex::RexHere,
    /// Pull requests a merge just saw merged, by project and branch, until the cleanup after
    /// it looks them up once ([`DispatchHost::note_merged`]). Shared with the clones that run
    /// merges and cleanups off the event loop.
    merged: MergedPrs,
    /// Each repository's `deleteBranchOnMerge`, once gh answered it.
    delete_on_merge: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<PathBuf, bool>>>,
    /// Set for the length of one batch dispatch or bulk cleanup: what it learned of each
    /// repository once.
    probes: Option<RepoProbeCache>,
    /// Tells the board that work this host runs off its event loop landed.
    waker: WorkerWaker,
}

/// [`SystemDispatchHost::merged`].
type MergedPrs =
    std::sync::Arc<std::sync::Mutex<std::collections::HashMap<(PathBuf, String), PullRequest>>>;

impl SystemDispatchHost {
    pub fn in_state_dir(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            gh: PathBuf::from("gh"),
            kind: HostKind::Herdr,
            rex_pending: std::collections::HashMap::new(),
            rex: PathBuf::from("rex"),
            rex_here: rex::RexHere::default(),
            merged: MergedPrs::default(),
            delete_on_merge: std::sync::Arc::default(),
            probes: None,
            waker: WorkerWaker::none(),
        }
    }

    /// Wake the board through `waker` whenever work this host runs off its event loop lands.
    pub fn waking(mut self, waker: WorkerWaker) -> Self {
        self.waker = waker;
        self
    }

    /// A clone for one batch, sharing a fresh [`RepoProbeCache`].
    fn for_batch(&self) -> Self {
        Self {
            probes: Some(RepoProbeCache::default()),
            ..self.clone()
        }
    }

    /// The host of this process: the one [`HostKind::detect`] names, opening Rex dispatch tabs
    /// in the session tsk runs in.
    pub fn detected(state_dir: impl Into<PathBuf>) -> Self {
        Self::in_state_dir(state_dir)
            .on(HostKind::detect())
            .in_rex(HostKind::rex_here())
    }

    /// Open Rex dispatch tabs in the session `here` names. Tests name the stub's.
    pub fn in_rex(mut self, here: rex::RexHere) -> Self {
        self.rex_here = here;
        self
    }

    /// Open Rex dispatch tabs in `session`, as `REX_SESSION` names it. Tests name the stub's.
    pub fn in_rex_session(self, session: Option<String>) -> Self {
        self.in_rex(rex::RexHere {
            block: None,
            session,
        })
    }

    /// Talk to `kind`'s host: [`HostKind::Rex`] sends worktree, session, and agent calls to
    /// git and Rex; anything else keeps Herdr's.
    pub fn on(mut self, kind: HostKind) -> Self {
        self.kind = kind;
        self
    }

    /// Run this `rex` instead of the one on PATH: tests point it at a stub.
    pub fn with_rex(mut self, program: impl Into<PathBuf>) -> Self {
        self.rex = program.into();
        self
    }

    fn rex(&self) -> bool {
        self.kind == HostKind::Rex
    }

    /// Run this `gh` instead of the one on PATH: tests point it at a stub.
    pub fn with_gh(mut self, program: impl Into<PathBuf>) -> Self {
        self.gh = program.into();
        self
    }

    /// The mark of a Windows removal under way, beside the store.
    fn removal_mark(&self, workspace_id: &str) -> Result<PathBuf, String> {
        let launcher = self.launcher_file(workspace_id)?;
        let directory = launcher
            .parent()
            .and_then(Path::parent)
            .expect("launcher sits in the state dir");
        let name = format!("{}.removing", launcher_stem(workspace_id));
        Ok(directory.join("cleanups").join(name))
    }

    fn launcher_file(&self, workspace_id: &str) -> Result<PathBuf, String> {
        let path = self
            .state_dir
            .join("launchers")
            .join(launcher_file_name(workspace_id, HostPlatform::native()));
        // The pane resolves a relative path against the worktree, not where tsk wrote it.
        std::path::absolute(&path)
            .map_err(|error| format!("could not resolve {}: {error}", path.display()))
    }
}

/// Windows' MAX_PATH, in UTF-16 units, including the terminating null.
const MAX_PATH: usize = 260;

/// Whether any path under `root` is too long for Git to delete without `core.longpaths`.
fn has_long_path(root: &Path) -> Result<bool, String> {
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let entries = std::fs::read_dir(&directory)
            .map_err(|error| format!("could not read {}: {error}", directory.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| error.to_string())?;
            let path = entry.path();
            if path.to_string_lossy().encode_utf16().count() >= MAX_PATH {
                return Ok(true);
            }
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                pending.push(path);
            }
        }
    }
    Ok(false)
}

/// Windows refuses to rename a directory while any process holds a handle inside it without
/// delete sharing (an open file, a running program, a shell's working directory): the same
/// handles that would stop a removal halfway. Rename the checkout aside and straight back.
fn worktree_in_use(worktree: &Path) -> Result<bool, String> {
    const ACCESS_DENIED: i32 = 5;
    const SHARING_VIOLATION: i32 = 32;
    restore_checked_aside(worktree)?;
    let aside = checked_aside(worktree);
    match std::fs::rename(worktree, &aside) {
        Ok(()) => std::fs::rename(&aside, worktree)
            .map(|()| false)
            .map_err(|error| {
                format!(
                    "could not move {} back from {}: {error}",
                    worktree.display(),
                    aside.display()
                )
            }),
        Err(error)
            if matches!(
                error.raw_os_error(),
                Some(ACCESS_DENIED | SHARING_VIOLATION)
            ) =>
        {
            Ok(true)
        }
        Err(error) => Err(format!("could not check {}: {error}", worktree.display())),
    }
}

/// Where [`worktree_in_use`] moves a checkout for the moment of its check.
fn checked_aside(worktree: &Path) -> PathBuf {
    let mut aside = worktree.as_os_str().to_owned();
    aside.push(".tsk-cleanup-check");
    PathBuf::from(aside)
}

/// Move back a checkout an interrupted [`worktree_in_use`] left aside, before anything reads
/// the worktree as missing and records it cleaned.
fn restore_checked_aside(worktree: &Path) -> Result<(), String> {
    let aside = checked_aside(worktree);
    if worktree.symlink_metadata().is_err() && aside.is_dir() {
        std::fs::rename(&aside, worktree).map_err(|error| {
            format!(
                "could not move {} back from {}: {error}",
                worktree.display(),
                aside.display()
            )
        })?;
    }
    Ok(())
}

/// A host without launchers refuses; test hosts get a path they never write, so the Unix
/// launch line stays the only thing they see.
#[cfg(not(test))]
fn unwritten_launcher(_workspace_id: &str) -> Result<PathBuf, String> {
    Err("launchers are not supported".into())
}

#[cfg(test)]
fn unwritten_launcher(workspace_id: &str) -> Result<PathBuf, String> {
    let name = launcher_file_name(workspace_id, HostPlatform::Unix);
    Ok(PathBuf::from(format!("/tsk/launchers/{name}")))
}

/// One launcher per Herdr workspace: a relaunch in the same workspace replaces it, and cleanup
/// finds it from the dispatch record alone.
fn launcher_file_name(workspace_id: &str, platform: HostPlatform) -> String {
    let extension = match platform {
        HostPlatform::Unix => "sh",
        HostPlatform::Windows => "ps1",
    };
    format!("{}.{extension}", launcher_stem(workspace_id))
}

fn launcher_stem(workspace_id: &str) -> String {
    let safe = workspace_id
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    format!("dispatch-{safe}")
}

/// The pane line that runs a Windows launcher. Herdr can only type a line into the pane's
/// shell, which may be Windows PowerShell, PowerShell 7, cmd, or a POSIX shell such as Git
/// Bash. The line reads literally in all of them: the trusted PowerShell by absolute path,
/// unquoted and with forward slashes, and the launcher in double quotes, refused when it holds
/// a character any of those shells would still expand inside them.
pub fn powershell_launch_line(powershell: &Path, launcher: &Path) -> Result<String, DispatchError> {
    let powershell = powershell.to_string_lossy().replace('\\', "/");
    if !windows_absolute(&powershell)
        || !powershell
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || ":/._-".contains(character))
    {
        return Err(DispatchError::UnsupportedPlatform(format!(
            "Windows PowerShell at {powershell} cannot be typed safely into the pane"
        )));
    }
    let launcher = launcher.to_string_lossy().replace('\\', "/");
    if !windows_absolute(&launcher) {
        return Err(DispatchError::Host(format!(
            "launcher path {launcher} is not absolute"
        )));
    }
    if let Some(character) = launcher.chars().find(|character| {
        character.is_control() || "$`%\"!\u{201c}\u{201d}\u{201e}".contains(*character)
    }) {
        let directory = launcher
            .rsplit_once("/launchers/")
            .map_or(launcher.as_str(), |(directory, _)| directory);
        return Err(DispatchError::UnsafeStateDir(format!(
            "the state directory {directory} contains {character:?}, which the pane's shell \
             would expand; use a state directory without $ ` % \" or !"
        )));
    }
    Ok(format!(
        "{powershell} -NoProfile -ExecutionPolicy Bypass -File \"{launcher}\""
    ))
}

/// The pane line that runs a Unix launcher: `/bin/sh "<launcher>"`, the only text the pane's
/// shell parses. It reads literally in sh, bash, zsh, fish, and nushell: the launcher is
/// refused when it holds a character any of them would still expand or escape inside double
/// quotes (or bash's history expansion would read).
pub fn sh_launch_line(launcher: &Path) -> Result<String, DispatchError> {
    let launcher = launcher.to_string_lossy();
    if !launcher.starts_with('/') {
        return Err(DispatchError::Host(format!(
            "launcher path {launcher} is not absolute"
        )));
    }
    if let Some(character) = launcher.chars().find(|character| {
        character.is_control() || "$`\\\"!\u{201c}\u{201d}\u{201e}".contains(*character)
    }) {
        let directory = launcher
            .rsplit_once("/launchers/")
            .map_or(launcher.as_ref(), |(directory, _)| directory);
        return Err(DispatchError::UnsafeStateDir(format!(
            "the state directory {directory} contains {character:?}, which the pane's shell \
             would expand; use a state directory without $ ` \\ \" or !"
        )));
    }
    Ok(format!("/bin/sh \"{launcher}\""))
}

/// `C:/…` or `//server/share/…`, in forward-slash form.
fn windows_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with("//")
        || (bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && &bytes[1..3] == b":/")
}

impl DispatchHost for SystemDispatchHost {
    fn is_git_repo(&mut self, project: &Path) -> Result<bool, String> {
        let probe = || {
            crate::git_base::git_process_output(project, &["rev-parse", "--show-toplevel"])
                .map(|output| output.status.success())
        };
        match &self.probes {
            Some(probes) => probes.git_repo(project, probe),
            None => probe(),
        }
    }

    fn resolve_base_choice(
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

    fn resolve_base_cached(
        &mut self,
        project: &Path,
        explicit: Option<&str>,
    ) -> Result<crate::git_base::ResolvedBase, String> {
        crate::git_base::resolve_cached(project, explicit)
    }

    fn create_worktree(
        &mut self,
        project: &Path,
        branch: &str,
        base: Option<&str>,
        label: &str,
    ) -> Result<CreatedWorktree, String> {
        let root = host::worktree_root(&self.state_dir, project)?;
        if self.rex() {
            let path = worktree_path(&root, project, branch)
                .ok_or_else(|| format!("{} has no repository name", project.display()))?;
            let created = rex::create_worktree(project, &path, branch, base)?;
            self.rex_pending.insert(
                created.workspace_id.clone(),
                (project.to_path_buf(), created.path.clone()),
            );
            return Ok(created);
        }
        let mut command = Command::new("herdr");
        command
            .args(["worktree", "create", "--cwd"])
            .arg(project)
            .args(["--branch", branch]);
        if let Some(path) = worktree_path(&root, project, branch) {
            command.arg("--path").arg(path);
        }
        if let Some(base) = base {
            command.args(["--base", base]);
        }
        let output = crate::process::output(
            command.args(["--label", label]),
            "herdr",
            HERDR_WORKTREE_TIMEOUT,
        )?;
        created_worktree_from_value(herdr_json(output)?)
    }

    fn open_worktree(
        &mut self,
        project: &Path,
        worktree: &Path,
        label: &str,
    ) -> Result<CreatedWorktree, String> {
        if self.rex() {
            // The kept worktree gets a new tab when the launch runs. It is not this host's
            // to take back: a failed launch only closes the session.
            return Ok(CreatedWorktree {
                path: worktree.to_path_buf(),
                branch: String::new(),
                workspace_id: rex::pending_id(worktree),
                root_pane_id: String::new(),
            });
        }
        let output = crate::process::output(
            Command::new("herdr")
                .args(["worktree", "open", "--cwd"])
                .arg(project)
                .arg("--path")
                .arg(worktree)
                .args(["--label", label, "--no-focus"]),
            "herdr",
            HERDR_WORKTREE_TIMEOUT,
        )?;
        created_worktree_from_value(herdr_json(output)?)
    }

    fn branch_taken(&mut self, project: &Path, branch: &str) -> Result<bool, String> {
        let root = host::worktree_root(&self.state_dir, project)?;
        system_branch_taken(project, branch, Some(&root))
    }

    fn worktree_root(&self, project: &Path) -> Result<Option<PathBuf>, String> {
        host::worktree_root(&self.state_dir, project).map(Some)
    }

    fn launches_as_command(&self) -> bool {
        self.rex()
    }

    fn open_agent_session(
        &mut self,
        near: Option<&str>,
        label: &str,
        worktree: &Path,
        command: &[String],
    ) -> Result<(String, String), OpenSessionError> {
        if !self.rex() {
            return Err(OpenSessionError::Failed(
                "this host cannot open an agent session".into(),
            ));
        }
        let session = rex::tab_session(&self.rex, near, &self.rex_here)?;
        let opened = rex::open_tab(&self.rex, &session, label, worktree, command)?;
        // Re-key the worktree to the session: a record save that fails after this undoes the
        // launch by the session id, and must still find the worktree to take back.
        let pending = self
            .rex_pending
            .iter()
            .find(|(_, (_, pending))| pending.as_path() == worktree)
            .map(|(key, _)| key.clone());
        if let Some(entry) = pending.and_then(|key| self.rex_pending.remove(&key)) {
            self.rex_pending.insert(opened.0.clone(), entry);
        }
        Ok(opened)
    }

    fn inspect_cleanup(
        &mut self,
        project: &Path,
        dispatch: &Dispatch,
        host_kind: HostKind,
    ) -> Result<CleanupInspection, String> {
        // GitHub just showed this branch's pull request merged: the branch is deleted only at
        // that PR's head ([`pr::pr_merged_deletion`]), which needs no fresh remote refs.
        let fetch = !self.merge_noted(project, &dispatch.branch);
        let probes = self.probes.as_ref();
        system_inspect_cleanup(project, dispatch, (host_kind, &self.rex), fetch, probes)
    }

    fn inspect_cleanup_cached(
        &mut self,
        project: &Path,
        dispatch: &Dispatch,
        host_kind: HostKind,
    ) -> Result<CleanupInspection, String> {
        let probes = self.probes.as_ref();
        system_inspect_cleanup(project, dispatch, (host_kind, &self.rex), false, probes)
    }

    fn begin_merge_check(&mut self, project: &Path, dispatch: &Dispatch) -> Option<MergeCheck> {
        let remote = dispatch.base_remote.clone()?;
        if crate::git_base::fetch_is_fresh(project, &remote) {
            return None;
        }
        let check = MergeCheck::default();
        let job = check.clone();
        let (project, dispatch) = (project.to_path_buf(), dispatch.clone());
        let waker = self.waker.clone();
        std::thread::spawn(move || {
            let fetched = crate::git_base::fetch_remote(&project, &remote);
            let failure = fetched.err().map(|reason| (remote, reason));
            job.complete(match merge_verdict(&project, &dispatch, failure, None) {
                Ok(verdict) => verdict,
                Err(reason) => MergeVerdict {
                    branch_merged: false,
                    base_available: false,
                    warning: Some(reason),
                    confirmed: false,
                    unreachable_remote: None,
                },
            });
            waker.wake(WorkerEvent::MergeCheck);
        });
        Some(check)
    }
    fn remove_host_worktree(&mut self, workspace_id: &str) -> Result<(), String> {
        if self.rex() {
            // Only a launch this host started and could not record is taken back here; cleanup
            // of a recorded Rex dispatch closes its tab and removes the worktree with git
            // ([`clean_planned_with_host`]). The session closes first, so no agent is left
            // running in the removed checkout.
            let (project, worktree) = self
                .rex_pending
                .get(workspace_id)
                .cloned()
                .ok_or_else(|| format!("{workspace_id} is not a launch this host took back"))?;
            rex::close_workspace(&self.rex, workspace_id)?;
            system_remove_git_worktree(&project, &worktree, None)?;
            self.rex_pending.remove(workspace_id);
            return Ok(());
        }
        let output = crate::process::output(
            Command::new("herdr").args(["worktree", "remove", "--workspace", workspace_id]),
            "herdr",
            HERDR_WORKTREE_TIMEOUT,
        )?;
        herdr_json(output).map(|_| ())
    }

    fn remove_git_worktree(&mut self, project: &Path, worktree: &Path) -> Result<(), String> {
        system_remove_git_worktree(project, worktree, None)
    }

    fn delete_merged_branch(
        &mut self,
        project: &Path,
        branch: &str,
        base_ref: &str,
    ) -> Result<BranchDeletion, String> {
        let reference = format!("refs/heads/{branch}");
        if let Some(kept) = branch_checked_out(project, &reference)? {
            return Ok(kept);
        }
        let tip =
            crate::git_base::git_process_output(project, &["rev-parse", "--verify", &reference])?;
        if !tip.status.success() {
            return Ok(BranchDeletion::Kept(
                BranchRetentionReason::BranchUnavailable,
            ));
        }
        let tip = String::from_utf8(tip.stdout).map_err(|error| error.to_string())?;
        let tip = tip.trim();
        if !base_ref_exists(project, base_ref, self.probes.as_ref())? {
            return Ok(BranchDeletion::Kept(BranchRetentionReason::BaseUnavailable));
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

    fn pull_request(&mut self, project: &Path, branch: &str) -> PrLookup {
        let noted = self
            .merged
            .lock()
            .ok()
            .and_then(|mut merged| merged.remove(&(project.to_path_buf(), branch.to_string())));
        match noted {
            Some(pr) => Ok(Some(pr)),
            None => pr::system_pull_request(&self.gh, project, branch),
        }
    }

    fn note_merged(&mut self, project: &Path, branch: &str, pr: &PullRequest) {
        if let Ok(mut merged) = self.merged.lock() {
            merged.insert((project.to_path_buf(), branch.to_string()), pr.clone());
        }
    }

    fn merge_noted(&self, project: &Path, branch: &str) -> bool {
        self.merged
            .lock()
            .is_ok_and(|merged| merged.contains_key(&(project.to_path_buf(), branch.to_string())))
    }

    fn delete_branch_on_merge(&mut self, project: &Path) -> Option<bool> {
        let known = |cache: &std::collections::HashMap<PathBuf, bool>| cache.get(project).copied();
        if let Some(known) = self
            .delete_on_merge
            .lock()
            .ok()
            .and_then(|cache| known(&cache))
        {
            return Some(known);
        }
        let answer = pr::system_delete_branch_on_merge(&self.gh, project)?;
        if let Ok(mut cache) = self.delete_on_merge.lock() {
            cache.insert(project.to_path_buf(), answer);
        }
        Some(answer)
    }

    fn merge_pull_request(
        &mut self,
        project: &Path,
        branch: &str,
        method: MergeMethod,
        head: &str,
    ) -> Result<(), String> {
        pr::system_merge_pull_request(&self.gh, project, branch, method, head)
    }

    fn branch_tip(&mut self, project: &Path, branch: &str) -> Result<Option<String>, String> {
        let tip = crate::git_base::git_process_output(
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

    fn delete_branch_at_tip(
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

    fn remote_branch_exists(
        &mut self,
        project: &Path,
        remote: &str,
        branch: &str,
    ) -> Result<bool, String> {
        pr::system_remote_branch_exists(project, remote, branch)
    }

    fn pause(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }

    fn begin_pr_probe(&mut self, project: &Path, branch: &str) -> PrProbe {
        let probe = PrProbe::default();
        if !pr::gh_available(&self.gh) {
            // Landed before the card paints: without gh it shows no pull-request line at all.
            probe.complete(pr::PrProbeResult {
                lookup: Err(PrLookupError::Missing),
                tip: None,
            });
            return probe;
        }
        let (job, mut host) = (probe.clone(), self.clone());
        let (project, branch) = (project.to_path_buf(), branch.to_string());
        std::thread::spawn(move || {
            job.complete(pr::probe(&mut host, &project, &branch));
            host.waker.wake(WorkerEvent::PullRequest);
        });
        probe
    }

    fn begin_merges(&mut self, job: pr::MergeJob, rows: Vec<MergeRow>, method: MergeMethod) {
        let mut host = self.clone();
        job.wake_with(self.waker.clone());
        std::thread::spawn(move || pr::run_merge_job(&job, &rows, method, &mut host));
    }

    fn begin_cleanup(&mut self, job: CleanupJob, plan: Vec<CleanupPlanRow>, host_kind: HostKind) {
        let host = self.for_batch();
        job.wake_with(self.waker.clone());
        std::thread::spawn(move || {
            let rows = (0..plan.len()).collect::<Vec<_>>();
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                per_repository(
                    rows,
                    |index| plan[*index].project.clone(),
                    &host,
                    |index, host| {
                        let row = &plan[index];
                        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            run_cleanup_row(&job, index, row, host_kind, host)
                        }));
                        if ran.is_err() {
                            job.finish(
                                index,
                                Err(CleanupError::Host("cleanup failed unexpectedly".into())),
                            );
                        }
                    },
                );
            }));
            job.settle();
        });
    }

    fn root_pane(&mut self, workspace_id: &str) -> Result<String, RootPaneError> {
        if self.rex() {
            return rex::agent_block(&self.rex, workspace_id, None);
        }
        herdr_agent_pane(&herdr_pane_list(workspace_id)?, None).ok_or_else(|| {
            RootPaneError::Failed(format!("herdr workspace {workspace_id} has no root pane"))
        })
    }

    fn reusable_pane(
        &mut self,
        workspace_id: &str,
        agent: &str,
        worktree: &Path,
    ) -> Result<Reuse, RootPaneError> {
        if self.rex() {
            return rex::reusable_pane(&self.rex, workspace_id, Some(agent), worktree);
        }
        self.agent_pane(workspace_id, agent).map(Reuse::Type)
    }

    fn replace_agent_pane(
        &mut self,
        pane_id: &str,
        label: &str,
        worktree: &Path,
        command: &[String],
    ) -> Result<(String, Option<String>), String> {
        if !self.rex() {
            return Err("this host cannot replace an agent pane".into());
        }
        rex::replace_block(&self.rex, pane_id, label, worktree, command)
    }

    fn add_agent_pane(
        &mut self,
        anchor: &str,
        label: &str,
        worktree: &Path,
        command: &[String],
    ) -> Result<String, String> {
        if !self.rex() {
            return Err("this host cannot add an agent pane".into());
        }
        rex::add_block(&self.rex, anchor, label, worktree, command)
    }

    fn agent_pane(&mut self, workspace_id: &str, agent: &str) -> Result<String, RootPaneError> {
        if self.rex() {
            return rex::agent_block(&self.rex, workspace_id, Some(agent));
        }
        herdr_agent_pane(&herdr_pane_list(workspace_id)?, Some(agent)).ok_or_else(|| {
            RootPaneError::Failed(format!("herdr workspace {workspace_id} has no root pane"))
        })
    }

    fn find_agent(
        &mut self,
        workspace_id: &str,
        agent: Option<&str>,
    ) -> Result<FoundAgent, RootPaneError> {
        if self.rex() {
            return rex::find_agent(&self.rex, workspace_id, agent);
        }
        // The pane list that finds the pane carries its label: no `pane get` for it later.
        let (pane, label) = herdr_agent_pane_labelled(&herdr_pane_list(workspace_id)?, agent)
            .ok_or_else(|| {
                RootPaneError::Failed(format!("herdr workspace {workspace_id} has no root pane"))
            })?;
        let agent = self.pane_agent(&pane).map_err(RootPaneError::Failed)?;
        Ok(FoundAgent { pane, label, agent })
    }

    fn label_pane(&mut self, pane_id: &str, label: &str) -> Result<(), String> {
        if self.rex() {
            return rex::label_block(&self.rex, pane_id, label);
        }
        herdr_label_pane(pane_id, label, HERDR_LABEL_TIMEOUT)
    }

    fn pane_anchor(&mut self, pane_id: &str) -> Result<PaneAnchor, String> {
        if self.rex() {
            return Ok(PaneAnchor::default());
        }
        let output = crate::process::output(
            Command::new("herdr").args(["pane", "get", pane_id]),
            "herdr",
            HERDR_CALL_TIMEOUT,
        )?;
        herdr_json(output).map(|value| pane_anchor_of(&value))
    }

    fn rename_agent(&mut self, pane_id: &str, name: &str) -> Result<(), RenameError> {
        if self.rex() {
            return Err(RenameError::Refused(
                "a Rex agent is named by its block label".into(),
            ));
        }
        let output = crate::process::output(
            Command::new("herdr").args(["agent", "rename", pane_id, name]),
            "herdr",
            HERDR_CALL_TIMEOUT,
        )
        .map_err(RenameError::Failed)?;
        rename_outcome(output.status.success(), &output.stderr)
    }

    fn run_in_pane(&mut self, pane_id: &str, command: &str) -> Result<(), String> {
        if self.rex() {
            // Only a relaunch types here, into the bare shell a Rex server restart left.
            return rex::type_line(&self.rex, pane_id, command);
        }
        let output = crate::process::output(
            Command::new("herdr")
                .args(["pane", "run", pane_id])
                .arg(command),
            "herdr",
            HERDR_CALL_TIMEOUT,
        )?;
        herdr_json(output).map(|_| ())
    }

    fn pane_has_agent(&mut self, pane_id: &str) -> Result<bool, String> {
        self.pane_agent(pane_id)
            .map(|agent| matches!(agent, PaneAgent::Present { .. }))
    }

    fn pane_agent(&mut self, pane_id: &str) -> Result<PaneAgent, String> {
        if self.rex() {
            return rex::pane_agent(&self.rex, pane_id);
        }
        let output = crate::process::output(
            Command::new("herdr").args(["agent", "get", pane_id]),
            "herdr",
            HERDR_CALL_TIMEOUT,
        )?;
        pane_agent_outcome(output.status.success(), &output.stdout, &output.stderr)
    }

    fn prompt_named(&mut self, pane_id: &str, name: &str, text: &str) -> Result<(), PromptError> {
        if self.rex() {
            return rex::prompt(&self.rex, pane_id, name, text);
        }
        self.prompt_agent(pane_id, text)
    }

    fn prompt_if_named(
        &mut self,
        pane: &str,
        name: &str,
        text: &str,
    ) -> Option<Result<(), PromptError>> {
        // Rex reads the block's label with its status right before the send anyway: that one
        // read is the check. Herdr's prompt does not check the name, so it keeps two steps.
        self.rex()
            .then(|| rex::prompt_if_named(&self.rex, pane, name, text))
    }

    fn prompt_agent(&mut self, pane_id: &str, text: &str) -> Result<(), PromptError> {
        if self.rex() {
            return Err(PromptError::Failed(
                "a Rex agent is prompted by name only".into(),
            ));
        }
        let output = crate::process::output(
            Command::new("herdr")
                .args(["agent", "prompt", pane_id])
                .arg(text),
            "herdr",
            HERDR_CALL_TIMEOUT,
        )
        .map_err(PromptError::Failed)?;
        prompt_outcome(output.status.success(), &output.stderr)
    }

    fn platform(&self) -> HostPlatform {
        HostPlatform::native()
    }

    fn launcher_path(&self, workspace_id: &str) -> Result<PathBuf, String> {
        self.launcher_file(workspace_id)
    }

    fn batch_only_program(
        &self,
        program: &str,
        env: &std::collections::BTreeMap<String, String>,
    ) -> Option<PathBuf> {
        // Windows names variables without regard to case.
        let variable = |name: &str| {
            env.iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| std::ffi::OsString::from(value))
                .or_else(|| std::env::var_os(name))
        };
        crate::agents::batch_only_program(
            program,
            variable("PATH").as_deref(),
            variable("PATHEXT").as_deref(),
        )
    }

    fn powershell_path(&self) -> Result<PathBuf, String> {
        #[cfg(windows)]
        return crate::cli::update::windows_powershell_path();
        #[cfg(not(windows))]
        Err("Windows PowerShell exists only on Windows".into())
    }

    fn write_launcher(&mut self, workspace_id: &str, script: &str) -> Result<PathBuf, String> {
        let path = self.launcher_file(workspace_id)?;
        let directory = path.parent().expect("launcher has a directory");
        // A Unix launcher carries profile `env` values: owner-only, as config.toml should be.
        #[cfg(unix)]
        let written = crate::fsperm::ensure_private_dir(directory)
            .and_then(|()| match std::fs::remove_file(&path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            })
            .and_then(|()| crate::fsperm::create_private_file(&path))
            .and_then(|mut file| std::io::Write::write_all(&mut file, script.as_bytes()));
        #[cfg(not(unix))]
        let written =
            std::fs::create_dir_all(directory).and_then(|()| std::fs::write(&path, script));
        written.map_err(|error| format!("could not write {}: {error}", path.display()))?;
        Ok(path)
    }

    fn remove_launcher(&mut self, workspace_id: &str) {
        if let Ok(path) = self.launcher_file(workspace_id) {
            let _ = std::fs::remove_file(path);
        }
    }

    fn long_paths_enabled(&mut self, project: &Path) -> Result<bool, String> {
        let output = crate::git_base::git_process_output(
            project,
            &["config", "--type=bool", "--get", "core.longpaths"],
        )?;
        match output.status.code() {
            Some(0) => Ok(String::from_utf8_lossy(&output.stdout).trim() == "true"),
            Some(1) => Ok(false),
            _ => Err(command_failure("git config", &output)),
        }
    }

    fn wait_before_retry(&mut self) {
        std::thread::sleep(REMOVAL_RETRY_DELAY);
    }

    fn close_task_workspace(&mut self, workspace_id: &str, number: u64) -> Result<(), String> {
        if self.rex() {
            return rex::close_task_workspace(&self.rex, workspace_id, number);
        }
        self.close_workspace(workspace_id)
    }

    fn close_workspace(&mut self, workspace_id: &str) -> Result<(), String> {
        if self.rex() {
            return rex::close_workspace(&self.rex, workspace_id);
        }
        let output = crate::process::output(
            Command::new("herdr").args(["workspace", "close", workspace_id]),
            "herdr",
            HERDR_CALL_TIMEOUT,
        )?;
        herdr_json(output).map(|_| ())
    }

    fn mark_removal(&mut self, workspace_id: &str, started: bool) {
        let Ok(mark) = self.removal_mark(workspace_id) else {
            return;
        };
        if started {
            if let Some(directory) = mark.parent() {
                let _ = std::fs::create_dir_all(directory);
            }
            let _ = std::fs::write(&mark, REMOVAL_STARTED);
        } else {
            let _ = std::fs::remove_file(mark);
        }
    }

    fn interrupted_removal(
        &mut self,
        project: &Path,
        worktree: &Path,
        workspace_id: &str,
    ) -> Result<Option<RemovalState>, String> {
        let mark = self.removal_mark(workspace_id)?;
        match std::fs::read(&mark) {
            Ok(content) if content == REMOVAL_STARTED => {}
            // Only a mark git's start wrote is evidence; any other is stale.
            Ok(_) => {
                let _ = std::fs::remove_file(&mark);
                return Ok(None);
            }
            Err(_) => return Ok(None),
        }
        let state = leftover_state(project, worktree)?;
        if matches!(state, RemovalState::Intact | RemovalState::Dirty) {
            let _ = std::fs::remove_file(&mark);
        }
        Ok(Some(state))
    }

    fn removal_state(&mut self, project: &Path, worktree: &Path) -> Result<RemovalState, String> {
        leftover_state(project, worktree)
    }

    fn worktree_dirty(&mut self, worktree: &Path) -> Result<bool, String> {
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

    fn remove_marked_worktree(
        &mut self,
        project: &Path,
        worktree: &Path,
        workspace_id: &str,
    ) -> Result<(), String> {
        if !cfg!(windows) {
            self.mark_removal(workspace_id, true);
            return self.remove_git_worktree(project, worktree);
        }
        // The mark is written once git runs, so it proves a removal started, not just that
        // one was about to.
        let mut host = self.clone();
        let workspace_id = workspace_id.to_string();
        system_remove_git_worktree(
            project,
            worktree,
            Some(&mut move || host.mark_removal(&workspace_id, true)),
        )
    }

    fn removal_blocker(
        &mut self,
        project: &Path,
        worktree: &Path,
    ) -> Result<Option<RemovalBlock>, String> {
        if !cfg!(windows) {
            return Ok(None);
        }
        if !self.long_paths_enabled(project).unwrap_or(false) && has_long_path(worktree)? {
            return Ok(Some(RemovalBlock::PathTooLong));
        }
        worktree_in_use(worktree).map(|in_use| in_use.then_some(RemovalBlock::FilesInUse))
    }

    fn begin_launches(&mut self, jobs: Vec<EligibleDispatch>) -> LaunchBatch {
        let host = self.for_batch();
        let batch = LaunchBatch::new(jobs.len());
        let landing = batch.clone();
        let waker = self.waker.clone();
        std::thread::spawn(move || {
            per_repository(
                jobs,
                |job| job.project.clone(),
                &host,
                |job, host| {
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        launch_bulk_job(&job, host)
                    }))
                    .unwrap_or_else(|_| {
                        Err(DispatchError::Host("launch failed unexpectedly".into()))
                    });
                    landing.land(job, outcome);
                    waker.wake(WorkerEvent::Launch);
                },
            );
        });
        batch
    }

    fn begin_git_checks(&mut self, projects: Vec<PathBuf>) -> GitChecks {
        let checks = GitChecks::default();
        let finishing = checks.clone();
        let mut host = self.clone();
        std::thread::spawn(move || {
            finishing.finish(check_git_projects(projects, &mut host));
            host.waker.wake(WorkerEvent::DispatchChecks);
        });
        checks
    }

    fn begin_cleanup_inspections(
        &mut self,
        plans: Vec<CleanupPlanRow>,
        host_kind: HostKind,
    ) -> InspectionBatch {
        let host = self.for_batch();
        let batch = InspectionBatch::new(plans.len());
        batch.wake_with(self.waker.clone());
        let landing = batch.clone();
        std::thread::spawn(move || {
            per_repository(
                plans.into_iter().enumerate().collect(),
                |(_, plan)| plan.project.clone(),
                &host,
                |(index, plan), host| {
                    // A panicking inspection still lands, or the card would wait on it forever.
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        inspect_planned(&plan, host_kind, host)
                    }))
                    .unwrap_or_else(|_| {
                        Err(CleanupError::Host("inspection failed unexpectedly".into()))
                    });
                    landing.land(index, result);
                },
            );
        });
        batch
    }

    fn begin_replies(&mut self, jobs: Vec<ReplyJob>) -> ReplyBatch {
        let batch = ReplyBatch::default();
        let finishing = batch.clone();
        let mut host = self.clone();
        std::thread::spawn(move || {
            // A panicking send still lands, with nothing sent, or quit would wait on it.
            let outcomes = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_reply_jobs(&jobs, &mut host)
            }))
            .unwrap_or_default();
            finishing.finish(outcomes);
            host.waker.wake(WorkerEvent::Reply);
        });
        batch
    }
}

/// Name the dispatched agent on a detached thread so neither the board nor the save waits on
/// Herdr's detection. Best effort: every failure leaves the agent unnamed. The thread dies
/// with its process, so only the long-lived board uses it; the CLI starts
/// [`spawn_agent_naming_process`] instead.
pub fn spawn_agent_naming(host_kind: HostKind, naming: AgentNaming) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let _ = name_agent_when_detected(host_kind, &naming);
    })
}

/// Name the dispatched agent from a detached `tsk --name-agent` process, so `tsk dispatch`
/// returns as soon as its output is written while the helper waits for Herdr's detection.
pub fn spawn_agent_naming_process(naming: &AgentNaming) -> Result<(), String> {
    let executable =
        std::env::current_exe().map_err(|error| format!("could not find tsk: {error}"))?;
    agent_naming_command(&executable, naming)
        .spawn()
        .map(drop)
        .map_err(|error| format!("could not start agent naming: {error}"))
}

/// The detached helper's command: no stdio, and out of the caller's process group so the
/// caller's exit or Ctrl+C does not end it. On Windows it gets a console of its own that is
/// never shown: without one (`DETACHED_PROCESS`), every `herdr` it runs would open a
/// visible console window.
pub fn agent_naming_command(executable: &Path, naming: &AgentNaming) -> Command {
    let mut command = Command::new(executable);
    command
        .args([
            crate::cli::router::NAME_AGENT_FLAG,
            &naming.pane_id,
            &naming.name,
        ])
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
        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    command
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// The `tsk --name-agent` helper's whole job. Best effort: every failure leaves the agent
/// unnamed. The helper is Herdr's: only a Herdr dispatch starts it, and it reads no
/// environment to find its host.
pub fn name_agent(pane_id: &str, name: &str) {
    let _ = name_agent_when_detected(
        HostKind::Herdr,
        &AgentNaming {
            pane_id: pane_id.into(),
            name: name.into(),
        },
    );
}

fn name_agent_when_detected(host_kind: HostKind, naming: &AgentNaming) -> Result<(), String> {
    let started = Instant::now();
    let named = rename_when_detected(
        || {
            // Each call gets only what is left of the window: a stalled Herdr is killed at
            // the deadline instead of holding the naming (and a CLI helper) open forever.
            let left = AGENT_DETECTION_TIMEOUT
                .saturating_sub(started.elapsed())
                .max(AGENT_DETECTION_POLL);
            host_kind.rename_agent(naming, left)
        },
        || started.elapsed(),
        std::thread::sleep,
    );
    anchor_named_pane(named, || host_kind.label_named_pane(naming))
}

/// After the naming attempt: label the pane with the agent's name only once the agent carries
/// it, so the label never claims a pane whose naming failed, timed out, or was refused
/// (`agent_name_taken`). Best effort: a failed label leaves the naming's result as it was.
fn anchor_named_pane(
    named: Result<(), String>,
    label: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    if named.is_ok() {
        let _ = label();
    }
    named
}

/// One attempt to name the agent (`herdr agent rename` in Herdr).
enum Rename {
    /// The pane has no agent yet (`agent_not_found`).
    Undetected(String),
    /// Named, or refused for good.
    Final(Result<(), String>),
}

/// Herdr detects the agent some time after the launch line runs; until then the pane has no
/// agent and rename answers `agent_not_found`. Any other refusal, such as `agent_name_taken`
/// by an agent elsewhere, is final: the agent stays unnamed.
fn rename_when_detected(
    mut rename: impl FnMut() -> Rename,
    mut elapsed: impl FnMut() -> Duration,
    mut sleep: impl FnMut(Duration),
) -> Result<(), String> {
    loop {
        match rename() {
            Rename::Final(result) => return result,
            Rename::Undetected(error) if elapsed() >= AGENT_DETECTION_TIMEOUT => return Err(error),
            Rename::Undetected(_) => sleep(AGENT_DETECTION_POLL),
        }
    }
}

fn herdr_error_code(stderr: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(stderr).ok()?;
    value
        .pointer("/error/code")
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn canonical_cleanup_path(path: &Path) -> Result<PathBuf, String> {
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
fn same_path(left: &Path, right: &Path) -> bool {
    if cfg!(windows) {
        normalize_windows_path(&left.to_string_lossy())
            == normalize_windows_path(&right.to_string_lossy())
    } else {
        left == right
    }
}

/// One spelling for a Windows path: `\` separators, no verbatim prefix, no trailing separator
/// (except on a drive root), lowercase.
fn normalize_windows_path(path: &str) -> String {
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
fn git_worktree_paths(project: &Path) -> Result<Vec<PathBuf>, String> {
    Ok(git_worktree_entries(project)?
        .into_iter()
        .filter_map(|(path, _)| path)
        .collect())
}

/// One worktree git lists: its canonical path (`None` for a stale entry whose directory is
/// gone) and the branch ref it has checked out.
type WorktreeEntry = (Option<PathBuf>, Option<String>);

/// Each worktree git lists for the project.
fn git_worktree_entries(project: &Path) -> Result<Vec<WorktreeEntry>, String> {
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

/// The branch is checked out in a worktree (or the listing timed out): a deletion keeps it.
fn branch_checked_out(project: &Path, reference: &str) -> Result<Option<BranchDeletion>, String> {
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
fn delete_exact_tip(project: &Path, reference: &str, tip: &str) -> Result<BranchDeletion, String> {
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
    let current =
        crate::git_base::git_process_output(project, &["rev-parse", "--verify", reference])?;
    if current.status.success() && String::from_utf8_lossy(&current.stdout).trim() != tip {
        return Ok(BranchDeletion::Kept(BranchRetentionReason::Advanced));
    }
    Err(command_failure("git update-ref", &deleted))
}

/// Cleanup inspection for the real host. `fetch` refreshes the recorded base's remote first
/// (through the shared fetch window); the board's card opens with it off.
fn system_inspect_cleanup(
    project: &Path,
    dispatch: &Dispatch,
    (host_kind, rex): (HostKind, &Path),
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
            workspace_exists: host_kind.workspace_open_on(rex, &dispatch.session, &worktree_path),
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
        rex,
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
fn merge_verdict(
    project: &Path,
    dispatch: &Dispatch,
    fetch_failure: Option<(String, String)>,
    probes: Option<&RepoProbeCache>,
) -> Result<MergeVerdict, String> {
    let mut base_available = false;
    let branch_merged = if let Some(base_ref) = dispatch.base_ref.as_deref() {
        if base_ref_exists(project, base_ref, probes)? {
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
fn base_ref_exists(
    project: &Path,
    base_ref: &str,
    probes: Option<&RepoProbeCache>,
) -> Result<bool, String> {
    let probe = || {
        let output = crate::git_base::git_process_output(
            project,
            &["show-ref", "--quiet", "--verify", base_ref],
        )?;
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

/// What one batch dispatch or bulk cleanup learns of a repository once and reuses for every
/// task in it: whether it is a git repository, the base a dispatch starts from, and whether a
/// recorded base ref exists. Nothing the batch itself changes (worktree and branch listings,
/// host workspaces) and nothing that guards work against loss (a worktree's status, a branch's
/// tip, whether it is checked out) is kept: those are read fresh every time. A failed probe is
/// not kept either, so the next task asks again.
#[derive(Debug, Clone, Default)]
pub struct RepoProbeCache(std::sync::Arc<std::sync::Mutex<RepoProbes>>);

#[derive(Debug, Default)]
struct RepoProbes {
    git_repos: std::collections::HashMap<PathBuf, bool>,
    bases: std::collections::HashMap<(PathBuf, Option<String>), crate::git_base::ResolvedBase>,
    base_refs: std::collections::HashMap<(PathBuf, String), bool>,
}

impl RepoProbeCache {
    /// The cached answer `slot` picks, else `probe`'s, kept when it succeeds. The lock is not
    /// held while `probe` runs, so repositories probe in parallel; two tasks of one repository
    /// never do, since one worker runs them in order.
    fn cached<K, V: Clone>(
        &self,
        slot: impl Fn(&mut RepoProbes) -> &mut std::collections::HashMap<K, V>,
        key: K,
        probe: impl FnOnce() -> Result<V, String>,
    ) -> Result<V, String>
    where
        K: std::hash::Hash + Eq,
    {
        let lock = || {
            self.0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        };
        if let Some(known) = slot(&mut lock()).get(&key) {
            return Ok(known.clone());
        }
        let answer = probe()?;
        slot(&mut lock()).insert(key, answer.clone());
        Ok(answer)
    }

    fn git_repo(
        &self,
        project: &Path,
        probe: impl FnOnce() -> Result<bool, String>,
    ) -> Result<bool, String> {
        self.cached(|probes| &mut probes.git_repos, project.to_path_buf(), probe)
    }

    fn base(
        &self,
        project: &Path,
        explicit: Option<&str>,
        probe: impl FnOnce() -> Result<crate::git_base::ResolvedBase, String>,
    ) -> Result<crate::git_base::ResolvedBase, String> {
        let key = (project.to_path_buf(), explicit.map(str::to_string));
        self.cached(|probes| &mut probes.bases, key, probe)
    }

    fn base_ref(
        &self,
        project: &Path,
        base_ref: &str,
        probe: impl FnOnce() -> Result<bool, String>,
    ) -> Result<bool, String> {
        let key = (project.to_path_buf(), base_ref.to_string());
        self.cached(|probes| &mut probes.base_refs, key, probe)
    }
}

/// Most repositories one batch works in at once.
const BATCH_WORKERS: usize = 4;

/// Run `work` on every item, grouped by the repository `project` names: each group in order
/// on one thread, distinct repositories on up to [`BATCH_WORKERS`] threads at once, each with
/// its own clone of `host`, the calling thread among them. Git locks a repository's worktree
/// list and refs, so its tasks never run side by side. Items of one repository run in order on
/// the calling thread. `work` catches its own panics: a panicking thread would stop its whole
/// group.
fn per_repository<T, H>(
    items: Vec<T>,
    project: impl Fn(&T) -> PathBuf,
    host: &H,
    work: impl Fn(T, &mut H) + Sync,
) where
    T: Send,
    H: Clone + Send + Sync,
{
    let mut groups: Vec<(PathBuf, Vec<T>)> = Vec::new();
    let mut paths: Vec<(PathBuf, PathBuf)> = Vec::new();
    let distinct = {
        let mut seen = items.iter().map(&project).collect::<Vec<_>>();
        seen.sort();
        seen.dedup();
        seen.len()
    };
    for item in items {
        let path = project(&item);
        // One project path needs no lookup: everything is one group.
        let key = if distinct <= 1 {
            PathBuf::new()
        } else if let Some((_, key)) = paths.iter().find(|(known, _)| *known == path) {
            key.clone()
        } else {
            let key = repository_key(&path);
            paths.push((path, key.clone()));
            key
        };
        match groups.iter_mut().find(|(known, _)| *known == key) {
            Some((_, group)) => group.push(item),
            None => groups.push((key, vec![item])),
        }
    }
    if groups.len() <= 1 {
        let mut host = host.clone();
        for item in groups.into_iter().flat_map(|(_, group)| group) {
            work(item, &mut host);
        }
        return;
    }
    let workers = BATCH_WORKERS.min(groups.len());
    let queue = std::sync::Mutex::new(
        groups
            .into_iter()
            .map(|(_, group)| group)
            .collect::<std::collections::VecDeque<_>>(),
    );
    let drain = || {
        let mut host = host.clone();
        loop {
            let next = queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .pop_front();
            let Some(group) = next else {
                break;
            };
            for item in group {
                work(item, &mut host);
            }
        }
    };
    // The calling thread is one of the workers, so a thread the system refuses only means
    // fewer at once: every item still runs.
    std::thread::scope(|scope| {
        for _ in 1..workers {
            if std::thread::Builder::new()
                .spawn_scoped(scope, drain)
                .is_err()
            {
                break;
            }
        }
        drain();
    });
}

/// The repository a project path belongs to: git's common directory, which every worktree of
/// one repository shares, so two project paths in one repository never run side by side. A
/// path git cannot answer for is its own repository.
fn repository_key(project: &Path) -> PathBuf {
    let common = crate::git_base::git_process_output(project, &["rev-parse", "--git-common-dir"])
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|common| !common.is_empty());
    let path = match common {
        Some(common) => project.join(common),
        None => project.to_path_buf(),
    };
    path.canonicalize().unwrap_or(path)
}

fn herdr_checkout_path(entry: &Value) -> Option<&str> {
    ["path", "checkout_path", "source_checkout_path"]
        .into_iter()
        .find_map(|field| entry.get(field).and_then(Value::as_str))
}

fn created_worktree_from_value(value: Value) -> Result<CreatedWorktree, String> {
    let result = value
        .get("result")
        .ok_or_else(|| "herdr returned no result".to_string())?;
    let string = |pointer: &str| {
        result
            .pointer(pointer)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("herdr response is missing {pointer}"))
    };
    Ok(CreatedWorktree {
        path: PathBuf::from(without_trailing_separator(&string("/worktree/path")?)),
        branch: string("/worktree/branch")?,
        workspace_id: string("/workspace/workspace_id")?,
        root_pane_id: string("/root_pane/pane_id")?,
    })
}

/// Herdr on Windows reports checkout paths with a trailing `\\`; the record and `{worktree}`
/// carry the path without it. A bare root keeps its separator.
fn without_trailing_separator(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() || trimmed.ends_with(':') {
        path.to_string()
    } else {
        trimmed.to_string()
    }
}

fn command_failure(name: &str, output: &Output) -> String {
    let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if detail.is_empty() {
        format!("{name} exited with {}", output.status)
    } else {
        detail
    }
}

/// `herdr pane list --workspace <id>`. Only Herdr's own `workspace_not_found` is
/// [`RootPaneError::WorkspaceGone`].
fn herdr_pane_list(workspace_id: &str) -> Result<Value, RootPaneError> {
    let output = crate::process::output(
        Command::new("herdr").args(["pane", "list", "--workspace", workspace_id]),
        "herdr",
        HERDR_CALL_TIMEOUT,
    )?;
    if !output.status.success()
        && herdr_error_code(&output.stderr).as_deref() == Some("workspace_not_found")
    {
        return Err(RootPaneError::WorkspaceGone(format!(
            "herdr workspace {workspace_id} not found"
        )));
    }
    Ok(herdr_json(output)?)
}

/// The pane a `herdr pane list` answer gives the agent `agent`: the pane labelled with its
/// name, else the workspace's root pane (a dispatch from before tsk labelled panes).
fn herdr_agent_pane(list: &Value, agent: Option<&str>) -> Option<String> {
    herdr_agent_pane_labelled(list, agent).map(|(pane, _)| pane)
}

/// [`herdr_agent_pane`], with the label the list gives that pane (`None` for none or empty).
fn herdr_agent_pane_labelled(
    list: &Value,
    agent: Option<&str>,
) -> Option<(String, Option<String>)> {
    let panes = list.pointer("/result/panes")?.as_array()?;
    fn label(pane: &Value) -> Option<&str> {
        pane.get("label").and_then(Value::as_str)
    }
    let found = agent
        .and_then(|agent| panes.iter().find(|pane| label(pane) == Some(agent)))
        .or_else(|| panes.first())?;
    let pane = found.get("pane_id")?.as_str()?.to_string();
    let label = label(found)
        .filter(|label| !label.is_empty())
        .map(str::to_string);
    Some((pane, label))
}

/// How long a pane label waits on Herdr before giving up: it is best effort.
const HERDR_LABEL_TIMEOUT: Duration = Duration::from_secs(5);

/// How long any other Herdr query or pane command may take. A server that cannot answer in
/// this long fails the call instead of freezing tsk.
pub(crate) const HERDR_CALL_TIMEOUT: Duration = Duration::from_secs(15);

/// Herdr's worktree create, open and remove run Git checkouts and deletes underneath. The
/// bound is generous: a kill mid-checkout leaves half a worktree behind.
pub(crate) const HERDR_WORKTREE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// `herdr pane rename <pane> <label>`, bounded by `left`.
fn herdr_label_pane(pane_id: &str, label: &str, left: Duration) -> Result<(), String> {
    let mut rename = Command::new("herdr");
    rename.args(["pane", "rename", pane_id, label]);
    let output = crate::git_base::bounded_process_output(rename, "herdr", left)?;
    herdr_json(output).map(drop)
}

/// The label and working directory a `herdr pane get` answer reports. An empty label is none.
fn pane_anchor_of(value: &Value) -> PaneAnchor {
    let field = |name: &str| {
        value
            .pointer(&format!("/result/pane/{name}"))
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    };
    PaneAnchor {
        label: field("label"),
        cwd: field("cwd"),
    }
}

/// Classify `herdr agent rename`: a name another agent holds (`agent_name_taken`) or no agent
/// in the pane (`agent_not_found`) is a refusal; anything else is a Herdr failure.
fn rename_outcome(success: bool, stderr: &[u8]) -> Result<(), RenameError> {
    if success {
        return Ok(());
    }
    match herdr_error_code(stderr).as_deref() {
        Some("agent_name_taken" | "agent_not_found") => {
            Err(RenameError::Refused(herdr_failure(stderr)))
        }
        _ => Err(RenameError::Failed(herdr_failure(stderr))),
    }
}

/// Classify `herdr agent get <pane>`: `agent_not_found` is no agent, a success names it.
fn pane_agent_outcome(success: bool, stdout: &[u8], stderr: &[u8]) -> Result<PaneAgent, String> {
    if !success {
        if herdr_error_code(stderr).as_deref() == Some("agent_not_found") {
            return Ok(PaneAgent::Absent);
        }
        return Err(herdr_failure(stderr));
    }
    let value: Value = serde_json::from_slice(stdout)
        .map_err(|error| format!("herdr returned invalid JSON: {error}"))?;
    let name = value
        .pointer("/result/agent/name")
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(PaneAgent::Present { name })
}

/// Classify `herdr agent prompt`: `agent_blocked` means the agent waits on a prompt and
/// nothing was sent; any other failure is a Herdr failure.
fn prompt_outcome(success: bool, stderr: &[u8]) -> Result<(), PromptError> {
    if success {
        return Ok(());
    }
    if herdr_error_code(stderr).as_deref() == Some("agent_blocked") {
        return Err(PromptError::AgentBlocked);
    }
    Err(PromptError::Failed(herdr_failure(stderr)))
}

fn herdr_failure(stderr: &[u8]) -> String {
    let detail = herdr_error_detail(stderr)
        .unwrap_or_else(|| String::from_utf8_lossy(stderr).trim().to_string());
    if detail.is_empty() {
        "herdr failed".to_string()
    } else {
        detail
    }
}

fn herdr_json(output: Output) -> Result<Value, String> {
    if !output.status.success() {
        let detail = herdr_error_detail(&output.stderr)
            .unwrap_or_else(|| String::from_utf8_lossy(&output.stderr).trim().to_string());
        return Err(if detail.is_empty() {
            format!("herdr exited with {}", output.status)
        } else {
            detail
        });
    }
    if output.stdout.iter().all(u8::is_ascii_whitespace) {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("herdr returned invalid JSON: {error}"))
}

/// Herdr prints failures as a JSON error envelope (`{"error":{"code","message"}}`).
/// Surface its message instead of the raw document so status lines stay readable;
/// plain-text or unparseable stderr passes through verbatim.
fn herdr_error_detail(stderr: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(stderr).ok()?;
    let error = value.get("error")?;
    if let Some(message) = error
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|message| !message.is_empty())
    {
        return Some(format!("herdr: {message}"));
    }
    error
        .get("code")
        .and_then(Value::as_str)
        .map(|code| format!("herdr: {code}"))
}

/// The board card's preview: cached refs only, so it opens without a network round trip.
pub fn inspect_cleanup_cached_with_host(
    state: &DomainState,
    id: Uuid,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<CleanupPreview, CleanupError> {
    let plan = cleanup_plan(state, id, CleanupRefs::Cached)?;
    inspect_planned(&plan, host_kind, host)
}

/// One dispatch a cleanup will remove, captured from the domain so the host work can run
/// without it (on the board, off the event loop).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupPlanRow {
    pub task_id: Uuid,
    pub number: u64,
    pub title: String,
    pub project: PathBuf,
    pub record: Dispatch,
    pub refs: CleanupRefs,
}

/// Capture the task's live dispatch for cleanup, refusing what cleanup never touches.
pub fn cleanup_plan(
    state: &DomainState,
    id: Uuid,
    refs: CleanupRefs,
) -> Result<CleanupPlanRow, CleanupError> {
    let task = state.get(id).ok_or(CleanupError::UnknownTask)?;
    let number = task.number.ok_or(CleanupError::UnknownTask)?;
    let record = task.dispatch.clone().ok_or(CleanupError::NotDispatched)?;
    if record.cleaned {
        return Err(CleanupError::AlreadyCleaned);
    }
    let project = match &task.scope {
        TaskScope::Project { path } => PathBuf::from(path),
        TaskScope::Global => return Err(CleanupError::NotDispatched),
    };
    Ok(CleanupPlanRow {
        task_id: id,
        number,
        title: task.title.clone(),
        project,
        record,
        refs,
    })
}

/// Inspect one planned dispatch for its cleanup card: what [`inspect_cleanup_cached_with_host`]
/// does after planning, from owned data, so it can run off the event loop.
pub fn inspect_planned(
    plan: &CleanupPlanRow,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<CleanupPreview, CleanupError> {
    let (project, record) = (&plan.project, &plan.record);
    if owned_elsewhere(record, host_kind) {
        return Err(CleanupError::OtherHost(record.host));
    }
    // A removal tsk started and never saw finish (tsk exited, or git stopped midway) left
    // deleted files that would otherwise read as uncommitted work, forever.
    if let Some(RemovalState::Partial { registered }) = host
        .interrupted_removal(project, Path::new(&record.worktree), &record.session)
        .map_err(CleanupError::Host)?
    {
        return Err(partly_removed(record, registered));
    }
    let mut inspection = if plan.refs != CleanupRefs::Fetch {
        host.inspect_cleanup_cached(project, record, host_kind)
    } else {
        host.inspect_cleanup(project, record, host_kind)
    }
    .map_err(CleanupError::Host)?;
    if !inspection.target_matches {
        return Err(CleanupError::WorktreeMismatch);
    }
    // Records dispatched before exact base tracking have no `base_ref`. They may still be
    // cleaned, but the branch is always retained because no safe ancestry target is known.
    if record.base_ref.is_none() {
        inspection.branch_merged = false;
        inspection.base_available = false;
    }
    Ok(CleanupPreview {
        number: plan.number,
        title: plan.title.clone(),
        project: project.clone(),
        record: record.clone(),
        inspection,
    })
}

/// Remove a dispatched worktree under the shared cleanup guardrails.
///
/// Domain state changes only after all requested host work succeeds. A missing worktree is a
/// successful convergence case and retains its branch.
pub fn clean_with_host(
    state: &mut DomainState,
    id: Uuid,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<CleanupResult, CleanupError> {
    let plan = cleanup_plan(state, id, CleanupRefs::Fetch)?;
    let result = clean_planned_with_host(&plan, host_kind, host)?;
    state
        .record_dispatch_cleaned(id, result.outcome())
        .map_err(|error| CleanupError::Store(error.to_string()))?;
    Ok(result)
}

/// The host half of a cleanup: inspect, then remove the worktree and, when confirmed merged,
/// the branch. Touches no domain state; the caller records the dispatch cleaned on success.
pub fn clean_planned_with_host(
    plan: &CleanupPlanRow,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<CleanupResult, CleanupError> {
    let refs = plan.refs;
    let preview = inspect_planned(plan, host_kind, host)?;
    if preview.inspection.dirty {
        return Err(CleanupError::DirtyWorktree);
    }

    // The branch a PR merged into when it was not the recorded base.
    let mut merged_into = None;
    // Why the workspace of a worktree already gone stayed open.
    let mut close_warning = None;
    let (worktree, deletion, workspace) = if preview.inspection.worktree_exists {
        let workspace_removed = host_kind.is_hosted() && preview.inspection.workspace_exists;
        let worktree = Path::new(&preview.record.worktree);
        if host.platform() == HostPlatform::Windows {
            remove_windows_worktree(host, &preview, workspace_removed)?;
        } else if workspace_removed && host.launches_as_command() {
            // Rex has no worktree of its own to remove: close the tab, so no agent runs
            // in the checkout, then remove it with git, which still refuses uncommitted work.
            host.close_task_workspace(&preview.record.session, preview.number)
                .map_err(CleanupError::Host)?;
            host.remove_git_worktree(&preview.project, worktree)
                .map_err(CleanupError::Host)?;
        } else if workspace_removed {
            host.remove_host_worktree(&preview.record.session)
                .map_err(CleanupError::Host)?;
        } else {
            host.remove_git_worktree(&preview.project, worktree)
                .map_err(CleanupError::Host)?;
        }
        let deletion = if preview.record.base_ref.is_none() {
            BranchDeletion::Kept(BranchRetentionReason::NoRecordedBase)
        } else if refs == CleanupRefs::Unconfirmed {
            BranchDeletion::Kept(BranchRetentionReason::MergeCheckUnfinished)
        } else if refs == CleanupRefs::Offline || preview.inspection.unreachable_remote.is_some() {
            BranchDeletion::Kept(BranchRetentionReason::RemoteUnreachable)
        } else if !preview.inspection.base_available {
            BranchDeletion::Kept(BranchRetentionReason::BaseUnavailable)
        } else if preview.inspection.branch_merged {
            let base = preview.record.base_ref.as_deref().expect("recorded base");
            host.delete_merged_branch(&preview.project, &preview.record.branch, base)
                .map_err(CleanupError::Host)?
        } else {
            let (deletion, into) = pr::pr_merged_deletion(host, &preview.project, &preview.record)
                .map_err(CleanupError::Host)?;
            merged_into = into;
            deletion
        };
        let workspace = if workspace_removed {
            WorkspaceCleanup::Removed
        } else {
            untouched_workspace(host_kind, &preview.inspection)
        };
        (WorktreeCleanup::Removed, deletion, workspace)
    } else {
        let workspace = if host_kind.is_hosted() && preview.inspection.workspace_exists {
            let (workspace, warning) =
                close_orphaned_workspace(host, &preview.record.session, preview.number);
            close_warning = warning;
            workspace
        } else {
            untouched_workspace(host_kind, &preview.inspection)
        };
        (
            WorktreeCleanup::Missing,
            BranchDeletion::Kept(BranchRetentionReason::MissingWorktree),
            workspace,
        )
    };
    host.remove_launcher(&preview.record.session);
    // A Rex launcher is written under the worktree's provisional id before its tab exists;
    // it is still there when the tab opened but the launcher never reached its own `rm`.
    if preview.record.host == AgentHost::Rex {
        host.remove_launcher(&rex::pending_id(Path::new(&preview.record.worktree)));
    }
    host.mark_removal(&preview.record.session, false);
    let (branch, branch_reason) = match deletion {
        BranchDeletion::Removed => (BranchCleanup::Removed, None),
        BranchDeletion::Kept(reason) => (BranchCleanup::Kept, Some(reason)),
    };
    let remote = match branch_reason {
        Some(BranchRetentionReason::RemoteUnreachable) => preview
            .inspection
            .unreachable_remote
            .clone()
            .or_else(|| preview.record.base_remote.clone()),
        Some(BranchRetentionReason::PrMergedIntoOtherBase) => merged_into,
        _ => None,
    };
    Ok(CleanupResult {
        warning: preview.inspection.warning,
        workspace_warning: close_warning,
        branch_reason,
        remote,
        number: preview.number,
        title: preview.title,
        worktree_path: preview.record.worktree,
        branch_name: preview.record.branch,
        base: preview.record.base,
        workspace_id: preview.record.session,
        worktree,
        branch,
        workspace,
    })
}

/// The outcome for a workspace this cleanup did not close: inside Herdr, one the inspection
/// did not find was already closed; outside a host, tsk never looks, so it is kept.
pub fn untouched_workspace(
    host_kind: HostKind,
    inspection: &CleanupInspection,
) -> WorkspaceCleanup {
    if host_kind.is_hosted() && !inspection.workspace_exists {
        WorkspaceCleanup::Missing
    } else {
        WorkspaceCleanup::Kept
    }
}

/// Close the recorded workspace of a dispatch whose worktree was already gone, which the
/// inspection found still open: with no checkout left, `herdr worktree remove` cannot close
/// it. A refused close keeps the workspace and says why; the cleanup converges anyway.
pub fn close_orphaned_workspace(
    host: &mut impl DispatchHost,
    workspace_id: &str,
    number: u64,
) -> (WorkspaceCleanup, Option<String>) {
    match host.close_task_workspace(workspace_id, number) {
        Ok(()) => (WorkspaceCleanup::Removed, None),
        Err(error) => (
            WorkspaceCleanup::Kept,
            Some(format!(
                "could not close {} {workspace_id}: {error}",
                AgentHost::noun_of(workspace_id)
            )),
        ),
    }
}

/// Both warnings a cleanup has to show, in one line.
pub fn join_warnings(first: Option<String>, second: Option<String>) -> Option<String> {
    match (first, second) {
        (Some(first), Some(second)) => Some(format!("{first}; {second}")),
        (first, second) => first.or(second),
    }
}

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
fn remove_windows_worktree(
    host: &mut impl DispatchHost,
    preview: &CleanupPreview,
    close_workspace: bool,
) -> Result<(), CleanupError> {
    let (project, worktree) = (&preview.project, Path::new(&preview.record.worktree));
    if close_workspace {
        host.close_workspace(&preview.record.session)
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
    if host.worktree_dirty(worktree).map_err(CleanupError::Host)? {
        return Err(CleanupError::DirtyWorktree);
    }
    // Marked once git starts and until the removal is known to have finished or touched
    // nothing: if tsk exits or git stops midway, the next inspection reads git's deletions
    // as a partial removal rather than as uncommitted work.
    let workspace = &preview.record.session;
    let Err(error) = host.remove_marked_worktree(project, worktree, workspace) else {
        return Ok(());
    };
    // Git checks the worktree itself before deleting anything: its dirty refusal means
    // something changed it after the recheck, whatever the leftovers look like.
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
            Err(match removal_failure(&error) {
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
        RemovalState::Partial { registered } => Err(partly_removed(&preview.record, registered)),
    }
}

/// What is left of a removal git stopped partway, and how to finish it by hand. Only
/// committed files are missing, so every commit is on the branch; the advice never deletes
/// anything without saying what it deletes.
fn partly_removed(record: &Dispatch, registered: bool) -> CleanupError {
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

/// What a mark of a started Windows removal holds.
const REMOVAL_STARTED: &[u8] = b"git worktree remove started\n";

/// `git worktree remove`. On Windows its Git tree outlives tsk, because a removal stopped
/// midway strands a half-deleted checkout, and `started` runs once Git is running.
fn system_remove_git_worktree(
    project: &Path,
    worktree: &Path,
    started: Option<&mut dyn FnMut()>,
) -> Result<(), String> {
    let worktree = worktree
        .to_str()
        .ok_or_else(|| "worktree path is not UTF-8".to_string())?;
    let args = ["worktree", "remove", worktree];
    let output = if cfg!(windows) {
        let mut nothing = || {};
        crate::git_base::git_process_output_outliving_tsk(
            project,
            &args,
            WINDOWS_REMOVAL_TIMEOUT,
            started.unwrap_or(&mut nothing),
        )
    } else {
        crate::git_base::git_process_output_timeout(project, &args, Duration::from_secs(5))
    }?;
    if output.status.success() {
        Ok(())
    } else {
        Err(command_failure("git worktree remove", &output))
    }
}

/// What a removal left of the worktree. Git's removal deletes files without touching the
/// index, so only unstaged deletions of tracked files can be its doing; anything else
/// (modified, added, staged, renamed, untracked) is work, never a partial removal.
fn leftover_state(project: &Path, worktree: &Path) -> Result<RemovalState, String> {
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

/// What a Windows removal that failed left of the worktree.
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
fn removal_failure(error: &str) -> Option<RemovalBlock> {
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

/// Where one row of a background cleanup stands. A handful per card, so the outcome is
/// held inline rather than boxed.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CleanupSlot {
    Queued,
    Running,
    Done(Result<CleanupResult, CleanupError>),
}

#[derive(Debug, Default)]
struct CleanupJobState {
    rows: Vec<CleanupSlot>,
    /// Rows the board withdrew because their task's dispatch changed: never touched.
    cancelled: Vec<bool>,
    /// Every row's git and Herdr work has landed.
    settled: bool,
    /// Told whenever a row moves or the job settles.
    waker: WorkerWaker,
}

/// A board cleanup's host work running off the event loop, one slot per planned row. The
/// worker fills it; the board polls it each frame and never waits on it.
#[derive(Debug, Clone, Default)]
pub struct CleanupJob {
    state: std::sync::Arc<std::sync::Mutex<CleanupJobState>>,
    /// The state dir whose `tsk.json` the worker rereads right before each row's host work.
    store: Option<PathBuf>,
}

/// Identity, not content: two handles are equal when they watch the same job.
impl PartialEq for CleanupJob {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.state, &other.state)
    }
}

impl Eq for CleanupJob {}

impl CleanupJob {
    pub fn new(rows: usize) -> Self {
        let job = Self::default();
        if let Ok(mut state) = job.state.lock() {
            state.rows = vec![CleanupSlot::Queued; rows];
            state.cancelled = vec![false; rows];
            state.settled = rows == 0;
        }
        job
    }

    /// Bind each row to its task's dispatch as `tsk.json` in `state_dir` records it: the
    /// worker rereads the store right before a row's host work and skips a row whose dispatch
    /// another board or process relaunched or cleaned meanwhile.
    pub fn bound_to_store(mut self, state_dir: &Path) -> Self {
        self.store = Some(state_dir.to_path_buf());
        self
    }

    /// Withdraw row `index` before the worker reaches it: it lands as `dispatch-changed`.
    pub fn cancel(&self, index: usize) {
        if let Ok(mut state) = self.state.lock() {
            if let Some(flag) = state.cancelled.get_mut(index) {
                *flag = true;
            }
        }
    }

    /// Whether row `index` still names its task's current dispatch: not withdrawn by the
    /// board, and (when bound) still the record on disk.
    pub fn row_current(&self, index: usize, row: &CleanupPlanRow) -> bool {
        let cancelled = self
            .state
            .lock()
            .map(|state| state.cancelled.get(index).copied().unwrap_or(true))
            .unwrap_or(true);
        if cancelled {
            return false;
        }
        let Some(dir) = &self.store else {
            return true;
        };
        crate::store::TaskStore::new(dir).load().is_ok_and(|state| {
            state
                .get(row.task_id)
                .and_then(|task| task.dispatch.as_ref())
                == Some(&row.record)
        })
    }

    /// Wake the board through `waker` whenever a row moves or the job settles.
    pub fn wake_with(&self, waker: WorkerWaker) {
        if let Ok(mut state) = self.state.lock() {
            state.waker = waker;
        }
    }

    fn set(&self, index: usize, slot: CleanupSlot) {
        let waker = self.state.lock().ok().map(|mut state| {
            if let Some(row) = state.rows.get_mut(index) {
                *row = slot;
            }
            state.waker.clone()
        });
        waker.inspect(|waker| waker.wake(WorkerEvent::CleanupRow));
    }

    pub fn start(&self, index: usize) {
        self.set(index, CleanupSlot::Running);
    }

    pub fn finish(&self, index: usize, result: Result<CleanupResult, CleanupError>) {
        self.set(index, CleanupSlot::Done(result));
    }

    pub fn settle(&self) {
        let waker = self.state.lock().ok().map(|mut state| {
            state.settled = true;
            state.waker.clone()
        });
        waker.inspect(|waker| waker.wake(WorkerEvent::CleanupRow));
    }

    /// Every row's slot and whether the job settled; `None` while the worker holds the lock.
    pub fn snapshot(&self) -> Option<(Vec<CleanupSlot>, bool)> {
        self.state
            .try_lock()
            .ok()
            .map(|state| (state.rows.clone(), state.settled))
    }
}

/// Run every planned row in order; a refusal on one never stops the others.
pub fn run_cleanup_job(
    job: &CleanupJob,
    plan: &[CleanupPlanRow],
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) {
    for (index, row) in plan.iter().enumerate() {
        run_cleanup_row(job, index, row, host_kind, host);
    }
    job.settle();
}

/// One row of [`run_cleanup_job`].
pub fn run_cleanup_row(
    job: &CleanupJob,
    index: usize,
    row: &CleanupPlanRow,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) {
    job.start(index);
    // Checked right before the host work, not only when `y` planned the row: the board
    // stays interactive meanwhile, so the task may have been relaunched since.
    let result = if job.row_current(index, row) {
        clean_planned_with_host(row, host_kind, host)
    } else {
        Err(CleanupError::DispatchChanged)
    };
    job.finish(index, result);
}

/// Launch the cursor task. Domain state changes only after every host command succeeds.
pub fn run_with_host(
    state: &mut DomainState,
    id: Uuid,
    profiles: &AgentProfiles,
    again: bool,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<DispatchResult, DispatchError> {
    run_with_host_base(state, id, profiles, again, host_kind, None, host)
}

/// What starting a task does, decided before any status change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartRoute {
    /// A plain status change: the task is unassigned or assigned to a person, its agent is
    /// still running, or the caller is that agent.
    Plain,
    /// Assigned and never dispatched: dispatch it, which starts it.
    Dispatch,
    /// Dispatched before, and the agent is gone: relaunch only when asked.
    AgentGone { assignee: String },
    /// Assigned and never dispatched, but dispatch cannot work here: a plain start that says
    /// why nothing launched ([`launch_unavailable`]).
    NoLaunch { reason: &'static str },
}

/// The no-launch reason when tsk runs outside any host (Herdr or Rex).
pub const NO_LAUNCH_NO_HOST: &str = "outside Herdr or Rex";
/// The no-launch reason for a desk task.
pub const NO_LAUNCH_DESK: &str = "desk task has no repository";

/// Why `action` refuses on a dispatch `host` owns, run from another host.
pub fn other_host(host: AgentHost, action: &str) -> String {
    format!(
        "dispatched in {}; {action} from {}",
        host.label(),
        host.label()
    )
}

/// Whether `record` belongs to a host other than the running one. Outside any host nothing
/// is asked of a host, so no record is another's.
pub fn owned_elsewhere(record: &Dispatch, host_kind: HostKind) -> bool {
    host_kind
        .agent_host()
        .is_some_and(|running| running != record.host)
}

/// Why an assigned task's start cannot launch at all, so it is a plain start instead of a
/// refusal: tsk is outside any host, or the task is on the desk. Every other launch refusal
/// (profile, base, git, Herdr failures) still leaves the task unstarted.
pub fn launch_unavailable(task: &Task, host_kind: HostKind) -> Option<&'static str> {
    if !host_kind.is_hosted() {
        Some(NO_LAUNCH_NO_HOST)
    } else if task.scope == TaskScope::Global {
        Some(NO_LAUNCH_DESK)
    } else {
        None
    }
}

/// The status row (and CLI line) for a start that could not launch.
pub fn no_launch_message(reason: &str) -> String {
    format!("started · no launch: {reason}")
}

/// Route a start of `task` by `actor` (`you`, or the agent profile named by `TSK_AGENT`).
///
/// A dispatched task asks Herdr whether its agent still runs in the workspace's root pane.
/// Uncertainty never launches and never prompts: outside Herdr, or when Herdr cannot answer
/// (any root-pane or agent query failure), the start is plain. A cleaned record, a workspace
/// Herdr reports as not found, or a pane with no agent means the agent is gone.
pub fn start_route(
    task: &Task,
    actor: &str,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> StartRoute {
    start_route_checked(task, actor, host_kind, host).0
}

/// What the start route learned about a dispatched task's agent, for reply delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentCheck {
    /// No live dispatched agent was asked about: unassigned, never dispatched, gone, or the
    /// assignee's own start.
    NotChecked,
    /// A live dispatch record, but tsk runs outside any host, so its agent cannot be asked.
    NoHost,
    /// The host reports an agent in the dispatched agent's pane (Herdr: the pane labelled with
    /// its name, else the workspace's root pane), under its live name (`None` when the agent
    /// is unnamed). Whether it is the dispatched agent is checked before anything is sent.
    /// `label` is the pane's label when the lookup that found the pane read one.
    Running {
        pane: String,
        name: Option<String>,
        label: Option<String>,
    },
    /// Herdr could not answer; the start was plain.
    Unreachable { reason: String },
    /// The dispatch belongs to another host, which alone can ask after its agent; the start
    /// was plain.
    OtherHost(AgentHost),
}

/// [`start_route`], plus what it learned about the agent, so a caller can deliver to the
/// running agent without asking Herdr again for the route.
pub fn start_route_checked(
    task: &Task,
    actor: &str,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> (StartRoute, AgentCheck) {
    let plain = (StartRoute::Plain, AgentCheck::NotChecked);
    // Unassigned, or assigned to a person (you, or a named one): nothing to launch or ask.
    let Some(assignee) = task.agent_assignee() else {
        return plain;
    };
    // An agent starting its own task never launches another copy of itself.
    if actor == assignee {
        return plain;
    }
    let Some(record) = task.dispatch.as_ref() else {
        let route = match launch_unavailable(task, host_kind) {
            Some(reason) => StartRoute::NoLaunch { reason },
            None => StartRoute::Dispatch,
        };
        return (route, AgentCheck::NotChecked);
    };
    let gone = (
        StartRoute::AgentGone {
            assignee: assignee.to_string(),
        },
        AgentCheck::NotChecked,
    );
    if record.cleaned {
        return gone;
    }
    if !host_kind.is_hosted() {
        return (StartRoute::Plain, AgentCheck::NoHost);
    }
    if owned_elsewhere(record, host_kind) {
        return (StartRoute::Plain, AgentCheck::OtherHost(record.host));
    }
    let agent = task.number.map(|number| agent_name(number, assignee));
    match host.find_agent(&record.session, agent.as_deref()) {
        Ok(FoundAgent {
            agent: PaneAgent::Absent,
            ..
        })
        | Err(RootPaneError::WorkspaceGone(_)) => gone,
        Ok(FoundAgent {
            pane,
            label,
            agent: PaneAgent::Present { name },
        }) => (StartRoute::Plain, AgentCheck::Running { pane, name, label }),
        Err(RootPaneError::Failed(reason)) => {
            (StartRoute::Plain, AgentCheck::Unreachable { reason })
        }
    }
}

/// What starting one released task did: a task in `ready` whose last prerequisite just became
/// done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleasedStart {
    /// A plain start.
    Started,
    /// Assigned, but dispatch cannot work here: a plain start that says why.
    NoLaunch(&'static str),
    /// The start dispatched the assigned agent.
    Dispatched(Box<DispatchResult>),
    /// Its earlier agent is gone: a plain start. Relaunching stays a deliberate cursor action.
    AgentGone(String),
    /// Not started: a launch cannot run now (a marked-set dispatch is landing). Still ready.
    Waits(&'static str),
    /// Started with the done, then its launch refused or failed: back to ready. The done stands.
    BackToReady(String),
    /// The launch refused or failed, and the save putting the task back to ready failed too: it
    /// is started on disk with no agent. Carries the launch reason and the save error.
    NotLaunched(String, String),
    /// The agent launched, but the save recording it failed: the task is started on disk without
    /// its record. Carries the launch and the save error.
    Unrecorded(Box<DispatchResult>, String),
    /// The start itself failed: the task stays ready. The done stands.
    Failed(String),
    /// Started, and the assignee's agent is launching off the board's event loop; its outcome
    /// is reported when it lands.
    Launching(String),
    /// The launch failed after the task changed on the board: its status stays as set there.
    LaunchFailed(String),
}

/// One task a completion released, and what its start did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Released {
    pub number: u64,
    /// The prerequisite whose completion released it.
    pub after: u64,
    pub start: ReleasedStart,
}

/// Why a released task waits while a marked-set dispatch is still landing: it may be in that
/// batch, and a second launch would leave an agent without a record.
pub const NO_LAUNCH_DISPATCH_RUNNING: &str = "a dispatch is running";

/// Start what the completions recorded in `state` since the last take released, through the
/// same route as any start by `actor`. Run it on the state that gets saved, after any merge with
/// other writers and under the store lock, so a release never misses a prerequisite another
/// process completed. Every released task starts here, so the done and the starts land in one
/// save and join the done's undo entry; an assigned task never dispatched is also held for a
/// launch once that save lands ([`launch_released_with_host`]). Started on disk, it is no other
/// start's to dispatch. `launch_blocked` (a running marked-set dispatch) leaves such a task
/// ready instead, with the reason.
pub fn plan_released_with_host(
    state: &mut DomainState,
    actor: &str,
    host_kind: HostKind,
    launch_blocked: Option<&'static str>,
    host: &mut impl DispatchHost,
) -> Vec<Released> {
    let done = state.take_completed();
    let mut released = Vec::new();
    for (id, after) in state.released_by(&done) {
        let Some(task) = state.get(id) else {
            continue;
        };
        let Some(number) = task.number else {
            continue;
        };
        let (start, launch) = match start_route(task, actor, host_kind, host) {
            StartRoute::Dispatch => match launch_blocked {
                Some(reason) => {
                    released.push(Released {
                        number,
                        after,
                        start: ReleasedStart::Waits(reason),
                    });
                    continue;
                }
                None => (ReleasedStart::Started, true),
            },
            StartRoute::NoLaunch { reason } => (ReleasedStart::NoLaunch(reason), false),
            StartRoute::AgentGone { assignee } => (ReleasedStart::AgentGone(assignee), false),
            StartRoute::Plain => (ReleasedStart::Started, false),
        };
        match state.start_released(id, after) {
            Ok(()) if launch => state.hold_launch(id, after),
            Ok(()) => released.push(Released {
                number,
                after,
                start,
            }),
            Err(error) => released.push(Released {
                number,
                after,
                start: ReleasedStart::Failed(error.to_string()),
            }),
        }
    }
    released
}

/// Launch the agent of each released task `state` holds for a launch, after the save that
/// started them, outside the store lock; save `state` afterwards. A launch records its dispatch
/// on the started task; a refused or failed one puts the task back to ready.
pub fn launch_released_with_host(
    state: &mut DomainState,
    state_dir: &Path,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Vec<Released> {
    let launches = state.take_pending_launches();
    if launches.is_empty() {
        return Vec::new();
    }
    let profiles = ensure_platform_supported()
        .map_err(|error| error.to_string())
        .and_then(|()| AgentProfiles::load(state_dir).map_err(|error| error.to_string()));
    let mut released = Vec::new();
    for (id, after) in launches {
        let Some((number, started_revision)) = state
            .get(id)
            .and_then(|task| Some((task.number?, task.revision)))
        else {
            continue;
        };
        let launched = profiles.clone().and_then(|profiles| {
            let eligible = check_with_host(state, id, &profiles, false, host_kind, host)
                .map_err(|error| error.to_string())?;
            let launched =
                launch_with_host(&eligible, None, host).map_err(|error| error.to_string())?;
            Ok((eligible, launched))
        });
        let launch = ReleasedLaunch {
            id,
            number,
            after,
            assignee: String::new(),
            started_revision,
        };
        released.push(settle_released(state, &launch, launched));
    }
    released
}

/// A released task whose agent launches off the board's event loop: what recording its
/// outcome needs once it lands ([`land_released`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleasedLaunch {
    pub id: Uuid,
    pub number: u64,
    /// The prerequisite whose completion released it.
    pub after: u64,
    pub assignee: String,
    /// The task's revision right after the save that started it.
    started_revision: Uuid,
}

/// Record a released launch's outcome on `state`: its dispatch, or the task back to ready.
fn settle_released(
    state: &mut DomainState,
    launch: &ReleasedLaunch,
    launched: Result<(EligibleDispatch, Launched), String>,
) -> Released {
    let committed = launched.and_then(|(eligible, launched)| {
        commit_launch_with_status(state, eligible, launched, false)
            .map_err(|error| error.to_string())
    });
    let start = match committed {
        Ok(result) => {
            let _ = state.note_released_dispatch(launch.id, launch.after, launch.started_revision);
            ReleasedStart::Dispatched(Box::new(result))
        }
        Err(reason) => {
            let _ = state.return_released_to_ready(launch.id, launch.started_revision);
            ReleasedStart::BackToReady(reason)
        }
    };
    Released {
        number: launch.number,
        after: launch.after,
        start,
    }
}

/// [`launch_released_with_host`] for the board: check each released task held for a launch
/// here, and hand the launches to the host's background launcher. Returns the tasks that
/// went back to ready at once, the launches in flight, and their batch. A host that launches
/// inline has every outcome on the batch already; [`land_released`] records them.
pub fn begin_released_launches(
    state: &mut DomainState,
    state_dir: &Path,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> (Vec<Released>, Vec<ReleasedLaunch>, LaunchBatch) {
    let profiles = ensure_platform_supported()
        .map_err(|error| error.to_string())
        .and_then(|()| AgentProfiles::load(state_dir).map_err(|error| error.to_string()));
    let mut refused = Vec::new();
    let mut launches = Vec::new();
    let mut jobs = Vec::new();
    for (id, after) in state.take_pending_launches() {
        let Some((number, started_revision)) = state
            .get(id)
            .and_then(|task| Some((task.number?, task.revision)))
        else {
            continue;
        };
        let mut launch = ReleasedLaunch {
            id,
            number,
            after,
            assignee: String::new(),
            started_revision,
        };
        let checked = profiles.clone().and_then(|profiles| {
            check_task(state, id, &profiles, host_kind).map_err(|error| error.to_string())
        });
        match checked {
            Ok(eligible) => {
                launch.assignee = eligible.assignee.clone();
                launches.push(launch);
                jobs.push(eligible);
            }
            Err(reason) => refused.push(settle_released(state, &launch, Err(reason))),
        }
    }
    let batch = if jobs.is_empty() {
        LaunchBatch::new(0)
    } else {
        host.begin_launches(jobs)
    };
    (refused, launches, batch)
}

/// Record the released launches that landed on `state`, each against the task it started. The
/// board stayed usable while they ran, so each lands against the task as it is now:
///
/// - launched: its dispatch is recorded, unless the task is gone or was dispatched elsewhere
///   meanwhile, which reports the running agent as unrecorded;
/// - failed: the task goes back to ready, unless a status was set on it meanwhile (or it is
///   gone), which stays and reports the launch as failed.
pub fn land_released(
    state: &mut DomainState,
    launches: &[ReleasedLaunch],
    landed: Vec<(EligibleDispatch, Result<Launched, DispatchError>)>,
) -> Vec<Released> {
    landed
        .into_iter()
        .filter_map(|(job, outcome)| {
            let launch = launches.iter().find(|launch| launch.id == job.id)?;
            let current = state.get(job.id);
            let gone = current.is_none_or(|task| task.soft_deleted);
            let start = match outcome {
                Ok(launched) if gone || current.is_some_and(|task| task.dispatch.is_some()) => {
                    ReleasedStart::Unrecorded(
                        Box::new(launch_result(job, launched)),
                        "the task changed meanwhile".into(),
                    )
                }
                Ok(launched) => return Some(settle_released(state, launch, Ok((job, launched)))),
                Err(error)
                    if gone || current.is_some_and(|task| job.status_touched_since(task)) =>
                {
                    ReleasedStart::LaunchFailed(error.to_string())
                }
                Err(error) => return Some(settle_released(state, launch, Err(error.to_string()))),
            };
            Some(Released {
                number: launch.number,
                after: launch.after,
                start,
            })
        })
        .collect()
}

/// Save `local` and start what its completions released: decided under the save's lock against
/// the merged state, with the done and every start in that one save. Then each held launch runs,
/// and a second save records the dispatches. Only that first save can fail the call: a
/// failure keeps the completions and held launches on `local`, so a retry decides and launches
/// again. A failed second save leaves the done and the starts durable; each launch it lost is
/// reported as [`ReleasedStart::Unrecorded`] and `local` reloads from disk. The result is in
/// board order.
pub fn save_releasing_with_host(
    store: &crate::store::TaskStore,
    local: &mut DomainState,
    actor: &str,
    host_kind: HostKind,
    launch_blocked: Option<&'static str>,
    host: &mut impl DispatchHost,
) -> Result<Vec<Released>, crate::store::StoreError> {
    let mut released =
        save_releasing_planned(store, local, actor, host_kind, launch_blocked, host)?;
    let launched = launch_released_with_host(local, store.path(), host_kind, host);
    released.extend(save_released(store, local, launched));
    released.sort_by_key(|released| released.number);
    Ok(released)
}

/// The first save of [`save_releasing_with_host`]: the done and every start it released,
/// decided under the save's lock. Launches stay held on `local`
/// ([`DomainState::take_pending_launches`]).
pub fn save_releasing_planned(
    store: &crate::store::TaskStore,
    local: &mut DomainState,
    actor: &str,
    host_kind: HostKind,
    launch_blocked: Option<&'static str>,
    host: &mut impl DispatchHost,
) -> Result<Vec<Released>, crate::store::StoreError> {
    let completed = local.completed_ids();
    match store.reload_merge_save_then(local, |merged| {
        plan_released_with_host(merged, actor, host_kind, launch_blocked, host)
    }) {
        Ok(released) => Ok(released),
        Err(error) => {
            // The write failed after the merge decided: keep what Retry needs to decide again.
            local.restore_completed(completed);
            Err(error)
        }
    }
}

/// Save the released launches recorded on `local`: each dispatch, or its task back to ready.
/// A failed save leaves the done and the starts durable; each launch it lost is reported as
/// [`ReleasedStart::Unrecorded`] and `local` reloads from disk.
pub fn save_released(
    store: &crate::store::TaskStore,
    local: &mut DomainState,
    launched: Vec<Released>,
) -> Vec<Released> {
    if launched.is_empty() {
        return launched;
    }
    let recorded = store.reload_merge_save(local);
    let launched = launched
        .into_iter()
        .map(|mut released| {
            if let Err(error) = &recorded {
                released.start = unsaved(released.start, error);
            }
            released
        })
        .collect();
    if recorded.is_err() {
        if let Ok(fresh) = store.load() {
            *local = fresh;
        }
    }
    launched
}

/// What a released launch's outcome means once the save after it failed: the done and the start
/// are durable, the record or the rollback to ready is not. A running agent whose record a
/// restore refused is to be checked or stopped before anything runs again.
pub fn unsaved(start: ReleasedStart, error: &crate::store::StoreError) -> ReleasedStart {
    match start {
        ReleasedStart::Dispatched(result) => {
            let error = match error {
                crate::store::StoreError::Restored => format!("{error}; {RESTORED_LAUNCH_KEPT}"),
                _ => error.to_string(),
            };
            ReleasedStart::Unrecorded(result, error)
        }
        ReleasedStart::BackToReady(reason) => ReleasedStart::NotLaunched(reason, error.to_string()),
        other => other,
    }
}

/// Warnings for releases whose save after the launch failed, without the `tsk status:` prefix.
pub fn released_warnings(released: &[Released]) -> Vec<String> {
    released
        .iter()
        .filter_map(|released| match &released.start {
            ReleasedStart::Unrecorded(launch, error) => Some(format!(
                "T{}'s agent @{} is running but its record did not save (worktree {}): {error}",
                released.number, launch.assignee, launch.record.worktree
            )),
            ReleasedStart::NotLaunched(_, error) => Some(format!(
                "T{} is started but no agent launched; couldn't save it back to ready: {error}",
                released.number
            )),
            _ => None,
        })
        .collect()
}

/// One line for what a completion released: `T203 started · T202 done`, with any launch or
/// refusal named per task.
pub fn released_message(released: &[Released]) -> Option<String> {
    if released.is_empty() {
        return None;
    }
    let mut parts: Vec<String> = released
        .iter()
        .map(|released| {
            let number = released.number;
            match &released.start {
                ReleasedStart::Started => format!("T{number} started"),
                ReleasedStart::NoLaunch(reason) => {
                    format!("T{number} started · no launch: {reason}")
                }
                ReleasedStart::Dispatched(result) => {
                    let mut text = format!("T{number} dispatched to @{}", result.assignee);
                    if let Some(warning) = &result.warning {
                        text.push_str(" · ");
                        text.push_str(warning);
                    }
                    text
                }
                ReleasedStart::AgentGone(assignee) => {
                    format!("T{number} started · @{assignee} gone, not relaunched")
                }
                ReleasedStart::Waits(reason) => {
                    format!("T{number} waits: {reason}; ctrl+s starts it")
                }
                ReleasedStart::BackToReady(reason) => format!("T{number} back to ready: {reason}"),
                ReleasedStart::NotLaunched(_, error) => format!(
                    "T{number} is started but no agent launched; couldn't save it back to ready: \
                     {error}"
                ),
                ReleasedStart::Unrecorded(result, _) => format!(
                    "T{number} started · @{} is running but its record did not save · worktree {}",
                    result.assignee, result.record.worktree
                ),
                ReleasedStart::Failed(reason) => format!("T{number} stays ready: {reason}"),
                ReleasedStart::Launching(assignee) => {
                    format!("T{number} started · dispatching to @{assignee}…")
                }
                ReleasedStart::LaunchFailed(reason) => format!("T{number} not launched: {reason}"),
            }
        })
        .collect();
    let mut done: Vec<u64> = released.iter().map(|released| released.after).collect();
    done.sort_unstable();
    done.dedup();
    let done = done
        .iter()
        .map(|number| format!("T{number}"))
        .collect::<Vec<_>>()
        .join(", ");
    parts.push(format!("{done} done"));
    Some(parts.join(" · "))
}

/// How a reply delivery ended. Nothing here changes the task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    Sent,
    /// The agent waits on a permission prompt or question; nothing was sent.
    AgentWaiting,
    /// Herdr failed, before or during the send.
    Unreachable(String),
    /// The pane's agent is not the one tsk dispatched (another agent, or an unnamed one not in
    /// the pane labelled `t<n>-<profile>` inside the worktree); nothing was sent.
    NotInPane,
    /// tsk runs outside any host; nothing was sent.
    NoHost,
    /// The dispatch belongs to another host; nothing was sent.
    OtherHost(AgentHost),
}

/// The message a reply delivery submits: `[tsk T<n> <label>]`, then the reply this action
/// stored, if any. Multi-line text stays intact; Herdr submits it as one message.
pub fn delivery_text(number: u64, label: &str, reply: Option<&str>) -> String {
    match reply.map(str::trim).filter(|reply| !reply.is_empty()) {
        Some(reply) => format!("[tsk T{number} {label}] {reply}"),
        None => format!("[tsk T{number} {label}]"),
    }
}

/// Deliver `reply` (the text this action stored, or nothing) to `task`'s dispatched agent,
/// when `check` found one. The live agent must carry the name dispatch gave it
/// ([`agent_name`]), both in `check` and again just before the send, so an answer never
/// reaches another agent that took over the pane. A Herdr agent that lost its name (a server
/// restart clears it) is named again first, only when [`heal_agent_name`] finds it in the
/// pane labelled for this dispatch, inside its worktree. `None` when no delivery applies (no live dispatch). Sends at most once and
/// never retries.
pub fn deliver_reply(
    task: &Task,
    check: &AgentCheck,
    label_text: &str,
    reply: Option<&str>,
    host: &mut impl DispatchHost,
) -> Option<Delivery> {
    let number = task.number?;
    let expected = agent_name(number, task.agent_assignee()?);
    let herdr = task
        .dispatch
        .as_ref()
        .filter(|record| record.host == AgentHost::Herdr);
    match check {
        AgentCheck::NotChecked => None,
        AgentCheck::NoHost => Some(Delivery::NoHost),
        AgentCheck::OtherHost(host) => Some(Delivery::OtherHost(*host)),
        AgentCheck::Unreachable { reason } => Some(Delivery::Unreachable(reason.clone())),
        AgentCheck::Running {
            name: Some(name), ..
        } if *name != expected => Some(Delivery::NotInPane),
        AgentCheck::Running { name: None, .. } if herdr.is_none() => Some(Delivery::NotInPane),
        AgentCheck::Running { pane, label, .. } => {
            let text = delivery_text(number, label_text, reply);
            // The route was read before the save: confirm the pane still holds this agent. A
            // host that reads the name with the agent's state right before its send does both
            // in that one read.
            if herdr.is_none() {
                if let Some(sent) = host.prompt_if_named(pane, &expected, &text) {
                    return Some(prompt_delivery(sent));
                }
            }
            let healed = match host.pane_agent(pane) {
                Ok(PaneAgent::Present { name: Some(name) }) if name == expected => false,
                Ok(PaneAgent::Present { name: None }) => match herdr {
                    Some(record) => match heal_agent_name(record, pane, &expected, host) {
                        Ok(()) => true,
                        Err(delivery) => return Some(delivery),
                    },
                    None => return Some(Delivery::NotInPane),
                },
                Ok(_) => return Some(Delivery::NotInPane),
                Err(reason) => return Some(Delivery::Unreachable(reason)),
            };
            let delivery = prompt_delivery(host.prompt_named(pane, &expected, &text));
            // The route's pane list already showed a label: no pane to label.
            if delivery == Delivery::Sent && herdr.is_some() && !healed && label.is_none() {
                backfill_pane_label(pane, &expected, host);
            }
            Some(delivery)
        }
    }
}

/// What a prompt's outcome means for a delivery.
fn prompt_delivery(sent: Result<(), PromptError>) -> Delivery {
    match sent {
        Ok(()) => Delivery::Sent,
        Err(PromptError::AgentBlocked) => Delivery::AgentWaiting,
        Err(PromptError::NotInPane) => Delivery::NotInPane,
        Err(PromptError::Failed(reason)) => Delivery::Unreachable(reason),
    }
}

/// Name the unnamed Herdr agent in `pane` `expected` again, after a server restart cleared
/// the name, only when it sits where this dispatch's agent was: its pane carries the label
/// `expected`, which tsk sets only once the agent held that name, and works inside the
/// recorded worktree. Like Rex's block label, this trusts the labelled pane: it cannot tell
/// the resumed agent from another unnamed agent started by hand in that same pane. The rename is one attempt (a name another agent holds refuses), and
/// the pane is read once more to confirm the name before anything is sent.
fn heal_agent_name(
    record: &Dispatch,
    pane: &str,
    expected: &str,
    host: &mut impl DispatchHost,
) -> Result<(), Delivery> {
    let anchor = host.pane_anchor(pane).map_err(Delivery::Unreachable)?;
    let inside = anchor
        .cwd
        .as_deref()
        .is_some_and(|cwd| path_within(Path::new(cwd), Path::new(&record.worktree)));
    if anchor.label.as_deref() != Some(expected) || !inside {
        return Err(Delivery::NotInPane);
    }
    match host.rename_agent(pane, expected) {
        Ok(()) => {}
        Err(RenameError::Refused(_)) => return Err(Delivery::NotInPane),
        Err(RenameError::Failed(reason)) => return Err(Delivery::Unreachable(reason)),
    }
    match host.pane_agent(pane) {
        Ok(PaneAgent::Present { name: Some(name) }) if name == expected => Ok(()),
        Ok(_) => Err(Delivery::NotInPane),
        Err(reason) => Err(Delivery::Unreachable(reason)),
    }
}

/// After a send to the Herdr agent named `expected`, label its pane `expected` when it has no
/// label yet: a dispatch from before tsk labelled panes gains the label a later server restart
/// needs. A pane labelled otherwise keeps its label. Best effort.
fn backfill_pane_label(pane: &str, expected: &str, host: &mut impl DispatchHost) {
    if host
        .pane_anchor(pane)
        .is_ok_and(|anchor| anchor.label.is_none())
    {
        let _ = host.label_pane(pane, expected);
    }
}

/// Whether `inner` is `outer` or inside it, both existing directories, resolved first (Herdr
/// reports a canonical cwd, while the record keeps the path as dispatch made it). A path that
/// is gone, such as a deleted worktree a stale cwd still names, is never inside.
fn path_within(inner: &Path, outer: &Path) -> bool {
    let resolve = |path: &Path| {
        path.canonicalize()
            .ok()
            .filter(|resolved| resolved.is_dir())
    };
    let (Some(inner), Some(outer)) = (resolve(inner), resolve(outer)) else {
        return false;
    };
    if cfg!(windows) {
        let (inner, outer) = (
            normalize_windows_path(&inner.to_string_lossy()),
            normalize_windows_path(&outer.to_string_lossy()),
        );
        inner == outer || inner.starts_with(&format!("{}\\", outer.trim_end_matches('\\')))
    } else {
        inner.starts_with(&outer)
    }
}

/// The status-row line for a reply-and-start (or an unblock to ready) that delivered, or
/// tried to. `status` is the task's new status; `noun` names what was sent: `reply` for an
/// unblock, `feedback` for a send-back, counted when there was more than one
/// ([`ClosingMessage::noun`]).
pub fn delivery_message(status: &str, assignee: &str, noun: &str, delivery: &Delivery) -> String {
    match delivery {
        Delivery::Sent => format!("{status} · {noun} sent to @{assignee}"),
        Delivery::AgentWaiting => {
            format!("{status} · @{assignee} is waiting on a prompt; {noun} kept on the task")
        }
        Delivery::Unreachable(_) => {
            format!("{status} · could not reach @{assignee}; {noun} kept on the task")
        }
        Delivery::NotInPane => format!(
            "{status} · {noun} not sent: @{assignee} is not in its pane; {noun} kept on the task"
        ),
        Delivery::NoHost => format!("{status} · {noun} not sent: {NO_LAUNCH_NO_HOST}"),
        Delivery::OtherHost(host) => {
            format!("{status} · {noun} not sent: {}", other_host(*host, "reply"))
        }
    }
}

/// What a status change that closed a task's block or review round sends its running agent:
/// every entry you left on that record, oldest first, so feedback saved earlier in the round
/// (`Shift+Enter`) goes out with the send-back that closes it. Each record closes once, so
/// each entry is delivered once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosingMessage {
    /// `sent back` or `unblocked`.
    pub label: &'static str,
    /// `feedback` or `reply`, counted when there is more than one: `2 feedback entries`,
    /// `3 replies`.
    pub noun: String,
    /// The body after `[tsk T<n> <label>]`, if any.
    pub text: Option<String>,
    /// How many of your entries `text` carries.
    pub entries: usize,
}

/// The message owed for the record `task` last closed: a review round sent back (it went to
/// started), or a block that went to started or ready. `None` while a record is open, or when
/// the last one closed some other way. The caller makes sure its own action closed it.
pub fn closing_message(task: &Task) -> Option<ClosingMessage> {
    if task.block.is_some() {
        return None;
    }
    let record = task.past_blocks.last()?;
    let entries = record.owner_entries();
    let count = entries.len();
    let counted = |one: &str, many: &str| match count {
        0 | 1 => one.to_string(),
        count => format!("{count} {many}"),
    };
    if record.is_review() {
        (record.resolution == Some(crate::domain::Resolution::SentBack)).then(|| ClosingMessage {
            label: "sent back",
            noun: counted("feedback", "feedback entries"),
            text: send_back_text(&entries, &record.failed_checks()),
            entries: count,
        })
    } else {
        matches!(task.status, HumanStatus::Started | HumanStatus::Ready).then(|| ClosingMessage {
            label: "unblocked",
            noun: counted("reply", "replies"),
            text: numbered_entries(&entries),
            entries: count,
        })
    }
}

/// One entry as is; several numbered, one per line: `1. …` then `2. …`.
fn numbered_entries(entries: &[&str]) -> Option<String> {
    let entries = entries
        .iter()
        .map(|entry| entry.trim())
        .filter(|entry| !entry.is_empty())
        .collect::<Vec<_>>();
    match entries.as_slice() {
        [] => None,
        [entry] => Some(entry.to_string()),
        entries => Some(
            entries
                .iter()
                .enumerate()
                .map(|(index, entry)| format!("{}. {entry}", index + 1))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
    }
}

/// The message a send-back delivers: the round's feedback entries, then its failed checks.
pub fn send_back_text(feedback: &[&str], failed: &[&str]) -> Option<String> {
    let numbered = feedback
        .iter()
        .filter(|entry| !entry.trim().is_empty())
        .count()
        > 1;
    let feedback = numbered_entries(feedback);
    let failed = (!failed.is_empty()).then(|| format!("Failed checks: {}", failed.join("; ")));
    match (feedback, failed) {
        // Numbered entries end on their own line; one entry runs on as before.
        (Some(feedback), Some(failed)) if numbered => Some(format!("{feedback}\n{failed}")),
        (Some(feedback), Some(failed)) => Some(format!("{feedback} {failed}")),
        (Some(feedback), None) => Some(feedback),
        (None, failed) => failed,
    }
}

/// One-off base overrides do not edit the task's saved preference or an existing dispatch.
#[allow(clippy::too_many_arguments)]
pub fn run_with_host_base(
    state: &mut DomainState,
    id: Uuid,
    profiles: &AgentProfiles,
    again: bool,
    host_kind: HostKind,
    base_override: Option<&str>,
    host: &mut impl DispatchHost,
) -> Result<DispatchResult, DispatchError> {
    let eligible = check_with_host(state, id, profiles, again, host_kind, host)?;
    let launched = launch_with_host(&eligible, base_override, host)?;
    let (record, undo) = (launched.record.clone(), launched.undo.clone());
    commit_launch(state, eligible, launched)
        .map_err(|error| unrecorded(host, &record, &undo, error))
}

/// The next step after a restore refused a launch's record: the launch was taken back.
const RESTORED_LAUNCH_UNDONE: &str = "run it again";
/// The next step after a restore refused a launch's record: an agent or its leftovers remain.
const RESTORED_LAUNCH_KEPT: &str = "check or stop it before running again";

/// A launch whose record did not land: take it back, so a retry never starts a second agent
/// beside it, and say whether that worked.
pub fn unrecorded(
    host: &mut impl DispatchHost,
    record: &Dispatch,
    undo: &LaunchUndo,
    error: DispatchError,
) -> DispatchError {
    error.noting(&take_back(host, record, undo).0)
}

/// [`unrecorded`] for a failed record save. A save a restore refused also names the next step:
/// run it again once the launch is undone, otherwise check or stop what stayed first.
pub fn unrecorded_save(
    host: &mut impl DispatchHost,
    record: &Dispatch,
    undo: &LaunchUndo,
    error: &crate::store::StoreError,
) -> DispatchError {
    let (note, undone) = take_back(host, record, undo);
    let note = match (error, undone) {
        (crate::store::StoreError::Restored, true) => format!("{note}: {RESTORED_LAUNCH_UNDONE}"),
        (crate::store::StoreError::Restored, false) => format!("{note}: {RESTORED_LAUNCH_KEPT}"),
        _ => note,
    };
    DispatchError::Store(error.to_string()).noting(&note)
}

/// Undo a launch whose record did not land: what to say about it, and whether it was undone.
fn take_back(host: &mut impl DispatchHost, record: &Dispatch, undo: &LaunchUndo) -> (String, bool) {
    match undo_launch(host, record, undo) {
        // Typed into the recorded workspace's pane: the agent runs there.
        None if undo.created == Created::Nothing => ("the agent may still run".into(), false),
        None => ("launch undone".into(), true),
        Some(left) if left.workspace_open => (
            format!("left behind: {}; the agent may still run", left.what),
            false,
        ),
        Some(left) => (format!("left behind: {}", left.what), false),
    }
}

/// A task that passed every dispatch check, with what its launch needs. Owns its data so a
/// launch can run off the board's event loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EligibleDispatch {
    pub id: Uuid,
    pub number: u64,
    pub assignee: String,
    task: Task,
    profile: crate::agents::AgentProfile,
    project: PathBuf,
    /// The `[project."<path>"]` settings for `project`, if `config.toml` has them.
    settings: Option<crate::agents::ProjectSettings>,
    again: bool,
    /// The host the launch runs in, recorded on the dispatch.
    host: AgentHost,
}

impl EligibleDispatch {
    /// The task's explicit dispatch base, `None` for the repository's remote default.
    pub fn base(&self) -> Option<&str> {
        self.task.base.as_deref()
    }

    /// The task's repository.
    pub fn project(&self) -> &Path {
        &self.project
    }

    /// The dispatch record the task held when it was checked: `None` for a first dispatch, the
    /// record a relaunch replaces otherwise.
    pub fn checked_dispatch(&self) -> Option<&Dispatch> {
        self.task.dispatch.as_ref()
    }

    /// Whether a human changed `current`'s status (or archived, deleted, restored it) since this
    /// check, judged from its history rather than the value: blocking and unblocking again
    /// counts. History rewritten under the snapshot (an undo) counts too.
    pub fn status_touched_since(&self, current: &Task) -> bool {
        use crate::domain::TaskEventKind as Kind;
        let before = &self.task.history;
        let Some(added) = current
            .history
            .get(before.len()..)
            .filter(|_| current.history.starts_with(before))
        else {
            return true;
        };
        added.iter().any(|event| {
            matches!(
                event.kind,
                Kind::StatusSet
                    | Kind::Completed
                    | Kind::Reopened
                    | Kind::SoftDeleted
                    | Kind::Restored
                    | Kind::Archived
                    | Kind::Unarchived
            )
        })
    }
}

/// What one launch produced before it is recorded on the task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launched {
    pub record: Dispatch,
    pub naming: Option<AgentNaming>,
    pub warning: Option<String>,
    pub undo: LaunchUndo,
}

/// What a launch created that was not there before it, so a failure after it can take that
/// back ([`undo_launch`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchUndo {
    project: PathBuf,
    created: Created,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Created {
    /// A relaunch typed into the recorded workspace's pane.
    Nothing,
    /// A relaunch opened a workspace on the recorded worktree.
    Workspace,
    /// A worktree and its workspace. `branch_from` is the commit a branch made for this
    /// launch started at; a branch an earlier dispatch recorded stays.
    Worktree { branch_from: Option<String> },
}

/// What an undone launch had to leave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leftover {
    /// What stayed and why, for the error to name.
    pub what: String,
    /// The launch's workspace stayed open, so its agent may still run.
    pub workspace_open: bool,
}

/// Take back what a launch created after it failed, or after its record could not be saved:
/// the workspace, the worktree unless it holds changes, and a branch made for the launch
/// while its tip is still where it started. A worktree that stays still loses its workspace,
/// which stops the agent: with no record, a retry would start a second one beside it.
/// Returns what stayed, or `None` when nothing did.
pub fn undo_launch(
    host: &mut impl DispatchHost,
    record: &Dispatch,
    undo: &LaunchUndo,
) -> Option<Leftover> {
    let workspace = &record.session;
    let noun = AgentHost::noun_of(workspace);
    let worktree = Path::new(&record.worktree);
    let branch_from = match &undo.created {
        Created::Nothing => return None,
        Created::Workspace => {
            return host.close_workspace(workspace).err().map(|error| Leftover {
                what: format!("{noun} {workspace} ({error})"),
                workspace_open: true,
            });
        }
        Created::Worktree { branch_from } => branch_from,
    };
    let both = |reason: String| Leftover {
        what: format!(
            "worktree {} and {noun} {workspace} ({reason})",
            record.worktree
        ),
        workspace_open: true,
    };
    let checkout = |reason: String| Leftover {
        what: format!(
            "worktree {} ({reason}); {noun} {workspace} closed",
            record.worktree
        ),
        workspace_open: false,
    };
    let removed = if host.platform() == HostPlatform::Windows {
        // Closing first ends the agent, so nothing holds the checkout git removes.
        host.close_workspace(workspace)
            .map_err(both)
            .and_then(|()| {
                let preview = CleanupPreview {
                    number: 0,
                    title: String::new(),
                    project: undo.project.clone(),
                    record: record.clone(),
                    inspection: CleanupInspection::default(),
                };
                remove_windows_worktree(host, &preview, false)
                    .map(|()| host.mark_removal(workspace, false))
                    .map_err(|error| checkout(error.reason()))
            })
    } else {
        match host.worktree_dirty(worktree) {
            Ok(false) => host.remove_host_worktree(workspace),
            Ok(true) => Err(CleanupError::DirtyWorktree.reason()),
            Err(error) => Err(error),
        }
        .map_err(|reason| match host.close_workspace(workspace) {
            Ok(()) => checkout(reason),
            Err(error) => both(format!("{reason}; {error}")),
        })
    };
    if let Err(left) = removed {
        return Some(left);
    }
    let tip = branch_from.as_deref()?;
    let branch = |reason: String| Leftover {
        what: format!("branch {} ({reason})", record.branch),
        workspace_open: false,
    };
    match host.delete_branch_at_tip(&undo.project, &record.branch, tip) {
        Ok(BranchDeletion::Removed) => None,
        Ok(BranchDeletion::Kept(reason)) => Some(branch(reason.short().to_string())),
        // Already gone is what was wanted.
        Err(_) if host.branch_tip(&undo.project, &record.branch) == Ok(None) => None,
        Err(error) => Some(branch(error)),
    }
}

/// Every refusal a dispatch can give before any worktree or workspace exists. The only host
/// call is the local git-repository check.
pub fn check_with_host(
    state: &DomainState,
    id: Uuid,
    profiles: &AgentProfiles,
    again: bool,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<EligibleDispatch, DispatchError> {
    check_inner(state, id, profiles, again, host_kind, &mut |project| {
        host.is_git_repo(project) == Ok(true)
    })
}

/// The same checks from task state alone, leaving out the git-repository check: the bulk card
/// runs that one off the event loop ([`DispatchHost::begin_git_checks`]), and each bulk launch
/// repeats it before creating anything ([`launch_bulk_job`]).
pub fn check_task(
    state: &DomainState,
    id: Uuid,
    profiles: &AgentProfiles,
    host_kind: HostKind,
) -> Result<EligibleDispatch, DispatchError> {
    check_task_again(state, id, profiles, false, host_kind)
}

/// [`check_task`] for a launch that may be a relaunch (`again`): the board's single dispatch,
/// whose repository check runs with its launch off the event loop ([`launch_bulk_job`]).
pub fn check_task_again(
    state: &DomainState,
    id: Uuid,
    profiles: &AgentProfiles,
    again: bool,
    host_kind: HostKind,
) -> Result<EligibleDispatch, DispatchError> {
    check_inner(state, id, profiles, again, host_kind, &mut |_| true)
}

fn check_inner(
    state: &DomainState,
    id: Uuid,
    profiles: &AgentProfiles,
    again: bool,
    host_kind: HostKind,
    is_git_repo: &mut dyn FnMut(&Path) -> bool,
) -> Result<EligibleDispatch, DispatchError> {
    let task = state.get(id).cloned().ok_or(DispatchError::UnknownTask)?;
    let number = task.number.ok_or(DispatchError::UnknownTask)?;
    // A person (you, or a named one) is never dispatched, even when a profile later takes
    // their name.
    let assignee = task
        .agent_assignee()
        .map(str::to_string)
        .ok_or(DispatchError::NoAssignee)?;
    if !host_kind.is_hosted() {
        return Err(DispatchError::NoHost);
    }
    if task.soft_deleted {
        return Err(DispatchError::SoftDeletedTask);
    }
    if task.archived
        || matches!(
            &task.scope,
            TaskScope::Project { path } if state.is_project_archived(path)
        )
    {
        return Err(DispatchError::ArchivedTask);
    }
    if task.status == HumanStatus::Done {
        return Err(DispatchError::DoneTask);
    }
    let project = match &task.scope {
        TaskScope::Project { path } => PathBuf::from(path),
        TaskScope::Global => return Err(DispatchError::NeedsGitProject),
    };
    if !is_git_repo(&project) {
        return Err(DispatchError::NeedsGitProject);
    }
    let mut profile = profiles
        .get(&assignee)
        .ok_or_else(|| DispatchError::UnknownAgent(assignee.clone()))?
        .clone();
    // The launched agent's `tsk` calls sign blocks and replies with its profile name.
    profile
        .env
        .insert(crate::domain::AGENT_ENV.to_string(), assignee.clone());
    if let Some(existing) = &task.dispatch {
        if !again {
            return Err(DispatchError::AlreadyDispatched(existing.worktree.clone()));
        }
        // A cleaned record left nothing open on its host, so any host may relaunch it.
        if !existing.cleaned && owned_elsewhere(existing, host_kind) {
            return Err(DispatchError::OtherHost(existing.host));
        }
    }
    let host = host_kind.agent_host().ok_or(DispatchError::NoHost)?;
    let settings = profiles.project(&project).cloned();
    Ok(EligibleDispatch {
        id,
        number,
        assignee,
        task,
        profile,
        project,
        settings,
        again,
        host,
    })
}

/// What `tsk dispatch --show-prompt` prints: the launch a dispatch would run now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptPreview {
    pub number: u64,
    pub assignee: String,
    /// The rendered command, with the prompt as its last argument.
    pub argv: Vec<String>,
    /// The names of the profile's `env` variables; their values are never shown.
    pub env_names: Vec<String>,
    /// The task has no dispatch record, so its worktree and branch are predicted.
    pub predicted: bool,
    /// A desk task: nothing dispatches it, and its worktree, branch, and base stay unfilled.
    pub desk: bool,
}

/// Render the launch the task's assignee would get, without launching or writing anything.
/// Any status works, and Herdr is not needed. A dispatched task renders from its record; any
/// other project task from the branch and base a first dispatch would take, resolved the same
/// way from refs already fetched. A desk task keeps the placeholders it cannot fill.
pub fn preview_prompt(
    state: &DomainState,
    id: Uuid,
    profiles: &AgentProfiles,
    base_override: Option<&str>,
    host: &mut impl DispatchHost,
) -> Result<PromptPreview, DispatchError> {
    let task = state.get(id).ok_or(DispatchError::UnknownTask)?;
    let number = task.number.ok_or(DispatchError::UnknownTask)?;
    let assignee = task
        .agent_assignee()
        .map(str::to_string)
        .ok_or(DispatchError::NoAssignee)?;
    let profile = profiles
        .get(&assignee)
        .ok_or_else(|| DispatchError::UnknownAgent(assignee.clone()))?;
    let project = match &task.scope {
        TaskScope::Project { path } => Some(PathBuf::from(path)),
        TaskScope::Global => None,
    };
    let settings = project
        .as_deref()
        .and_then(|project| profiles.project(project));
    let (worktree, branch, base) = match &task.dispatch {
        Some(record) => (
            record.worktree.clone(),
            record.branch.clone(),
            record
                .base
                .as_deref()
                .map(|base| {
                    crate::git_base::short_name_for_remote(base, record.base_remote.as_deref())
                })
                .unwrap_or_default(),
        ),
        None => match &project {
            Some(project) => {
                // The same choices `launch_with_host` makes for a first dispatch.
                let explicit = base_override.or(task.base.as_deref());
                let choice = host
                    .resolve_base_cached(project, explicit)
                    .map_err(|reason| {
                        if explicit.is_some() {
                            DispatchError::UnknownBase(reason)
                        } else {
                            DispatchError::NoDefaultBase(reason)
                        }
                    })?;
                let base = crate::git_base::short_name_for_remote(
                    &choice.reference,
                    choice.remote.as_deref(),
                );
                let root = host
                    .worktree_root(project)
                    .map_err(DispatchError::AgentConfig)?;
                let names = DispatchNames::new(number, &task.title);
                let branch = free_branch(host, project, &names, number)?;
                let worktree = root
                    .and_then(|root| worktree_path(&root, project, &branch))
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "{worktree}".into());
                (worktree, branch, base)
            }
            None => ("{worktree}".into(), "{branch}".into(), "{base}".into()),
        },
    };
    let steps = rendered_steps(task);
    let rendered = profile.render(
        &RenderContext {
            number,
            title: &task.title,
            notes: task.notes.as_deref().unwrap_or_default(),
            steps: &steps,
            worktree: &worktree,
            branch: &branch,
            base: &base,
        },
        settings,
    );
    let mut env_names = rendered.env.keys().cloned().collect::<Vec<_>>();
    env_names.push(crate::domain::AGENT_ENV.to_string());
    env_names.sort();
    Ok(PromptPreview {
        number,
        assignee,
        argv: rendered.argv,
        env_names,
        predicted: task.dispatch.is_none() && project.is_some(),
        desk: project.is_none(),
    })
}

/// Create or reuse the worktree and launch the agent in its pane. Touches no task state, so
/// it can run on another thread; [`commit_launch`] records the result.
pub fn launch_with_host(
    eligible: &EligibleDispatch,
    base_override: Option<&str>,
    host: &mut impl DispatchHost,
) -> Result<Launched, DispatchError> {
    let EligibleDispatch {
        number,
        assignee,
        task,
        profile,
        project,
        settings,
        ..
    } = eligible;
    let number = *number;
    let project = project.as_path();
    let platform = host.platform();
    if host.launches_as_command() {
        // Rex has no Windows build.
        if platform == HostPlatform::Windows {
            return Err(DispatchError::UnsupportedPlatform(
                "dispatch into Rex on Windows is not built yet".into(),
            ));
        }
    }
    // Checked before anything is created; an unanswered check stays quiet rather than nag.
    let long_paths_off =
        platform == HostPlatform::Windows && host.long_paths_enabled(project) == Ok(false);
    // The launch line must be safe to type before any worktree or workspace exists.
    let powershell = if platform == HostPlatform::Windows {
        let powershell = host
            .powershell_path()
            .map_err(DispatchError::UnsupportedPlatform)?;
        let launcher = host.launcher_path("check").map_err(DispatchError::Host)?;
        powershell_launch_line(&powershell, &launcher)?;
        // The launcher would refuse in the pane, after the dispatch is recorded. A program
        // name built from a template is left to it.
        if let Some(program) = profile.command.first().filter(|name| !name.contains('{')) {
            if let Some(batch) = host.batch_only_program(program, &profile.env) {
                return Err(DispatchError::AgentConfig(
                    crate::agents::batch_only_refusal(program, &batch),
                ));
            }
        }
        Some(powershell)
    } else {
        let launcher = host.launcher_path("check").map_err(DispatchError::Host)?;
        sh_launch_line(&launcher)?;
        if let Some(refusal) = crate::agents::unix_env_refusal(&profile.env) {
            return Err(DispatchError::AgentConfig(refusal));
        }
        None
    };
    let mut warning = None;
    let mut pane_use = PaneUse::Type;
    let (
        worktree,
        branch,
        base,
        base_ref,
        base_commit,
        base_remote,
        mut workspace_id,
        mut pane_id,
        made,
    ) = if let Some(existing) = task.dispatch.as_ref().filter(|_| eligible.again) {
        if existing.cleaned {
            let label = workspace_label(number, &task.title);
            // The recreated checkout goes under today's root; the record takes its path.
            host.worktree_root(project)
                .map_err(DispatchError::AgentConfig)?;
            // Herdr's create command deliberately handles both cases: it creates a missing
            // branch from the recorded base, or checks out an existing retained branch.
            let recreated = host
                .create_worktree(
                    project,
                    &existing.branch,
                    existing.base_commit.as_deref().or(existing.base.as_deref()),
                    &label,
                )
                .map_err(DispatchError::Host)?;
            (
                recreated.path.to_string_lossy().into_owned(),
                recreated.branch,
                existing.base.clone(),
                existing.base_ref.clone(),
                existing.base_commit.clone(),
                existing.base_remote.clone(),
                recreated.workspace_id,
                recreated.root_pane_id,
                // A missing branch comes back from the recorded base; either way it is
                // the recorded one and stays.
                Created::Worktree { branch_from: None },
            )
        } else if let Some(reuse) = match host.reusable_pane(
            &existing.session,
            &agent_name(number, assignee),
            Path::new(&existing.worktree),
        ) {
            Ok(reuse) => Some(reuse),
            // Only a workspace Herdr says is gone is reopened; any other failure may leave
            // the agent running there, so nothing launches.
            Err(RootPaneError::WorkspaceGone(_)) => None,
            Err(RootPaneError::Failed(reason)) => return Err(DispatchError::Host(reason)),
        } {
            let pane = match reuse {
                Reuse::Type(pane) => pane,
                Reuse::Replace(pane) => {
                    pane_use = PaneUse::Replace;
                    pane
                }
                Reuse::Add(anchor) => {
                    pane_use = PaneUse::Add;
                    anchor
                }
            };
            (
                existing.worktree.clone(),
                existing.branch.clone(),
                existing.base.clone(),
                existing.base_ref.clone(),
                existing.base_commit.clone(),
                existing.base_remote.clone(),
                existing.session.clone(),
                pane,
                Created::Nothing,
            )
        } else {
            // The workspace was closed but the worktree is kept: open a new workspace on it.
            let label = workspace_label(number, &task.title);
            let reopened = host
                .open_worktree(project, Path::new(&existing.worktree), &label)
                .map_err(DispatchError::Host)?;
            (
                reopened.path.to_string_lossy().into_owned(),
                existing.branch.clone(),
                existing.base.clone(),
                existing.base_ref.clone(),
                existing.base_commit.clone(),
                existing.base_remote.clone(),
                reopened.workspace_id,
                reopened.root_pane_id,
                Created::Workspace,
            )
        }
    } else {
        let names = DispatchNames::new(number, &task.title);
        let label = names.label.clone();
        let explicit = base_override.or(task.base.as_deref());
        let choice = host
            .resolve_base_choice(project, explicit)
            .map_err(|reason| {
                if explicit.is_some() {
                    DispatchError::UnknownBase(reason)
                } else {
                    DispatchError::NoDefaultBase(reason)
                }
            })?;
        let base = choice.reference;
        warning = choice.warning;
        host.worktree_root(project)
            .map_err(DispatchError::AgentConfig)?;
        let requested_branch = free_branch(host, project, &names, number)?;
        let created = host
            .create_worktree(
                project,
                &requested_branch,
                Some(choice.commit.as_deref().unwrap_or(&base)),
                &label,
            )
            .map_err(DispatchError::Host)?;
        // `free_branch` found no branch of this name, so Herdr made it at the base.
        let made = Created::Worktree {
            branch_from: choice.commit.clone(),
        };
        (
            created.path.to_string_lossy().into_owned(),
            created.branch,
            Some(base),
            Some(choice.full_ref),
            choice.commit,
            choice.remote,
            created.workspace_id,
            created.root_pane_id,
            made,
        )
    };

    // A relaunch reuses the pane; never rename an agent that is still running there, it may be
    // the previous launch under another assignee. An unanswered check counts as occupied.
    // A host that launches as a session's command labels the agent there instead.
    let name_launch = !host.launches_as_command()
        && (task.dispatch.is_none() || host.pane_has_agent(&pane_id) == Ok(false));
    let steps = rendered_steps(task);
    let short_base = base
        .as_deref()
        .map(|base| crate::git_base::short_name_for_remote(base, base_remote.as_deref()))
        .unwrap_or_default();
    let rendered = profile.render(
        &RenderContext {
            number,
            title: &task.title,
            notes: task.notes.as_deref().unwrap_or_default(),
            steps: &steps,
            worktree: &worktree,
            branch: &branch,
            base: &short_base,
        },
        settings.as_ref(),
    );
    let launch = run_launch(
        host,
        platform,
        powershell.as_deref(),
        (
            &workspace_id,
            &pane_id,
            if made == Created::Nothing {
                pane_use
            } else {
                PaneUse::New
            },
        ),
        &rendered,
        (&agent_name(number, assignee), Path::new(&worktree)),
        // A relaunch's new tab goes back to the recorded tab's session while it is open.
        task.dispatch
            .as_ref()
            .filter(|_| eligible.again)
            .map(|record| record.session.as_str()),
    );
    if let Ok(Some((session, block, note))) = &launch {
        // Rex opens the tab with the launch: it replaces the provisional id. A replaced or
        // added agent block keeps its tab, so the record's id does not change.
        workspace_id = session.clone();
        pane_id = block.clone();
        if let Some(note) = note {
            warning = Some(match warning.take() {
                Some(earlier) => format!("{earlier}; {note}"),
                None => note.clone(),
            });
        }
    }
    let record = Dispatch {
        argv: rendered.argv,
        worktree,
        branch,
        base,
        base_ref,
        base_commit,
        base_remote,
        host: eligible.host,
        session: workspace_id,
        at: SystemTime::now(),
        cleaned: false,
    };
    let undo = LaunchUndo {
        project: project.to_path_buf(),
        created: made,
    };
    if let Err(LaunchFailure {
        error,
        tab_uncertain,
    }) = launch
    {
        if tab_uncertain {
            return Err(error.noting(&format!(
                "worktree {} and branch {} kept",
                record.worktree, record.branch
            )));
        }
        // Nothing records this launch: take back what it created, or `tsk clean` never could.
        return Err(match undo_launch(host, &record, &undo) {
            None => error,
            Some(left) => error.noting(&format!("left behind: {}", left.what)),
        });
    }
    if long_paths_off {
        warning = Some(match warning {
            Some(earlier) => format!("{earlier}; {LONG_PATHS_OFF}"),
            None => LONG_PATHS_OFF.to_string(),
        });
    }

    Ok(Launched {
        record,
        naming: name_launch.then(|| AgentNaming {
            pane_id,
            name: agent_name(number, assignee),
        }),
        warning,
        undo,
    })
}

/// Type the launch line into the pane: a fixed line that runs a launcher script, deleted again
/// when the pane never ran it. No task text and no `env` value is ever typed.
///
/// A host that [`DispatchHost::launches_as_command`] instead opens a tab, labelled with
/// `session.0` in worktree `session.1`, whose command runs the launcher: its `(workspace id,
/// pane id)` comes back. Its relaunch into a recorded pane (`reuse`, a bare shell a server
/// restart left) labels the pane `session.0` and types the fixed line, as Herdr's does.
/// How a launch uses the pane it was handed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaneUse {
    /// A new worktree or workspace: a host that launches as a command opens a tab.
    New,
    /// A relaunch types into the pane, a shell left in the worktree.
    Type,
    /// A relaunch replaces the pane, whose agent exited, with a new one in its tab.
    Replace,
    /// A relaunch opens a new agent pane beside this one in its tab, the agent's own pane
    /// having been closed.
    Add,
}

/// Launch the agent: `Some((session, pane, note))` when a host that launches as a command
/// opened its pane, with a note on anything the launch could not tidy.
fn run_launch(
    host: &mut impl DispatchHost,
    platform: HostPlatform,
    powershell: Option<&Path>,
    (workspace_id, pane_id, pane_use): (&str, &str, PaneUse),
    rendered: &crate::agents::RenderedLaunch,
    session: (&str, &Path),
    near: Option<&str>,
) -> Result<Option<(String, String, Option<String>)>, LaunchFailure> {
    if host.launches_as_command() && pane_use == PaneUse::Type {
        host.label_pane(pane_id, session.0)
            .map_err(DispatchError::Host)?;
    } else if host.launches_as_command() {
        let launcher = host
            .write_launcher(
                workspace_id,
                &rendered.shell_script(
                    &host
                        .launcher_path(workspace_id)
                        .map_err(DispatchError::Host)?
                        .to_string_lossy(),
                ),
            )
            .map_err(DispatchError::Host)?;
        let command = [
            "/bin/sh".to_string(),
            launcher.to_string_lossy().into_owned(),
        ];
        let opened = if pane_use == PaneUse::Replace {
            host.replace_agent_pane(pane_id, session.0, session.1, &command)
                .map(|(pane, note)| (workspace_id.to_string(), pane, note))
                .map_err(LaunchFailure::from)
        } else if pane_use == PaneUse::Add {
            host.add_agent_pane(pane_id, session.0, session.1, &command)
                .map(|pane| (workspace_id.to_string(), pane, None))
                .map_err(LaunchFailure::from)
        } else {
            host.open_agent_session(near, session.0, session.1, &command)
                .map(|(session, pane)| (session, pane, None))
                .map_err(|error| match error {
                    OpenSessionError::Failed(reason) => LaunchFailure::from(reason),
                    OpenSessionError::Uncertain(reason) => LaunchFailure {
                        error: DispatchError::Host(reason),
                        tab_uncertain: true,
                    },
                })
        };
        return opened.map(Some).inspect_err(|_| {
            host.remove_launcher(workspace_id);
        });
    }
    let line = match platform {
        HostPlatform::Unix => {
            let launcher = host
                .launcher_path(workspace_id)
                .map_err(DispatchError::Host)?;
            let line = sh_launch_line(&launcher)?;
            host.write_launcher(
                workspace_id,
                &rendered.shell_script(&launcher.to_string_lossy()),
            )
            .map_err(DispatchError::Host)?;
            line
        }
        HostPlatform::Windows => {
            let launcher = host
                .write_launcher(workspace_id, &rendered.powershell_script())
                .map_err(DispatchError::Host)?;
            let powershell = powershell.expect("checked before launch");
            powershell_launch_line(powershell, &launcher).inspect_err(|_| {
                host.remove_launcher(workspace_id);
            })?
        }
    };
    host.run_in_pane(pane_id, &line)
        .map(|()| None)
        .map_err(|error| {
            host.remove_launcher(workspace_id);
            LaunchFailure::from(error)
        })
}

/// Why [`run_launch`] launched nothing.
#[derive(Debug)]
struct LaunchFailure {
    error: DispatchError,
    /// The host may have opened the agent's tab though its answer named none: the launch's
    /// worktree and branch stay, never removed under a running agent.
    tab_uncertain: bool,
}

impl From<DispatchError> for LaunchFailure {
    fn from(error: DispatchError) -> Self {
        Self {
            error,
            tab_uncertain: false,
        }
    }
}

impl From<String> for LaunchFailure {
    fn from(reason: String) -> Self {
        DispatchError::Host(reason).into()
    }
}

/// One bulk launch: confirm the repository first (the card checked it off the event loop, but
/// nothing on disk is frozen), then launch exactly as a single dispatch does.
pub fn launch_bulk_job(
    job: &EligibleDispatch,
    host: &mut impl DispatchHost,
) -> Result<Launched, DispatchError> {
    #[cfg(test)]
    thread_probe::record(&job.project);
    if host.is_git_repo(&job.project) != Ok(true) {
        return Err(DispatchError::NeedsGitProject);
    }
    launch_with_host(job, None, host)
}

/// Run `jobs` in order on one new thread with the host `make_host` builds there, landing each
/// outcome on the returned batch. Launches in one repository then share its fetch window. A
/// panicking launch still lands, as a failure, or the board would wait on it forever.
pub fn spawn_launches<H: DispatchHost>(
    jobs: Vec<EligibleDispatch>,
    make_host: impl FnOnce() -> H + Send + 'static,
) -> LaunchBatch {
    let batch = LaunchBatch::new(jobs.len());
    let landing = batch.clone();
    std::thread::spawn(move || {
        let mut host = make_host();
        for job in jobs {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                launch_bulk_job(&job, &mut host)
            }))
            .unwrap_or_else(|_| Err(DispatchError::Host("launch failed unexpectedly".into())));
            landing.land(job, outcome);
        }
    });
    batch
}

/// Which of a bulk card's repositories are git repositories, filled in off the event loop.
#[derive(Debug, Clone, Default)]
pub struct GitChecks(
    std::sync::Arc<std::sync::Mutex<Option<std::collections::HashMap<PathBuf, bool>>>>,
);

impl PartialEq for GitChecks {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for GitChecks {}

impl GitChecks {
    pub fn finish(&self, results: std::collections::HashMap<PathBuf, bool>) {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(results);
    }

    /// The results once every repository was checked.
    pub fn take(&self) -> Option<std::collections::HashMap<PathBuf, bool>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }
}

fn check_git_projects(
    projects: Vec<PathBuf>,
    host: &mut impl DispatchHost,
) -> std::collections::HashMap<PathBuf, bool> {
    projects
        .into_iter()
        .map(|project| {
            #[cfg(test)]
            thread_probe::record(&project);
            let git = host.is_git_repo(&project) == Ok(true);
            (project, git)
        })
        .collect()
}

/// Which thread ran each bulk git check and launch, by project path, so tests can prove the
/// system host's work leaves the board thread.
#[cfg(test)]
pub(crate) mod thread_probe {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::thread::ThreadId;

    static RUNS: Mutex<Vec<(PathBuf, ThreadId)>> = Mutex::new(Vec::new());

    pub(crate) fn record(project: &Path) {
        RUNS.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((project.to_path_buf(), std::thread::current().id()));
    }

    /// The threads that ran work for `project` (read by the bulk dispatch tests).
    pub(crate) fn threads(project: &Path) -> Vec<ThreadId> {
        RUNS.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter(|(path, _)| path == project)
            .map(|(_, thread)| *thread)
            .collect()
    }
}

/// Record a launch on its task: the dispatch record and `started`, in one domain change.
pub fn commit_launch(
    state: &mut DomainState,
    eligible: EligibleDispatch,
    launched: Launched,
) -> Result<DispatchResult, DispatchError> {
    commit_launch_with_status(state, eligible, launched, true)
}

/// [`commit_launch`], starting the task only when `start` is set.
pub fn commit_launch_with_status(
    state: &mut DomainState,
    eligible: EligibleDispatch,
    launched: Launched,
    start: bool,
) -> Result<DispatchResult, DispatchError> {
    state
        .record_dispatch_with_status(eligible.id, launched.record.clone(), start)
        .map_err(|error| DispatchError::Store(error.to_string()))?;
    Ok(launch_result(eligible, launched))
}

/// What a launch produced, recorded on its task or not.
fn launch_result(eligible: EligibleDispatch, launched: Launched) -> DispatchResult {
    DispatchResult {
        warning: launched.warning,
        number: eligible.number,
        title: eligible.task.title,
        naming: launched.naming,
        assignee: eligible.assignee,
        record: launched.record,
        undo: launched.undo,
    }
}

/// Refuse dispatch where the launch cannot run: on Windows the launcher needs the stock
/// Windows PowerShell. Checked at the board and CLI boundaries, before any worktree or
/// workspace is created.
pub fn ensure_platform_supported() -> Result<(), DispatchError> {
    #[cfg(windows)]
    if crate::cli::update::windows_powershell_path().is_err() {
        return Err(DispatchError::UnsupportedPlatform(
            UNSUPPORTED_PLATFORM.into(),
        ));
    }
    Ok(())
}

/// Herdr agent name for a dispatched task, e.g. `t105-claude`. Assignees are lowercase
/// thread-style names; Herdr refuses dots and names over 32 characters, so dots become hyphens
/// and the assignee part is truncated to fit.
pub fn agent_name(number: u64, assignee: &str) -> String {
    const MAX: usize = 32;
    let prefix = format!("t{number}-");
    let room = MAX.saturating_sub(prefix.len());
    let profile: String = assignee.replace('.', "-").chars().take(room).collect();
    let name = format!("{prefix}{}", profile.trim_end_matches('-'));
    name.trim_end_matches('-').to_string()
}

fn rendered_steps(task: &Task) -> String {
    task.steps
        .iter()
        .map(|step| format!("[{}] {}", if step.done { 'x' } else { ' ' }, step.text))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Longest slug a dispatch name carries, before any `-2` collision suffix.
const SLUG_MAX: usize = 30;

/// Branch, worktree directory, and Herdr workspace label for a first dispatch, cut from one rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchNames {
    /// Git-safe title component, possibly empty (a title of only symbols).
    pub slug: String,
    /// Herdr workspace label: `T<n>` plus the title words the slug kept, `…` when cut.
    pub label: String,
}

impl DispatchNames {
    pub fn new(number: u64, title: &str) -> Self {
        let (slug, words) = cut_title(title);
        let label = if words.is_empty() {
            format!("T{number}")
        } else {
            format!("T{number} {words}")
        };
        Self { slug, label }
    }

    /// `tsk/t<n>-<slug>`, or `tsk/t<n>` for an empty slug; `attempt` above 1 appends `-<attempt>`.
    pub fn branch(&self, number: u64, attempt: u32) -> String {
        let mut branch = format!("tsk/t{number}");
        if !self.slug.is_empty() {
            branch.push('-');
            branch.push_str(&self.slug);
        }
        if attempt > 1 {
            branch.push_str(&format!("-{attempt}"));
        }
        branch
    }
}

/// Label for a dispatch whose branch already exists (a cleaned record recreated by `--again`).
pub fn workspace_label(number: u64, title: &str) -> String {
    DispatchNames::new(number, title).label
}

/// Cuts the title into a slug and a label from one word list. Words are runs of alphanumeric
/// characters (any script); everything else separates them and becomes one `-`. Whole words are
/// kept while the lowercased slug stays within `SLUG_MAX` characters; a first word longer than
/// that is hard-cut at a character boundary. The label is the original title up to the end of
/// the last kept character, whitespace collapsed, with `…` only when something was cut.
fn cut_title(title: &str) -> (String, String) {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut slug = String::new();
    let mut slug_chars = 0;
    // Byte offset in `title` just past the last kept character.
    let mut kept_end = 0;
    let mut cut = false;
    for (start, word) in alphanumeric_words(&title) {
        let lower: String = word.chars().flat_map(char::to_lowercase).collect();
        let joined = slug_chars + usize::from(slug_chars > 0) + lower.chars().count();
        if joined <= SLUG_MAX {
            if slug_chars > 0 {
                slug.push('-');
            }
            slug.push_str(&lower);
            slug_chars = joined;
            kept_end = start + word.len();
            continue;
        }
        if slug_chars == 0 {
            for (offset, character) in word.char_indices() {
                let lowered: String = character.to_lowercase().collect();
                let width = lowered.chars().count();
                if slug_chars + width > SLUG_MAX {
                    break;
                }
                slug.push_str(&lowered);
                slug_chars += width;
                kept_end = start + offset + character.len_utf8();
            }
        }
        cut = true;
        break;
    }
    let label = if cut {
        format!("{}…", title[..kept_end].trim_end())
    } else {
        title
    };
    (slug, label)
}

/// Maximal runs of alphanumeric characters with their byte offsets.
fn alphanumeric_words(text: &str) -> Vec<(usize, &str)> {
    let mut words = Vec::new();
    let mut start = None;
    for (offset, character) in text.char_indices() {
        match (character.is_alphanumeric(), start) {
            (true, None) => start = Some(offset),
            (false, Some(begin)) => {
                words.push((begin, &text[begin..offset]));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(begin) = start {
        words.push((begin, &text[begin..]));
    }
    words
}

/// Real-host name check: a local or remote-tracking branch, a registered worktree in the
/// directory dispatch derives from `branch`, or any entry already at the checkout path a
/// dispatch would take (`<root>/<repo>/<directory>`), registered or not.
fn system_branch_taken(project: &Path, branch: &str, root: Option<&Path>) -> Result<bool, String> {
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

/// Collision suffixes tried before dispatch gives up (`-2` through this).
const MAX_NAME_ATTEMPT: u32 = 99;

/// First of `tsk/t<n>-<slug>`, `…-2`, `…-3` that no branch or worktree holds. A failed check
/// refuses: guessing could hand the agent someone else's branch.
fn free_branch(
    host: &mut impl DispatchHost,
    project: &Path,
    names: &DispatchNames,
    number: u64,
) -> Result<String, DispatchError> {
    for attempt in 1..=MAX_NAME_ATTEMPT {
        let branch = names.branch(number, attempt);
        if !host
            .branch_taken(project, &branch)
            .map_err(DispatchError::Host)?
        {
            return Ok(branch);
        }
    }
    Err(DispatchError::Host(format!(
        "no free branch name: {} through -{MAX_NAME_ATTEMPT} exist",
        names.branch(number, 1)
    )))
}

#[cfg(all(test, unix))]
mod perf_tests;

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::domain::{ProvenanceOrigin, TaskEventKind, UndoEntry};
    use crate::ui::board::{apply_intent, BoardModel};
    use crate::ui::input::BoardIntent;

    use super::*;

    static SEQ: AtomicU64 = AtomicU64::new(0);

    /// One feedback entry runs on before the failed checks, as it always did; several are
    /// numbered one per line, oldest first, and blank entries never count.
    #[test]
    fn send_back_text_numbers_several_entries() {
        let failed = ["no flicker", "docs build"];
        assert_eq!(
            send_back_text(&["fix it"], &failed).as_deref(),
            Some("fix it Failed checks: no flicker; docs build")
        );
        assert_eq!(
            send_back_text(&["fix it", "  ", "and the dip"], &failed).as_deref(),
            Some("1. fix it\n2. and the dip\nFailed checks: no flicker; docs build")
        );
        assert_eq!(
            send_back_text(&["fix it", "and the dip"], &[]).as_deref(),
            Some("1. fix it\n2. and the dip")
        );
        assert_eq!(
            send_back_text(&[], &failed).as_deref(),
            Some("Failed checks: no flicker; docs build")
        );
        assert_eq!(send_back_text(&[], &[]), None);
    }

    /// A process exit status carrying `code`, built the way each platform encodes it.
    fn exit_code(code: u8) -> std::process::ExitStatus {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(i32::from(code) << 8)
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(u32::from(code))
        }
    }

    #[derive(Default)]
    struct FakeHost {
        git: bool,
        taken: Vec<String>,
        fail_taken: Option<String>,
        /// What `worktree_root` refuses with: a bad `[dispatch] worktrees`.
        fail_root: Option<String>,
        created_labels: Vec<String>,
        fail_create: Option<String>,
        fail_run: Option<String>,
        pane_agent: Option<bool>,
        agent_checks: usize,
        creates: usize,
        roots: usize,
        runs: Vec<(String, String)>,
        created_bases: Vec<Option<String>>,
        inspected_bases: Vec<Option<String>>,
        cleanup: Option<CleanupInspection>,
        removed_herdr: usize,
        removed_git: usize,
        deleted_branches: usize,
        windows: bool,
        launchers: Vec<(String, String)>,
        removed_launchers: Vec<String>,
        long_paths: Option<bool>,
        /// Errors the next Herdr or git worktree removals return, oldest first.
        herdr_remove_errors: Vec<String>,
        git_remove_errors: Vec<String>,
        retry_waits: usize,
        /// What the next Windows removal checks find, oldest first; then nothing.
        blockers: Vec<Option<RemovalBlock>>,
        blocker_checks: usize,
        closed: usize,
        /// Every workspace closed by id, in order.
        closed_ids: Vec<String>,
        /// What a workspace close returns instead of closing.
        close_error: Option<String>,
        /// The state dir launchers go under; `C:\Users\Some One\tsk` when unset.
        state_dir: Option<String>,
        /// What a failed Windows removal left; `Intact` when unset.
        left_behind: Option<RemovalState>,
        /// What an unsettled removal from an earlier run left, if one is marked.
        interrupted: Option<RemovalState>,
        marks: Vec<(String, bool)>,
        /// Work the agent wrote while its workspace closed.
        dirty_after_close: bool,
        /// The repository has no `origin/HEAD`.
        no_default_base: bool,
        /// What fake `gh pr view` answers; `None` is no `gh` at all.
        pr: Option<PrLookup>,
        pr_lookups: usize,
        /// The local branch tip.
        tip: Option<String>,
        deleted_at_tip: Vec<String>,
        /// Every fake `gh pr merge`: branch, method, head.
        merges: Vec<(String, MergeMethod, String)>,
        merge_error: Option<String>,
        /// `gh pr merge` succeeds but only queues: the PR stays open.
        merge_queues: bool,
        /// The commit the base resolves to; unknown when unset.
        base_commit: Option<String>,
        /// Herdr says the recorded workspace is gone, so a relaunch reopens one.
        workspace_gone: bool,
        /// What a Windows profile's program resolves to when only batch files match.
        batch_only: Option<PathBuf>,
        /// The worktree holds uncommitted work from the start.
        dirty: bool,
        /// Why a delete at a tip keeps the branch instead.
        branch_kept: Option<BranchRetentionReason>,
        /// A whole-store restore of this document lands in this store as a pane command runs.
        restore_on_run: Option<(PathBuf, Vec<u8>)>,
        /// Launch as a session's command, as Rex does: what opening the session returns.
        command_session: Option<Result<(String, String), String>>,
        /// Every session opened: label, worktree, command.
        sessions: Vec<(String, PathBuf, Vec<String>)>,
        /// Every pane labelled before a relaunch typed into it: pane, label.
        labels: Vec<(String, String)>,
        /// Workspace closes and git worktree removals, in the order they ran.
        events: Vec<&'static str>,
        /// What fake gh says of the repository's `deleteBranchOnMerge`; unknown when unset.
        delete_on_merge: Option<bool>,
        /// Remote-branch checks after a merge, and the waits between them.
        remote_checks: usize,
        pauses: usize,
    }

    impl DispatchHost for FakeHost {
        fn launches_as_command(&self) -> bool {
            self.command_session.is_some()
        }

        fn label_pane(&mut self, pane: &str, label: &str) -> Result<(), String> {
            self.labels.push((pane.into(), label.into()));
            Ok(())
        }

        fn open_agent_session(
            &mut self,
            _near: Option<&str>,
            label: &str,
            worktree: &Path,
            command: &[String],
        ) -> Result<(String, String), OpenSessionError> {
            self.sessions
                .push((label.into(), worktree.to_path_buf(), command.to_vec()));
            self.command_session
                .clone()
                .expect("a command-session host")
                .map_err(OpenSessionError::Failed)
        }

        fn is_git_repo(&mut self, _: &Path) -> Result<bool, String> {
            Ok(self.git)
        }

        fn resolve_base(&mut self, _: &Path) -> Result<String, String> {
            if self.no_default_base {
                return Err("repo has no origin default branch".into());
            }
            Ok("main".into())
        }

        fn resolve_base_choice(
            &mut self,
            project: &Path,
            explicit: Option<&str>,
        ) -> Result<crate::git_base::ResolvedBase, String> {
            let reference = match explicit {
                Some(base) => base.to_string(),
                None => self.resolve_base(project)?,
            };
            Ok(crate::git_base::ResolvedBase {
                full_ref: format!("refs/heads/{reference}"),
                reference,
                commit: self.base_commit.clone(),
                remote: None,
                warning: None,
            })
        }

        fn open_worktree(
            &mut self,
            _: &Path,
            worktree: &Path,
            _: &str,
        ) -> Result<CreatedWorktree, String> {
            Ok(CreatedWorktree {
                path: worktree.to_path_buf(),
                branch: String::new(),
                workspace_id: "w10".into(),
                root_pane_id: "w10:p1".into(),
            })
        }

        fn batch_only_program(
            &self,
            _: &str,
            _: &std::collections::BTreeMap<String, String>,
        ) -> Option<PathBuf> {
            self.batch_only.clone()
        }

        fn worktree_root(&self, _: &Path) -> Result<Option<PathBuf>, String> {
            match &self.fail_root {
                Some(error) => Err(error.clone()),
                None => Ok(Some(PathBuf::from("/worktrees"))),
            }
        }

        fn branch_taken(&mut self, _: &Path, branch: &str) -> Result<bool, String> {
            if let Some(error) = self.fail_taken.clone() {
                return Err(error);
            }
            Ok(self.taken.iter().any(|taken| taken == branch))
        }

        fn create_worktree(
            &mut self,
            _: &Path,
            branch: &str,
            base: Option<&str>,
            label: &str,
        ) -> Result<CreatedWorktree, String> {
            self.creates += 1;
            self.created_bases.push(base.map(str::to_string));
            self.created_labels.push(label.into());
            if let Some(error) = self.fail_create.clone() {
                return Err(error);
            }
            Ok(CreatedWorktree {
                path: "/tmp/worktree".into(),
                branch: branch.into(),
                workspace_id: "w9".into(),
                root_pane_id: "w9:p1".into(),
            })
        }

        fn inspect_cleanup(
            &mut self,
            _: &Path,
            dispatch: &Dispatch,
            _: HostKind,
        ) -> Result<CleanupInspection, String> {
            self.inspected_bases.push(dispatch.base.clone());
            self.cleanup
                .clone()
                .ok_or_else(|| "cleanup inspection not configured".into())
        }

        fn remove_host_worktree(&mut self, _: &str) -> Result<(), String> {
            self.removed_herdr += 1;
            match self.herdr_remove_errors.is_empty() {
                true => Ok(()),
                false => Err(self.herdr_remove_errors.remove(0)),
            }
        }

        fn remove_git_worktree(&mut self, _: &Path, _: &Path) -> Result<(), String> {
            self.events.push("git-remove");
            self.removed_git += 1;
            match self.git_remove_errors.is_empty() {
                true => Ok(()),
                false => Err(self.git_remove_errors.remove(0)),
            }
        }

        fn platform(&self) -> HostPlatform {
            if self.windows {
                HostPlatform::Windows
            } else {
                HostPlatform::Unix
            }
        }

        fn launcher_path(&self, workspace_id: &str) -> Result<PathBuf, String> {
            let name = launcher_file_name(workspace_id, self.platform());
            if !self.windows {
                let state = self.state_dir.as_deref().unwrap_or("/home/some one/tsk");
                return Ok(PathBuf::from(format!("{state}/launchers/{name}")));
            }
            let state = self
                .state_dir
                .as_deref()
                .unwrap_or(r"C:\Users\Some One\tsk");
            Ok(PathBuf::from(format!(r"{state}\launchers\{name}")))
        }

        fn write_launcher(&mut self, workspace_id: &str, script: &str) -> Result<PathBuf, String> {
            self.launchers.push((workspace_id.into(), script.into()));
            self.launcher_path(workspace_id)
        }

        fn removal_state(&mut self, _: &Path, _: &Path) -> Result<RemovalState, String> {
            Ok(self.left_behind.unwrap_or(RemovalState::Intact))
        }

        fn mark_removal(&mut self, workspace_id: &str, started: bool) {
            self.marks.push((workspace_id.into(), started));
        }

        fn worktree_dirty(&mut self, _: &Path) -> Result<bool, String> {
            Ok(self.dirty || (self.closed > 0 && self.dirty_after_close))
        }

        fn interrupted_removal(
            &mut self,
            _: &Path,
            _: &Path,
            _: &str,
        ) -> Result<Option<RemovalState>, String> {
            Ok(self.interrupted)
        }

        fn remove_launcher(&mut self, workspace_id: &str) {
            self.removed_launchers.push(workspace_id.into());
        }

        fn long_paths_enabled(&mut self, _: &Path) -> Result<bool, String> {
            self.long_paths.ok_or_else(|| "git config failed".into())
        }

        fn wait_before_retry(&mut self) {
            self.retry_waits += 1;
        }

        fn close_workspace(&mut self, workspace_id: &str) -> Result<(), String> {
            if let Some(error) = self.close_error.clone() {
                return Err(error);
            }
            self.events.push("close");
            self.closed += 1;
            self.closed_ids.push(workspace_id.into());
            Ok(())
        }

        fn removal_blocker(&mut self, _: &Path, _: &Path) -> Result<Option<RemovalBlock>, String> {
            self.blocker_checks += 1;
            Ok(match self.blockers.is_empty() {
                true => None,
                false => self.blockers.remove(0),
            })
        }

        fn delete_branch(&mut self, _: &Path, _: &str) -> Result<(), String> {
            self.deleted_branches += 1;
            Ok(())
        }

        fn pull_request(&mut self, _: &Path, _: &str) -> PrLookup {
            self.pr_lookups += 1;
            self.pr.clone().unwrap_or(Err(PrLookupError::Missing))
        }

        fn branch_tip(&mut self, _: &Path, _: &str) -> Result<Option<String>, String> {
            Ok(self.tip.clone())
        }

        fn delete_branch_at_tip(
            &mut self,
            _: &Path,
            _: &str,
            tip: &str,
        ) -> Result<BranchDeletion, String> {
            self.deleted_at_tip.push(tip.into());
            Ok(self
                .branch_kept
                .map_or(BranchDeletion::Removed, BranchDeletion::Kept))
        }

        fn merge_pull_request(
            &mut self,
            _: &Path,
            branch: &str,
            method: MergeMethod,
            head: &str,
        ) -> Result<(), String> {
            self.merges.push((branch.into(), method, head.into()));
            if let Some(error) = self.merge_error.clone() {
                return Err(error);
            }
            if !self.merge_queues {
                if let Some(Ok(Some(pr))) = self.pr.as_mut() {
                    pr.state = pr::PrState::Merged;
                }
            }
            Ok(())
        }

        fn remote_branch_exists(&mut self, _: &Path, _: &str, _: &str) -> Result<bool, String> {
            self.remote_checks += 1;
            Ok(true)
        }

        fn pause(&mut self, _: Duration) {
            self.pauses += 1;
        }

        fn delete_branch_on_merge(&mut self, _: &Path) -> Option<bool> {
            self.delete_on_merge
        }

        fn root_pane(&mut self, id: &str) -> Result<String, crate::dispatch::RootPaneError> {
            self.roots += 1;
            if self.workspace_gone {
                return Err(RootPaneError::WorkspaceGone(format!("{id} not found")));
            }
            Ok("w9:p1".into())
        }

        fn run_in_pane(&mut self, pane: &str, command: &str) -> Result<(), String> {
            self.runs.push((pane.into(), command.into()));
            if let Some((dir, document)) = self.restore_on_run.take() {
                crate::store::TaskStore::new(dir)
                    .restore_document(&document, SystemTime::now())
                    .expect("restore");
            }
            if let Some(error) = self.fail_run.clone() {
                Err(error)
            } else {
                Ok(())
            }
        }

        fn pane_has_agent(&mut self, _: &str) -> Result<bool, String> {
            self.agent_checks += 1;
            self.pane_agent.ok_or_else(|| "herdr unreachable".into())
        }
    }

    pub(super) fn profiles() -> (PathBuf, AgentProfiles) {
        let path = std::env::temp_dir().join(format!(
            "tsk-dispatch-profiles-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("mkdir");
        fs::write(
            path.join("config.toml"),
            "[agent.implementer]\ncommand = [\"runner\", \"{worktree}\", \"{branch}\", \"{prompt}\"]\n",
        )
        .expect("agents");
        let loaded = AgentProfiles::load(&path).expect("profiles");
        (path, loaded)
    }

    fn task() -> (DomainState, Uuid) {
        let mut state = DomainState::new();
        let id = state
            .create_assigned(
                "Ship Dispatch!!!",
                Some("notes".into()),
                TaskScope::Project {
                    path: "/repos/app".into(),
                },
                ProvenanceOrigin::Manual,
                None,
                Some("implementer".into()),
            )
            .expect("task");
        state.assign_numbers_for_persistence();
        (state, id)
    }

    #[test]
    fn every_precondition_refuses_before_host_launch_and_without_mutation() {
        let (path, profiles) = profiles();
        let (base, id) = task();
        let cases = [
            ("no-assignee", DispatchError::NoAssignee),
            ("not-herdr", DispatchError::NoHost),
            ("desk", DispatchError::NeedsGitProject),
            ("not-git", DispatchError::NeedsGitProject),
            ("done", DispatchError::DoneTask),
            ("archived", DispatchError::ArchivedTask),
            ("archived-project", DispatchError::ArchivedTask),
            ("soft-deleted", DispatchError::SoftDeletedTask),
            (
                "unknown-profile",
                DispatchError::UnknownAgent("missing".into()),
            ),
        ];
        for (name, expected) in cases {
            let mut state = base.clone();
            let mut host = FakeHost {
                git: name != "not-git",
                ..FakeHost::default()
            };
            let host_kind = if name == "not-herdr" {
                HostKind::Standalone
            } else {
                HostKind::Herdr
            };
            match name {
                "no-assignee" => {
                    state.assign(id, None).expect("unassign");
                }
                "desk" => {
                    state
                        .edit_with_assignee_and_base(
                            id,
                            "Ship Dispatch!!!",
                            Some("notes".into()),
                            TaskScope::Global,
                            None,
                            Some("implementer".into()),
                            None,
                        )
                        .expect("move to desk");
                }
                "done" => state.set_status(id, HumanStatus::Done).expect("done"),
                "archived" => {
                    state.archive_task(id).expect("archive");
                }
                "archived-project" => {
                    state
                        .archive_project("/repos/app")
                        .expect("archive project");
                }
                "soft-deleted" => {
                    state.soft_delete(id).expect("delete");
                }
                "unknown-profile" => {
                    state
                        .assign(id, Some("missing".into()))
                        .expect("assign missing");
                }
                _ => {}
            }
            let before = state.clone();
            assert_eq!(
                run_with_host(&mut state, id, &profiles, false, host_kind, &mut host),
                Err(expected),
                "{name}"
            );
            assert_eq!(
                serde_json::to_value(&state).expect("state json"),
                serde_json::to_value(&before).expect("before json"),
                "{name} must not mutate"
            );
            assert_eq!(host.creates, 0, "{name} must not create");
            assert!(host.runs.is_empty(), "{name} must not launch");
        }
        fs::remove_dir_all(path).expect("cleanup");
    }

    /// A stale copy: another writer completed T2 after this one was read. What completing T1
    /// released is decided on the merged state under the save's lock, so T3 still starts.
    #[test]
    fn save_releasing_decides_against_the_merged_state() {
        let (dir, _) = profiles();
        let store = crate::store::TaskStore::new(&dir);
        let mut local = DomainState::new();
        let ids: Vec<Uuid> = ["first", "second", "third"]
            .iter()
            .map(|title| {
                local
                    .create(
                        title,
                        None,
                        TaskScope::Global,
                        ProvenanceOrigin::Manual,
                        None,
                    )
                    .expect("create")
            })
            .collect();
        store.reload_merge_save(&mut local).expect("save");
        let number = |state: &DomainState, id: Uuid| state.get(id).and_then(|task| task.number);
        let prerequisites = [ids[0], ids[1]].map(|id| number(&local, id).expect("number"));
        local.set_after(ids[2], &prerequisites).expect("after");
        store.reload_merge_save(&mut local).expect("save");
        local.set_status(ids[2], HumanStatus::Ready).expect("ready");
        store.reload_merge_save(&mut local).expect("save");
        let mut other = store.load().expect("load");
        other
            .set_status(ids[1], HumanStatus::Done)
            .expect("done elsewhere");
        store.reload_merge_save(&mut other).expect("save elsewhere");

        local.set_status(ids[0], HumanStatus::Done).expect("done");
        let released = save_releasing_with_host(
            &store,
            &mut local,
            "owner",
            HostKind::Standalone,
            None,
            &mut FakeHost::default(),
        )
        .expect("save");
        assert_eq!(
            released,
            vec![Released {
                number: number(&local, ids[2]).expect("number"),
                after: prerequisites[0],
                start: ReleasedStart::Started,
            }]
        );
        let disk = store.load().expect("load");
        assert_eq!(disk.get(ids[2]).expect("task").status, HumanStatus::Started);
        let _ = fs::remove_dir_all(dir);
    }

    /// A restore lands while the agent a board done released launches. The record save after it
    /// cannot write over the restored store: the launch is reported unrecorded with the next
    /// step, and the caller's copy reloads, so its next save lands.
    #[test]
    fn a_restore_while_a_released_agent_launches_keeps_the_restored_store() {
        let (dir, _) = profiles();
        let store = crate::store::TaskStore::new(&dir);
        let mut local = store.load().expect("the board's copy");
        let scope = TaskScope::Project {
            path: "/repos/app".into(),
        };
        let first = local
            .create("first", None, scope.clone(), ProvenanceOrigin::Manual, None)
            .expect("create");
        let second = local
            .create_assigned(
                "second",
                None,
                scope,
                ProvenanceOrigin::Manual,
                None,
                Some("implementer".into()),
            )
            .expect("create");
        store.reload_merge_save(&mut local).expect("save");
        let first_number = local.get(first).and_then(|task| task.number).expect("T1");
        local.set_after(second, &[first_number]).expect("after");
        store.reload_merge_save(&mut local).expect("save");
        local.set_status(second, HumanStatus::Ready).expect("ready");
        store.reload_merge_save(&mut local).expect("save");
        let backup = fs::read(dir.join("tsk.json")).expect("backup");

        local.set_status(first, HumanStatus::Done).expect("done");
        let mut host = FakeHost {
            git: true,
            restore_on_run: Some((dir.clone(), backup)),
            ..FakeHost::default()
        };
        let released = save_releasing_with_host(
            &store,
            &mut local,
            "owner",
            HostKind::Herdr,
            None,
            &mut host,
        )
        .expect("the done saved before the restore");
        assert_eq!(host.runs.len(), 1, "the agent launched before the restore");
        let warnings = released_warnings(&released);
        assert_eq!(warnings.len(), 1, "{released:?}");
        assert!(
            warnings[0].ends_with(
                "the store was restored from a backup while this command ran; its changes are \
                 not in the restored store; check or stop it before running again"
            ),
            "{warnings:?}"
        );
        let disk = store.load().expect("load");
        assert_eq!(disk.get(first).expect("T1").status, HumanStatus::Open);
        assert_eq!(disk.get(second).expect("T2").status, HumanStatus::Ready);
        assert!(disk.get(second).expect("T2").dispatch.is_none());

        assert_eq!(
            local.get(first).expect("T1").status,
            HumanStatus::Open,
            "reloaded"
        );
        local
            .edit(first, "first, edited", None, TaskScope::Global, None)
            .expect("edit");
        store
            .reload_merge_save(&mut local)
            .expect("the reloaded copy saves");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn git_worktree_listing_survives_prunable_entries_whose_directories_are_gone() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("tsk-dispatch-prunable-{nanos}-{seq}"));
        let repo = root.join("repo");
        fs::create_dir_all(&repo).expect("repo dir");
        struct Guard(PathBuf);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _guard = Guard(root.clone());

        let git = |args: &[&str]| {
            Command::new("git")
                .args(["-C"])
                .arg(&repo)
                .args(args)
                .output()
                .expect("run git")
        };
        assert!(git(&["init", "-q"]).status.success());
        fs::write(repo.join("README"), "init\n").expect("write readme");
        assert!(git(&["add", "."]).status.success());
        assert!(git(&[
            "-c",
            "user.email=tsk@example.com",
            "-c",
            "user.name=tsk",
            "commit",
            "-qm",
            "init",
        ])
        .status
        .success());
        let stale = root.join("stale").join("wt");
        assert!(
            git(&["worktree", "add", "--detach", stale.to_str().expect("utf8")])
                .status
                .success()
        );
        // Delete the worktree's whole parent tree without pruning it: git keeps listing
        // the entry as prunable with no resolvable path or parent, and that must not fail
        // the listing for every other worktree.
        fs::remove_dir_all(root.join("stale")).expect("remove stale tree");

        let listed = git_worktree_paths(&repo).expect("worktree paths");
        let canonical_repo = repo.canonicalize().expect("canonical repo");
        assert!(
            listed.contains(&canonical_repo),
            "listing must keep resolvable worktrees: {listed:?}"
        );
    }

    #[test]
    fn successful_herdr_command_may_have_empty_stdout() {
        let output = Output {
            status: exit_code(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
        assert_eq!(herdr_json(output).expect("empty success"), Value::Null);
    }

    #[test]
    fn herdr_error_envelope_surfaces_its_message() {
        let output = Output {
            status: exit_code(1),
            stdout: Vec::new(),
            stderr: br#"{"error":{"code":"linked_worktree_source","message":"New and open worktree actions start from the repo parent workspace."},"id":"cli:worktree:create"}"#.to_vec(),
        };
        assert_eq!(
            herdr_json(output).unwrap_err(),
            "herdr: New and open worktree actions start from the repo parent workspace."
        );
    }

    #[test]
    fn herdr_error_envelope_without_message_falls_back_to_code() {
        let output = Output {
            status: exit_code(1),
            stdout: Vec::new(),
            stderr: br#"{"error":{"code":"workspace_gone"},"id":"cli:worktree:remove"}"#.to_vec(),
        };
        assert_eq!(herdr_json(output).unwrap_err(), "herdr: workspace_gone");
    }

    #[test]
    fn plain_text_herdr_failure_stays_verbatim() {
        let output = Output {
            status: exit_code(1),
            stdout: Vec::new(),
            stderr: b"herdr: socket not found\n".to_vec(),
        };
        assert_eq!(herdr_json(output).unwrap_err(), "herdr: socket not found");
    }

    #[test]
    fn herdr_failure_without_detail_reports_exit_status() {
        let output = Output {
            status: exit_code(1),
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
        assert_eq!(
            herdr_json(output).unwrap_err(),
            format!("herdr exited with {}", exit_code(1))
        );
        assert!(herdr_json(Output {
            status: exit_code(1),
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
        .unwrap_err()
        .ends_with(": 1"));
    }

    #[test]
    fn platform_gate_passes_where_the_launch_can_run() {
        assert_eq!(ensure_platform_supported(), Ok(()));
        assert_eq!(
            DispatchError::UnsupportedPlatform(UNSUPPORTED_PLATFORM.into()).to_string(),
            "dispatch on Windows needs Windows PowerShell"
        );
    }

    fn windows_host() -> FakeHost {
        FakeHost {
            git: true,
            windows: true,
            long_paths: Some(true),
            ..FakeHost::default()
        }
    }

    /// Decode every `TskText '…'` value of a launcher, in order.
    fn launcher_values(script: &str) -> Vec<String> {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        script
            .split("(TskText '")
            .skip(1)
            .map(|rest| {
                let encoded = &rest[..rest.find('\'').expect("closing quote")];
                String::from_utf8(STANDARD.decode(encoded).expect("base64")).expect("utf-8")
            })
            .collect()
    }

    #[test]
    fn windows_dispatch_runs_a_state_dir_launcher_carrying_the_argv() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let mut host = windows_host();
        let result = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect("dispatch");

        assert_eq!(host.launchers.len(), 1, "one launcher per launch");
        let (workspace, script) = &host.launchers[0];
        assert_eq!(workspace, "w9");
        assert!(
            script.is_ascii(),
            "task text is embedded encoded, never as PowerShell"
        );
        let mut expected = vec![
            crate::domain::AGENT_ENV.to_string(),
            result.assignee.clone(),
        ];
        expected.extend(result.record.argv.iter().cloned());
        assert_eq!(
            launcher_values(script),
            expected,
            "the launcher sets TSK_AGENT before it starts the argv"
        );
        assert_eq!(
            host.runs,
            vec![(
                "w9:p1".to_string(),
                "C:/Windows/System32/WindowsPowerShell/v1.0/powershell.exe -NoProfile \
                 -ExecutionPolicy Bypass -File \"C:/Users/Some One/tsk/launchers/dispatch-w9.ps1\""
                    .to_string()
            )]
        );
        assert_eq!(result.warning, None, "long paths on: nothing to say");
        assert!(host.removed_launchers.is_empty());
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn a_failed_windows_launch_deletes_its_launcher_and_records_nothing() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let before = state.clone();
        let mut host = FakeHost {
            fail_run: Some("pane gone".into()),
            ..windows_host()
        };
        let error = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect_err("launch fails");
        assert_eq!(error, DispatchError::Host("pane gone".into()));
        assert_eq!(host.removed_launchers, vec!["w9".to_string()]);
        assert_eq!(
            serde_json::to_value(&state).expect("state"),
            serde_json::to_value(&before).expect("before")
        );
        fs::remove_dir_all(path).expect("cleanup");
    }

    /// Nothing records a launch that fails after the worktree exists, so no `tsk clean` could
    /// ever remove it: the launch takes back what it created, and only that.
    #[test]
    fn a_failed_launch_takes_back_only_what_it_created() {
        let (path, profiles) = profiles();
        let failing = |host: FakeHost| FakeHost {
            fail_run: Some("pane gone".into()),
            base_commit: Some("c0ffee".into()),
            ..host
        };
        let unix = || FakeHost {
            git: true,
            ..FakeHost::default()
        };

        // A first dispatch: its worktree and workspace, and the branch it made at the base.
        let (mut state, id) = task();
        let before = state.clone();
        let mut host = failing(unix());
        let error = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect_err("launch fails");
        assert_eq!(error, DispatchError::Host("pane gone".into()));
        assert_eq!(host.removed_herdr, 1);
        assert_eq!(host.deleted_at_tip, vec!["c0ffee".to_string()]);
        assert_eq!(
            serde_json::to_value(&state).expect("state"),
            serde_json::to_value(&before).expect("before")
        );

        // Windows closes the workspace before git removes the checkout.
        let (mut state, id) = task();
        let mut host = failing(windows_host());
        let error = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect_err("launch fails");
        assert_eq!(error, DispatchError::Host("pane gone".into()));
        assert_eq!(host.closed_ids, vec!["w9".to_string()]);
        assert_eq!((host.removed_herdr, host.removed_git), (0, 1));
        assert_eq!(host.deleted_at_tip, vec!["c0ffee".to_string()]);
        assert_eq!(
            host.marks,
            vec![("w9".to_string(), true), ("w9".to_string(), false)]
        );

        // Relaunches keep everything their record names.
        let dispatched = || {
            let (mut state, id) = task();
            run_with_host(
                &mut state,
                id,
                &profiles,
                false,
                HostKind::Herdr,
                &mut unix(),
            )
            .expect("dispatch");
            (state, id)
        };
        // Into the recorded workspace's pane: nothing was created.
        let (mut state, id) = dispatched();
        let mut host = failing(unix());
        run_with_host(&mut state, id, &profiles, true, HostKind::Herdr, &mut host)
            .expect_err("fails");
        assert_eq!((host.removed_herdr, host.closed), (0, 0));
        // A workspace reopened on the recorded worktree: only it closes.
        let (mut state, id) = dispatched();
        let mut host = FakeHost {
            workspace_gone: true,
            ..failing(unix())
        };
        run_with_host(&mut state, id, &profiles, true, HostKind::Herdr, &mut host)
            .expect_err("fails");
        assert_eq!(host.closed_ids, vec!["w10".to_string()]);
        assert_eq!(host.removed_herdr, 0);
        // A cleaned dispatch's worktree recreated: it goes, the recorded branch stays.
        let (mut state, id) = dispatched();
        let mut clean = FakeHost {
            cleanup: Some(CleanupInspection {
                base_available: true,
                target_matches: true,
                ..CleanupInspection::default()
            }),
            ..FakeHost::default()
        };
        clean_with_host(&mut state, id, HostKind::Herdr, &mut clean).expect("clean");
        let mut host = failing(unix());
        run_with_host(&mut state, id, &profiles, true, HostKind::Herdr, &mut host)
            .expect_err("fails");
        assert_eq!(host.removed_herdr, 1);
        assert!(host.deleted_at_tip.is_empty());
        fs::remove_dir_all(path).expect("cleanup");
    }

    /// A worktree the launch cannot remove stays with its work and its branch, but its workspace
    /// still closes, which stops the agent; the error names what stayed after why it failed.
    #[test]
    fn a_failed_launch_keeps_a_worktree_it_cannot_remove_but_closes_its_workspace() {
        let (path, profiles) = profiles();
        let launch = |host: FakeHost| {
            let (mut state, id) = task();
            let mut host = FakeHost {
                fail_run: Some("pane gone".into()),
                base_commit: Some("c0ffee".into()),
                ..host
            };
            let error = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
                .expect_err("launch fails");
            (error.to_string(), host)
        };
        let unix = || FakeHost {
            git: true,
            ..FakeHost::default()
        };

        // Uncommitted work: never removed.
        let (error, host) = launch(FakeHost {
            dirty: true,
            ..unix()
        });
        assert_eq!(
            error,
            "pane gone; left behind: worktree /tmp/worktree (worktree has uncommitted changes); \
             workspace w9 closed"
        );
        assert_eq!(host.removed_herdr, 0);
        assert_eq!(host.closed_ids, vec!["w9".to_string()]);
        assert!(host.deleted_at_tip.is_empty());

        // Herdr refuses the removal.
        let (error, host) = launch(FakeHost {
            herdr_remove_errors: vec!["herdr is busy".into()],
            ..unix()
        });
        assert_eq!(
            error,
            "pane gone; left behind: worktree /tmp/worktree (herdr is busy); workspace w9 closed"
        );
        assert_eq!(host.closed_ids, vec!["w9".to_string()]);
        assert!(host.deleted_at_tip.is_empty());

        // And the close too: the workspace stays open.
        let (error, host) = launch(FakeHost {
            herdr_remove_errors: vec!["herdr is busy".into()],
            close_error: Some("herdr is gone".into()),
            ..unix()
        });
        assert_eq!(
            error,
            "pane gone; left behind: worktree /tmp/worktree and workspace w9 \
             (herdr is busy; herdr is gone)"
        );
        assert!(host.closed_ids.is_empty());

        // Windows closes first; a refused close removes nothing.
        let (error, host) = launch(FakeHost {
            close_error: Some("herdr is gone".into()),
            ..windows_host()
        });
        assert_eq!(
            error,
            "pane gone; left behind: worktree /tmp/worktree and workspace w9 (herdr is gone)"
        );
        assert_eq!(host.removed_git, 0);

        // A branch that moved off its start stays; the checkout is already gone.
        let (error, host) = launch(FakeHost {
            branch_kept: Some(BranchRetentionReason::Advanced),
            ..unix()
        });
        assert_eq!(
            error,
            "pane gone; left behind: branch tsk/t1-ship-dispatch (branch changed)"
        );
        assert_eq!(host.removed_herdr, 1);
        fs::remove_dir_all(path).expect("cleanup");
    }

    /// A launch whose record does not land is taken back; its error ends `launch undone`, or
    /// says what stayed, and `the agent may still run` only while its workspace is open.
    #[test]
    fn an_unrecorded_launch_says_whether_its_agent_may_still_run() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let mut first = FakeHost {
            git: true,
            base_commit: Some("c0ffee".into()),
            ..FakeHost::default()
        };
        let launched = run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut first,
        )
        .expect("dispatch");
        let unrecorded_with = |host: FakeHost, result: &DispatchResult| {
            let mut host = host;
            let error = unrecorded(
                &mut host,
                &result.record,
                &result.undo,
                DispatchError::Store("disk full".into()),
            );
            assert_eq!(error.code(), "store-error");
            (error.to_string(), host)
        };

        let (error, host) = unrecorded_with(FakeHost::default(), &launched);
        assert_eq!(error, "disk full; launch undone");
        assert_eq!(host.removed_herdr, 1);
        let (error, host) = unrecorded_with(
            FakeHost {
                dirty: true,
                ..FakeHost::default()
            },
            &launched,
        );
        assert_eq!(
            error,
            "disk full; left behind: worktree /tmp/worktree (worktree has uncommitted changes); \
             workspace w9 closed"
        );
        assert_eq!(host.closed_ids, vec!["w9".to_string()]);
        let (error, _) = unrecorded_with(
            FakeHost {
                dirty: true,
                close_error: Some("herdr is gone".into()),
                ..FakeHost::default()
            },
            &launched,
        );
        assert!(
            error.ends_with(
                "(worktree has uncommitted changes; herdr is gone); the agent may still run"
            ),
            "{error}"
        );
        let (error, _) = unrecorded_with(
            FakeHost {
                branch_kept: Some(BranchRetentionReason::Advanced),
                ..FakeHost::default()
            },
            &launched,
        );
        assert_eq!(
            error,
            "disk full; left behind: branch tsk/t1-ship-dispatch (branch changed)"
        );

        // A relaunch typed into the recorded workspace's pane has nothing to take back.
        let mut again = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        let relaunched =
            run_with_host(&mut state, id, &profiles, true, HostKind::Herdr, &mut again)
                .expect("relaunch");
        let (error, host) = unrecorded_with(FakeHost::default(), &relaunched);
        assert_eq!(error, "disk full; the agent may still run");
        assert_eq!((host.removed_herdr, host.closed), (0, 0));
        fs::remove_dir_all(path).expect("cleanup");
    }

    /// The launcher refuses a program that finds only batch files once the pane runs it, after
    /// the dispatch is recorded; dispatch refuses first, in the same words, creating nothing.
    #[test]
    fn a_windows_program_that_finds_only_a_batch_file_refuses_before_anything_is_created() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let before = state.clone();
        let mut host = FakeHost {
            batch_only: Some(PathBuf::from(r"C:\tools\runner.cmd")),
            ..windows_host()
        };
        let error = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect_err("refused");
        assert_eq!(error.code(), "agent-config");
        assert_eq!(
            error.to_string(),
            crate::agents::batch_only_refusal("runner", Path::new(r"C:\tools\runner.cmd"))
        );
        assert_eq!(host.creates, 0);
        assert!(host.runs.is_empty() && host.launchers.is_empty());
        assert_eq!(
            serde_json::to_value(&state).expect("state"),
            serde_json::to_value(&before).expect("before")
        );
        // Only Windows asks.
        let mut host = FakeHost {
            git: true,
            batch_only: Some(PathBuf::from("/tools/runner.cmd")),
            ..FakeHost::default()
        };
        run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect("dispatch");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn windows_dispatch_says_once_when_long_paths_are_off() {
        let (path, profiles) = profiles();
        for (long_paths, expected) in [
            (Some(false), Some(LONG_PATHS_OFF)),
            (Some(true), None),
            // An unanswered check stays quiet.
            (None, None),
        ] {
            let (mut state, id) = task();
            let mut host = FakeHost {
                long_paths,
                ..windows_host()
            };
            let result =
                run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
                    .expect("dispatch");
            assert_eq!(result.warning.as_deref(), expected, "{long_paths:?}");
        }
        // Unix never asks: a host whose answer would be "off" stays silent there.
        let (mut state, id) = task();
        let mut host = FakeHost {
            git: true,
            long_paths: Some(false),
            ..FakeHost::default()
        };
        let result = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect("dispatch");
        assert_eq!(result.warning, None);
        fs::remove_dir_all(path).expect("cleanup");
    }

    /// The pane types one fixed line; task text and `env` values reach the agent only through
    /// the launcher file, and never the stored record (tsk.json, `tsk list --json`, backups).
    fn layered_profiles() -> AgentProfiles {
        let path = std::env::temp_dir().join(format!(
            "tsk-dispatch-layered-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("mkdir");
        fs::write(
            path.join("config.toml"),
            "[project.\"/repos/app/\"]\nreview_on = \"coordinator\"\n\
             prompt_append = \"Project rule for T{number}.\"\n\
             [agent.implementer]\ncommand = [\"runner\"]\nprompt_append = \"Profile rule.\"\n",
        )
        .expect("config");
        let profiles = AgentProfiles::load(&path).expect("profiles");
        fs::remove_dir_all(path).expect("cleanup");
        profiles
    }

    #[test]
    fn a_dispatch_sends_the_projects_review_on_and_both_prompt_appends() {
        let profiles = layered_profiles();
        let (mut state, id) = task();
        let mut host = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        let result = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect("dispatch");
        let prompt = result.record.argv.last().expect("prompt");
        assert!(
            prompt.contains(&format!(
                "`tsk status {} review --on coordinator --done",
                result.number
            )),
            "{prompt}"
        );
        assert!(
            prompt.ends_with(&format!(
                "the person who reviews it does.\n\nProject rule for T{}.\n\nProfile rule.",
                result.number
            )),
            "{prompt}"
        );
    }

    #[test]
    fn a_prompt_preview_renders_like_a_dispatch_and_changes_nothing() {
        let profiles = layered_profiles();
        let (mut state, id) = task();
        state.set_base(id, Some("release".into())).expect("base");
        let before = serde_json::to_string(&state).expect("state");
        // A leftover branch of the first name moves the preview on, as a dispatch would.
        let mut host = FakeHost {
            git: true,
            taken: vec!["tsk/t1-ship-dispatch".into()],
            ..FakeHost::default()
        };
        let preview = preview_prompt(&state, id, &profiles, None, &mut host).expect("preview");
        assert_eq!(serde_json::to_string(&state).expect("state"), before);
        assert!(preview.predicted && !preview.desk);
        assert_eq!(preview.env_names, [crate::domain::AGENT_ENV]);
        let prompt = preview.argv.last().expect("prompt");
        assert!(
            prompt.contains(
                "tsk-t1-ship-dispatch-2 on branch tsk/t1-ship-dispatch-2, based on release."
            ),
            "{prompt}"
        );
        assert!(prompt.contains("review --on coordinator"), "{prompt}");
        assert!(
            prompt.ends_with("Project rule for T1.\n\nProfile rule."),
            "{prompt}"
        );

        // A desk task has no project settings: the default, the profile's own text, and you.
        let desk = state
            .create_assigned(
                "Desk work",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
                Some("implementer".into()),
            )
            .expect("desk task");
        state.assign_numbers_for_persistence();
        let preview =
            preview_prompt(&state, desk, &profiles, Some("main"), &mut host).expect("preview");
        assert!(preview.desk && !preview.predicted);
        let prompt = preview.argv.last().expect("prompt");
        assert!(
            prompt.contains("in worktree {worktree} on branch {branch}, based on {base}."),
            "{prompt}"
        );
        assert!(prompt.contains("review --on you"), "{prompt}");
        assert!(!prompt.contains("Project rule"), "{prompt}");
        assert!(prompt.ends_with("\n\nProfile rule."), "{prompt}");

        state.assign(desk, None).expect("unassign");
        assert_eq!(
            preview_prompt(&state, desk, &profiles, None, &mut host).map(|_| ()),
            Err(DispatchError::NoAssignee)
        );
    }

    #[test]
    fn a_prompt_preview_of_a_dispatched_task_reads_its_record() {
        let profiles = layered_profiles();
        let (mut state, id) = task();
        let mut host = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect("dispatch");
        // A record the next dispatch would never pick: a renamed worktree and branch, and a
        // remote base that shortens with its recorded remote.
        let mut record = state
            .get(id)
            .and_then(|task| task.dispatch.clone())
            .expect("record");
        record.worktree = "/work/kept-T1".into();
        record.branch = "tsk/t1-kept".into();
        record.base = Some("upstream/release".into());
        record.base_remote = Some("upstream".into());
        state.record_dispatch(id, record).expect("record");
        let before = serde_json::to_string(&state).expect("state");

        let mut fresh = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        let preview =
            preview_prompt(&state, id, &profiles, Some("main"), &mut fresh).expect("preview");
        assert_eq!(serde_json::to_string(&state).expect("state"), before);
        assert!(!preview.predicted && !preview.desk);
        let prompt = preview.argv.last().expect("prompt");
        assert!(
            prompt.contains("in worktree /work/kept-T1 on branch tsk/t1-kept, based on release."),
            "{prompt}"
        );
    }

    #[test]
    fn unix_dispatch_types_a_fixed_line_and_keeps_task_text_and_env_values_off_it() {
        let path = std::env::temp_dir().join(format!(
            "tsk-dispatch-env-profiles-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("mkdir");
        fs::write(
            path.join("config.toml"),
            "[agent.implementer]\ncommand = [\"runner\", \"{title}\"]\n\
             [agent.implementer.env]\nAPI_TOKEN = \"sk-secret-value\"\n",
        )
        .expect("agents");
        let profiles = AgentProfiles::load(&path).expect("profiles");
        let (mut state, id) = task();
        let mut host = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        let result = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect("dispatch");

        assert_eq!(
            host.runs,
            vec![(
                "w9:p1".to_string(),
                "/bin/sh \"/home/some one/tsk/launchers/dispatch-w9.sh\"".to_string()
            )]
        );
        assert_eq!(host.launchers.len(), 1, "one launcher per launch");
        let (workspace, script) = &host.launchers[0];
        assert_eq!(workspace, "w9");
        assert!(
            script.contains("\nexport 'API_TOKEN'='sk-secret-value'\n"),
            "{script}"
        );
        assert!(
            script.contains(&format!("\nexport 'TSK_AGENT'='{}'\n", result.assignee)),
            "the agent's tsk calls know who they are: {script}"
        );
        assert!(script.contains("'Ship Dispatch!!!'"), "{script}");

        assert!(!result.record.argv.concat().contains("sk-secret-value"));
        let saved = serde_json::to_string(&state).expect("state");
        assert!(saved.contains("Ship Dispatch!!!"), "the record is saved");
        assert!(!saved.contains("sk-secret-value"), "{saved}");
        assert!(!saved.contains("API_TOKEN"), "{saved}");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn a_unix_dispatch_refuses_an_env_key_sh_cannot_export_before_anything_exists() {
        let path = std::env::temp_dir().join(format!(
            "tsk-dispatch-bad-env-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("mkdir");
        fs::write(
            path.join("config.toml"),
            "[agent.implementer]\ncommand = [\"runner\"]\n\
             [agent.implementer.env]\n\"BAD-KEY\" = \"v\"\n",
        )
        .expect("agents");
        let profiles = AgentProfiles::load(&path).expect("profiles");
        let (mut state, id) = task();
        let before = serde_json::to_value(&state).expect("before");
        let mut host = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        let error = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect_err("refused");
        assert_eq!(error.code(), "agent-config");
        assert!(
            error
                .to_string()
                .contains("env key \"BAD-KEY\" is not a variable name"),
            "{error}"
        );
        assert_eq!((host.creates, host.runs.len()), (0, 0));
        assert!(host.launchers.is_empty());
        assert_eq!(serde_json::to_value(&state).expect("after"), before);
        // Windows names variables its own way: the same key launches there.
        let mut host = windows_host();
        run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect("dispatch");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn unix_cleanup_removes_the_launcher_a_failed_login_left_behind() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut FakeHost {
                git: true,
                ..FakeHost::default()
            },
        )
        .expect("dispatch");
        let mut host = FakeHost {
            cleanup: Some(clean_inspection()),
            ..FakeHost::default()
        };
        clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect("cleaned");
        assert_eq!(host.removed_launchers, ["w9"]);
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn a_unix_launch_the_pane_never_ran_removes_its_launcher() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let mut host = FakeHost {
            git: true,
            fail_run: Some("pane gone".into()),
            ..FakeHost::default()
        };
        run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect_err("refused");
        assert_eq!(host.removed_launchers, ["w9"]);
        fs::remove_dir_all(path).expect("cleanup");
    }

    fn clean_inspection() -> CleanupInspection {
        CleanupInspection {
            unreachable_remote: None,
            warning: None,
            base_available: true,
            worktree_exists: true,
            dirty: false,
            dirty_files: Vec::new(),
            checked_out_elsewhere: false,
            branch_merged: true,
            workspace_exists: true,
            target_matches: true,
        }
    }

    /// Git for Windows' text when another process holds a file it deletes (seen live).
    const IN_USE: &str =
        "error: failed to delete 'C:/Users/DevBoxWin/.herdr/worktrees/app/tsk-t1-x': \
        Invalid argument";

    #[test]
    fn windows_cleanup_closes_the_workspace_and_keeps_everything_while_files_stay_in_use() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut windows_host(),
        )
        .expect("dispatch");
        let before = state.clone();

        let mut host = FakeHost {
            cleanup: Some(clean_inspection()),
            blockers: vec![
                Some(RemovalBlock::FilesInUse),
                Some(RemovalBlock::FilesInUse),
            ],
            ..windows_host()
        };
        let error = clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect_err("kept");
        assert_eq!(error, CleanupError::FilesInUse);
        assert_eq!(error.code(), "files-in-use");
        assert_eq!(
            error.to_string(),
            "kept: files in use (close what is running in the worktree and retry)"
        );
        assert_eq!(host.closed, 1, "closing the workspace ends its agent first");
        assert_eq!(
            (host.blocker_checks, host.retry_waits),
            (2, 1),
            "one brief retry"
        );
        assert_eq!(
            (host.removed_herdr, host.removed_git, host.deleted_branches),
            (0, 0, 0),
            "nothing is deleted while files are in use"
        );
        assert!(host.removed_launchers.is_empty());
        assert_eq!(
            serde_json::to_value(&state).expect("state"),
            serde_json::to_value(&before).expect("before"),
            "the record stays live, never marked cleaned"
        );

        // Once whatever held the files exits, the same cleanup completes; the workspace is
        // already closed.
        let mut host = FakeHost {
            cleanup: Some(CleanupInspection {
                workspace_exists: false,
                ..clean_inspection()
            }),
            ..windows_host()
        };
        let result = clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect("cleaned");
        assert_eq!(result.worktree, WorktreeCleanup::Removed);
        assert_eq!(
            result.workspace,
            WorkspaceCleanup::Missing,
            "the refused attempt closed it; the retry must not report it kept"
        );
        assert_eq!(
            (host.closed, host.removed_git, host.removed_herdr),
            (0, 1, 0)
        );
        assert_eq!(host.removed_launchers, vec!["w9".to_string()]);
        assert!(state
            .get(id)
            .and_then(|task| task.dispatch.as_ref())
            .is_some_and(|dispatch| dispatch.cleaned));
        fs::remove_dir_all(path).expect("cleanup");
    }

    /// A worktree that is already gone (deleted by hand, or after a refused cleanup) still
    /// closes the workspace it ran in when that is open, and only that one, by its recorded
    /// id: closed earlier reads as missing, and outside Herdr nothing is touched.
    #[test]
    fn a_missing_worktree_closes_its_workspace_when_still_open() {
        let (path, profiles) = profiles();
        for windows in [true, false] {
            for (host_kind, open, expected, closed) in [
                (HostKind::Herdr, false, WorkspaceCleanup::Missing, 0),
                (HostKind::Herdr, true, WorkspaceCleanup::Removed, 1),
                (HostKind::Standalone, false, WorkspaceCleanup::Kept, 0),
                (HostKind::Standalone, true, WorkspaceCleanup::Kept, 0),
            ] {
                let (mut state, id) = task();
                run_with_host(
                    &mut state,
                    id,
                    &profiles,
                    false,
                    HostKind::Herdr,
                    &mut windows_host(),
                )
                .expect("dispatch");
                let mut host = FakeHost {
                    cleanup: Some(CleanupInspection {
                        worktree_exists: false,
                        workspace_exists: open,
                        ..clean_inspection()
                    }),
                    windows,
                    ..windows_host()
                };
                let result =
                    clean_with_host(&mut state, id, host_kind, &mut host).expect("converged");
                let case = format!("windows {windows}, host_kind {host_kind:?}, open {open}");
                assert_eq!(result.worktree, WorktreeCleanup::Missing, "{case}");
                assert_eq!(result.workspace, expected, "{case}");
                assert_eq!(result.branch, BranchCleanup::Kept, "{case}");
                assert_eq!(
                    result.branch_reason,
                    Some(BranchRetentionReason::MissingWorktree),
                    "{case}"
                );
                assert_eq!(host.closed_ids, vec!["w9".to_string(); closed], "{case}");
                assert_eq!(
                    (host.removed_herdr, host.removed_git, host.deleted_branches),
                    (0, 0, 0),
                    "{case}: nothing but the workspace is touched"
                );
                assert_eq!(result.outcome(), crate::domain::CleanupOutcome::Missing);
            }
        }
        fs::remove_dir_all(path).expect("cleanup");
    }

    /// A workspace Herdr refuses to close stays open and the cleanup says why, but still
    /// converges: the worktree is gone either way.
    #[test]
    fn a_missing_worktree_whose_workspace_will_not_close_still_converges() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut windows_host(),
        )
        .expect("dispatch");
        let mut host = FakeHost {
            cleanup: Some(CleanupInspection {
                worktree_exists: false,
                warning: Some("could not fetch origin".into()),
                ..clean_inspection()
            }),
            close_error: Some("herdr is not running".into()),
            ..windows_host()
        };
        let result =
            clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect("converged");
        assert_eq!(result.worktree, WorktreeCleanup::Missing);
        assert_eq!(result.workspace, WorkspaceCleanup::Kept);
        assert_eq!(result.warning.as_deref(), Some("could not fetch origin"));
        assert_eq!(
            result.workspace_warning.as_deref(),
            Some("could not close workspace w9: herdr is not running")
        );
        // The CLI warns about both on one line.
        let human = crate::cli::presenter::cleaned(result.clone(), false);
        assert!(
            human.stdout.starts_with(
                "warning: could not fetch origin; could not close workspace w9: herdr is not \
                 running\n"
            ),
            "{}",
            human.stdout
        );
        assert!(state
            .get(id)
            .and_then(|task| task.dispatch.as_ref())
            .is_some_and(|dispatch| dispatch.cleaned));
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn windows_cleanup_removes_once_the_closed_agent_has_exited() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut windows_host(),
        )
        .expect("dispatch");
        let mut host = FakeHost {
            cleanup: Some(clean_inspection()),
            blockers: vec![Some(RemovalBlock::FilesInUse), None],
            ..windows_host()
        };
        let result = clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect("cleaned");
        assert_eq!(result.worktree, WorktreeCleanup::Removed);
        assert_eq!(result.branch, BranchCleanup::Removed);
        assert_eq!(result.workspace, WorkspaceCleanup::Removed);
        assert_eq!(
            (
                host.closed,
                host.retry_waits,
                host.removed_git,
                host.removed_herdr
            ),
            (1, 1, 1, 0)
        );
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn windows_cleanup_names_long_paths_and_a_removal_that_lost_a_race() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut windows_host(),
        )
        .expect("dispatch");
        let before = serde_json::to_value(&state).expect("before");

        let mut host = FakeHost {
            cleanup: Some(clean_inspection()),
            blockers: vec![Some(RemovalBlock::PathTooLong)],
            ..windows_host()
        };
        let error = clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect_err("kept");
        assert_eq!(error, CleanupError::PathTooLong);
        assert_eq!(error.code(), "path-too-long");
        assert_eq!(
            error.to_string(),
            "kept: path too long (run git config --global core.longpaths true and retry)"
        );
        assert_eq!(
            host.retry_waits, 0,
            "a long path does not go away by waiting"
        );
        assert_eq!(host.removed_git, 0);

        // A file opened between the check and git's removal still reads as files in use.
        let mut host = FakeHost {
            cleanup: Some(clean_inspection()),
            git_remove_errors: vec![IN_USE.into()],
            ..windows_host()
        };
        let error = clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect_err("kept");
        assert_eq!(error, CleanupError::FilesInUse);
        assert_eq!(serde_json::to_value(&state).expect("state"), before);

        // Elsewhere Herdr removes the checkout itself and its failures pass through verbatim.
        let mut host = FakeHost {
            git: true,
            cleanup: Some(clean_inspection()),
            herdr_remove_errors: vec![IN_USE.into()],
            ..FakeHost::default()
        };
        let error =
            clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect_err("failed");
        assert_eq!(error, CleanupError::Host(IN_USE.into()));
        assert_eq!((host.closed, host.blocker_checks), (0, 0));
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn an_interrupted_removal_check_is_moved_back_before_cleanup_reads_the_worktree() {
        let root = std::env::temp_dir().join(format!(
            "tsk-removal-aside-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let worktree = root.join("tsk-t1-x");
        fs::create_dir_all(checked_aside(&worktree)).expect("aside");
        fs::write(checked_aside(&worktree).join("work.txt"), "x").expect("work");
        restore_checked_aside(&worktree).expect("restored");
        assert!(
            worktree.join("work.txt").exists(),
            "the agent's work is back in place"
        );
        assert!(!checked_aside(&worktree).exists());
        // With the worktree in place, a leftover aside directory is never moved over it.
        fs::create_dir_all(checked_aside(&worktree)).expect("aside again");
        restore_checked_aside(&worktree).expect("nothing to do");
        assert!(worktree.join("work.txt").exists() && checked_aside(&worktree).exists());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn a_failed_windows_removal_reports_what_git_left_behind() {
        let (path, profiles) = profiles();
        let partly = |registered| {
            let (mut state, id) = task();
            run_with_host(
                &mut state,
                id,
                &profiles,
                false,
                HostKind::Herdr,
                &mut windows_host(),
            )
            .expect("dispatch");
            let before = serde_json::to_value(&state).expect("before");
            let mut host = FakeHost {
                cleanup: Some(clean_inspection()),
                git_remove_errors: vec![IN_USE.into()],
                left_behind: Some(RemovalState::Partial { registered }),
                ..windows_host()
            };
            let error =
                clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect_err("partly");
            assert_eq!(error.code(), "partly-removed");
            assert_eq!(
                serde_json::to_value(&state).expect("after"),
                before,
                "record live"
            );
            assert_eq!(host.deleted_branches, 0, "the branch keeps every commit");
            error.to_string()
        };
        // Git unregisters before it fails: never "kept … retry", which would now be refused
        // as a mismatch forever. The advice deletes nothing the user has not looked at.
        let unregistered = partly(false);
        assert!(
            unregistered.starts_with("partly removed: git unregistered the worktree")
                && unregistered.contains("every commit is on tsk/t")
                && unregistered.contains("Check what is left; once nothing in it is needed")
                && unregistered.ends_with("delete the folder and clean again"),
            "{unregistered}"
        );
        assert!(!unregistered.contains("kept") && !unregistered.contains("--force"));
        // Force is offered only beside a restore, with what it also deletes.
        let registered = partly(true);
        assert!(
            registered.contains("git -C \"/tmp/worktree\" restore . and clean again")
                && registered.contains(
                    "git worktree remove --force \"/tmp/worktree\", which also deletes any \
                     uncommitted changes"
                ),
            "{registered}"
        );

        // A timeout that deleted nothing tracked is its own honest outcome.
        let (mut state, id) = task();
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut windows_host(),
        )
        .expect("dispatch");
        let mut host = FakeHost {
            cleanup: Some(clean_inspection()),
            git_remove_errors: vec!["git timed out".into()],
            ..windows_host()
        };
        let error =
            clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect_err("timed out");
        assert_eq!(error, CleanupError::RemovalTimedOut);
        assert_eq!(error.code(), "removal-timed-out");
        assert_eq!(
            error.to_string(),
            "kept: removal timed out after 15 minutes (retry when the disk is less busy)"
        );

        // The removal finished after all: the cleanup succeeds.
        let mut host = FakeHost {
            cleanup: Some(clean_inspection()),
            git_remove_errors: vec![IN_USE.into()],
            left_behind: Some(RemovalState::Gone),
            ..windows_host()
        };
        let result = clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect("cleaned");
        assert_eq!(result.worktree, WorktreeCleanup::Removed);
        fs::remove_dir_all(path).expect("cleanup");
    }

    /// Every failure that deleted nothing clears the removal mark, so a later deletion is
    /// never read as the removal's own.
    #[test]
    fn every_windows_removal_failure_that_deleted_nothing_clears_its_mark() {
        let (path, profiles) = profiles();
        for (error, left_behind, code) in [
            (IN_USE, RemovalState::Intact, "files-in-use"),
            (
                "fatal: cannot remove: Filename too long",
                RemovalState::Intact,
                "path-too-long",
            ),
            ("git timed out", RemovalState::Intact, "removal-timed-out"),
            ("fatal: something else", RemovalState::Intact, "host-failed"),
            (
                "fatal: contains modified or untracked files, use --force to delete it",
                RemovalState::Dirty,
                "dirty-worktree",
            ),
        ] {
            let (mut state, id) = task();
            run_with_host(
                &mut state,
                id,
                &profiles,
                false,
                HostKind::Herdr,
                &mut windows_host(),
            )
            .expect("dispatch");
            let mut host = FakeHost {
                cleanup: Some(clean_inspection()),
                git_remove_errors: vec![error.into()],
                left_behind: Some(left_behind),
                ..windows_host()
            };
            let refused =
                clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect_err(error);
            assert_eq!(refused.code(), code, "{error}");
            assert_eq!(
                host.marks,
                vec![("w9".to_string(), true), ("w9".to_string(), false)],
                "{error}"
            );
        }
        fs::remove_dir_all(path).expect("cleanup");
    }

    /// A tracked file deleted after the recheck makes git refuse without deleting anything;
    /// the leftovers then look like git's own deletions, but the refusal says otherwise.
    #[test]
    fn gits_own_dirty_refusal_is_uncommitted_work_even_when_only_deletions_show() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut windows_host(),
        )
        .expect("dispatch");
        let mut host = FakeHost {
            cleanup: Some(clean_inspection()),
            git_remove_errors: vec![
                "fatal: 'C:/w' contains modified or untracked files, use --force to delete it"
                    .into(),
            ],
            // What a ` D tracked.txt` status reads as.
            left_behind: Some(RemovalState::Partial { registered: true }),
            ..windows_host()
        };
        assert_eq!(
            clean_with_host(&mut state, id, HostKind::Herdr, &mut host),
            Err(CleanupError::DirtyWorktree)
        );
        assert_eq!(
            host.marks,
            vec![("w9".to_string(), true), ("w9".to_string(), false)]
        );
        fs::remove_dir_all(path).expect("cleanup");
    }

    /// The agent writes until its workspace closes, after the inspection: the worktree is
    /// checked again once it has, and refused before anything is marked or deleted.
    #[test]
    fn work_written_while_the_workspace_closes_refuses_before_any_removal() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut windows_host(),
        )
        .expect("dispatch");
        let before = serde_json::to_value(&state).expect("before");
        let mut host = FakeHost {
            cleanup: Some(clean_inspection()),
            dirty_after_close: true,
            ..windows_host()
        };
        assert_eq!(
            clean_with_host(&mut state, id, HostKind::Herdr, &mut host),
            Err(CleanupError::DirtyWorktree)
        );
        assert_eq!(host.closed, 1);
        assert_eq!((host.removed_git, host.deleted_branches), (0, 0));
        assert!(host.marks.is_empty(), "nothing marked");
        assert_eq!(serde_json::to_value(&state).expect("after"), before);
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn a_windows_removal_is_marked_until_it_settles_and_an_unsettled_one_reads_as_partial() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut windows_host(),
        )
        .expect("dispatch");
        let dispatched = state.clone();

        // A removal git stopped partway stays marked for the next run.
        let mut host = FakeHost {
            cleanup: Some(clean_inspection()),
            git_remove_errors: vec![IN_USE.into()],
            left_behind: Some(RemovalState::Partial { registered: true }),
            ..windows_host()
        };
        clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect_err("partly");
        assert_eq!(host.marks, vec![("w9".to_string(), true)]);

        // The next run (the card's preview and the cleanup) sees its deletions as a partial
        // removal, not as uncommitted changes.
        let dirty = CleanupInspection {
            dirty: true,
            dirty_files: Vec::new(),
            checked_out_elsewhere: false,
            ..clean_inspection()
        };
        let mut host = FakeHost {
            cleanup: Some(dirty.clone()),
            interrupted: Some(RemovalState::Partial { registered: true }),
            ..windows_host()
        };
        let preview = inspect_cleanup_cached_with_host(&state, id, HostKind::Herdr, &mut host)
            .expect_err("preview");
        assert_eq!(preview.code(), "partly-removed");
        let error =
            clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect_err("partly");
        assert_eq!(error.code(), "partly-removed");
        assert_eq!(
            (host.closed, host.removed_git),
            (0, 0),
            "nothing more is touched"
        );
        // Without an unsettled removal the same changes are uncommitted work.
        let mut host = FakeHost {
            cleanup: Some(dirty),
            ..windows_host()
        };
        assert_eq!(
            clean_with_host(&mut state, id, HostKind::Herdr, &mut host),
            Err(CleanupError::DirtyWorktree)
        );

        // A removal that finishes is marked, then settled.
        let mut state = dispatched;
        let mut host = FakeHost {
            cleanup: Some(clean_inspection()),
            ..windows_host()
        };
        clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect("cleaned");
        assert_eq!(
            host.marks,
            vec![("w9".to_string(), true), ("w9".to_string(), false)]
        );
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn git_removal_failures_name_their_windows_cause() {
        for (text, expected) in [
            (IN_USE, Some(RemovalBlock::FilesInUse)),
            (
                "error: failed to delete 'C:/w': Permission denied",
                Some(RemovalBlock::FilesInUse),
            ),
            (
                "The process cannot access the file because it is being used by another \
                 process. (os error 32)",
                Some(RemovalBlock::FilesInUse),
            ),
            (
                "fatal: cannot remove: Filename too long",
                Some(RemovalBlock::PathTooLong),
            ),
            ("fatal: 'C:/w' is not a working tree", None),
        ] {
            assert_eq!(removal_failure(text), expected, "{text}");
        }
    }

    /// The child half of [`a_board_quit_never_stops_a_windows_removal_partway`]: a tsk
    /// process that removes a worktree through the production host and is killed meanwhile.
    #[cfg(windows)]
    #[test]
    #[ignore = "helper process, run by its parent test"]
    fn removal_git_helper() {
        let (Some(project), Some(worktree), Some(started)) = (
            std::env::var_os("TSK_REMOVAL_PROJECT"),
            std::env::var_os("TSK_REMOVAL_WORKTREE"),
            std::env::var_os("TSK_REMOVAL_STARTED"),
        ) else {
            return;
        };
        fs::write(&started, "").expect("started");
        let state = Path::new(&started).with_extension("state");
        let _ = SystemDispatchHost::in_state_dir(state)
            .remove_git_worktree(Path::new(&project), Path::new(&worktree));
    }

    /// Quitting the board ends tsk after its bound while a large removal runs. The removal's
    /// git, started through the production host, must finish instead of dying with tsk.
    #[cfg(windows)]
    #[test]
    fn a_board_quit_never_stops_a_windows_removal_partway() {
        let git = |cwd: &Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(cwd)
                .args(args)
                .output()
                .expect("git");
            assert!(output.status.success(), "{args:?}: {output:?}");
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        let root = std::env::temp_dir().join(format!(
            "tsk-removal-outlives-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let (project, worktree) = (root.join("repo"), root.join("wt"));
        fs::create_dir_all(&project).expect("repo");
        git(&project, &["init", "-q", "-b", "main"]);
        fs::write(project.join(".gitignore"), "target/\n").expect("ignore");
        git(&project, &["add", ".gitignore"]);
        git(
            &project,
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-qm",
                "init",
            ],
        );
        git(
            &project,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "wt",
                worktree.to_str().expect("utf-8"),
            ],
        );
        // Ignored build output, enough that deleting it takes seconds.
        for directory in 0..300 {
            let directory = worktree.join("target").join(format!("d{directory}"));
            fs::create_dir_all(&directory).expect("build dir");
            for file in 0..150 {
                fs::write(directory.join(format!("f{file}.o")), "x").expect("build file");
            }
        }
        let started = root.join("started");
        let mut helper = std::process::Command::new(std::env::current_exe().expect("exe"))
            .args([
                "--exact",
                "dispatch::tests::removal_git_helper",
                "--ignored",
                "--test-threads=1",
            ])
            .env("TSK_REMOVAL_PROJECT", &project)
            .env("TSK_REMOVAL_WORKTREE", &worktree)
            .env("TSK_REMOVAL_STARTED", &started)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("helper");
        let begun = std::time::Instant::now();
        while !started.exists() {
            assert!(
                begun.elapsed() < Duration::from_secs(60),
                "helper never started"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(700));
        assert!(
            worktree.exists(),
            "the fixture deleted too fast to test anything"
        );
        // tsk exits mid-removal, as when a board quit outlives its bound.
        helper.kill().expect("kill");
        helper.wait().expect("reap");

        let begun = std::time::Instant::now();
        while worktree.exists() && begun.elapsed() < Duration::from_secs(180) {
            std::thread::sleep(Duration::from_millis(200));
        }
        assert!(!worktree.exists(), "git stopped partway when tsk exited");
        assert!(!git(&project, &["worktree", "list"]).contains("[wt]"));
        fs::remove_dir_all(root).expect("cleanup");
    }

    /// The real checks against a real directory: free, then held open by this process.
    #[cfg(windows)]
    #[test]
    fn a_held_file_blocks_the_windows_removal_check_and_a_free_tree_passes() {
        let root = std::env::temp_dir().join(format!(
            "tsk-removal-check-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let worktree = root.join("tsk-t1-x");
        fs::create_dir_all(worktree.join("deep")).expect("mkdir");
        fs::write(worktree.join("deep").join("file.txt"), "x").expect("file");
        assert_eq!(worktree_in_use(&worktree), Ok(false));
        assert!(
            worktree.join("deep").join("file.txt").exists(),
            "moved back"
        );
        // Read sharing only, as a running program or a writer holds its files; Rust's default
        // shares delete too, which Windows lets a rename through.
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .read(true)
                .share_mode(1) // FILE_SHARE_READ
                .open(worktree.join("deep").join("file.txt"))
                .expect("hold")
        };
        assert_eq!(worktree_in_use(&worktree), Ok(true));
        drop(held);
        assert_eq!(worktree_in_use(&worktree), Ok(false));

        // A check interrupted between its two renames is undone before the next one.
        fs::rename(&worktree, checked_aside(&worktree)).expect("left aside");
        assert_eq!(worktree_in_use(&worktree), Ok(false));
        assert!(worktree.join("deep").join("file.txt").exists());
        assert!(!checked_aside(&worktree).exists());

        assert_eq!(has_long_path(&worktree), Ok(false));
        let mut deep = worktree.clone();
        while deep.to_string_lossy().encode_utf16().count() < MAX_PATH {
            deep.push("a-directory-name-of-some-length");
        }
        fs::create_dir_all(&deep).expect("long path");
        assert_eq!(has_long_path(&worktree), Ok(true));
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn windows_paths_match_across_herdr_git_and_canonical_spellings() {
        let canonical =
            normalize_windows_path(r"\\?\C:\Users\Some One\.herdr\worktrees\app\tsk-t1-x");
        for spelling in [
            r"C:\Users\Some One\.herdr\worktrees\app\tsk-t1-x\",
            "C:/Users/Some One/.herdr/worktrees/app/tsk-t1-x",
            r"c:\users\some one\.HERDR\worktrees\APP\tsk-t1-x",
        ] {
            assert_eq!(normalize_windows_path(spelling), canonical, "{spelling}");
        }
        assert_ne!(
            normalize_windows_path(r"C:\Users\Some One\.herdr\worktrees\app\tsk-t1-y"),
            canonical
        );
        assert_eq!(
            normalize_windows_path(r"\\?\UNC\server\share\repo"),
            normalize_windows_path(r"\\server\share\repo\")
        );
        assert_eq!(
            normalize_windows_path(r"C:\"),
            normalize_windows_path("c:/")
        );
        assert_eq!(normalize_windows_path(r"C:\"), r"c:\");
    }

    #[test]
    fn herdr_checkout_paths_lose_a_trailing_separator() {
        assert_eq!(
            without_trailing_separator(r"C:\Users\Some One\.herdr\worktrees\app\tsk-t1-x\"),
            r"C:\Users\Some One\.herdr\worktrees\app\tsk-t1-x"
        );
        assert_eq!(
            without_trailing_separator("/tmp/worktree/"),
            "/tmp/worktree"
        );
        assert_eq!(without_trailing_separator("/tmp/worktree"), "/tmp/worktree");
        assert_eq!(without_trailing_separator(r"C:\"), r"C:\");
        assert_eq!(without_trailing_separator("/"), "/");
    }

    #[test]
    fn launcher_files_are_named_from_the_workspace_id_alone() {
        assert_eq!(
            launcher_file_name("w7T", HostPlatform::Windows),
            "dispatch-w7T.ps1"
        );
        assert_eq!(
            launcher_file_name(r"..\w:1", HostPlatform::Windows),
            "dispatch-___w_1.ps1"
        );
        assert_eq!(
            launcher_file_name("../w:1", HostPlatform::Unix),
            "dispatch-___w_1.sh"
        );
    }

    #[test]
    fn the_unix_launch_line_runs_a_literal_launcher_with_bin_sh() {
        assert_eq!(
            sh_launch_line(Path::new(
                "/Users/Some One (work)/tsk & co's/launchers/dispatch-w7T.sh"
            )),
            Ok("/bin/sh \"/Users/Some One (work)/tsk & co's/launchers/dispatch-w7T.sh\"".into())
        );
        // Every character sh, bash, zsh, fish, or nushell still reads inside double quotes.
        for state in [
            "/tsk/$state",
            "/tsk/$(touch x)",
            "/tsk/`tick`",
            "/tsk/back\\slash",
            "/tsk/dq\"uote",
            "/tsk/bang!",
            "/tsk/new\nline",
            "/tsk/smart\u{201c}quote",
        ] {
            let launcher = format!("{state}/launchers/dispatch-w1.sh");
            let refused = sh_launch_line(Path::new(&launcher)).expect_err(state);
            assert_eq!(refused.code(), "unsafe-state-dir", "{state:?}");
            assert!(
                refused
                    .to_string()
                    .starts_with(&format!("the state directory {state} contains")),
                "{refused}"
            );
        }
        assert_eq!(
            sh_launch_line(Path::new("tsk/launchers/x.sh")),
            Err(DispatchError::Host(
                "launcher path tsk/launchers/x.sh is not absolute".into()
            ))
        );
    }

    #[test]
    fn a_unix_state_dir_the_pane_would_expand_refuses_before_anything_exists() {
        let (path, profiles) = profiles();
        let (mut state_doc, id) = task();
        let before = serde_json::to_value(&state_doc).expect("before");
        let mut host = FakeHost {
            git: true,
            state_dir: Some("/home/$USER/tsk".into()),
            ..FakeHost::default()
        };
        let error = run_with_host(
            &mut state_doc,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut host,
        )
        .expect_err("refused");
        assert_eq!(error.code(), "unsafe-state-dir");
        assert_eq!((host.creates, host.runs.len()), (0, 0));
        assert!(host.launchers.is_empty());
        assert_eq!(serde_json::to_value(&state_doc).expect("after"), before);
        fs::remove_dir_all(path).expect("cleanup");
    }

    const POWERSHELL: &str = r"C:\WINDOWS\System32\WindowsPowerShell\v1.0\powershell.exe";

    #[test]
    fn the_launch_line_names_the_trusted_powershell_and_a_literal_launcher() {
        assert_eq!(
            powershell_launch_line(
                Path::new(POWERSHELL),
                Path::new(r"C:\Users\Some One (work)\tsk & co\launchers\dispatch-w7T.ps1")
            ),
            Ok(
                "C:/WINDOWS/System32/WindowsPowerShell/v1.0/powershell.exe -NoProfile \
                -ExecutionPolicy Bypass -File \
                \"C:/Users/Some One (work)/tsk & co/launchers/dispatch-w7T.ps1\""
                    .to_string()
            )
        );
        // Every character a PowerShell, cmd, or POSIX pane still expands inside double quotes.
        for state in [
            r"C:\tsk\$state",
            r"C:\tsk\$(Start-Process calc)",
            r"C:\tsk\`tick",
            r"C:\tsk\%USERPROFILE%",
            r"C:\tsk\bang!",
            "C:\\tsk\\smart\u{201c}quote",
        ] {
            let launcher = format!(r"{state}\launchers\dispatch-w1.ps1");
            let refused = powershell_launch_line(Path::new(POWERSHELL), Path::new(&launcher))
                .expect_err(state);
            assert_eq!(refused.code(), "unsafe-state-dir", "{state}");
            let refused = refused.to_string();
            assert!(
                refused.starts_with(&format!(
                    "the state directory {} contains",
                    state.replace('\\', "/")
                )),
                "{refused}"
            );
        }
        assert_eq!(
            powershell_launch_line(Path::new(POWERSHELL), Path::new(r"tsk\launchers\x.ps1")),
            Err(DispatchError::Host(
                "launcher path tsk/launchers/x.ps1 is not absolute".into()
            ))
        );
        for powershell in [r"C:\Program Files\PowerShell\powershell.exe", "powershell"] {
            assert!(
                powershell_launch_line(Path::new(powershell), Path::new(r"C:\t\x.ps1")).is_err(),
                "{powershell}"
            );
        }
    }

    #[test]
    fn a_state_dir_the_pane_would_expand_refuses_before_anything_exists() {
        let (path, profiles) = profiles();
        for state in [r"C:\tsk\$state dir", r"C:\tsk\`x", r"C:\tsk\100% here"] {
            let (mut state_doc, id) = task();
            let before = serde_json::to_value(&state_doc).expect("before");
            let mut host = FakeHost {
                state_dir: Some(state.into()),
                ..windows_host()
            };
            let error = run_with_host(
                &mut state_doc,
                id,
                &profiles,
                false,
                HostKind::Herdr,
                &mut host,
            )
            .expect_err("refused");
            assert_eq!(error.code(), "unsafe-state-dir", "{state}");
            let named = state
                .chars()
                .find(|c| "$`%".contains(*c))
                .expect("character");
            assert!(
                error.to_string().contains(&format!("contains {named:?}")),
                "{error}"
            );
            assert_eq!((host.creates, host.runs.len()), (0, 0), "{state}");
            assert!(host.launchers.is_empty());
            assert_eq!(serde_json::to_value(&state_doc).expect("after"), before);
        }
        // A space is fine.
        let (mut state_doc, id) = task();
        let mut host = FakeHost {
            state_dir: Some(r"C:\Users\Some One\tsk state".into()),
            ..windows_host()
        };
        run_with_host(
            &mut state_doc,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut host,
        )
        .expect("dispatch");
        assert!(host.runs[0]
            .1
            .ends_with("-File \"C:/Users/Some One/tsk state/launchers/dispatch-w9.ps1\""));
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn the_system_host_writes_absolute_launchers_in_its_state_dir_and_removes_them() {
        let relative = PathBuf::from("target").join(format!(
            "tsk-launchers-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let mut host = SystemDispatchHost::in_state_dir(&relative);
        let written = host.write_launcher("w:1", "script").expect("written");
        let expected = std::env::current_dir()
            .expect("cwd")
            .join(&relative)
            .join("launchers")
            .join(launcher_file_name("w:1", HostPlatform::native()));
        assert!(written.is_absolute(), "{}", written.display());
        assert_eq!(written, expected);
        assert_eq!(host.launcher_path("w:1"), Ok(expected.clone()));
        assert_eq!(fs::read_to_string(&written).expect("launcher"), "script");
        // It may carry `env` values: owner-only, even over an older readable file.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| fs::metadata(path).expect("mode").permissions().mode() & 0o777;
            assert_eq!(mode(&written), 0o600);
            assert_eq!(mode(written.parent().expect("dir")), 0o700);
            fs::set_permissions(&written, fs::Permissions::from_mode(0o644)).expect("chmod");
            host.write_launcher("w:1", "again").expect("rewritten");
            assert_eq!(mode(&written), 0o600);
        }
        host.remove_launcher("w:1");
        assert!(!expected.exists());
        fs::remove_dir_all(relative).expect("cleanup");
    }

    #[test]
    fn herdr_windows_worktree_json_records_the_path_without_its_trailing_separator() {
        let value: Value = serde_json::from_str(
            r#"{"result":{"worktree":{"path":"C:\\Users\\Some One\\.herdr\\worktrees\\app\\tsk-t1-x\\","branch":"tsk/t1-x"},"workspace":{"workspace_id":"w5"},"root_pane":{"pane_id":"w5:p1"}}}"#,
        )
        .expect("json");
        let created = created_worktree_from_value(value).expect("created");
        assert_eq!(
            created.path,
            PathBuf::from(r"C:\Users\Some One\.herdr\worktrees\app\tsk-t1-x")
        );
        assert_eq!(
            (
                created.branch.as_str(),
                created.workspace_id.as_str(),
                created.root_pane_id.as_str()
            ),
            ("tsk/t1-x", "w5", "w5:p1")
        );
    }

    #[test]
    fn no_host_refusal_names_both_hosts() {
        assert_eq!(
            DispatchError::NoHost.to_string(),
            "dispatch works inside Herdr or Rex"
        );
        assert_eq!(NO_LAUNCH_NO_HOST, "outside Herdr or Rex");
        assert_eq!(
            no_launch_message(NO_LAUNCH_NO_HOST),
            "started · no launch: outside Herdr or Rex"
        );
    }

    #[test]
    fn refusal_codes_are_stable() {
        let cases = [
            (DispatchError::UnknownTask, "unknown-task"),
            (DispatchError::SoftDeletedTask, "soft-deleted-task"),
            (DispatchError::NoAssignee, "no-assignee"),
            (DispatchError::NoHost, "no-host"),
            (
                DispatchError::UnsupportedPlatform(UNSUPPORTED_PLATFORM.into()),
                "unsupported-platform",
            ),
            (
                DispatchError::UnsafeStateDir("C:/tsk/$x".into()),
                "unsafe-state-dir",
            ),
            (DispatchError::NeedsGitProject, "needs-git-project"),
            (DispatchError::DoneTask, "done-task"),
            (DispatchError::ArchivedTask, "archived-task"),
            (
                DispatchError::AlreadyDispatched("/tmp/worktree".into()),
                "already-dispatched",
            ),
            (
                DispatchError::UnknownAgent("missing".into()),
                "unknown-agent",
            ),
            (
                DispatchError::AgentConfig("bad config".into()),
                "agent-config",
            ),
            (
                DispatchError::NoDefaultBase("no origin/HEAD".into()),
                "no-default-base",
            ),
            (DispatchError::Host("failed".into()), "host-failed"),
            (DispatchError::Store("failed".into()), "store-error"),
        ];
        for (error, code) in cases {
            assert_eq!(error.code(), code);
        }
    }

    /// An agent Herdr detects only after a slow start (ten seconds, as Claude Code and Pi took
    /// on Windows) is still named.
    #[test]
    fn a_slow_starting_agent_is_still_named() {
        let clock = std::cell::Cell::new(Duration::ZERO);
        let mut attempts = 0;
        let result = rename_when_detected(
            || {
                attempts += 1;
                if clock.get() < Duration::from_secs(10) {
                    Rename::Undetected("agent_not_found".into())
                } else {
                    Rename::Final(Ok(()))
                }
            },
            || clock.get(),
            |pause| clock.set(clock.get() + pause),
        );
        assert_eq!(result, Ok(()));
        assert!(attempts > 1);
    }

    /// An agent Herdr never detects stays unnamed once the window closes, and the wait is
    /// bounded by it.
    #[test]
    fn an_undetected_agent_stops_waiting_at_the_window() {
        let clock = std::cell::Cell::new(Duration::ZERO);
        let mut attempts = 0u32;
        let result = rename_when_detected(
            || {
                attempts += 1;
                Rename::Undetected("agent target p1 not found".into())
            },
            || clock.get(),
            |pause| clock.set(clock.get() + pause),
        );
        assert_eq!(result, Err("agent target p1 not found".into()));
        assert!(clock.get() >= AGENT_DETECTION_TIMEOUT);
        assert!(clock.get() < AGENT_DETECTION_TIMEOUT + AGENT_DETECTION_POLL);
        assert_eq!(
            attempts,
            (AGENT_DETECTION_TIMEOUT.as_millis() / AGENT_DETECTION_POLL.as_millis()) as u32 + 1
        );
    }

    /// A refusal other than `agent_not_found`, such as a taken name, ends naming at once.
    #[test]
    fn a_final_rename_refusal_is_not_retried() {
        let mut attempts = 0;
        let result = rename_when_detected(
            || {
                attempts += 1;
                Rename::Final(Err("agent_name_taken".into()))
            },
            || Duration::ZERO,
            |_| panic!("a final refusal never waits"),
        );
        assert_eq!(result, Err("agent_name_taken".into()));
        assert_eq!(attempts, 1);
    }

    /// Without a base, a repository with no `origin/HEAD` is a base problem, not a Herdr one.
    #[test]
    fn a_missing_default_branch_refuses_as_no_default_base() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let before = state.clone();
        let mut host = FakeHost {
            git: true,
            no_default_base: true,
            ..FakeHost::default()
        };
        let error = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect_err("no default base");
        assert_eq!(error.code(), "no-default-base", "{error}");
        assert!(error.to_string().contains("no origin default branch"));
        assert_eq!(host.creates, 0);
        assert_eq!(
            serde_json::to_value(&state).expect("state json"),
            serde_json::to_value(&before).expect("before json"),
        );
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn host_failures_persist_nothing() {
        let (path, profiles) = profiles();
        for (label, create, run) in [
            ("create", Some("create failed".into()), None),
            ("run", None, Some("pane failed".into())),
        ] {
            let (mut state, id) = task();
            let before = state.clone();
            let mut host = FakeHost {
                git: true,
                fail_create: create,
                fail_run: run,
                ..FakeHost::default()
            };
            let error = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
                .expect_err("host failure");
            assert!(matches!(error, DispatchError::Host(_)), "{label}: {error}");
            assert_eq!(
                serde_json::to_value(&state).expect("state json"),
                serde_json::to_value(&before).expect("before json"),
                "{label}"
            );
        }
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn launch_records_dispatch_and_started_as_one_non_undoable_mutation() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let undo_before: Option<UndoEntry> = state.last_undo().cloned();
        let revision = state.get(id).expect("task").revision;
        let mut host = FakeHost {
            git: true,
            ..FakeHost::default()
        };

        let result = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect("dispatch");
        let task = state.get(id).expect("task");
        assert_eq!(task.status, HumanStatus::Started);
        assert_eq!(task.dispatch.as_ref(), Some(&result.record));
        assert_ne!(task.revision, revision);
        assert_eq!(
            task.history.last().map(|event| event.kind),
            Some(TaskEventKind::Dispatched)
        );
        assert_eq!(state.last_undo(), undo_before.as_ref());
        let retained = task.dispatch.clone();
        state
            .set_status(id, HumanStatus::Blocked)
            .expect("ordinary status change");
        assert_eq!(state.get(id).expect("task").dispatch, retained);
        assert_eq!(host.creates, 1);
        assert_eq!(host.runs.len(), 1);
        assert!(host.launchers[0].1.contains("/tmp/worktree"));
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn a_command_session_host_records_its_session_and_types_nothing() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let number = state.get(id).and_then(|task| task.number).expect("number");
        let mut host = FakeHost {
            git: true,
            command_session: Some(Ok(("session:s1".into(), "block:b1".into()))),
            ..FakeHost::default()
        };
        let result = run_with_host(&mut state, id, &profiles, false, HostKind::Rex, &mut host)
            .expect("dispatch");
        assert_eq!(result.record.session, "session:s1");
        assert_eq!(result.naming, None, "the session is labelled at launch");
        assert!(host.runs.is_empty(), "nothing is typed into a pane");
        let (label, worktree, command) = &host.sessions[0];
        assert_eq!(label, &format!("t{number}-implementer"));
        assert_eq!(worktree, Path::new("/tmp/worktree"));
        assert_eq!(host.launchers.len(), 1);
        let written = host
            .launcher_path(&host.launchers[0].0)
            .expect("the path write_launcher returned");
        assert_eq!(
            command,
            &vec![
                "/bin/sh".to_string(),
                written.to_string_lossy().into_owned()
            ],
            "the command runs exactly the launcher it wrote"
        );
        assert_eq!(state.get(id).expect("task").status, HumanStatus::Started);
        fs::remove_dir_all(path).expect("cleanup");
    }

    /// A throwaway repository on `main` with one commit, under its own temp root.
    #[cfg(unix)]
    fn rex_repo(name: &str) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "tsk-dispatch-rex-{name}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let project = root.join("repo");
        fs::create_dir_all(&project).expect("mkdir");
        for args in [
            &["init", "-q", "-b", "main"][..],
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ][..],
        ] {
            let output = Command::new("git")
                .arg("-C")
                .arg(&project)
                .args(args)
                .output()
                .expect("git");
            assert!(output.status.success(), "{args:?}: {output:?}");
        }
        (root, project)
    }

    #[cfg(unix)]
    #[test]
    fn an_unrecorded_rex_launch_closes_its_tab_and_takes_worktree_and_branch_back() {
        use std::os::unix::fs::PermissionsExt;
        let (path, profiles) = profiles();
        let (root, project) = rex_repo("unrecorded");
        // A stub `rex`: logs every call, opens a tab on `api call session.new_window`, and
        // lists it in its session.
        let stub = root.join("rex");
        fs::write(
            &stub,
            "#!/bin/sh\necho \"$*\" >> \"$(dirname \"$0\")/rex.log\"\n\
             case \"$1\" in api) printf '%s' '{\"window_id\":\"window:w\",\
             \"block_ids\":[\"block:b\"],\"revision\":1}' ;; \
             window) printf '%s' '{\"windows\":[{\"window_id\":\"window:w\"}]}' ;; esac\n",
        )
        .expect("stub");
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("chmod");
        let mut state = DomainState::new();
        let id = state
            .create_assigned(
                "Rex rollback",
                None,
                TaskScope::Project {
                    path: project.to_string_lossy().into_owned(),
                },
                ProvenanceOrigin::Manual,
                None,
                Some("implementer".into()),
            )
            .expect("task");
        state.assign_numbers_for_persistence();
        let mut host = SystemDispatchHost::in_state_dir(root.join("state"))
            .on(HostKind::Rex)
            .with_rex(&stub)
            .in_rex_session(Some("session:stub".into()));
        let result = run_with_host_base(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Rex,
            Some("main"),
            &mut host,
        )
        .expect("dispatch");
        // The tab opens in the session tsk runs in, without taking focus.
        assert_eq!(result.record.session, "session:stub/window:w");
        let worktree = PathBuf::from(&result.record.worktree);
        assert!(worktree.is_dir(), "{}", worktree.display());
        let opened = fs::read_to_string(root.join("rex.log")).expect("log");
        let window = opened
            .lines()
            .find(|line| line.contains("session.new_window"))
            .expect("a new tab");
        assert!(
            window.contains("\"session_id\":\"session:stub\""),
            "{window}"
        );
        assert!(window.contains("\"focus\":false"), "{window}");
        assert!(!opened.contains("session.create"), "{opened}");

        // The record save fails after the tab opened: the launch is taken back.
        let error = unrecorded(
            &mut host,
            &result.record,
            &result.undo,
            DispatchError::Store("disk full".into()),
        );
        assert!(!error.to_string().contains("left behind"), "{error}");
        assert!(!worktree.exists(), "the worktree is removed");
        let branches = Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(["branch", "--list", &result.record.branch])
            .output()
            .expect("git");
        assert!(
            String::from_utf8_lossy(&branches.stdout).trim().is_empty(),
            "the branch is deleted"
        );
        let log = fs::read_to_string(root.join("rex.log")).expect("log");
        assert!(
            log.contains(
                "session.close_window {\"session_id\":\"session:stub\",\"window_id\":\"window:w\"}"
            ),
            "{log}"
        );
        assert!(!log.contains("session kill"), "only the tab closes: {log}");
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    /// The tab the stub opens for a dispatch, as the record keeps it.
    #[cfg(unix)]
    const STUB_TAB: &str = "session:stub/window:w";
    /// The stub's log line for closing [`STUB_TAB`].
    #[cfg(unix)]
    const STUB_TAB_CLOSE: &str =
        "session.close_window {\"session_id\":\"session:stub\",\"window_id\":\"window:w\"}";

    /// A stub `rex` in `root` answering from files beside it: `blocks.json` (`block ls`),
    /// `status.json` (`program_status`), `process.json` (`process`, or `process-<block>.json`
    /// for that block alone), `windows.json` (`window ls`); `session.new_window` opens tab
    /// `window:w` with `block:b` (no block with `window-no-block`, no readable tab with
    /// `window-unreadable`), and `session.close_window` fails with `kill-fails`. A dispatch from
    /// before tabs: `session.create` opens
    /// `session:stub` with `block:b`. A `<name>.next` file replaces `<name>.json` once it was
    /// answered, so the next call sees a change. With a `gone` file, `block` calls say not
    /// found; with `kill-fails`, `session kill` fails. `session.new_split` opens `block:c`
    /// beside the anchor, fails with `split-fails`, or succeeds with an unreadable answer with
    /// `split-unreadable`; `block.close` fails with `close-fails`.
    /// `target.resolve` answers from `resolve.json`, else finds nothing (`resolve-missing`: a
    /// Rex without the method); `session ls` answers from `sessions.json`. A session named in
    /// `away` is one the tab moved out of: its tab and block lists are empty, and any other
    /// call naming it finds nothing. `close-moves` makes the next `session.close_window` find
    /// nothing, as if the tab moved just before; `process-moves` makes the next `process` call
    /// find nothing and moves the tab out of `session:stub` (`away`).
    /// Every call is logged to `rex.log`, one per line.
    #[cfg(unix)]
    pub(super) fn rex_stub(root: &Path, label: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let stub = root.join("rex");
        fs::write(
            &stub,
            "#!/bin/sh\ndir=\"$(dirname \"$0\")\"\nprintf '%s\\n' \"$*\" >> \"$dir/rex.log\"\n\
             serve() { cat \"$dir/$1.json\"; if [ -e \"$dir/$1.next\" ]; then \
             mv \"$dir/$1.next\" \"$dir/$1.json\"; fi; }\n\
             if [ -e \"$dir/away\" ]; then away=\"$(cat \"$dir/away\")\"; \
             case \"$*\" in *\"$away\"*) case \"$1 $2\" in \
             'window ls') printf '{\"session_id\":\"%s\",\"windows\":[]}' \"$away\"; exit 0 ;; \
             'block ls') printf '{\"blocks\":[]}'; exit 0 ;; \
             *) echo 'Error: target not found (status=404 code=not_found)' >&2; exit 3 ;; \
             esac ;; esac; fi\n\
             if [ -e \"$dir/gone\" ] && { [ \"$1\" = block ] || [ \"$1\" = window ]; }; then\n\
             echo 'Error: session target session:stub not found' >&2; exit 3\nfi\n\
             if [ -e \"$dir/kill-fails\" ] && [ \"$1 $2\" = 'session kill' ]; then\n\
             echo 'Error: server busy' >&2; exit 1\nfi\n\
             case \"$1 $2\" in\n\
             'api call') case \"$3\" in session.new_window) \
             if [ -e \"$dir/window-unreadable\" ]; then printf '{}'; exit 0; fi; \
             if [ -e \"$dir/window-no-block\" ]; then \
             printf '{\"window_id\":\"window:w\",\"block_ids\":[],\"revision\":1}'; exit 0; fi; \
             printf '{\"window_id\":\"window:w\",\"block_ids\":[\"block:b\"],\"revision\":1}' ;;\n\
             session.close_window) if [ -e \"$dir/kill-fails\" ]; then \
             echo 'Error: server busy' >&2; exit 1; fi; if [ -e \"$dir/close-moves\" ]; then \
             rm \"$dir/close-moves\"; echo 'Error: window not found (code=not_found)' >&2; exit 3; \
             fi; printf '{\"revision\":4}' ;;\n\
             target.resolve) if [ -e \"$dir/resolve-missing\" ]; then echo \
             'Error: no handler for method (status=404 code=method_not_found)' >&2; exit 3; fi; \
             if [ -e \"$dir/resolve.json\" ]; then serve resolve; else \
             q=\"$(printf '%s' \"$4\" | sed 's/.*\"queries\":\\[\"\\([^\"]*\\)\".*/\\1/')\"; \
             printf '{\"results\":[{\"query\":\"%s\",\"status\":\"not_found\"}]}' \"$q\"; fi ;;\n\
             session.new_split) if [ -e \"$dir/split-fails\" ]; then \
             echo 'Error: server busy' >&2; exit 1; fi; \
             if [ -e \"$dir/split-unreadable\" ]; then printf 'not json'; exit 0; fi; printf '%s' \
             '{\"anchor_id\":\"block:b\",\"block_ids\":[\"block:c\"],\"split_ids\":[\"split:s\"],\
             \"revision\":2}' ;;\n\
             block.close) if [ -e \"$dir/close-fails\" ]; then \
             echo 'Error: server busy' >&2; exit 1; fi; printf '{\"block_id\":\"block:b\",\"revision\":3}' ;;\n\
             *) printf '{}' ;; esac ;;\n\
             'block ls') serve blocks ;;\n\
             'window ls') serve windows ;;\n\
             'session ls') serve sessions ;;\n\
             'block call') case \"$7\" in program_status) serve status ;;\n\
             process) if [ -e \"$dir/process-moves\" ]; then rm \"$dir/process-moves\"; \
             printf 'session:stub' > \"$dir/away\"; \
             echo 'Error: block target not found' >&2; exit 3; fi; \
             if [ -e \"$dir/process-$6.json\" ]; then cat \"$dir/process-$6.json\"; \
             else serve process; fi ;; *) printf '{}' ;; esac ;;\n\
             esac\n",
        )
        .expect("stub");
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("chmod");
        fs::write(
            root.join("blocks.json"),
            serde_json::json!({"blocks": [
                {"block_id": "block:b", "label": label, "window_id": "window:w"},
            ]})
            .to_string(),
        )
        .expect("blocks");
        fs::write(
            root.join("windows.json"),
            serde_json::json!({"session_id": "session:stub", "windows": [{"window_id": "window:w"}]})
                .to_string(),
        )
        .expect("windows");
        rex_reports(root, &[], "2.1.318", None);
        stub
    }

    /// What the stub's block runs: `foreground` in `cwd`, with these program_status states
    /// reported by it.
    #[cfg(unix)]
    pub(super) fn rex_reports(root: &Path, states: &[&str], foreground: &str, cwd: Option<&Path>) {
        let records = states
            .iter()
            .map(|state| {
                serde_json::json!({"state": state, "owner": {"pid": 42, "name": foreground}})
            })
            .collect::<Vec<_>>();
        fs::write(
            root.join("status.json"),
            serde_json::json!({ "records": records }).to_string(),
        )
        .expect("status");
        let process = if foreground.is_empty() {
            serde_json::json!({"last_exit": {"code": 1}, "child": null, "foreground": null})
        } else {
            serde_json::json!({
                "last_exit": null,
                "foreground": {"pid": 42, "name": foreground, "cwd": cwd.map(Path::to_string_lossy)},
            })
        };
        fs::write(root.join("process.json"), process.to_string()).expect("process");
    }

    /// A task in a real repository dispatched into the stub Rex: state, id, the host, its root.
    #[cfg(unix)]
    fn rex_dispatched(name: &str, profiles: &AgentProfiles) -> RexDispatched {
        rex_dispatched_from(
            name,
            profiles,
            rex::RexHere {
                block: None,
                session: Some("session:stub".into()),
            },
            |_| {},
        )
        .map_err(|(error, _)| error.to_string())
        .expect("dispatch")
    }

    /// A Rex dispatch in a stub: state, id, the host, its root, the project.
    #[cfg(unix)]
    type RexDispatched = (DomainState, Uuid, SystemDispatchHost, PathBuf, PathBuf);

    /// [`rex_dispatched`] from the Rex terminal `here`, with `setup` run on the stub's root
    /// before the dispatch.
    #[cfg(unix)]
    fn rex_dispatched_from(
        name: &str,
        profiles: &AgentProfiles,
        here: rex::RexHere,
        setup: impl FnOnce(&Path),
    ) -> Result<RexDispatched, (DispatchError, PathBuf)> {
        let (root, project) = rex_repo(name);
        let mut state = DomainState::new();
        let id = state
            .create_assigned(
                "Rex parity",
                None,
                TaskScope::Project {
                    path: project.to_string_lossy().into_owned(),
                },
                ProvenanceOrigin::Manual,
                None,
                Some("implementer".into()),
            )
            .expect("task");
        state.assign_numbers_for_persistence();
        let number = state.get(id).and_then(|task| task.number).expect("number");
        let stub = rex_stub(&root, &format!("t{number}-implementer"));
        setup(&root);
        let mut host = SystemDispatchHost::in_state_dir(root.join("state"))
            .on(HostKind::Rex)
            .with_rex(&stub)
            .in_rex(here);
        match run_with_host_base(
            &mut state,
            id,
            profiles,
            false,
            HostKind::Rex,
            Some("main"),
            &mut host,
        ) {
            Ok(_) => Ok((state, id, host, root, project)),
            Err(error) => Err((error, root)),
        }
    }

    /// Move the stub's tab out of `session:stub` into `session:there`, as
    /// `rex window move --to` does: ids and labels stay.
    #[cfg(unix)]
    fn rex_move_tab(root: &Path) {
        fs::write(root.join("away"), "session:stub").expect("away");
        fs::write(
            root.join("resolve.json"),
            serde_json::json!({"results": [{"query": "window:w", "status": "resolved", "target": {
                "kind": "window", "session_id": "session:there", "window_id": "window:w",
            }}]})
            .to_string(),
        )
        .expect("resolve");
    }

    #[cfg(unix)]
    fn rex_log(root: &Path) -> String {
        fs::read_to_string(root.join("rex.log")).unwrap_or_default()
    }

    #[cfg(unix)]
    #[test]
    fn a_reply_reaches_a_rex_agent_by_its_block_label_and_never_a_blocked_or_silent_one() {
        let (path, profiles) = profiles();
        let (state, id, mut host, root, _) = rex_dispatched("reply", &profiles);
        let task = state.get(id).expect("task").clone();
        let session_create = rex_log(&root);
        assert!(
            session_create.contains("\"exit\":{\"on_completion\":false}"),
            "the block stays open after the agent exits: {session_create}"
        );

        // Working: the route finds the agent by its block label, and the reply is pasted, then
        // submitted.
        rex_reports(&root, &["working"], "2.1.318", None);
        let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert_eq!(route, StartRoute::Plain);
        assert!(
            matches!(&check, AgentCheck::Running { name: Some(_), .. }),
            "{check:?}"
        );
        fs::write(root.join("rex.log"), "").expect("log");
        let delivery = deliver_reply(&task, &check, "unblocked", Some("yes\nand more"), &mut host);
        assert_eq!(delivery, Some(Delivery::Sent));
        let log = rex_log(&root);
        assert!(log.contains("api call block.event"), "{log}");
        assert!(log.contains("\"type\":\"paste\""), "{log}");
        assert!(
            log.contains("yes\\nand more"),
            "one paste keeps the lines: {log}"
        );
        assert!(
            log.contains("send-key -s session:stub -b block:b enter"),
            "{log}"
        );

        // Blocked on a prompt: nothing is typed.
        rex_reports(&root, &["blocked"], "2.1.318", None);
        fs::write(root.join("rex.log"), "").expect("log");
        let delivery = deliver_reply(&task, &check, "unblocked", Some("yes"), &mut host);
        assert_eq!(delivery, Some(Delivery::AgentWaiting));
        assert!(!rex_log(&root).contains("block.event"));

        // No report (a first-run dialog, or a program that never reports): nothing is typed.
        rex_reports(&root, &[], "2.1.318", None);
        fs::write(root.join("rex.log"), "").expect("log");
        let delivery = deliver_reply(&task, &check, "unblocked", Some("yes"), &mut host);
        assert!(
            matches!(&delivery, Some(Delivery::Unreachable(reason)) if reason.contains("has not reported")),
            "{delivery:?}"
        );
        assert!(!rex_log(&root).contains("block.event"));

        // Another agent took the block over (its label changed): not in its pane.
        fs::write(
            root.join("blocks.json"),
            r#"{"blocks":[{"block_id":"block:b","label":"t99-other","window_id":"window:w"}]}"#,
        )
        .expect("blocks");
        rex_reports(&root, &["idle"], "2.1.318", None);
        let delivery = deliver_reply(&task, &check, "unblocked", Some("yes"), &mut host);
        assert_eq!(delivery, Some(Delivery::NotInPane));

        // The session is gone: the agent is gone.
        fs::write(root.join("gone"), "").expect("gone");
        let (route, _) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert!(matches!(route, StartRoute::AgentGone { .. }), "{route:?}");
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn rex_cleanup_closes_the_tab_and_removes_a_registered_worktree_and_merged_branch() {
        let (path, profiles) = profiles();
        let (mut state, id, mut host, root, project) = rex_dispatched("clean", &profiles);
        let record = state.get(id).unwrap().dispatch.clone().unwrap();
        let worktree = PathBuf::from(&record.worktree);

        // Uncommitted work refuses, and the session stays.
        fs::write(worktree.join("wip.txt"), "work").expect("wip");
        let error = clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect_err("dirty");
        assert_eq!(error, CleanupError::DirtyWorktree);
        assert!(!rex_log(&root).contains("session kill"));
        fs::remove_file(worktree.join("wip.txt")).expect("rm");

        let result = clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect("clean");
        assert!(
            rex_log(&root).contains(STUB_TAB_CLOSE),
            "{}",
            rex_log(&root)
        );
        assert!(
            !rex_log(&root).contains("session kill"),
            "only the tab closes"
        );
        assert!(!worktree.exists(), "the worktree is removed");
        assert_eq!(result.workspace, WorkspaceCleanup::Removed);
        assert_eq!(result.branch, BranchCleanup::Removed, "{result:?}");
        let branches = Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(["branch", "--list", &record.branch])
            .output()
            .expect("git");
        assert!(String::from_utf8_lossy(&branches.stdout).trim().is_empty());
        assert!(state.get(id).unwrap().dispatch.as_ref().unwrap().cleaned);
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn rex_cleanup_keeps_an_unmerged_branch_and_converges_a_missing_worktree() {
        let (path, profiles) = profiles();
        let (mut state, id, mut host, root, project) = rex_dispatched("unmerged", &profiles);
        let record = state.get(id).unwrap().dispatch.clone().unwrap();
        let worktree = PathBuf::from(&record.worktree);
        let commit = Command::new("git")
            .arg("-C")
            .arg(&worktree)
            .args([
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "work",
            ])
            .output()
            .expect("git");
        assert!(commit.status.success(), "{commit:?}");
        let result = clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect("clean");
        assert_eq!(
            result.branch,
            BranchCleanup::Kept,
            "an unmerged branch stays"
        );
        assert!(!worktree.exists());

        // A second dispatch whose worktree went by hand: cleanup converges, closing the session.
        let (mut state, id, mut host, root2, _) = rex_dispatched("missing", &profiles);
        let record = state.get(id).unwrap().dispatch.clone().unwrap();
        let removed = Command::new("git")
            .arg("-C")
            .arg(root2.join("repo"))
            .args(["worktree", "remove", &record.worktree])
            .output()
            .expect("git");
        assert!(removed.status.success(), "{removed:?}");
        let result = clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect("clean");
        assert_eq!(result.worktree, WorktreeCleanup::Missing);
        assert_eq!(result.workspace, WorkspaceCleanup::Removed);
        assert!(
            rex_log(&root2).contains(STUB_TAB_CLOSE),
            "{}",
            rex_log(&root2)
        );
        assert!(
            !rex_log(&root2).contains("session kill"),
            "only the tab closes"
        );
        let _ = project;
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(root2).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn rex_relaunch_reuses_a_restarted_shell_and_refuses_a_busy_block_by_the_agents_name() {
        let (path, profiles) = profiles();
        let (mut state, id, mut host, root, _) = rex_dispatched("relaunch", &profiles);
        let number = state.get(id).and_then(|task| task.number).expect("number");
        let worktree = PathBuf::from(&state.get(id).unwrap().dispatch.clone().unwrap().worktree);

        // A server restart left a bare shell in the worktree: the launch line is typed there.
        rex_reports(&root, &[], "zsh", Some(&worktree));
        fs::write(root.join("rex.log"), "").expect("log");
        let result = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect("relaunch");
        assert_eq!(result.record.session, STUB_TAB);
        let log = rex_log(&root);
        assert!(log.contains("session.set_block_label"), "{log}");
        assert!(log.contains(&format!("t{number}-implementer")), "{log}");
        assert!(log.contains("write {\"data\":\"/bin/sh \\\""), "{log}");
        assert!(!log.contains("session.create"), "{log}");

        // A shell somewhere else is not the agent's: nothing launches.
        rex_reports(&root, &[], "zsh", Some(Path::new("/")));
        fs::write(root.join("rex.log"), "").expect("log");
        let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect_err("refused");
        assert!(error.to_string().contains("not in the worktree"), "{error}");
        assert!(!rex_log(&root).contains("write"));

        // The agent still runs under Rex's `login` wrapper: refused by the agent's name, never
        // the wrapper's, and nothing launches.
        rex_reports(&root, &[], "login", Some(&worktree));
        fs::write(root.join("rex.log"), "").expect("log");
        let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect_err("refused");
        let said = error.to_string();
        assert!(
            said.contains(&format!(
                "t{number}-implementer still runs in rex tab {STUB_TAB}"
            )),
            "{said}"
        );
        assert!(!said.contains("login"), "{said}");
        let log = rex_log(&root);
        assert!(
            !log.contains("new_split") && !log.contains("session kill"),
            "{log}"
        );
        assert!(
            !log.contains("session.create") && !log.contains("write"),
            "{log}"
        );
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn rex_relaunch_replaces_only_the_exited_agent_block_and_keeps_the_session() {
        let (path, profiles) = profiles();
        let (mut state, id, mut host, root, _) = rex_dispatched("replace", &profiles);
        let number = state.get(id).and_then(|task| task.number).expect("number");
        let agent = format!("t{number}-implementer");
        let worktree = PathBuf::from(&state.get(id).unwrap().dispatch.clone().unwrap().worktree);
        // The user split the session: a dev server runs beside the agent, which exited.
        fs::write(
            root.join("blocks.json"),
            serde_json::json!({"blocks": [
                {"block_id": "block:b", "label": agent, "window_id": "window:w"},
                {"block_id": "block:x", "label": "dev server", "window_id": "window:w"},
            ]})
            .to_string(),
        )
        .expect("blocks");
        rex_reports(&root, &[], "", None);
        fs::write(root.join("rex.log"), "").expect("log");

        let result = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect("relaunch");
        assert_eq!(result.record.session, STUB_TAB, "the session is kept");
        assert_eq!(result.warning, None);
        let log = rex_log(&root);
        assert!(!log.contains("session kill"), "{log}");
        assert!(!log.contains("session.create"), "{log}");
        assert!(
            !log.contains("block:x"),
            "the other block is untouched: {log}"
        );
        let split = log
            .lines()
            .find(|line| line.contains("session.new_split"))
            .expect("a new block");
        assert!(split.contains("\"anchor_id\":\"block:b\""), "{split}");
        assert!(split.contains("\"session_id\":\"session:stub\""), "{split}");
        assert!(split.contains(&format!("\"label\":\"{agent}\"")), "{split}");
        assert!(split.contains("\"shell\":\"none\""), "{split}");
        assert!(split.contains("\"focus\":false"), "{split}");
        assert!(
            split.contains(&format!("\"cwd\":\"{}\"", worktree.display())),
            "{split}"
        );
        // The new block runs exactly the launcher, as a new session's block does.
        let launcher = host.launcher_path(STUB_TAB).expect("launcher");
        let command = serde_json::json!(["/bin/sh", launcher.to_string_lossy()]).to_string();
        assert!(
            split.contains(&format!("\"command\":{command}")),
            "{command} in {split}"
        );
        // The dead block gives up the agent label before the new one opens, then closes.
        let unlabel = log.find("\"label\":\"exited agent\"").expect("unlabelled");
        let opened = log.find("session.new_split").expect("split");
        let closed = log
            .find("block.close {\"block_id\":\"block:b\",\"session_id\":\"session:stub\"}")
            .expect("closed");
        assert!(unlabel < opened && opened < closed, "{log}");
        assert_eq!(log.matches("block.close").count(), 1, "{log}");
        assert!(worktree.is_dir(), "the worktree is kept");

        // Rex now holds the new agent block beside the user's: a further relaunch finds it
        // running and refuses, and never splits again.
        let agent_blocks = |entries: &[(&str, &str)]| {
            let blocks = entries
                .iter()
                .map(|(id, label)| serde_json::json!({"block_id": id, "label": label, "window_id": "window:w"}))
                .collect::<Vec<_>>();
            fs::write(
                root.join("blocks.json"),
                serde_json::json!({ "blocks": blocks }).to_string(),
            )
            .expect("blocks");
        };
        agent_blocks(&[("block:x", "dev server"), ("block:c", &agent)]);
        rex_reports(&root, &[], "login", Some(&worktree));
        fs::write(root.join("rex.log"), "").expect("log");
        assert_eq!(
            host.agent_pane(STUB_TAB, &agent),
            Ok("session:stub/block:c".into())
        );
        let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect_err("the new agent runs");
        assert!(
            error.to_string().contains(&format!("{agent} still runs")),
            "{error}"
        );
        assert!(!rex_log(&root).contains("new_split"), "{}", rex_log(&root));
        agent_blocks(&[("block:b", &agent), ("block:x", "dev server")]);
        rex_reports(&root, &[], "", None);

        // The new block does not open: nothing closes, the label goes back, and the relaunch
        // fails without touching the record.
        fs::write(root.join("split-fails"), "").expect("marker");
        fs::write(root.join("rex.log"), "").expect("log");
        let before = state.get(id).unwrap().dispatch.clone();
        let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect_err("refused");
        assert!(error.to_string().contains("server busy"), "{error}");
        let log = rex_log(&root);
        assert!(
            !log.contains("block.close") && !log.contains("session kill"),
            "{log}"
        );
        let restore = log
            .lines()
            .rfind(|line| line.contains("session.set_block_label"))
            .expect("relabelled");
        assert!(
            restore.contains(&format!("\"label\":\"{agent}\"")),
            "{restore}"
        );
        assert_eq!(state.get(id).unwrap().dispatch, before);
        fs::remove_file(root.join("split-fails")).expect("marker");

        // Rex says the split worked but its answer names no block: a new agent may run under
        // the label, so the dead block keeps its non-agent label, nothing closes, and the
        // relaunch fails without touching the record.
        fs::write(root.join("split-unreadable"), "").expect("marker");
        fs::write(root.join("rex.log"), "").expect("log");
        let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect_err("refused");
        assert!(error.to_string().contains("may have opened"), "{error}");
        let log = rex_log(&root);
        assert!(
            !log.contains("block.close") && !log.contains("session kill"),
            "{log}"
        );
        let last_label = log
            .lines()
            .rfind(|line| line.contains("session.set_block_label"))
            .expect("unlabelled");
        assert!(
            last_label.contains("\"label\":\"exited agent\""),
            "{last_label}"
        );
        assert_eq!(state.get(id).unwrap().dispatch, before);
        fs::remove_file(root.join("split-unreadable")).expect("marker");

        // The dead block does not close: the new agent runs, and the launch says what stayed.
        fs::write(root.join("close-fails"), "").expect("marker");
        let result = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect("relaunch");
        assert_eq!(result.record.session, STUB_TAB);
        let warning = result.warning.expect("a note");
        assert!(
            warning.contains("session:stub/block:b stays open"),
            "{warning}"
        );

        // The dead block stayed, relabelled: only the new block is the agent, so a further
        // relaunch finds it running and refuses, and never splits again.
        agent_blocks(&[
            ("block:b", "exited agent"),
            ("block:x", "dev server"),
            ("block:c", &agent),
        ]);
        rex_reports(&root, &[], "login", Some(&worktree));
        fs::write(root.join("rex.log"), "").expect("log");
        assert_eq!(
            host.agent_pane(STUB_TAB, &agent),
            Ok("session:stub/block:c".into())
        );
        let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect_err("the new agent runs");
        assert!(
            error.to_string().contains(&format!("{agent} still runs")),
            "{error}"
        );
        assert!(!rex_log(&root).contains("new_split"), "{}", rex_log(&root));
        assert!(!rex_log(&root).contains("block:b"), "{}", rex_log(&root));
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_rex_relaunch_adds_an_agent_block_when_its_own_was_closed_and_only_shells_are_left() {
        let (path, profiles) = profiles();
        let (mut state, id, mut host, root, _) = rex_dispatched("closed", &profiles);
        let number = state.get(id).and_then(|task| task.number).expect("number");
        let agent = format!("t{number}-implementer");
        let worktree = PathBuf::from(&state.get(id).unwrap().dispatch.clone().unwrap().worktree);
        let blocks = |entries: &[(&str, &str)]| {
            let blocks = entries
                .iter()
                .map(|(id, label)| serde_json::json!({"block_id": id, "label": label, "window_id": "window:w"}))
                .collect::<Vec<_>>();
            fs::write(
                root.join("blocks.json"),
                serde_json::json!({ "blocks": blocks }).to_string(),
            )
            .expect("blocks");
        };
        let runs = |block: &str, foreground: &str| {
            let process = if foreground.is_empty() {
                serde_json::json!({"last_exit": {"code": 0}, "child": null, "foreground": null})
            } else {
                serde_json::json!({"last_exit": null, "foreground": {"pid": 7, "name": foreground, "argv0": foreground, "cwd": "/"}})
            };
            fs::write(
                root.join(format!("process-{block}.json")),
                process.to_string(),
            )
            .expect("process");
        };

        // The agent's block was closed; the user's split holds a shell in their home, another
        // an exited program. Nothing could be the agent: it is gone.
        blocks(&[("block:x", "zsh"), ("block:y", "")]);
        // A bare shell as Rex reports it: its `login` wrapper is the block's own program.
        fs::write(
            root.join("process-block:x.json"),
            serde_json::json!({
                "last_exit": null,
                "child": {"pid": 3, "name": "login"},
                "ancestors": [{"pid": 3, "name": "login"}],
                "foreground": {"pid": 6, "name": "zsh", "argv0": "-zsh", "cwd": "/Users/u"},
            })
            .to_string(),
        )
        .expect("process");
        runs("block:y", "");
        let task = state.get(id).expect("task").clone();
        let (route, _) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert_eq!(
            route,
            StartRoute::AgentGone {
                assignee: "implementer".into()
            }
        );

        // A relaunch opens one new agent block in the same session and touches nothing else.
        let before = task.dispatch.clone().expect("record");
        fs::write(root.join("rex.log"), "").expect("log");
        let result = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect("relaunch");
        assert_eq!(result.record.session, before.session, "the session is kept");
        assert_eq!(result.record.worktree, before.worktree);
        assert_eq!(result.warning, None);
        let log = rex_log(&root);
        assert_eq!(log.matches("session.new_split").count(), 1, "{log}");
        let split = log
            .lines()
            .find(|line| line.contains("session.new_split"))
            .expect("a new block");
        assert!(split.contains("\"session_id\":\"session:stub\""), "{split}");
        assert!(split.contains("\"anchor_id\":\"block:x\""), "{split}");
        assert!(split.contains(&format!("\"label\":\"{agent}\"")), "{split}");
        assert!(
            split.contains(&format!("\"cwd\":\"{}\"", worktree.display())),
            "{split}"
        );
        for untouched in [
            "block.close",
            "set_block_label",
            "session kill",
            "session.create",
            "write",
        ] {
            assert!(!log.contains(untouched), "{untouched}: {log}");
        }

        // The new agent block runs: a further relaunch refuses by its name and never splits.
        blocks(&[("block:x", "zsh"), ("block:y", ""), ("block:c", &agent)]);
        runs("block:c", "login");
        fs::write(root.join("rex.log"), "").expect("log");
        let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect_err("the new agent runs");
        assert!(
            error.to_string().contains(&format!("{agent} still runs")),
            "{error}"
        );
        assert!(!rex_log(&root).contains("new_split"), "{}", rex_log(&root));

        // A Rex answer naming no block: one may run, so the relaunch fails, records nothing,
        // and closes nothing.
        blocks(&[("block:x", "zsh")]);
        fs::write(root.join("split-unreadable"), "").expect("marker");
        fs::write(root.join("rex.log"), "").expect("log");
        let before = state.get(id).unwrap().dispatch.clone();
        let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect_err("refused");
        assert!(error.to_string().contains("may have opened"), "{error}");
        assert!(
            !rex_log(&root).contains("block.close"),
            "{}",
            rex_log(&root)
        );
        assert_eq!(state.get(id).unwrap().dispatch, before);
        fs::remove_file(root.join("split-unreadable")).expect("marker");

        // A block running something else may be the agent renamed: the start is plain, and a
        // relaunch refuses naming that block and its program, launching nothing.
        blocks(&[("block:x", "zsh"), ("block:z", "scratch")]);
        runs("block:z", "sleep");
        let task = state.get(id).expect("task").clone();
        let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert_eq!(route, StartRoute::Plain);
        assert!(matches!(check, AgentCheck::Unreachable { .. }), "{check:?}");
        fs::write(root.join("rex.log"), "").expect("log");
        let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect_err("refused");
        let said = error.to_string();
        assert!(said.contains("block scratch runs sleep"), "{said}");
        assert!(said.contains("close that block to relaunch"), "{said}");
        let log = rex_log(&root);
        for untouched in ["new_split", "block.close", "session kill", "session.create"] {
            assert!(!log.contains(untouched), "{untouched}: {log}");
        }

        // A renamed block whose shell sits over another program (an agent that spawned a
        // shell, or the launcher's login shell): the block's own program may be the agent, so
        // the start is plain and a relaunch refuses naming it.
        let login = serde_json::json!({"pid": 3, "name": "login"});
        let claude = serde_json::json!({"pid": 4, "name": "claude"});
        for (process, program) in [
            // An agent that spawned a shell, under Rex's login wrapper.
            (
                serde_json::json!({
                    "child": login, "ancestors": [login, claude],
                    "foreground": {"pid": 6, "name": "zsh", "argv0": "zsh", "cwd": "/"},
                }),
                "claude",
            ),
            // The same, as a Rex that names only the block's own program reports it.
            (
                serde_json::json!({
                    "child": claude, "foreground": {"pid": 6, "name": "zsh", "cwd": "/"},
                }),
                "claude",
            ),
            // The launcher's login shell, the moment before it starts the agent.
            (
                serde_json::json!({
                    "child": login, "ancestors": [login],
                    "foreground": {"pid": 6, "name": "zsh", "argv0": "/bin/zsh", "cwd": "/"},
                }),
                "zsh",
            ),
        ] {
            blocks(&[("block:x", "zsh"), ("block:z", "renamed")]);
            fs::write(root.join("process-block:z.json"), process.to_string()).expect("process");
            let task = state.get(id).expect("task").clone();
            let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
            assert_eq!(route, StartRoute::Plain, "{program}");
            assert!(matches!(check, AgentCheck::Unreachable { .. }), "{check:?}");
            fs::write(root.join("rex.log"), "").expect("log");
            let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
                .expect_err("refused");
            assert!(
                error
                    .to_string()
                    .contains(&format!("block renamed runs {program}")),
                "{error}"
            );
            assert!(!rex_log(&root).contains("new_split"), "{}", rex_log(&root));
        }

        // Rex cannot say what a leftover block runs: it may be the agent, so nothing launches.
        blocks(&[("block:x", "zsh"), ("block:z", "unknown")]);
        fs::write(root.join("process-block:z.json"), "not json").expect("process");
        let task = state.get(id).expect("task").clone();
        let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert_eq!(route, StartRoute::Plain);
        assert!(matches!(check, AgentCheck::Unreachable { .. }), "{check:?}");
        fs::write(root.join("rex.log"), "").expect("log");
        run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect_err("refused");
        let log = rex_log(&root);
        assert!(
            !log.contains("new_split") && !log.contains("new_window"),
            "{log}"
        );

        // A tab with no block left is gone: a relaunch opens a new tab in the same session.
        blocks(&[]);
        let task = state.get(id).expect("task").clone();
        let (route, _) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert!(matches!(route, StartRoute::AgentGone { .. }), "{route:?}");
        fs::write(root.join("rex.log"), "").expect("log");
        run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host).expect("relaunch");
        let log = rex_log(&root);
        assert!(log.contains("session.new_window"), "{log}");
        assert!(!log.contains("session.create"), "{log}");
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    /// Point the stub's blocks at `entries` (`(block, label, window)`) and its session at
    /// `windows`.
    #[cfg(unix)]
    fn rex_layout(root: &Path, windows: &[&str], entries: &[(&str, &str, &str)]) {
        let blocks = entries
            .iter()
            .map(|(id, label, window)| {
                serde_json::json!({"block_id": id, "label": label, "window_id": window})
            })
            .collect::<Vec<_>>();
        fs::write(
            root.join("blocks.json"),
            serde_json::json!({ "blocks": blocks }).to_string(),
        )
        .expect("blocks");
        let windows = windows
            .iter()
            .map(|window| serde_json::json!({ "window_id": window }))
            .collect::<Vec<_>>();
        fs::write(
            root.join("windows.json"),
            serde_json::json!({ "windows": windows }).to_string(),
        )
        .expect("windows");
    }

    /// What `block`'s `process` answers in the stub: `foreground` as the block's own program, or
    /// nothing (an exited program) when empty.
    #[cfg(unix)]
    fn rex_block_runs(root: &Path, block: &str, foreground: &str) {
        let process = if foreground.is_empty() {
            serde_json::json!({"last_exit": {"code": 0}, "child": null, "foreground": null})
        } else {
            let program =
                serde_json::json!({"pid": 7, "name": foreground, "argv0": foreground, "cwd": "/"});
            serde_json::json!({"last_exit": null, "child": program, "foreground": program})
        };
        fs::write(
            root.join(format!("process-{block}.json")),
            process.to_string(),
        )
        .expect("process");
    }

    #[cfg(unix)]
    #[test]
    fn a_rex_tab_is_judged_by_its_own_blocks_never_the_rest_of_the_session() {
        let (path, profiles) = profiles();
        let (mut state, id, mut host, root, _) = rex_dispatched("tab-scope", &profiles);
        let number = state.get(id).and_then(|task| task.number).expect("number");
        let agent = format!("t{number}-implementer");
        // The user's own tab runs a dev server; the task's tab holds only a shell, its agent
        // block closed.
        rex_layout(
            &root,
            &["window:mine", "window:w"],
            &[
                ("block:dev", "dev server", "window:mine"),
                ("block:x", "zsh", "window:w"),
            ],
        );
        rex_block_runs(&root, "block:dev", "node");
        rex_block_runs(&root, "block:x", "-zsh");
        let task = state.get(id).expect("task").clone();
        let (route, _) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert!(matches!(route, StartRoute::AgentGone { .. }), "{route:?}");
        fs::write(root.join("rex.log"), "").expect("log");
        let result = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect("relaunch");
        assert_eq!(result.record.session, STUB_TAB);
        let log = rex_log(&root);
        let split = log
            .lines()
            .find(|line| line.contains("session.new_split"))
            .expect("a new block in the tab");
        assert!(split.contains("\"anchor_id\":\"block:x\""), "{split}");
        assert!(
            !log.contains("block:dev"),
            "the user's tab is never asked: {log}"
        );

        // The agent's block in the user's other tab is not this tab's agent either.
        rex_layout(
            &root,
            &["window:mine", "window:w"],
            &[
                ("block:old", &agent, "window:mine"),
                ("block:x", "zsh", "window:w"),
            ],
        );
        assert!(matches!(
            host.agent_pane(STUB_TAB, &agent),
            Err(RootPaneError::WorkspaceGone(_))
        ));
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_closed_rex_tab_reopens_in_its_session_and_a_closed_session_in_the_one_tsk_runs_in() {
        let (path, profiles) = profiles();
        let (mut state, id, mut host, root, _) = rex_dispatched("tab-gone", &profiles);
        let task = state.get(id).expect("task").clone();

        // The tab was closed; its session is open: gone, and a relaunch opens a new tab there.
        rex_layout(
            &root,
            &["window:mine"],
            &[("block:dev", "dev", "window:mine")],
        );
        rex_block_runs(&root, "block:dev", "node");
        let (route, _) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert!(matches!(route, StartRoute::AgentGone { .. }), "{route:?}");
        let mut elsewhere = host.clone().in_rex_session(Some("session:here".into()));
        fs::write(root.join("rex.log"), "").expect("log");
        let result = run_with_host(
            &mut state,
            id,
            &profiles,
            true,
            HostKind::Rex,
            &mut elsewhere,
        )
        .expect("relaunch");
        assert_eq!(
            result.record.session, STUB_TAB,
            "back in the recorded session"
        );
        let log = rex_log(&root);
        let window = log
            .lines()
            .find(|line| line.contains("session.new_window"))
            .expect("a new tab");
        assert!(
            window.contains("\"session_id\":\"session:stub\""),
            "{window}"
        );
        assert!(
            !log.contains("block:dev") && !log.contains("session kill"),
            "{log}"
        );

        // The whole session is gone: the new tab opens in the session tsk runs in.
        fs::write(root.join("gone"), "").expect("gone");
        let task = state.get(id).expect("task").clone();
        let (route, _) = start_route_checked(&task, "you", HostKind::Rex, &mut elsewhere);
        assert!(matches!(route, StartRoute::AgentGone { .. }), "{route:?}");
        fs::write(root.join("rex.log"), "").expect("log");
        let result = run_with_host(
            &mut state,
            id,
            &profiles,
            true,
            HostKind::Rex,
            &mut elsewhere,
        )
        .expect("relaunch");
        assert_eq!(result.record.session, "session:here/window:w");
        let window = rex_log(&root)
            .lines()
            .find(|line| line.contains("session.new_window"))
            .map(str::to_string)
            .expect("a new tab");
        assert!(
            window.contains("\"session_id\":\"session:here\""),
            "{window}"
        );

        // Outside Rex there is no session to open it in: refused, nothing opens.
        let mut nowhere = host.clone().in_rex_session(None);
        fs::write(root.join("rex.log"), "").expect("log");
        let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut nowhere)
            .expect_err("refused");
        assert!(error.to_string().contains("no Rex session"), "{error}");
        assert!(!rex_log(&root).contains("new_window"), "{}", rex_log(&root));
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_moved_rex_tab_is_followed_for_liveness_reply_relaunch_and_cleanup() {
        let (path, profiles) = profiles();
        let (mut state, id, mut host, root, project) = rex_dispatched("moved", &profiles);
        let number = state.get(id).and_then(|task| task.number).expect("number");
        let task = state.get(id).expect("task").clone();
        rex_move_tab(&root);

        // Liveness and a reply reach the agent in the session the tab moved to.
        rex_reports(&root, &["working"], "2.1.318", None);
        let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert_eq!(route, StartRoute::Plain);
        assert!(
            matches!(&check, AgentCheck::Running { pane, name: Some(_), .. } if pane == "session:there/block:b"),
            "{check:?}"
        );
        fs::write(root.join("rex.log"), "").expect("log");
        let delivery = deliver_reply(&task, &check, "unblocked", Some("yes"), &mut host);
        assert_eq!(delivery, Some(Delivery::Sent));
        let log = rex_log(&root);
        assert!(
            log.contains("send-key -s session:there -b block:b enter"),
            "{log}"
        );

        // The agent still runs there: a relaunch refuses and opens nothing.
        rex_reports(&root, &[], "login", None);
        fs::write(root.join("rex.log"), "").expect("log");
        let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect_err("refused");
        assert!(
            error.to_string().contains(&format!(
                "t{number}-implementer still runs in rex tab {STUB_TAB}"
            )),
            "{error}"
        );
        let log = rex_log(&root);
        assert!(
            !log.contains("new_window") && !log.contains("new_split"),
            "{log}"
        );
        assert_eq!(
            state.get(id).unwrap().dispatch.as_ref().unwrap().session,
            STUB_TAB,
            "the record keeps the session the tab opened in"
        );

        // Cleanup closes the tab where it is now, then removes the worktree.
        let worktree = PathBuf::from(&state.get(id).unwrap().dispatch.clone().unwrap().worktree);
        fs::write(root.join("rex.log"), "").expect("log");
        clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect("clean");
        let log = rex_log(&root);
        assert!(
            log.contains(
                "session.close_window {\"session_id\":\"session:there\",\"window_id\":\"window:w\"}"
            ),
            "{log}"
        );
        assert!(!worktree.exists());
        assert!(project.exists());
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_rex_tab_that_moves_while_it_closes_is_looked_up_again_before_cleanup_goes_on() {
        let (path, profiles) = profiles();
        let (mut state, id, mut host, root, _) = rex_dispatched("close-moves", &profiles);
        let worktree = PathBuf::from(&state.get(id).unwrap().dispatch.clone().unwrap().worktree);
        // The tab is in its session when looked up, and moves before the close lands.
        fs::write(root.join("close-moves"), "").expect("moves");
        fs::write(
            root.join("resolve.json"),
            serde_json::json!({"results": [{"query": "window:w", "status": "resolved", "target": {
                "kind": "window", "session_id": "session:there", "window_id": "window:w",
            }}]})
            .to_string(),
        )
        .expect("resolve");
        fs::write(root.join("rex.log"), "").expect("log");
        clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect("clean");
        let closes = rex_log(&root)
            .lines()
            .filter(|line| line.contains("session.close_window"))
            .map(str::to_string)
            .collect::<Vec<_>>();
        assert_eq!(closes.len(), 2, "{closes:?}");
        assert!(closes[0].contains("session:stub"), "{closes:?}");
        assert!(closes[1].contains("session:there"), "{closes:?}");
        assert!(!worktree.exists());

        // A tab Rex cannot find after a close that found nothing is closed.
        let (mut state, id, mut host, root2, _) = rex_dispatched("close-gone", &profiles);
        fs::write(root2.join("close-moves"), "").expect("moves");
        clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect("clean");
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(root2).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_rex_lookup_never_reads_a_moved_tab_as_gone() {
        let (path, profiles) = profiles();
        for (case, answer) in [
            ("empty", "{}".to_string()),
            (
                "ambiguous",
                r#"{"results":[{"query":"window:w","status":"ambiguous"}]}"#.to_string(),
            ),
            (
                "unknown",
                r#"{"results":[{"query":"window:w","status":"maybe"}]}"#.to_string(),
            ),
            (
                "other-window",
                r#"{"results":[{"query":"window:w","status":"resolved","target":{"kind":"window","session_id":"session:there","window_id":"window:x"}}]}"#
                    .to_string(),
            ),
            ("not-json", "not json".to_string()),
            (
                "other-query",
                r#"{"results":[{"query":"window:x","status":"not_found"}]}"#.to_string(),
            ),
            (
                "no-query",
                r#"{"results":[{"status":"not_found"}]}"#.to_string(),
            ),
            (
                "bare-session",
                r#"{"results":[{"query":"window:w","status":"resolved","target":{"kind":"window","session_id":"session:","window_id":"window:w"}}]}"#
                    .to_string(),
            ),
        ] {
            let (mut state, id, mut host, root, _) = rex_dispatched(case, &profiles);
            let worktree =
                PathBuf::from(&state.get(id).unwrap().dispatch.clone().unwrap().worktree);
            rex_move_tab(&root);
            fs::write(root.join("resolve.json"), answer).expect("resolve");
            // The agent exited, so a tab read as gone would relaunch it.
            rex_reports(&root, &[], "", None);
            let task = state.get(id).expect("task").clone();
            let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
            assert_eq!(route, StartRoute::Plain, "{case}");
            assert!(matches!(check, AgentCheck::Unreachable { .. }), "{case}: {check:?}");
            fs::write(root.join("rex.log"), "").expect("log");
            assert!(
                run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host).is_err(),
                "{case}"
            );
            assert!(!rex_log(&root).contains("new_window"), "{case}");
            let error = clean_with_host(&mut state, id, HostKind::Rex, &mut host)
                .expect_err("refused");
            assert!(matches!(error, CleanupError::Host(_)), "{case}: {error:?}");
            assert!(worktree.exists(), "{case}: the worktree stays");
            assert!(!rex_log(&root).contains("close_window"), "{case}");
            fs::remove_dir_all(root).expect("cleanup");
        }
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_rex_without_target_resolve_finds_a_moved_tab_session_by_session() {
        let (path, profiles) = profiles();
        let (state, id, mut host, root, _) = rex_dispatched("listing", &profiles);
        let task = state.get(id).expect("task").clone();
        rex_move_tab(&root);
        fs::remove_file(root.join("resolve.json")).expect("rm");
        fs::write(root.join("resolve-missing"), "").expect("old rex");
        fs::write(
            root.join("sessions.json"),
            r#"{"sessions":[{"session_id":"session:stub"},{"session_id":"session:there"}]}"#,
        )
        .expect("sessions");
        rex_reports(&root, &["idle"], "2.1.318", None);
        let (_, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert!(
            matches!(&check, AgentCheck::Running { pane, .. } if pane == "session:there/block:b"),
            "{check:?}"
        );

        // A session list Rex cannot read is never an empty server.
        fs::write(root.join("sessions.json"), "{}").expect("sessions");
        let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert_eq!(route, StartRoute::Plain);
        assert!(matches!(check, AgentCheck::Unreachable { .. }), "{check:?}");

        // Nothing holds the tab in any listed session: gone.
        fs::write(
            root.join("sessions.json"),
            r#"{"sessions":[{"session_id":"session:stub"}]}"#,
        )
        .expect("sessions");
        let (route, _) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert!(matches!(route, StartRoute::AgentGone { .. }), "{route:?}");
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_rex_launch_taken_back_closes_its_tab_where_it_moved() {
        let (_, project) = rex_repo("rollback-moved");
        let root = project.parent().expect("root").to_path_buf();
        let stub = rex_stub(&root, "t1-implementer");
        let mut host = SystemDispatchHost::in_state_dir(root.join("state"))
            .on(HostKind::Rex)
            .with_rex(&stub)
            .in_rex_session(Some("session:stub".into()));
        let created = host
            .create_worktree(&project, "tsk/t1-moved", Some("main"), "t1-implementer")
            .expect("worktree");
        let (tab, _) = host
            .open_agent_session(None, "t1-implementer", &created.path, &["true".into()])
            .map_err(|error| format!("{error:?}"))
            .expect("tab");
        assert_eq!(tab.as_str(), STUB_TAB);
        rex_move_tab(&root);
        fs::write(root.join("rex.log"), "").expect("log");
        host.remove_host_worktree(&tab).expect("taken back");
        let log = rex_log(&root);
        assert!(
            log.contains(
                "session.close_window {\"session_id\":\"session:there\",\"window_id\":\"window:w\"}"
            ),
            "{log}"
        );
        assert!(!created.path.exists());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_rex_terminal_with_only_rex_block_dispatches_into_the_session_holding_that_block() {
        let (path, profiles) = profiles();
        let resolved = |root: &Path| {
            fs::write(
                root.join("resolve.json"),
                serde_json::json!({"results": [{"query": "block:me", "status": "resolved", "target": {
                    "kind": "block", "session_id": "session:mine", "window_id": "window:mine",
                    "block_id": "block:me",
                }}]})
                .to_string(),
            )
            .expect("resolve");
        };
        let here = |session: Option<&str>| rex::RexHere {
            block: Some("block:me".into()),
            session: session.map(str::to_string),
        };
        let (state, id, _, root, _) =
            rex_dispatched_from("rex-block", &profiles, here(None), resolved)
                .map_err(|(error, _)| error.to_string())
                .expect("dispatch");
        let record = state.get(id).unwrap().dispatch.clone().unwrap();
        assert_eq!(record.session, "session:mine/window:w");
        let log = rex_log(&root);
        let window = log
            .lines()
            .find(|line| line.contains("session.new_window"))
            .expect("a new tab");
        assert!(
            window.contains("\"session_id\":\"session:mine\""),
            "{window}"
        );
        assert!(log.contains("target.resolve"), "{log}");
        fs::remove_dir_all(root).expect("cleanup");

        // REX_BLOCK wins over a stale REX_SESSION.
        let (state, id, _, root, _) = rex_dispatched_from(
            "rex-block-stale",
            &profiles,
            here(Some("session:stale")),
            resolved,
        )
        .map_err(|(error, _)| error.to_string())
        .expect("dispatch");
        assert_eq!(
            state.get(id).unwrap().dispatch.as_ref().unwrap().session,
            "session:mine/window:w"
        );
        fs::remove_dir_all(root).expect("cleanup");

        // A block Rex no longer has refuses, even with REX_SESSION set, and leaves no worktree.
        let Err((error, root)) = rex_dispatched_from(
            "rex-block-dead",
            &profiles,
            here(Some("session:stale")),
            |_| {},
        ) else {
            panic!("a dead REX_BLOCK dispatched");
        };
        assert!(error.to_string().contains("no longer open"), "{error}");
        let log = rex_log(&root);
        assert!(!log.contains("new_window"), "{log}");
        let worktrees = Command::new("git")
            .arg("-C")
            .arg(root.join("repo"))
            .args(["worktree", "list", "--porcelain"])
            .output()
            .expect("git");
        assert_eq!(
            String::from_utf8_lossy(&worktrees.stdout)
                .matches("worktree ")
                .count(),
            1,
            "only the project's own checkout"
        );
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_rex_window_list_that_names_no_tab_is_never_a_gone_tab() {
        let (path, profiles) = profiles();
        let (mut state, id, mut host, root, _) = rex_dispatched("windows-unreadable", &profiles);
        // The agent exited, so a readable answer would relaunch it.
        rex_reports(&root, &[], "", None);
        for answer in [
            r#"{}"#,
            r#"{"windows":{}}"#,
            r#"{"windows":[{"label":"t1"}]}"#,
        ] {
            fs::write(root.join("windows.json"), answer).expect("windows");
            let task = state.get(id).expect("task").clone();
            let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
            assert_eq!(route, StartRoute::Plain, "{answer}");
            assert!(
                matches!(check, AgentCheck::Unreachable { .. }),
                "{answer}: {check:?}"
            );
            fs::write(root.join("rex.log"), "").expect("log");
            let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
                .expect_err("refused");
            assert!(error.to_string().contains("no readable windows"), "{error}");
            let log = rex_log(&root);
            assert!(
                !log.contains("new_window") && !log.contains("new_split"),
                "{answer}: {log}"
            );
            // Cleanup cannot tell whether the tab is open either.
            assert!(rex::workspace_exists(&root.join("rex"), STUB_TAB).is_err());
        }
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_rex_block_list_that_names_no_block_is_never_an_empty_session() {
        let (path, profiles) = profiles();
        let (mut state, id, mut host, root, _) = rex_dispatched("blocks-unreadable", &profiles);
        let number = state.get(id).and_then(|task| task.number).expect("number");
        let readable = fs::read_to_string(root.join("blocks.json")).expect("blocks");
        // A reply checked while the list was readable.
        rex_reports(&root, &["idle"], "2.1.318", None);
        let task = state.get(id).expect("task").clone();
        let (_, running) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert!(matches!(running, AgentCheck::Running { .. }), "{running:?}");
        // The agent exited, so a readable empty or bare tab would relaunch it.
        rex_reports(&root, &[], "", None);
        let legacy = |state: &mut DomainState| {
            let mut record = state
                .get(id)
                .and_then(|task| task.dispatch.clone())
                .expect("record");
            record.session = "session:stub".into();
            state.record_dispatch(id, record).expect("legacy record");
        };
        let mut legacy_state = state.clone();
        legacy(&mut legacy_state);
        let worktree = PathBuf::from(&state.get(id).unwrap().dispatch.clone().unwrap().worktree);
        for answer in [
            r#"{}"#.to_string(),
            r#"{"blocks":{}}"#.to_string(),
            format!(r#"{{"blocks":[{{"label":"t{number}-implementer","window_id":"window:w"}}]}}"#),
        ] {
            fs::write(root.join("blocks.json"), &answer).expect("blocks");
            for state in [&mut state, &mut legacy_state] {
                let task = state.get(id).expect("task").clone();
                let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
                assert_eq!(route, StartRoute::Plain, "{answer}");
                assert!(
                    matches!(check, AgentCheck::Unreachable { .. }),
                    "{answer}: {check:?}"
                );
                fs::write(root.join("rex.log"), "").expect("log");
                let error = run_with_host(state, id, &profiles, true, HostKind::Rex, &mut host)
                    .expect_err("refused");
                assert!(error.to_string().contains("no readable blocks"), "{error}");
                let log = rex_log(&root);
                assert!(
                    !log.contains("new_window")
                        && !log.contains("new_split")
                        && !log.contains("session.create"),
                    "{answer}: {log}"
                );
                // A reply is not typed into a session whose blocks cannot be read.
                let delivery = deliver_reply(&task, &running, "unblocked", Some("yes"), &mut host);
                assert!(
                    matches!(&delivery, Some(Delivery::Unreachable(_))),
                    "{answer}: {delivery:?}"
                );
                assert!(!rex_log(&root).contains("block.event"), "{answer}");
            }
            // Cleanup of a dispatch from before tabs cannot tell what the session holds: it
            // refuses before the worktree, and the session stays.
            fs::write(root.join("rex.log"), "").expect("log");
            let error = clean_with_host(&mut legacy_state, id, HostKind::Rex, &mut host)
                .expect_err("refused");
            assert!(error.to_string().contains("no readable blocks"), "{error}");
            assert!(!rex_log(&root).contains("session kill"), "{answer}");
            assert!(worktree.exists(), "{answer}: the worktree stays");
            assert!(rex::workspace_exists(&root.join("rex"), "session:stub").is_err());
        }
        // An empty list stays a readable, empty session.
        fs::write(root.join("blocks.json"), r#"{"blocks":[]}"#).expect("blocks");
        let task = legacy_state.get(id).expect("task").clone();
        let (route, _) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert!(matches!(route, StartRoute::AgentGone { .. }), "{route:?}");
        fs::write(root.join("blocks.json"), readable).expect("blocks");
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_rex_process_reply_that_names_no_program_or_exit_is_never_an_exited_agent() {
        let (path, profiles) = profiles();
        let (mut state, id, mut host, root, _) = rex_dispatched("process-unreadable", &profiles);
        for answer in ["{}", "null"] {
            fs::write(root.join("process.json"), answer).expect("process");
            let task = state.get(id).expect("task").clone();
            let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
            assert_eq!(route, StartRoute::Plain, "{answer}");
            assert!(
                matches!(check, AgentCheck::Unreachable { .. }),
                "{answer}: {check:?}"
            );
            fs::write(root.join("rex.log"), "").expect("log");
            let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
                .expect_err("refused");
            assert!(
                error.to_string().contains("no readable program or exit"),
                "{answer}: {error}"
            );
            let log = rex_log(&root);
            assert!(
                !log.contains("new_split")
                    && !log.contains("new_window")
                    && !log.contains("block.close")
                    && !log.contains("set_block_label"),
                "{answer}: {log}"
            );
        }
        // Rex's answer for a block whose program was killed: no program, its last exit.
        fs::write(
            root.join("process.json"),
            r#"{"last_exit":{"exit_code":-1,"error":"signal: terminated"},"home":"/home/u"}"#,
        )
        .expect("process");
        let task = state.get(id).expect("task").clone();
        let (route, _) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert!(matches!(route, StartRoute::AgentGone { .. }), "{route:?}");
        fs::write(root.join("rex.log"), "").expect("log");
        let result = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect("relaunch");
        assert_eq!(result.record.session, STUB_TAB);
        let log = rex_log(&root);
        assert!(log.contains("session.new_split"), "{log}");
        assert!(
            log.contains("block.close {\"block_id\":\"block:b\",\"session_id\":\"session:stub\"}"),
            "{log}"
        );
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_rex_block_that_names_no_tab_is_never_dropped_from_a_recorded_tab() {
        let (path, profiles) = profiles();
        let (mut state, id, mut host, root, _) = rex_dispatched("block-no-tab", &profiles);
        let number = state.get(id).and_then(|task| task.number).expect("number");
        // The agent exited, so a tab read as empty or bare would get a new agent.
        rex_reports(&root, &[], "", None);
        for answer in [
            serde_json::json!({"blocks": [
                {"block_id": "block:b", "label": format!("t{number}-implementer")},
            ]}),
            serde_json::json!({"blocks": [
                {"block_id": "block:b", "label": format!("t{number}-implementer"), "window_id": null},
            ]}),
            serde_json::json!({"blocks": [
                {"block_id": "block:x", "label": "dev server", "window_id": "window:w"},
                {"block_id": "block:b", "label": format!("t{number}-implementer"), "window_id": 7},
            ]}),
        ] {
            fs::write(root.join("blocks.json"), answer.to_string()).expect("blocks");
            fs::write(root.join("rex.log"), "").expect("log");
            let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
                .expect_err("refused");
            assert!(
                error.to_string().contains("no readable tab"),
                "{answer}: {error}"
            );
            let log = rex_log(&root);
            assert!(
                !log.contains("new_split")
                    && !log.contains("new_window")
                    && !log.contains("block.close"),
                "{answer}: {log}"
            );
        }
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    /// A second assigned task in the project of `id`, numbered, ready to dispatch.
    #[cfg(unix)]
    fn another_rex_task(state: &mut DomainState, project: &Path) -> Uuid {
        let id = state
            .create_assigned(
                "Second",
                None,
                TaskScope::Project {
                    path: project.to_string_lossy().into_owned(),
                },
                ProvenanceOrigin::Manual,
                None,
                Some("implementer".into()),
            )
            .expect("task");
        state.assign_numbers_for_persistence();
        id
    }

    #[cfg(unix)]
    #[test]
    fn a_new_tab_rex_names_without_a_block_closes_and_records_nothing() {
        let (path, profiles) = profiles();
        let (mut state, _, mut host, root, project) = rex_dispatched("no-block", &profiles);
        let id = another_rex_task(&mut state, &project);
        fs::write(root.join("window-no-block"), "").expect("marker");
        fs::write(root.join("rex.log"), "").expect("log");
        let error = run_with_host_base(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Rex,
            Some("main"),
            &mut host,
        )
        .expect_err("no agent block");
        assert!(error.to_string().contains("returned no block"), "{error}");
        let log = rex_log(&root);
        assert!(log.contains(STUB_TAB_CLOSE), "the tab closes again: {log}");
        assert!(!log.contains("session kill"), "{log}");
        assert!(!log.contains("set_block_label"), "{log}");
        assert_eq!(state.get(id).unwrap().dispatch, None, "nothing recorded");
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_rex_tab_moving_during_a_relaunch_check_never_gets_a_second_agent() {
        let (path, profiles) = profiles();
        let (mut state, id, mut host, root, _) = rex_dispatched("relaunch-moves", &profiles);
        let number = state.get(id).and_then(|task| task.number).expect("number");
        // The agent block is found in its session; the tab moves before its program is read.
        fs::write(
            root.join("resolve.json"),
            serde_json::json!({"results": [{"query": "window:w", "status": "resolved", "target": {
                "kind": "window", "session_id": "session:there", "window_id": "window:w",
            }}]})
            .to_string(),
        )
        .expect("resolve");
        rex_reports(&root, &[], "login", None);
        fs::write(root.join("process-moves"), "").expect("moves");
        fs::write(root.join("rex.log"), "").expect("log");
        let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect_err("refused");
        assert!(
            error
                .to_string()
                .contains(&format!("t{number}-implementer still runs in rex tab")),
            "{error}"
        );
        let log = rex_log(&root);
        assert!(
            log.contains("block call -s session:there -b block:b process"),
            "read again where it moved: {log}"
        );
        assert!(
            !log.contains("new_window") && !log.contains("new_split") && !log.contains("write"),
            "{log}"
        );
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_new_rex_tab_never_opens_beside_the_recorded_tab_while_it_holds_a_block() {
        let (path, profiles) = profiles();
        let (_, _, _, root, _) = rex_dispatched("tab-session-open", &profiles);
        let rex = root.join("rex");
        let here = rex::RexHere {
            block: None,
            session: Some("session:here".into()),
        };
        // Open in its own session, with the agent's block: refused.
        let error = rex::tab_session(&rex, Some(STUB_TAB), &here).expect_err("refused");
        assert!(error.contains("still open in session:stub"), "{error}");
        // Moved to another session: refused there too.
        rex_move_tab(&root);
        let error = rex::tab_session(&rex, Some(STUB_TAB), &here).expect_err("refused");
        assert!(error.contains("still open in session:there"), "{error}");
        // Closed, its session open: the new tab opens in the recorded session.
        fs::remove_file(root.join("away")).expect("rm");
        fs::remove_file(root.join("resolve.json")).expect("rm");
        rex_layout(
            &root,
            &["window:mine"],
            &[("block:dev", "dev", "window:mine")],
        );
        assert_eq!(
            rex::tab_session(&rex, Some(STUB_TAB), &here).as_deref(),
            Ok("session:stub")
        );
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_new_rex_tab_without_a_block_that_will_not_close_keeps_its_worktree() {
        let (path, profiles) = profiles();
        let (mut state, _, mut host, root, project) = rex_dispatched("no-block-stuck", &profiles);
        let id = another_rex_task(&mut state, &project);
        fs::write(root.join("window-no-block"), "").expect("marker");
        fs::write(root.join("kill-fails"), "").expect("close fails");
        let error = run_with_host_base(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Rex,
            Some("main"),
            &mut host,
        )
        .expect_err("no agent block");
        assert!(error.to_string().contains("could not be closed"), "{error}");
        assert_eq!(state.get(id).unwrap().dispatch, None, "nothing recorded");
        let worktrees = Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(["worktree", "list", "--porcelain"])
            .output()
            .expect("git");
        assert_eq!(
            String::from_utf8_lossy(&worktrees.stdout)
                .matches("worktree ")
                .count(),
            3,
            "the project, the first task and this one stay"
        );
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_new_tab_rex_does_not_name_is_never_invented_or_closed() {
        let (path, profiles) = profiles();
        let (mut state, _, mut host, root, project) = rex_dispatched("no-tab", &profiles);
        let id = another_rex_task(&mut state, &project);
        fs::write(root.join("window-unreadable"), "").expect("marker");
        fs::write(root.join("rex.log"), "").expect("log");
        let error = run_with_host_base(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Rex,
            Some("main"),
            &mut host,
        )
        .expect_err("no readable tab");
        assert!(error.to_string().contains("may have opened"), "{error}");
        let log = rex_log(&root);
        assert!(!log.contains("close_window"), "no tab id to close: {log}");
        assert!(!log.contains("session kill"), "{log}");
        assert!(!log.contains("set_block_label"), "{log}");
        assert_eq!(state.get(id).unwrap().dispatch, None, "nothing recorded");
        // The tab may run the agent in the new worktree: its checkout and branch stay.
        let worktrees = Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(["worktree", "list", "--porcelain"])
            .output()
            .expect("git");
        let worktrees = String::from_utf8_lossy(&worktrees.stdout).into_owned();
        let kept = worktrees
            .split("\n\n")
            .filter(|entry| !entry.trim().is_empty())
            .collect::<Vec<_>>();
        assert_eq!(
            kept.len(),
            3,
            "the project, the first task and this one: {worktrees}"
        );
        let entry = kept[2];
        let checkout = entry
            .lines()
            .find_map(|line| line.strip_prefix("worktree "))
            .expect("worktree path");
        let branch = entry
            .lines()
            .find_map(|line| line.strip_prefix("branch refs/heads/"))
            .expect("worktree branch");
        assert!(
            Path::new(checkout).is_dir(),
            "the worktree stays: {checkout}"
        );
        let message = error.to_string();
        let name = Path::new(checkout)
            .file_name()
            .expect("name")
            .to_string_lossy();
        assert!(
            message.contains(&format!("{name} and branch {branch} kept")),
            "{message}"
        );
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_rex_dispatch_from_before_tabs_keeps_its_whole_session() {
        let (path, profiles) = profiles();
        let (mut state, id, mut host, root, _) = rex_dispatched("legacy", &profiles);
        let number = state.get(id).and_then(|task| task.number).expect("number");
        let agent = format!("t{number}-implementer");
        // A record from before tabs: the bare session id it opened.
        let mut record = state
            .get(id)
            .and_then(|task| task.dispatch.clone())
            .expect("record");
        record.session = "session:stub".into();
        state.record_dispatch(id, record).expect("legacy record");
        let task = state.get(id).expect("task").clone();

        // Liveness reads the whole session: its agent block in any window.
        rex_layout(
            &root,
            &["window:a", "window:b"],
            &[
                ("block:x", "zsh", "window:a"),
                ("block:b", &agent, "window:b"),
            ],
        );
        assert_eq!(
            host.agent_pane("session:stub", &agent),
            Ok("session:stub/block:b".into())
        );
        // Its agent block closed and something runs in another window: uncertain.
        rex_layout(
            &root,
            &["window:a", "window:b"],
            &[
                ("block:x", "zsh", "window:a"),
                ("block:y", "dev", "window:b"),
            ],
        );
        rex_block_runs(&root, "block:x", "-zsh");
        rex_block_runs(&root, "block:y", "node");
        let (route, _) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert_eq!(route, StartRoute::Plain);

        // The session now also holds a newer dispatch's tab: which tab was this agent's cannot
        // be told, so cleanup closes nothing and says so.
        rex_layout(
            &root,
            &["window:a", "window:w2"],
            &[
                ("block:b", &agent, "window:a"),
                ("block:n", "t77-implementer", "window:w2"),
            ],
        );
        fs::write(root.join("rex.log"), "").expect("log");
        let error = clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect_err("refused");
        assert!(
            error.to_string().contains("other work beside it"),
            "{error}"
        );
        assert!(
            error
                .to_string()
                .ends_with("close the session yourself if its work is done"),
            "{error}"
        );
        let log = rex_log(&root);
        assert!(!log.contains("session kill"), "{log}");
        assert!(!log.contains("close_window"), "{log}");

        // Its own tab is gone and the one tab left is another task's: never this session's
        // to close.
        rex_layout(
            &root,
            &["window:w2"],
            &[("block:n", "t77-implementer", "window:w2")],
        );
        fs::write(root.join("rex.log"), "").expect("log");
        let error = clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect_err("refused");
        assert!(
            error
                .to_string()
                .contains(&format!("no block of T{number}'s agent")),
            "{error}"
        );
        let log = rex_log(&root);
        assert!(!log.contains("session kill"), "{log}");
        assert!(!log.contains("close_window"), "{log}");

        // One tab holding its agent beside another task's block: refused too.
        rex_layout(
            &root,
            &["window:a"],
            &[
                ("block:b", &agent, "window:a"),
                ("block:n", "t77-implementer", "window:a"),
            ],
        );
        fs::write(root.join("rex.log"), "").expect("log");
        clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect_err("refused");
        assert!(
            !rex_log(&root).contains("session kill"),
            "{}",
            rex_log(&root)
        );

        // Holding only its own tab, the session it opened closes, as it did then.
        rex_layout(&root, &["window:a"], &[("block:b", &agent, "window:a")]);
        fs::write(root.join("rex.log"), "").expect("log");
        clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect("clean");
        let log = rex_log(&root);
        assert!(log.contains("session kill session:stub"), "{log}");
        assert!(!log.contains("close_window"), "{log}");

        // A relaunch after its session closed opens a tab in the session tsk runs in, and the
        // record becomes a tab's.
        fs::write(root.join("gone"), "").expect("gone");
        let mut here = host.clone().in_rex_session(Some("session:here".into()));
        fs::write(root.join("rex.log"), "").expect("log");
        let result = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut here)
            .expect("relaunch");
        assert_eq!(result.record.session, "session:here/window:w");
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_renamed_agent_block_or_another_tasks_block_is_never_this_tasks_agent() {
        let (path, profiles) = profiles();
        let (mut state, id, mut host, root, _) = rex_dispatched("renamed", &profiles);
        let number = state.get(id).and_then(|task| task.number).expect("number");
        let task = state.get(id).expect("task").clone();
        let ours = format!("t{number}-implementer");
        let blocks = |entries: &[(&str, &str)]| {
            let blocks = entries
                .iter()
                .map(|(id, label)| serde_json::json!({"block_id": id, "label": label, "window_id": "window:w"}))
                .collect::<Vec<_>>();
            fs::write(
                root.join("blocks.json"),
                serde_json::json!({ "blocks": blocks }).to_string(),
            )
            .expect("blocks");
        };
        // Something runs in the block that is not labelled as this task's agent: it may be the
        // agent renamed.
        rex_reports(&root, &[], "node", None);

        for case in [
            vec![("block:b", "renamed by hand")],
            vec![("block:x", "t99-other")],
        ] {
            blocks(&case);
            fs::write(root.join("rex.log"), "").expect("log");
            // The session is open: uncertain, so the start is plain and asks for no relaunch.
            let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
            assert_eq!(route, StartRoute::Plain, "{case:?}");
            assert!(
                matches!(check, AgentCheck::Unreachable { .. }),
                "{case:?}: {check:?}"
            );
            // A relaunch launches nothing beside it.
            let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
                .expect_err("no second agent session");
            assert!(error.to_string().contains("no block labelled"), "{error}");
            assert!(error.to_string().contains("runs node"), "{error}");
            let log = rex_log(&root);
            assert!(!log.contains("session.create"), "{case:?}: {log}");
            assert!(!log.contains("session kill"), "{case:?}: {log}");
            assert!(!log.contains("new_split"), "{case:?}: {log}");
        }

        // Beside another task's block, this task's own is found.
        blocks(&[("block:x", "t99-other"), ("block:b", &ours)]);
        assert_eq!(
            host.agent_pane(STUB_TAB, &ours),
            Ok("session:stub/block:b".into())
        );
        // A block this task's earlier assignee labelled is still this task's.
        blocks(&[
            ("block:x", "t99-other"),
            ("block:b", &format!("t{number}-old")),
        ]);
        assert_eq!(
            host.agent_pane(STUB_TAB, &ours),
            Ok("session:stub/block:b".into())
        );
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    /// A reply to a running Rex agent: the route lists the tab's blocks once and reads the
    /// agent from that listing; the send reads the block's label and state once more, then
    /// pastes and submits. Nine Rex calls, each needed.
    #[cfg(unix)]
    #[test]
    fn a_rex_reply_lists_the_tab_once_and_checks_the_agent_once_before_the_send() {
        let (path, profiles) = profiles();
        let (state, id, mut host, root, _) = rex_dispatched("reply-calls", &profiles);
        let task = state.get(id).expect("task").clone();
        rex_reports(&root, &["idle"], "2.1.318", None);
        fs::write(root.join("rex.log"), "").expect("log");
        let (route, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert_eq!(route, StartRoute::Plain);
        let route_log = rex_log(&root);
        let delivery = deliver_reply(&task, &check, "unblocked", Some("yes"), &mut host);
        assert_eq!(delivery, Some(Delivery::Sent));
        let log = rex_log(&root);
        let count = |text: &str| log.matches(text).count();
        assert_eq!(route_log.lines().count(), 4, "{route_log}");
        assert_eq!(count("window ls"), 1, "{log}");
        assert_eq!(count("block ls"), 2, "{log}");
        assert_eq!(count("program_status"), 2, "{log}");
        assert_eq!(count(" process"), 2, "{log}");
        assert_eq!(count("block.event"), 1, "{log}");
        assert_eq!(count("send-key"), 1, "{log}");
        assert_eq!(log.lines().count(), 9, "{log}");
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_rex_reply_checks_the_block_label_again_right_before_it_sends() {
        let (path, profiles) = profiles();
        let (state, id, mut host, root, _) = rex_dispatched("relabel", &profiles);
        let task = state.get(id).expect("task").clone();
        rex_reports(&root, &["idle"], "2.1.318", None);
        let (_, check) = start_route_checked(&task, "you", HostKind::Rex, &mut host);
        assert!(
            matches!(&check, AgentCheck::Running { name: Some(_), .. }),
            "{check:?}"
        );
        // The route's check sees this task's agent; another agent takes the block over before
        // the send. The delivery reads the label once, with the agent's status, right before
        // it would paste: that read refuses.
        fs::write(
            root.join("blocks.json"),
            r#"{"blocks":[{"block_id":"block:b","label":"t99-other","window_id":"window:w"}]}"#,
        )
        .expect("blocks");
        fs::write(root.join("rex.log"), "").expect("log");
        let delivery = deliver_reply(&task, &check, "unblocked", Some("yes"), &mut host);
        assert_eq!(delivery, Some(Delivery::NotInPane));
        let log = rex_log(&root);
        assert_eq!(log.matches("block ls").count(), 1, "one check: {log}");
        assert!(!log.contains("block.event"), "{log}");
        assert!(!log.contains("send-key"), "{log}");
        // A block taken over just after that read is past checking: what is read is what the
        // paste goes to, so the label is read nowhere earlier than the send's own check.
        fs::write(
            root.join("blocks.json"),
            r#"{"blocks":[{"block_id":"block:b","label":"t1-implementer","window_id":"window:w"}]}"#
                .replace("t1-implementer", &agent_name(task.number.expect("n"), "implementer")),
        )
        .expect("blocks");
        fs::write(
            root.join("blocks.next"),
            r#"{"blocks":[{"block_id":"block:b","label":"t99-other","window_id":"window:w"}]}"#,
        )
        .expect("next");
        fs::write(root.join("rex.log"), "").expect("log");
        let delivery = deliver_reply(&task, &check, "unblocked", Some("yes"), &mut host);
        assert_eq!(delivery, Some(Delivery::Sent));
        let log = rex_log(&root);
        let (checked, sent) = (
            log.find("block ls").expect("checked"),
            log.find("block.event").expect("sent"),
        );
        assert!(
            checked < sent,
            "the check comes right before the send: {log}"
        );
        assert_eq!(log.matches("block ls").count(), 1, "{log}");
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_rex_relaunch_after_cleanup_checks_out_the_kept_branch_under_the_worktree_root() {
        let (path, profiles) = profiles();
        let (_, _, mut host, root, project) = rex_dispatched("kept-branch", &profiles);
        // A branch that survived a cleanup, with work on it.
        let git = |dir: &Path, args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .expect("git");
            assert!(output.status.success(), "{args:?}: {output:?}");
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        git(&project, &["branch", "tsk/t7-kept"]);
        git(
            &project,
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "main moves on",
            ],
        );
        let tip = git(&project, &["rev-parse", "tsk/t7-kept"]);
        let created = host
            .create_worktree(&project, "tsk/t7-kept", Some("main"), "T7 Kept")
            .expect("checks out the existing branch");
        let expected = root.join("state/worktrees/repo/tsk-t7-kept");
        assert_eq!(
            created.path.canonicalize().expect("path"),
            expected.canonicalize().expect("expected")
        );
        assert_eq!(created.branch, "tsk/t7-kept");
        assert_eq!(
            git(&created.path, &["rev-parse", "HEAD"]),
            tip,
            "not the base"
        );
        assert_eq!(
            git(&created.path, &["symbolic-ref", "--short", "HEAD"]),
            "tsk/t7-kept"
        );
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn rex_cleanup_never_removes_a_worktree_off_the_dispatch_path_rule() {
        let (path, profiles) = profiles();
        let (state, id, mut host, root, project) = rex_dispatched("off-rule", &profiles);
        let task = state.get(id).expect("task");
        let mut record = task.dispatch.clone().expect("record");
        // Registered with git at the recorded path, but not where dispatch puts this branch.
        let moved = root.join("state/worktrees/repo/somewhere-else");
        let output = Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(["worktree", "move", &record.worktree])
            .arg(&moved)
            .output()
            .expect("git");
        assert!(output.status.success(), "{output:?}");
        record.worktree = moved.to_string_lossy().into_owned();
        let inspection = host
            .inspect_cleanup_cached(&project, &record, HostKind::Rex)
            .expect("inspect");
        assert!(inspection.workspace_exists);
        assert!(!inspection.target_matches, "{inspection:?}");
        let plan = CleanupPlanRow {
            task_id: id,
            number: task.number.expect("number"),
            title: task.title.clone(),
            project: project.clone(),
            record,
            refs: CleanupRefs::Cached,
        };
        fs::write(root.join("rex.log"), "").expect("log");
        let error = clean_planned_with_host(&plan, HostKind::Rex, &mut host).expect_err("refused");
        assert_eq!(error, CleanupError::WorktreeMismatch);
        assert!(moved.is_dir(), "the worktree stays");
        assert!(!rex_log(&root).contains("session kill"));
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_rex_session_that_will_not_close_keeps_its_worktree() {
        let (path, profiles) = profiles();
        let (mut state, id, mut host, root, _) = rex_dispatched("kill-fails", &profiles);
        let worktree = PathBuf::from(&state.get(id).unwrap().dispatch.clone().unwrap().worktree);
        fs::write(root.join("kill-fails"), "").expect("kill-fails");
        let error = clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect_err("kept");
        assert!(error.to_string().contains("server busy"), "{error}");
        assert!(worktree.is_dir(), "no removal under a running agent");
        assert!(!state.get(id).unwrap().dispatch.as_ref().unwrap().cleaned);
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_relaunch_types_nothing_into_a_shell_that_started_a_program_after_the_first_check() {
        let (path, profiles) = profiles();
        let (mut state, id, mut host, root, _) = rex_dispatched("turned-busy", &profiles);
        let worktree = PathBuf::from(&state.get(id).unwrap().dispatch.clone().unwrap().worktree);
        // The relaunch's first look finds the bare shell; by the send, a program runs there.
        rex_reports(&root, &[], "vim", Some(&worktree));
        fs::rename(root.join("process.json"), root.join("process.next")).expect("next");
        rex_reports(&root, &[], "zsh", Some(&worktree));
        fs::write(root.join("rex.log"), "").expect("log");
        let error = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect_err("nothing typed");
        assert!(error.to_string().contains("vim runs in"), "{error}");
        let log = rex_log(&root);
        assert_eq!(log.matches(" process").count(), 2, "checked twice: {log}");
        assert!(!log.contains(" write "), "{log}");
        fs::remove_dir_all(root).expect("cleanup");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn rex_worktrees_follow_the_dispatch_path_rule() {
        use super::host::follows_path_rule as rule;
        let project = Path::new("/repos/app");
        assert!(rule(
            project,
            "tsk/t12-fix",
            Path::new("/w/app/tsk-t12-fix")
        ));
        assert!(!rule(
            project,
            "tsk/t12-fix",
            Path::new("/w/other/tsk-t12-fix")
        ));
        assert!(!rule(
            project,
            "tsk/t12-fix",
            Path::new("/w/app/tsk-t13-fix")
        ));
        assert!(!rule(project, "tsk/t12-fix", Path::new("/repos/app")));
    }

    /// A task dispatched on `on`, through the fake host.
    fn dispatched_on(on: HostKind) -> (PathBuf, AgentProfiles, DomainState, Uuid) {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let mut fake = FakeHost {
            git: true,
            command_session: (on == HostKind::Rex)
                .then(|| Ok(("session:s1".into(), "session:s1/block:b1".into()))),
            ..FakeHost::default()
        };
        run_with_host(&mut state, id, &profiles, false, on, &mut fake).expect("dispatch");
        (path, profiles, state, id)
    }

    /// A Rex launch writes its launcher before the tab exists, under the worktree's
    /// provisional id, then records the tab's session. A launcher whose login stage never
    /// ran still holds the profile's `env` values: cleanup removes it under both ids.
    #[test]
    fn cleaning_a_rex_dispatch_removes_its_provisional_launcher() {
        let (path, _, mut state, id) = dispatched_on(HostKind::Rex);
        let record = state
            .get(id)
            .and_then(|task| task.dispatch.clone())
            .expect("record");
        let mut host = FakeHost {
            cleanup: Some(clean_inspection()),
            ..FakeHost::default()
        };
        clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect("cleaned");
        assert_eq!(
            host.removed_launchers,
            [
                "session:s1".to_string(),
                format!("rex-pending:{}", record.worktree)
            ]
        );
        let record_after = state.get(id).and_then(|task| task.dispatch.clone());
        assert_eq!(
            record_after.map(|record| record.session),
            Some("session:s1".to_string()),
            "the record keeps the session its tab opened in"
        );
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn a_dispatch_records_the_host_it_launched_in() {
        for (on, host, session) in [
            (HostKind::Herdr, AgentHost::Herdr, "w9"),
            (HostKind::Rex, AgentHost::Rex, "session:s1"),
        ] {
            let (path, _, state, id) = dispatched_on(on);
            let record = state
                .get(id)
                .expect("task")
                .dispatch
                .clone()
                .expect("record");
            assert_eq!(record.host, host);
            assert_eq!(record.session, session);
            fs::remove_dir_all(path).expect("cleanup");
        }
    }

    #[test]
    fn another_hosts_dispatch_is_never_asked_about_relaunched_cleaned_or_replied_to() {
        for (owner, running, label) in [
            (HostKind::Rex, HostKind::Herdr, "Rex"),
            (HostKind::Herdr, HostKind::Rex, "Herdr"),
        ] {
            let (path, profiles, mut state, id) = dispatched_on(owner);
            let owner_host = owner.agent_host().expect("hosted");
            let task = state.get(id).expect("task").clone();
            let mut host = FakeHost {
                git: true,
                pane_agent: Some(false),
                cleanup: Some(CleanupInspection {
                    worktree_exists: true,
                    target_matches: true,
                    ..CleanupInspection::default()
                }),
                ..FakeHost::default()
            };

            // A start is plain: the running host never asks after another host's agent.
            let (route, check) = start_route_checked(&task, "you", running, &mut host);
            assert_eq!(route, StartRoute::Plain, "{label}: no relaunch is offered");
            assert_eq!(check, AgentCheck::OtherHost(owner_host));
            assert_eq!(
                (host.roots, host.agent_checks),
                (0, 0),
                "{label}: nothing asked"
            );

            // A reply is not sent, and says where the agent runs.
            let delivery = deliver_reply(&task, &check, "reply", Some("yes"), &mut host);
            assert_eq!(delivery, Some(Delivery::OtherHost(owner_host)));
            let message = delivery_message("started", "implementer", "reply", &delivery.unwrap());
            assert!(
                message.contains(&format!("dispatched in {label}")),
                "{message}"
            );

            // A relaunch refuses before anything is created.
            let error = run_with_host(&mut state, id, &profiles, true, running, &mut host)
                .expect_err("relaunch refuses");
            assert_eq!(error, DispatchError::OtherHost(owner_host));
            assert_eq!(error.code(), "other-host");
            assert!(error.to_string().contains(label), "{error}");
            assert_eq!(host.creates, 0);

            // Cleanup refuses before inspecting, and the record stays live.
            let error =
                clean_with_host(&mut state, id, running, &mut host).expect_err("cleanup refuses");
            assert_eq!(error, CleanupError::OtherHost(owner_host));
            assert_eq!(error.code(), "other-host");
            assert!(error.to_string().contains(label), "{error}");
            assert_eq!((host.removed_git, host.closed), (0, 0));
            assert!(!state.get(id).unwrap().dispatch.as_ref().unwrap().cleaned);

            // Outside any host nothing is asked either way: the start stays plain as before.
            let (_, check) = start_route_checked(&task, "you", HostKind::Standalone, &mut host);
            assert_eq!(check, AgentCheck::NoHost);
            fs::remove_dir_all(path).expect("cleanup");
        }
    }

    #[test]
    fn a_cleaned_dispatch_from_another_host_relaunches_here() {
        let (path, profiles, mut state, id) = dispatched_on(HostKind::Rex);
        state
            .record_dispatch_cleaned(id, crate::domain::CleanupOutcome::Removed)
            .expect("cleaned");
        let mut host = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        let result = run_with_host(&mut state, id, &profiles, true, HostKind::Herdr, &mut host)
            .expect("relaunch");
        assert_eq!(result.record.host, AgentHost::Herdr);
        assert_eq!(result.record.session, "w9");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn a_failed_session_takes_the_worktree_and_launcher_back() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let mut host = FakeHost {
            git: true,
            command_session: Some(Err("rex down".into())),
            ..FakeHost::default()
        };
        let error = run_with_host(&mut state, id, &profiles, false, HostKind::Rex, &mut host)
            .expect_err("refused");
        assert!(error.to_string().contains("rex down"), "{error}");
        assert_eq!(host.removed_herdr, 1, "the worktree it created is removed");
        assert_eq!(host.removed_launchers.len(), 1);
        assert!(state.get(id).expect("task").dispatch.is_none());
        fs::remove_dir_all(path).expect("cleanup");
    }

    /// A Rex host after the first dispatch: what the fake reports for the recorded session.
    fn rex_host(workspace_gone: bool) -> FakeHost {
        FakeHost {
            git: true,
            workspace_gone,
            command_session: Some(Ok(("session:s2".into(), "session:s2/block:b2".into()))),
            ..FakeHost::default()
        }
    }

    #[test]
    fn a_rex_relaunch_types_into_the_shell_a_restart_left_in_its_session() {
        let (path, profiles, mut state, id) = dispatched_on(HostKind::Rex);
        let number = state.get(id).and_then(|task| task.number).expect("number");
        let mut host = rex_host(false);
        let result = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect("relaunch");
        assert!(host.sessions.is_empty(), "no new session opens");
        assert_eq!(result.record.session, "session:s1", "the session is kept");
        assert_eq!(
            host.labels,
            vec![("w9:p1".to_string(), format!("t{number}-implementer"))]
        );
        assert_eq!(host.runs.len(), 1);
        assert_eq!(host.runs[0].0, "w9:p1");
        assert!(
            host.runs[0].1.starts_with("/bin/sh \""),
            "{}",
            host.runs[0].1
        );
        assert!(result.naming.is_none(), "the block label names the agent");
        assert_eq!(host.creates, 0);
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn a_rex_relaunch_opens_a_new_session_on_the_kept_worktree_when_its_session_is_gone() {
        let (path, profiles, mut state, id) = dispatched_on(HostKind::Rex);
        let worktree = state.get(id).unwrap().dispatch.clone().unwrap().worktree;
        let mut host = rex_host(true);
        let result = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect("relaunch");
        assert_eq!(host.sessions.len(), 1);
        assert_eq!(host.sessions[0].1, PathBuf::from(&worktree));
        assert_eq!(result.record.session, "session:s2");
        assert_eq!(result.record.worktree, worktree);
        assert!(host.runs.is_empty(), "nothing is typed");
        assert_eq!(host.creates, 0, "the worktree is kept");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn a_rex_relaunch_after_cleanup_recreates_the_worktree_in_a_new_session() {
        let (path, profiles, mut state, id) = dispatched_on(HostKind::Rex);
        let mut clean = FakeHost {
            command_session: Some(Ok(("session:s1".into(), "session:s1/block:b1".into()))),
            cleanup: Some(CleanupInspection {
                base_available: true,
                worktree_exists: true,
                workspace_exists: true,
                target_matches: true,
                ..CleanupInspection::default()
            }),
            ..FakeHost::default()
        };
        clean_with_host(&mut state, id, HostKind::Rex, &mut clean).expect("clean");
        let mut host = rex_host(true);
        let result = run_with_host(&mut state, id, &profiles, true, HostKind::Rex, &mut host)
            .expect("relaunch");
        assert_eq!(host.creates, 1);
        assert_eq!(host.sessions.len(), 1);
        assert_eq!(result.record.session, "session:s2");
        assert!(!result.record.cleaned);
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn rex_cleanup_closes_the_session_then_removes_the_worktree_with_git() {
        let (path, _, mut state, id) = dispatched_on(HostKind::Rex);
        let mut host = FakeHost {
            command_session: Some(Ok(("session:s1".into(), "session:s1/block:b1".into()))),
            cleanup: Some(CleanupInspection {
                base_available: true,
                worktree_exists: true,
                workspace_exists: true,
                target_matches: true,
                ..CleanupInspection::default()
            }),
            ..FakeHost::default()
        };
        let result = clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect("clean");
        assert_eq!(host.closed_ids, vec!["session:s1".to_string()]);
        assert_eq!(
            host.events,
            vec!["close", "git-remove"],
            "the session closes first"
        );
        assert_eq!((host.removed_git, host.removed_herdr), (1, 0));
        assert_eq!(result.workspace, WorkspaceCleanup::Removed);
        assert!(state.get(id).unwrap().dispatch.as_ref().unwrap().cleaned);

        // A dirty worktree refuses before the session closes.
        let (path2, _, mut state, id) = dispatched_on(HostKind::Rex);
        let mut host = FakeHost {
            command_session: Some(Ok(("session:s1".into(), "session:s1/block:b1".into()))),
            cleanup: Some(CleanupInspection {
                worktree_exists: true,
                workspace_exists: true,
                target_matches: true,
                dirty: true,
                ..CleanupInspection::default()
            }),
            ..FakeHost::default()
        };
        let error = clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect_err("dirty");
        assert_eq!(error, CleanupError::DirtyWorktree);
        assert!(host.closed_ids.is_empty());
        assert_eq!(host.removed_git, 0);
        fs::remove_dir_all(path).expect("cleanup");
        fs::remove_dir_all(path2).expect("cleanup");
    }

    #[test]
    fn launch_names_the_herdr_agent_after_the_task_and_profile() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let number = state.get(id).and_then(|task| task.number).expect("number");
        let mut host = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        let result = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect("dispatch");
        assert_eq!(
            result.naming,
            Some(AgentNaming {
                pane_id: "w9:p1".into(),
                name: format!("t{number}-implementer"),
            })
        );
        assert_eq!(
            host.agent_checks, 0,
            "a fresh pane needs no occupancy check"
        );
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn again_names_only_a_pane_that_had_no_running_agent() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let number = state.get(id).and_then(|task| task.number).expect("number");
        let mut first = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut first,
        )
        .expect("first");

        let mut empty_pane = FakeHost {
            git: true,
            pane_agent: Some(false),
            ..FakeHost::default()
        };
        let relaunch = run_with_host(
            &mut state,
            id,
            &profiles,
            true,
            HostKind::Herdr,
            &mut empty_pane,
        )
        .expect("again");
        assert_eq!(
            relaunch.naming.map(|naming| naming.name),
            Some(format!("t{number}-implementer"))
        );

        for pane_agent in [Some(true), None] {
            let mut occupied = FakeHost {
                git: true,
                pane_agent,
                ..FakeHost::default()
            };
            let relaunch = run_with_host(
                &mut state,
                id,
                &profiles,
                true,
                HostKind::Herdr,
                &mut occupied,
            )
            .expect("again");
            assert_eq!(occupied.agent_checks, 1);
            assert_eq!(occupied.runs.len(), 1, "the relaunch itself still runs");
            assert_eq!(relaunch.naming, None, "{pane_agent:?}");
        }
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn agent_name_is_herdr_legal_for_every_profile_name() {
        assert_eq!(agent_name(105, "claude"), "t105-claude");
        assert_eq!(agent_name(12, "review.strict"), "t12-review-strict");
        let long = "a".repeat(32);
        let name = agent_name(1234, &long);
        assert_eq!(name.len(), 32);
        assert_eq!(name, format!("t1234-{}", "a".repeat(26)));
        let cut_at_separator = format!("{}.b", "a".repeat(26));
        assert_eq!(
            agent_name(1234, &cut_at_separator),
            format!("t1234-{}", "a".repeat(26))
        );
    }

    #[test]
    fn already_dispatched_refuses_and_again_reuses_workspace_without_creating() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let mut first_host = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut first_host,
        )
        .expect("first");
        let before = state.clone();
        let mut refused_host = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        assert_eq!(
            run_with_host(
                &mut state,
                id,
                &profiles,
                false,
                HostKind::Herdr,
                &mut refused_host
            ),
            Err(DispatchError::AlreadyDispatched("/tmp/worktree".into()))
        );
        assert_eq!(
            serde_json::to_value(&state).expect("state json"),
            serde_json::to_value(&before).expect("before json")
        );

        let mut again_host = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        run_with_host(
            &mut state,
            id,
            &profiles,
            true,
            HostKind::Herdr,
            &mut again_host,
        )
        .expect("again");
        assert_eq!(again_host.creates, 0);
        assert_eq!(again_host.roots, 1);
        assert_eq!(again_host.runs.len(), 1);
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn a_relaunch_closes_the_answered_block_where_its_prompt_says_to_read_it() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let mut first_host = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut first_host,
        )
        .expect("first");
        let draft = crate::domain::BlockDraft::from_input(
            Some("Which database?"),
            None,
            &["postgres".to_string(), "sqlite".to_string()],
            crate::domain::BlockOn::You,
        )
        .expect("draft");
        state.block(id, draft, "implementer").expect("agent blocks");
        state
            .reply(id, "postgres", crate::domain::OWNER)
            .expect("owner answers");

        let mut again_host = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        run_with_host(
            &mut state,
            id,
            &profiles,
            true,
            HostKind::Herdr,
            &mut again_host,
        )
        .expect("again");

        let task = state.get(id).expect("task");
        assert_eq!(task.status, HumanStatus::Started);
        assert!(task.block.is_none(), "the relaunch closed the block");
        let closed = task.past_blocks.last().expect("closed block kept");
        assert_eq!(closed.why.as_deref(), Some("Which database?"));
        assert_eq!(
            closed.last_reply().map(|reply| reply.text.as_str()),
            Some("postgres")
        );
        let (_, command) = again_host.launchers.first().expect("relaunched");
        assert!(
            command.contains("`last_closed`") && command.contains("`replies`"),
            "the relaunched agent is pointed at the closed block: {command}"
        );
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn board_dispatch_uses_only_the_cursor_and_clears_a_marked_set() {
        let (path, profiles) = profiles();
        let (mut state, first) = task();
        let second = state
            .create_assigned(
                "second",
                None,
                TaskScope::Project {
                    path: "/repos/app".into(),
                },
                ProvenanceOrigin::Manual,
                None,
                Some("implementer".into()),
            )
            .expect("second");
        state.assign_numbers_for_persistence();
        let mut model = BoardModel::from_domain(&state, Some(PathBuf::from("/repos/app")));
        let second_index = model
            .visible_ids()
            .iter()
            .position(|id| *id == second)
            .expect("second visible");
        apply_intent(&mut state, &mut model, BoardIntent::ToggleMarkMode, None).expect("mark mode");
        apply_intent(
            &mut state,
            &mut model,
            BoardIntent::SelectIndex(second_index),
            None,
        )
        .expect("select second");
        apply_intent(&mut state, &mut model, BoardIntent::MarkToggle, None).expect("mark second");
        let first_index = model
            .visible_ids()
            .iter()
            .position(|id| *id == first)
            .expect("first visible");
        apply_intent(
            &mut state,
            &mut model,
            BoardIntent::SelectIndex(first_index),
            None,
        )
        .expect("select first");

        let mut host = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        crate::app::dispatch_task_with_host(
            &mut state,
            &mut model,
            first,
            &profiles,
            false,
            HostKind::Herdr,
            &mut host,
        )
        .expect("dispatch cursor");

        assert!(state.get(first).expect("first").dispatch.is_some());
        assert!(state.get(second).expect("second").dispatch.is_none());
        assert!(model.marked_ids().is_empty());
        assert!(!model.mark_mode_active());
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn board_dispatch_never_retargets_after_a_refresh_moves_the_cursor() {
        let (path, profiles) = profiles();
        let (mut state, first) = task();
        let second = state
            .create_assigned(
                "second",
                None,
                TaskScope::Project {
                    path: "/repos/app".into(),
                },
                ProvenanceOrigin::Manual,
                None,
                Some("implementer".into()),
            )
            .expect("second");
        state.assign_numbers_for_persistence();
        let mut model = BoardModel::from_domain(&state, Some(PathBuf::from("/repos/app")));
        assert_eq!(model.selected_id(), Some(first));
        state.soft_delete(first).expect("concurrent deletion");
        model.sync_from_domain(&state);
        assert_eq!(
            model.selected_id(),
            Some(second),
            "refresh moved the cursor"
        );
        let mut host = FakeHost {
            git: true,
            ..FakeHost::default()
        };

        assert_eq!(
            crate::app::dispatch_task_with_host(
                &mut state,
                &mut model,
                first,
                &profiles,
                false,
                HostKind::Herdr,
                &mut host,
            ),
            Err(DispatchError::SoftDeletedTask)
        );
        assert!(state.get(second).expect("second").dispatch.is_none());
        assert_eq!(host.creates, 0);
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn cleanup_guardrails_cover_dirty_unmerged_merged_and_missing_worktrees() {
        let (path, profiles) = profiles();
        for (label, inspection, expected, herdr_removes, branch_deletes) in [
            (
                "dirty",
                CleanupInspection {
                    unreachable_remote: None,
                    warning: None,
                    base_available: true,
                    worktree_exists: true,
                    dirty: true,
                    dirty_files: Vec::new(),
                    checked_out_elsewhere: false,
                    branch_merged: false,
                    workspace_exists: true,
                    target_matches: true,
                },
                Err(CleanupError::DirtyWorktree),
                0,
                0,
            ),
            (
                "unmerged",
                CleanupInspection {
                    unreachable_remote: None,
                    warning: None,
                    base_available: true,
                    worktree_exists: true,
                    dirty: false,
                    dirty_files: Vec::new(),
                    checked_out_elsewhere: false,
                    branch_merged: false,
                    workspace_exists: true,
                    target_matches: true,
                },
                Ok((WorktreeCleanup::Removed, BranchCleanup::Kept)),
                1,
                0,
            ),
            (
                "merged",
                CleanupInspection {
                    unreachable_remote: None,
                    warning: None,
                    base_available: true,
                    worktree_exists: true,
                    dirty: false,
                    dirty_files: Vec::new(),
                    checked_out_elsewhere: false,
                    branch_merged: true,
                    workspace_exists: true,
                    target_matches: true,
                },
                Ok((WorktreeCleanup::Removed, BranchCleanup::Removed)),
                1,
                1,
            ),
            (
                "missing",
                CleanupInspection {
                    unreachable_remote: None,
                    warning: None,
                    base_available: true,
                    worktree_exists: false,
                    dirty: false,
                    dirty_files: Vec::new(),
                    checked_out_elsewhere: false,
                    branch_merged: false,
                    workspace_exists: false,
                    target_matches: true,
                },
                Ok((WorktreeCleanup::Missing, BranchCleanup::Kept)),
                0,
                0,
            ),
        ] {
            let (mut state, id) = task();
            let mut launch = FakeHost {
                git: true,
                ..FakeHost::default()
            };
            run_with_host(
                &mut state,
                id,
                &profiles,
                false,
                HostKind::Herdr,
                &mut launch,
            )
            .expect("dispatch");
            let before = state.clone();
            let mut host = FakeHost {
                cleanup: Some(inspection),
                ..FakeHost::default()
            };
            let actual = clean_with_host(&mut state, id, HostKind::Herdr, &mut host)
                .map(|result| (result.worktree, result.branch));
            assert_eq!(actual, expected, "{label}");
            assert_eq!(host.removed_herdr, herdr_removes, "{label}");
            assert_eq!(host.deleted_branches, branch_deletes, "{label}");
            if label == "dirty" {
                assert_eq!(
                    serde_json::to_value(&state).unwrap(),
                    serde_json::to_value(&before).unwrap(),
                    "dirty cleanup must mutate nothing"
                );
            } else {
                let task = state.get(id).expect("task");
                assert!(task.dispatch.as_ref().expect("dispatch").cleaned, "{label}");
                assert_eq!(
                    task.history.last().map(|event| event.kind),
                    Some(TaskEventKind::Cleaned),
                    "{label}"
                );
                assert_eq!(
                    clean_with_host(&mut state, id, HostKind::Herdr, &mut host),
                    Err(CleanupError::AlreadyCleaned),
                    "{label} repeat"
                );
            }
        }
        fs::remove_dir_all(path).expect("cleanup");
    }

    fn pr_lookup(state: pr::PrState, head: &str) -> PrLookup {
        Ok(Some(PullRequest {
            number: 7,
            url: "https://github.com/o/r/pull/7".into(),
            state,
            head_oid: head.into(),
            base: "main".into(),
        }))
    }

    /// Clean a dispatched task whose ancestry reads unmerged, with a fake `gh`.
    fn clean_unmerged_with_gh(pr: Option<PrLookup>, tip: &str) -> (CleanupResult, FakeHost) {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let mut launch = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut launch,
        )
        .expect("dispatch");
        let mut host = FakeHost {
            cleanup: Some(CleanupInspection {
                branch_merged: false,
                ..clean_inspection()
            }),
            pr,
            tip: Some(tip.into()),
            ..FakeHost::default()
        };
        let result = clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect("cleaned");
        fs::remove_dir_all(path).expect("cleanup");
        (result, host)
    }

    #[test]
    fn a_squash_merged_pr_whose_head_is_the_branch_tip_deletes_the_branch() {
        let (result, host) =
            clean_unmerged_with_gh(Some(pr_lookup(pr::PrState::Merged, "abc")), "abc");
        assert_eq!(result.branch, BranchCleanup::Removed);
        assert_eq!(result.branch_reason, None);
        assert_eq!(
            host.deleted_at_tip,
            ["abc"],
            "deleted against the exact tip"
        );
        assert_eq!(host.deleted_branches, 0, "never the unchecked delete");
    }

    #[test]
    fn a_merged_pr_with_another_head_keeps_the_branch_and_says_why() {
        let (result, host) =
            clean_unmerged_with_gh(Some(pr_lookup(pr::PrState::Merged, "abc")), "def");
        assert_eq!(result.branch, BranchCleanup::Kept);
        assert_eq!(
            result.branch_reason,
            Some(BranchRetentionReason::PrMergedNewerCommits)
        );
        assert_eq!(
            BranchRetentionReason::PrMergedNewerCommits.message(None, None),
            "PR merged but the branch has newer commits; delete by hand"
        );
        assert!(host.deleted_at_tip.is_empty());
    }

    #[test]
    fn a_pr_merged_into_another_branch_keeps_the_branch_and_names_that_branch() {
        let mut elsewhere = pr_lookup(pr::PrState::Merged, "abc");
        if let Ok(Some(pr)) = elsewhere.as_mut() {
            pr.base = "dev".into();
        }
        let (result, host) = clean_unmerged_with_gh(Some(elsewhere), "abc");
        assert_eq!(result.branch, BranchCleanup::Kept);
        assert_eq!(
            result.branch_reason,
            Some(BranchRetentionReason::PrMergedIntoOtherBase)
        );
        assert!(host.deleted_at_tip.is_empty(), "never deleted");
        let message = result
            .branch_reason
            .unwrap()
            .message(result.base.as_deref(), result.remote.as_deref());
        assert!(message.starts_with("PR merged into dev, not "), "{message}");
    }

    #[test]
    fn a_merge_gh_accepted_but_github_did_not_merge_yet_is_not_a_merge() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let mut launch = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut launch,
        )
        .expect("dispatch");
        let row = merge_row_for(&state, id);
        let mut host = FakeHost {
            pr: Some(pr_lookup(pr::PrState::Open, "abc")),
            tip: Some("abc".into()),
            merge_queues: true,
            ..FakeHost::default()
        };
        let error = pr::merge_row(&mut host, &row, MergeMethod::Squash).expect_err("queued");
        assert_eq!(host.merges.len(), 1, "gh pr merge ran and exited 0");
        assert_eq!(error.code(), "merge-failed");
        assert_eq!(error.message(), "queued or not merged yet: open");
        assert_eq!(host.pr_lookups, 2, "GitHub was asked again after the merge");
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn without_gh_the_cards_lookup_lands_at_once_without_spawning() {
        let mut host = SystemDispatchHost::in_state_dir(std::env::temp_dir())
            .with_gh("/nonexistent/tsk-test/gh");
        assert!(!pr::gh_available(Path::new("/nonexistent/tsk-test/gh")));
        let probe = host.begin_pr_probe(Path::new("/nonexistent/project"), "tsk/t1-x");
        assert_eq!(
            probe.take(),
            Some(pr::PrProbeResult {
                lookup: Err(PrLookupError::Missing),
                tip: None,
            }),
            "landed before the card paints"
        );
        assert_eq!(
            host.pull_request(Path::new("/nonexistent/project"), "tsk/t1-x"),
            Err(PrLookupError::Missing)
        );
    }

    #[test]
    fn an_open_or_closed_pr_or_no_gh_keeps_an_unmerged_branch_as_before() {
        for (label, pr) in [
            ("open", Some(pr_lookup(pr::PrState::Open, "abc"))),
            ("closed", Some(pr_lookup(pr::PrState::Closed, "abc"))),
            ("no pr", Some(Ok(None))),
            ("no gh", None),
            ("gh not logged in", Some(Err(PrLookupError::NotLoggedIn))),
            ("gh failed", Some(Err(PrLookupError::Failed("boom".into())))),
        ] {
            let (result, host) = clean_unmerged_with_gh(pr, "abc");
            assert_eq!(result.branch, BranchCleanup::Kept, "{label}");
            assert_eq!(
                result.branch_reason,
                Some(BranchRetentionReason::NotMerged),
                "{label}"
            );
            assert!(host.deleted_at_tip.is_empty(), "{label}");
            assert_eq!(host.deleted_branches, 0, "{label}");
            assert_eq!(host.pr_lookups, 1, "{label}: gh asked once");
        }
    }

    #[test]
    fn gh_is_never_asked_when_ancestry_confirms_or_the_merge_is_unconfirmed() {
        let (path, profiles) = profiles();
        for inspection in [
            clean_inspection(),
            CleanupInspection {
                branch_merged: false,
                unreachable_remote: Some("origin".into()),
                ..clean_inspection()
            },
            CleanupInspection {
                branch_merged: false,
                base_available: false,
                ..clean_inspection()
            },
        ] {
            let (mut state, id) = task();
            let mut launch = FakeHost {
                git: true,
                ..FakeHost::default()
            };
            run_with_host(
                &mut state,
                id,
                &profiles,
                false,
                HostKind::Herdr,
                &mut launch,
            )
            .expect("dispatch");
            let mut host = FakeHost {
                cleanup: Some(inspection.clone()),
                pr: Some(pr_lookup(pr::PrState::Merged, "abc")),
                tip: Some("abc".into()),
                ..FakeHost::default()
            };
            clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect("cleaned");
            assert_eq!(host.pr_lookups, 0, "{inspection:?}");
            assert!(host.deleted_at_tip.is_empty());
        }
        fs::remove_dir_all(path).expect("cleanup");
    }

    fn merge_row_for(state: &DomainState, id: Uuid) -> MergeRow {
        let task = state.get(id).expect("task");
        MergeRow {
            task_id: id,
            number: task.number.expect("number"),
            project: PathBuf::from("/tmp/project"),
            record: Dispatch {
                base_ref: Some("refs/remotes/origin/main".into()),
                base_remote: Some("origin".into()),
                ..task.dispatch.clone().expect("dispatch")
            },
        }
    }

    #[test]
    fn a_merge_passes_the_configured_method_and_the_checked_tip() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let mut launch = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut launch,
        )
        .expect("dispatch");
        let row = merge_row_for(&state, id);
        for method in [MergeMethod::Merge, MergeMethod::Squash, MergeMethod::Rebase] {
            let mut host = FakeHost {
                pr: Some(pr_lookup(pr::PrState::Open, "abc")),
                tip: Some("abc".into()),
                ..FakeHost::default()
            };
            let outcome = pr::merge_row(&mut host, &row, method).expect("merged");
            assert_eq!(
                host.merges,
                [(row.record.branch.clone(), method, "abc".into())]
            );
            assert_eq!(outcome.method, method);
            assert_eq!(outcome.remote_branch_left, Some(true));
        }
        fs::remove_dir_all(path).expect("cleanup");
    }

    /// A repository whose merged branches GitHub keeps needs no grace for it to delete one:
    /// one look at the remote. A repository that deletes them, or one gh cannot say of, keeps
    /// the bounded wait.
    #[test]
    fn a_merge_waits_for_github_to_delete_the_branch_only_where_it_does() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let mut launch = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut launch,
        )
        .expect("dispatch");
        let row = merge_row_for(&state, id);
        for (setting, checks, pauses) in [(Some(false), 1, 0), (Some(true), 4, 3), (None, 4, 3)] {
            let mut host = FakeHost {
                pr: Some(pr_lookup(pr::PrState::Open, "abc")),
                tip: Some("abc".into()),
                delete_on_merge: setting,
                ..FakeHost::default()
            };
            let outcome = pr::merge_row(&mut host, &row, MergeMethod::Squash).expect("merged");
            assert_eq!(outcome.remote_branch_left, Some(true), "{setting:?}");
            assert_eq!(
                (host.remote_checks, host.pauses),
                (checks, pauses),
                "{setting:?}"
            );
        }
        fs::remove_dir_all(path).expect("cleanup");
    }

    /// `git` in `dir`, which must succeed; its trimmed stdout.
    #[cfg(unix)]
    fn git_ok(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.email=t@t", "-c", "user.name=t"])
            .args(args)
            .output()
            .expect("git");
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// A real repository with a bare `origin`, a dispatch worktree whose branch holds one
    /// pushed commit (only GitHub's word says it merged, as after a squash), the task with
    /// its record, and a fake `gh` that logs each call to `gh.log`: its PR is open until
    /// `gh pr merge` runs, and the repository keeps merged branches.
    #[cfg(unix)]
    fn merged_by_gh(name: &str) -> (PathBuf, PathBuf, DomainState, Uuid, SystemDispatchHost) {
        let root = std::env::temp_dir().join(format!(
            "tsk-dispatch-merge-{name}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let (origin, project) = (root.join("origin.git"), root.join("repo"));
        fs::create_dir_all(&origin).expect("origin");
        fs::create_dir_all(&project).expect("project");
        git_ok(&origin, &["init", "-q", "--bare", "-b", "main"]);
        git_ok(&project, &["init", "-q", "-b", "main"]);
        git_ok(&project, &["commit", "-q", "--allow-empty", "-m", "init"]);
        git_ok(
            &project,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git_ok(&project, &["push", "-q", "-u", "origin", "main"]);
        let mut state = DomainState::new();
        let id = state
            .create_assigned(
                "Merge me",
                None,
                TaskScope::Project {
                    path: project.to_string_lossy().into_owned(),
                },
                ProvenanceOrigin::Manual,
                None,
                Some("implementer".into()),
            )
            .expect("task");
        state.assign_numbers_for_persistence();
        let branch = "tsk/t1-merge-me".to_string();
        let worktree = root
            .join("worktrees/repo")
            .join(herdr_worktree_directory(&branch));
        git_ok(
            &project,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &branch,
                &worktree.to_string_lossy(),
                "origin/main",
            ],
        );
        git_ok(&worktree, &["commit", "-q", "--allow-empty", "-m", "work"]);
        git_ok(&worktree, &["push", "-q", "origin", &branch]);
        let tip = git_ok(&worktree, &["rev-parse", "HEAD"]);
        // Nothing fetched yet: a fetch by the cleanup would leave FETCH_HEAD behind.
        let _ = fs::remove_file(project.join(".git/FETCH_HEAD"));
        state
            .record_dispatch(
                id,
                Dispatch {
                    argv: vec!["runner".into()],
                    worktree: worktree.to_string_lossy().into_owned(),
                    branch,
                    base: Some("origin/main".into()),
                    base_ref: Some("refs/remotes/origin/main".into()),
                    base_commit: None,
                    base_remote: Some("origin".into()),
                    host: AgentHost::Herdr,
                    session: "w1".into(),
                    at: SystemTime::now(),
                    cleaned: false,
                },
            )
            .expect("record");
        let gh = root.join("gh");
        crate::test_stub::write_stub(
            &gh,
            format!(
                "#!/bin/sh\ndir=\"$(dirname \"$0\")\"\nprintf '%s\\n' \"$*\" >> \"$dir/gh.log\"\n\
                 case \"$1 $2\" in\n\
                 'pr view') if [ -e \"$dir/merged\" ]; then state=MERGED; else state=OPEN; fi; \
                 printf '{{\"number\":42,\"url\":\"u\",\"state\":\"%s\",\"headRefOid\":\"{tip}\",\
                 \"baseRefName\":\"main\"}}' \"$state\" ;;\n\
                 'pr merge') touch \"$dir/merged\" ;;\n\
                 'repo view') printf '{{\"deleteBranchOnMerge\":false}}' ;;\n\
                 *) exit 1 ;;\n\
                 esac\n"
            ),
            0o755,
        );
        let host = SystemDispatchHost::in_state_dir(root.join("state")).with_gh(&gh);
        (root, project, state, id, host)
    }

    #[cfg(unix)]
    fn merge_it(state: &DomainState, id: Uuid, project: &Path, host: &mut SystemDispatchHost) {
        let row = MergeRow {
            task_id: id,
            number: 1,
            project: project.to_path_buf(),
            record: state
                .get(id)
                .and_then(|task| task.dispatch.clone())
                .expect("record"),
        };
        let outcome = pr::merge_row(host, &row, MergeMethod::Squash).expect("merged");
        assert_eq!(
            outcome.remote_branch_left,
            Some(true),
            "the branch stays on origin"
        );
    }

    /// `--merge` then cleanup, as `tsk clean T12 --merge` runs them: the merge already saw the
    /// PR merged, so the cleanup asks gh nothing and fetches nothing, still checks the worktree
    /// for uncommitted work, and deletes the branch only at the merged head.
    #[cfg(unix)]
    #[test]
    fn a_cleanup_after_a_merge_reuses_the_merged_pr_and_still_checks_the_worktree() {
        let (root, project, mut state, id, mut host) = merged_by_gh("reuse");
        merge_it(&state, id, &project, &mut host);
        let log = fs::read_to_string(root.join("gh.log")).expect("gh log");
        assert_eq!(log.matches("pr view").count(), 2, "{log}");
        assert_eq!(log.matches("repo view").count(), 1, "{log}");
        assert_eq!(log.matches("pr merge").count(), 1, "{log}");

        // Uncommitted work refuses, whatever the merge said.
        let record = state
            .get(id)
            .and_then(|task| task.dispatch.clone())
            .expect("record");
        let worktree = PathBuf::from(&record.worktree);
        fs::write(worktree.join("notes.txt"), "draft").expect("draft");
        assert_eq!(
            clean_with_host(&mut state, id, HostKind::Standalone, &mut host)
                .expect_err("dirty")
                .code(),
            CleanupError::DirtyWorktree.code()
        );
        assert!(worktree.exists());

        fs::remove_file(worktree.join("notes.txt")).expect("tidy");
        let result =
            clean_with_host(&mut state, id, HostKind::Standalone, &mut host).expect("cleaned");
        assert_eq!(result.worktree, WorktreeCleanup::Removed);
        assert_eq!(result.branch, BranchCleanup::Removed);
        assert!(!worktree.exists());
        let log = fs::read_to_string(root.join("gh.log")).expect("gh log");
        assert_eq!(log.matches("pr view").count(), 2, "no third lookup: {log}");
        assert!(
            !project.join(".git/FETCH_HEAD").exists(),
            "the cleanup fetched nothing"
        );
        let branches = git_ok(&project, &["branch", "--list", &record.branch]);
        assert!(branches.is_empty(), "{branches}");
        fs::remove_dir_all(root).expect("cleanup");
    }

    /// A commit added to the branch after the merge is never deleted: the cleanup compares the
    /// branch with the merged head and keeps it.
    #[cfg(unix)]
    #[test]
    fn a_commit_added_after_the_merge_keeps_the_branch() {
        let (root, project, mut state, id, mut host) = merged_by_gh("race");
        merge_it(&state, id, &project, &mut host);
        let record = state
            .get(id)
            .and_then(|task| task.dispatch.clone())
            .expect("record");
        let worktree = PathBuf::from(&record.worktree);
        git_ok(&worktree, &["commit", "-q", "--allow-empty", "-m", "late"]);
        let late = git_ok(&worktree, &["rev-parse", "HEAD"]);
        let result =
            clean_with_host(&mut state, id, HostKind::Standalone, &mut host).expect("cleaned");
        assert_eq!(result.branch, BranchCleanup::Kept);
        assert_eq!(
            result.branch_reason,
            Some(BranchRetentionReason::PrMergedNewerCommits)
        );
        assert_eq!(
            git_ok(
                &project,
                &["rev-parse", &format!("refs/heads/{}", record.branch)]
            ),
            late
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    /// The branch deletion is pinned to the tip it checked: a branch that moved since is kept.
    #[cfg(unix)]
    #[test]
    fn a_branch_deleted_at_its_checked_tip_survives_a_commit_made_since() {
        let (root, project, state, id, _) = merged_by_gh("pinned");
        let record = state
            .get(id)
            .and_then(|task| task.dispatch.clone())
            .expect("record");
        let reference = format!("refs/heads/{}", record.branch);
        let checked = git_ok(&project, &["rev-parse", &reference]);
        git_ok(
            &PathBuf::from(&record.worktree),
            &["commit", "-q", "--allow-empty", "-m", "late"],
        );
        let late = git_ok(&project, &["rev-parse", &reference]);
        assert_eq!(
            delete_exact_tip(&project, &reference, &checked).expect("answered"),
            BranchDeletion::Kept(BranchRetentionReason::Advanced)
        );
        assert_eq!(git_ok(&project, &["rev-parse", &reference]), late);
        // At the tip it has now, it goes.
        assert_eq!(
            delete_exact_tip(&project, &reference, &late).expect("answered"),
            BranchDeletion::Removed
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn a_batch_probe_is_asked_once_and_a_failed_one_again() {
        let probes = RepoProbeCache::default();
        let asked = std::cell::Cell::new(0);
        let ask = |answer: Result<bool, String>| {
            asked.set(asked.get() + 1);
            answer
        };
        let repo = Path::new("/repos/app");
        assert_eq!(
            probes.git_repo(repo, || ask(Err("timed out".into()))),
            Err("timed out".into())
        );
        assert_eq!(probes.git_repo(repo, || ask(Ok(true))), Ok(true));
        assert_eq!(probes.git_repo(repo, || ask(Ok(false))), Ok(true));
        assert_eq!(asked.get(), 2, "the failure was not kept; the answer was");
        // Another repository, or another base ref, is its own question.
        assert_eq!(
            probes.git_repo(Path::new("/repos/web"), || ask(Ok(false))),
            Ok(false)
        );
        assert_eq!(
            probes.base_ref(repo, "refs/remotes/origin/main", || ask(Ok(true))),
            Ok(true)
        );
        assert_eq!(
            probes.base_ref(repo, "refs/remotes/origin/dev", || ask(Ok(false))),
            Ok(false)
        );
        assert_eq!(
            probes.base_ref(repo, "refs/remotes/origin/main", || ask(Ok(false))),
            Ok(true)
        );
        assert_eq!(asked.get(), 5);
        // A clone shares the answers: every worker of one batch reuses them.
        assert_eq!(probes.clone().git_repo(repo, || ask(Ok(false))), Ok(true));
        assert_eq!(asked.get(), 5);
    }

    /// Distinct repositories run side by side on at most four threads; the tasks of one
    /// repository never overlap and keep their order, even under two project paths in it.
    #[cfg(unix)]
    #[test]
    fn a_batch_runs_repositories_side_by_side_and_each_repository_in_order() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::Mutex;
        let root = std::env::temp_dir().join(format!(
            "tsk-dispatch-per-repo-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        // Six plain folders (each its own repository), and one git repository named twice:
        // by its root and by a subfolder.
        let mut projects = (0..6)
            .map(|index| root.join(format!("folder{index}")))
            .collect::<Vec<_>>();
        for project in &projects {
            fs::create_dir_all(project).expect("folder");
        }
        let repo = root.join("repo");
        fs::create_dir_all(repo.join("sub")).expect("repo");
        git_ok(&repo, &["init", "-q", "-b", "main"]);
        projects.push(repo.clone());
        projects.push(repo.join("sub"));
        let items = projects
            .iter()
            .flat_map(|project| (0..3).map(move |step| (project.clone(), step)))
            .collect::<Vec<_>>();
        let (active, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        // Each task waits, up to one shared deadline, for a second one to run beside it: a
        // slow machine still shows the overlap, and a serial run fails within seconds.
        let overlap_by = Instant::now() + Duration::from_secs(5);
        let ran: Mutex<Vec<(PathBuf, usize, std::thread::ThreadId, bool)>> = Mutex::new(Vec::new());
        per_repository(
            items,
            |(project, _)| project.clone(),
            &(),
            |(project, step), _| {
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(now, Ordering::SeqCst);
                let thread = std::thread::current().id();
                ran.lock()
                    .unwrap()
                    .push((project.clone(), step, thread, true));
                while most.load(Ordering::SeqCst) < 2 && Instant::now() < overlap_by {
                    std::thread::sleep(Duration::from_millis(1));
                }
                std::thread::sleep(Duration::from_millis(5));
                ran.lock().unwrap().push((project, step, thread, false));
                active.fetch_sub(1, Ordering::SeqCst);
            },
        );
        let ran = ran.into_inner().unwrap();
        assert_eq!(ran.len(), projects.len() * 3 * 2);
        let most = most.load(Ordering::SeqCst);
        assert!((2..=BATCH_WORKERS).contains(&most), "{most} at once");
        // Within the git repository, under both its paths: one at a time, in order.
        let mut open = 0;
        let mut order = Vec::new();
        for (project, step, _, start) in &ran {
            if !project.starts_with(&repo) {
                continue;
            }
            if *start {
                open += 1;
                order.push((project.clone(), *step));
            } else {
                open -= 1;
            }
            assert!(open <= 1, "two tasks of one repository overlapped: {ran:?}");
        }
        let expected = [repo.clone(), repo.join("sub")]
            .into_iter()
            .flat_map(|project| (0..3).map(move |step| (project.clone(), step)))
            .collect::<Vec<_>>();
        assert_eq!(order, expected);
        let threads = ran
            .iter()
            .map(|(_, _, thread, _)| *thread)
            .collect::<std::collections::HashSet<_>>();
        assert!(threads.len() > 1, "one thread ran every repository");

        // One repository: in order, on the calling thread.
        let calling = std::thread::current().id();
        let seen = Mutex::new(Vec::new());
        per_repository(
            vec![1, 2, 3],
            |_| repo.clone(),
            &(),
            |item, _| {
                seen.lock()
                    .unwrap()
                    .push((item, std::thread::current().id()))
            },
        );
        assert_eq!(
            seen.into_inner().unwrap(),
            [(1, calling), (2, calling), (3, calling)]
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    /// A repository with `count` dispatch worktrees made by hand, each on a branch at `main`,
    /// and their tasks.
    #[cfg(unix)]
    fn hand_dispatched(
        root: &Path,
        name: &str,
        count: usize,
        state: &mut DomainState,
    ) -> Vec<Uuid> {
        let project = root.join(name);
        fs::create_dir_all(&project).expect("project");
        git_ok(&project, &["init", "-q", "-b", "main"]);
        git_ok(&project, &["commit", "-q", "--allow-empty", "-m", "init"]);
        (0..count)
            .map(|index| {
                let id = state
                    .create_assigned(
                        format!("Batch {index}"),
                        None,
                        TaskScope::Project {
                            path: project.to_string_lossy().into_owned(),
                        },
                        ProvenanceOrigin::Manual,
                        None,
                        Some("implementer".into()),
                    )
                    .expect("task");
                let branch = format!("tsk/{name}-{index}");
                let worktree = root
                    .join("worktrees")
                    .join(name)
                    .join(herdr_worktree_directory(&branch));
                git_ok(
                    &project,
                    &[
                        "worktree",
                        "add",
                        "-q",
                        "-b",
                        &branch,
                        &worktree.to_string_lossy(),
                    ],
                );
                state
                    .record_dispatch(
                        id,
                        Dispatch {
                            argv: vec!["runner".into()],
                            worktree: worktree.to_string_lossy().into_owned(),
                            branch,
                            base: Some("main".into()),
                            base_ref: Some("refs/heads/main".into()),
                            base_commit: None,
                            base_remote: None,
                            host: AgentHost::Herdr,
                            session: format!("w-{name}-{index}"),
                            at: SystemTime::now(),
                            cleaned: false,
                        },
                    )
                    .expect("record");
                id
            })
            .collect()
    }

    /// A bulk cleanup over two repositories, with the batch's shared probes and its repositories
    /// side by side: every row still reads its worktree's status right before removing it, so
    /// the one holding work stays, and every other row removes its worktree and merged branch.
    #[cfg(unix)]
    #[test]
    fn a_bulk_cleanup_checks_every_worktree_for_work_however_it_batches() {
        let root = std::env::temp_dir().join(format!(
            "tsk-dispatch-bulk-clean-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let mut state = DomainState::new();
        let mut ids = hand_dispatched(&root, "one", 3, &mut state);
        ids.extend(hand_dispatched(&root, "two", 3, &mut state));
        state.assign_numbers_for_persistence();
        let dirty = [ids[1], ids[5]];
        for id in dirty {
            let record = state
                .get(id)
                .and_then(|task| task.dispatch.clone())
                .expect("record");
            fs::write(Path::new(&record.worktree).join("draft.txt"), "work").expect("draft");
        }
        let plan = ids
            .iter()
            .map(|id| cleanup_plan(&state, *id, CleanupRefs::Fetch).expect("plan"))
            .collect::<Vec<_>>();
        let job = CleanupJob::new(plan.len());
        let mut host = SystemDispatchHost::in_state_dir(root.join("state"));
        host.begin_cleanup(job.clone(), plan.clone(), HostKind::Standalone);
        let deadline = Instant::now() + Duration::from_secs(60);
        let rows = loop {
            assert!(Instant::now() < deadline, "the cleanup never settled");
            if let Some((rows, true)) = job.snapshot() {
                break rows;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        for ((row, id), planned) in rows.iter().zip(&ids).zip(&plan) {
            let worktree = Path::new(&planned.record.worktree);
            if dirty.contains(id) {
                assert!(
                    matches!(row, CleanupSlot::Done(Err(CleanupError::DirtyWorktree))),
                    "{row:?}"
                );
                assert!(worktree.join("draft.txt").exists());
            } else {
                let CleanupSlot::Done(Ok(result)) = row else {
                    panic!("{row:?}");
                };
                assert_eq!(result.worktree, WorktreeCleanup::Removed);
                assert_eq!(result.branch, BranchCleanup::Removed);
                assert!(!worktree.exists());
            }
        }
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn a_merge_refuses_before_gh_merge_unless_an_open_pr_heads_the_local_tip() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let mut launch = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut launch,
        )
        .expect("dispatch");
        let row = merge_row_for(&state, id);
        for (label, pr, tip, code) in [
            ("no gh", None, Some("abc"), "gh-unavailable"),
            ("no pr", Some(Ok(None)), Some("abc"), "no-pr"),
            (
                "closed",
                Some(pr_lookup(pr::PrState::Closed, "abc")),
                Some("abc"),
                "pr-not-open",
            ),
            (
                "merged",
                Some(pr_lookup(pr::PrState::Merged, "abc")),
                Some("abc"),
                "pr-not-open",
            ),
            (
                "unpushed",
                Some(pr_lookup(pr::PrState::Open, "abc")),
                Some("def"),
                "merge-failed",
            ),
            (
                "branch gone",
                Some(pr_lookup(pr::PrState::Open, "abc")),
                None,
                "merge-failed",
            ),
        ] {
            let mut host = FakeHost {
                pr,
                tip: tip.map(str::to_string),
                ..FakeHost::default()
            };
            let error = pr::merge_row(&mut host, &row, MergeMethod::Squash).expect_err(label);
            assert_eq!(error.code(), code, "{label}");
            assert!(host.merges.is_empty(), "{label}: gh pr merge never ran");
        }
        let mut host = FakeHost {
            pr: Some(pr_lookup(pr::PrState::Open, "abc")),
            tip: Some("abc".into()),
            merge_error: Some(
                "Pull request is not mergeable: the base branch policy prohibits the merge.".into(),
            ),
            ..FakeHost::default()
        };
        let error = pr::merge_row(&mut host, &row, MergeMethod::Squash).expect_err("gh refused");
        assert_eq!(error.code(), "merge-failed");
        assert!(error.message().contains("base branch policy"));
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn cleanup_refuses_a_mismatched_removal_target_without_host_or_domain_mutation() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let mut launch = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut launch,
        )
        .expect("dispatch");
        let before = state.clone();
        let mut host = FakeHost {
            cleanup: Some(CleanupInspection {
                unreachable_remote: None,
                warning: None,
                base_available: true,
                worktree_exists: true,
                dirty: false,
                dirty_files: Vec::new(),
                checked_out_elsewhere: false,
                branch_merged: true,
                workspace_exists: true,
                target_matches: false,
            }),
            ..FakeHost::default()
        };

        assert_eq!(
            clean_with_host(&mut state, id, HostKind::Herdr, &mut host),
            Err(CleanupError::WorktreeMismatch)
        );
        assert_eq!(host.removed_herdr, 0);
        assert_eq!(host.removed_git, 0);
        assert_eq!(host.deleted_branches, 0);
        assert_eq!(
            serde_json::to_value(&state).unwrap(),
            serde_json::to_value(&before).unwrap()
        );
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn dispatch_records_and_reuses_the_creation_base_while_legacy_cleanup_keeps_the_branch() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let mut launch = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        let dispatched = run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut launch,
        )
        .expect("dispatch");
        assert_eq!(dispatched.record.base.as_deref(), Some("main"));
        assert_eq!(launch.created_bases, vec![Some("main".into())]);

        // Records from before exact base tracking: no base at all, or a short base without
        // `base_ref`. Both clean the worktree but keep the branch, even when reported merged.
        for base in [None, Some("main")] {
            let (mut legacy, legacy_id) = task();
            legacy
                .record_dispatch(
                    legacy_id,
                    Dispatch {
                        argv: vec!["agent".into()],
                        worktree: "/tmp/worktree".into(),
                        branch: "tsk/t1-legacy".into(),
                        base: base.map(str::to_string),
                        base_ref: None,
                        base_commit: None,
                        base_remote: None,
                        host: crate::domain::AgentHost::Herdr,
                        session: "w9".into(),
                        at: SystemTime::now(),
                        cleaned: false,
                    },
                )
                .expect("legacy dispatch");
            let mut cleanup = FakeHost {
                cleanup: Some(CleanupInspection {
                    unreachable_remote: None,
                    warning: None,
                    base_available: true,
                    worktree_exists: true,
                    dirty: false,
                    dirty_files: Vec::new(),
                    checked_out_elsewhere: false,
                    branch_merged: true,
                    workspace_exists: true,
                    target_matches: true,
                }),
                ..FakeHost::default()
            };
            let result = clean_with_host(&mut legacy, legacy_id, HostKind::Herdr, &mut cleanup)
                .expect("clean");
            assert_eq!(cleanup.inspected_bases, vec![base.map(str::to_string)]);
            assert_eq!(result.worktree, WorktreeCleanup::Removed, "base {base:?}");
            assert_eq!(result.branch, BranchCleanup::Kept, "base {base:?}");
            assert_eq!(
                result.branch_reason,
                Some(BranchRetentionReason::NoRecordedBase),
                "base {base:?}"
            );
            assert_eq!(cleanup.deleted_branches, 0, "base {base:?}");
            let shown = crate::cli::presenter::cleaned(result.clone(), false).stdout;
            assert!(
                shown.contains("(kept, no recorded base; branch retained)"),
                "base {base:?}: {shown}"
            );
        }
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn explicit_base_and_one_off_override_leave_task_preference_unchanged() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        state.set_base(id, Some("saved-base".into())).unwrap();
        let mut launch = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        let dispatched = run_with_host_base(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            Some("override"),
            &mut launch,
        )
        .unwrap();
        assert_eq!(dispatched.record.base.as_deref(), Some("override"));
        assert_eq!(state.get(id).unwrap().base.as_deref(), Some("saved-base"));
        assert_eq!(launch.created_bases, vec![Some("override".into())]);
        let mut again = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        let relaunched = run_with_host_base(
            &mut state,
            id,
            &profiles,
            true,
            HostKind::Herdr,
            Some("different"),
            &mut again,
        )
        .unwrap();
        assert_eq!(relaunched.record.base.as_deref(), Some("override"));
        assert!(again.created_bases.is_empty());
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn cleaned_dispatch_again_recreates_removed_and_retained_branches() {
        let (path, profiles) = profiles();
        for branch_exists in [false, true] {
            let (mut state, id) = task();
            let mut launch = FakeHost {
                git: true,
                ..FakeHost::default()
            };
            run_with_host(
                &mut state,
                id,
                &profiles,
                false,
                HostKind::Herdr,
                &mut launch,
            )
            .expect("dispatch");
            let mut clean = FakeHost {
                cleanup: Some(CleanupInspection {
                    unreachable_remote: None,
                    warning: None,
                    base_available: true,
                    worktree_exists: false,
                    dirty: false,
                    dirty_files: Vec::new(),
                    checked_out_elsewhere: false,
                    branch_merged: false,
                    workspace_exists: false,
                    target_matches: true,
                }),
                ..FakeHost::default()
            };
            clean_with_host(&mut state, id, HostKind::Herdr, &mut clean).expect("clean");

            let mut again = FakeHost {
                git: true,
                ..FakeHost::default()
            };
            let result =
                run_with_host(&mut state, id, &profiles, true, HostKind::Herdr, &mut again)
                    .expect("recreate cleaned dispatch");
            assert!(!result.record.cleaned);
            assert_eq!(again.creates, 1, "existing branch: {branch_exists}");
            assert_eq!(again.roots, 0);
        }
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn cleaned_marker_is_optional() {
        let record = Dispatch {
            argv: vec!["agent".into()],
            worktree: "/tmp/worktree".into(),
            branch: "tsk/t1-task".into(),
            base: None,
            base_ref: None,
            base_commit: None,
            base_remote: None,
            host: crate::domain::AgentHost::Herdr,
            session: "w1".into(),
            at: SystemTime::now(),
            cleaned: false,
        };
        let value = serde_json::to_value(&record).unwrap();
        assert!(value.get("base").is_none());
        assert!(value.get("cleaned").is_none());
        let mut cleaned = record;
        cleaned.cleaned = true;
        assert_eq!(serde_json::to_value(cleaned).unwrap()["cleaned"], true);
    }

    #[test]
    fn cleanup_refusal_codes_are_stable() {
        assert_eq!(CleanupError::NotDispatched.code(), "not-dispatched");
        assert_eq!(CleanupError::AlreadyCleaned.code(), "already-cleaned");
        assert_eq!(CleanupError::DirtyWorktree.code(), "dirty-worktree");
        assert_eq!(CleanupError::WorktreeMismatch.code(), "worktree-mismatch");
        assert_eq!(CleanupError::DispatchChanged.code(), "dispatch-changed");
        assert_eq!(CleanupError::Host("failed".into()).code(), "host-failed");
    }

    fn names(title: &str) -> (String, String) {
        let names = DispatchNames::new(7, title);
        (names.branch(7, 1), names.label)
    }

    #[test]
    fn dispatch_names_keep_short_titles_whole() {
        assert_eq!(
            names("  Hello, WORLD!! "),
            ("tsk/t7-hello-world".into(), "T7 Hello, WORLD!!".into())
        );
    }

    #[test]
    fn dispatch_names_cut_long_titles_at_a_word_boundary_within_30() {
        assert_eq!(
            names("up/down is reveresd in project selector"),
            (
                "tsk/t7-up-down-is-reveresd-in-project".into(),
                "T7 up/down is reveresd in project…".into()
            )
        );
        assert_eq!(
            names("Shorter dispatch branch, worktree, and workspace names"),
            (
                "tsk/t7-shorter-dispatch-branch".into(),
                "T7 Shorter dispatch branch…".into()
            )
        );
    }

    #[test]
    fn dispatch_names_split_words_on_every_separator_not_only_whitespace() {
        assert_eq!(
            names("fix parser/lexer_tokenizer_overflow bug"),
            (
                "tsk/t7-fix-parser-lexer-tokenizer".into(),
                "T7 fix parser/lexer_tokenizer…".into()
            )
        );
    }

    #[test]
    fn dispatch_names_keep_a_slug_of_exactly_30_without_ellipsis() {
        let thirty = "abcdefghij abcdefghi abcdefghi";
        assert_eq!(cut_title(thirty).0.chars().count(), 30);
        assert_eq!(
            names(thirty),
            (
                "tsk/t7-abcdefghij-abcdefghi-abcdefghi".into(),
                "T7 abcdefghij abcdefghi abcdefghi".into()
            )
        );
        assert_eq!(names(&format!("{thirty} x")).1, format!("T7 {thirty}…"));
    }

    #[test]
    fn dispatch_names_let_symbol_only_tokens_cost_nothing() {
        assert_eq!(
            names("abcdefghij abcdefghi abcdefghi 🚀"),
            (
                "tsk/t7-abcdefghij-abcdefghi-abcdefghi".into(),
                "T7 abcdefghij abcdefghi abcdefghi 🚀".into()
            )
        );
        assert_eq!(
            names("Bump deps (serde, tokio, clap) — CI"),
            (
                "tsk/t7-bump-deps-serde-tokio-clap-ci".into(),
                "T7 Bump deps (serde, tokio, clap) — CI".into()
            )
        );
        let rockets = "🚀".repeat(31);
        assert_eq!(
            names(&format!("{rockets} fix")),
            ("tsk/t7-fix".into(), format!("T7 {rockets} fix"))
        );
    }

    #[test]
    fn dispatch_names_hard_cut_a_first_word_longer_than_30_in_slug_and_label() {
        let (branch, label) = names(&format!("{} tail", "a".repeat(40)));
        assert_eq!(branch, format!("tsk/t7-{}", "a".repeat(30)));
        assert_eq!(label, format!("T7 {}…", "a".repeat(30)));
        // The label cut lands where the slug cut does, past leading symbols.
        let (branch, label) = names(&format!("!!!{}", "a".repeat(31)));
        assert_eq!(branch, format!("tsk/t7-{}", "a".repeat(30)));
        assert_eq!(label, format!("T7 !!!{}…", "a".repeat(30)));
    }

    #[test]
    fn dispatch_names_cut_multibyte_words_at_character_boundaries() {
        let (branch, label) = names(&"é".repeat(40));
        assert_eq!(branch, format!("tsk/t7-{}", "é".repeat(30)));
        assert_eq!(label, format!("T7 {}…", "é".repeat(30)));
        // `İ` lowercases to two characters; the cut never splits that pair.
        let (branch, label) = names(&"İ".repeat(20));
        assert_eq!(branch, format!("tsk/t7-{}", "i\u{307}".repeat(15)));
        assert_eq!(label, format!("T7 {}…", "İ".repeat(15)));
    }

    #[test]
    fn dispatch_names_drop_the_slug_for_a_symbols_only_title() {
        assert_eq!(names("!!! ???"), ("tsk/t7".into(), "T7 !!! ???".into()));
        assert_eq!(names("🚀"), ("tsk/t7".into(), "T7 🚀".into()));
        let long = "🚀 ".repeat(40);
        assert_eq!(
            names(&long),
            ("tsk/t7".into(), format!("T7 {}", long.trim()))
        );
        assert_eq!(DispatchNames::new(7, "!!!").branch(7, 2), "tsk/t7-2");
    }

    #[test]
    fn dispatch_names_keep_unicode_letters_and_digits() {
        assert_eq!(
            names("Café crème 🚀 launch"),
            (
                "tsk/t7-café-crème-launch".into(),
                "T7 Café crème 🚀 launch".into()
            )
        );
        assert_eq!(
            names("東京 タワー２"),
            ("tsk/t7-東京-タワー２".into(), "T7 東京 タワー２".into())
        );
        let long =
            "修复项目 选择器上下 方向颠倒问题 以及其他 一些很长的标题文字 还有更多内容在这里";
        let (branch, label) = names(long);
        assert_eq!(branch, "tsk/t7-修复项目-选择器上下-方向颠倒问题-以及其他");
        assert_eq!(label, "T7 修复项目 选择器上下 方向颠倒问题 以及其他…");
    }

    #[test]
    fn system_host_treats_local_remote_and_worktree_names_as_taken() {
        let root = std::env::temp_dir().join(format!(
            "tsk-dispatch-taken-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let project = root.join("repo");
        fs::create_dir_all(&project).expect("mkdir");
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(&project)
                .args(args)
                .output()
                .expect("run git");
            assert!(output.status.success(), "{args:?}: {output:?}");
        };
        git(&["init", "-q"]);
        git(&[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ]);
        git(&["branch", "tsk/t1-local"]);
        git(&["update-ref", "refs/remotes/origin/tsk/t2-remote", "HEAD"]);
        let worktree = root.join("tsk-t3-dir");
        git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            "elsewhere",
            worktree.to_str().unwrap(),
        ]);

        // Left behind at the checkout path a dispatch would take, unregistered and branchless.
        let worktrees = root.join("state/worktrees");
        fs::create_dir_all(worktrees.join("repo/tsk-t4-leftover")).expect("mkdir");

        for (branch, taken) in [
            ("tsk/t1-local", true),
            ("tsk/t2-remote", true),
            ("tsk/t3-dir", true),
            ("tsk/t4-leftover", true),
            ("tsk/t1", false),
            ("tsk/t1-local-2", false),
            ("tsk/t4-leftover-2", false),
        ] {
            assert_eq!(
                system_branch_taken(&project, branch, Some(&worktrees)),
                Ok(taken),
                "{branch}"
            );
        }
        assert!(system_branch_taken(&root, "tsk/t1", Some(&worktrees)).is_err());

        // A Unicode branch checks out in an ASCII directory, which can collide.
        assert_eq!(
            herdr_worktree_directory("tsk/t6-café-東京-x"),
            "tsk-t6-caf-x"
        );
        fs::create_dir_all(worktrees.join("repo/tsk-t6-caf-x")).expect("mkdir");
        assert_eq!(
            system_branch_taken(&project, "tsk/t6-café-東京-x", Some(&worktrees)),
            Ok(true)
        );

        // Unicode slugs stay valid branch names.
        let branch = DispatchNames::new(5, "Café 東京 İstanbul — ünïcode").branch(5, 2);
        git(&["check-ref-format", "--branch", &branch]);
        git(&["branch", &branch]);
        assert_eq!(system_branch_taken(&project, &branch, None), Ok(true));
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn first_dispatch_hands_the_cut_label_and_suffixed_branch_to_herdr_and_the_agent() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let title = "Shorter dispatch branch, worktree, and workspace names";
        state
            .edit(
                id,
                title,
                None,
                state.get(id).expect("task").scope.clone(),
                None,
            )
            .expect("retitle");
        let mut host = FakeHost {
            git: true,
            taken: vec!["tsk/t1-shorter-dispatch-branch".into()],
            ..FakeHost::default()
        };
        let result = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect("dispatch");
        let branch = "tsk/t1-shorter-dispatch-branch-2";
        assert_eq!(result.record.branch, branch);
        assert_eq!(host.created_labels, ["T1 Shorter dispatch branch…"]);
        assert!(result.record.argv.iter().any(|arg| arg == branch));
        assert!(host.launchers[0].1.contains(branch));
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn again_keeps_recorded_names_after_a_retitle_and_never_rechecks_them() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let mut first = FakeHost {
            git: true,
            taken: vec!["tsk/t1-ship-dispatch".into()],
            ..FakeHost::default()
        };
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut first,
        )
        .expect("dispatch");
        let recorded = "tsk/t1-ship-dispatch-2";
        let scope = state.get(id).expect("task").scope.clone();
        state
            .edit(
                id,
                "A much longer title that the slug has to cut",
                None,
                scope,
                None,
            )
            .expect("retitle");
        // Any name probe on a relaunch would fail it: the recorded branch is reused as-is.
        let probe_fails = || FakeHost {
            git: true,
            fail_taken: Some("name probe must not run on --again".into()),
            ..FakeHost::default()
        };

        let mut live = probe_fails();
        let result = run_with_host(&mut state, id, &profiles, true, HostKind::Herdr, &mut live)
            .expect("again live");
        assert_eq!(result.record.branch, recorded);
        assert_eq!(live.creates, 0);

        let mut clean = FakeHost {
            cleanup: Some(CleanupInspection {
                unreachable_remote: None,
                warning: None,
                base_available: true,
                worktree_exists: false,
                dirty: false,
                dirty_files: Vec::new(),
                checked_out_elsewhere: false,
                branch_merged: false,
                workspace_exists: false,
                target_matches: true,
            }),
            ..FakeHost::default()
        };
        clean_with_host(&mut state, id, HostKind::Herdr, &mut clean).expect("clean");
        let mut recreate = probe_fails();
        recreate.taken = vec![recorded.into()];
        let result = run_with_host(
            &mut state,
            id,
            &profiles,
            true,
            HostKind::Herdr,
            &mut recreate,
        )
        .expect("again cleaned");
        assert_eq!(result.record.branch, recorded);
        assert_eq!(
            recreate.created_labels,
            ["T1 A much longer title that the…"]
        );
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn first_dispatch_appends_a_suffix_past_taken_branch_names() {
        let (path, profiles) = profiles();
        let (mut state, id) = task();
        let mut host = FakeHost {
            git: true,
            taken: vec![
                "tsk/t1-ship-dispatch".into(),
                "tsk/t1-ship-dispatch-2".into(),
            ],
            ..FakeHost::default()
        };
        let result = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect("dispatch");
        assert_eq!(result.record.branch, "tsk/t1-ship-dispatch-3");
        assert_eq!(host.created_labels, ["T1 Ship Dispatch!!!"]);

        let (mut state, id) = task();
        let mut host = FakeHost {
            git: true,
            fail_taken: Some("git timed out".into()),
            ..FakeHost::default()
        };
        let error = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect_err("unanswered name check refuses");
        assert!(matches!(error, DispatchError::Host(_)), "{error}");
        assert_eq!(host.creates, 0);
        assert!(state.get(id).expect("task").dispatch.is_none());
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn a_bad_worktree_root_refuses_as_agent_config_before_anything_is_created() {
        let (path, profiles) = profiles();
        let bad_root = || FakeHost {
            git: true,
            fail_root: Some("config.toml: [dispatch] worktrees must be a string".into()),
            ..FakeHost::default()
        };
        let refused = |error: &DispatchError| {
            matches!(error, DispatchError::AgentConfig(reason)
                if reason == "config.toml: [dispatch] worktrees must be a string")
        };

        // A first dispatch.
        let (mut state, id) = task();
        let before = serde_json::to_string(&state).expect("state");
        let mut host = bad_root();
        let error = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect_err("bad root refuses");
        assert!(refused(&error), "{error}");
        assert_eq!(host.creates, 0);
        assert!(host.runs.is_empty() && host.launchers.is_empty());
        assert_eq!(serde_json::to_string(&state).expect("state"), before);

        // The preview.
        let error = preview_prompt(&state, id, &profiles, None, &mut bad_root())
            .expect_err("bad root refuses the preview");
        assert!(refused(&error), "{error}");

        // A relaunch after cleanup recreates the worktree, so it refuses too.
        let mut host = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect("dispatch");
        let mut clean = FakeHost {
            cleanup: Some(CleanupInspection {
                unreachable_remote: None,
                warning: None,
                base_available: true,
                worktree_exists: false,
                dirty: false,
                dirty_files: Vec::new(),
                checked_out_elsewhere: false,
                branch_merged: false,
                workspace_exists: false,
                target_matches: true,
            }),
            ..FakeHost::default()
        };
        clean_with_host(&mut state, id, HostKind::Herdr, &mut clean).expect("clean");
        let cleaned = serde_json::to_string(&state).expect("state");
        let mut host = bad_root();
        let error = run_with_host(&mut state, id, &profiles, true, HostKind::Herdr, &mut host)
            .expect_err("bad root refuses the recreate");
        assert!(refused(&error), "{error}");
        assert_eq!(host.creates, 0);
        assert!(host.runs.is_empty() && host.launchers.is_empty());
        assert_eq!(serde_json::to_string(&state).expect("state"), cleaned);
        fs::remove_dir_all(path).expect("cleanup");
    }

    #[test]
    fn system_inspection_sees_the_branch_checked_out_in_another_worktree() {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "tsk-dispatch-elsewhere-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let project = root.join("repo");
        std::fs::create_dir_all(&project).expect("mkdir");
        let git = |dir: &Path, args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .expect("run git");
            assert!(output.status.success(), "{args:?}: {output:?}");
        };
        git(&project, &["init", "-q"]);
        git(
            &project,
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ],
        );
        let worktree = root.join("repo-t1");
        git(
            &project,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "tsk/t1-x",
                worktree.to_str().unwrap(),
            ],
        );
        let record = Dispatch {
            argv: vec!["agent".into()],
            worktree: worktree.to_string_lossy().into_owned(),
            branch: "tsk/t1-x".into(),
            base: None,
            base_ref: None,
            base_commit: None,
            base_remote: None,
            host: crate::domain::AgentHost::Herdr,
            session: "w9".into(),
            at: SystemTime::now(),
            cleaned: false,
        };
        let inspect = || {
            SystemDispatchHost::in_state_dir(root.join("state"))
                .inspect_cleanup(&project, &record, HostKind::Standalone)
                .expect("inspect")
        };
        assert!(
            !inspect().checked_out_elsewhere,
            "the dispatch's own worktree is not elsewhere"
        );
        let second = root.join("repo-t1-again");
        git(
            &project,
            &[
                "worktree",
                "add",
                "-q",
                "--force",
                second.to_str().unwrap(),
                "tsk/t1-x",
            ],
        );
        let inspection = inspect();
        assert!(inspection.worktree_exists);
        assert!(
            inspection.checked_out_elsewhere,
            "a second checkout keeps the branch, so the card must say so"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn system_inspection_converges_a_pruned_missing_worktree_before_the_registration_gate() {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "tsk-dispatch-prune-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let project = root.join("repo");
        std::fs::create_dir_all(&project).expect("mkdir");
        let git = |dir: &Path, args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .expect("run git");
            assert!(output.status.success(), "{args:?}: {output:?}");
        };
        git(&project, &["init", "-q"]);
        git(
            &project,
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ],
        );
        let worktree = root.join("repo-t1");
        git(
            &project,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "tsk/t1-x",
                worktree.to_str().unwrap(),
            ],
        );
        // Deleted by hand and pruned: git no longer lists it.
        std::fs::remove_dir_all(&worktree).expect("remove worktree");
        git(&project, &["worktree", "prune"]);

        let record = Dispatch {
            argv: vec!["agent".into()],
            worktree: worktree.to_string_lossy().into_owned(),
            branch: "tsk/t1-x".into(),
            base: None,
            base_ref: None,
            base_commit: None,
            base_remote: None,
            host: crate::domain::AgentHost::Herdr,
            session: "w9".into(),
            at: SystemTime::now(),
            cleaned: false,
        };
        let inspection = SystemDispatchHost::in_state_dir(root.join("state"))
            .inspect_cleanup(&project, &record, HostKind::Standalone)
            .expect("inspect");
        assert!(!inspection.worktree_exists);
        assert!(
            inspection.target_matches,
            "a missing worktree converges, it is not a mismatch"
        );

        // The project root is never a removal target, whatever git lists.
        let root_record = Dispatch {
            worktree: project.to_string_lossy().into_owned(),
            ..record
        };
        let inspection = SystemDispatchHost::in_state_dir(root.join("state"))
            .inspect_cleanup(&project, &root_record, HostKind::Standalone)
            .expect("inspect root");
        assert!(!inspection.target_matches);

        // Inside Herdr these early answers never asked about the workspace, so they must
        // not read as an already closed one.
        let unresolvable = Dispatch {
            worktree: root
                .join("gone")
                .join("repo-t1")
                .to_string_lossy()
                .into_owned(),
            ..root_record.clone()
        };
        for record in [&root_record, &unresolvable] {
            let inspection = SystemDispatchHost::in_state_dir(root.join("state"))
                .inspect_cleanup(&project, record, HostKind::Herdr)
                .expect("inspect early answer");
            assert!(!inspection.target_matches, "{}", record.worktree);
            assert_eq!(
                untouched_workspace(HostKind::Herdr, &inspection),
                WorkspaceCleanup::Kept,
                "{}",
                record.worktree
            );
        }

        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod herdr_outcome_tests {
    use super::{pane_agent_outcome, prompt_outcome, PaneAgent, PromptError};

    fn error(code: &str) -> Vec<u8> {
        format!(r#"{{"error":{{"code":"{code}","message":"{code} happened"}}}}"#).into_bytes()
    }

    #[test]
    fn a_prompt_outcome_separates_a_waiting_agent_from_other_failures() {
        assert_eq!(prompt_outcome(true, b""), Ok(()));
        assert_eq!(
            prompt_outcome(false, &error("agent_blocked")),
            Err(PromptError::AgentBlocked)
        );
        assert_eq!(
            prompt_outcome(false, &error("agent_not_found")),
            Err(PromptError::Failed(
                "herdr: agent_not_found happened".into()
            ))
        );
        assert_eq!(
            prompt_outcome(false, b"plain text failure\n"),
            Err(PromptError::Failed("plain text failure".into()))
        );
        assert_eq!(
            prompt_outcome(false, b""),
            Err(PromptError::Failed("herdr failed".into()))
        );
    }

    #[test]
    fn a_pane_agent_outcome_reads_the_live_name() {
        let named = br#"{"result":{"agent":{"name":"t12-claude","pane_id":"w1:p1"}}}"#;
        assert_eq!(
            pane_agent_outcome(true, named, b""),
            Ok(PaneAgent::Present {
                name: Some("t12-claude".into())
            })
        );
        let unnamed = br#"{"result":{"agent":{"pane_id":"w1:p1"}}}"#;
        assert_eq!(
            pane_agent_outcome(true, unnamed, b""),
            Ok(PaneAgent::Present { name: None })
        );
        assert_eq!(
            pane_agent_outcome(false, b"", &error("agent_not_found")),
            Ok(PaneAgent::Absent)
        );
        assert!(pane_agent_outcome(false, b"", &error("server_down")).is_err());
        assert!(pane_agent_outcome(true, b"not json", b"").is_err());
    }
}

/// A Herdr server restart clears every agent's name but keeps pane labels: delivery finds the
/// agent's pane by its label and names an unnamed agent in that pane, inside the worktree,
/// again before it sends.
#[cfg(test)]
mod herdr_restart_tests {
    use std::collections::VecDeque;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, SystemTime};

    use serde_json::json;

    use super::*;
    use crate::domain::{ProvenanceOrigin, TaskScope};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    /// A scratch worktree, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "tsk-herdr-restart-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            fs::create_dir_all(dir.join("worktree/src")).expect("worktree");
            fs::create_dir_all(dir.join("worktree-other")).expect("sibling");
            fs::create_dir_all(dir.join("elsewhere")).expect("elsewhere");
            Self(dir)
        }
        fn worktree(&self) -> PathBuf {
            self.0.join("worktree")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// The pane `w2:p1`: its agent's live name, its label and cwd, and what a rename does.
    #[derive(Default)]
    struct Pane {
        /// `None`: no agent in the pane.
        agent: Option<Option<String>>,
        /// Names the agent reads after each rename lands, oldest first; else the rename's name.
        after_rename: VecDeque<Option<String>>,
        anchor: PaneAnchor,
        rename_error: Option<RenameError>,
        renames: Vec<String>,
        labels: Vec<String>,
        prompts: Vec<String>,
        /// `pane get` reads of the pane's label and cwd.
        anchor_reads: usize,
    }

    impl DispatchHost for Pane {
        fn is_git_repo(&mut self, _: &Path) -> Result<bool, String> {
            Ok(true)
        }
        fn create_worktree(
            &mut self,
            _: &Path,
            _: &str,
            _: Option<&str>,
            _: &str,
        ) -> Result<CreatedWorktree, String> {
            Err("unused".into())
        }
        fn root_pane(&mut self, _: &str) -> Result<String, RootPaneError> {
            Ok("w2:p1".into())
        }
        fn run_in_pane(&mut self, _: &str, _: &str) -> Result<(), String> {
            Err("unused".into())
        }
        fn pane_agent(&mut self, _: &str) -> Result<PaneAgent, String> {
            Ok(match &self.agent {
                Some(name) => PaneAgent::Present { name: name.clone() },
                None => PaneAgent::Absent,
            })
        }
        fn pane_anchor(&mut self, _: &str) -> Result<PaneAnchor, String> {
            self.anchor_reads += 1;
            Ok(self.anchor.clone())
        }
        fn rename_agent(&mut self, _: &str, name: &str) -> Result<(), RenameError> {
            self.renames.push(name.into());
            if let Some(error) = self.rename_error.clone() {
                return Err(error);
            }
            let next = self
                .after_rename
                .pop_front()
                .unwrap_or_else(|| Some(name.into()));
            self.agent = Some(next);
            Ok(())
        }
        fn label_pane(&mut self, _: &str, label: &str) -> Result<(), String> {
            self.labels.push(label.into());
            self.anchor.label = Some(label.into());
            Ok(())
        }
        fn prompt_agent(&mut self, _: &str, text: &str) -> Result<(), PromptError> {
            self.prompts.push(text.into());
            Ok(())
        }
    }

    fn dispatched(worktree: &Path, host: AgentHost) -> Task {
        let mut state = DomainState::new();
        let id = state
            .create_assigned(
                "Restarted",
                None,
                TaskScope::Project {
                    path: "/repos/app".into(),
                },
                ProvenanceOrigin::Manual,
                None,
                Some("claude".into()),
            )
            .expect("task");
        state.assign_numbers_for_persistence();
        let mut task = state.get(id).expect("task").clone();
        task.dispatch = Some(Dispatch {
            argv: vec!["claude".into()],
            worktree: worktree.to_string_lossy().into_owned(),
            branch: "tsk/t1-restarted".into(),
            base: None,
            base_ref: None,
            base_commit: None,
            base_remote: None,
            host,
            session: "w2".into(),
            at: SystemTime::now(),
            cleaned: false,
        });
        task
    }

    fn expected(task: &Task) -> String {
        agent_name(task.number.expect("number"), "claude")
    }

    /// The pane after a restart: an unnamed agent, the label tsk set, a cwd in the worktree.
    fn restored(task: &Task, cwd: &Path) -> Pane {
        Pane {
            agent: Some(None),
            anchor: PaneAnchor {
                label: Some(expected(task)),
                cwd: Some(cwd.to_string_lossy().into_owned()),
            },
            ..Pane::default()
        }
    }

    fn unnamed() -> AgentCheck {
        AgentCheck::Running {
            pane: "w2:p1".into(),
            name: None,
            label: None,
        }
    }

    /// The route's pane list shows the pane's label: the send reads no label again, so a
    /// Herdr reply costs the pane list, two agent reads and the prompt. A pane the route saw
    /// unlabelled is read fresh before it is labelled, as before.
    #[test]
    fn a_reply_to_a_pane_the_route_saw_labelled_reads_its_label_no_more() {
        let scratch = Scratch::new();
        let task = dispatched(&scratch.worktree(), AgentHost::Herdr);
        let running = |label: Option<String>| AgentCheck::Running {
            pane: "w2:p1".into(),
            name: Some(expected(&task)),
            label,
        };
        for seen in [Some(expected(&task)), Some("my label".to_string())] {
            let mut host = Pane {
                agent: Some(Some(expected(&task))),
                ..Pane::default()
            };
            let delivery = deliver_reply(&task, &running(seen), "unblocked", None, &mut host);
            assert_eq!(delivery, Some(Delivery::Sent));
            assert_eq!(host.prompts.len(), 1);
            assert_eq!(host.anchor_reads, 0, "no label read");
            assert!(host.labels.is_empty(), "a labelled pane keeps its label");
        }
        let mut host = Pane {
            agent: Some(Some(expected(&task))),
            ..Pane::default()
        };
        let delivery = deliver_reply(&task, &running(None), "unblocked", None, &mut host);
        assert_eq!(delivery, Some(Delivery::Sent));
        assert_eq!(host.anchor_reads, 1, "read fresh before labelling");
        assert_eq!(host.labels, [expected(&task)]);
    }

    #[test]
    fn a_herdr_pane_list_gives_the_agent_pane_with_its_label() {
        let list = serde_json::json!({"result": {"panes": [
            {"pane_id": "w1:p1", "label": ""},
            {"pane_id": "w1:p2", "label": "t1-claude"},
        ]}});
        assert_eq!(
            herdr_agent_pane_labelled(&list, Some("t1-claude")),
            Some(("w1:p2".into(), Some("t1-claude".into())))
        );
        // No pane carries the name: the root pane, whose empty label is none.
        assert_eq!(
            herdr_agent_pane_labelled(&list, Some("t2-claude")),
            Some(("w1:p1".into(), None))
        );
        assert_eq!(herdr_agent_pane(&list, None), Some("w1:p1".into()));
        assert_eq!(
            herdr_agent_pane_labelled(&serde_json::json!({"result": {"panes": []}}), None),
            None
        );
    }

    #[test]
    fn an_unnamed_agent_in_its_labelled_pane_inside_the_worktree_is_named_again_then_sent() {
        let scratch = Scratch::new();
        let task = dispatched(&scratch.worktree(), AgentHost::Herdr);
        // A subdirectory of the worktree counts, as does the worktree spelled another way.
        for cwd in [
            scratch.worktree(),
            scratch.worktree().join("src"),
            scratch.0.join("elsewhere/../worktree"),
        ] {
            let mut host = restored(&task, &cwd);
            let delivery = deliver_reply(&task, &unnamed(), "unblocked", Some("yes"), &mut host);
            assert_eq!(delivery, Some(Delivery::Sent), "{cwd:?}");
            assert_eq!(host.renames, [expected(&task)]);
            assert_eq!(host.prompts.len(), 1);
            assert!(
                host.prompts[0].ends_with("unblocked] yes"),
                "{:?}",
                host.prompts
            );
            assert!(host.labels.is_empty(), "the label was already there");
        }
    }

    #[test]
    fn an_unnamed_agent_outside_its_labelled_pane_or_worktree_never_receives_anything() {
        let scratch = Scratch::new();
        let task = dispatched(&scratch.worktree(), AgentHost::Herdr);
        let worktree = scratch.worktree();
        let reassigned = agent_name(task.number.expect("n"), "pi");
        type Tweak = Box<dyn Fn(&mut Pane)>;
        let cases: Vec<(&str, Tweak, usize, Delivery)> = vec![
            (
                "no label",
                Box::new(|pane| pane.anchor.label = None),
                0,
                Delivery::NotInPane,
            ),
            (
                "label of the task's earlier assignee",
                Box::new(move |pane| pane.anchor.label = Some(reassigned.clone())),
                0,
                Delivery::NotInPane,
            ),
            (
                "cwd outside the worktree",
                Box::new({
                    let elsewhere = scratch.0.join("elsewhere");
                    move |pane| pane.anchor.cwd = Some(elsewhere.to_string_lossy().into())
                }),
                0,
                Delivery::NotInPane,
            ),
            (
                "cwd a sibling sharing the worktree's prefix",
                Box::new({
                    let sibling = format!("{}-other", worktree.to_string_lossy());
                    move |pane| pane.anchor.cwd = Some(sibling.clone())
                }),
                0,
                Delivery::NotInPane,
            ),
            (
                "no cwd",
                Box::new(|pane| pane.anchor.cwd = None),
                0,
                Delivery::NotInPane,
            ),
            (
                "name taken by another agent",
                Box::new(|pane| {
                    pane.rename_error = Some(RenameError::Refused("agent_name_taken".into()))
                }),
                1,
                Delivery::NotInPane,
            ),
            (
                "Herdr fails the rename",
                Box::new(|pane| pane.rename_error = Some(RenameError::Failed("boom".into()))),
                1,
                Delivery::Unreachable("boom".into()),
            ),
            (
                "another name lands before the send",
                Box::new(|pane| pane.after_rename = [Some("t99-other".into())].into()),
                1,
                Delivery::NotInPane,
            ),
        ];
        for (case, tweak, renames, refusal) in cases {
            let mut host = restored(&task, &worktree);
            tweak(&mut host);
            let delivery = deliver_reply(&task, &unnamed(), "unblocked", Some("yes"), &mut host);
            assert_eq!(delivery, Some(refusal), "{case}");
            assert_eq!(host.renames.len(), renames, "{case}");
            assert!(host.prompts.is_empty(), "{case}: nothing is sent");
            assert!(host.labels.is_empty(), "{case}: no label is written");
        }
    }

    #[test]
    fn a_differently_named_agent_or_a_rex_dispatch_is_never_renamed() {
        let scratch = Scratch::new();
        let worktree = scratch.worktree();

        // Another agent's live name, in the check or on the read right before the send.
        let task = dispatched(&worktree, AgentHost::Herdr);
        let other = AgentCheck::Running {
            pane: "w2:p1".into(),
            name: Some("t99-other".into()),
            label: None,
        };
        let mut host = restored(&task, &worktree);
        assert_eq!(
            deliver_reply(&task, &other, "unblocked", None, &mut host),
            Some(Delivery::NotInPane)
        );
        let mut host = restored(&task, &worktree);
        host.agent = Some(Some("t99-other".into()));
        assert_eq!(
            deliver_reply(&task, &unnamed(), "unblocked", None, &mut host),
            Some(Delivery::NotInPane)
        );
        assert!(host.renames.is_empty() && host.prompts.is_empty());

        // Rex is untouched: an unnamed block is never its agent.
        let task = dispatched(&worktree, AgentHost::Rex);
        for check_name in [None, Some(expected(&task))] {
            let check = AgentCheck::Running {
                pane: "w2:p1".into(),
                name: check_name,
                label: None,
            };
            let mut host = restored(&task, &worktree);
            assert_eq!(
                deliver_reply(&task, &check, "unblocked", None, &mut host),
                Some(Delivery::NotInPane)
            );
            assert!(host.renames.is_empty() && host.prompts.is_empty());
        }
    }

    #[test]
    fn a_send_to_a_named_herdr_agent_labels_an_unlabelled_pane_and_keeps_any_other_label() {
        let scratch = Scratch::new();
        let worktree = scratch.worktree();
        let task = dispatched(&worktree, AgentHost::Herdr);
        let named = AgentCheck::Running {
            pane: "w2:p1".into(),
            name: Some(expected(&task)),
            label: None,
        };
        for (label, written) in [
            (None, vec![expected(&task)]),
            (Some(expected(&task)), vec![]),
            (Some("my notes".to_string()), vec![]),
        ] {
            let mut host = restored(&task, &worktree);
            host.agent = Some(Some(expected(&task)));
            host.anchor.label = label.clone();
            assert_eq!(
                deliver_reply(&task, &named, "reply", Some("yes"), &mut host),
                Some(Delivery::Sent)
            );
            assert_eq!(host.labels, written, "{label:?}");
            assert!(host.renames.is_empty());
        }

        // Nothing is labelled when nothing was sent.
        let mut host = restored(&task, &worktree);
        host.agent = Some(Some(expected(&task)));
        host.anchor.label = None;
        host.agent = Some(Some("t99-other".into()));
        assert_eq!(
            deliver_reply(&task, &named, "reply", Some("yes"), &mut host),
            Some(Delivery::NotInPane)
        );
        assert!(host.labels.is_empty());
    }

    #[test]
    fn a_deleted_worktree_a_stale_cwd_still_names_is_never_inside() {
        let scratch = Scratch::new();
        let gone = scratch.0.join("gone");
        assert!(!path_within(&gone, &gone));
        assert!(!path_within(&gone.join("src"), &gone));
        assert!(path_within(&scratch.worktree(), &scratch.worktree()));

        // The delivery refuses before any rename.
        let task = dispatched(&gone, AgentHost::Herdr);
        let mut host = restored(&task, &gone);
        assert_eq!(
            deliver_reply(&task, &unnamed(), "unblocked", Some("yes"), &mut host),
            Some(Delivery::NotInPane)
        );
        assert!(host.renames.is_empty() && host.prompts.is_empty());
    }

    /// A host that answers `herdr pane list` for `w2` and finds the agent's pane by label, as
    /// the system host does.
    struct Listed(serde_json::Value);

    impl DispatchHost for Listed {
        fn is_git_repo(&mut self, _: &Path) -> Result<bool, String> {
            Ok(true)
        }
        fn create_worktree(
            &mut self,
            _: &Path,
            _: &str,
            _: Option<&str>,
            _: &str,
        ) -> Result<CreatedWorktree, String> {
            Err("unused".into())
        }
        fn root_pane(&mut self, _: &str) -> Result<String, RootPaneError> {
            herdr_agent_pane(&self.0, None).ok_or_else(|| "no pane".to_string().into())
        }
        fn agent_pane(&mut self, _: &str, agent: &str) -> Result<String, RootPaneError> {
            herdr_agent_pane(&self.0, Some(agent)).ok_or_else(|| "no pane".to_string().into())
        }
        fn run_in_pane(&mut self, _: &str, _: &str) -> Result<(), String> {
            Err("unused".into())
        }
    }

    #[test]
    fn a_relaunch_types_into_the_labelled_pane_the_start_route_checked() {
        let worktree = Path::new("/w");
        // The labelled pane moved off index 0 (a pane swap).
        let mut host = Listed(json!({"result": {"panes": [
            {"pane_id": "w2:p2"},
            {"pane_id": "w2:p1", "label": "t12-claude"},
        ]}}));
        assert_eq!(
            host.reusable_pane("w2", "t12-claude", worktree),
            Ok(Reuse::Type("w2:p1".into()))
        );
        assert_eq!(host.agent_pane("w2", "t12-claude"), Ok("w2:p1".into()));
        // No pane carries the name (a dispatch from before labels): the root pane.
        let mut host = Listed(json!({"result": {"panes": [
            {"pane_id": "w2:p1"},
            {"pane_id": "w2:p2", "label": "dev server"},
        ]}}));
        assert_eq!(
            host.reusable_pane("w2", "t12-claude", worktree),
            Ok(Reuse::Type("w2:p1".into()))
        );
    }

    #[test]
    fn the_agent_pane_is_the_one_labelled_with_its_name_else_the_root_pane() {
        let list = json!({"result": {"type": "pane_list", "panes": [
            {"pane_id": "w2:p1", "cwd": "/w", "label": "dev server"},
            {"pane_id": "w2:p2", "cwd": "/w", "label": "t12-claude"},
            {"pane_id": "w2:p3", "cwd": "/w"},
        ]}});
        assert_eq!(
            herdr_agent_pane(&list, Some("t12-claude")),
            Some("w2:p2".into())
        );
        // A dispatch from before labels, or another task's name: the root pane.
        assert_eq!(
            herdr_agent_pane(&list, Some("t13-pi")),
            Some("w2:p1".into())
        );
        assert_eq!(herdr_agent_pane(&list, None), Some("w2:p1".into()));
        let empty = json!({"result": {"type": "pane_list", "panes": []}});
        assert_eq!(herdr_agent_pane(&empty, Some("t12-claude")), None);
    }

    #[test]
    fn herdr_pane_and_rename_answers_read_as_herdr_0_9_5_writes_them() {
        // `herdr pane get`, as Herdr 0.9.5 answered it after a server restart.
        let pane = json!({"id": "cli:pane:get", "result": {"type": "pane_info", "pane": {
            "agent": "claude", "agent_status": "idle",
            "cwd": "/private/tmp/w/repo/t12-claude", "label": "t12-claude",
            "pane_id": "w2:p1", "workspace_id": "w2"}}});
        assert_eq!(
            pane_anchor_of(&pane),
            PaneAnchor {
                label: Some("t12-claude".into()),
                cwd: Some("/private/tmp/w/repo/t12-claude".into()),
            }
        );
        let bare = json!({"result": {"pane": {"pane_id": "w2:p1", "label": ""}}});
        assert_eq!(pane_anchor_of(&bare), PaneAnchor::default());

        let error = |code: &str| {
            format!(r#"{{"error":{{"code":"{code}","message":"{code} happened"}}}}"#).into_bytes()
        };
        assert_eq!(rename_outcome(true, b""), Ok(()));
        for code in ["agent_name_taken", "agent_not_found"] {
            assert!(
                matches!(
                    rename_outcome(false, &error(code)),
                    Err(RenameError::Refused(_))
                ),
                "{code}"
            );
        }
        assert!(matches!(
            rename_outcome(false, &error("server_down")),
            Err(RenameError::Failed(_))
        ));
    }

    #[test]
    fn a_pane_is_labelled_only_after_its_agent_took_the_name() {
        let label_after = |named: Result<(), String>| {
            let mut labelled = 0;
            let result = anchor_named_pane(named, || {
                labelled += 1;
                Err("herdr: label failed".into())
            });
            (result, labelled)
        };
        assert_eq!(
            label_after(Ok(())),
            (Ok(()), 1),
            "a failed label is ignored"
        );
        for refusal in ["herdr: agent_name_taken", "timed out", "agent_not_found"] {
            assert_eq!(label_after(Err(refusal.into())), (Err(refusal.into()), 0));
        }

        // Each way the naming itself ends, through its real loop.
        let named = |answers: Vec<Rename>| {
            let mut answers = VecDeque::from(answers);
            let now = std::cell::Cell::new(Duration::ZERO);
            let result = rename_when_detected(
                || answers.pop_front().expect("answer"),
                || now.get(),
                |pause| now.set(now.get() + pause),
            );
            label_after(result).1
        };
        assert_eq!(
            named(vec![
                Rename::Undetected("no agent".into()),
                Rename::Final(Ok(()))
            ]),
            1
        );
        assert_eq!(
            named(vec![Rename::Final(Err("agent_name_taken".into()))]),
            0
        );
        let never: Vec<Rename> = (0..1000)
            .map(|_| Rename::Undetected("no agent".into()))
            .collect();
        assert_eq!(named(never), 0, "detection timed out");
    }
}
