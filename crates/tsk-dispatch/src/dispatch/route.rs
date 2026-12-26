//! Start routing and live agent checks before status changes or relaunches.

use crate::domain::{AgentHost, Dispatch, DomainState, TargetEnv, Task, TaskScope};

use super::{naming::agent_name, DispatchHost, FoundAgent, HostKind, PaneAgent, RootPaneError};

/// What starting a task does, decided before any status change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartRoute {
    /// A plain status change: the task is unassigned or assigned to a person, its agent is
    /// still running, or the caller is that agent.
    Plain,
    /// Assigned and never dispatched: dispatch it, which starts it.
    Dispatch,
    /// Dispatched before, and the agent is gone: relaunch only when asked.
    AgentGone { assignee: String },
    /// Assigned and never dispatched, but dispatch cannot work here: a plain start that says
    /// why nothing launched ([`launch_unavailable`]).
    NoLaunch { reason: &'static str },
}

/// The no-launch reason when tsk runs outside any host (Herdr or Rex).
pub const NO_LAUNCH_NO_HOST: &str = "outside Herdr or Rex";
/// The no-launch reason for a desk task.
pub const NO_LAUNCH_DESK: &str = "desk task has no repository";

/// Why `action` refuses on a dispatch `host` owns, run from another host.
pub fn other_host(host: AgentHost, action: &str) -> String {
    format!(
        "dispatched in {}; {action} from {}",
        host.label(),
        host.label()
    )
}

/// Whether `record` belongs to a host other than the running one. Outside any host nothing
/// is asked of a host, so no record is another's.
pub fn owned_elsewhere(record: &Dispatch, host_kind: HostKind) -> bool {
    host_kind
        .for_record(record)
        .agent_host()
        .is_some_and(|running| running != record.host)
}

/// Why an assigned task's start cannot launch at all, so it is a plain start instead of a
/// refusal: tsk is outside any host, or the task is on the desk. Every other launch refusal
/// (profile, base, git, Herdr failures) still leaves the task unstarted.
///
/// A task sent to a linked machine launches there, wherever tsk runs. Whether that machine can,
/// and which one it is when nothing says so, is for the launch to find out.
pub fn launch_unavailable(
    state: &DomainState,
    task: &Task,
    host_kind: HostKind,
) -> Option<&'static str> {
    if !host_kind.is_hosted() && state.resolve_target_env(task) == TargetEnv::Local {
        Some(NO_LAUNCH_NO_HOST)
    } else if task.scope == TaskScope::Global {
        Some(NO_LAUNCH_DESK)
    } else {
        None
    }
}

/// The status row (and CLI line) for a start that could not launch.
pub fn no_launch_message(reason: &str) -> String {
    format!("started · no launch: {reason}")
}

/// Route a start of `task` by `actor` (`you`, or the agent profile named by `TSK_AGENT`).
///
/// A dispatched task asks Herdr whether its agent still runs in the workspace's root pane.
/// Uncertainty never launches and never prompts: outside Herdr, or when Herdr cannot answer
/// (any root-pane or agent query failure), the start is plain. A cleaned record, a workspace
/// Herdr reports as not found, or a pane with no agent means the agent is gone.
///
/// The machine the dispatch ran on is asked. One that is out of reach is uncertainty too.
pub fn start_route(
    state: &DomainState,
    task: &Task,
    actor: &str,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> StartRoute {
    start_route_checked(state, task, actor, host_kind, host).0
}

/// What the start route learned about a dispatched task's agent, for reply delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentCheck {
    /// No live dispatched agent was asked about: unassigned, never dispatched, gone, or the
    /// assignee's own start.
    NotChecked,
    /// A live dispatch record, but tsk runs outside any host, so its agent cannot be asked.
    NoHost,
    /// The host reports an agent in the dispatched agent's pane (Herdr: the pane labelled with
    /// its name, else the workspace's root pane), under its live name (`None` when the agent
    /// is unnamed). Whether it is the dispatched agent is checked before anything is sent.
    /// `label` is the pane's label when the lookup that found the pane read one.
    Running {
        pane: String,
        name: Option<String>,
        label: Option<String>,
    },
    /// Herdr could not answer, or the machine the agent runs on is out of reach; the start was
    /// plain.
    Unreachable { reason: String },
    /// The dispatch belongs to another host, which alone can ask after its agent; the start
    /// was plain.
    OtherHost(AgentHost),
}

