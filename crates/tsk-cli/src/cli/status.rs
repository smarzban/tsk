//! Headless human-status changes.

use std::path::PathBuf;
use std::sync::Arc;

use crate::cli::common::{self, MultiTaskLookupError};
use crate::cli::context::InvocationContext;
use crate::cli::parser::{BlockFlags, TaskAddress};
use crate::dispatch::{self, DispatchError, DispatchHost, DispatchResult, HostKind, StartRoute};
use crate::domain::{
    ArtifactError, BlockDraft, BlockField, BlockKind, BlockOn, BlockPatch, DomainError,
    DomainState, HandBack, HumanStatus, ReviewDraft, ReviewPatch, Task, OWNER,
};
use crate::store::TaskStore;
use uuid::Uuid;

mod at_home;

/// A successful status change, including an idempotent repeat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusResult {
    pub number: u64,
    pub title: String,
    pub status: HumanStatus,
    /// The status before this change (the same when it was already set).
    pub previous: HumanStatus,
}

/// A status failure after parsing and before presenting output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusError {
    UnknownTask,
    SoftDeletedTask,
    /// A block text is longer than the cap.
    TextTooLong(BlockField),
    /// `--on` names the task itself or a task that is not on the board.
    InvalidBlocker,
    /// An `--artifact` target is refused.
    Artifact(ArtifactError),
    /// Starting a dispatched task whose agent is gone, without `--again` or `--no-dispatch`.
    AgentGone(String),
    /// Starting an assigned task dispatched it, and the dispatch refused.
    Dispatch(DispatchError),
    /// Starting a task that still waits on prerequisites, without `--force`: `T3 runs after
    /// T2 (started)`.
    AfterNotDone(String),
    /// A start of several tasks, or a start with `--reply`, would launch this assignee's
    /// agent: that start goes on its own, or with `--no-dispatch`.
    WouldDispatch(String),
    /// `--reply` on a task with no open block or review.
    NotBlocked,
    /// `--reply` with empty text.
    EmptyReply,
    Store(String),
}

impl StatusError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownTask => "unknown-task",
            Self::SoftDeletedTask => "soft-deleted-task",
            Self::TextTooLong(_) => "text-too-long",
            Self::InvalidBlocker => "invalid-blocker",
            Self::Artifact(error) => error.code(),
            Self::AgentGone(_) => "agent-gone",
            Self::Dispatch(error) => error.code(),
            Self::AfterNotDone(_) => "after-not-done",
            Self::WouldDispatch(_) => "would-dispatch",
            Self::NotBlocked => "not-blocked",
            Self::EmptyReply => "empty-reply",
            Self::Store(_) => "store-error",
        }
    }
}

