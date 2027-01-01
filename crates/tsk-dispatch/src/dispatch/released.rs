//! Automatic starts released when a blocking prerequisite becomes done.

use std::path::Path;
use std::time::Duration;

use uuid::Uuid;

use crate::agents::{AgentProfiles, ConfigDocument, DispatchSettings};
use crate::domain::{DomainState, TargetEnv, Task};
use crate::store::{StoreError, TaskStore};

use super::{
    batch::LaunchBatch,
    check::{check_task, check_with_host, status_touched, EligibleDispatch, ReleasedTurn},
    launch::{launch_with_host, Launched, RESTORED_LAUNCH_KEPT},
    naming::ensure_platform_supported,
    record::{record_launch, save_recording},
    route::{ask_after_agent, route_without_host, KnownRoute, StartRoute},
    DispatchError, DispatchHost, DispatchResult, HostKind, HERDR_WORKTREE_TIMEOUT,
};

/// What starting one released task did: a task in `ready` whose last prerequisite just became
/// done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleasedStart {
    /// A plain start.
    Started,
    /// Assigned, but dispatch cannot work here: a plain start that says why.
    NoLaunch(&'static str),
    /// The start dispatched the assigned agent.
    Dispatched(Box<DispatchResult>),
    /// Its earlier agent is gone: a plain start. Relaunching stays a deliberate cursor action.
    AgentGone(String),
    /// Not started: a launch cannot run now (a marked-set dispatch is landing). Still ready.
    Waits(&'static str),
    /// Not started: its agent runs on the machine named, and the owner has not approved the task as
    /// it is now. Still ready. The approval starts it.
    NeedsApproval(String),
    /// Started with the done, then its launch refused or failed: back to ready. The done stands.
    BackToReady(String),
    /// The launch refused or failed, and the save putting the task back to ready failed too: it
    /// is started on disk with no agent. Carries the launch reason and the save error.
    NotLaunched(String, String),
    /// The agent launched, but the save recording it failed: the task is started on disk without
    /// its record. Carries the launch and the save error.
    Unrecorded(Box<DispatchResult>, String),
    /// The start itself failed: the task stays ready. The done stands.
    Failed(String),
    /// Started, and the assignee's agent is launching off the board's event loop; its outcome
    /// is reported when it lands.
    Launching(String),
    /// The launch failed after the task changed on the board: its status stays as set there.
    LaunchFailed(String),
}

/// One task a completion released, and what its start did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Released {
    pub number: u64,
    /// The prerequisite whose completion released it.
    pub after: u64,
    pub start: ReleasedStart,
}

/// Why a released task waits while a marked-set dispatch is still landing: it may be in that
/// batch, and a second launch would leave an agent without a record.
pub const NO_LAUNCH_DISPATCH_RUNNING: &str = "a dispatch is running";

