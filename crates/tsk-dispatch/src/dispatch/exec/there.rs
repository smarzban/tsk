//! The board's half of a launch on a joined machine.
//!
//! The answer to a launch can be lost while the agent starts. So the board numbers each request
//! and notes the number under its own claim on the task before it sends it. The machine keeps
//! what it does under that number too. A request without an answer leaves the board's note, and
//! the next launch of the task first asks what became of it ([`reconcile`]): what started is
//! recorded, never started again.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use uuid::Uuid;

use crate::domain::{AgentHost, ApprovedAction, Brief, Dispatch, EnvId};
use crate::transport::Peer;

use super::super::{
    check::{EligibleDispatch, LaunchOn},
    claim::{leftover, LaunchClaim, LaunchNote, LaunchStage, Leftover},
    launch::{leave_for_next, undo_launch, LaunchUndo, ADOPTED},
    naming::{agent_name, workspace_label},
    DispatchError, DispatchHost, HostKind, Launched, LeftBehind,
};
use super::link::{asked, json, CallFailure, Linked};
use super::local::undo_without_agent;
use super::remote::{approved_request, dispatch_of};
use super::wire::{LaunchAnswer, ACK_LAUNCH, LAUNCH};
use super::{ClaimedLaunch, EnvironmentExecutor, FoundLaunch, LaunchQuery, RemoteExecutor};

/// Set on a launch that another machine's board asked for: the number of its request and this
/// machine's id there, which both go on the record, and what the owner approved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::dispatch) struct AskedLaunch {
    pub(in crate::dispatch) operation_id: Uuid,
    pub(in crate::dispatch) env: EnvId,
    /// The commit the base has to be at, when the owner approved one.
    pub(in crate::dispatch) base_commit: Option<String>,
    /// Goes into the prompt as it is.
    pub(in crate::dispatch) brief: Brief,
    pub(in crate::dispatch) starting: Starting,
}

/// Told right before the host is to run the launcher, with the record as far as it is known. Nothing
/// is launched when it fails.
#[derive(Clone)]
pub(in crate::dispatch) struct Starting(pub(super) Arc<StartingNote>);

type StartingNote = dyn Fn(&Dispatch) -> Result<(), String> + Send + Sync;

impl Starting {
    pub(in crate::dispatch) fn note(&self, record: &Dispatch) -> Result<(), String> {
        (self.0)(record)
    }
}

impl std::fmt::Debug for Starting {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Starting")
    }
}

/// It is part of how a launch is asked for, and says nothing about what is launched.
impl PartialEq for Starting {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Starting {}

/// Tells the machine that launched an agent that its record is saved.
#[derive(Clone)]
pub(in crate::dispatch) struct LaunchAck {
    peer: Peer,
    link: u64,
    operation: Uuid,
}

impl std::fmt::Debug for LaunchAck {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("LaunchAck")
            .field(&self.operation)
            .finish()
    }
}

impl LaunchAck {
    pub(super) fn new(linked: &Linked, operation: Uuid) -> Self {
        Self {
            peer: linked.connection.peer().clone(),
            link: linked.link,
            operation,
        }
    }

