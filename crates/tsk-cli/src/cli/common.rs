//! Shared store opening, indexed task lookup, and assignee resolution for CLI verbs.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use uuid::Uuid;

use crate::agents::AgentProfiles;
use crate::cli::parser::TaskAddress;
use crate::domain::{Assignee, DomainState, EnvId, EnvironmentWordError, TargetEnv, Task};
use crate::store::{default_state_dir, TaskStore};

/// Resolve an optional `--state-dir` override to the concrete state directory.
pub(crate) fn state_dir_or_default(state_dir: Option<PathBuf>) -> PathBuf {
    state_dir.unwrap_or_else(default_state_dir)
}

/// Open the [`TaskStore`] for `state_dir`, or the default state directory when omitted.
pub(crate) fn open_store(state_dir: Option<PathBuf>) -> TaskStore {
    TaskStore::new(state_dir_or_default(state_dir))
}

/// Look up a task by CLI address, excluding notice rows and preferring `DomainState`'s O(1)
/// indexes (`get` for UUIDs, `task_by_number` for live numbers with a soft-deleted fallback).
pub(crate) fn find_task(state: &DomainState, target: TaskAddress) -> Option<&Task> {
    match target {
        TaskAddress::Id(id) => state.get(id).filter(|task| !task.is_notice()),
        TaskAddress::Number(number) => state.task_by_number(number).or_else(|| {
            state
                .tasks()
                .iter()
                .find(|task| task.number == Some(number) && !task.is_notice())
                .map(Arc::as_ref)
        }),
    }
}

/// Look up a task's UUID by CLI address.
pub(crate) fn find_task_id(state: &DomainState, target: TaskAddress) -> Option<Uuid> {
    find_task(state, target).map(|task| task.id)
}

/// Clone the `Arc<Task>` for a task matching `id`.
pub(crate) fn task_arc(state: &DomainState, id: Uuid) -> Option<Arc<Task>> {
    state.tasks().iter().find(|task| task.id == id).cloned()
}

/// Clone the `Arc<Task>` for a task matching `target`.
pub(crate) fn find_task_arc(state: &DomainState, target: TaskAddress) -> Option<Arc<Task>> {
    let id = find_task_id(state, target)?;
    task_arc(state, id)
}

/// Failure when resolving a list of CLI task addresses for a multi-task verb.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MultiTaskLookupError {
    Unknown(TaskAddress),
    SoftDeleted(TaskAddress),
}

/// Resolve every address in `targets` once each in input order, refusing if any task is
/// missing, unnumbered, or soft-deleted.
pub(crate) fn find_tasks_unique<'a>(
    state: &'a DomainState,
    targets: &[TaskAddress],
) -> Result<Vec<(&'a Task, TaskAddress)>, MultiTaskLookupError> {
    let mut found: Vec<(&'a Task, TaskAddress)> = Vec::new();
    for target in targets {
        let Some(task) = find_task(state, *target) else {
            return Err(MultiTaskLookupError::Unknown(*target));
        };
        if task.number.is_none() {
            return Err(MultiTaskLookupError::Unknown(*target));
        }
        if task.soft_deleted {
            return Err(MultiTaskLookupError::SoftDeleted(*target));
        }
        if !found.iter().any(|(seen, _)| seen.id == task.id) {
            found.push((task, *target));
        }
    }
    Ok(found)
}

/// The linked environment `word` names, by its name or its id.
pub(crate) fn find_environment(state: &DomainState, word: &str) -> Result<EnvId, String> {
    state.find_environment(word).map_err(|error| match error {
        EnvironmentWordError::Unknown => unknown_environment(word),
        EnvironmentWordError::Ambiguous => ambiguous_environment(word),
    })
}

/// What people call the environment `task` runs on; `None` is this machine or ambiguous.
pub(crate) fn env_name(state: &DomainState, task: &Task) -> Option<String> {
    let TargetEnv::Remote(env) = state.resolve_target_env(task) else {
        return None;
    };
    Some(state.environment_name(&env).to_string())
}

pub(crate) fn unknown_environment(word: &str) -> String {
    format!("no environment {word} is linked; tsk env list shows them")
}

pub(crate) fn ambiguous_environment(word: &str) -> String {
    format!("more than one environment matches {word}; use the id of one")
}

/// Load `config.toml` profiles and resolve an assignee name (refusing broken configs).
pub(crate) fn resolve_assignee(state_dir: &Path, name: &str) -> Result<Assignee, String> {
    let profiles = AgentProfiles::load(state_dir).map_err(|error| error.to_string())?;
    profiles.resolve_assignee(name)
}
