use crate::dispatch::{self, DispatchHost, HostKind, WorktreeCleanup};
use crate::domain::DomainState;
use crate::save_recovery::SaveRecovery;
use crate::store::TaskStore;
use crate::ui::board::{BoardModel, CleanupRowState};
use std::io;

use crate::app::dispatch_flow::dispatch_unchanged;
use crate::app::persistence::fail_board_save;

/// Start the run's worker once its merged checks landed (or their bound passed), cleaning each
/// row with the refs its check confirmed: an unfinished, failed or offline check keeps the
/// branch. Rows whose task's dispatch changed since `y` are withdrawn before any host work.
fn start_due_cleanup(
    store: &TaskStore,
    domain: &DomainState,
    model: &mut BoardModel,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) {
    let (job, plan) = {
        let Some(mut run) = model.cleanup_run_mut() else {
            return;
        };
        if run.started || !run.poll_checks() {
            return;
        }
        let job = dispatch::CleanupJob::new(run.plan.len()).bound_to_store(store.path());
        let run = &mut *run;
        for (planned, row) in run.plan.iter_mut().zip(&run.waiting) {
            planned.refs = row.cleanup_refs();
        }
        for row in &mut run.rows {
            if row.state == CleanupRowState::Checking {
                row.state = CleanupRowState::Queued;
            }
            if let Some(slot) = row.slot {
                if !dispatch_unchanged(domain, row.task_id, row.inspected.as_ref()) {
                    job.cancel(slot);
                }
            }
        }
        run.job = job.clone();
        run.started = true;
        (job, run.plan.clone())
    };
    if !plan.is_empty() {
        host.begin_cleanup(job, plan, host_kind);
    }
}

/// One board-loop step for the running cleanup (one slot, shared with the project preview,
/// so a dropped or rebound preview never loses it): start the worker when due, withdraw rows
/// whose dispatch changed, apply landed rows (mark the dispatch cleaned while it is still the
/// one inspected, then save), and keep the status row current. A finished run posts its
/// summary and goes, unless its card is open with something kept: then the card shows why
/// until Esc. Waits for an unresolved failed save, like every other background step.
pub fn poll_cleanup_runs(
    store: &TaskStore,
    domain: &mut DomainState,
    model: &mut BoardModel,
    save_recovery: &mut SaveRecovery<DomainState>,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) {
    if !model.cleanup_running() {
        model.set_cleanup_status(None);
        model.drop_cleanup_refusals();
        return;
    }
    if save_recovery.is_pending() {
        return;
    }
    start_due_cleanup(store, domain, model, host_kind, host);
    // A preview's card counts only while the preview is painted and focused: a parked one
    // (narrowed frame) is invisible and unreachable, so its run reports on the visible board.
    let preview_focused = model.project_right_seat_focused();
    // A quit waiting on the run reports nothing on a card: a card a merge kept open for its
    // landing must not hold the run (and the quit) past its finish.
    let card_open = !model.quitting_after_cleanup()
        && (model.cleanup_card_open()
            || (preview_focused
                && model
                    .preview_seat_mut()
                    .is_some_and(|seat| seat.cleanup_card_open())));
    let mut baseline = None;
    let mut mutated = false;
    let (finished, clean, progress) = {
        let Some(mut run) = model.cleanup_run_mut() else {
            return;
        };
        run.poll_closing();
        if run.started {
            if let Some((slots, settled)) = run.job.snapshot() {
                let job = run.job.clone();
                for row in &mut run.rows {
                    if row.state.landed() {
                        continue;
                    }
                    let Some(index) = row.slot else {
                        continue;
                    };
                    match slots.get(index) {
                        Some(dispatch::CleanupSlot::Queued) => {
                            // Not reached yet: withdraw it if its dispatch changed meanwhile.
                            if !dispatch_unchanged(domain, row.task_id, row.inspected.as_ref()) {
                                job.cancel(index);
                            }
                        }
                        Some(dispatch::CleanupSlot::Running) => {
                            row.state = CleanupRowState::Removing;
                        }
                        Some(dispatch::CleanupSlot::Done(Ok(result))) => {
                            if dispatch_unchanged(domain, row.task_id, row.inspected.as_ref()) {
                                // The pre-mutation state, for save recovery.
                                baseline.get_or_insert_with(|| domain.clone());
                                if domain
                                    .record_dispatch_cleaned_keeping_undo(
                                        row.task_id,
                                        result.outcome(),
                                    )
                                    .is_ok()
                                {
                                    mutated = true;
                                }
                            }
                            let worktree_gone = result.worktree == WorktreeCleanup::Missing;
                            row.state = CleanupRowState::Cleaned {
                                branch_kept: result
                                    .branch_reason
                                    .filter(|reason| {
                                        // Kept as the card said, and nothing to look into.
                                        *reason != dispatch::BranchRetentionReason::InFolder
                                    })
                                    .map(|reason| {
                                        (
                                            reason.short().to_string(),
                                            reason.message(
                                                result.base.as_deref(),
                                                result.remote.as_deref(),
                                            ),
                                        )
                                    }),
                                worktree_gone,
                                workspace: match (&result.workspace, &result.workspace_warning) {
                                    (_, Some(why)) => Some(Err(why.clone())),
                                    (dispatch::WorkspaceCleanup::Removed, _) if worktree_gone => {
                                        Some(Ok(()))
                                    }
                                    _ => None,
                                },
                                warning: result.warning.clone(),
                            };
                        }
                        Some(dispatch::CleanupSlot::Done(Err(error))) => {
                            row.state = CleanupRowState::kept(error);
                        }
                        None => {}
                    }
                }
                run.settled = settled;
            }
        }
        (run.finished(), run.summary().1, run.progress_message())
    };
    if mutated {
        if let Err(error) = store.reload_merge_save(domain) {
            fail_board_save(
                domain,
                model,
                save_recovery,
                baseline.unwrap_or_default(),
                error.to_string(),
            );
            return;
        }
        model.sync_from_domain(domain);
    }
    if finished && (!card_open || clean) {
        if let Some((summary, clean)) = model.finish_cleanup_run() {
            model.post_cleanup_summary(summary, clean);
        }
        return;
    }
    let status = if model.quitting_after_cleanup() {
        Some(crate::ui::board::FINISHING_CLEANUP.to_string())
    } else if !card_open && !finished {
        Some(progress)
    } else {
        None
    };
    model.set_cleanup_status(status);
}

/// One board-loop step for cleanup cards: apply landed merged checks to an open card (this
/// board's or its project preview's), then advance the running cleanup. `run_board_loop`
/// calls this every iteration, before paint.
pub fn finish_queued_cleanup_with_host(
    store: &TaskStore,
    domain: &mut DomainState,
    model: &mut BoardModel,
    save_recovery: &mut SaveRecovery<DomainState>,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> io::Result<()> {
    model.poll_cleanup_check();
    model.present_save_recovery(save_recovery.error());
    poll_cleanup_runs(store, domain, model, save_recovery, host_kind, host);
    model.present_save_recovery(save_recovery.error());
    Ok(())
}
