//! What a board asks of the runner on another machine ([`super::ExecServer`]).
//!
//! No path, command, prompt or `env` value goes there: a project is named by what the board calls
//! it, and a dispatch by the request that made it. Whatever changes something carries the owner's
//! signature.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::domain::{Dispatch, SignedManifest};
use crate::transport::RpcError;

use super::super::DispatchError;

pub(super) const READY: &str = "launch-ready";
pub(super) const BRANCHES: &str = "branches";
pub(super) const RESOLVE_BASE: &str = "resolve-base";
pub(super) const VALIDATE_BASE: &str = "validate-base";
pub(super) const FIND_AGENT: &str = "find-agent";
pub(super) const INSPECT_CLEANUP: &str = "inspect-cleanup";
pub(super) const PROBE_PR: &str = "probe-pr";
/// These need an approval.
pub(super) const LAUNCH: &str = "launch";
pub(super) const DELIVER: &str = "deliver";
pub(super) const CLEAN: &str = "clean";
pub(super) const MERGE_PR: &str = "merge-pr";
/// These are about a launch that was approved and is not on record yet.
pub(super) const LOOKUP_LAUNCH: &str = "lookup-launch";
/// Sent as a notification: a lost one only leaves a note behind that the next launch ignores.
pub(super) const ACK_LAUNCH: &str = "ack-launch";
pub(super) const UNDO_LAUNCH: &str = "undo-launch";

/// The code for a base that is no branch there.
pub(super) const UNKNOWN_BASE: &str = "unknown-base";

/// Everything [`super::ExecServer`] answers.
pub const METHODS: [&str; 14] = [
    READY,
    BRANCHES,
    RESOLVE_BASE,
    VALIDATE_BASE,
    FIND_AGENT,
    INSPECT_CLEANUP,
    PROBE_PR,
    LAUNCH,
    DELIVER,
    CLEAN,
    MERGE_PR,
    LOOKUP_LAUNCH,
    ACK_LAUNCH,
    UNDO_LAUNCH,
];

/// Every request, with the connection of the runner it is meant for. One that was made for an
/// earlier connection is out of date.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Asked {
    pub(super) link: u64,
    pub(super) ask: Value,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProjectRequest {
    /// What the board calls it.
    pub(super) project: String,
    pub(super) base: Option<String>,
}

/// About a dispatch, by the request that made it.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DispatchRequest {
    pub(super) dispatch: Uuid,
    /// Fetch first. Nothing on the board refreshes the refs there.
    #[serde(default)]
    pub(super) fetch: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ApprovedRequest {
    pub(super) approval: SignedManifest,
    /// The task's own as this is sent. An approval of an earlier one is out of date.
    pub(super) execution_generation: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct LaunchAnswer {
    /// Without the command, which holds the prompt.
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

const ALREADY_LAUNCHING: &str = "already-launching";

/// The codes a refusal keeps on its way back. A newer tsk there may have others.
const CODES: [&str; 21] = [
    "agent-config",
    "approval-stale",
    "approval-used",
    "base-moved",
    "host-failed",
    "needs-git-project",
    "no-default-base",
    "no-host",
    "not-allowed",
    "not-approved",
    "not-confirmed",
    "other-home",
    "other-host",
    "runner-off",
    "stale-link",
    "store-error",
    "unknown-agent",
    UNKNOWN_BASE,
    "unknown-project",
    "unsafe-state-dir",
    "unsupported-platform",
];

/// The codes for an approval that this machine never takes, whatever changes here.
pub(super) const NEVER_TAKEN: [&str; 4] = [
    "approval-stale",
    "approval-used",
    "base-moved",
    "not-approved",
];

/// Goes before the code of what failed once the approval was used up.
const SPENT: &str = "spent:";

/// Whether the approval of a request that was refused with `code` is good for nothing any more.
pub(super) fn is_spent(code: &str) -> bool {
    NEVER_TAKEN.contains(&code) || code.starts_with(SPENT)
}

/// [`refuse`], for what failed once the approval was used up.
pub(super) fn refuse_spent(error: DispatchError) -> RpcError {
    let refused = refuse(error);
    match is_spent(&refused.code) {
        true => refused,
        false => RpcError::new(format!("{SPENT}{}", refused.code), refused.message),
    }
}

pub(super) fn refuse(error: DispatchError) -> RpcError {
    match error {
        DispatchError::AlreadyLaunching => RpcError::new(ALREADY_LAUNCHING, error.to_string()),
        error => RpcError::new(error.code(), error.to_string()),
    }
}

/// The refusal of the machine `name`, as this side's own.
pub(super) fn refused_there(name: &str, error: &RpcError) -> DispatchError {
    let told = error.code.strip_prefix(SPENT).unwrap_or(&error.code);
    if told == ALREADY_LAUNCHING {
        return DispatchError::AlreadyLaunching;
    }
    let code = CODES.iter().find(|code| **code == told);
    DispatchError::Elsewhere {
        code: code.copied().unwrap_or("host-failed"),
        message: format!("{name}: {}", error.message),
    }
}
