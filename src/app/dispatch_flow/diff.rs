//! `i` on a task: open the configured diff tool on its worktree, beside the board.

use crate::agents::DiffSettings;
use crate::dispatch::{DiffError, DiffRequest, DispatchHost, HostKind};
use crate::domain::DomainState;
use crate::store::TaskStore;
use crate::ui::board::BoardModel;

/// Check the task on the page or under the cursor and hand the rest to the host's worker. Marks
/// do not count: one diff at a time.
pub(in crate::app) fn open_diff_from_board(
    store: &TaskStore,
    domain: &DomainState,
    model: &mut BoardModel,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) {
    let seat = model.input_target_mut();
    if seat.diff_opening() {
        seat.set_message("a diff is already opening");
        return;
    }
    let target = seat.page_task_id().or_else(|| seat.selected_id());
    let Some(task) = target.and_then(|id| domain.get(id)) else {
        seat.set_message("select a task first");
        return;
    };
    let name = task.board_identifier().unwrap_or_else(|| "the task".into());
    let request = DiffSettings::load(store.path())
        .map_err(|error| DiffError::Config(error.to_string()))
        .and_then(|settings| DiffRequest::new(task, settings, host_kind))
        .and_then(|request| match host_kind.is_hosted() {
            true => Ok(request),
            false => Err(DiffError::NoHost),
        });
    match request {
        Ok(request) => {
            seat.set_message(format!("opening {name}'s diff…"));
            let number = request.number;
            let job = host.begin_diff(request);
            seat.begin_diff(number, job);
            // Inline test hosts are done by now.
            land_diff(model);
        }
        Err(error) => seat.set_message(crate::ui::terminal_text(&error.message(&name))),
    }
}

/// Say what came of a diff once it opened or failed to.
pub(in crate::app) fn land_diff(model: &mut BoardModel) {
    let Some((number, result)) = model.take_diff() else {
        return;
    };
    let message = match result {
        // Short enough for a status row of 80 columns.
        Ok(opened) if opened.agent_gone => {
            format!("opened T{number}'s diff · its agent is gone: check where comments go")
        }
        Ok(_) => format!("opened T{number}'s diff"),
        Err(error) => error.message(&format!("T{number}")),
    };
    model
        .input_target_mut()
        .set_message(crate::ui::terminal_text(&message));
}
