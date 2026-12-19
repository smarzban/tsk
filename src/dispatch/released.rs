//! Automatic starts released when a blocking prerequisite becomes done.

use std::path::Path;

use uuid::Uuid;

use crate::agents::AgentProfiles;
use crate::domain::DomainState;

use super::{
    batch::LaunchBatch,
    check::{check_task, check_with_host, EligibleDispatch},
    launch::{
        commit_launch_with_status, launch_result, launch_with_host, Launched, RESTORED_LAUNCH_KEPT,
    },
    naming::ensure_platform_supported,
    route::{start_route, StartRoute},
    DispatchError, DispatchHost, DispatchResult, HostKind,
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

/// Start what the completions recorded in `state` since the last take released, through the
/// same route as any start by `actor`. Run it on the state that gets saved, after any merge with
/// other writers and under the store lock, so a release never misses a prerequisite another
/// process completed. Every released task starts here, so the done and the starts land in one
/// save and join the done's undo entry; an assigned task never dispatched is also held for a
/// launch once that save lands ([`launch_released_with_host`]). Started on disk, it is no other
/// start's to dispatch. `launch_blocked` (a running marked-set dispatch) leaves such a task
/// ready instead, with the reason.
pub fn plan_released_with_host(
    state: &mut DomainState,
    actor: &str,
    host_kind: HostKind,
    launch_blocked: Option<&'static str>,
    host: &mut impl DispatchHost,
) -> Vec<Released> {
    let done = state.take_completed();
    let mut released = Vec::new();
    for (id, after) in state.released_by(&done) {
        let Some(task) = state.get(id) else {
            continue;
        };
        let Some(number) = task.number else {
            continue;
        };
        let (start, launch) = match start_route(task, actor, host_kind, host) {
            StartRoute::Dispatch => match launch_blocked {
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
    released
}

/// Launch the agent of each released task `state` holds for a launch, after the save that
/// started them, outside the store lock; save `state` afterwards. A launch records its dispatch
/// on the started task; a refused or failed one puts the task back to ready.
pub fn launch_released_with_host(
    state: &mut DomainState,
    state_dir: &Path,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Vec<Released> {
    let launches = state.take_pending_launches();
    if launches.is_empty() {
        return Vec::new();
    }
    let profiles = ensure_platform_supported()
        .map_err(|error| error.to_string())
        .and_then(|()| AgentProfiles::load(state_dir).map_err(|error| error.to_string()));
    let mut released = Vec::new();
    for (id, after) in launches {
        let Some((number, started_revision)) = state
            .get(id)
            .and_then(|task| Some((task.number?, task.revision)))
        else {
            continue;
        };
        let launched = profiles.clone().and_then(|profiles| {
            let eligible = check_with_host(state, id, &profiles, false, host_kind, host)
                .map_err(|error| error.to_string())?;
            let launched =
                launch_with_host(&eligible, None, host).map_err(|error| error.to_string())?;
            Ok((eligible, launched))
        });
        let launch = ReleasedLaunch {
            id,
            number,
            after,
            assignee: String::new(),
            started_revision,
        };
        released.push(settle_released(state, &launch, launched));
    }
    released
}

/// A released task whose agent launches off the board's event loop: what recording its
/// outcome needs once it lands ([`land_released`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleasedLaunch {
    pub id: Uuid,
    pub number: u64,
    /// The prerequisite whose completion released it.
    pub after: u64,
    pub assignee: String,
    /// The task's revision right after the save that started it.
    started_revision: Uuid,
}

/// Record a released launch's outcome on `state`: its dispatch, or the task back to ready.
fn settle_released(
    state: &mut DomainState,
    launch: &ReleasedLaunch,
    launched: Result<(EligibleDispatch, Launched), String>,
) -> Released {
    let committed = launched.and_then(|(eligible, launched)| {
        commit_launch_with_status(state, eligible, launched, false)
            .map_err(|error| error.to_string())
    });
    let start = match committed {
        Ok(result) => {
            let _ = state.note_released_dispatch(launch.id, launch.after, launch.started_revision);
            ReleasedStart::Dispatched(Box::new(result))
        }
        Err(reason) => {
            let _ = state.return_released_to_ready(launch.id, launch.started_revision);
            ReleasedStart::BackToReady(reason)
        }
    };
    Released {
        number: launch.number,
        after: launch.after,
        start,
    }
}

/// [`launch_released_with_host`] for the board: check each released task held for a launch
/// here, and hand the launches to the host's background launcher. Returns the tasks that
/// went back to ready at once, the launches in flight, and their batch. A host that launches
/// inline has every outcome on the batch already; [`land_released`] records them.
pub fn begin_released_launches(
    state: &mut DomainState,
    state_dir: &Path,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> (Vec<Released>, Vec<ReleasedLaunch>, LaunchBatch) {
    let profiles = ensure_platform_supported()
        .map_err(|error| error.to_string())
        .and_then(|()| AgentProfiles::load(state_dir).map_err(|error| error.to_string()));
    let mut refused = Vec::new();
    let mut launches = Vec::new();
    let mut jobs = Vec::new();
    for (id, after) in state.take_pending_launches() {
        let Some((number, started_revision)) = state
            .get(id)
            .and_then(|task| Some((task.number?, task.revision)))
        else {
            continue;
        };
        let mut launch = ReleasedLaunch {
            id,
            number,
            after,
            assignee: String::new(),
            started_revision,
        };
        let checked = profiles.clone().and_then(|profiles| {
            check_task(state, id, &profiles, host_kind).map_err(|error| error.to_string())
        });
        match checked {
            Ok(eligible) => {
                launch.assignee = eligible.assignee.clone();
                launches.push(launch);
                jobs.push(eligible);
            }
            Err(reason) => refused.push(settle_released(state, &launch, Err(reason))),
        }
    }
    let batch = if jobs.is_empty() {
        LaunchBatch::new(0)
    } else {
        host.begin_launches(jobs)
    };
    (refused, launches, batch)
}

/// Record the released launches that landed on `state`, each against the task it started. The
/// board stayed usable while they ran, so each lands against the task as it is now:
///
/// - launched: its dispatch is recorded, unless the task is gone or was dispatched elsewhere
///   meanwhile, which reports the running agent as unrecorded;
/// - failed: the task goes back to ready, unless a status was set on it meanwhile (or it is
///   gone), which stays and reports the launch as failed.
pub fn land_released(
    state: &mut DomainState,
    launches: &[ReleasedLaunch],
    landed: Vec<(EligibleDispatch, Result<Launched, DispatchError>)>,
) -> Vec<Released> {
    landed
        .into_iter()
        .filter_map(|(job, outcome)| {
            let launch = launches.iter().find(|launch| launch.id == job.id)?;
            let current = state.get(job.id);
            let gone = current.is_none_or(|task| task.soft_deleted);
            let start = match outcome {
                Ok(launched) if gone || current.is_some_and(|task| task.dispatch.is_some()) => {
                    ReleasedStart::Unrecorded(
                        Box::new(launch_result(job, launched)),
                        "the task changed meanwhile".into(),
                    )
                }
                Ok(launched) => return Some(settle_released(state, launch, Ok((job, launched)))),
                Err(error)
                    if gone || current.is_some_and(|task| job.status_touched_since(task)) =>
                {
                    ReleasedStart::LaunchFailed(error.to_string())
                }
                Err(error) => return Some(settle_released(state, launch, Err(error.to_string()))),
            };
            Some(Released {
                number: launch.number,
                after: launch.after,
                start,
            })
        })
        .collect()
}

/// Save `local` and start what its completions released: decided under the save's lock against
/// the merged state, with the done and every start in that one save. Then each held launch runs,
/// and a second save records the dispatches. Only that first save can fail the call: a
/// failure keeps the completions and held launches on `local`, so a retry decides and launches
/// again. A failed second save leaves the done and the starts durable; each launch it lost is
/// reported as [`ReleasedStart::Unrecorded`] and `local` reloads from disk. The result is in
/// board order.
pub fn save_releasing_with_host(
    store: &crate::store::TaskStore,
    local: &mut DomainState,
    actor: &str,
    host_kind: HostKind,
    launch_blocked: Option<&'static str>,
    host: &mut impl DispatchHost,
) -> Result<Vec<Released>, crate::store::StoreError> {
    let mut released =
        save_releasing_planned(store, local, actor, host_kind, launch_blocked, host)?;
    let launched = launch_released_with_host(local, store.path(), host_kind, host);
    released.extend(save_released(store, local, launched));
    released.sort_by_key(|released| released.number);
    Ok(released)
}

/// The first save of [`save_releasing_with_host`]: the done and every start it released,
/// decided under the save's lock. Launches stay held on `local`
/// ([`DomainState::take_pending_launches`]).
pub fn save_releasing_planned(
    store: &crate::store::TaskStore,
    local: &mut DomainState,
    actor: &str,
    host_kind: HostKind,
    launch_blocked: Option<&'static str>,
    host: &mut impl DispatchHost,
) -> Result<Vec<Released>, crate::store::StoreError> {
    let completed = local.completed_ids();
    match store.reload_merge_save_then(local, |merged| {
        plan_released_with_host(merged, actor, host_kind, launch_blocked, host)
    }) {
        Ok(released) => Ok(released),
        Err(error) => {
            // The write failed after the merge decided: keep what Retry needs to decide again.
            local.restore_completed(completed);
            Err(error)
        }
    }
}

/// Save the released launches recorded on `local`: each dispatch, or its task back to ready.
/// A failed save leaves the done and the starts durable; each launch it lost is reported as
/// [`ReleasedStart::Unrecorded`] and `local` reloads from disk.
pub fn save_released(
    store: &crate::store::TaskStore,
    local: &mut DomainState,
    launched: Vec<Released>,
) -> Vec<Released> {
    if launched.is_empty() {
        return launched;
    }
    let recorded = store.reload_merge_save(local);
    let launched = launched
        .into_iter()
        .map(|mut released| {
            if let Err(error) = &recorded {
                released.start = unsaved(released.start, error);
            }
            released
        })
        .collect();
    if recorded.is_err() {
        if let Ok(fresh) = store.load() {
            *local = fresh;
        }
    }
    launched
}

/// What a released launch's outcome means once the save after it failed: the done and the start
/// are durable, the record or the rollback to ready is not. A running agent whose record a
/// restore refused is to be checked or stopped before anything runs again.
pub fn unsaved(start: ReleasedStart, error: &crate::store::StoreError) -> ReleasedStart {
    match start {
        ReleasedStart::Dispatched(result) => {
            let error = match error {
                crate::store::StoreError::Restored => format!("{error}; {RESTORED_LAUNCH_KEPT}"),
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
