pub(super) mod approve;
pub(super) mod bulk;
pub(super) mod elsewhere;
pub(super) mod replies;
pub(super) mod review;
pub(super) mod start;

pub use bulk::{land_bulk_dispatch_with_host, open_bulk_dispatch_card};
pub(in crate::app) use replies::ClosingSummary;
pub(in crate::app) use review::{
    land_review_launch, launch_reviewer_from_board, REVIEW_LAUNCH_RUNNING,
};

use crate::agents::{AgentProfiles, ConfigDocument};
use crate::dispatch::{self, DispatchError, DispatchHost, DispatchResult, HostKind};
use crate::domain::{DomainState, HumanStatus, TargetEnv};
use crate::save_recovery::SaveRecovery;
use crate::store::TaskStore;
use crate::ui::board::BoardModel;

use crate::app::backend::BoardBackend;
use crate::app::bootstrap::record_notice_dismissals_without_blocking_persist;
use crate::app::cleanup::CLEANUP_BUSY;
use crate::app::dispatch_flow::bulk::{BULK_DISPATCH_RUNNING, DISPATCH_RUNNING};
use crate::app::dispatch_flow::replies::{closing_candidates, deliver_closed_records};
use crate::app::dispatch_flow::start::{start_launches, start_moves};
use crate::app::persistence::{board_rejection_message, fail_board_save};

