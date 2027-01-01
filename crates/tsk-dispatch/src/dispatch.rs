//! Dispatch a task to its configured agent profile through Herdr.

mod batch;
mod caps;
mod check;
mod claim;
mod cleanup;
mod elsewhere;
mod error;
pub mod exec;
mod focus;
mod herdr_pane;
mod host;
mod launch;
mod launcher;
mod naming;
pub mod pr;
mod record;
mod released;
mod reply;
mod review;
pub mod rex;
mod route;
mod seam;
mod system;

#[cfg(all(test, unix))]
mod perf_tests;
#[cfg(test)]
mod tests;

pub use crate::agents::WorktreeSource;
pub use batch::spawn_launches;
#[cfg(any(test, feature = "test-support"))]
pub use batch::thread_probe;
pub use batch::{
    CloseJob, ClosedWorkspace, GitChecks, InspectionBatch, LaunchBatch, ReplyBatch, RepoProbeCache,
};
pub use check::{
    check_task, check_task_again, check_with_host, preview_prompt, EligibleDispatch, PromptPreview,
};
pub use claim::{
    record_interrupted, ClaimError, LaunchClaim, LaunchNote, LaunchStage, ListedWorktree,
    StoredTask, WorktreeBy,
};
pub use cleanup::{
    clean_planned_with_host, clean_with_host, cleanup_plan, close_orphaned_workspace,
    inspect_cleanup_cached_with_host, inspect_planned, inspect_still_missing, join_warnings,
    run_cleanup_job, run_cleanup_row, untouched_workspace, BranchCleanup, BranchDeletion,
    BranchRetentionReason, CleanupError, CleanupInspection, CleanupJob, CleanupPlanRow,
    CleanupPreview, CleanupRefs, CleanupResult, CleanupSlot, MergeCheck, MergeVerdict,
    RemovalBlock, RemovalState, WorkspaceCleanup, WorkspaceClosed, WorktreeCleanup,
    MERGE_CHECK_TIMEOUT,
};
pub use elsewhere::{
    release_on_a_copy, save_releasing_elsewhere, NoDispatchHost, SavedElsewhere, LAUNCHES_ELSEWHERE,
};
pub use error::{
    AgentNaming, DispatchError, DispatchResult, BOARD_NO_ASSIGNEE, LONG_PATHS_OFF,
    NEEDS_GIT_PROJECT, NO_ASSIGNEE, NO_HOST, UNSUPPORTED_PLATFORM,
};
pub use exec::{EnvironmentExecutor, ExecServer, ExecutionRouter, LocalExecutor, RemoteExecutor};
pub use focus::{
    focus_agent_with_host, FocusError, FocusJob, FocusRequest, PaneFocus, FOCUS_ELSEWHERE,
};
pub use herdr_pane::HerdrHere;
pub use host::HostKind;
pub use launch::{
    commit_launch, launch_bulk_job, launch_with_host, run_with_host, run_with_host_base,
    undo_launch, unrecorded, unrecorded_save, LaunchUndo, Launched, LeftBehind,
};
#[doc(hidden)]
pub use launcher::test_launcher_path;
pub use launcher::{powershell_launch_line, sh_launch_line};
pub use naming::{
    agent_name, agent_naming_command, approved_brief, ensure_platform_supported, name_agent,
    spawn_agent_naming, spawn_agent_naming_process, workspace_label, DispatchNames,
    NAME_AGENT_FLAG,
};
pub use pr::{MergeError, MergeOutcome, MergeRow, PrLookup, PrLookupError, PrProbe, PullRequest};
pub use record::{
    dispatch_and_save, record_launch, save_cleaned, save_recording, KeptState, Unrecordable,
};
pub use released::{
    begin_released_launches, launch_released_with_host, pair_landed, plan_released,
    released_message, released_warnings, save_released, save_releasing_planned,
    save_releasing_with_host, take_launches, LaunchBlock, PlannedRelease, Released, ReleasedLaunch,
    ReleasedOutcome, ReleasedStart, NO_LAUNCH_DISPATCH_RUNNING,
};
pub use reply::{
    closing_message, deliver_reply, delivery_message, delivery_text, run_reply_job, send_back_text,
    ClosingMessage, Delivery, ReplyJob, ReplyOutcome,
};
pub use review::{
    check_review_launch, is_archived, is_review_label, launch_reviewer_with_host, review_label,
    EligibleReview, ReviewLaunch, ReviewLaunchError, ReviewLaunchJob, ReviewLaunchRequest,
    ReviewPane, ReviewPaneState,
};
pub use route::{
    ask_after_agent, launch_unavailable, no_launch_message, other_host, owned_elsewhere,
    start_route, start_route_checked, AgentCheck, StartRoute, NO_LAUNCH_DESK, NO_LAUNCH_NO_HOST,
};
pub use seam::{
    CreatedWorktree, DispatchHost, FoundAgent, HostPlatform, OpenSessionError, PaneAgent,
    PaneAnchor, PromptError, RenameError, Reuse, RootPaneError,
};
pub use system::git::normalize_windows_path;
#[doc(hidden)]
pub use system::git::{cleanup_query_timeout_guard, CleanupQueryTimeoutGuard};
pub use system::herdr::HERDR_CALL_TIMEOUT;
pub(crate) use system::herdr::HERDR_WORKTREE_TIMEOUT;
pub use system::{SystemDispatchHost, REMOVAL_TIMEOUT};
