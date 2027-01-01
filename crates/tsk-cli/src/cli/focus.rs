//! `tsk focus`: bring the pane of a dispatched task's running agent to the front.

use std::path::PathBuf;

use crate::cli::common;
use crate::cli::context::InvocationContext;
use crate::cli::parser::TaskAddress;
use crate::dispatch::{focus_agent_with_host, FocusError, FocusRequest, PaneFocus};
use crate::store::TaskStore;

/// The task's number and what the person sees now.
pub fn run(
    target: TaskAddress,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<(u64, PaneFocus), FocusError> {
    let state_dir = context.state_dir(state_dir);
    let (state_dir, mut host) = crate::cli::dispatch::system_host(Some(state_dir), context);
    let state = TaskStore::new(&state_dir)
        .load()
        .map_err(|error| FocusError::Store(error.to_string()))?;
    let task = common::find_task_id(&state, target)
        .and_then(|id| state.get(id))
        .ok_or(FocusError::UnknownTask)?;
    let request = FocusRequest::new(task, context.host_kind())?;
    let focus = focus_agent_with_host(&request, &mut host)?;
    Ok((request.number, focus))
}
