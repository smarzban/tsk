pub(super) mod checks;
pub(super) mod confirm;
pub(super) mod runs;

pub use confirm::{confirm_cleanup_with_host, CleanupConfirmed};
pub use runs::{finish_queued_cleanup_with_host, poll_cleanup_runs};

use crate::dispatch::{
    self, BranchCleanup, CleanupError, CleanupResult, DispatchHost, HostKind, WorktreeCleanup,
};
use crate::domain::{DomainError, DomainState, HumanStatus};
use crate::store::TaskStore;
use crate::ui::board::{BoardModel, BulkCleanup, CleanupCheckFor, CleanupPrompt, CleanupRow};

use crate::app::cleanup::checks::{card_inspections, CLEANUP_CHECK_STALE};

pub use crate::ui::board::CLEANUP_BUSY;

// Returned once per `ctrl+d`; boxing the converged result would buy nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CleanupOffer {
    None,
    Prompted,
    /// A confirmed cleanup still runs: nothing opens and nothing completes.
    Busy,
    /// The worktree is being checked off the event loop: nothing opens yet and nothing
    /// completes. The card opens once the check lands ([`land_cleanup_checks_with_host`]).
    Checking,
    /// The worktree was already gone: converged and completed, for the caller to save. With
    /// `close_workspace`, that dispatch's workspace is still open and closes once the save lands
    /// ([`close_converged_workspace`]).
    MissingConverged {
        result: CleanupResult,
        close_workspace: Option<crate::domain::Dispatch>,
    },
}

