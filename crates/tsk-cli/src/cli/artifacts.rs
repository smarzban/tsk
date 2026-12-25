//! Headless artifacts: attach, relabel, remove, and list a task's references by position.

use std::path::PathBuf;

use uuid::Uuid;

use crate::cli::common;
use crate::cli::parser::TaskAddress;
use crate::domain::{current_actor, Artifact, ArtifactDraft, ArtifactError, DomainError};
use crate::domain::{DomainState, Task};

/// The `artifacts` action parsed from argv.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactsAction {
    /// No action word: print what is attached.
    List,
    Add {
        target: String,
        label: Option<String>,
    },
    /// Remove the artifact at `position` (1-based, in listed order).
    Remove { position: usize },
}

/// An artifacts failure after parsing and before presenting output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactsError {
    UnknownTask,
    SoftDeletedTask,
    Artifact(ArtifactError),
    Store(String),
}

impl ArtifactsError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownTask => "unknown-task",
            Self::SoftDeletedTask => "soft-deleted-task",
            Self::Artifact(error) => error.code(),
            Self::Store(_) => "store-error",
        }
    }
}

/// What an add did with its target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddOutcome {
    Added,
    /// The target was already attached and got this label.
    Labeled,
    /// The target was already attached and nothing about it changed.
    Unchanged,
}

/// What one artifacts command did or read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactsResult {
    Listed(Vec<Artifact>),
    Added {
        position: usize,
        artifact: Artifact,
        outcome: AddOutcome,
    },
    Removed {
        position: usize,
        artifact: Artifact,
    },
}

/// A successful artifacts command, with how many artifacts the task has after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactsDone {
    pub number: u64,
    pub result: ArtifactsResult,
    pub total: usize,
}

/// Run one artifacts action. A change runs under the store lock; a refusal, or an add that
/// changes nothing, persists nothing. Listing only reads.
pub fn run(
    address: TaskAddress,
    action: ArtifactsAction,
    state_dir: Option<PathBuf>,
) -> Result<ArtifactsDone, ArtifactsError> {
    let store = common::open_store(state_dir);
    if action == ArtifactsAction::List {
        let state = store
            .load()
            .map_err(|error| ArtifactsError::Store(error.to_string()))?;
        let task = live_task(&state, address)?;
        let artifacts = task.artifacts.clone();
        return Ok(done(task, ArtifactsResult::Listed(artifacts)));
    }
    store
        .locked_transition_if_changed(|domain| {
            let outcome = apply(domain, address, &action);
            let changed = outcome.as_ref().is_ok_and(|done| {
                !matches!(
                    done.result,
                    ArtifactsResult::Listed(_)
                        | ArtifactsResult::Added {
                            outcome: AddOutcome::Unchanged,
                            ..
                        }
                )
            });
            Ok((outcome, changed))
        })
        .map_err(ArtifactsError::Store)?
}

fn live_task(domain: &DomainState, address: TaskAddress) -> Result<&Task, ArtifactsError> {
    match common::find_task(domain, address) {
        None => Err(ArtifactsError::UnknownTask),
        Some(task) if task.soft_deleted => Err(ArtifactsError::SoftDeletedTask),
        Some(task) => Ok(task),
    }
}

fn done(task: &Task, result: ArtifactsResult) -> ArtifactsDone {
    ArtifactsDone {
        number: task.number.expect("loaded tasks have a number"),
        result,
        total: task.artifacts.len(),
    }
}

fn apply(
    domain: &mut DomainState,
    address: TaskAddress,
    action: &ArtifactsAction,
) -> Result<ArtifactsDone, ArtifactsError> {
    let id: Uuid = live_task(domain, address)?.id;
    let by = current_actor();
    let result = match action {
        ArtifactsAction::List => {
            ArtifactsResult::Listed(live_task(domain, address)?.artifacts.clone())
        }
        ArtifactsAction::Add { target, label } => {
            let draft = ArtifactDraft::from_input(target, label.as_deref())
                .map_err(ArtifactsError::Artifact)?;
            let before = live_task(domain, address)?.artifacts.len();
            let changed = domain
                .add_artifact(id, target, label.as_deref(), 0, &by)
                .map_err(map_domain_error)?;
            let artifacts = &live_task(domain, address)?.artifacts;
            let index = artifacts
                .iter()
                .position(|artifact| artifact.refers_to(draft.target(), None))
                .expect("the target is attached");
            ArtifactsResult::Added {
                position: index + 1,
                artifact: artifacts[index].clone(),
                outcome: match (changed, artifacts.len() > before) {
                    (true, true) => AddOutcome::Added,
                    (true, false) => AddOutcome::Labeled,
                    (false, _) => AddOutcome::Unchanged,
                },
            }
        }
        ArtifactsAction::Remove { position } => ArtifactsResult::Removed {
            position: *position,
            artifact: domain
                .remove_artifact(id, *position, &by)
                .map_err(map_domain_error)?,
        },
    };
    Ok(done(live_task(domain, address)?, result))
}

fn map_domain_error(error: DomainError) -> ArtifactsError {
    match error {
        DomainError::UnknownId(_) | DomainError::NoticeTask(_) => ArtifactsError::UnknownTask,
        DomainError::SoftDeleted(_) => ArtifactsError::SoftDeletedTask,
        DomainError::Artifact(error) => ArtifactsError::Artifact(error),
        other => ArtifactsError::Store(other.to_string()),
    }
}
