//! The board's half of a launch on a linked machine.
//!
//! The answer to a launch can be lost while the agent starts. So the board numbers each request
//! and notes the number under its own claim on the task before it sends it. The machine keeps
//! what it does under that number too. A request without an answer leaves the board's note, and
//! the next launch of the task first asks what became of it ([`reconcile`]): what started is
//! recorded, never started again.

use std::time::{Duration, SystemTime};

use uuid::Uuid;

use crate::domain::{AgentHost, Dispatch, EnvId, Task};
use crate::transport::Peer;

use super::super::{
    check::EligibleDispatch,
    claim::{LaunchClaim, LaunchNote, LaunchStage},
    launch::ADOPTED,
    naming::agent_name,
    DispatchError, DispatchHost, Launched,
};
use super::link::{json, CallFailure};
use super::wire::{LaunchAnswer, LaunchRequest, ACK_LAUNCH, LAUNCH};
use super::{ClaimedLaunch, EnvironmentExecutor, LaunchQuery, RemoteExecutor};

/// Set on a launch another machine's board asked for: the number of its request, and this
/// machine's id there. Both go on the record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::dispatch) struct AskedLaunch {
    pub(in crate::dispatch) operation_id: Uuid,
    pub(in crate::dispatch) env: EnvId,
}

/// Tells the machine that launched an agent that its record is saved.
#[derive(Clone)]
pub(in crate::dispatch) struct LaunchAck {
    peer: Peer,
    query: LaunchQuery,
}

impl std::fmt::Debug for LaunchAck {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("LaunchAck")
            .field(&self.query)
            .finish()
    }
}

impl LaunchAck {
    pub(super) fn new(peer: Peer, query: LaunchQuery) -> Self {
        Self { peer, query }
    }

    /// Hand it to the link, waiting for no answer. When it is lost the machine keeps a note
    /// that no later launch goes by: the task then holds the record the note was to replace.
    pub(in crate::dispatch) fn send(&self) {
        let _ = self.peer.notify(ACK_LAUNCH, json(&self.query));
    }
}

/// What to do about an interrupted launch of a claimed task.
pub(in crate::dispatch) enum Reconciled {
    /// It had launched the agent after all.
    Launched(Box<Launched>),
    /// Launch, picking up the note when it is of a launch on this machine.
    Launch(Option<Box<LaunchNote>>),
}

/// Settle a launch whose request went to another machine. Fails while that machine cannot say
/// what became of it, which keeps the note: a second launch could start a second agent.
pub(in crate::dispatch) fn reconcile(
    eligible: &EligibleDispatch,
    claim: &LaunchClaim,
    interrupted: Option<LaunchNote>,
    host: &mut impl DispatchHost,
) -> Result<Reconciled, DispatchError> {
    // A board's request to this machine is noted here too, under this machine's own id.
    if eligible.asked.is_some() {
        return Ok(Reconciled::Launch(interrupted.map(Box::new)));
    }
    let launched = match &interrupted {
        Some(note) if note.record.env.is_some() => look_up(
            note,
            eligible.id,
            eligible.number,
            &eligible.task.title,
            host,
        )?,
        _ => return Ok(Reconciled::Launch(interrupted.map(Box::new))),
    };
    Ok(match launched {
        Some(launched) => Reconciled::Launched(Box::new(Launched {
            claim: claim.clone().answering_as(&launched.claim),
            warning: Some(ADOPTED.into()),
            ..launched
        })),
        None => Reconciled::Launch(None),
    })
}

/// Ask the machine `note`'s request went to what it launched for it.
pub(in crate::dispatch) fn look_up(
    note: &LaunchNote,
    task: Uuid,
    number: u64,
    title: &str,
    host: &mut impl DispatchHost,
) -> Result<Option<Launched>, DispatchError> {
    let (Some(env), Some(operation_id)) = (&note.record.env, note.record.operation_id) else {
        return Ok(None);
    };
    let query = LaunchQuery {
        operation_id,
        task,
        number,
        title: title.to_string(),
    };
    let found = host.router().remote(env).lookup_launch(&query);
    found.map_err(|error| match error {
        DispatchError::AlreadyLaunching => error,
        error => error.noting("an earlier launch there was cut off and may have started the agent"),
    })
}

/// Ask `executor`'s machine to launch, noting the request first.
pub(super) fn launch_remotely(
    executor: &mut RemoteExecutor,
    launch: ClaimedLaunch<'_>,
    timeout: Duration,
) -> Result<Launched, DispatchError> {
    let ClaimedLaunch {
        eligible,
        base,
        claim,
        ..
    } = launch;
    let host = executor.ready(&eligible.project, None)?;
    let query = LaunchQuery {
        operation_id: Uuid::new_v4(),
        task: eligible.id,
        number: eligible.number,
        title: eligible.task.title.clone(),
    };
    claim
        .note(&request_note(executor, eligible, host, &query))
        .map_err(DispatchError::Host)?;
    let answer = executor.call::<LaunchAnswer>(
        LAUNCH,
        |linked| {
            json(LaunchRequest {
                query: query.clone(),
                board: linked.board.clone(),
                task: brief(eligible),
                assignee: eligible.assignee.clone(),
                project: eligible.project.clone(),
                base: base.map(str::to_string),
                again: eligible.relaunches().is_some(),
                host: linked.host,
            })
        },
        timeout,
    );
    match answer {
        Ok((answer, linked)) => {
            let launched = executor.launched(&query, answer, &linked);
            Ok(Launched {
                claim: claim.answering_as(&launched.claim),
                ..launched
            })
        }
        // The note stays, for the next launch to ask after.
        Err(CallFailure::Uncertain(reason)) => Err(DispatchError::Unreachable(format!(
            "{reason}; the agent may have started: dispatch again to find out"
        ))),
        Err(failure) => {
            claim.clear();
            Err(RemoteExecutor::dispatch_error(failure))
        }
    }
}

/// What the board knows of a launch it is about to ask for: who, and under which number.
fn request_note(
    executor: &RemoteExecutor,
    eligible: &EligibleDispatch,
    host: AgentHost,
    query: &LaunchQuery,
) -> LaunchNote {
    LaunchNote {
        stage: LaunchStage::Launching,
        project: eligible.project.clone(),
        replaces: eligible.task.dispatch.clone(),
        record: Dispatch {
            argv: Vec::new(),
            worktree: String::new(),
            branch: String::new(),
            base: None,
            base_ref: None,
            base_commit: None,
            base_remote: None,
            host,
            session: String::new(),
            at: SystemTime::now(),
            cleaned: false,
            env: Some(executor.env().clone()),
            operation_id: Some(query.operation_id),
        },
        agent: agent_name(eligible.number, &eligible.assignee),
        launcher: String::new(),
        naming: None,
        tabs_before: None,
        undo: None,
    }
}

/// The task as a launch needs it: what to do, and the dispatch it relaunches.
fn brief(eligible: &EligibleDispatch) -> Task {
    Task {
        dispatch: eligible.relaunches().map(local),
        block: None,
        past_blocks: Vec::new(),
        history: Vec::new(),
        after: Vec::new(),
        ..eligible.task.clone()
    }
}

/// `record` as the machine it ran on sees it: its own.
pub(super) fn local(record: &Dispatch) -> Dispatch {
    Dispatch {
        env: None,
        ..record.clone()
    }
}
