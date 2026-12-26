use crate::dispatch::{self, DispatchHost, HostKind};
use crate::domain::{DomainState, HumanStatus};
use crate::save_recovery::SaveRecovery;
use crate::ui::board::{BoardModel, CleanupCheckFor};
use crate::ui::input::BoardIntent;
use std::io;

use crate::app::backend::BoardBackend;
use crate::app::bootstrap::record_notice_dismissals_without_blocking_persist;
use crate::app::cleanup::{
    adopt_merge_method, close_converged_workspace, offer_cleanup_prompt_for, CleanupOffer,
    CLEANUP_BUSY,
};
use crate::app::dispatch_flow::bulk::open_bulk_start_card;
use crate::app::dispatch_flow::elsewhere;
use crate::app::dispatch_flow::{
    report_released, run_board_dispatch, save_releasing, start_plain_and_save, with_released,
};
use crate::app::orchestrator::handle_board_intent_with_host;
use crate::app::persistence::fail_board_save;
use crate::app::runtime::load_baseline;

/// Whether a start verb moves `task` to started: `ctrl+s` starts open, ready, and blocked tasks, the
/// palette's **set status: started** any task not started yet.
pub(in crate::app) fn start_moves(task: &crate::domain::Task, any_status: bool) -> bool {
    if any_status {
        task.status != HumanStatus::Started
    } else {
        crate::ui::board::ctrl_s_starts(task.status)
    }
}

/// Whether a start of `task` would launch its agent: assigned, never dispatched, not done, not
/// archived, and dispatch can work here. A done task set back to started is a status
/// correction and never launches.
pub(in crate::app) fn start_launches(
    domain: &DomainState,
    task: &crate::domain::Task,
    host_kind: HostKind,
) -> bool {
    start_assigns_a_launch(task) && dispatch::launch_unavailable(domain, task, host_kind).is_none()
}

/// Assigned, never dispatched, not done, not archived: a start that would launch if it could.
pub(in crate::app) fn start_assigns_a_launch(task: &crate::domain::Task) -> bool {
    task.agent_assignee().is_some()
        && task.dispatch.is_none()
        && task.status != HumanStatus::Done
        && !task.archived
}

/// Why a start of `task` launches nothing although it is assigned and never dispatched:
/// outside Herdr, or a desk task. Such a start is plain and says why.
pub(in crate::app) fn start_no_launch(
    domain: &DomainState,
    task: &crate::domain::Task,
    host_kind: HostKind,
) -> Option<&'static str> {
    start_assigns_a_launch(task)
        .then(|| dispatch::launch_unavailable(domain, task, host_kind))
        .flatten()
}

