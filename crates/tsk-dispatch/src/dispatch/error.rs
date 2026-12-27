//! Dispatch result, naming, error types, and user-facing refusal messages.

use serde::{Deserialize, Serialize};

use crate::domain::{AgentHost, Dispatch, HumanStatus};

use super::{claim::LaunchClaim, launch::LaunchUndo, record::KeptState, route::other_host};

pub const NO_ASSIGNEE: &str = "no agent assigned, use tsk edit T<n> --assignee <name>";
/// The board's wording of the same refusal: there `@` assigns, and with no profile it opens nothing.
pub const BOARD_NO_ASSIGNEE: &str = "no agent assigned: press @ or add a profile to config.toml";
pub const NO_HOST: &str = "dispatch works inside Herdr or Rex";
pub const NEEDS_GIT_PROJECT: &str = "dispatch needs a project in a git repo";
pub const UNSUPPORTED_PLATFORM: &str = "dispatch on Windows needs Windows PowerShell";
/// Said once per Windows dispatch whose repository leaves Git's long-path support off.
pub const LONG_PATHS_OFF: &str = "core.longpaths is off, so deep paths in the worktree may fail; enable it with git config --global core.longpaths true";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchResult {
    /// Fetch failures retain cached refs and are visible to the caller.
    pub warning: Option<String>,
    pub number: u64,
    pub title: String,
    pub assignee: String,
    pub record: Dispatch,
    /// The Herdr agent name to apply once the record is saved, or `None` when a relaunch found
    /// an agent already running in the reused pane.
    pub naming: Option<AgentNaming>,
    /// What to take back when the record cannot be saved.
    pub undo: LaunchUndo,
    /// The task's status once the launch was recorded.
    pub status: HumanStatus,
    /// What someone made of the task while its agent launched, which stayed.
    pub kept: Option<KeptState>,
    /// The launch's claim on the task, to clear once its record is saved.
    pub claim: LaunchClaim,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentNaming {
    pub pane_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchError {
    UnknownTask,
    NoAssignee,
    /// Assigned as a person (`you`, or a named person), never promoted to an agent profile.
    AssigneeNotAgent {
        number: u64,
        name: String,
        profile_exists: bool,
    },
    NoHost,
    /// Windows cannot launch here: no Windows PowerShell, or a path the pane's shell would
    /// rewrite.
    UnsupportedPlatform(String),
    /// Windows: the state directory holds a character the pane's shell would expand in the
    /// launch line.
    UnsafeStateDir(String),
    NeedsGitProject,
    DoneTask,
    ArchivedTask,
    SoftDeletedTask,
    AlreadyDispatched(String),
    /// Another launch of the task is under way, here or in another process.
    AlreadyLaunching,
    /// A relaunch of a dispatch another host owns: only that host can relaunch it.
    OtherHost(AgentHost),
    /// The task runs on another machine, which this board has no way to: it has not joined,
    /// it has no checkout of the project, or tsk works with no agents there. The text names it and says which.
    OtherEnvironment(String),
    /// The task's project is only on other machines, on more than one of them, and nothing says
    /// which one it runs on. The text names them and says how to choose.
    AmbiguousEnvironment(String),
    /// The machine the task runs on is out of reach. What it did before is unknown.
    Unreachable(String),
    /// The machine the task runs on refused, by its own code and in its own words.
    Elsewhere {
        code: &'static str,
        message: String,
    },
    UnknownAgent(String),
    UnknownBase(String),
    /// No base was given and the repository's default branch (`origin/HEAD`) is unresolved.
    NoDefaultBase(String),
    AgentConfig(String),
    /// A host (Herdr or Rex), git, or gh call failed (`host-failed`).
    Host(String),
    Store(String),
}

impl DispatchError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownTask => "unknown-task",
            Self::NoAssignee => "no-assignee",
            Self::AssigneeNotAgent { .. } => "assignee-not-agent",
            Self::NoHost => "no-host",
            Self::UnsupportedPlatform(_) => "unsupported-platform",
            Self::UnsafeStateDir(_) => "unsafe-state-dir",
            Self::NeedsGitProject => "needs-git-project",
            Self::DoneTask => "done-task",
            Self::ArchivedTask => "archived-task",
            Self::SoftDeletedTask => "soft-deleted-task",
            Self::AlreadyDispatched(_) | Self::AlreadyLaunching => "already-dispatched",
            Self::OtherHost(_) => "other-host",
            Self::OtherEnvironment(_) => "other-environment",
            Self::AmbiguousEnvironment(_) => "ambiguous-environment",
            Self::Unreachable(_) => "unreachable",
            Self::Elsewhere { code, .. } => code,
            Self::UnknownAgent(_) => "unknown-agent",
            Self::UnknownBase(_) => "unknown-base",
            Self::NoDefaultBase(_) => "no-default-base",
            Self::AgentConfig(_) => "agent-config",
            Self::Host(_) => "host-failed",
            Self::Store(_) => "store-error",
        }
    }

    /// The same refusal with `note` after its reason: what a failed launch left behind.
    pub fn noting(self, note: &str) -> Self {
        let note = |reason: String| format!("{reason}; {note}");
        match self {
            Self::UnsupportedPlatform(reason) => Self::UnsupportedPlatform(note(reason)),
            Self::UnsafeStateDir(reason) => Self::UnsafeStateDir(note(reason)),
            Self::AgentConfig(reason) => Self::AgentConfig(note(reason)),
            Self::Host(reason) => Self::Host(note(reason)),
            Self::Store(reason) => Self::Store(note(reason)),
            Self::OtherEnvironment(reason) => Self::OtherEnvironment(note(reason)),
            Self::AmbiguousEnvironment(reason) => Self::AmbiguousEnvironment(note(reason)),
            Self::Unreachable(reason) => Self::Unreachable(note(reason)),
            Self::Elsewhere { code, message } => Self::Elsewhere {
                code,
                message: note(message),
            },
            other => Self::Host(note(other.to_string())),
        }
    }
}

