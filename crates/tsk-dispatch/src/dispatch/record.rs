//! Recording a launch on its task: one rule for every path that launches.
//!
//! A launch takes seconds, and the board stays usable meanwhile, here and in other processes.
//! So nothing is decided against the copy the launch was checked on: the rule runs on the state
//! merged with the disk, under the store lock, in the save that carries it.

use uuid::Uuid;

use crate::domain::{status_word, DomainState, HumanStatus, Task};
use crate::store::{StoreError, TaskStore};

use super::{
    check::EligibleDispatch,
    cleanup::join_warnings,
    launch::{launch_result, launch_with_host, unrecorded_save},
    unrecorded, DispatchError, DispatchHost, DispatchResult, Launched,
};

/// What someone made of a task while its agent launched. It stays: the launch is recorded and
/// starts nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeptState {
    Deleted,
    Archived,
    Status(HumanStatus),
}

impl KeptState {
    /// `done`, `archived`, `deleted`: the word a message names it by.
    pub fn word(self) -> &'static str {
        match self {
            Self::Deleted => "deleted",
            Self::Archived => "archived",
            Self::Status(status) => status_word(status),
        }
    }
}

/// Why a launch could not be recorded on the task it was for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unrecordable {
    TaskGone,
    DispatchedElsewhere,
}

impl std::fmt::Display for Unrecordable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::TaskGone => "the task is gone",
            Self::DispatchedElsewhere => "it was dispatched elsewhere meanwhile",
        })
    }
}

/// Record `launched` on its task as the task is in `state` now, not as it was checked:
///
/// - gone, or holding another dispatch than the one it was checked with: nothing is recorded;
/// - deleted, archived, or given a status since the check: recorded, and it stays that way;
/// - otherwise recorded, and started when `start` is set.
///
/// A refusal hands the launch back, for the caller to undo or to name.
pub fn record_launch(
    state: &mut DomainState,
    job: EligibleDispatch,
    launched: Launched,
    start: bool,
) -> Result<DispatchResult, (Box<DispatchResult>, Unrecordable)> {
    let refusal = match state.get(job.id) {
        None => Some(Unrecordable::TaskGone),
        // A relaunch replaces the record it was checked against, and only that one.
        Some(task) if task.dispatch.as_ref() != job.checked_dispatch() => {
            Some(Unrecordable::DispatchedElsewhere)
        }
        Some(_) => None,
    };
    if let Some(refusal) = refusal {
        return Err((Box::new(launch_result(job, launched)), refusal));
    }
    let id = job.id;
    let kept = state.get(id).and_then(|task| kept_state(&job, task));
    let mut result = launch_result(job, launched);
    match kept {
        Some(_) => state.record_dispatch_keeping_undo(id, result.record.clone()),
        None => state.record_dispatch_with_status(id, result.record.clone(), start),
    }
    .expect("the task was just read");
    result.kept = kept;
    result.status = state.get(id).map_or(result.status, |task| task.status);
    Ok(result)
}

fn kept_state(job: &EligibleDispatch, task: &Task) -> Option<KeptState> {
    if task.soft_deleted {
        Some(KeptState::Deleted)
    } else if task.archived {
        Some(KeptState::Archived)
    } else {
        job.status_touched_since(task)
            .then_some(KeptState::Status(task.status))
    }
}

/// Save what `record` makes of `outcomes`. It runs once, on `local` merged with the disk, under
/// the save's lock. When the save fails before that (an unreadable store, a restore), it runs on
/// `local` as it is, so a caller that offers a retry still holds the launches.
pub fn save_recording<T, R>(
    store: &TaskStore,
    local: &mut DomainState,
    outcomes: T,
    record: impl FnOnce(&mut DomainState, T) -> R,
) -> (R, Result<(), StoreError>) {
    let mut held = Some((outcomes, record));
    let mut recorded = None;
    let saved = store.reload_merge_save_then(local, |merged| {
        let (outcomes, record) = held.take().expect("a save runs this once");
        recorded = Some(record(merged, outcomes));
    });
    let recorded = recorded.unwrap_or_else(|| {
        let (outcomes, record) = held.take().expect("the save never ran it");
        record(local, outcomes)
    });
    (recorded, saved)
}

/// `tsk dispatch`: launch `job`, then record and start it on the board as it is by then. A
/// launch that cannot be recorded is taken back, so a retry never starts a second agent.
pub fn dispatch_and_save(
    store: &TaskStore,
    local: &mut DomainState,
    job: EligibleDispatch,
    base_override: Option<&str>,
    host: &mut impl DispatchHost,
) -> Result<DispatchResult, DispatchError> {
    let number = job.number;
    let launched = launch_with_host(&job, base_override, host)?;
    let launch = launched.clone();
    let (recorded, saved) = save_recording(store, local, launched, |state, launched| {
        record_launch(state, job, launched, true)
    });
    saved.map_err(|error| unrecorded_save(host, number, &launch, &error))?;
    let mut result = recorded.map_err(|(result, reason)| {
        let error = DispatchError::Store(format!("T{} launched, but {reason}", result.number));
        unrecorded(host, number, &launch, error)
    })?;
    result.claim.recorded();
    let started = KeptState::Status(HumanStatus::Started);
    if let Some(kept) = result.kept.filter(|kept| *kept != started) {
        let note = format!(
            "T{} stays {}: it changed while its agent launched",
            result.number,
            kept.word()
        );
        result.warning = join_warnings(result.warning.take(), Some(note));
    }
    Ok(result)
}

/// Mark `id`'s dispatch cleaned on the board as it is now, when it is still the `cleaned` one.
/// A task dispatched again while its old worktree went keeps the new record.
pub fn save_cleaned(
    store: &TaskStore,
    local: &mut DomainState,
    id: Uuid,
    cleaned: &crate::domain::Dispatch,
    outcome: crate::domain::CleanupOutcome,
) -> Result<(), StoreError> {
    let ((), saved) = save_recording(store, local, (), |state, ()| {
        let current = state.get(id).and_then(|task| task.dispatch.as_ref());
        if current == Some(cleaned) {
            state
                .record_dispatch_cleaned(id, outcome)
                .expect("the task was just read");
        }
    });
    saved
}
