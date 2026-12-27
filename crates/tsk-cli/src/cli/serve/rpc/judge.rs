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
        if stored.and_then(|stored| stored.approval.as_ref()) != task.approval.as_ref() {
            return Err(refused("only the owner approves what runs elsewhere"));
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
            // What is done stays as it is until someone else opens it again.
            let own = stored
                .filter(|stored| viewer.works_on(stored) && stored.status != HumanStatus::Done);
            if !own.is_some_and(|stored| is_work_on(stored, task)) {
                return Err(refused("a worker device does not change that"));
            }
        }
    }
    // Where a project is decides where its tasks run.
    if before.projects() != after.projects() {
        for task in after.tasks().iter().filter(|task| is_armed(task)) {
            let stored = old.get(&task.id).filter(|stored| is_armed(stored));
            let was = stored.map(|stored| before.resolve_target_env(stored));
            if was.is_some_and(|was| was != after.resolve_target_env(task)) {
                return Err(RpcError::new(
                    "armed-task",
                    "a ready task whose agent starts by itself would run on another machine",
                ));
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
    // Ticks and artifacts end an approval, whoever makes them.
    expected.execution_generation = task.execution_generation;
    expected.paused_after = task.paused_after;
    let ticks = task.steps.iter().map(|step| step.done);
    for (step, done) in expected.steps.iter_mut().zip(ticks) {
        step.done = done;
    }
    let hands_back = matches!(task.status, HumanStatus::Blocked | HumanStatus::Review);
    expected == *task
        && (hands_back || task.status == stored.status)
        && task.artifacts.starts_with(&stored.artifacts)
        && task.history.starts_with(&stored.history)
        && task.past_blocks.starts_with(&stored.past_blocks)
}

/// Whether the record that was open on `stored` still says what the owner answered, and is as they
/// left it when it is their own. Also what they left empty: whatever stands there is read as theirs.
fn keeps_the_owners_words(stored: &Task, task: &Task) -> bool {
    let Some(known) = &stored.block else {
        return true;
    };
    let now = task.block.iter().chain(&task.past_blocks);
    let Some(now) = now.into_iter().find(|record| record.key() == known.key()) else {
        return false;
    };
    let own = known.by == OWNER;
    let answered = known.replies.iter().any(Reply::is_owner);
    let unedited = texts(known) == texts(now) && known.edited_at == now.edited_at;
    now.replies.starts_with(&known.replies)
        && (unedited || !(own || answered))
        && (known.on == now.on || !own)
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
    is_armed(task) && !matches!(on(), TargetEnv::Remote(on) if on == viewer.machine)
}

/// The same, on whichever machine.
fn is_armed(task: &Task) -> bool {
    task.status == HumanStatus::Ready
        && !(task.after.is_empty() && task.after_ids.is_empty())
        && task.agent_assignee().is_some()
        && task.dispatch.is_none()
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
