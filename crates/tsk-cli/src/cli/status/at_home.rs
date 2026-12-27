//! `tsk status` on a machine that works on the board of its Home. No agent is reached from here:
//! every change is a plain one, and what a completion moves on is Home's to say.

use super::{
    change_all, common, find_all, reply_and_start, run, BlockFlags, DomainState, HumanStatus,
    InvocationContext, ManyStatus, StartFlags, StartOutcome, StartReply, StatusError, StatusResult,
    Task, TaskAddress,
};
use crate::cli::home::HomeSession;
use crate::cli::serve::rpc::view::ANOTHER_MACHINE;
use crate::dispatch::{Released, ReleasedStart, LAUNCHES_ELSEWHERE};

fn load(context: &InvocationContext) -> Result<DomainState, StatusError> {
    context
        .load(&context.store(None))
        .map_err(StatusError::Store)
}

/// What Home started of the tasks that waited.
fn released(home: &HomeSession) -> Vec<Released> {
    let released = home.take_released().into_iter().map(|released| Released {
        number: released.number,
        after: released.after,
        start: match (released.started, released.needs_approval) {
            (true, _) => ReleasedStart::Started,
            (false, true) => ReleasedStart::NeedsApproval(ANOTHER_MACHINE.into()),
            (false, false) => ReleasedStart::Waits(LAUNCHES_ELSEWHERE),
        },
    });
    released.collect()
}

/// Whether a start on Home would launch the agent of `task`, which one from here does not.
fn would_launch(task: &Task, actor: &str) -> bool {
    let agent = task.agent_assignee();
    task.status != HumanStatus::Started
        && task.dispatch.is_none()
        && !task.archived
        && agent.is_some_and(|agent| agent != actor)
}

fn waits(state: &DomainState, task: &Task, flags: StartFlags) -> Result<(), StatusError> {
    let asked = !flags.force && task.status != HumanStatus::Started;
    match state.waiting_text(task).filter(|_| asked) {
        Some(waiting) => Err(StatusError::AfterNotDone(waiting)),
        None => Ok(()),
    }
}

pub(super) fn done(
    target: TaskAddress,
    context: &InvocationContext,
    home: &HomeSession,
) -> Result<(StatusResult, Vec<Released>), StatusError> {
    let nothing = BlockFlags::default();
    let result = run(target, HumanStatus::Done, nothing, None, context)?;
    Ok((result, released(home)))
}

pub(super) fn started(
    target: TaskAddress,
    flags: StartFlags,
    context: &InvocationContext,
) -> Result<StartOutcome, StatusError> {
    let state = load(context)?;
    let task = common::find_task(&state, target).filter(|task| !task.soft_deleted);
    if let Some(task) = task {
        waits(&state, task, flags)?;
    }
    let launches = task.is_some_and(|task| would_launch(task, &context.actor));
    let nothing = BlockFlags::default();
    let result = run(target, HumanStatus::Started, nothing, None, context)?;
    Ok(match launches && !flags.no_dispatch {
        true => StartOutcome::NoLaunch(result, LAUNCHES_ELSEWHERE),
        false => StartOutcome::Status(result),
    })
}

pub(super) fn many(
    targets: &[TaskAddress],
    status: HumanStatus,
    flags: StartFlags,
    context: &InvocationContext,
    home: &HomeSession,
) -> Result<ManyStatus, (StatusError, TaskAddress)> {
    let first = targets[0];
    let state = load(context).map_err(|error| (error, first))?;
    let mut no_launch = Vec::new();
    if status == HumanStatus::Started {
        for (task, target) in find_all(&state, targets)? {
            waits(&state, &task, flags).map_err(|error| (error, target))?;
            if would_launch(&task, &context.actor) && !flags.no_dispatch {
                no_launch.push((
                    task.name().expect("found tasks have a name"),
                    LAUNCHES_ELSEWHERE,
                ));
            }
        }
    }
    let store = context.store(None);
    let results = context
        .transition(&store, |state| {
            Ok(match change_all(state, targets, status) {
                Ok(all) => (Ok(all.results), all.changed),
                Err(refused) => (Err(refused), false),
            })
        })
        .map_err(|error| (StatusError::Store(error), first))??;
    Ok(ManyStatus {
        results,
        released: released(home),
        delivered: Vec::new(),
        no_launch,
    })
}

pub(super) fn started_reply(
    target: TaskAddress,
    flags: StartFlags,
    text: &str,
    context: &InvocationContext,
) -> Result<(StatusResult, StartReply), StatusError> {
    let state = load(context)?;
    if let Some(task) = common::find_task(&state, target) {
        waits(&state, task, flags)?;
    }
    let store = context.store(None);
    let changed = context.transition(&store, |state| {
        Ok(reply_and_start(state, target, text, &context.actor))
    });
    let (result, review, task) = changed.map_err(StatusError::Store)??;
    let launches = task.dispatch.is_none() && task.agent_assignee().is_some();
    Ok((
        result,
        StartReply {
            by: context.actor.clone(),
            review,
            delivered: None,
            no_launch: (launches && !flags.no_dispatch).then_some(LAUNCHES_ELSEWHERE),
            send: None,
        },
    ))
}
