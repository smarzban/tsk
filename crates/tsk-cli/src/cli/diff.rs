//! `tsk diff`: run the configured diff tool on a dispatched task's worktree, in this terminal.

use std::path::PathBuf;

use crate::agents::DiffSettings;
use crate::cli::common;
use crate::cli::context::InvocationContext;
use crate::cli::parser::TaskAddress;
use crate::dispatch::{prepare_diff, run_diff_here, DiffError, DiffRequest};
use crate::store::TaskStore;

pub fn run(
    target: TaskAddress,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<(), DiffError> {
    let state_dir = context.state_dir(state_dir);
    let (state_dir, mut host) = crate::cli::dispatch::system_host(Some(state_dir), context);
    let state = TaskStore::new(&state_dir)
        .load()
        .map_err(|error| DiffError::Store(error.to_string()))?;
    let task = common::find_task_id(&state, target)
        .and_then(|id| state.get(id))
        .ok_or(DiffError::UnknownTask)?;
    let settings =
        DiffSettings::load(&state_dir).map_err(|error| DiffError::Config(error.to_string()))?;
    let request = DiffRequest::new(task, settings, context.host_kind())?;
    // The tool may stay open for hours. It needs none of the board.
    drop(state);
    let prepared = prepare_diff(&request, &mut host)?;
    // Said before the tool takes the screen.
    if prepared.agent_gone {
        eprintln!(
            "tsk diff: warning: T{}'s agent is not running: the diff tool may pick another one",
            request.number
        );
    }
    run_diff_here(&request, &prepared, &mut host)
}
