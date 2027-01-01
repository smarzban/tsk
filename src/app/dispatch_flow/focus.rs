//! `ctrl+g` on a task: go to the pane its agent runs in.

use crate::dispatch::{DispatchHost, FocusRequest, HostKind};
use crate::domain::DomainState;
use crate::ui::board::BoardModel;

/// Check the task on the page or under the cursor and hand the rest to the host's worker. Marks
/// do not count: one agent can be in front.
pub(in crate::app) fn focus_agent_from_board(
    domain: &DomainState,
    model: &mut BoardModel,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) {
    let seat = model.input_target_mut();
    if seat.focus_running() {
        seat.set_message("already on the way to an agent");
        return;
    }
    let target = seat.page_task_id().or_else(|| seat.selected_id());
    let Some(task) = target.and_then(|id| domain.get(id)) else {
        seat.set_message("select a task first");
        return;
    };
    match FocusRequest::new(task, host_kind) {
        Ok(request) => {
            let number = request.number;
            seat.set_message(format!("going to T{number}'s agent…"));
            let job = host.begin_focus(request);
            seat.begin_focus(number, job);
            // Inline test hosts are done by now.
            land_focus(model);
        }
        Err(error) => {
            let name = task.board_identifier().unwrap_or_else(|| "the task".into());
            seat.set_message(crate::ui::terminal_text(&error.message(&name)));
        }
    }
}

/// Say what came of it once the agent's pane has the focus or could not get it.
pub(in crate::app) fn land_focus(model: &mut BoardModel) {
    let Some((number, result)) = model.take_focus() else {
        return;
    };
    let message = match result {
        Ok(focus) => focus.message(number),
        Err(error) => error.message(&format!("T{number}")),
    };
    model
        .input_target_mut()
        .set_message(crate::ui::terminal_text(&message));
}