/// Offer cleanup only when one cursor task would newly become done. A missing recorded
/// worktree converges the retained dispatch and completion for one save without opening a popup.
pub fn offer_cleanup_prompt_with_host(
    domain: &mut DomainState,
    model: &mut BoardModel,
    id: uuid::Uuid,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<CleanupOffer, CleanupError> {
    offer_cleanup_prompt_for(
        domain,
        model,
        id,
        CleanupCheckFor::Cursor(id),
        host_kind,
        host,
    )
}

/// [`offer_cleanup_prompt_with_host`] for the request `what` the check runs for.
pub(in crate::app) fn offer_cleanup_prompt_for(
    domain: &mut DomainState,
    model: &mut BoardModel,
    id: uuid::Uuid,
    what: CleanupCheckFor,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<CleanupOffer, CleanupError> {
    if model.bulk_verb_active() || model.focus_is_archived() {
        return Ok(CleanupOffer::None);
    }
    let Some(task) = domain.get(id) else {
        return Ok(CleanupOffer::None);
    };
    if task.archived || task.status == HumanStatus::Done {
        return Ok(CleanupOffer::None);
    }
    let Some(record) = task.dispatch.as_ref() else {
        return Ok(CleanupOffer::None);
    };
    if record.cleaned {
        return Ok(CleanupOffer::None);
    }
    if model.cleanup_running() {
        return Ok(CleanupOffer::Busy);
    }
    // Cached refs only: the card opens once the inspection lands and the background merged
    // check fills merged status.
    let Some(mut inspections) = card_inspections(domain, model, what, &[id], host_kind, host)
    else {
        return Ok(CleanupOffer::Checking);
    };
    let (_, preview, merge_check) = inspections.pop().expect("one inspection per target");
    let preview = preview?;
    if !preview.inspection.worktree_exists {
        let host_kind = host_kind.for_record(&preview.record);
        let workspace = dispatch::untouched_workspace(host_kind, &preview.inspection);
        let close_workspace = (host_kind.is_hosted() && preview.inspection.workspace_exists)
            .then(|| preview.record.clone());
        domain
            .record_dispatch_cleaned(id, crate::domain::CleanupOutcome::Missing)
            .and_then(|()| domain.complete_after_cleanup(id))
            .map_err(|error| CleanupError::Store(error.to_string()))?;
        let result = CleanupResult {
            remote: None,
            warning: preview.inspection.warning,
            workspace_warning: None,
            branch_reason: Some(dispatch::BranchRetentionReason::MissingWorktree),
            number: preview.number,
            title: preview.title,
            worktree_path: preview.record.worktree,
            branch_name: preview.record.branch,
            base: preview.record.base.or(preview.record.base_ref),
            workspace_id: preview.record.session,
            worktree: WorktreeCleanup::Missing,
            branch: BranchCleanup::Kept,
            workspace,
        };
        return Ok(CleanupOffer::MissingConverged {
            result,
            close_workspace,
        });
    }
    let pr_probe = Some(host.begin_pr_probe(&preview.project, &preview.record));
    model.begin_cleanup_prompt(CleanupPrompt::single(cleanup_row(
        id,
        preview,
        merge_check,
        pr_probe,
    )));
    Ok(CleanupOffer::Prompted)
}

/// After a converged completion is saved, close the workspace its gone worktree left open,
/// and say what happened for the status row.
pub(in crate::app) fn close_converged_workspace(
    result: &CleanupResult,
    close_workspace: Option<crate::domain::Dispatch>,
    host: &mut impl DispatchHost,
) -> String {
    let (workspace, warning) = match close_workspace {
        Some(record) => dispatch::close_orphaned_workspace(host, &record, result.number),
        None => (result.workspace, None),
    };
    let mut parts = vec![
        format!("done T{}", result.number),
        "worktree already gone".to_string(),
    ];
    if workspace == dispatch::WorkspaceCleanup::Removed {
        parts.push(format!(
            "{} closed",
            crate::domain::AgentHost::noun_of(&result.workspace_id)
        ));
    }
    parts.push("branch kept".into());
    parts.extend(warning);
    parts.join(" · ")
}

/// Close each workspace a marked set's gone worktrees left open, once its completion is
/// saved: how many closed, and why each other one stayed open.
pub(in crate::app) fn close_converged_workspaces(
    workspaces: &[(crate::domain::Dispatch, u64)],
    host: &mut impl DispatchHost,
) -> (usize, Vec<String>) {
    let mut closed = 0;
    let mut warnings = Vec::new();
    for (record, number) in workspaces {
        match dispatch::close_orphaned_workspace(host, record, *number) {
            (dispatch::WorkspaceCleanup::Removed, _) => closed += 1,
            (_, warning) => warnings.extend(warning),
        }
    }
    (closed, warnings)
}

/// Name the configured merge method on a card that just opened, for its `m` line. A broken
/// `[merge]` setting reads as the default here; `m` itself refuses it on the card.
pub(in crate::app) fn adopt_merge_method(store: &TaskStore, model: &mut BoardModel) {
    if let Some(prompt) = model.cleanup_prompt_mut() {
        prompt.method = crate::agents::MergeMethod::load(store.path()).unwrap_or_default();
    }
}

/// The tasks a marked-set `ctrl+d` would newly complete, in the reducer's target order.
pub(in crate::app) fn cleanup_targets(domain: &DomainState, model: &BoardModel) -> Vec<uuid::Uuid> {
    model
        .marked_ids()
        .iter()
        .copied()
        .filter(|id| {
            domain
                .get(*id)
                .is_some_and(|task| task.status != HumanStatus::Done)
        })
        .collect()
}

/// The repository a task's dispatch ran in, on the machine it ran on, for host work there.
pub(in crate::app) fn task_project(
    domain: &DomainState,
    id: uuid::Uuid,
) -> Option<std::path::PathBuf> {
    dispatch::cleanup_plan(domain, id, dispatch::CleanupRefs::Cached)
        .ok()
        .map(|plan| plan.project)
}

fn cleanup_row(
    id: uuid::Uuid,
    preview: dispatch::CleanupPreview,
    merge_check: Option<dispatch::MergeCheck>,
    pr_probe: Option<dispatch::PrProbe>,
) -> CleanupRow {
    let mut row = CleanupRow {
        merge_check,
        check_failed: false,
        pr: crate::ui::board::CleanupPr {
            probe: pr_probe,
            ..Default::default()
        },
        unreachable_remote: preview.inspection.unreachable_remote.clone(),
        inspected: Some(preview.record.clone()),
        task_id: id,
        number: preview.number,
        worktree: preview.record.worktree,
        branch: preview.record.branch,
        base: preview
            .record
            .base
            .or(preview.record.base_ref)
            .unwrap_or_else(|| "unknown".to_string()),
        dirty: preview.inspection.dirty,
        dirty_files: preview.inspection.dirty_files,
        checked_out_elsewhere: preview.inspection.checked_out_elsewhere,
        branch_merged: preview.inspection.branch_merged,
        base_available: preview.inspection.base_available,
        warning: preview.inspection.warning,
        workspace_exists: preview.inspection.workspace_exists,
    };
    // A lookup that already answered (no gh, or a host that runs it inline) lands at once.
    row.poll_pr();
    row
}

/// What a bulk `ctrl+d` on a marked set did before the reducer's plain batch completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BulkCleanupOffer {
    /// No target has a live dispatch: complete the set as a plain batch, no card.
    None,
    /// The card is open over the marked set, which stays marked until `y` or `n`.
    Prompted,
    /// A confirmed cleanup still runs: nothing opens and nothing completes.
    Busy,
    /// The worktrees are being checked off the event loop: nothing opens yet and nothing
    /// completes. The card opens once every check lands ([`land_cleanup_checks_with_host`]).
    Checking,
    /// Every live dispatch's worktree was already gone: they converged to cleaned and the
    /// whole set completed in this transaction, still one undo entry. The caller saves, then
    /// closes the workspaces they left open.
    MissingConverged {
        done: usize,
        missing: usize,
        workspaces: Vec<(crate::domain::Dispatch, u64)>,
    },
}

/// Bulk `ctrl+d`: when the marked set holds tasks with a live dispatch, open one card listing
/// each of them (cached refs plus a background merged check per task). Tasks without one are
/// listed as just marked done. Nothing is mutated while the card is open.
pub fn offer_bulk_cleanup_prompt_with_host(
    domain: &mut DomainState,
    model: &mut BoardModel,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<BulkCleanupOffer, DomainError> {
    if !model.bulk_verb_active() || model.focus_is_archived() {
        return Ok(BulkCleanupOffer::None);
    }
    let targets = cleanup_targets(domain, model);
    let live = |task: &crate::domain::Task| {
        !task.archived
            && matches!(task.scope, crate::domain::TaskScope::Project { .. })
            && task.dispatch.as_ref().is_some_and(|record| !record.cleaned)
    };
    if !targets.iter().any(|id| domain.get(*id).is_some_and(&live)) {
        return Ok(BulkCleanupOffer::None);
    }
    if model.cleanup_running() {
        return Ok(BulkCleanupOffer::Busy);
    }
    let live_ids = targets
        .iter()
        .copied()
        .filter(|id| domain.get(*id).is_some_and(&live))
        .collect::<Vec<_>>();
    let what = CleanupCheckFor::Marked(targets.clone());
    let Some(inspections) = card_inspections(domain, model, what, &live_ids, host_kind, host)
    else {
        return Ok(BulkCleanupOffer::Checking);
    };
    let mut inspections = inspections
        .into_iter()
        .map(|(id, preview, merge_check)| (id, (preview, merge_check)))
        .collect::<std::collections::HashMap<_, _>>();
    let mut rows = Vec::new();
    let mut bulk = BulkCleanup {
        targets: targets.clone(),
        ..BulkCleanup::default()
    };
    // Workspaces still open on a worktree already gone.
    let mut workspaces = Vec::new();
    for &id in &targets {
        let task = domain.get(id).expect("targets exist");
        let identifier = task
            .board_identifier()
            .unwrap_or_else(|| "new task".to_string());
        if !live(task) {
            bulk.plain.push(identifier);
            continue;
        }
        let Some((preview, merge_check)) = inspections.remove(&id) else {
            // A task gained a dispatch while its worktrees were checked.
            model.set_message(CLEANUP_CHECK_STALE);
            return Ok(BulkCleanupOffer::Checking);
        };
        match preview {
            Ok(preview) if !preview.inspection.worktree_exists => {
                if host_kind.for_record(&preview.record).is_hosted()
                    && preview.inspection.workspace_exists
                {
                    workspaces.push((preview.record.clone(), preview.number));
                    bulk.missing_panes.push(identifier.clone());
                }
                bulk.missing.push((id, identifier, preview.record));
            }
            Ok(preview) => {
                let pr_probe = Some(host.begin_pr_probe(&preview.project, &preview.record));
                rows.push(cleanup_row(id, preview, merge_check, pr_probe));
            }
            Err(error) => bulk.refused.push((id, identifier, error.reason())),
        }
    }
    if rows.is_empty() && bulk.refused.is_empty() {
        let missing = bulk.missing.len();
        for (id, _, _) in &bulk.missing {
            domain.record_dispatch_cleaned(*id, crate::domain::CleanupOutcome::Missing)?;
        }
        domain.complete_batch_after_cleanup(&targets)?;
        model.clear_marks();
        return Ok(BulkCleanupOffer::MissingConverged {
            done: targets.len(),
            missing,
            workspaces,
        });
    }
    model.begin_cleanup_prompt(CleanupPrompt::bulk(rows, bulk));
    Ok(BulkCleanupOffer::Prompted)
}

pub(in crate::app) fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}
