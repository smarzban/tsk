//! What a board on another machine than its store leaves out. Launches, cleanups, merges and
//! replies to agents happen on the board's own machine only, whoever asks.

use crate::dispatch::{FOCUS_ELSEWHERE, LAUNCHES_ELSEWHERE};
use crate::domain::DomainState;
use crate::ui::input::BoardIntent;

use crate::app::dispatch_flow::start::{start_assigns_a_launch, start_moves};

/// Why a record closed here reaches no agent.
pub(in crate::app) const REPLIES_ELSEWHERE: &str =
    "saved · its agent is told only from the board's own machine";

/// Why `intent` does nothing on such a board, for the ones that are about an agent, a worktree
/// or a pull request alone.
pub(in crate::app) fn refusal(intent: &BoardIntent) -> Option<&'static str> {
    match intent {
        BoardIntent::DispatchAgain | BoardIntent::LaunchReviewer => Some(LAUNCHES_ELSEWHERE),
        BoardIntent::FocusAgent => Some(FOCUS_ELSEWHERE),
        // Their cards never open here.
        BoardIntent::ConfirmCleanup
        | BoardIntent::KeepCleanup
        | BoardIntent::MergeCleanup
        | BoardIntent::StartWithoutRelaunch => {
            Some("a worktree is cleaned up only from the board's own machine")
        }
        _ => None,
    }
}

/// Why none of `targets` starts: a start of these would launch an agent. Started plainly, a task
/// would stand there with nobody on it.
pub(in crate::app) fn start_refusal(
    domain: &DomainState,
    targets: &[uuid::Uuid],
    any_status: bool,
) -> Option<String> {
    let launching: Vec<String> = targets
        .iter()
        .filter_map(|id| domain.get(*id))
        .filter(|task| start_moves(task, any_status) && start_assigns_a_launch(task))
        .filter_map(|task| task.board_identifier())
        .collect();
    (!launching.is_empty())
        .then(|| format!("{} not started: {LAUNCHES_ELSEWHERE}", launching.join(", ")))
}

/// What the status row says once a save closed one of the records in `candidates`
/// ([`closing_candidates`]): its agent waits for word of it.
///
/// [`closing_candidates`]: super::replies::closing_candidates
pub(in crate::app) fn undelivered(
    domain: &DomainState,
    candidates: &[(uuid::Uuid, usize)],
) -> Option<String> {
    let closed = |(id, before): &(uuid::Uuid, usize)| {
        domain
            .get(*id)
            .is_some_and(|task| task.past_blocks.len() > *before)
    };
    candidates
        .iter()
        .any(closed)
        .then(|| REPLIES_ELSEWHERE.to_string())
}