/// Dispatch the task that was under the cursor when the verb was invoked. Marks are cleared and
/// never become targets, even if a refresh moves the visible cursor before host work begins.
pub fn dispatch_task_with_host(
    domain: &mut DomainState,
    model: &mut BoardModel,
    id: uuid::Uuid,
    profiles: &AgentProfiles,
    again: bool,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<DispatchResult, DispatchError> {
    model.clear_marks();
    dispatch::run_with_host(domain, id, profiles, again, host_kind, host)
}

/// Whether the task still carries the dispatch its cleanup row inspected. Another board or the
/// CLI may have cleaned or relaunched it while the card was open; cleanup then must not touch
/// the new worktree or agent.
pub(in crate::app) fn dispatch_unchanged(
    domain: &DomainState,
    task_id: uuid::Uuid,
    inspected: Option<&crate::domain::Dispatch>,
) -> bool {
    inspected.is_some() && domain.get(task_id).and_then(|task| task.dispatch.as_ref()) == inspected
}

/// Save `domain` and start what its completions released, through the start route (plain, or
/// a dispatch for an assigned task never dispatched), decided against the merged state under the
/// save's lock. While a dispatch is landing nothing launches: a released assigned task stays
/// ready and says so, since it may be in that batch.
///
/// The released launches run through the host's background launcher. A host that launches
/// inline has them recorded and saved before this returns, as the CLI does. Otherwise each
/// reads `dispatching to @<assignee>…` here, and `dispatches` holds them until they land
/// ([`land_released_run`]): quit and other dispatches wait for them.
pub(in crate::app) fn save_releasing(
    store: &TaskStore,
    domain: &mut DomainState,
    dispatches: &crate::ui::board::SharedBulkDispatch,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<Vec<dispatch::Released>, crate::store::StoreError> {
    let mut released = dispatch::save_releasing_planned(
        store,
        domain,
        crate::domain::OWNER,
        host_kind,
        dispatches
            .running()
            .then_some(dispatch::NO_LAUNCH_DISPATCH_RUNNING),
        host,
    )?;
    let (mut outcomes, launches, batch) =
        dispatch::begin_released_launches(domain, store.path(), host_kind, host);
    let inline = batch.all_landed();
    if inline {
        outcomes.extend(dispatch::pair_landed(&launches, batch.take_landed()));
    }
    released.extend(dispatch::save_released(store, domain, outcomes));
    if !inline {
        released.extend(launches.iter().map(|launch| dispatch::Released {
            number: launch.number,
            after: launch.after,
            start: dispatch::ReleasedStart::Launching(launch.assignee.clone()),
        }));
        dispatches.begin(crate::ui::board::BulkDispatchRun::released(batch, launches));
    }
    released.sort_by_key(|released| released.number);
    Ok(released)
}

/// Record the released launches that landed, save them, and say how each went. Polled with
/// the other dispatch landings; a failed save reports each lost record, as the CLI does,
/// without save recovery: the done and the starts are already durable.
pub(in crate::app) fn land_released_run(
    store: &TaskStore,
    domain: &mut DomainState,
    model: &mut BoardModel,
    run: crate::ui::board::BulkDispatchRun,
    name_agent: &mut dyn FnMut(dispatch::AgentNaming),
) {
    let landed = run.batch.take_landed();
    if !landed.is_empty() {
        let outcomes = dispatch::pair_landed(&run.released, landed);
        let saved = dispatch::save_released(store, domain, outcomes);
        model.sync_from_domain(domain);
        // On the board that owns input, as every landing: a focused preview shows it there.
        if let Some(note) = report_released(&saved, name_agent) {
            model.input_target_mut().set_message(note);
        }
    }
    if !run.batch.finished() {
        model.begin_bulk_dispatch(run);
    }
}

/// Once the save that carried them landed: name each launched agent and say what started.
pub(in crate::app) fn report_released(
    released: &[dispatch::Released],
    name_agent: &mut dyn FnMut(dispatch::AgentNaming),
) -> Option<String> {
    for released in released {
        if let dispatch::ReleasedStart::Dispatched(result)
        | dispatch::ReleasedStart::Unrecorded(result, _) = &released.start
        {
            if let Some(naming) = result.naming.clone() {
                name_agent(naming);
            }
        }
    }
    dispatch::released_message(released)
}

/// `message`, then what the completion released.
pub(in crate::app) fn with_released(message: String, note: Option<String>) -> String {
    match note {
        Some(note) => format!("{message} · {note}"),
        None => message,
    }
}

/// The board's single-task launch: `ctrl+s` on an assigned task never dispatched, `y` on the
/// relaunch card (`again`), or the palette's **dispatch again**. Checks `target` here, then
/// launches it through the host off the event loop as a one-row run, which quit and every
/// other dispatch wait for. When it lands its record is saved with `started`
/// ([`land_bulk_dispatch_with_host`]); a start that moved the status is undoable: `ctrl+u`
/// restores the status and leaves the agent running. A refusal or a failed launch changes
/// nothing and says why on the status row.
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn run_board_dispatch(
    store: &TaskStore,
    domain: &mut DomainState,
    model: &mut BoardModel,
    save_recovery: &mut SaveRecovery<DomainState>,
    target: Option<uuid::Uuid>,
    again: bool,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
    name_agent: &mut dyn FnMut(dispatch::AgentNaming),
) {
    model.clear_marks();
    if model.bulk_dispatch_running() {
        model.set_message(format!(
            "{} · wait for it to finish",
            dispatch_running(model)
        ));
        return;
    }
    let Some(target) = target else {
        model.set_message(DispatchError::UnknownTask.to_string());
        return;
    };
    // A launch into a worktree the running cleanup has yet to remove would lose it.
    let cleaning = model.cleanup_run().is_some_and(|run| {
        run.rows
            .iter()
            .any(|row| row.task_id == target && !row.state.landed())
    });
    if cleaning {
        model.set_message(CLEANUP_BUSY);
        return;
    }
    if let Err(error) = dispatch::ensure_platform_supported() {
        model.set_message(error.to_string());
        return;
    }
    let document = ConfigDocument::read(store.path());
    let profiles = match document.agent_profiles() {
        Ok(profiles) => profiles,
        Err(error) => {
            model.set_message(error.to_string());
            return;
        }
    };
    let dispatch_settings = document.dispatch_settings().ok();
    let previous = domain
        .get(target)
        .map(|task| task.status)
        .filter(|status| *status != HumanStatus::Started);
    let mut eligible = match dispatch::check_task_again(domain, target, &profiles, again, host_kind)
    {
        Ok(eligible) => eligible,
        Err(DispatchError::NoAssignee) => {
            model.set_message(dispatch::BOARD_NO_ASSIGNEE);
            return;
        }
        Err(DispatchError::AssigneeNotAgent {
            name,
            profile_exists,
            ..
        }) => {
            let message = if name == crate::domain::OWNER {
                "assigned to you, not an agent profile".to_string()
            } else if profile_exists {
                format!("@{name} is assigned as a person: press @ to pick the agent profile")
            } else {
                format!("@{name} is a person, not an agent profile")
            };
            model.set_message(message);
            return;
        }
        // The answer goes on the task, and the launch goes on from there.
        Err(DispatchError::AmbiguousEnvironment(_)) => {
            let task = domain.get(target);
            let on = match task.map(|task| domain.resolve_target_env(task)) {
                Some(TargetEnv::Ambiguous(on)) => on,
                _ => Vec::new(),
            };
            model.clear_message();
            if !model.ask_where_to_launch(target, again, &on) {
                model.set_message(NO_MACHINE_LINKED);
            }
            return;
        }
        Err(error) => {
            model.set_message(error.to_string());
            return;
        }
    };
    if let Some(dispatch_settings) = dispatch_settings {
        eligible = eligible.with_dispatch_settings(dispatch_settings);
    }
    let single = crate::ui::board::SingleDispatch {
        identifier: format!("T{}", eligible.number),
        assignee: eligible.assignee.clone(),
        previous,
    };
    let run =
        crate::ui::board::BulkDispatchRun::single(host.begin_launches(vec![eligible]), single);
    model.set_message(run.message());
    model.begin_bulk_dispatch(run);
    // A host that launched inline has the outcome ready now. Its errors are save failures,
    // which went to save recovery.
    let _ = land_bulk_dispatch_with_host(store, domain, model, save_recovery, name_agent);
}

/// A project that is only on machines that are gone from the board.
const NO_MACHINE_LINKED: &str = "no machine that has joined this board has this project";

/// What is still landing, for a refusal that waits on it.
pub(in crate::app) fn dispatch_running(model: &BoardModel) -> &'static str {
    if model.marked_set_dispatch_running() {
        BULK_DISPATCH_RUNNING
    } else {
        DISPATCH_RUNNING
    }
}

/// Start `ids` as a plain status change in one save and one undo step: the relaunch card's
/// `n`, a start that cannot launch here, and the start-only rows of the bulk card (`bulk_card`
/// records them as start entries beside the card's launches, the rest as status changes). Each row is rechecked against the refreshed
/// board with the rule the card was opened under: a row that no longer moves (started, done,
/// archived, deleted, or out of `ctrl+s`'s open/ready) is left alone, and a row that now
/// needs a launch the card did not show (assigned meanwhile) is refused on the status row.
/// A block or review round a row leaves is delivered to its running agent once the save lands
/// ([`deliver_closed_records`]), or held for save recovery's Retry.
/// Returns the refusals and the delivery line, or `None` when the save failed into recovery.
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn start_plain_and_save(
    store: &dyn BoardBackend,
    domain: &mut DomainState,
    model: &mut BoardModel,
    save_recovery: &mut SaveRecovery<DomainState>,
    baseline: DomainState,
    ids: &[uuid::Uuid],
    corrections: &[uuid::Uuid],
    any_status: bool,
    bulk_card: bool,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Option<PlainStart> {
    let mut moving = Vec::new();
    let mut refused = Vec::new();
    for id in ids {
        let Some(task) = domain.get(*id) else {
            continue;
        };
        // A done or archived row starts only when the card listed it as a correction; one
        // that finished or was archived after the card opened is left alone.
        let corrected = corrections.contains(id);
        if task.soft_deleted
            || ((task.archived || task.status == HumanStatus::Done) && !corrected)
            || !start_moves(task, any_status)
        {
            continue;
        }
        if start_launches(domain, task, host_kind) {
            refused.push(
                task.board_identifier()
                    .unwrap_or_else(|| "task".to_string()),
            );
            continue;
        }
        moving.push(*id);
    }
    if !refused.is_empty() {
        model.set_message(format!(
            "not started: {} assigned since the card opened · ctrl+s launches",
            refused.join(", ")
        ));
    }
    if moving.is_empty() {
        return Some(PlainStart {
            refused,
            delivered: None,
        });
    }
    let closing = closing_candidates(domain, moving.iter().copied());
    let started = if bulk_card {
        domain.start_batch(&moving)
    } else {
        domain.change_status(&moving, HumanStatus::Started, moving.len() > 1)
    };
    if let Err(error) = started {
        model.set_message(board_rejection_message(&error));
        return Some(PlainStart {
            refused,
            delivered: None,
        });
    }
    if let Err(error) = store.merge_save(domain) {
        fail_board_save(domain, model, save_recovery, baseline, error.to_string());
        model.pending_closing.extend(closing);
        return None;
    }
    model.sync_from_domain(domain);
    record_notice_dismissals_without_blocking_persist(store, domain);
    let delivered = if store.local_store().is_some() {
        deliver_closed_records(domain, model, &closing, host_kind, host)
    } else {
        elsewhere::undelivered(domain, &closing)
    };
    if let Some(line) = &delivered {
        model.set_message(line.clone());
    }
    Some(PlainStart { refused, delivered })
}

/// What [`start_plain_and_save`] did once its save landed.
pub(in crate::app) struct PlainStart {
    /// Rows refused because they were assigned since the card opened.
    pub(in crate::app) refused: Vec<String>,
    /// The status-row line for what went to running agents, if anything was tried.
    pub(in crate::app) delivered: Option<String>,
}

impl PlainStart {
    /// `message`, followed by the delivery line when there is one.
    pub(in crate::app) fn with_delivery(&self, message: String) -> String {
        match &self.delivered {
            Some(line) => format!("{message} · {line}"),
            None => message,
        }
    }
}
