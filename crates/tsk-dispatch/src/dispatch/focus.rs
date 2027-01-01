//! Bring the pane of a dispatched task's running agent to the front. Nothing on the task changes.

use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::domain::{AgentHost, Dispatch, Task};

use super::{
    naming::agent_name,
    reply::path_within,
    route::{other_host, owned_elsewhere},
    DispatchHost, FoundAgent, HostKind, PaneAgent, RootPaneError,
};

/// Why a joined device's board goes to no agent.
pub const FOCUS_ELSEWHERE: &str = "go to an agent only on the board's own machine";

/// Why no agent came to the front. Nothing changed on the task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusError {
    UnknownTask,
    SoftDeleted,
    NotDispatched,
    Cleaned,
    OtherMachine,
    /// The dispatch belongs to another host than the one tsk runs in.
    OtherHost(AgentHost),
    /// tsk runs in no host at all.
    NoHost(AgentHost),
    AgentGone,
    /// Something runs where the agent was, and nothing says that it is the agent.
    Unconfirmed(String),
    Host(String),
    Store(String),
}

impl FocusError {
    /// The stable code `tsk focus` refuses with.
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownTask => "unknown-task",
            Self::SoftDeleted => "soft-deleted-task",
            Self::NotDispatched => "not-dispatched",
            Self::Cleaned => "already-cleaned",
            Self::OtherMachine => "other-machine",
            Self::OtherHost(_) => "other-host",
            Self::NoHost(_) => "no-host",
            Self::AgentGone => "agent-gone",
            Self::Unconfirmed(_) => "agent-unconfirmed",
            Self::Host(_) => "host-failed",
            Self::Store(_) => "store-error",
        }
    }

    /// The line for the task called `task`, such as `T12`.
    pub fn message(&self, task: &str) -> String {
        match self {
            Self::UnknownTask => format!("{task} is not on the board"),
            Self::SoftDeleted => format!("{task} is deleted"),
            Self::NotDispatched => format!("{task} has no dispatch, so no agent to go to"),
            Self::Cleaned => format!("{task}'s dispatch was cleaned up"),
            Self::OtherMachine => format!("{task}'s agent is on another machine"),
            Self::OtherHost(host) => other_host(*host, "go to its agent"),
            Self::NoHost(host) => {
                let host = host.label();
                format!("{task}'s agent is in {host}: go to it from a {host} pane")
            }
            Self::AgentGone => format!("{task}'s agent is not running"),
            Self::Unconfirmed(found) => {
                format!("cannot tell which pane is {task}'s agent: {found}")
            }
            Self::Host(reason) | Self::Store(reason) => reason.clone(),
        }
    }
}

impl From<RootPaneError> for FocusError {
    fn from(error: RootPaneError) -> Self {
        match error {
            RootPaneError::WorkspaceGone(_) => Self::AgentGone,
            RootPaneError::Failed(reason) => Self::Host(reason),
        }
    }
}

/// Whose agent to go to, handed to [`DispatchHost::begin_focus`].
#[derive(Debug, Clone)]
pub struct FocusRequest {
    pub number: u64,
    /// The dispatch as recorded.
    record: Dispatch,
    /// The name the agent was launched under.
    agent: String,
}

impl FocusRequest {
    /// Refuse what the task and the host kind alone rule out: the host is not asked.
    pub fn new(task: &Task, host_kind: HostKind) -> Result<Self, FocusError> {
        if task.soft_deleted {
            return Err(FocusError::SoftDeleted);
        }
        let record = task.dispatch.as_ref().ok_or(FocusError::NotDispatched)?;
        if record.cleaned {
            return Err(FocusError::Cleaned);
        }
        if record.env.is_some() {
            return Err(FocusError::OtherMachine);
        }
        if owned_elsewhere(record, host_kind) {
            return Err(FocusError::OtherHost(record.host));
        }
        if !host_kind.is_hosted() {
            return Err(FocusError::NoHost(record.host));
        }
        let number = task.number.ok_or(FocusError::NotDispatched)?;
        let launched = task.dispatched_agent();
        if launched.is_empty() {
            let why = "the task no longer says which agent was launched";
            return Err(FocusError::Unconfirmed(why.into()));
        }
        Ok(Self {
            number,
            record: record.clone(),
            agent: agent_name(number, launched),
        })
    }
}

/// What the person sees once a pane has the focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneFocus {
    Shown,
    /// It has the focus in another Rex session, which the app did not bring to the front.
    OtherSession,
    /// It has the focus, but the host did not say which session tsk is in.
    Unknown,
}

impl PaneFocus {
    /// Its name in `tsk focus --json`.
    pub fn word(self) -> &'static str {
        match self {
            Self::Shown => "shown",
            Self::OtherSession => "other-session",
            Self::Unknown => "unknown",
        }
    }

    pub fn message(self, number: u64) -> String {
        match self {
            Self::Shown => format!("went to T{number}'s agent"),
            // Short enough for a status row of 80 columns.
            Self::OtherSession => {
                format!("T{number}'s agent is in another Rex session: switch to that session")
            }
            Self::Unknown => {
                format!("T{number}'s agent has the focus, but its session may not be the one shown")
            }
        }
    }
}

/// Handle for a focus on its way off the board's event loop.
#[derive(Debug, Clone, Default)]
pub struct FocusJob(Arc<Mutex<Option<Result<PaneFocus, FocusError>>>>);

impl FocusJob {
    pub fn finish(&self, result: Result<PaneFocus, FocusError>) {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
    }

    pub fn take(&self) -> Option<Result<PaneFocus, FocusError>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }
}

/// Find the agent's pane and focus it.
pub fn focus_agent_with_host(
    request: &FocusRequest,
    host: &mut impl DispatchHost,
) -> Result<PaneFocus, FocusError> {
    let found = host.agent_to_focus(&request.record, &request.agent)?;
    if request.record.host == AgentHost::Herdr {
        confirm_herdr_agent(request, &found, host)?;
    } else if found.agent == PaneAgent::Absent {
        return Err(FocusError::AgentGone);
    }
    host.focus_pane(&found.pane).map_err(FocusError::Host)
}

/// Rex finds a pane by its label alone. Herdr falls back to the workspace's first pane, so the
/// pane counts only as a reply counts it: by the agent's name or, once a server restart took that
/// away, by the pane's label and a place in the worktree.
fn confirm_herdr_agent(
    request: &FocusRequest,
    found: &FoundAgent,
    host: &mut impl DispatchHost,
) -> Result<(), FocusError> {
    match &found.agent {
        PaneAgent::Absent => Err(FocusError::AgentGone),
        PaneAgent::Present { name: Some(name) } if *name == request.agent => Ok(()),
        PaneAgent::Present { name: Some(name) } => Err(FocusError::Unconfirmed(format!(
            "pane {} runs {name}",
            found.pane
        ))),
        PaneAgent::Present { name: None } => {
            let anchor = host.pane_anchor(&found.pane).map_err(FocusError::Host)?;
            let inside = anchor.cwd.is_some_and(|cwd| {
                path_within(Path::new(&cwd), Path::new(&request.record.worktree))
            });
            if inside && anchor.label.as_deref() == Some(request.agent.as_str()) {
                return Ok(());
            }
            Err(FocusError::Unconfirmed(format!(
                "pane {} runs an agent without a name",
                found.pane
            )))
        }
    }
}
