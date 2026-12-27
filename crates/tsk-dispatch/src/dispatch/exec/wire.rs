//! What a board asks of the [`super::ExecServer`] on another machine for its dispatches there.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::agents::MergeMethod;
use crate::domain::{AgentHost, Dispatch, Task};
use crate::transport::RpcError;

use super::super::{CleanupPlanRow, DispatchError, MergeRow};
use super::LaunchQuery;

pub(super) const READY: &str = "launch-ready";
pub(super) const BRANCHES: &str = "branches";
pub(super) const RESOLVE_BASE: &str = "resolve-base";
pub(super) const VALIDATE_BASE: &str = "validate-base";
pub(super) const FIND_AGENT: &str = "find-agent";
pub(super) const DELIVER: &str = "deliver";
pub(super) const LAUNCH: &str = "launch";
pub(super) const LOOKUP_LAUNCH: &str = "lookup-launch";
/// Sent as a notification: a lost one only leaves a note behind that the next launch ignores.
pub(super) const ACK_LAUNCH: &str = "ack-launch";
pub(super) const UNDO_LAUNCH: &str = "undo-launch";
pub(super) const INSPECT_CLEANUP: &str = "inspect-cleanup";
pub(super) const CLEAN: &str = "clean";
pub(super) const CLOSE_WORKSPACE: &str = "close-workspace";
pub(super) const PROBE_PR: &str = "probe-pr";
pub(super) const MERGE_PR: &str = "merge-pr";

/// Everything [`super::ExecServer`] answers.
pub const METHODS: [&str; 15] = [
    READY,
    BRANCHES,
    RESOLVE_BASE,
    VALIDATE_BASE,
    FIND_AGENT,
    DELIVER,
    LAUNCH,
    LOOKUP_LAUNCH,
    ACK_LAUNCH,
    UNDO_LAUNCH,
    INSPECT_CLEANUP,
    CLEAN,
    CLOSE_WORKSPACE,
    PROBE_PR,
    MERGE_PR,
];

#[derive(Serialize, Deserialize)]
pub(super) struct ReadyRequest {
    pub(super) project: PathBuf,
    pub(super) host: Option<AgentHost>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct BaseRequest {
    pub(super) project: PathBuf,
    pub(super) base: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct AgentRequest {
    pub(super) record: Dispatch,
    pub(super) agent: Option<String>,
}

/// A launch, in the words of the board. How to run the agent (its command, its environment, the
/// prompt, where worktrees go) is the other machine's own `config.toml`: none of it is sent.
#[derive(Serialize, Deserialize)]
pub(super) struct LaunchRequest {
    pub(super) query: LaunchQuery,
    /// The task, without what happened to it so far but the dispatch this relaunches.
    pub(super) task: Task,
    pub(super) assignee: String,
    pub(super) project: PathBuf,
    pub(super) base: Option<String>,
    pub(super) again: bool,
    /// The host the board wants it on.
    pub(super) host: Option<AgentHost>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct LaunchAnswer {
    pub(super) record: Dispatch,
    pub(super) warning: Option<String>,
}

/// What became of a launch, as [`super::FoundLaunch`] says it on the board.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum LookupAnswer {
    Launched(LaunchAnswer),
    Worktree(LaunchAnswer),
    Nothing,
}

#[derive(Serialize, Deserialize)]
pub(super) struct CleanupRequest {
    pub(super) task: uuid::Uuid,
    pub(super) number: u64,
    pub(super) title: String,
    pub(super) project: PathBuf,
    pub(super) record: Dispatch,
    /// Fetch first. Nothing on the board refreshes the refs there.
    pub(super) fetch: bool,
}

impl CleanupRequest {
    pub(super) fn new(plan: &CleanupPlanRow, fetch: bool) -> Self {
        Self {
            task: plan.task_id,
            number: plan.number,
            title: plan.title.clone(),
            project: plan.project.clone(),
            record: plan.record.clone(),
            fetch,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct WorkspaceRequest {
    pub(super) record: Dispatch,
    pub(super) number: u64,
}

#[derive(Serialize, Deserialize)]
pub(super) struct PrRequest {
    pub(super) project: PathBuf,
    pub(super) record: Dispatch,
}

#[derive(Serialize, Deserialize)]
pub(super) struct MergeRequest {
    pub(super) task: uuid::Uuid,
    pub(super) number: u64,
    pub(super) project: PathBuf,
    pub(super) record: Dispatch,
    pub(super) method: MergeMethod,
}

impl MergeRequest {
    pub(super) fn new(row: &MergeRow, method: MergeMethod) -> Self {
        Self {
            task: row.task_id,
            number: row.number,
            project: row.project.clone(),
            record: row.record.clone(),
            method,
        }
    }
}

const ALREADY_LAUNCHING: &str = "already-launching";

/// The codes a refusal keeps on its way back. A newer tsk there may have others.
const CODES: [&str; 13] = [
    "agent-config",
    "host-failed",
    "needs-git-project",
    "no-default-base",
    "no-host",
    "not-allowed",
    "other-home",
    "other-host",
    "store-error",
    "unknown-agent",
    "unknown-base",
    "unsafe-state-dir",
    "unsupported-platform",
];

pub(super) fn refuse(error: DispatchError) -> RpcError {
    match error {
        DispatchError::AlreadyLaunching => RpcError::new(ALREADY_LAUNCHING, error.to_string()),
        error => RpcError::new(error.code(), error.to_string()),
    }
}

/// The refusal of the machine `name`, as this side's own.
pub(super) fn refused_there(name: &str, error: &RpcError) -> DispatchError {
    if error.code == ALREADY_LAUNCHING {
        return DispatchError::AlreadyLaunching;
    }
    let code = CODES.iter().find(|code| **code == error.code);
    DispatchError::Elsewhere {
        code: code.copied().unwrap_or("host-failed"),
        message: format!("{name}: {}", error.message),
    }
}