/// `started · no launch: <reason> (T3, T4)` for the rows of a set that could not launch,
/// grouped by reason.
fn no_launch_rows_message(rows: &[(String, &'static str)]) -> Option<String> {
    let mut reasons: Vec<&'static str> = rows.iter().map(|(_, reason)| *reason).collect();
    reasons.dedup();
    reasons.sort_unstable();
    reasons.dedup();
    let parts = reasons
        .iter()
        .map(|reason| {
            let ids = rows
                .iter()
                .filter(|(_, row)| row == reason)
                .map(|(identifier, _)| identifier.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            format!("{reason} ({ids})")
        })
        .collect::<Vec<_>>();
    (!parts.is_empty()).then(|| dispatch::no_launch_message(&parts.join(" · ")))
}

/// Route a start (`ctrl+s`, palette **set status: started**) before the reducer sees it.
/// Returns `true` when the start was handled here: it dispatched, opened the relaunch or bulk
/// card, or refused. `false` leaves it to the reducer as a plain status change.
///
/// - Unassigned, a running agent, or a done task: plain.
/// - Assigned and never dispatched: dispatch, which starts it.
/// - Dispatched and the agent is gone: the relaunch card (`y` relaunch, `n` just start).
/// - A marked set where any start would launch: the bulk card listing what launches and what
///   only starts. Dispatched tasks in a set only start; relaunching stays cursor-only.
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn route_board_start(
    store: &dyn BoardBackend,
    domain: &mut DomainState,
    model: &mut BoardModel,
    save_recovery: &mut SaveRecovery<DomainState>,
    baseline: &DomainState,
    any_status: bool,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
    name_agent: &mut dyn FnMut(dispatch::AgentNaming),
) -> bool {
    // Decide against the durable record: an assignment made elsewhere must launch. The
    // invoked targets are kept; if the refresh drops or reanchors them, the start is refused
    // rather than handed to a reducer that would read the new cursor.
    let mut targets = model.verb_target_ids();
    targets.sort();
    domain.merge_tasks_from_disk(baseline);
    model.sync_from_domain(domain);
    let mut refreshed = model.verb_target_ids();
    refreshed.sort();
    if refreshed != targets {
        model.clear_marks();
        model.set_message(START_TARGET_CHANGED);
        return true;
    }
    let Some(store) = store.local_store() else {
        // Without an agent to launch it is the reducer's, as on the board's own machine.
        let refusal = elsewhere::start_refusal(domain, &targets, any_status);
        let refused = refusal.is_some();
        refusal.into_iter().for_each(|line| model.set_message(line));
        return refused;
    };
    let launches = |task: &crate::domain::Task| {
        start_moves(task, any_status) && start_launches(domain, task, host_kind)
    };
    if model.bulk_verb_active() {
        // A set where nothing would launch is the plain batch, with no card and no
        // dispatch-only checks. Assigned rows that cannot launch here say why.
        if !targets
            .iter()
            .filter_map(|id| domain.get(*id))
            .any(launches)
        {
            let no_launch = targets
                .iter()
                .filter_map(|id| domain.get(*id))
                .filter(|task| start_moves(task, any_status))
                .filter_map(|task| {
                    start_no_launch(domain, task, host_kind).map(|reason| {
                        (
                            task.board_identifier()
                                .unwrap_or_else(|| "task".to_string()),
                            reason,
                        )
                    })
                })
                .collect::<Vec<_>>();
            let Some(message) = no_launch_rows_message(&no_launch) else {
                return false;
            };
            let corrections = targets
                .iter()
                .filter(|id| {
                    any_status
                        && domain
                            .get(**id)
                            .is_some_and(|task| task.status == HumanStatus::Done || task.archived)
                })
                .copied()
                .collect::<Vec<_>>();
            model.clear_marks();
            if let Some(started) = start_plain_and_save(
                store,
                domain,
                model,
                save_recovery,
                baseline.clone(),
                &targets,
                &corrections,
                any_status,
                false,
                host_kind,
                host,
            ) {
                model.set_message(started.with_delivery(message));
            }
            return true;
        }
        return open_bulk_start_card(domain, model, store, &targets, any_status, host_kind, host);
    }
    let Some(task) = targets.first().and_then(|id| domain.get(*id)) else {
        return false;
    };
    if task.agent_assignee().is_none()
        || !start_moves(task, any_status)
        || task.status == HumanStatus::Done
        || task.archived
    {
        return false;
    }
    match dispatch::start_route(domain, task, crate::domain::OWNER, host_kind, host) {
        dispatch::StartRoute::Plain => false,
        dispatch::StartRoute::NoLaunch { reason } => {
            let target = task.id;
            if let Some(started) = start_plain_and_save(
                store,
                domain,
                model,
                save_recovery,
                baseline.clone(),
                &[target],
                &[],
                any_status,
                false,
                host_kind,
                host,
            ) {
                model.set_message(started.with_delivery(dispatch::no_launch_message(reason)));
            }
            true
        }
        dispatch::StartRoute::Dispatch => {
            let target = task.id;
            run_board_dispatch(
                store,
                domain,
                model,
                save_recovery,
                Some(target),
                false,
                host_kind,
                host,
                name_agent,
            );
            true
        }
        dispatch::StartRoute::AgentGone { assignee } => {
            let target = task.id;
            open_relaunch_card(domain, model, target, assignee, any_status);
            true
        }
    }
}

/// Open the start-anyway card when a start (`ctrl+s`, palette **set status: started**) would
/// move a task that still waits on others: `T203 runs after T202 (started). Start anyway?`.
/// The marks stay for the replay. `y` sets [`BoardModel::start_anyway`] for one pass.
pub(in crate::app) fn ask_before_starting_waiting(
    domain: &DomainState,
    model: &mut BoardModel,
    intent: &BoardIntent,
) -> bool {
    if model.start_anyway {
        return false;
    }
    let any_status = *intent != BoardIntent::PrimaryVerb;
    let waiting: Vec<String> = model
        .verb_target_ids()
        .iter()
        .filter_map(|id| domain.get(*id))
        .filter(|task| !task.is_notice() && start_moves(task, any_status))
        .filter_map(|task| domain.waiting_text(task))
        .collect();
    if waiting.is_empty() {
        return false;
    }
    model.begin_dispatch_prompt(crate::ui::board::DispatchPrompt::start_anyway(
        crate::ui::board::StartAnywayPrompt {
            waiting,
            intent: intent.clone(),
        },
    ));
    true
}

/// The status row when a refresh before a start dropped or moved its target.
pub(in crate::app) const START_TARGET_CHANGED: &str =
    "that task changed elsewhere · nothing started";

/// Ask before relaunching `target`'s gone agent: `y` relaunches, `n` only starts.
pub(in crate::app) fn open_relaunch_card(
    domain: &DomainState,
    model: &mut BoardModel,
    target: uuid::Uuid,
    assignee: String,
    any_status: bool,
) {
    let Some(task) = domain.get(target) else {
        return;
    };
    let prompt = crate::ui::board::RelaunchPrompt {
        task_id: target,
        number: task.number.unwrap_or_default(),
        any_status,
        assignee,
        worktree: task
            .dispatch
            .as_ref()
            .map(|record| record.worktree.clone())
            .unwrap_or_default(),
        env: domain.resolve_target_env(task),
    };
    model.clear_marks();
    model.begin_dispatch_prompt(crate::ui::board::DispatchPrompt::relaunch(prompt));
}

/// The feedback box's `ctrl+d`: store any feedback (held until it lands, like `shift+enter`),
/// close the box, then complete the task through the cleanup card when its dispatch is live.
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn approve_review(
    store: &dyn BoardBackend,
    domain: &mut DomainState,
    model: &mut BoardModel,
    save_recovery: &mut SaveRecovery<DomainState>,
    id: uuid::Uuid,
    quick_capture: bool,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
    name_agent: &mut dyn FnMut(dispatch::AgentNaming),
) -> io::Result<()> {
    if model.cleanup_running() {
        model.set_message(CLEANUP_BUSY);
        return Ok(());
    }
    // The box approves the round it was opened on, never a newer one merged in meanwhile.
    if !model.reply_box_current(domain) {
        return Ok(());
    }
    let has_feedback = model
        .reply_draft()
        .is_some_and(|draft| !draft.trim().is_empty());
    if has_feedback {
        handle_board_intent_with_host(
            store,
            domain,
            model,
            BoardIntent::ReplySave,
            save_recovery,
            quick_capture,
            host_kind,
            host,
            name_agent,
        )?;
        // A refused or failed save keeps the box and its draft; approve again after.
        if save_recovery.is_pending() || model.reply_task_id().is_some() {
            return Ok(());
        }
    } else {
        model.close_reply_box();
    }
    finish_approval(
        store,
        domain,
        model,
        save_recovery,
        id,
        quick_capture,
        host_kind,
        host,
        name_agent,
    )
}

/// Approve a review once its feedback is stored: the cleanup card when the task holds a live
/// dispatch, else the task completes.
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn finish_approval(
    store: &dyn BoardBackend,
    domain: &mut DomainState,
    model: &mut BoardModel,
    save_recovery: &mut SaveRecovery<DomainState>,
    id: uuid::Uuid,
    quick_capture: bool,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
    name_agent: &mut dyn FnMut(dispatch::AgentNaming),
) -> io::Result<()> {
    // Read first: the offer below may already record a worktree that is gone.
    let Some(baseline) = load_baseline(store, domain, model) else {
        return Ok(());
    };
    // On another machine than the store's there is no cleanup to offer.
    if let Some(store) = store.local_store() {
        let what = CleanupCheckFor::Approve(id);
        match offer_cleanup_prompt_for(domain, model, id, what, host_kind, host) {
            Ok(CleanupOffer::Prompted) => {
                adopt_merge_method(store, model);
                return Ok(());
            }
            Ok(CleanupOffer::MissingConverged {
                result,
                close_workspace,
            }) => {
                let dispatches = model.bulk_dispatch_slot();
                let released = match save_releasing(store, domain, &dispatches, host_kind, host) {
                    Ok(released) => released,
                    Err(error) => {
                        fail_board_save(domain, model, save_recovery, baseline, error.to_string());
                        return Ok(());
                    }
                };
                model.sync_from_domain(domain);
                let message = close_converged_workspace(&result, close_workspace, host);
                model.set_message(with_released(
                    message,
                    report_released(&released, name_agent),
                ));
                record_notice_dismissals_without_blocking_persist(store, domain);
                return Ok(());
            }
            Ok(CleanupOffer::Busy) => {
                model.set_message(CLEANUP_BUSY);
                return Ok(());
            }
            Ok(CleanupOffer::Checking) => return Ok(()),
            Ok(CleanupOffer::None) => {}
            Err(error) => {
                model.set_message(error.to_string());
                return Ok(());
            }
        }
    }
    handle_board_intent_with_host(
        store,
        domain,
        model,
        BoardIntent::ApproveReview(id),
        save_recovery,
        quick_capture,
        host_kind,
        host,
        name_agent,
    )?;
    Ok(())
}
