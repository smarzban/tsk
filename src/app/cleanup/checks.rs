use crate::dispatch::{self, DispatchHost, HostKind};
use crate::domain::{DomainState, HumanStatus};
use crate::save_recovery::SaveRecovery;
use crate::store::TaskStore;
use crate::ui::board::{BoardModel, CleanupCheck, CleanupCheckFor, Inspection, LandedInspections};
use crate::ui::input::BoardIntent;
use std::io;

use crate::app::cleanup::{cleanup_targets, plural};
use crate::app::dispatch_flow::start::finish_approval;
use crate::app::orchestrator::handle_board_intent_with_host;

/// Start a dispatched task's background merged check, when it has a recorded base to check.
fn begin_cleanup_merge_check(
    task: &crate::domain::Task,
    record: &crate::domain::Dispatch,
    host: &mut impl DispatchHost,
) -> Option<dispatch::MergeCheck> {
    match (
        &task.scope,
        record.base.is_some() || record.base_ref.is_some(),
    ) {
        (crate::domain::TaskScope::Project { path }, true) => {
            host.begin_merge_check(std::path::Path::new(path), record)
        }
        _ => None,
    }
}

/// A `ctrl+d` whose worktree check went out of date before its card could open.
pub(in crate::app) const CLEANUP_CHECK_STALE: &str = "cleanup check dropped · ctrl+d again";