    /// Hand it to the link, waiting for no answer. When it is lost the machine keeps a note
    /// that no later launch goes by: the task then holds the record the note was to replace.
    pub(in crate::dispatch) fn send(&self) {
        let _ = self
            .peer
            .notify(ACK_LAUNCH, asked(self.link, json(self.operation)));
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
    let Some(note) = interrupted else {
        return Ok(Reconciled::Launch(None));
    };
    let Some(env) = &note.record.env else {
        return match &eligible.on {
            LaunchOn::Here(_) => Ok(Reconciled::Launch(Some(Box::new(note)))),
            LaunchOn::There {
                here,
                checkouts_here,
                ..
            } => settle_here(eligible, *here, checkouts_here, claim, note, host),
        };
    };
    let title = &eligible.task.title;
    match look_up(&note, eligible.id, eligible.number, title, host)? {
        FoundLaunch::Launched(launched) => Ok(Reconciled::Launched(Box::new(Launched {
            claim: claim.clone().answering_as(&launched.claim),
            warning: Some(ADOPTED.into()),
            ..*launched
        }))),
        // The next launch there goes on in its worktree. One anywhere else would leave it behind.
        FoundLaunch::Worktree(launched) if eligible.env() != Some(env) => {
            match undo_launch(host, eligible.number, &launched.record, &launched.undo) {
                Some(left) if left.worktree || left.workspace_open => {
                    Err(left_by_interrupted(eligible.number, &left))
                }
                _ => {
                    claim.settled();
                    Ok(Reconciled::Launch(None))
                }
            }
        }
        FoundLaunch::Worktree(_) | FoundLaunch::Nothing => Ok(Reconciled::Launch(None)),
    }
}

/// Settle `note`, an interrupted launch on this machine, before its task launches on another one:
/// an agent it may have started is recorded instead, and a worktree no agent ran in is removed.
/// Refuses while either cannot be done. `here` is the terminal host this process is in, and
/// `checkouts` is where the task's project is on this machine.
fn settle_here(
    eligible: &EligibleDispatch,
    here: HostKind,
    checkouts: &[PathBuf],
    claim: &LaunchClaim,
    note: LaunchNote,
    host: &mut impl DispatchHost,
) -> Result<Reconciled, DispatchError> {
    // Without its repository git can say nothing of the worktree, which is outside it and may be
    // there still. Only the terminal host knows whether an agent could be.
    if !note.project.exists() {
        if note.stage == LaunchStage::Launching {
            if here.agent_host() != Some(note.record.host) {
                return Err(DispatchError::OtherHost(note.record.host));
            }
            let open = host.launched_session(&note).map_err(DispatchError::Host)?;
            if let Some(session) = open {
                return Err(DispatchError::Host(format!(
                    "an interrupted launch may have started its agent in {}, whose repository is \
                     gone; close {} {session} first",
                    note.record.worktree,
                    AgentHost::noun_of(&session)
                )));
            }
        }
        claim.settled();
        return Ok(Reconciled::Launch(None));
    }
    let left = note.left_elsewhere(host);
    let same_project = checkouts.contains(&note.project);
    // No record of this task could name what is in another project, so nothing would clean it up.
    if let Some(left) = left.as_ref().filter(|_| !same_project) {
        return Err(DispatchError::Host(left.clone()));
    }
    if left.is_some() && here.agent_host() != Some(note.record.host) {
        return Err(DispatchError::OtherHost(note.record.host));
    }
    let label = workspace_label(eligible.number, &eligible.task.title);
    match leftover(claim, &note, &label, host)? {
        Leftover::Agent(record) => {
            return Ok(Reconciled::Launched(Box::new(Launched {
                record,
                undo: LaunchUndo::nothing(&note.project),
                naming: note.naming.clone(),
                warning: Some(format!("on this machine, {ADOPTED}")),
                claim: claim.clone(),
            })))
        }
        Leftover::Worktree(record) => {
            host.adopt_launch(&record.session, &note.project, Path::new(&record.worktree));
            let undo = undo_without_agent(&note);
            let left = undo_launch(host, eligible.number, &record, &undo);
            if let Some(left) = left.filter(|left| left.worktree || left.workspace_open) {
                leave_for_next(claim, &undo, Some(&left), false).map_err(DispatchError::Host)?;
                return Err(left_by_interrupted(eligible.number, &left));
            }
        }
        Leftover::Nothing => {
            // A branch it got as far as making holds nothing.
            if let (LaunchStage::Creating, None, Some(tip), true) = (
                note.stage,
                &note.replaces,
                &note.record.base_commit,
                same_project,
            ) {
                let _ = host.delete_branch_at_tip(&note.project, &note.record.branch, tip);
            }
        }
    }
    claim.settled();
    Ok(Reconciled::Launch(None))
}

fn left_by_interrupted(number: u64, left: &LeftBehind) -> DispatchError {
    DispatchError::Host(format!(
        "an interrupted launch left {}, and T{number} runs on another machine now; \
         tsk clean T{number} takes that away first",
        left.what
    ))
}

/// Ask the machine `note`'s request went to what it launched for it.
pub(in crate::dispatch) fn look_up(
    note: &LaunchNote,
    task: Uuid,
    number: u64,
    title: &str,
    host: &mut impl DispatchHost,
) -> Result<FoundLaunch, DispatchError> {
    let (Some(env), Some(operation_id)) = (&note.record.env, note.record.operation_id) else {
        return Ok(FoundLaunch::Nothing);
    };
    let query = LaunchQuery {
        operation_id,
        task,
        number,
        title: title.to_string(),
    };
    let mut there = host.router().remote(env);
    let found = there.lookup_launch(&query);
    // From now on the machine takes no request under that number.
    if matches!(found, Ok(FoundLaunch::Nothing | FoundLaunch::Worktree(_))) {
        there.request_is_over(task, operation_id);
    }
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
        terminal,
        ..
    } = launch;
    let host = terminal.ok_or(DispatchError::NoHost)?;
    let brief = Brief::of(&eligible.task);
    let action = match eligible.relaunches() {
        Some(record) => ApprovedAction::Relaunch {
            dispatch: dispatch_of(record).map_err(DispatchError::OtherEnvironment)?,
            brief,
        },
        None => {
            let base = base.or(eligible.base());
            // Fetched there, so it is what the launch will find. When it cannot be told, the
            // launch says why.
            let at = executor.resolve_base(&eligible.project, base);
            ApprovedAction::Launch {
                base: base.map(str::to_string),
                base_commit: at.ok().and_then(|at| at.commit),
                brief,
            }
        }
    };
    let approved = executor.approve(Some(eligible.id), action, eligible.released.is_none())?;
    let query = LaunchQuery {
        operation_id: approved.manifest.operation_id,
        task: eligible.id,
        number: eligible.number,
        title: eligible.task.title.clone(),
    };
    claim
        .note(&request_note(executor, eligible, host, &query))
        .map_err(DispatchError::Host)?;
    let answer = executor.call::<LaunchAnswer>(LAUNCH, approved_request(&approved), timeout);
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
            executor.give_up(&approved, &failure);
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
        shares_tab: false,
        undo: None,
    }
}

/// `record` as the machine it ran on sees it: its own.
pub(super) fn local(record: &Dispatch) -> Dispatch {
    Dispatch {
        env: None,
        ..record.clone()
    }
}
