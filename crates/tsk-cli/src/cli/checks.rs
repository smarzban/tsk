//! Headless check marking: set checks of a task's open review round by their positions.

use std::path::PathBuf;

use uuid::Uuid;

use crate::cli::common;
use crate::cli::context::InvocationContext;
use crate::cli::parser::TaskAddress;
use crate::domain::{CheckState, DomainError, DomainState};
use crate::spool::{Seen, SeenReview};

/// The `checks` action parsed from argv.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChecksAction {
    /// Set the check at `position` (1-based, in `tsk list <task> --json` order) to `state`.
    Set { position: usize, state: CheckState },
    /// Set several checks at once (`1=passed 2=failed`): all or nothing, one save.
    SetMany(Vec<(usize, CheckState)>),
}

/// A checks failure after parsing and before presenting output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChecksError {
    UnknownTask,
    SoftDeletedTask,
    NotInReview,
    UnknownCheck,
    /// The checks were of another review, or were rewritten since.
    ReviewChanged,
    Store(String),
}

impl ChecksError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownTask => "unknown-task",
            Self::SoftDeletedTask => "soft-deleted-task",
            Self::NotInReview => "not-in-review",
            Self::UnknownCheck => "unknown-check",
            Self::ReviewChanged => "review-changed",
            Self::Store(_) => "store-error",
        }
    }
}

/// A check after a successful `set`, whether or not its state changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChecksResult {
    pub number: u64,
    pub position: usize,
    pub text: String,
    pub state: CheckState,
    /// Every check of the open review round after the change, in order.
    pub checks: Vec<(String, CheckState)>,
    /// Each check the command set, as `(position, text, state)`, in the order given.
    pub set: Vec<(usize, String, CheckState)>,
}

/// Apply one checks action under the store lock. A refusal, or a check already in the asked
/// state, persists nothing.
pub fn run(
    task_address: TaskAddress,
    action: ChecksAction,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<ChecksResult, ChecksError> {
    let store = context.store(state_dir);
    context
        .transition(&store, |domain| {
            let task_id = common::find_task_id(domain, task_address);
            let outcome = task_id.map_or(Err(ChecksError::UnknownTask), |task_id| {
                apply(domain, task_id, action.clone(), context.seen.as_ref())
            });
            let changed = outcome.as_ref().is_ok_and(|(_, changed)| *changed);
            Ok((outcome.map(|(result, _)| result), changed))
        })
        .map_err(ChecksError::Store)?
}

fn apply(
    domain: &mut DomainState,
    task_id: Uuid,
    action: ChecksAction,
    seen: Option<&Seen>,
) -> Result<(ChecksResult, bool), ChecksError> {
    let pairs = match action {
        ChecksAction::Set { position, state } => vec![(position, state)],
        ChecksAction::SetMany(pairs) => pairs,
    };
    let task = domain.get(task_id).ok_or(ChecksError::UnknownTask)?;
    if task.soft_deleted {
        return Err(ChecksError::SoftDeletedTask);
    }
    // Every position is checked before any change, so a refused set persists nothing.
    let round = task
        .block
        .as_ref()
        .filter(|block| block.is_review())
        .ok_or(ChecksError::NotInReview)?;
    // A position means what it meant to whoever looked: never pass a check nobody ran.
    if let Some(seen) = seen {
        let now = SeenReview::of(task, pairs.iter().map(|(position, _)| *position));
        if now.is_none() || now != seen.review {
            return Err(ChecksError::ReviewChanged);
        }
    }
    if pairs
        .iter()
        .any(|(position, _)| round.checks.get(position - 1).is_none())
    {
        return Err(ChecksError::UnknownCheck);
    }
    let mut changed = false;
    for (position, state) in &pairs {
        // The parser refuses 0, so `position - 1` is the check's index.
        changed |=
            domain
                .set_check(task_id, position - 1, *state)
                .map_err(|error| match error {
                    DomainError::NotInReview(_) => ChecksError::NotInReview,
                    DomainError::UnknownCheck(_) => ChecksError::UnknownCheck,
                    DomainError::UnknownId(_) => ChecksError::UnknownTask,
                    other => ChecksError::Store(other.to_string()),
                })?;
    }
    let task = domain.get(task_id).expect("task exists");
    let checks: Vec<(String, CheckState)> = task
        .block
        .as_ref()
        .map(|block| {
            block
                .checks
                .iter()
                .map(|check| (check.text.clone(), check.state))
                .collect()
        })
        .unwrap_or_default();
    let set: Vec<(usize, String, CheckState)> = pairs
        .iter()
        .map(|(position, state)| (*position, checks[position - 1].0.clone(), *state))
        .collect();
    let (position, text, state) = set.first().cloned().expect("at least one check is set");
    Ok((
        ChecksResult {
            number: task.number.expect("loaded tasks have a number"),
            position,
            text,
            state,
            checks,
            set,
        },
        changed,
    ))
}