/// The inspections a cleanup card for `what` opens with, one per `live` task: the ones that
/// landed for this request, or ones the host ran before returning. `None` while they run off
/// the event loop, or when the landed ones went out of date; the status row says which.
///
/// Each task's background merged check starts before its inspection, as the base picker does:
/// a fetch that lands between the two then still has a check to fill the card, rather than a
/// fresh answer sitting over pre-fetch ancestry with nothing left to refresh it.
pub(in crate::app) fn card_inspections(
    domain: &DomainState,
    model: &mut BoardModel,
    what: CleanupCheckFor,
    live: &[uuid::Uuid],
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Option<Vec<Inspection>> {
    if let Some(landed) = model.take_landed_inspections(&what) {
        let current = landed.plans.iter().all(|plan| {
            dispatch::cleanup_plan(domain, plan.task_id, plan.refs).is_ok_and(|now| &now == plan)
        });
        if current {
            return Some(landed.inspections);
        }
        model.set_message(CLEANUP_CHECK_STALE);
        return None;
    }
    if model.cleanup_check_pending_for(&what) {
        model.set_message(cleanup_checking_message(domain, live));
        return None;
    }
    let mut plans = Vec::new();
    let mut merge_checks = Vec::new();
    let mut refused = Vec::new();
    for &id in live {
        let Some(task) = domain.get(id) else {
            continue;
        };
        let merge_check = task
            .dispatch
            .as_ref()
            .and_then(|record| begin_cleanup_merge_check(task, record, host));
        match dispatch::cleanup_plan(domain, id, dispatch::CleanupRefs::Cached) {
            Ok(plan) => {
                plans.push(plan);
                merge_checks.push(merge_check);
            }
            Err(error) => refused.push((id, Err(error), merge_check)),
        }
    }
    let batch = host.begin_cleanup_inspections(plans.clone(), host_kind);
    let check = CleanupCheck {
        what,
        surface: (model.input_mode(), model.popup()),
        plans,
        batch,
        merge_checks,
        refused,
    };
    if check.batch.results().is_some() {
        return Some(landed_inspections(check).inspections);
    }
    model.set_message(cleanup_checking_message(domain, live));
    // A newer `ctrl+d` replaces a check still running for another request.
    model.begin_cleanup_check(check);
    None
}

/// The status row while a `ctrl+d` waits on its worktree checks.
fn cleanup_checking_message(domain: &DomainState, live: &[uuid::Uuid]) -> String {
    match live {
        [id] => match domain.get(*id).and_then(|task| task.number) {
            Some(number) => format!("checking T{number}'s worktree…"),
            None => "checking the worktree…".to_string(),
        },
        _ => format!("checking {}…", plural(live.len(), "worktree")),
    }
}

/// A check whose inspections all landed, as the inspections its card opens with.
fn landed_inspections(check: CleanupCheck) -> LandedInspections {
    let results = check.batch.results().unwrap_or_default();
    let mut inspections = check
        .plans
        .iter()
        .zip(results)
        .zip(check.merge_checks)
        .map(|((plan, preview), merge_check)| (plan.task_id, preview, merge_check))
        .collect::<Vec<_>>();
    inspections.extend(check.refused);
    LandedInspections {
        what: check.what,
        plans: check.plans,
        inspections,
    }
}

/// Open the card a `ctrl+d` waited for, once its worktree checks landed, on the outer board and
/// on a project preview. A request no longer current (the cursor, marks, or surface moved, or
/// the task changed) opens nothing and says so.
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn land_cleanup_checks_with_host(
    store: &TaskStore,
    domain: &mut DomainState,
    model: &mut BoardModel,
    save_recovery: &mut SaveRecovery<DomainState>,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
    name_agent: &mut dyn FnMut(dispatch::AgentNaming),
) -> io::Result<()> {
    if save_recovery.is_pending() {
        return Ok(());
    }
    let seat_focused = model.project_right_seat_focused();
    land_cleanup_check_on(
        store,
        domain,
        model,
        !seat_focused,
        save_recovery,
        host_kind,
        host,
        name_agent,
    )?;
    if let Some(seat) = model.preview_seat_mut() {
        land_cleanup_check_on(
            store,
            domain,
            seat,
            seat_focused,
            save_recovery,
            host_kind,
            host,
            name_agent,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn land_cleanup_check_on(
    store: &TaskStore,
    domain: &mut DomainState,
    board: &mut BoardModel,
    focused: bool,
    save_recovery: &mut SaveRecovery<DomainState>,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
    name_agent: &mut dyn FnMut(dispatch::AgentNaming),
) -> io::Result<()> {
    let Some(check) = board.take_landed_cleanup_check() else {
        return Ok(());
    };
    let surface_unchanged = check.surface == (board.input_mode(), board.popup());
    let current = focused
        && surface_unchanged
        && board.cleanup_prompt().is_none()
        && match &check.what {
            // A mark or an archived focus would turn the landing `ctrl+d` into a plain done.
            CleanupCheckFor::Cursor(id) => {
                !board.bulk_verb_active()
                    && !board.focus_is_archived()
                    && board.selected_id() == Some(*id)
            }
            CleanupCheckFor::Marked(targets) => {
                board.bulk_verb_active() && &cleanup_targets(domain, board) == targets
            }
            CleanupCheckFor::Approve(id) => {
                !board.bulk_verb_active()
                    && !board.focus_is_archived()
                    && domain
                        .get(*id)
                        .is_some_and(|task| task.status == HumanStatus::Review)
            }
        };
    if !current {
        board.set_message(CLEANUP_CHECK_STALE);
        return Ok(());
    }
    let landed = landed_inspections(check);
    let what = landed.what.clone();
    board.set_landed_inspections(Some(landed));
    match what {
        CleanupCheckFor::Cursor(_) | CleanupCheckFor::Marked(_) => {
            handle_board_intent_with_host(
                store,
                domain,
                board,
                BoardIntent::Complete,
                save_recovery,
                false,
                host_kind,
                host,
                name_agent,
            )?;
        }
        CleanupCheckFor::Approve(id) => {
            finish_approval(
                store,
                domain,
                board,
                save_recovery,
                id,
                false,
                host_kind,
                host,
                name_agent,
            )?;
        }
    }
    // A request that did not reach its card (a refusal first) leaves nothing to reuse.
    board.set_landed_inspections(None);
    Ok(())
}

/// Start the card's pull-request lookup through `gh`, off the event loop.
pub(in crate::app) fn begin_cleanup_pr_probe(
    project: Option<std::path::PathBuf>,
    record: &crate::domain::Dispatch,
    host: &mut impl DispatchHost,
) -> Option<dispatch::PrProbe> {
    project.map(|project| host.begin_pr_probe(&project, &record.branch))
}
