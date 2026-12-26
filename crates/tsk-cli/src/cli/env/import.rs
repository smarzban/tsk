//! `tsk env import`: take over the tasks a linked machine's own store held before the link.

use std::collections::BTreeSet;
use std::path::PathBuf;

use uuid::Uuid;

use super::link::task_list;
use super::remote::{ask, connect_linked, Dump, IMPORT_DUMP, LONG_CALL_TIMEOUT};
use super::{own_id, Board, EnvError};
use crate::domain::ImportedTask;
use crate::store::{parse_document, RestoreError};

/// What an import added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    pub name: String,
    pub tasks: Vec<ImportedTask>,
    /// Tasks there that were on this board, or in its trash, already.
    pub skipped: usize,
}

/// Import every task of the linked environment `name` in one save. The other machine's store is
/// only read. A dispatch there that was not cleaned up refuses: its worktree and agent are
/// known to that store alone.
pub fn import(name: &str, state_dir: Option<PathBuf>) -> Result<Imported, EnvError> {
    let board = Board::open(state_dir)?;
    let linked = board.linked(name)?;
    let connection = connect_linked(&board, &linked)?;
    let Dump { document } = ask(
        &connection,
        &linked.name,
        IMPORT_DUMP,
        (),
        LONG_CALL_TIMEOUT,
    )?;
    drop(connection);
    let mut source = parse_document(document.as_bytes()).map_err(|error| match error {
        RestoreError::Unsupported { found, supported } => EnvError::refused(
            "unsupported-format",
            format!(
                "{} writes store format {found} and this tsk reads up to {supported}; update tsk here",
                linked.name
            ),
        ),
        error => EnvError::refused(
            "remote-refused",
            format!("{} sent a store this tsk cannot read: {error}", linked.name),
        ),
    })?;
    source.assign_numbers_for_persistence();
    let mut busy: Vec<u64> = source
        .uncleaned_dispatches()
        .filter_map(|task| task.number)
        .collect();
    busy.sort_unstable();
    if !busy.is_empty() {
        return Err(EnvError::refused(
            "live-dispatch",
            format!(
                "{} on {} has a dispatch that was not cleaned up; finish it there first",
                task_list(&busy),
                linked.name
            ),
        ));
    }

    let own = own_id(&board.state_dir)?;
    let gone: BTreeSet<Uuid> = board
        .store
        .load_trash()
        .map_err(|error| EnvError::Store(error.to_string()))?
        .into_iter()
        .map(|line| line.task.id)
        .collect();
    let offered = source
        .tasks()
        .iter()
        .filter(|task| !task.soft_deleted && !task.is_notice())
        .count();
    let tasks = board
        .store
        .locked_transition_if_changed(|domain| {
            Ok(
                match domain.import_tasks(&linked.id, Some(&own), source, &gone) {
                    Ok(tasks) => {
                        let changed = !tasks.is_empty();
                        (Ok(tasks), changed)
                    }
                    Err(error) => (
                        Err(EnvError::refused("invalid-project", error.to_string())),
                        false,
                    ),
                },
            )
        })
        .map_err(EnvError::Store)??;
    Ok(Imported {
        name: linked.name,
        skipped: offered - tasks.len(),
        tasks,
    })
}
