//! Board-side reviewer launch (`ctrl+w` on an open review round) off the event loop.

use std::io;

use crate::agents::AgentProfiles;
use crate::dispatch::{self, DispatchHost, HostKind, ReviewLaunchRequest};
use crate::domain::{DomainState, TaskScope};
use crate::store::TaskStore;
use crate::ui::board::{BoardModel, ReviewLaunchRun};

use crate::app::runtime::load_baseline;

pub(in crate::app) const REVIEW_LAUNCH_RUNNING: &str = "a reviewer launch is still running";
pub(in crate::app) const REVIEW_LAUNCH_ALREADY_RUNNING: &str =
    "a reviewer launch is already running";

/// Reload the durable task, check non-IO eligibility, hand the launch to the host worker, and
/// immediately drain inline hosts so test hosts settle within the same intent call.
pub(in crate::app) fn launch_reviewer_from_board(
    store: &TaskStore,
    model: &mut BoardModel,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
    name_agent: &mut dyn FnMut(dispatch::AgentNaming),
) -> io::Result<()> {
    if model.review_launch_running() {
        model.set_message(REVIEW_LAUNCH_ALREADY_RUNNING);
        return Ok(());
    }
    let Some(target) = model.page_task_id().or_else(|| model.selected_id()) else {
        model.set_message("select a task first");
        return Ok(());
    };
    let Some(baseline) = load_baseline(store, model)? else {
        return Ok(());
    };
    let Some(task) = baseline.get(target) else {
        model.set_message("task is not on the board");
        return Ok(());
    };
    let number = task.number.unwrap_or(0);
    let profiles = match AgentProfiles::load(store.path()) {
        Ok(profiles) => profiles,
        Err(error) => {
            model.set_message(error.to_string());
            return Ok(());
        }
    };
    let project_archived = match &task.scope {
        TaskScope::Global => false,
        TaskScope::Project { path } => baseline.is_project_archived(path),
    };
    let eligible = match dispatch::check_review_launch(task, &profiles, project_archived, host_kind)
    {
        Ok(eligible) => eligible,
        Err(error) => {
            model.set_message(error.message(number));
            return Ok(());
        }
    };
    let request = ReviewLaunchRequest {
        number: eligible.number,
        task: task.clone(),
        profiles,
        project_archived,
        host_kind,
        reviewer: eligible.reviewer.clone(),
    };
    model.set_message(format!(
        "launching @{} to review T{}…",
        eligible.reviewer, eligible.number
    ));
    let job = host.begin_review_launch(request);
    model.begin_review_launch(ReviewLaunchRun {
        number: eligible.number,
        reviewer: eligible.reviewer,
        job,
    });
    // Inline test hosts finish inside `begin_review_launch`: land them right away.
    land_review_launch(model, name_agent);
    Ok(())
}

/// Drain a finished reviewer launch, update the status row, and start detached Herdr naming
/// when the host returned one.
pub(in crate::app) fn land_review_launch(
    model: &mut BoardModel,
    name_agent: &mut dyn FnMut(dispatch::AgentNaming),
) {
    let Some((number, result)) = model.take_review_launch() else {
        return;
    };
    match result {
        Ok(launched) => {
            let message = launched.launched_message(number);
            if let Some(naming) = launched.naming {
                name_agent(naming);
            }
            model.input_target_mut().set_message(message);
        }
        Err(error) => {
            model.input_target_mut().set_message(error.message(number));
        }
    }
}

/// Unused helper guard: kept so the domain state contract (no store mutation) is explicit at
/// the call site.
#[allow(dead_code)]
fn _never_mutates(_domain: &DomainState) {}
