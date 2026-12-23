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
pub(in crate::app) const REVIEW_ROUND_CHANGED: &str =
    "review round changed elsewhere; check the page and press ctrl+w again";

/// Reload the durable task, check non-IO eligibility, hand the launch to the host worker, and
/// immediately drain inline hosts so test hosts settle within the same intent call.
pub(in crate::app) fn launch_reviewer_from_board(
    store: &TaskStore,
    domain: &DomainState,
    model: &mut BoardModel,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
    name_agent: &mut dyn FnMut(dispatch::AgentNaming),
) -> io::Result<()> {
    if model.input_target_mut().review_launch_running() {
        model
            .input_target_mut()
            .set_message(REVIEW_LAUNCH_ALREADY_RUNNING);
        return Ok(());
    }
    let displayed = model.input_target_mut().page_review_snapshot();
    let Some(target) = model
        .input_target_mut()
        .page_task_id()
        .or_else(|| model.input_target_mut().selected_id())
    else {
        model.input_target_mut().set_message("select a task first");
        return Ok(());
    };
    let Some(baseline) = load_baseline(store, domain, model)? else {
        return Ok(());
    };
    let Some(task) = baseline.get(target) else {
        model
            .input_target_mut()
            .set_message("task is not on the board");
        return Ok(());
    };
    if let Some((disp_id, disp_key, disp_on)) = displayed {
        if disp_id == target {
            let unchanged = task.block.as_ref().is_some_and(|round| {
                round.is_review() && round.key() == disp_key && round.on == disp_on
            });
            if !unchanged {
                model.sync_from_domain(&baseline);
                model.input_target_mut().set_message(REVIEW_ROUND_CHANGED);
                return Ok(());
            }
        }
    }
    let number = task.number.unwrap_or(0);
    let profiles = match AgentProfiles::load(store.path()) {
        Ok(profiles) => profiles,
        Err(error) => {
            model.input_target_mut().set_message(error.to_string());
            return Ok(());
        }
    };
    // Pure in-memory exact check on the event loop; canonical symlink matching runs on the worker.
    let archived_projects = baseline.archived_projects();
    let project_archived = match &task.scope {
        TaskScope::Global => false,
        TaskScope::Project { path } => archived_projects.contains(path),
    };
    let eligible = match dispatch::check_review_launch(task, &profiles, project_archived, host_kind)
    {
        Ok(eligible) => eligible,
        Err(error) => {
            model.input_target_mut().set_message(error.message(number));
            return Ok(());
        }
    };
    let request = ReviewLaunchRequest {
        number: eligible.number,
        task: task.clone(),
        profiles,
        project_archived,
        archived_projects,
        host_kind,
        reviewer: eligible.reviewer.clone(),
    };
    model.input_target_mut().set_message(format!(
        "launching @{} to review T{}…",
        eligible.reviewer, eligible.number
    ));
    let job = host.begin_review_launch(request);
    model
        .input_target_mut()
        .begin_review_launch(ReviewLaunchRun {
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