impl std::fmt::Display for DispatchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownTask => write!(formatter, "task is not on the board"),
            Self::NoAssignee => write!(formatter, "{NO_ASSIGNEE}"),
            Self::AssigneeNotAgent {
                number,
                name,
                profile_exists,
            } => {
                if name == crate::domain::OWNER {
                    write!(formatter, "assigned to you, not an agent profile")
                } else if *profile_exists {
                    write!(
                        formatter,
                        "@{name} is assigned as a person; run tsk edit T{number} --assignee {name} to dispatch the matching profile"
                    )
                } else {
                    write!(formatter, "@{name} is a person, not an agent profile")
                }
            }
            Self::NoHost => write!(formatter, "{NO_HOST}"),
            Self::NeedsGitProject => write!(formatter, "{NEEDS_GIT_PROJECT}"),
            Self::DoneTask => write!(formatter, "completed tasks cannot be dispatched"),
            Self::ArchivedTask => write!(formatter, "archived tasks cannot be dispatched"),
            Self::SoftDeletedTask => write!(formatter, "deleted tasks cannot be dispatched"),
            Self::AlreadyDispatched(path) => write!(
                formatter,
                "already dispatched in {path}, use --again to relaunch"
            ),
            Self::AlreadyLaunching => write!(
                formatter,
                "already being dispatched, wait for that launch to finish"
            ),
            Self::OtherHost(host) => write!(formatter, "{}", other_host(*host, "relaunch it")),
            Self::UnknownAgent(name) => write!(formatter, "unknown agent {name}"),
            Self::UnknownBase(reason)
            | Self::NoDefaultBase(reason)
            | Self::UnsupportedPlatform(reason)
            | Self::UnsafeStateDir(reason)
            | Self::AgentConfig(reason)
            | Self::Host(reason)
            | Self::OtherEnvironment(reason)
            | Self::AmbiguousEnvironment(reason)
            | Self::Unreachable(reason)
            | Self::Elsewhere {
                message: reason, ..
            }
            | Self::Store(reason) => {
                write!(formatter, "{reason}")
            }
        }
    }
}

impl std::error::Error for DispatchError {}