/// Set one task's human status. Repeating the same status is idempotent.
///
/// With `blocked`, the block flags open a block, or edit the task's open block in place.
/// With `review`, the review flags open a review round, or edit the open round in place.
/// Soft-deleted and unknown tasks refuse the same way as archive.
pub fn run(
    target: TaskAddress,
    status: HumanStatus,
    block: BlockFlags,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<StatusResult, StatusError> {
    run_as_seen(target, status, block, state_dir, context).map(|(result, _)| result)
}

/// [`run`] by `actor`.
fn run_as(
    target: TaskAddress,
    status: HumanStatus,
    block: BlockFlags,
    state_dir: Option<PathBuf>,
    actor: &str,
) -> Result<StatusResult, StatusError> {
    let context = InvocationContext::of(actor);
    run_as_seen(target, status, block, state_dir, &context).map(|(result, _)| result)
}

/// The task as one status transition found it and as it left it, read under that
/// transition's lock so a caller never loads the store again to see either.
struct Seen {
    before: Arc<Task>,
    after: Arc<Task>,
}

/// [`run_as`], also returning what the transition [`Seen`] of the task.
fn run_as_seen(
    target: TaskAddress,
    status: HumanStatus,
    block: BlockFlags,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<(StatusResult, Option<Seen>), StatusError> {
    let state_dir = context.state_dir(state_dir);
    // `--on` by the name rule: a block or review handed to an agent names its profile. A
    // malformed config never blocks the status change: the name is then kept as plain text.
    let on = BlockKind::for_status(status).and_then(|kind| {
        let value = block.on.as_deref()?;
        let profiles = context.profiles(&state_dir).unwrap_or_default();
        Some(profiles.resolve_on(value, kind))
    });
    let store = TaskStore::new(state_dir);
    context
        .transition(&store, |state: &mut DomainState| {
            let before = common::find_task_arc(state, target);
            let found = before.as_deref().map(|task| Found {
                id: task.id,
                number: task.number,
                title: task.title.clone(),
                current: task.status,
                soft_deleted: task.soft_deleted,
                open: task.block.as_ref().map(|block| block.kind),
            });
            let (result, changed) = apply(state, found, status, &block, on.clone(), context);
            let seen = before.and_then(|before| {
                let after = common::task_arc(state, before.id)?;
                Some(Seen { after, before })
            });
            Ok((result.map(|result| (result, seen)), changed))
        })
        .map_err(StatusError::Store)?
}

/// `tsk status <task> done` through the real host: a done that releases waiting tasks starts
/// them, launching an assigned one's agent.
pub fn run_done(
    target: TaskAddress,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<(StatusResult, Vec<dispatch::Released>), StatusError> {
    if let Some(home) = context.home() {
        return at_home::done(target, context, home);
    }
    let state_dir = context.state_dir(state_dir);
    let (state_dir, mut host) = crate::cli::dispatch::system_host(Some(state_dir), context);
    let outcome = run_done_with_host(
        target,
        Some(state_dir),
        context.host_kind(),
        &context.actor,
        &mut host,
    )?;
    name_released(&outcome.1);
    Ok(outcome)
}

/// Name each agent a done launched, best effort like naming itself: the dispatch succeeded.
pub fn name_released(released: &[dispatch::Released]) {
    for released in released {
        if let dispatch::ReleasedStart::Dispatched(result)
        | dispatch::ReleasedStart::Unrecorded(result, _) = &released.start
        {
            if let Some(naming) = &result.naming {
                let _ = dispatch::spawn_agent_naming_process(naming);
            }
        }
    }
}

/// Set a task done by `actor`. When that releases tasks waiting on it (`ready`, every
/// prerequisite now done), each starts through the start route. What it released is decided
/// inside the same locked transition as the done, so a prerequisite another process completed
/// concurrently is never missed: a plain start lands in that save, and an assigned task never
/// dispatched launches right after it. A failed launch leaves its task ready and never refuses
/// the done.
pub fn run_done_with_host(
    target: TaskAddress,
    state_dir: Option<PathBuf>,
    host_kind: HostKind,
    actor: &str,
    host: &mut impl DispatchHost,
) -> Result<(StatusResult, Vec<dispatch::Released>), StatusError> {
    let state_dir = common::state_dir_or_default(state_dir);
    let store = TaskStore::new(&state_dir);
    let (result, released, launches, token) = store
        .locked_transition_if_changed(|state: &mut DomainState| {
            let found = common::find_task(state, target).map(|task| Found {
                id: task.id,
                number: task.number,
                title: task.title.clone(),
                current: task.status,
                soft_deleted: task.soft_deleted,
                open: task.block.as_ref().map(|block| block.kind),
            });
            let _ = state.take_completed();
            let (result, changed) = apply(
                state,
                found,
                HumanStatus::Done,
                &BlockFlags::default(),
                None,
                &InvocationContext::of(actor),
            );
            let released = if changed {
                dispatch::plan_released(state, actor, host_kind, None)
            } else {
                dispatch::PlannedRelease::default()
            };
            let launches = dispatch::take_launches(state);
            let token = state.restore_token().map(str::to_owned);
            Ok(((result, released, launches, token), changed))
        })
        .map_err(StatusError::Store)?;
    let result = result?;
    let mut released = released.ask_host(host_kind, host);
    if !launches.is_empty() {
        released.extend(launch_released_after_done(
            &store,
            host_kind,
            host,
            launches,
            token.as_deref(),
        )?);
        released.sort_by_key(|released| released.number);
    }
    Ok((result, released))
}

/// Launch what a durable done released, outside the lock, recording each as it lands. `token` is
/// the restore token the done's transition loaded with: a restore since then replaced the
/// store, so what the done released may not be there and nothing launches.
fn launch_released_after_done(
    store: &TaskStore,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
    launches: Vec<dispatch::ReleasedLaunch>,
    token: Option<&str>,
) -> Result<Vec<dispatch::Released>, StatusError> {
    let mut state = store
        .load()
        .map_err(|error| StatusError::Store(error.to_string()))?;
    if state.restore_token() != token {
        return Err(StatusError::Store(format!(
            "{}; nothing launched: check the task, then run it again",
            crate::store::StoreError::Restored
        )));
    }
    Ok(dispatch::launch_released_with_host(
        store, &mut state, launches, host_kind, host,
    ))
}

/// What `tsk status <task> started` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartOutcome {
    /// A plain status change (or the task was already started).
    Status(StatusResult),
    /// An assigned task started without a launch because dispatch cannot work here (outside
    /// Herdr, or a desk task); the reason is printed, not refused.
    NoLaunch(StatusResult, &'static str),
    /// The start dispatched (or, with `--again`, relaunched) the task's agent, which set it
    /// started.
    Dispatched(StatusResult, Box<DispatchResult>),
    /// A plain start that sent a block back or unblocked it, and tried to deliver the record's
    /// replies to the running agent: the status-row line saying how it went.
    Delivered(StatusResult, String),
}

/// How `started` may launch: `--again` relaunches a gone agent, `--no-dispatch` never launches,
/// `--force` starts a task whose prerequisites are not all done.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StartFlags {
    pub again: bool,
    pub no_dispatch: bool,
    pub force: bool,
}

/// `tsk status <task> started` through the real host: launches where a start launches.
pub fn run_started(
    target: TaskAddress,
    flags: StartFlags,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<StartOutcome, StatusError> {
    if context.home().is_some() {
        return at_home::started(target, flags, context);
    }
    let state_dir = context.state_dir(state_dir);
    let (state_dir, mut host) = crate::cli::dispatch::system_host(Some(state_dir), context);
    let outcome = run_started_with_host(
        target,
        flags,
        Some(state_dir),
        context.host_kind(),
        &context.actor,
        &mut host,
    )?;
    if let StartOutcome::Dispatched(_, result) = &outcome {
        if let Some(naming) = &result.naming {
            // Best effort, like naming itself: the dispatch already succeeded.
            let _ = dispatch::spawn_agent_naming_process(naming);
        }
    }
    Ok(outcome)
}

/// Start a task the way the board's `ctrl+s` does, by `actor`:
///
/// - unassigned, already started, done, archived, `--no-dispatch`, or the caller is the
///   assigned agent itself: a plain status change;
/// - assigned and never dispatched: dispatch it, which sets started; outside Herdr or on the
///   desk it cannot launch, so it starts plainly and says why ([`StartOutcome::NoLaunch`]);
/// - dispatched and the agent still running (or Herdr cannot say): a plain status change;
/// - dispatched and the agent gone: refuse with `agent-gone`, unless `--again` relaunches.
pub fn run_started_with_host(
    target: TaskAddress,
    flags: StartFlags,
    state_dir: Option<PathBuf>,
    host_kind: HostKind,
    actor: &str,
    host: &mut impl DispatchHost,
) -> Result<StartOutcome, StatusError> {
    let plain = |state_dir| {
        run_as(
            target,
            HumanStatus::Started,
            BlockFlags::default(),
            state_dir,
            actor,
        )
        .map(StartOutcome::Status)
    };
    if flags.force && flags.no_dispatch {
        return plain(state_dir);
    }
    // One read serves both the prerequisite check and the dispatch route.
    let store = common::open_store(state_dir.clone());
    let state = store
        .load()
        .map_err(|error| StatusError::Store(error.to_string()))?;
    if !flags.force {
        if let Some(task) = common::find_task(&state, target)
            .filter(|task| !task.soft_deleted && task.status != HumanStatus::Started)
        {
            if let Some(waiting) = state.waiting_text(task) {
                return Err(StatusError::AfterNotDone(waiting));
            }
        }
    }
    if flags.no_dispatch {
        return plain(state_dir);
    }
    let Some(task) = common::find_task(&state, target) else {
        return plain(state_dir);
    };
    let settled = task.status == HumanStatus::Started && !flags.again;
    if settled
        || task.soft_deleted
        || task.archived
        || task.status == HumanStatus::Done
        || task.number.is_none()
    {
        return plain(state_dir);
    }
    let previous = task.status;
    let closing = Closing::before(task, actor);
    let again = match dispatch::start_route(&state, task, actor, host_kind, host) {
        StartRoute::Plain => {
            let (result, seen) = run_as_seen(
                target,
                HumanStatus::Started,
                BlockFlags::default(),
                state_dir,
                &InvocationContext::of(actor),
            )?;
            let line = closing
                .zip(seen)
                .and_then(|(closing, seen)| closing.deliver(&seen.after, host_kind, host));
            return Ok(match line {
                Some(line) => StartOutcome::Delivered(result, line),
                None => StartOutcome::Status(result),
            });
        }
        StartRoute::NoLaunch { reason } => {
            return plain(state_dir).map(|outcome| match outcome {
                StartOutcome::Status(result) => StartOutcome::NoLaunch(result, reason),
                other => other,
            })
        }
        StartRoute::Dispatch => false,
        StartRoute::AgentGone { .. } if flags.again => true,
        StartRoute::AgentGone { assignee } => return Err(StatusError::AgentGone(assignee)),
    };
    let result = crate::cli::dispatch::run_with_host(target, again, state_dir, host_kind, host)
        .map_err(|error| match error {
            DispatchError::Store(detail) => StatusError::Store(detail),
            other => StatusError::Dispatch(other),
        })?;
    let status = StatusResult {
        number: result.number,
        title: result.title.clone(),
        status: result.status,
        previous,
    };
    Ok(StartOutcome::Dispatched(status, Box::new(result)))
}

/// `tsk status <task> ready` through the real host: a block left for ready sends its replies
/// to the running agent, as the board's `ctrl+b` does. Returns the status-row line when a
/// delivery was tried.
pub fn run_ready(
    target: TaskAddress,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<(StatusResult, Option<String>), StatusError> {
    if context.home().is_some() {
        return run(
            target,
            HumanStatus::Ready,
            BlockFlags::default(),
            None,
            context,
        )
        .map(|result| (result, None));
    }
    let state_dir = context.state_dir(state_dir);
    let (state_dir, mut host) = crate::cli::dispatch::system_host(Some(state_dir), context);
    run_ready_with_host(
        target,
        Some(state_dir),
        context.host_kind(),
        &context.actor,
        &mut host,
    )
}

pub fn run_ready_with_host(
    target: TaskAddress,
    state_dir: Option<PathBuf>,
    host_kind: HostKind,
    actor: &str,
    host: &mut impl DispatchHost,
) -> Result<(StatusResult, Option<String>), StatusError> {
    let (result, seen) = run_as_seen(
        target,
        HumanStatus::Ready,
        BlockFlags::default(),
        state_dir,
        &InvocationContext::of(actor),
    )?;
    let line = seen.and_then(|seen| {
        Closing::before(&seen.before, actor)?.deliver(&seen.after, host_kind, host)
    });
    Ok((result, line))
}

/// A task about to leave its open record by your hand, with a dispatched agent to tell.
struct Closing {
    /// How many records the task had closed before this change.
    closed_before: usize,
}

impl Closing {
    fn before(task: &Task, actor: &str) -> Option<Self> {
        (actor == OWNER && task.block.is_some() && task.dispatch.is_some()).then_some(Self {
            closed_before: task.past_blocks.len(),
        })
    }

    /// After the change is durable: when it closed the record, send the agent what that
    /// record owes it ([`dispatch::closing_message`]) and return the status-row line. A block
    /// left for ready sends only when it holds replies.
    fn deliver(
        self,
        task: &Task,
        host_kind: HostKind,
        host: &mut impl DispatchHost,
    ) -> Option<String> {
        self.deliver_outcome(task, host_kind, host)
            .map(|(_, _, line)| line)
    }

    /// [`Self::deliver`], also returning the agent and how the delivery went.
    fn deliver_outcome(
        self,
        task: &Task,
        host_kind: HostKind,
        host: &mut impl DispatchHost,
    ) -> Option<(String, dispatch::Delivery, String)> {
        let closed_now = task.past_blocks.len() == self.closed_before + 1
            && task.past_blocks.last()?.closed_by.as_deref() == Some(OWNER);
        let message = closed_now
            .then(|| dispatch::closing_message(task))
            .flatten()?;
        if task.status == HumanStatus::Ready && message.entries == 0 {
            return None;
        }
        let assignee = task.agent_assignee()?;
        let (_, check) = dispatch::ask_after_agent(task, host_kind, host);
        let delivery =
            dispatch::deliver_reply(task, &check, message.label, message.text.as_deref(), host)?;
        let status = if task.status == HumanStatus::Ready {
            "ready"
        } else {
            "started"
        };
        let line = dispatch::delivery_message(status, assignee, &message.noun, &delivery);
        Some((assignee.to_string(), delivery, line))
    }
}

/// What `tsk status T12 T205 <status>` did: each task's change in the order given, what a
/// done released, and how delivering each closed record's replies went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManyStatus {
    pub results: Vec<StatusResult>,
    pub released: Vec<dispatch::Released>,
    /// The status-row line of each delivery tried, by task number.
    pub delivered: Vec<(u64, String)>,
    /// Why an assigned start launched nothing, by task number.
    pub no_launch: Vec<(u64, &'static str)>,
}

/// `tsk status T12 T205 <status>` through the real host.
pub fn run_many(
    targets: &[TaskAddress],
    status: HumanStatus,
    flags: StartFlags,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<ManyStatus, (StatusError, TaskAddress)> {
    if let Some(home) = context.home() {
        return at_home::many(targets, status, flags, context, home);
    }
    let state_dir = context.state_dir(state_dir);
    let (state_dir, mut host) = crate::cli::dispatch::system_host(Some(state_dir), context);
    let outcome = run_many_with_host(
        targets,
        status,
        flags,
        Some(state_dir),
        context.host_kind(),
        &context.actor,
        &mut host,
    )?;
    name_released(&outcome.released);
    Ok(outcome)
}

/// Set several tasks to one status as one set: every task is checked first, then they change
/// in one save with one undo entry, as a marked set does on the board.
///
/// - `started` checks each task's prerequisites (unless `--force`) and its start route
///   (unless `--no-dispatch`): a task whose start would launch its agent refuses the whole set
///   with `would-dispatch`, a gone agent with `agent-gone`. Nothing launches.
/// - `done` releases what waited on the set, in the same save, like a single done.
/// - Leaving a block or review for `started` or `ready` sends its replies to a running agent
///   after the save, as a single change does.
pub fn run_many_with_host(
    targets: &[TaskAddress],
    status: HumanStatus,
    flags: StartFlags,
    state_dir: Option<PathBuf>,
    host_kind: HostKind,
    actor: &str,
    host: &mut impl DispatchHost,
) -> Result<ManyStatus, (StatusError, TaskAddress)> {
    let first = targets[0];
    let state_dir = common::state_dir_or_default(state_dir);
    let store = TaskStore::new(&state_dir);
    let state = store
        .load()
        .map_err(|error| (StatusError::Store(error.to_string()), first))?;
    let tasks = find_all(&state, targets)?;
    let mut closings: Vec<(Uuid, Closing)> = Vec::new();
    let mut no_launch = Vec::new();
    if status == HumanStatus::Started {
        for (task, target) in &tasks {
            if !flags.force && !task.soft_deleted && task.status != HumanStatus::Started {
                if let Some(waiting) = state.waiting_text(task) {
                    return Err((StatusError::AfterNotDone(waiting), *target));
                }
            }
        }
        if !flags.no_dispatch {
            for (task, target) in &tasks {
                if task.status == HumanStatus::Started
                    || task.archived
                    || task.status == HumanStatus::Done
                {
                    continue;
                }
                match dispatch::start_route(&state, task, actor, host_kind, host) {
                    StartRoute::Plain => {
                        if let Some(closing) = Closing::before(task, actor) {
                            closings.push((task.id, closing));
                        }
                    }
                    StartRoute::NoLaunch { reason } => {
                        no_launch.push((task.number.unwrap_or_default(), reason));
                    }
                    StartRoute::Dispatch => {
                        let assignee = task.agent_assignee().unwrap_or_default().to_string();
                        return Err((StatusError::WouldDispatch(assignee), *target));
                    }
                    StartRoute::AgentGone { assignee } => {
                        return Err((StatusError::AgentGone(assignee), *target));
                    }
                }
            }
        }
    } else if status == HumanStatus::Ready {
        for (task, _) in &tasks {
            if let Some(closing) = Closing::before(task, actor) {
                closings.push((task.id, closing));
            }
        }
    }
    drop(tasks);
    drop(state);
    let (results, released, launches, token, after) = store
        .locked_transition_if_changed(|state: &mut DomainState| {
            let (results, ids, changed) = match change_all(state, targets, status) {
                Ok(done) => done,
                Err(refused) => return Ok((Err(refused), false)),
            };
            let released = if changed && status == HumanStatus::Done {
                dispatch::plan_released(state, actor, host_kind, None)
            } else {
                dispatch::PlannedRelease::default()
            };
            let launches = dispatch::take_launches(state);
            let token = state.restore_token().map(str::to_owned);
            let after: Vec<Arc<Task>> = ids
                .iter()
                .filter_map(|id| common::task_arc(state, *id))
                .collect();
            Ok((Ok((results, released, launches, token, after)), changed))
        })
        .map_err(|error| (StatusError::Store(error), first))??;
    let mut released = released.ask_host(host_kind, host);
    if !launches.is_empty() {
        released.extend(
            launch_released_after_done(&store, host_kind, host, launches, token.as_deref())
                .map_err(|error| (error, first))?,
        );
        released.sort_by_key(|released| released.number);
    }
    let mut delivered = Vec::new();
    for (id, closing) in closings {
        let Some(task) = after.iter().find(|task| task.id == id) else {
            continue;
        };
        if let Some(line) = closing.deliver(task, host_kind, host) {
            delivered.push((task.number.unwrap_or_default(), line));
        }
    }
    Ok(ManyStatus {
        results,
        released,
        delivered,
        no_launch,
    })
}

/// Set every task of `targets` to `status`: what each was, their ids, and whether that is any
/// different.
#[allow(clippy::type_complexity)]
fn change_all(
    state: &mut DomainState,
    targets: &[TaskAddress],
    status: HumanStatus,
) -> Result<(Vec<StatusResult>, Vec<Uuid>, bool), (StatusError, TaskAddress)> {
    let found = find_all(state, targets)?;
    let results: Vec<StatusResult> = found
        .iter()
        .map(|(task, _)| StatusResult {
            number: task.number.expect("found tasks have a number"),
            title: task.title.clone(),
            status,
            previous: task.status,
        })
        .collect();
    let ids: Vec<Uuid> = found.iter().map(|(task, _)| task.id).collect();
    drop(found);
    let _ = state.take_completed();
    let applied = match status {
        HumanStatus::Done => {
            let changing = ids.iter().any(|id| {
                state
                    .get(*id)
                    .is_some_and(|task| task.status != HumanStatus::Done)
            });
            state.complete_batch(&ids).map(|()| changing)
        }
        HumanStatus::Started => state.start_batch(&ids),
        other => state.change_status(&ids, other, true),
    };
    match applied {
        Ok(changed) => Ok((results, ids, changed)),
        Err(error) => Err((StatusError::Store(error.to_string()), targets[0])),
    }
}

/// A task a multi-task verb found, with the address that named it.
type Named = (Arc<Task>, TaskAddress);

/// Every task `targets` names, once each in the order given, with the address that named it.
/// An unknown or deleted task refuses the whole set.
fn find_all(
    state: &DomainState,
    targets: &[TaskAddress],
) -> Result<Vec<Named>, (StatusError, TaskAddress)> {
    match common::find_tasks_unique(state, targets) {
        Ok(tasks) => Ok(tasks
            .into_iter()
            .map(|(task, target)| {
                let id = task.id;
                (
                    common::task_arc(state, id).expect("found task exists"),
                    target,
                )
            })
            .collect()),
        Err(MultiTaskLookupError::Unknown(target)) => Err((StatusError::UnknownTask, target)),
        Err(MultiTaskLookupError::SoftDeleted(target)) => {
            Err((StatusError::SoftDeletedTask, target))
        }
    }
}

/// The reply a `tsk status <task> started --reply` stored, and with `--send` how it went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartReply {
    pub by: String,
    /// Whether the record answered was a review round.
    pub review: bool,
    /// The status-row line when the start delivered the record's replies.
    pub delivered: Option<String>,
    /// Why the start launched nothing, for an assigned task outside Herdr or Rex.
    pub no_launch: Option<&'static str>,
    /// With `--send`: how the reply reached the agent.
    pub send: Option<crate::cli::reply::SendOutcome>,
}

/// `tsk status <task> started --reply "…" [--send]` through the real host.
pub fn run_started_reply(
    target: TaskAddress,
    flags: StartFlags,
    text: &str,
    send: bool,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<(StatusResult, StartReply), StatusError> {
    if context.home().is_some() {
        return at_home::started_reply(target, flags, text, context);
    }
    let state_dir = context.state_dir(state_dir);
    let (state_dir, mut host) = crate::cli::dispatch::system_host(Some(state_dir), context);
    run_started_reply_with_host(
        target,
        flags,
        text,
        send,
        Some(state_dir),
        context.host_kind(),
        &context.actor,
        &mut host,
    )
}

/// Answer the open block or review and start the task in one save, then deliver the closed
/// record's replies, this one included, the way an unblock or send-back does. A start that
/// would launch the agent refuses with `would-dispatch`; `--send` reports the delivery and
/// never sends the reply a second time.
#[allow(clippy::too_many_arguments)]
pub fn run_started_reply_with_host(
    target: TaskAddress,
    flags: StartFlags,
    text: &str,
    send: bool,
    state_dir: Option<PathBuf>,
    host_kind: HostKind,
    actor: &str,
    host: &mut impl DispatchHost,
) -> Result<(StatusResult, StartReply), StatusError> {
    let store = common::open_store(state_dir);
    let state = store
        .load()
        .map_err(|error| StatusError::Store(error.to_string()))?;
    let task = common::find_task(&state, target)
        .filter(|task| task.number.is_some())
        .ok_or(StatusError::UnknownTask)?;
    if task.soft_deleted {
        return Err(StatusError::SoftDeletedTask);
    }
    if task.block.is_none() {
        return Err(StatusError::NotBlocked);
    }
    if !flags.force {
        if let Some(waiting) = state.waiting_text(task) {
            return Err(StatusError::AfterNotDone(waiting));
        }
    }
    let mut closing = None;
    let mut no_launch = None;
    let mut skipped = None;
    if flags.no_dispatch {
        skipped = Some("--no-dispatch sends nothing");
    } else if task.archived {
        skipped = Some("the task is archived");
    } else {
        match dispatch::start_route(&state, task, actor, host_kind, host) {
            StartRoute::Plain => closing = Closing::before(task, actor),
            StartRoute::NoLaunch { reason } => no_launch = Some(reason),
            StartRoute::Dispatch => {
                let assignee = task.agent_assignee().unwrap_or_default().to_string();
                return Err(StatusError::WouldDispatch(assignee));
            }
            StartRoute::AgentGone { assignee } => return Err(StatusError::AgentGone(assignee)),
        }
    }
    let skip_reason = if task.agent_assignee().is_none() {
        "the task has no agent assignee"
    } else if actor != OWNER {
        "only your replies are sent"
    } else if task.dispatch.is_none() {
        "never dispatched; a start dispatches it"
    } else {
        skipped.unwrap_or("no running agent")
    };
    drop(state);
    let (result, review, after) = store
        .locked_transition_if_changed(|state: &mut DomainState| {
            Ok(reply_and_start(state, target, text, actor))
        })
        .map_err(StatusError::Store)??;
    let outcome = closing.and_then(|closing| closing.deliver_outcome(&after, host_kind, host));
    let send = send.then(|| match &outcome {
        Some((assignee, dispatch::Delivery::Sent, _)) => crate::cli::reply::SendOutcome::Sent {
            assignee: assignee.clone(),
        },
        Some((assignee, delivery, _)) => crate::cli::reply::SendOutcome::NotDelivered {
            assignee: assignee.clone(),
            delivery: delivery.clone(),
        },
        None => crate::cli::reply::SendOutcome::Skipped(skip_reason.to_string()),
    });
    Ok((
        result,
        StartReply {
            by: actor.to_string(),
            review,
            delivered: outcome.map(|(_, _, line)| line),
            no_launch,
            send,
        },
    ))
}

type Replied = (StatusResult, bool, Arc<Task>);

/// Answer the open record of a task and start it: what it was, whether that was a review, and
/// the task as it is then. With it, whether anything is different.
fn reply_and_start(
    state: &mut DomainState,
    target: TaskAddress,
    text: &str,
    actor: &str,
) -> (Result<Replied, StatusError>, bool) {
    let Some(task) = common::find_task(state, target) else {
        return (Err(StatusError::UnknownTask), false);
    };
    if task.soft_deleted {
        return (Err(StatusError::SoftDeletedTask), false);
    }
    let Some(block) = task.block.as_ref() else {
        return (Err(StatusError::NotBlocked), false);
    };
    let (id, review) = (task.id, block.is_review());
    let result = StatusResult {
        number: task.number.expect("found tasks have a number"),
        title: task.title.clone(),
        status: HumanStatus::Started,
        previous: task.status,
    };
    let applied = state.as_one_change(id, |state| {
        state.reply(id, text, actor)?;
        state.set_status_by(id, HumanStatus::Started, actor)
    });
    let refused = match applied {
        Ok(()) => {
            let after = common::task_arc(state, id).expect("the started task exists");
            return (Ok((result, review, after)), true);
        }
        Err(DomainError::NotBlocked(_)) => StatusError::NotBlocked,
        Err(DomainError::EmptyReply) => StatusError::EmptyReply,
        Err(DomainError::TextTooLong(_)) => StatusError::TextTooLong(BlockField::Reply),
        Err(DomainError::UnknownId(_)) => StatusError::UnknownTask,
        Err(other) => StatusError::Store(other.to_string()),
    };
    (Err(refused), false)
}

struct Found {
    id: Uuid,
    number: Option<u64>,
    title: String,
    current: HumanStatus,
    soft_deleted: bool,
    open: Option<BlockKind>,
}

fn apply(
    state: &mut DomainState,
    found: Option<Found>,
    status: HumanStatus,
    flags: &BlockFlags,
    on: Option<BlockOn>,
    context: &InvocationContext,
) -> (Result<StatusResult, StatusError>, bool) {
    let actor = context.actor.as_str();
    let Some(found) = found else {
        return (Err(StatusError::UnknownTask), false);
    };
    let Some(number) = found.number else {
        return (Err(StatusError::UnknownTask), false);
    };
    if found.soft_deleted {
        return (Err(StatusError::SoftDeletedTask), false);
    }
    // Every target is checked before any change, so a refused one persists nothing.
    let artifacts = match flags
        .artifacts
        .iter()
        .map(|target| context.artifact(target, None))
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(artifacts) => artifacts,
        Err(error) => return (Err(StatusError::Artifact(error)), false),
    };
    // A change that waited on another machine never takes back what a person did meanwhile:
    // what it says is kept, and the task stays where it is now.
    let seen = context.seen.as_ref().and_then(|seen| seen.status);
    let overtaken = seen.is_some_and(|seen| seen != found.current);
    let result = StatusResult {
        number,
        title: found.title,
        status: if overtaken { found.current } else { status },
        previous: found.current,
    };
    let outcome = if status == HumanStatus::Blocked && !flags.is_empty() {
        let draft = match block_draft(state, flags, on, number) {
            Ok(draft) => BlockDraft { artifacts, ..draft },
            Err(error) => return (Err(error), false),
        };
        if overtaken {
            state
                .record_overtaken(found.id, HandBack::Blocked(draft), actor)
                .map(|()| true)
        } else if found.open == Some(BlockKind::Blocked) {
            state.edit_block(found.id, patch_from(flags, draft))
        } else {
            state.block(found.id, draft, actor).map(|()| true)
        }
    } else if status == HumanStatus::Review && !flags.is_empty() {
        let draft = match ReviewDraft::from_input(
            flags.done.as_deref(),
            &flags.checks,
            flags.next.as_deref(),
            on.unwrap_or_default(),
        ) {
            Ok(draft) => ReviewDraft { artifacts, ..draft },
            Err(field) => return (Err(StatusError::TextTooLong(field)), false),
        };
        if overtaken {
            state
                .record_overtaken(found.id, HandBack::Review(draft), actor)
                .map(|()| true)
        } else if found.open == Some(BlockKind::Review) {
            state.edit_review(found.id, review_patch_from(flags, draft))
        } else {
            state.review(found.id, draft, actor).map(|()| true)
        }
    } else if found.current == status {
        Ok(false)
    } else if overtaken {
        let handed_back = match status {
            HumanStatus::Review => HandBack::Review(ReviewDraft::default()),
            _ => HandBack::Blocked(BlockDraft::default()),
        };
        state
            .record_overtaken(found.id, handed_back, actor)
            .map(|()| true)
    } else {
        state.set_status_by(found.id, status, actor).map(|()| true)
    };
    match outcome {
        Ok(changed) => (Ok(result), changed),
        Err(DomainError::UnknownId(_)) => (Err(StatusError::UnknownTask), false),
        Err(other) => (Err(StatusError::Store(other.to_string())), false),
    }
}

/// Validate the flags into a draft. A task `--on` names must be another task on the board.
fn block_draft(
    state: &DomainState,
    flags: &BlockFlags,
    on: Option<BlockOn>,
    own_number: u64,
) -> Result<BlockDraft, StatusError> {
    let on = on.unwrap_or_default();
    if let BlockOn::Task(number) = on {
        let exists = state
            .tasks()
            .iter()
            .any(|task| task.number == Some(number) && !task.soft_deleted && !task.is_notice());
        if number == own_number || !exists {
            return Err(StatusError::InvalidBlocker);
        }
    }
    BlockDraft::from_input(
        flags.why.as_deref(),
        flags.needs.as_deref(),
        &flags.options,
        on,
    )
    .map_err(StatusError::TextTooLong)
}

/// Re-blocking replaces only the fields that were given.
fn patch_from(flags: &BlockFlags, draft: BlockDraft) -> BlockPatch {
    BlockPatch {
        why: flags.why.is_some().then_some(draft.why),
        needs: flags.needs.is_some().then_some(draft.needs),
        options: (!flags.options.is_empty()).then_some(draft.options),
        on: flags.on.is_some().then_some(draft.on),
        artifacts: draft.artifacts,
    }
}

/// Re-running review replaces only the fields that were given.
fn review_patch_from(flags: &BlockFlags, draft: ReviewDraft) -> ReviewPatch {
    ReviewPatch {
        done: flags.done.is_some().then_some(draft.done),
        checks: (!flags.checks.is_empty()).then_some(draft.checks),
        next: flags.next.is_some().then_some(draft.next),
        on: flags.on.is_some().then_some(draft.on),
        artifacts: draft.artifacts,
    }
}

#[cfg(test)]
mod start_tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::dispatch::{CreatedWorktree, PromptError};
    use crate::domain::{Dispatch, ProvenanceOrigin, TaskScope};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    struct Temp(PathBuf);

    impl Temp {
        fn new(label: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos();
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("tsk-cli-start-{label}-{nanos}-{seq}"));
            std::fs::create_dir_all(&dir).expect("state dir");
            std::fs::write(
                dir.join("config.toml"),
                "[agent.builder]\ncommand = [\"true\"]\n",
            )
            .expect("profiles");
            Temp(dir)
        }

        fn store(&self) -> TaskStore {
            TaskStore::new(&self.0)
        }

        /// One project task, optionally assigned to `builder` and dispatched before.
        fn task(&self, assigned: bool, dispatched: bool, status: HumanStatus) -> u64 {
            let mut state = DomainState::new();
            let id = state
                .create_assigned(
                    "start me",
                    None,
                    TaskScope::Project {
                        path: "/repos/app".into(),
                    },
                    ProvenanceOrigin::Manual,
                    None,
                    assigned.then(|| "builder".into()),
                )
                .expect("create");
            self.store().reload_merge_save(&mut state).expect("save");
            if dispatched {
                state
                    .record_dispatch(
                        id,
                        Dispatch {
                            argv: vec!["true".into()],
                            worktree: "/tmp/tsk-cli-start-earlier".into(),
                            branch: "tsk/earlier".into(),
                            base: Some("main".into()),
                            base_ref: None,
                            base_commit: None,
                            base_remote: None,
                            host: crate::domain::AgentHost::Herdr,
                            session: "w0".into(),
                            at: std::time::SystemTime::now(),
                            cleaned: false,
                            env: None,
                            operation_id: None,
                        },
                    )
                    .expect("record");
                self.store().reload_merge_save(&mut state).expect("save");
            }
            state.set_status(id, status).expect("status");
            self.store().reload_merge_save(&mut state).expect("save");
            state.get(id).and_then(|task| task.number).expect("number")
        }

        fn status(&self, number: u64) -> HumanStatus {
            self.store()
                .load()
                .expect("load")
                .tasks()
                .iter()
                .find(|task| task.number == Some(number))
                .expect("task")
                .status
        }

        fn start(
            &self,
            number: u64,
            flags: StartFlags,
            actor: &str,
            host: &mut Host,
        ) -> Result<StartOutcome, StatusError> {
            run_started_with_host(
                TaskAddress::Number(number),
                flags,
                Some(self.0.clone()),
                HostKind::Herdr,
                actor,
                host,
            )
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Records every pane command (one per launch, a relaunch included).
    #[derive(Default)]
    struct Host {
        ran: usize,
        agent: Option<bool>,
        root: Option<crate::dispatch::RootPaneError>,
        /// Every pane command fails, as a launch Herdr refuses.
        refuse_launch: bool,
        /// A launch, refused or not, leaves this store unreadable, so the save after it fails.
        break_store_on_launch: Option<PathBuf>,
        /// A whole-store restore of this document lands in this store as a launch runs.
        restore_on_launch: Option<(PathBuf, Vec<u8>)>,
        /// Every workspace whose worktree was removed.
        removed: Vec<String>,
        /// The label and cwd of the agent's pane, as Herdr keeps them across a restart.
        anchor: crate::dispatch::PaneAnchor,
        /// The agent's live name once a rename gave it one; unnamed before.
        renamed: Option<String>,
        /// Every prompt submitted.
        prompts: Vec<String>,
        /// While the host is asked about an agent, someone blocks this task of this store and
        /// starts it again.
        restart_while_asked: Option<(PathBuf, Uuid)>,
    }

    impl DispatchHost for Host {
        fn is_git_repo(&mut self, _: &Path) -> Result<bool, String> {
            Ok(true)
        }

        fn resolve_base(&mut self, _: &Path) -> Result<String, String> {
            Ok("main".into())
        }

        fn create_worktree(
            &mut self,
            _: &Path,
            branch: &str,
            _: Option<&str>,
            _: &str,
        ) -> Result<CreatedWorktree, String> {
            Ok(CreatedWorktree {
                path: "/tmp/tsk-cli-start-worktree".into(),
                branch: branch.into(),
                workspace_id: "w1".into(),
                root_pane_id: "w1:p1".into(),
            })
        }

        fn root_pane(&mut self, _: &str) -> Result<String, crate::dispatch::RootPaneError> {
            match self.root.clone() {
                Some(error) => Err(error),
                None => Ok("w0:p1".into()),
            }
        }

        fn run_in_pane(&mut self, _: &str, _: &str) -> Result<(), String> {
            if let Some(dir) = self.break_store_on_launch.take() {
                std::fs::copy(dir.join("tsk.json"), dir.join("whole.json")).expect("keep a copy");
                std::fs::write(dir.join("tsk.json"), "{").expect("break the store");
            }
            if self.refuse_launch {
                return Err("pane refused".into());
            }
            if let Some((dir, document)) = self.restore_on_launch.take() {
                TaskStore::new(dir)
                    .restore_document(&document, std::time::SystemTime::now())
                    .expect("restore");
            }
            self.ran += 1;
            Ok(())
        }

        fn remove_host_worktree(&mut self, workspace_id: &str) -> Result<(), String> {
            self.removed.push(workspace_id.into());
            Ok(())
        }

        fn pane_has_agent(&mut self, _: &str) -> Result<bool, String> {
            if let Some((dir, id)) = self.restart_while_asked.take() {
                for status in [HumanStatus::Blocked, HumanStatus::Started] {
                    let store = TaskStore::new(&dir);
                    let mut state = store.load().expect("load elsewhere");
                    state.set_status(id, status).expect("status");
                    store.reload_merge_save(&mut state).expect("save elsewhere");
                }
            }
            self.agent.ok_or_else(|| "herdr did not answer".to_string())
        }

        fn pane_agent(&mut self, pane: &str) -> Result<crate::dispatch::PaneAgent, String> {
            match self.pane_has_agent(pane)? {
                true => Ok(crate::dispatch::PaneAgent::Present {
                    name: self.renamed.clone(),
                }),
                false => Ok(crate::dispatch::PaneAgent::Absent),
            }
        }

        fn pane_anchor(&mut self, _: &str) -> Result<crate::dispatch::PaneAnchor, String> {
            Ok(self.anchor.clone())
        }

        fn rename_agent(
            &mut self,
            _: &str,
            name: &str,
        ) -> Result<(), crate::dispatch::RenameError> {
            self.renamed = Some(name.into());
            Ok(())
        }

        fn prompt_agent(&mut self, _: &str, text: &str) -> Result<(), PromptError> {
            self.prompts.push(text.into());
            Ok(())
        }

        fn launcher_path(&self, workspace_id: &str) -> Result<PathBuf, String> {
            crate::dispatch::test_launcher_path(workspace_id)
        }

        fn write_launcher(&mut self, workspace_id: &str, _: &str) -> Result<PathBuf, String> {
            self.launcher_path(workspace_id)
        }
    }

    const PLAIN: StartFlags = StartFlags {
        again: false,
        no_dispatch: false,
        force: false,
    };

    /// A start whose launch ran but whose record could not be saved takes the launch back: a
    /// retry then starts one agent, never a second beside the first.
    #[test]
    fn a_start_whose_record_cannot_be_saved_takes_its_launch_back() {
        let temp = Temp::new("unrecorded");
        let number = temp.task(true, false, HumanStatus::Ready);
        let store = std::fs::read(temp.0.join("tsk.json")).expect("read");
        let mut host = Host {
            break_store_on_launch: Some(temp.0.clone()),
            ..Host::default()
        };
        let error = temp
            .start(number, PLAIN, "you", &mut host)
            .expect_err("the record save fails");
        let StatusError::Store(detail) = error else {
            panic!("a store error, exit 3: {error:?}");
        };
        assert!(detail.ends_with("; launch undone"), "{detail}");
        assert_eq!((host.ran, host.removed.len()), (1, 1));

        std::fs::write(temp.0.join("tsk.json"), store).expect("repair the store");
        let outcome = temp.start(number, PLAIN, "you", &mut host).expect("retry");
        assert!(matches!(outcome, StartOutcome::Dispatched(..)));
        assert_eq!(temp.status(number), HumanStatus::Started);
        assert_eq!(host.ran - host.removed.len(), 1, "one agent runs");
    }

    #[test]
    fn an_unassigned_start_only_sets_the_status() {
        let temp = Temp::new("unassigned");
        let number = temp.task(false, false, HumanStatus::Ready);
        let mut host = Host::default();
        let outcome = temp.start(number, PLAIN, "you", &mut host).expect("start");
        assert!(matches!(outcome, StartOutcome::Status(_)));
        assert_eq!(temp.status(number), HumanStatus::Started);
        assert_eq!(host.ran, 0);
    }

    /// A person assignee (you, or a named person) never dispatches: a start only sets started,
    /// even when the name matches a profile, and a dispatch record from an earlier agent
    /// assignee never asks to relaunch.
    #[test]
    fn a_person_assignees_start_only_sets_the_status() {
        for (person, dispatched) in [
            (crate::domain::Assignee::you(), false),
            (crate::domain::Assignee::person("builder"), false),
            (crate::domain::Assignee::person("dana"), true),
        ] {
            let temp = Temp::new("person");
            let number = temp.task(true, dispatched, HumanStatus::Ready);
            let mut state = temp.store().load().expect("load");
            let id = state.tasks()[0].id;
            state
                .assign(id, Some(person.clone()))
                .expect("assign person");
            temp.store().reload_merge_save(&mut state).expect("save");
            let mut host = Host {
                agent: Some(false),
                ..Host::default()
            };
            let outcome = temp
                .start(number, PLAIN, "you", &mut host)
                .expect("plain start");
            assert!(
                matches!(outcome, StartOutcome::Status(_)),
                "{person:?}: {outcome:?}"
            );
            assert_eq!(temp.status(number), HumanStatus::Started);
            assert_eq!(host.ran, 0, "{person:?} launched nothing");
        }
    }

    #[test]
    fn an_assigned_start_dispatches_and_no_dispatch_does_not() {
        let temp = Temp::new("assigned");
        let number = temp.task(true, false, HumanStatus::Ready);
        let mut host = Host::default();
        let outcome = temp.start(number, PLAIN, "you", &mut host).expect("start");
        assert!(matches!(outcome, StartOutcome::Dispatched(..)));
        assert_eq!(host.ran, 1);
        assert_eq!(temp.status(number), HumanStatus::Started);

        let other = Temp::new("assigned-no-dispatch");
        let number = other.task(true, false, HumanStatus::Ready);
        let mut host = Host::default();
        let flags = StartFlags {
            no_dispatch: true,
            ..PLAIN
        };
        let outcome = other.start(number, flags, "you", &mut host).expect("start");
        assert!(matches!(outcome, StartOutcome::Status(_)));
        assert_eq!(host.ran, 0);
        assert_eq!(other.status(number), HumanStatus::Started);
    }

    #[test]
    fn an_assigned_start_outside_herdr_or_on_the_desk_starts_and_says_why() {
        let temp = Temp::new("no-herdr");
        let number = temp.task(true, false, HumanStatus::Ready);
        let mut host = Host::default();
        let outcome = run_started_with_host(
            TaskAddress::Number(number),
            PLAIN,
            Some(temp.0.clone()),
            HostKind::Standalone,
            "you",
            &mut host,
        )
        .expect("plain start");
        assert!(matches!(
            outcome,
            StartOutcome::NoLaunch(_, crate::dispatch::NO_LAUNCH_NO_HOST)
        ));
        assert_eq!(temp.status(number), HumanStatus::Started);
        assert_eq!(host.ran, 0);

        let desk = Temp::new("desk");
        let mut state = DomainState::new();
        state
            .create_assigned(
                "desk errand",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
                Some("builder".into()),
            )
            .expect("create");
        desk.store().reload_merge_save(&mut state).expect("save");
        let outcome = desk.start(1, PLAIN, "you", &mut host).expect("plain start");
        assert!(matches!(
            outcome,
            StartOutcome::NoLaunch(_, crate::dispatch::NO_LAUNCH_DESK)
        ));
        assert_eq!(desk.status(1), HumanStatus::Started);
        assert_eq!(host.ran, 0);
    }

    /// The agent's own `tsk status N started` never launches another copy, whatever Herdr
    /// says about its pane (agent status flaps).
    #[test]
    fn the_agents_own_start_on_its_dispatched_task_launches_nothing() {
        for agent in [Some(true), Some(false), None] {
            let temp = Temp::new("own");
            let number = temp.task(true, true, HumanStatus::Review);
            let mut host = Host {
                agent,
                ..Host::default()
            };
            let outcome = temp
                .start(number, PLAIN, "builder", &mut host)
                .expect("start");
            assert!(matches!(outcome, StartOutcome::Status(_)), "{agent:?}");
            assert_eq!(host.ran, 0, "{agent:?}");
            assert_eq!(temp.status(number), HumanStatus::Started);
        }
    }

    #[test]
    fn a_running_agent_makes_a_plain_start() {
        for agent in [Some(true), None] {
            let temp = Temp::new("running");
            let number = temp.task(true, true, HumanStatus::Review);
            let mut host = Host {
                agent,
                ..Host::default()
            };
            let outcome = temp.start(number, PLAIN, "you", &mut host).expect("start");
            // From review, the plain start sends the round back and says how delivery went.
            let StartOutcome::Delivered(_, line) = outcome else {
                panic!("{agent:?}: {outcome:?}");
            };
            let expected = match agent {
                Some(_) => "started · feedback not sent: @builder is not in its pane; feedback kept on the task",
                None => "started · could not reach @builder; feedback kept on the task",
            };
            assert_eq!(line, expected, "{agent:?}");
            assert_eq!(host.ran, 0, "{agent:?}");
        }
    }

    /// Moves task `number`'s dispatch record to a real worktree directory under `root`, so the
    /// heal's cwd check can resolve it; returns that path.
    fn absolute_worktree(store: &TaskStore, root: &Path, number: u64) -> String {
        let worktree = root.join("worktree");
        std::fs::create_dir_all(&worktree).expect("worktree");
        let worktree = worktree.to_string_lossy().into_owned();
        let mut state = store.load().expect("load");
        let task = state
            .tasks()
            .iter()
            .find(|task| task.number == Some(number))
            .expect("task");
        let (id, mut record) = (task.id, task.dispatch.clone().expect("record"));
        record.worktree = worktree.clone();
        state
            .record_dispatch_with_status(id, record, false)
            .expect("record");
        store.reload_merge_save(&mut state).expect("save");
        worktree
    }

    /// After a Herdr server restart the agent is back unnamed in its labelled pane: the
    /// send-back names it again and delivers. A pane labelled for another assignee does not.
    #[test]
    fn a_send_back_reaches_an_agent_a_herdr_restart_left_unnamed() {
        for (assignee, line, prompts) in [
            ("builder", "started · feedback sent to @builder", 1),
            (
                "reviewer",
                "started · feedback not sent: @builder is not in its pane; feedback kept on the task",
                0,
            ),
        ] {
            let temp = Temp::new("restarted");
            let number = temp.task(true, true, HumanStatus::Review);
            let worktree = absolute_worktree(&temp.store(), &temp.0, number);
            let mut host = Host {
                agent: Some(true),
                anchor: crate::dispatch::PaneAnchor {
                    label: Some(crate::dispatch::agent_name(number, assignee)),
                    cwd: Some(worktree),
                },
                ..Host::default()
            };
            let outcome = temp.start(number, PLAIN, "you", &mut host).expect("start");
            let StartOutcome::Delivered(_, said) = outcome else {
                panic!("{assignee}: {outcome:?}");
            };
            assert_eq!(said, line, "{assignee}");
            assert_eq!(host.prompts.len(), prompts, "{assignee}");
            assert_eq!(host.ran, 0, "never relaunches");
            assert_eq!(temp.status(number), HumanStatus::Started);
        }
    }

    #[test]
    fn a_gone_agent_refuses_unless_again_or_no_dispatch() {
        let temp = Temp::new("gone");
        let number = temp.task(true, true, HumanStatus::Review);
        let mut host = Host {
            agent: Some(false),
            ..Host::default()
        };
        let error = temp
            .start(number, PLAIN, "you", &mut host)
            .expect_err("agent gone");
        assert_eq!(error.code(), "agent-gone");
        assert_eq!(temp.status(number), HumanStatus::Review);
        assert_eq!(host.ran, 0);

        let flags = StartFlags {
            no_dispatch: true,
            ..PLAIN
        };
        assert!(matches!(
            temp.start(number, flags, "you", &mut host),
            Ok(StartOutcome::Status(_))
        ));
        assert_eq!(host.ran, 0);
        assert_eq!(temp.status(number), HumanStatus::Started);

        let flags = StartFlags {
            again: true,
            ..PLAIN
        };
        assert!(matches!(
            temp.start(number, flags, "you", &mut host),
            Ok(StartOutcome::Dispatched(..))
        ));
        assert_eq!(
            host.ran, 1,
            "--again relaunches even an already started task"
        );
    }

    /// Herdr failing to answer (not a definitive `workspace_not_found`) and a start outside
    /// Herdr are uncertainty: a plain start, never `agent-gone`, never a launch.
    #[test]
    fn uncertainty_about_a_dispatched_agent_is_a_plain_start() {
        let temp = Temp::new("root-failed");
        let number = temp.task(true, true, HumanStatus::Review);
        let mut host = Host {
            root: Some("could not run herdr".into()),
            ..Host::default()
        };
        let outcome = temp.start(number, PLAIN, "you", &mut host).expect("start");
        assert!(
            matches!(&outcome, StartOutcome::Delivered(_, line) if line == "started · could not reach @builder; feedback kept on the task"),
            "{outcome:?}"
        );
        assert_eq!(host.ran, 0);

        let temp = Temp::new("not-in-herdr-dispatched");
        let number = temp.task(true, true, HumanStatus::Review);
        let mut host = Host {
            agent: Some(false),
            root: Some(crate::dispatch::RootPaneError::WorkspaceGone("gone".into())),
            ..Host::default()
        };
        let outcome = run_started_with_host(
            TaskAddress::Number(number),
            PLAIN,
            Some(temp.0.clone()),
            HostKind::Standalone,
            "you",
            &mut host,
        )
        .expect("start");
        assert!(
            matches!(&outcome, StartOutcome::Delivered(_, line) if line == "started · feedback not sent: outside Herdr or Rex"),
            "{outcome:?}"
        );
        assert_eq!(host.ran, 0);
        assert_eq!(temp.status(number), HumanStatus::Started);
    }

    #[test]
    fn a_workspace_herdr_reports_gone_is_agent_gone() {
        let temp = Temp::new("workspace-gone");
        let number = temp.task(true, true, HumanStatus::Review);
        let mut host = Host {
            root: Some(crate::dispatch::RootPaneError::WorkspaceGone("gone".into())),
            ..Host::default()
        };
        let error = temp
            .start(number, PLAIN, "you", &mut host)
            .expect_err("gone");
        assert_eq!(error.code(), "agent-gone");
    }

    /// Starting an assigned done or archived task is a status correction: no launch, no
    /// refusal.
    #[test]
    fn an_assigned_done_or_archived_start_is_a_plain_correction() {
        let temp = Temp::new("done");
        let number = temp.task(true, false, HumanStatus::Done);
        let mut host = Host::default();
        let outcome = temp.start(number, PLAIN, "you", &mut host).expect("start");
        assert!(matches!(outcome, StartOutcome::Status(_)));
        assert_eq!(temp.status(number), HumanStatus::Started);
        assert_eq!(host.ran, 0);

        let temp = Temp::new("archived");
        let number = temp.task(true, false, HumanStatus::Ready);
        let mut state = temp.store().load().expect("load");
        let id = state.tasks()[0].id;
        state.archive_task(id).expect("archive");
        temp.store().reload_merge_save(&mut state).expect("save");
        let outcome = temp.start(number, PLAIN, "you", &mut host).expect("start");
        assert!(matches!(outcome, StartOutcome::Status(_)));
        assert_eq!(temp.status(number), HumanStatus::Started);
        assert_eq!(host.ran, 0);
    }

    /// A prerequisite and an assigned ready task waiting on it, in one project.
    fn released_pair(temp: &Temp) -> (u64, u64) {
        let mut state = DomainState::new();
        let scope = TaskScope::Project {
            path: "/repos/app".into(),
        };
        let first = state
            .create("first", None, scope.clone(), ProvenanceOrigin::Manual, None)
            .expect("create");
        let second = state
            .create_assigned(
                "second",
                None,
                scope,
                ProvenanceOrigin::Manual,
                None,
                Some("builder".into()),
            )
            .expect("create");
        temp.store().reload_merge_save(&mut state).expect("save");
        let number = |id| state.get(id).and_then(|task| task.number).expect("number");
        let (first_number, second_number) = (number(first), number(second));
        state.set_after(second, &[first_number]).expect("after");
        temp.store().reload_merge_save(&mut state).expect("save");
        state.set_status(second, HumanStatus::Ready).expect("ready");
        temp.store().reload_merge_save(&mut state).expect("save");
        (first_number, second_number)
    }

    /// A done releases two tasks. While Herdr is asked about the agent of one, someone sets the
    /// other's status; its launch, which runs after, answers to that status and not to the start
    /// the done gave it.
    #[test]
    fn a_status_set_while_the_host_is_asked_outlives_a_failed_launch() {
        let temp = Temp::new("released-restarted");
        let (first, second) = released_pair(&temp);
        let mut state = temp.store().load().expect("load");
        let scope = TaskScope::Project {
            path: "/repos/app".into(),
        };
        let before = state
            .create_assigned(
                "dispatched before",
                None,
                scope,
                ProvenanceOrigin::Manual,
                None,
                Some("builder".into()),
            )
            .expect("create");
        state.set_after_on_create(before, &[first]).expect("after");
        temp.store().reload_merge_save(&mut state).expect("save");
        let record = crate::domain::Dispatch {
            argv: vec!["builder".into()],
            worktree: "/tmp/before".into(),
            branch: "tsk/before".into(),
            base: None,
            base_ref: None,
            base_commit: None,
            base_remote: None,
            host: crate::domain::AgentHost::Herdr,
            session: "w0".into(),
            at: std::time::SystemTime::UNIX_EPOCH,
            cleaned: false,
            env: None,
            operation_id: None,
        };
        state
            .record_dispatch_with_status(before, record, false)
            .expect("record");
        temp.store().reload_merge_save(&mut state).expect("save");
        state.set_status(before, HumanStatus::Ready).expect("ready");
        temp.store().reload_merge_save(&mut state).expect("save");

        let waiting = state.task_by_number(second).expect("second").id;
        let mut host = Host {
            agent: Some(true),
            refuse_launch: true,
            restart_while_asked: Some((temp.0.clone(), waiting)),
            ..Host::default()
        };
        let (_, released) = run_done_with_host(
            TaskAddress::Number(first),
            Some(temp.0.clone()),
            HostKind::Herdr,
            "you",
            &mut host,
        )
        .expect("done");
        assert!(host.restart_while_asked.is_none(), "the host was asked");
        let start = &released
            .iter()
            .find(|released| released.number == second)
            .expect("released")
            .start;
        assert!(
            matches!(start, dispatch::ReleasedStart::LaunchFailed(_)),
            "{start:?}"
        );
        let saved = temp.store().load().expect("load");
        assert_eq!(
            saved.get(waiting).expect("task").status,
            HumanStatus::Started
        );
    }

    #[test]
    fn a_done_dispatches_an_assigned_task_it_released() {
        let temp = Temp::new("released-dispatch");
        let (first, second) = released_pair(&temp);
        let mut host = Host::default();
        let (result, released) = run_done_with_host(
            TaskAddress::Number(first),
            Some(temp.0.clone()),
            HostKind::Herdr,
            "you",
            &mut host,
        )
        .expect("done");
        assert_eq!(result.status, HumanStatus::Done);
        assert_eq!(host.ran, 1, "the waiting task's agent launched");
        assert!(matches!(
            released.as_slice(),
            [dispatch::Released { number, after, start: dispatch::ReleasedStart::Dispatched(_) }]
                if *number == second && *after == first
        ));
        assert_eq!(temp.status(first), HumanStatus::Done);
        assert_eq!(temp.status(second), HumanStatus::Started);
        let state = temp.store().load().expect("load");
        let task = state
            .tasks()
            .iter()
            .find(|task| task.number == Some(second))
            .expect("task");
        assert!(task.dispatch.is_some());
        let event = task.history.last().expect("event");
        assert_eq!(
            event.detail.as_ref().and_then(|detail| detail.after),
            Some(first)
        );
        assert_eq!(
            dispatch::released_message(&released).as_deref(),
            Some(format!("T{second} dispatched to @builder · T{first} done").as_str())
        );
    }

    #[test]
    fn a_failed_launch_keeps_the_released_task_ready_and_the_done() {
        let temp = Temp::new("released-failed");
        let (first, second) = released_pair(&temp);
        let mut host = Host {
            refuse_launch: true,
            ..Host::default()
        };
        let (_, released) = run_done_with_host(
            TaskAddress::Number(first),
            Some(temp.0.clone()),
            HostKind::Herdr,
            "you",
            &mut host,
        )
        .expect("the done stands");
        assert!(matches!(
            released.as_slice(),
            [dispatch::Released {
                start: dispatch::ReleasedStart::BackToReady(_),
                ..
            }]
        ));
        assert_eq!(temp.status(first), HumanStatus::Done);
        assert_eq!(temp.status(second), HumanStatus::Ready);
        let message = dispatch::released_message(&released).expect("message");
        assert!(
            message.starts_with(&format!("T{second} back to ready: ")),
            "{message}"
        );
    }

    /// The launch fails and the save putting the task back to ready fails too: the task stays
    /// started on disk with no agent, and the CLI warns instead of failing the durable done.
    #[test]
    fn a_failed_launch_whose_rollback_cannot_save_says_it_is_started() {
        let temp = Temp::new("released-rollback");
        let (first, second) = released_pair(&temp);
        let mut host = Host {
            refuse_launch: true,
            break_store_on_launch: Some(temp.0.clone()),
            ..Host::default()
        };
        let (_, released) = run_done_with_host(
            TaskAddress::Number(first),
            Some(temp.0.clone()),
            HostKind::Herdr,
            "you",
            &mut host,
        )
        .expect("the done stands");
        std::fs::copy(temp.0.join("whole.json"), temp.0.join("tsk.json")).expect("repair");
        assert_eq!(temp.status(first), HumanStatus::Done);
        assert_eq!(temp.status(second), HumanStatus::Started);
        let warnings = dispatch::released_warnings(&released);
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].starts_with(&format!(
                "T{second} is started but no agent launched; couldn't save it back to ready: "
            )),
            "{warnings:?}"
        );
        let message = dispatch::released_message(&released).expect("message");
        assert!(message.starts_with(&warnings[0]), "{message}");
    }

    /// A restore lands while the agent a done released launches. Its record cannot save over the
    /// restored store: the done stands as the command's result, and the warning says the agent
    /// runs without a record and to check or stop it before running again.
    #[test]
    fn a_restore_while_a_released_agent_launches_keeps_the_restored_store() {
        let temp = Temp::new("released-restore");
        let (first, second) = released_pair(&temp);
        let backup = std::fs::read(temp.0.join("tsk.json")).expect("backup");
        let mut host = Host {
            restore_on_launch: Some((temp.0.clone(), backup)),
            ..Host::default()
        };
        let (result, released) = run_done_with_host(
            TaskAddress::Number(first),
            Some(temp.0.clone()),
            HostKind::Herdr,
            "you",
            &mut host,
        )
        .expect("the done itself saved before the restore");
        assert_eq!(result.status, HumanStatus::Done);
        assert_eq!(host.ran, 1, "the agent launched before the restore");
        let warnings = dispatch::released_warnings(&released);
        assert_eq!(warnings.len(), 1, "{released:?}");
        assert!(
            warnings[0].starts_with(&format!(
                "T{second}'s agent @builder is running but its record did not save"
            )) && warnings[0].ends_with(
                "the store was restored from a backup while this command ran; its changes are \
                 not in the restored store; check or stop it before running again"
            ),
            "{warnings:?}"
        );
        assert_eq!(temp.status(first), HumanStatus::Open, "the restored store");
        assert_eq!(temp.status(second), HumanStatus::Ready);
        let state = temp.store().load().expect("load");
        assert!(state.tasks().iter().all(|task| task.dispatch.is_none()));
    }

    /// A restore lands after a done's transition and before its launch tail loads the store. The
    /// tail refuses before launching: the restored store's release may not be the done's.
    #[test]
    fn a_restore_before_the_launch_tail_launches_nothing() {
        let temp = Temp::new("released-restore-gap");
        let (first, second) = released_pair(&temp);
        let backup = std::fs::read(temp.0.join("tsk.json")).expect("backup");
        let store = temp.store();
        let mut state = store.load().expect("load");
        let token = state.restore_token().map(str::to_owned);
        let id = |number| {
            let task = state.task_by_number(number).expect("task");
            task.id
        };
        let (first_id, second_id) = (id(first), id(second));
        state.set_status(first_id, HumanStatus::Done).expect("done");
        store.reload_merge_save(&mut state).expect("the done");
        state.hold_launch(second_id, first);
        let launches = dispatch::take_launches(&mut state);
        store
            .restore_document(&backup, std::time::SystemTime::now())
            .expect("restore");
        let restored = std::fs::read(temp.0.join("tsk.json")).expect("restored");

        let mut host = Host::default();
        let error = launch_released_after_done(
            &store,
            HostKind::Herdr,
            &mut host,
            launches,
            token.as_deref(),
        )
        .expect_err("the store was restored since the done");
        let StatusError::Store(detail) = error else {
            panic!("a store error, exit 3: {error:?}");
        };
        assert!(
            detail.starts_with("the store was restored from a backup while this command ran")
                && detail.ends_with("; nothing launched: check the task, then run it again"),
            "{detail}"
        );
        assert_eq!(host.ran, 0, "no agent launched");
        assert_eq!(
            std::fs::read(temp.0.join("tsk.json")).expect("live"),
            restored
        );
    }

    #[test]
    fn a_released_task_outside_herdr_starts_and_says_why() {
        let temp = Temp::new("released-no-herdr");
        let (first, second) = released_pair(&temp);
        let mut host = Host::default();
        let (_, released) = run_done_with_host(
            TaskAddress::Number(first),
            Some(temp.0.clone()),
            HostKind::Standalone,
            "you",
            &mut host,
        )
        .expect("done");
        assert_eq!(host.ran, 0);
        assert_eq!(temp.status(second), HumanStatus::Started);
        assert_eq!(
            dispatch::released_message(&released).as_deref(),
            Some(
                format!("T{second} started · no launch: outside Herdr or Rex · T{first} done")
                    .as_str()
            )
        );
    }

    fn many(
        temp: &Temp,
        numbers: &[u64],
        status: HumanStatus,
        flags: StartFlags,
        host: &mut Host,
    ) -> Result<ManyStatus, (StatusError, TaskAddress)> {
        let targets: Vec<TaskAddress> = numbers.iter().copied().map(TaskAddress::Number).collect();
        run_many_with_host(
            &targets,
            status,
            flags,
            Some(temp.0.clone()),
            HostKind::Herdr,
            "you",
            host,
        )
    }

    /// A set whose start would launch an agent refuses as a whole: nothing launches and no
    /// task changes. `--no-dispatch` starts the whole set as one undo.
    #[test]
    fn a_multi_start_never_dispatches_and_no_dispatch_starts_the_set_as_one_undo() {
        let temp = Temp::new("many-start");
        let plain = temp.task(false, false, HumanStatus::Ready);
        let assigned = temp.task(true, false, HumanStatus::Ready);
        let mut host = Host::default();
        let (error, at) = many(
            &temp,
            &[plain, assigned],
            HumanStatus::Started,
            PLAIN,
            &mut host,
        )
        .expect_err("the assigned start would launch");
        assert_eq!(error.code(), "would-dispatch");
        assert_eq!(at, TaskAddress::Number(assigned));
        assert_eq!(host.ran, 0, "nothing launches");
        assert_eq!(temp.status(plain), HumanStatus::Ready, "nothing changes");

        let flags = StartFlags {
            no_dispatch: true,
            ..PLAIN
        };
        let done = many(
            &temp,
            &[plain, assigned],
            HumanStatus::Started,
            flags,
            &mut host,
        )
        .expect("plain starts");
        assert_eq!(done.results.len(), 2);
        assert_eq!(host.ran, 0);
        let mut state = temp.store().load().expect("load");
        assert!(matches!(
            state.last_undo(),
            Some(crate::domain::UndoEntry::Batch { entries }) if entries.len() == 2
        ));
        state.undo().expect("one undo puts both back");
        for number in [plain, assigned] {
            let task = state
                .tasks()
                .iter()
                .find(|task| task.number == Some(number))
                .expect("task");
            assert_eq!(task.status, HumanStatus::Ready);
        }
    }

    /// A set done releases what waited on it in the same save, like a single done.
    #[test]
    fn a_multi_done_releases_what_waited_on_the_set() {
        let temp = Temp::new("many-done");
        let first = temp.task(false, false, HumanStatus::Started);
        let second = temp.task(false, false, HumanStatus::Started);
        let waiting = temp.task(false, false, HumanStatus::Ready);
        let mut state = temp.store().load().expect("load");
        let id = state
            .tasks()
            .iter()
            .find(|task| task.number == Some(waiting))
            .expect("waiting")
            .id;
        state.set_after(id, &[first, second]).expect("after");
        temp.store().reload_merge_save(&mut state).expect("save");
        let mut host = Host::default();
        let done =
            many(&temp, &[first, second], HumanStatus::Done, PLAIN, &mut host).expect("done");
        assert_eq!(done.released.len(), 1, "{:?}", done.released);
        assert_eq!(done.released[0].number, waiting);
        assert_eq!(temp.status(waiting), HumanStatus::Started);
        assert_eq!(temp.status(first), HumanStatus::Done);
        assert_eq!(temp.status(second), HumanStatus::Done);
    }

    /// `--reply` answers the block and starts the task in one save; the unblock then sends
    /// the record's replies once, this one included, and `--send` reports that one delivery.
    #[test]
    fn a_started_reply_lands_in_one_save_and_is_delivered_once() {
        let temp = Temp::new("reply-start");
        let number = temp.task(true, true, HumanStatus::Blocked);
        let worktree = absolute_worktree(&temp.store(), &temp.0, number);
        let mut host = Host {
            agent: Some(true),
            anchor: crate::dispatch::PaneAnchor {
                label: Some(crate::dispatch::agent_name(number, "builder")),
                cwd: Some(worktree),
            },
            ..Host::default()
        };
        let (result, reply) = run_started_reply_with_host(
            TaskAddress::Number(number),
            PLAIN,
            "use the v2 endpoint",
            true,
            Some(temp.0.clone()),
            HostKind::Herdr,
            "you",
            &mut host,
        )
        .expect("reply and start");
        assert_eq!(result.previous, HumanStatus::Blocked);
        assert_eq!(temp.status(number), HumanStatus::Started);
        assert_eq!(host.prompts.len(), 1, "one delivery: {:?}", host.prompts);
        assert!(
            host.prompts[0].contains("use the v2 endpoint"),
            "{:?}",
            host.prompts
        );
        assert!(
            matches!(
                reply.send,
                Some(crate::cli::reply::SendOutcome::Sent { .. })
            ),
            "{reply:?}"
        );
        assert!(!reply.review);
        assert_eq!(host.ran, 0, "never relaunches");
        let state = temp.store().load().expect("load");
        let task = state
            .tasks()
            .iter()
            .find(|task| task.number == Some(number))
            .expect("task");
        let record = task.past_blocks.last().expect("the closed block");
        assert!(record
            .replies
            .iter()
            .any(|reply| reply.text == "use the v2 endpoint"));
    }

    /// `--reply` on a task with no open block refuses and saves nothing; a start that would
    /// launch the agent refuses with `would-dispatch`.
    #[test]
    fn a_started_reply_refuses_without_an_open_record_or_when_it_would_dispatch() {
        let temp = Temp::new("reply-refused");
        let open = temp.task(false, false, HumanStatus::Open);
        let before = std::fs::read(temp.0.join("tsk.json")).expect("read");
        let mut host = Host::default();
        let error = run_started_reply_with_host(
            TaskAddress::Number(open),
            PLAIN,
            "hello",
            false,
            Some(temp.0.clone()),
            HostKind::Herdr,
            "you",
            &mut host,
        )
        .expect_err("nothing to reply to");
        assert_eq!(error.code(), "not-blocked");
        assert_eq!(
            std::fs::read(temp.0.join("tsk.json")).expect("read"),
            before
        );

        let never = temp.task(true, false, HumanStatus::Blocked);
        let error = run_started_reply_with_host(
            TaskAddress::Number(never),
            PLAIN,
            "hello",
            false,
            Some(temp.0.clone()),
            HostKind::Herdr,
            "you",
            &mut host,
        )
        .expect_err("the start would dispatch");
        assert_eq!(error.code(), "would-dispatch");
        assert_eq!(temp.status(never), HumanStatus::Blocked);
        assert_eq!(host.ran, 0);
    }
}
