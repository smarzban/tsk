//! Where a task's host work runs: on this machine, or on another one.
//!
//! [`super::DispatchHost`] is a machine's own git and terminal host, call by call. An
//! [`EnvironmentExecutor`] is one step up: whole operations (launch, reply, clean) that a
//! machine carries out by itself. [`LocalExecutor`] runs them here, [`RemoteExecutor`] asks
//! another machine, which runs them there through a [`LocalExecutor`] of its own ([`ExecServer`]).
//! The [`ExecutionRouter`] picks one. Whatever changes something there goes with the owner's
//! signature ([`Approver`]).
//!
//! An operation on a dispatch goes to the machine its record names, wherever the task was sent
//! since. A machine that cannot be reached is never taken for one whose agent or worktree is
//! gone.

mod approve;
mod bases;
mod door;
mod link;
mod local;
mod remote;
mod router;
mod server;
mod there;
mod wire;

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::agents::MergeMethod;
use crate::domain::{AgentHost, Dispatch};
use crate::git_base::ResolvedBase;

use super::{
    check::EligibleDispatch,
    claim::{LaunchClaim, LaunchNote},
    pr::PrProbeResult,
    CleanupError, CleanupPlanRow, CleanupPreview, CleanupResult, Delivery, DispatchError,
    FoundAgent, Launched, LeftBehind, MergeError, MergeOutcome, MergeRow, RootPaneError,
};

pub use approve::{Approved, Approver, NotApproved, OwnerApprovals};
pub use bases::{BaseAt, BaseChecks};
pub use door::{hold_door, home_router, RunnerDoors};
pub use link::{Connector, LinkError, Linked};
pub use local::LocalExecutor;
pub use remote::{way_of, RemoteExecutor};
pub use router::ExecutionRouter;
pub use server::{is_under, Confirm, ExecServer, ServedMachine};
pub(super) use there::{look_up, reconcile, AskedLaunch, LaunchAck, Reconciled};
pub use wire::METHODS;

/// A launch request by its number, with what finds its journal on the machine it was sent to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchQuery {
    /// The request. One that is sent twice, or whose answer was lost, launches once.
    pub operation_id: Uuid,
    pub task: Uuid,
    pub number: u64,
    pub title: String,
}

/// A task claimed for a launch, with what an interrupted launch of it left.
pub struct ClaimedLaunch<'a> {
    pub eligible: &'a EligibleDispatch,
    pub base: Option<&'a str>,
    pub claim: LaunchClaim,
    /// Of a launch on the machine this one runs on.
    pub interrupted: Option<LaunchNote>,
    /// The terminal host [`EnvironmentExecutor::ready`] named, for a launch on another machine.
    pub terminal: Option<AgentHost>,
}

/// What became of a launch whose answer was lost.
#[derive(Debug, PartialEq, Eq)]
pub enum FoundLaunch {
    /// It launched the agent.
    Launched(Box<Launched>),
    /// It stopped before its agent started, and its worktree is there. The request is over. The
    /// machine keeps its note of the worktree for the next launch, until the board says that it
    /// has the worktree on record ([`EnvironmentExecutor::ack_launch`]) or takes it back.
    Worktree(Box<Launched>),
    /// It launched nothing and never will.
    Nothing,
}

/// How long whoever sits at a runner has to say that something may be done.
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(120);

/// A message for the agent a start route found running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentMessage {
    pub record: Dispatch,
    /// The agent's name in its host.
    pub agent: String,
    /// The pane the route found it in, and the pane's label when that was read.
    pub pane: String,
    pub label: Option<String>,
    pub text: String,
}

/// A repository's branches.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Branches {
    pub names: Vec<String>,
    /// Its default branch, when it has one.
    pub default: Option<String>,
    /// Why the list may be old.
    pub warning: Option<String>,
}

/// Whole operations on one machine. The project is its directory there, or for another machine what
/// the board calls it: only that machine knows the directory. Each error is that operation's own, so callers treat every
/// machine alike.
pub trait EnvironmentExecutor {
    /// The terminal host a launch in `project` would run in. Refuses what a launch would: no host,
    /// or a project it may not work in.
    fn ready(&mut self, project: &Path) -> Result<AgentHost, DispatchError>;

    /// The branches of `project`, its remote fetched first.
    fn branches(&mut self, project: &Path) -> Result<Branches, String>;
    /// The branch a dispatch of `project` would start from, its remote fetched first.
    fn resolve_base(
        &mut self,
        project: &Path,
        explicit: Option<&str>,
    ) -> Result<ResolvedBase, String>;
    /// Whether `base` is a branch of `project`, refreshing the remote it names first.
    fn validate_base(&mut self, project: &Path, base: &str) -> Result<(), String>;

    /// The agent of the dispatch `record`, and what runs in its pane.
    fn find_agent(
        &mut self,
        record: &Dispatch,
        agent: Option<&str>,
    ) -> Result<FoundAgent, RootPaneError>;
    fn deliver(&mut self, message: &AgentMessage) -> Delivery;

    /// Launch the agent. It stays claimed where it runs until [`Self::ack_launch`] or
    /// [`Self::undo_launch`].
    fn launch(&mut self, launch: ClaimedLaunch<'_>) -> Result<Launched, DispatchError>;
    /// What became of a launch whose answer was lost. Fails while that is not certain.
    fn lookup_launch(&mut self, query: &LaunchQuery) -> Result<FoundLaunch, DispatchError>;
    /// The launch's record is saved.
    fn ack_launch(&mut self, query: &LaunchQuery) -> Result<(), DispatchError>;
    /// Take the launch back, and say what had to stay.
    fn undo_launch(&mut self, query: &LaunchQuery) -> Result<Option<LeftBehind>, DispatchError>;

    fn inspect_cleanup(&mut self, plan: &CleanupPlanRow) -> Result<CleanupPreview, CleanupError>;
    fn clean(&mut self, plan: &CleanupPlanRow) -> Result<CleanupResult, CleanupError>;
    /// Close the workspace of task `number`'s dispatch, whose worktree is gone.
    fn close_workspace(&mut self, record: &Dispatch, number: u64) -> Result<(), String>;

    fn probe_pr(&mut self, project: &Path, record: &Dispatch) -> PrProbeResult;
    fn merge_pr(&mut self, row: &MergeRow, method: MergeMethod)
        -> Result<MergeOutcome, MergeError>;
}