/// Which released launches do not run now, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchBlock {
    Every(&'static str),
    /// Only those on this machine. One on another machine has its approval, and needs no terminal
    /// host here.
    Here(&'static str),
}

/// Start what the completions recorded in `state` since the last take released, through the
/// same route as any start by `actor`. Run it on the state that gets saved, after any merge with
/// other writers and under the store lock, so a release never misses a prerequisite another
/// process completed. Every released task starts here, so the done and the starts land in one
/// save and join the done's undo entry; an assigned task never dispatched is also held for a
/// launch once that save lands ([`launch_released_with_host`]). Started on disk, it is no other
/// start's to dispatch. `launch_blocked` (a running marked-set dispatch) leaves such a task
/// ready instead, with the reason.
///
/// A task whose agent runs on another machine needs an approval of the task as it is right now,
/// whoever made the done. Without one it stays ready and is noted as paused, and giving the approval
/// starts it here. That the owner signed it is for the machine to check that runs the agent.
///
/// It asks no host, which may take seconds to answer while every other tsk process waits on the
/// lock: [`PlannedRelease::ask_host`] does, once the save landed.
pub fn plan_released(
    state: &mut DomainState,
    actor: &str,
    host_kind: HostKind,
    launch_blocked: Option<LaunchBlock>,
) -> PlannedRelease {
    let done = state.take_completed();
    let approved = state.take_approved();
    let mut ready = state.released_by(&done);
    ready.extend(approved.into_iter().filter(|(id, _)| {
        // It may be released by the same save.
        !state
            .released_ids(&done)
            .iter()
            .any(|(by_done, _)| by_done == id)
    }));
    let mut released = Vec::new();
    let mut dispatched_before = Vec::new();
    for (id, after) in ready {
        let Some(task) = state.get(id) else {
            continue;
        };
        let Some(number) = task.number else {
            continue;
        };
        let route = match route_without_host(state, task, actor, host_kind) {
            KnownRoute::Decided(route, _) => route,
            KnownRoute::AsksHost => {
                dispatched_before.push(task.clone());
                StartRoute::Plain
            }
        };
        let elsewhere = match state.resolve_target_env(task) {
            TargetEnv::Remote(env) => Some(env),
            TargetEnv::Local | TargetEnv::Ambiguous(_) => None,
        };
        if let (StartRoute::Dispatch, Some(env)) = (&route, &elsewhere) {
            if state.approval_of(id).is_none() {
                let start = match state.pause_released(id, after) {
                    Ok(()) => ReleasedStart::NeedsApproval(state.environment_name(env).to_string()),
                    Err(error) => ReleasedStart::Failed(error.to_string()),
                };
                released.push(Released {
                    number,
                    after,
                    start,
                });
                continue;
            }
        }
        let blocked = match launch_blocked {
            Some(LaunchBlock::Every(reason)) => Some(reason),
            Some(LaunchBlock::Here(reason)) => elsewhere.is_none().then_some(reason),
            None => None,
        };
        let (start, launch) = match route {
            StartRoute::Dispatch => match blocked {
                Some(reason) => {
                    released.push(Released {
                        number,
                        after,
                        start: ReleasedStart::Waits(reason),
                    });
                    continue;
                }
                None => (ReleasedStart::Started, true),
            },
            StartRoute::NoLaunch { reason } => (ReleasedStart::NoLaunch(reason), false),
            StartRoute::AgentGone { assignee } => (ReleasedStart::AgentGone(assignee), false),
            StartRoute::Plain => (ReleasedStart::Started, false),
        };
        match state.start_released(id, after) {
            Ok(()) if launch => state.hold_launch(id, after),
            Ok(()) => released.push(Released {
                number,
                after,
                start,
            }),
            Err(error) => released.push(Released {
                number,
                after,
                start: ReleasedStart::Failed(error.to_string()),
            }),
        }
    }
    PlannedRelease {
        released,
        dispatched_before,
    }
}

/// What a completion released, as [`plan_released`] decided it under the store lock.
#[derive(Debug, Default)]
pub struct PlannedRelease {
    released: Vec<Released>,
    /// The released tasks dispatched before on the running host. They start plainly, their agent
    /// running or gone.
    dispatched_before: Vec<Task>,
}

impl PlannedRelease {
    /// What was released, for a board that has no host to ask.
    pub(super) fn without_asking(self) -> Vec<Released> {
        self.released
    }

    /// After the save: ask the host which tasks lost their agent, and say so
    /// ([`ReleasedStart::AgentGone`]). The answer changes what is reported, never what was saved.
    pub fn ask_host(mut self, host_kind: HostKind, host: &mut impl DispatchHost) -> Vec<Released> {
        for task in &self.dispatched_before {
            let (route, _) = ask_after_agent(task, host_kind, host);
            let StartRoute::AgentGone { assignee } = route else {
                continue;
            };
            let planned = self.released.iter_mut().find(|released| {
                Some(released.number) == task.number && released.start == ReleasedStart::Started
            });
            if let Some(planned) = planned {
                planned.start = ReleasedStart::AgentGone(assignee);
            }
        }
        self.released
    }
}

/// How long a released task waits for another launch of it to end. That launch may fail, and then
/// nobody else starts this task's agent, so this outlasts the slowest one: its worktree may take
/// [`HERDR_WORKTREE_TIMEOUT`] to make, and as long again to take back. Only one that waits for a person, with a save to
/// retry, is still there after that, and its agent runs already.
const TURN: Duration = Duration::from_secs(3 * HERDR_WORKTREE_TIMEOUT.as_secs());

/// Launch the agent of each of `launches` ([`take_launches`]), one after the other, after
/// the save that started them and outside the store lock. Each outcome is saved as it lands
/// ([`save_released`]), so work on one task while the next launches never costs a record. Once a
/// launch could not be recorded, none after it runs: its agent would be lost the same way.
pub fn launch_released_with_host(
    store: &TaskStore,
    local: &mut DomainState,
    launches: Vec<ReleasedLaunch>,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Vec<Released> {
    if launches.is_empty() {
        return Vec::new();
    }
    let config = launch_config(store.path());
    let mut released: Vec<Released> = Vec::new();
    let mut lost = None;
    for launch in launches {
        let outcome = match &lost {
            Some(error) => Err(DispatchError::Store(format!(
                "an earlier record did not save: {error}"
            ))),
            None => config.clone().and_then(|(profiles, dispatch_settings)| {
                let mut job = check_with_host(local, launch.id, &profiles, false, host_kind, host)?;
                if let Some(dispatch_settings) = dispatch_settings {
                    job = job.with_dispatch_settings(dispatch_settings);
                }
                job.released = launch.turn();
                let launched = launch_with_host(&job, None, host)?;
                Ok((job, launched))
            }),
        };
        let (settled, saved) = settle_and_save(store, local, vec![(launch, outcome)]);
        if let Err(error) = saved {
            lost.get_or_insert(error);
        }
        released.extend(settled);
    }
    released
}

/// A released task whose agent launches after the save that started it: what recording the
/// outcome needs once it lands ([`save_released`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleasedLaunch {
    pub id: Uuid,
    pub number: u64,
    /// The prerequisite whose completion released it.
    pub after: u64,
    pub assignee: String,
    /// The task as the save that started it left it.
    started: Task,
}

impl ReleasedLaunch {
    fn turn(&self) -> Option<Box<ReleasedTurn>> {
        Some(Box::new(ReleasedTurn {
            wait: TURN,
            started: self.started.clone(),
        }))
    }
}

/// How a released launch went: what launched, or why nothing did.
pub type ReleasedOutcome = Result<(EligibleDispatch, Launched), DispatchError>;

/// The launches `state` holds, with each task as its start was saved. Take them from the state
/// that save made, before anything else is awaited: a status set later is the user's.
pub fn take_launches(state: &mut DomainState) -> Vec<ReleasedLaunch> {
    state
        .take_pending_launches()
        .into_iter()
        .filter_map(|(id, after)| {
            let started = state.get(id)?.clone();
            Some(ReleasedLaunch {
                id,
                number: started.number?,
                after,
                assignee: started.agent_assignee().unwrap_or_default().to_string(),
                started,
            })
        })
        .collect()
}

fn launch_config(
    state_dir: &Path,
) -> Result<(AgentProfiles, Option<DispatchSettings>), DispatchError> {
    ensure_platform_supported()?;
    let document = ConfigDocument::read(state_dir);
    let profiles = document
        .agent_profiles()
        .map_err(|error| DispatchError::AgentConfig(error.to_string()))?;
    let dispatch_settings = document.dispatch_settings().ok();
    Ok((profiles, dispatch_settings))
}

/// Record one released launch on `state`, against the task as it is now:
///
/// - launched: its dispatch is recorded ([`record_launch`]), unless the task is gone or was
///   dispatched elsewhere meanwhile, which reports the running agent as unrecorded;
/// - failed: the task goes back to ready, unless it is gone, another launch has it, or a status
///   was set on it meanwhile. That stays, and the launch is reported as failed.
fn settle_released(
    state: &mut DomainState,
    launch: &ReleasedLaunch,
    outcome: ReleasedOutcome,
) -> Released {
    let started_revision = launch.started.revision;
    let start = match outcome {
        Ok((job, launched)) => match record_launch(state, job, launched, false) {
            Ok(result) => {
                // Undoing the done puts the task back to ready, which must not replace a status
                // someone set since.
                let undone_with_the_done = result.kept.is_none().then_some(started_revision);
                let _ = state.note_released_dispatch(launch.id, launch.after, undone_with_the_done);
                ReleasedStart::Dispatched(Box::new(result))
            }
            Err((result, reason)) => {
                result.claim.clear();
                ReleasedStart::Unrecorded(result, reason.to_string())
            }
        },
        Err(error) => {
            let taken = matches!(
                error,
                DispatchError::AlreadyLaunching | DispatchError::AlreadyDispatched(_)
            );
            let untouched = state.get(launch.id).is_some_and(|task| {
                !task.soft_deleted
                    && task.dispatch == launch.started.dispatch
                    && !status_touched(&launch.started, task)
            });
            if untouched && !taken {
                let _ = state.return_released_to_ready(launch.id, started_revision);
                ReleasedStart::BackToReady(error.to_string())
            } else {
                ReleasedStart::LaunchFailed(error.to_string())
            }
        }
    };
    Released {
        number: launch.number,
        after: launch.after,
        start,
    }
}

/// [`launch_released_with_host`] for the board: check each released task held for a launch
/// here, and hand the launches to the host's background launcher. Returns the launches refused
/// at once, for [`save_released`], the ones in flight, and their batch. A host that launches
/// inline has every outcome on the batch already; [`pair_landed`] pairs them.
pub fn begin_released_launches(
    state: &mut DomainState,
    state_dir: &Path,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> (
    Vec<(ReleasedLaunch, ReleasedOutcome)>,
    Vec<ReleasedLaunch>,
    LaunchBatch,
) {
    let mut refused = Vec::new();
    let mut launches = Vec::new();
    let mut jobs = Vec::new();
    let held = take_launches(state);
    if !held.is_empty() {
        let config = launch_config(state_dir);
        for launch in held {
            let checked = config.clone().and_then(|(profiles, dispatch_settings)| {
                let mut job = check_task(state, launch.id, &profiles, host_kind)?;
                if let Some(dispatch_settings) = dispatch_settings {
                    job = job.with_dispatch_settings(dispatch_settings);
                }
                Ok(job)
            });
            match checked {
                Ok(mut job) => {
                    job.released = launch.turn();
                    launches.push(launch);
                    jobs.push(job);
                }
                Err(error) => refused.push((launch, Err(error))),
            }
        }
    }
    let batch = if jobs.is_empty() {
        LaunchBatch::new(0)
    } else {
        host.begin_launches(jobs)
    };
    (refused, launches, batch)
}

/// Pair what landed on a released batch with the launches it holds, for [`save_released`].
pub fn pair_landed(
    launches: &[ReleasedLaunch],
    landed: Vec<(EligibleDispatch, Result<Launched, DispatchError>)>,
) -> Vec<(ReleasedLaunch, ReleasedOutcome)> {
    landed
        .into_iter()
        .filter_map(|(job, outcome)| {
            let launch = launches.iter().find(|launch| launch.id == job.id)?;
            Some((launch.clone(), outcome.map(|launched| (job, launched))))
        })
        .collect()
}

/// Save `local` and start what its completions released: decided under the save's lock against
/// the merged state, with the done and every start in that one save. Then each held launch runs
/// and is saved as it lands ([`launch_released_with_host`]). Only that first save can fail the
/// call: a failure keeps the completions and held launches on `local`, so a retry decides and
/// launches again. The result is in board order.
pub fn save_releasing_with_host(
    store: &TaskStore,
    local: &mut DomainState,
    actor: &str,
    host_kind: HostKind,
    launch_blocked: Option<&'static str>,
    host: &mut impl DispatchHost,
) -> Result<Vec<Released>, StoreError> {
    let mut released =
        save_releasing_planned(store, local, actor, host_kind, launch_blocked, host)?;
    let launches = take_launches(local);
    released.extend(launch_released_with_host(
        store, local, launches, host_kind, host,
    ));
    released.sort_by_key(|released| released.number);
    Ok(released)
}

/// The first save of [`save_releasing_with_host`]: the done and every start it released,
/// decided under the save's lock. The host is asked only after it. Launches stay held on `local`
/// ([`DomainState::take_pending_launches`]).
pub fn save_releasing_planned(
    store: &TaskStore,
    local: &mut DomainState,
    actor: &str,
    host_kind: HostKind,
    launch_blocked: Option<&'static str>,
    host: &mut impl DispatchHost,
) -> Result<Vec<Released>, StoreError> {
    let completed = local.completed_ids();
    match store.reload_merge_save_then(local, |merged| {
        let blocked = launch_blocked.map(LaunchBlock::Every);
        plan_released(merged, actor, host_kind, blocked)
    }) {
        Ok(planned) => Ok(planned.ask_host(host_kind, host)),
        Err(error) => {
            // The write failed after the merge decided: keep what Retry needs to decide again.
            local.restore_completed(completed);
            Err(error)
        }
    }
}

/// Save how released launches went, each settled against its task as it is under the save's lock:
/// its dispatch, or the task back to ready. A failed save leaves the done and the starts
/// durable; each launch it lost is reported as [`ReleasedStart::Unrecorded`] and `local` reloads
/// from disk.
pub fn save_released(
    store: &TaskStore,
    local: &mut DomainState,
    outcomes: Vec<(ReleasedLaunch, ReleasedOutcome)>,
) -> Vec<Released> {
    if outcomes.is_empty() {
        return Vec::new();
    }
    settle_and_save(store, local, outcomes).0
}

/// [`save_released`], with whether the save landed.
fn settle_and_save(
    store: &TaskStore,
    local: &mut DomainState,
    outcomes: Vec<(ReleasedLaunch, ReleasedOutcome)>,
) -> (Vec<Released>, Result<(), StoreError>) {
    let (mut settled, saved) = save_recording(store, local, outcomes, |state, outcomes| {
        outcomes
            .into_iter()
            .map(|(launch, outcome)| settle_released(state, &launch, outcome))
            .collect::<Vec<_>>()
    });
    if let Err(error) = &saved {
        settled = settled
            .into_iter()
            .map(|released| Released {
                start: unsaved(released.start, error),
                ..released
            })
            .collect();
        // The claims keep their notes: the next dispatch of each task records its agent.
        if let Ok(fresh) = store.load() {
            *local = fresh;
        }
        return (settled, saved);
    }
    for released in &settled {
        if let ReleasedStart::Dispatched(result) = &released.start {
            result.claim.recorded();
        }
    }
    (settled, saved)
}

/// What a released launch's outcome means once the save after it failed: the done and the start
/// are durable, the record or the rollback to ready is not. A running agent whose record a
/// restore refused is to be checked or stopped before anything runs again.
fn unsaved(start: ReleasedStart, error: &StoreError) -> ReleasedStart {
    match start {
        ReleasedStart::Dispatched(result) => {
            let error = match error {
                StoreError::Restored => format!("{error}; {RESTORED_LAUNCH_KEPT}"),
                _ => error.to_string(),
            };
            ReleasedStart::Unrecorded(result, error)
        }
        ReleasedStart::BackToReady(reason) => ReleasedStart::NotLaunched(reason, error.to_string()),
        other => other,
    }
}

/// Warnings for releases whose save after the launch failed, without the `tsk status:` prefix.
pub fn released_warnings(released: &[Released]) -> Vec<String> {
    released
        .iter()
        .filter_map(|released| match &released.start {
            ReleasedStart::Unrecorded(launch, error) => Some(format!(
                "T{}'s agent @{} is running but its record did not save (worktree {}): {error}",
                released.number, launch.assignee, launch.record.worktree
            )),
            ReleasedStart::NotLaunched(_, error) => Some(format!(
                "T{} is started but no agent launched; couldn't save it back to ready: {error}",
                released.number
            )),
            _ => None,
        })
        .collect()
}

/// One line for what a completion released: `T203 started · T202 done`, with any launch or
/// refusal named per task.
pub fn released_message(released: &[Released]) -> Option<String> {
    if released.is_empty() {
        return None;
    }
    let mut parts: Vec<String> = released
        .iter()
        .map(|released| {
            let number = released.number;
            match &released.start {
                ReleasedStart::Started => format!("T{number} started"),
                ReleasedStart::NoLaunch(reason) => {
                    format!("T{number} started · no launch: {reason}")
                }
                ReleasedStart::Dispatched(result) => {
                    let mut text = format!("T{number} dispatched to @{}", result.assignee);
                    if let Some(warning) = &result.warning {
                        text.push_str(" · ");
                        text.push_str(warning);
                    }
                    text
                }
                ReleasedStart::AgentGone(assignee) => {
                    format!("T{number} started · @{assignee} gone, not relaunched")
                }
                ReleasedStart::Waits(reason) => {
                    format!("T{number} waits: {reason}; ctrl+s starts it")
                }
                ReleasedStart::BackToReady(reason) => format!("T{number} back to ready: {reason}"),
                ReleasedStart::NotLaunched(_, error) => format!(
                    "T{number} is started but no agent launched; couldn't save it back to ready: \
                     {error}"
                ),
                ReleasedStart::Unrecorded(result, _) => format!(
                    "T{number} started · @{} is running but its record did not save · worktree {}",
                    result.assignee, result.record.worktree
                ),
                ReleasedStart::Failed(reason) => format!("T{number} stays ready: {reason}"),
                ReleasedStart::Launching(assignee) => {
                    format!("T{number} started · dispatching to @{assignee}…")
                }
                ReleasedStart::LaunchFailed(reason) => format!("T{number} not launched: {reason}"),
                ReleasedStart::NeedsApproval(machine) => format!(
                    "T{number} left ready: it runs on {machine} and needs your approval, tsk approve T{number}"
                ),
            }
        })
        .collect();
    let mut done: Vec<u64> = released.iter().map(|released| released.after).collect();
    done.sort_unstable();
    done.dedup();
    let done = done
        .iter()
        .map(|number| format!("T{number}"))
        .collect::<Vec<_>>()
        .join(", ");
    parts.push(format!("{done} done"));
    Some(parts.join(" · "))
}
