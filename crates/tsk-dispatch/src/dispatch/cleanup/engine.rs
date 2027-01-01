//! Cleanup planning, cached inspection, and guarded worktree/workspace/branch removal.

use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::domain::{AgentHost, Dispatch, DomainState, TaskScope};

use super::super::{
    check::project_there, pr, rex, route::owned_elsewhere, DispatchHost, HostKind, HostPlatform,
};
use super::{
    removal::{
        partly_removed, refuse_new_work, remove_marked_worktree, remove_windows_worktree,
        RemovalState,
    },
    BranchCleanup, BranchDeletion, BranchRetentionReason, CleanupError, CleanupInspection,
    CleanupPreview, CleanupRefs, CleanupResult, WorkspaceCleanup, WorktreeCleanup,
};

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
    if task.scope == TaskScope::Global {
        return Err(CleanupError::NotDispatched);
    }
    // Where the dispatch ran, wherever the task was sent since.
    let project = match (&record.env, &task.scope) {
        (Some(env), scope) => project_there(state, scope, env).map_err(CleanupError::Host)?,
        (None, scope) => state
            .checkout_for(scope, None)
            .map(PathBuf::from)
            .ok_or(CleanupError::WorktreeMismatch)?,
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
    host.router()
        .on(plan.record.env.as_ref(), host, host_kind)
        .inspect_cleanup(plan)
}

/// [`inspect_planned`] for a dispatch on this machine.
pub(in crate::dispatch) fn inspect_here(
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
///
/// A machine that is out of reach fails it, so a dispatch there stays as it is.
pub fn clean_planned_with_host(
    plan: &CleanupPlanRow,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<CleanupResult, CleanupError> {
    host.router()
        .on(plan.record.env.as_ref(), host, host_kind)
        .clean(plan)
}

/// [`clean_planned_with_host`] for a dispatch on this machine.
pub(in crate::dispatch) fn clean_here(
    plan: &CleanupPlanRow,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<CleanupResult, CleanupError> {
    let refs = plan.refs;
    let preview = inspect_here(plan, host_kind, host)?;
    if preview.in_folder() {
        return clean_in_folder(preview, host_kind, host);
    }
    if preview.inspection.dirty {
        return Err(CleanupError::DirtyWorktree);
    }

    // The branch a PR merged into when it was not the recorded base.
    let mut merged_into = None;
    // Why the workspace of a worktree already gone stayed open.
    let mut close_warning = None;
    let (worktree, deletion, workspace) = if preview.inspection.worktree_exists {
        let workspace_removed = host_kind.is_hosted() && preview.inspection.workspace_exists;
        if host.platform() == HostPlatform::Windows {
            remove_windows_worktree(host, &preview, workspace_removed)?;
        } else if workspace_removed && !host.launches_as_command() {
            // Herdr closes the workspace and removes its worktree in one call, so this is the
            // last look at what the agent wrote since the inspection.
            refuse_new_work(host, &preview)?;
            host.remove_host_worktree(&preview.record.session)
                .map_err(CleanupError::Host)?;
        } else {
            if workspace_removed {
                // Rex has no worktree of its own to remove: close the tab, so no agent runs
                // in the checkout, then remove it with git, which refuses uncommitted work.
                host.close_task_workspace(&preview.record.session, preview.number)
                    .map_err(CleanupError::Host)?;
            }
            remove_marked_worktree(host, &preview)?;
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
                close_orphaned_workspace(host, &preview.record, preview.number);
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

/// Clean a dispatch that worked in the project's own folder: close its workspace, and touch
/// neither the folder nor any branch.
fn clean_in_folder(
    preview: CleanupPreview,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<CleanupResult, CleanupError> {
    let session = &preview.record.session;
    let mut workspace_warning = None;
    let workspace = if host_kind.is_hosted() && preview.inspection.workspace_exists {
        host.close_task_workspace(session, preview.number)
            .map_err(CleanupError::Host)?;
        WorkspaceCleanup::Removed
    } else if host_kind.is_hosted() && host.root_pane(session).is_ok() {
        workspace_warning = Some(format!(
            "{} {session} shows no sign of T{}'s agent, so it stays open",
            AgentHost::noun_of(session),
            preview.number
        ));
        WorkspaceCleanup::Kept
    } else {
        untouched_workspace(host_kind, &preview.inspection)
    };
    host.remove_launcher(session);
    Ok(CleanupResult {
        warning: None,
        workspace_warning,
        branch_reason: Some(BranchRetentionReason::InFolder),
        remote: None,
        number: preview.number,
        title: preview.title,
        worktree_path: preview.record.worktree,
        branch_name: preview.record.branch,
        base: preview.record.base,
        workspace_id: preview.record.session,
        worktree: WorktreeCleanup::ProjectFolder,
        branch: BranchCleanup::Kept,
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
    record: &Dispatch,
    number: u64,
) -> (WorkspaceCleanup, Option<String>) {
    let workspace_id = &record.session;
    let closed = host
        .router()
        .on(record.env.as_ref(), host, HostKind::of(record.host))
        .close_workspace(record, number);
    match closed {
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
