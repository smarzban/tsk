//! The last look at what a worker or an editor changed, by what came of it and not by what was
//! asked for: whatever a change does beside its purpose shows here. The owner may do all of it.

use std::sync::Arc;

use super::view::Viewer;
use crate::device::Role;
use crate::domain::{Block, DomainState, HumanStatus, Reply, TargetEnv, Task, OWNER};
use crate::transport::RpcError;

/// Whether `viewer` may turn `before` into `after`.
pub(super) fn judge(
    before: &DomainState,
    after: &DomainState,
    viewer: &Viewer,
) -> Result<(), RpcError> {
    if viewer.role == Role::Owner {
        return Ok(());
    }
    // A clone shares every task that nothing changed.
    let old: std::collections::HashMap<_, _> =
        before.tasks().iter().map(|task| (task.id, task)).collect();
    for task in after.tasks() {
        let stored = old.get(&task.id).copied();
        if stored.is_some_and(|stored| Arc::ptr_eq(stored, task) || stored == task) {
            continue;
        }
        if viewer.role < Role::Worker {
            return Err(refused("this device changes nothing"));
        }
        let stored = stored.map(|stored| &**stored);
        if stored.and_then(|stored| stored.dispatch.as_ref()) != task.dispatch.as_ref() {
            return Err(refused("a dispatch changes only on the board's machine"));
        }
        if let Some(stored) = stored {
            if !keeps_the_owners_words(stored, task) {
                return Err(RpcError::new(
                    "owners-words",
                    "the owner's words, and what they answer, are not changed from another machine",
                ));
            }
        }
        if starts_by_itself(after, task, viewer)
            && !stored.is_some_and(|stored| starts_the_same(stored, task))
        {
            return Err(RpcError::new(
                "armed-task",
                "a ready task whose agent starts by itself is set up only by the owner",
            ));
        }
        if viewer.role == Role::Worker {
            let own = stored.filter(|stored| viewer.works_on(stored));
            if !own.is_some_and(|stored| is_work_on(stored, task)) {
                return Err(refused("a worker device does not change that"));
            }
        }
    }
    Ok(())
}

fn refused(why: &str) -> RpcError {
    RpcError::new("role-refused", why)
}

/// Whether nothing but the work on `stored` makes it `task`: its status and what goes with that,
/// ticks on its steps, and artifacts beside the ones it has.
fn is_work_on(stored: &Task, task: &Task) -> bool {
    let mut expected = stored.clone();
    expected.revision = task.revision;
    expected.merge_base_revision = task.merge_base_revision;
    expected.updated_at = task.updated_at;
    expected.history.clone_from(&task.history);
    expected.status = task.status;
    expected.block.clone_from(&task.block);
    expected.past_blocks.clone_from(&task.past_blocks);
    expected.artifacts.clone_from(&task.artifacts);
    let ticks = task.steps.iter().map(|step| step.done);
    for (step, done) in expected.steps.iter_mut().zip(ticks) {
        step.done = done;
    }
    // What is done stays done until someone else says otherwise.
    let hands_back = matches!(task.status, HumanStatus::Blocked | HumanStatus::Review)
        && stored.status != HumanStatus::Done;
    expected == *task
        && (hands_back || task.status == stored.status)
        && task.artifacts.starts_with(&stored.artifacts)
        && task.history.starts_with(&stored.history)
        && task.past_blocks.starts_with(&stored.past_blocks)
}

/// Whether the record that was open on `stored` still says to the owner what they answered, and
/// still says what they wrote on it themselves.
fn keeps_the_owners_words(stored: &Task, task: &Task) -> bool {
    let Some(known) = &stored.block else {
        return true;
    };
    let now = task.block.iter().chain(&task.past_blocks);
    let Some(now) = now.into_iter().find(|record| record.key() == known.key()) else {
        return false;
    };
    let answered = known.replies.iter().any(Reply::is_owner);
    let kept = match (answered, known.by == OWNER) {
        (true, _) => texts(known) == texts(now),
        // They may have set the status and written nothing.
        (false, true) => texts(known)
            .into_iter()
            .zip(texts(now))
            .all(|(known, now)| known.is_empty() || known == now),
        (false, false) => true,
    };
    kept && now.replies.starts_with(&known.replies)
}

/// What a record says. How its checks went is no part of that.
fn texts(record: &Block) -> [Vec<&str>; 6] {
    let checks = record.checks.iter().map(|check| check.text.as_str());
    [
        record.why.iter().map(String::as_str).collect(),
        record.needs.iter().map(String::as_str).collect(),
        record.options.iter().map(String::as_str).collect(),
        record.done.iter().map(String::as_str).collect(),
        checks.collect(),
        record.next.iter().map(String::as_str).collect(),
    ]
}

/// Whether the agent of `task` starts by itself once the tasks before it are done, on another
/// machine than the one that asks. Whoever finishes them, it would work by these words.
fn starts_by_itself(state: &DomainState, task: &Task, viewer: &Viewer) -> bool {
    let on = || state.resolve_target_env(task);
    task.status == HumanStatus::Ready
        && !(task.after.is_empty() && task.after_ids.is_empty())
        && task.agent_assignee().is_some()
        && task.dispatch.is_none()
        && !matches!(on(), TargetEnv::Remote(on) if on == viewer.machine)
}

/// Whether nothing that decides if, where and with which words an agent starts is different.
fn starts_the_same(stored: &Task, task: &Task) -> bool {
    let mut expected = stored.clone();
    expected.revision = task.revision;
    expected.merge_base_revision = task.merge_base_revision;
    expected.updated_at = task.updated_at;
    expected.history.clone_from(&task.history);
    // These decide nothing there, and putting a task away only keeps it from starting.
    expected.thread.clone_from(&task.thread);
    expected.due.clone_from(&task.due);
    expected.archived |= task.archived;
    expected == *task
}