/// [`start_route`], plus what it learned about the agent, so a caller can deliver to the
/// running agent without asking Herdr again for the route.
pub fn start_route_checked(
    state: &DomainState,
    task: &Task,
    actor: &str,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> (StartRoute, AgentCheck) {
    match route_without_host(state, task, actor, host_kind) {
        KnownRoute::Decided(route, check) => (route, check),
        KnownRoute::AsksHost => ask_after_agent(task, host_kind, host),
    }
}

/// [`start_route_checked`] for a task whose start launches nothing: ask after the agent of its
/// dispatch, on the machine that ran on. Without one there is nobody to ask after.
pub fn ask_after_agent(
    task: &Task,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> (StartRoute, AgentCheck) {
    let plain = (StartRoute::Plain, AgentCheck::NotChecked);
    let (Some(record), Some(assignee)) = (&task.dispatch, task.agent_assignee()) else {
        return plain;
    };
    match record_route(record, assignee, host_kind) {
        KnownRoute::Decided(route, check) => return (route, check),
        KnownRoute::AsksHost => {}
    }
    let agent = task.number.map(|number| agent_name(number, assignee));
    let found = host
        .router()
        .on(record.env.as_ref(), host, host_kind)
        .find_agent(record, agent.as_deref());
    match found {
        Ok(FoundAgent {
            agent: PaneAgent::Absent,
            ..
        })
        | Err(RootPaneError::WorkspaceGone(_)) => (
            StartRoute::AgentGone {
                assignee: assignee.to_string(),
            },
            AgentCheck::NotChecked,
        ),
        Ok(FoundAgent {
            pane,
            label,
            agent: PaneAgent::Present { name },
        }) => (StartRoute::Plain, AgentCheck::Running { pane, name, label }),
        Err(RootPaneError::Failed(reason)) => {
            (StartRoute::Plain, AgentCheck::Unreachable { reason })
        }
    }
}

/// How far the task alone decides its start.
pub(super) enum KnownRoute {
    Decided(StartRoute, AgentCheck),
    /// Dispatched on the running host: only it can say whether the agent still runs. The start
    /// is plain or [`StartRoute::AgentGone`], never a launch.
    AsksHost,
}

/// The part of [`start_route_checked`] that asks no host, so it can run under the store lock.
pub(super) fn route_without_host(
    state: &DomainState,
    task: &Task,
    actor: &str,
    host_kind: HostKind,
) -> KnownRoute {
    let plain = KnownRoute::Decided(StartRoute::Plain, AgentCheck::NotChecked);
    // Unassigned, or assigned to a person (you, or a named one): nothing to launch or ask.
    let Some(assignee) = task.agent_assignee() else {
        return plain;
    };
    // An agent starting its own task never launches another copy of itself.
    if actor == assignee {
        return plain;
    }
    let Some(record) = task.dispatch.as_ref() else {
        let route = match launch_unavailable(state, task, host_kind) {
            Some(reason) => StartRoute::NoLaunch { reason },
            None => StartRoute::Dispatch,
        };
        return KnownRoute::Decided(route, AgentCheck::NotChecked);
    };
    record_route(record, assignee, host_kind)
}

/// How far the record of a dispatch alone decides a start.
fn record_route(record: &Dispatch, assignee: &str, host_kind: HostKind) -> KnownRoute {
    if record.cleaned {
        let route = StartRoute::AgentGone {
            assignee: assignee.to_string(),
        };
        return KnownRoute::Decided(route, AgentCheck::NotChecked);
    }
    if !host_kind.for_record(record).is_hosted() {
        return KnownRoute::Decided(StartRoute::Plain, AgentCheck::NoHost);
    }
    if owned_elsewhere(record, host_kind) {
        return KnownRoute::Decided(StartRoute::Plain, AgentCheck::OtherHost(record.host));
    }
    KnownRoute::AsksHost
}
