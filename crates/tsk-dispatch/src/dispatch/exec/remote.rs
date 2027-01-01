//! Another machine, through the [`super::ExecServer`] it runs for this board.

use std::path::Path;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::Serialize;
use uuid::Uuid;

use crate::agents::MergeMethod;
use crate::domain::{AgentHost, ApprovedAction, Dispatch, EnvId, MergeWay};
use crate::git_base::ResolvedBase;

use super::super::{
    launch::LaunchUndo, pr::mergeable, pr::PrProbeResult, system::REMOVAL_TIMEOUT, CleanupError,
    CleanupPlanRow, CleanupPreview, CleanupRefs, CleanupResult, Delivery, DispatchError,
    FoundAgent, Launched, LeftBehind, MergeError, MergeOutcome, MergeRow, PrLookupError,
    RootPaneError, WorkspaceCleanup, WorkspaceClosed, HERDR_WORKTREE_TIMEOUT,
};
use super::link::{json, CallFailure, LinkError, Linked};
use super::there::LaunchAck;
use super::wire::{self, refused_there, LaunchAnswer, LookupAnswer};
use super::{
    AgentMessage, Approved, BaseWord, Branches, ClaimedLaunch, EnvironmentExecutor,
    ExecutionRouter, FoundLaunch, LaunchQuery, NotListed, CONFIRM_TIMEOUT,
};

/// For one git or terminal host query there.
const QUERY: Duration = Duration::from_secs(60);
/// For a fetch, and gh.
const NETWORK: Duration = Duration::from_secs(180);
/// For a base that someone names, which the launch looks at again.
const BASE: Duration = Duration::from_secs(30);
/// A worktree to make, and as long again twice to take it back: the machine gives up first, so
/// silence means the link.
const LAUNCH: Duration = Duration::from_secs(4 * HERDR_WORKTREE_TIMEOUT.as_secs());
/// A removal and its one retry.
const CLEAN: Duration = Duration::from_secs(3 * REMOVAL_TIMEOUT.as_secs());

/// The longest that anything takes there, with a person who is asked first.
pub(super) const LONGEST: Duration = {
    let work = if LAUNCH.as_secs() > CLEAN.as_secs() {
        LAUNCH
    } else {
        CLEAN
    };
    Duration::from_secs(CONFIRM_TIMEOUT.as_secs() + work.as_secs())
};

/// What there is to say of another machine where nothing leads to one: Home reaches its runners.
const NO_WAY: &str = "that is on another machine, which only the board's own machine can reach";

#[derive(Clone)]
pub struct RemoteExecutor {
    router: ExecutionRouter,
    env: EnvId,
}

impl RemoteExecutor {
    pub(super) fn new(router: ExecutionRouter, env: EnvId) -> Self {
        Self { router, env }
    }

    pub(super) fn env(&self) -> &EnvId {
        &self.env
    }

    /// The branches of `project` there, its remote fetched first.
    pub fn branches(&self, project: &Path) -> Result<Branches, NotListed> {
        self.ask(wire::BRANCHES, named(project, None), NETWORK)
            .map_err(|failure| match failure {
                CallFailure::Refused { .. } => NotListed::Refused(failure.message()),
                _ => NotListed::Nobody(failure.message()),
            })
    }

    /// The branch a dispatch of `project` there would start from, its remote fetched first.
    pub fn resolve_base(
        &self,
        project: &Path,
        explicit: Option<&str>,
    ) -> Result<ResolvedBase, String> {
        self.ask(wire::RESOLVE_BASE, named(project, explicit), NETWORK)
            .map_err(|failure| failure.message())
    }

    /// Whether `base` is a branch of `project` there, with the remote that it names fetched first.
    /// It holds up whoever types, so it gives up on a machine that takes long.
    pub fn knows_base(&self, project: &Path, base: &str) -> BaseWord {
        match self.ask(wire::VALIDATE_BASE, named(project, Some(base)), BASE) {
            Ok(()) => BaseWord::Known,
            Err(CallFailure::Refused { name, error }) if error.code == wire::UNKNOWN_BASE => {
                BaseWord::Unknown(format!("{name}: {}", error.message))
            }
            Err(_) => BaseWord::Nobody,
        }
    }

    pub(super) fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        ask: impl Serialize,
        timeout: Duration,
    ) -> Result<(T, std::sync::Arc<Linked>), CallFailure> {
        let Some((links, waits)) = self.router.links() else {
            return Err(CallFailure::NotSent(LinkError::NotSetUp(NO_WAY.into())));
        };
        links.call(&self.env, waits, method, json(ask), timeout)
    }

    pub(super) fn ask<T: DeserializeOwned>(
        &self,
        method: &str,
        ask: impl Serialize,
        timeout: Duration,
    ) -> Result<T, CallFailure> {
        self.call(method, ask, timeout).map(|(answer, _)| answer)
    }

    /// The owner's word for `action`, on `task` or on the one that has the dispatch it is about.
    pub(super) fn approve(
        &self,
        task: Option<Uuid>,
        action: ApprovedAction,
        in_person: bool,
    ) -> Result<Approved, DispatchError> {
        let approver = self.router.approver();
        let approver = approver.ok_or_else(|| DispatchError::OtherEnvironment(NO_WAY.into()))?;
        Ok(approver.approve(task, action, in_person)?)
    }

    /// Ask for `action` with the owner's word for it.
    fn ask_approved<T: DeserializeOwned>(
        &self,
        method: &str,
        action: ApprovedAction,
        timeout: Duration,
    ) -> Result<(T, Approved), DispatchError> {
        let approved = self.approve(None, action, true)?;
        let request = approved_request(&approved);
        match self.ask(method, request, CONFIRM_TIMEOUT + timeout) {
            Ok(answer) => Ok((answer, approved)),
            Err(failure) => {
                self.give_up(&approved, &failure);
                Err(Self::dispatch_error(failure))
            }
        }
    }

    /// [`Self::ask_approved`] for what may fail there. The approval is used up by then, so the owner
    /// is asked for another.
    fn ask_done<T: DeserializeOwned, E: DeserializeOwned>(
        &self,
        method: &str,
        action: ApprovedAction,
        timeout: Duration,
    ) -> Result<Result<T, E>, DispatchError> {
        let (done, approved) = self.ask_approved::<Result<T, E>>(method, action, timeout)?;
        if done.is_err() {
            self.request_is_over(approved.manifest.task_id, approved.manifest.operation_id);
        }
        Ok(done)
    }

    /// Forget `approved` when the machine will never take it.
    pub(super) fn give_up(&self, approved: &Approved, failure: &CallFailure) {
        let CallFailure::Refused { error, .. } = failure else {
            return;
        };
        if let Some(approver) = self.router.approver() {
            if wire::is_spent(&error.code) {
                approver.is_over(approved.manifest.task_id, approved.manifest.operation_id);
            }
        }
    }

    /// The request `operation` is over. An approval that was for it is no good any more.
    pub(in crate::dispatch) fn request_is_over(&self, task: Uuid, operation: Uuid) {
        if let Some(approver) = self.router.approver() {
            approver.is_over(task, operation);
        }
    }

    /// Nothing certain is known of what the machine did.
    pub(super) fn dispatch_error(failure: CallFailure) -> DispatchError {
        match failure {
            CallFailure::NotSent(LinkError::NotSetUp(reason)) => {
                DispatchError::OtherEnvironment(reason)
            }
            CallFailure::NotSent(LinkError::Unreachable(reason))
            | CallFailure::Uncertain(reason) => DispatchError::Unreachable(reason),
            CallFailure::Refused { name, error } => refused_there(&name, &error),
        }
    }

    /// `record` as the machine it ran on says it, with where it ran.
    pub(super) fn launched(
        &self,
        query: &LaunchQuery,
        answer: LaunchAnswer,
        linked: &Linked,
    ) -> Launched {
        let ack = LaunchAck::new(linked, query.operation_id);
        Launched {
            record: Dispatch {
                env: Some(self.env.clone()),
                operation_id: Some(query.operation_id),
                ..answer.record
            },
            // The machine names its own agents.
            naming: None,
            warning: answer.warning,
            undo: LaunchUndo::there(self.env.clone(), query.clone()),
            claim: super::super::claim::LaunchClaim::default().answering(ack),
        }
    }
}

pub(super) fn approved_request(approved: &Approved) -> wire::ApprovedRequest {
    wire::ApprovedRequest {
        approval: approved.signed.clone(),
        execution_generation: approved.execution_generation,
    }
}

/// What the dispatch `record` is called where it runs.
pub(super) fn dispatch_of(record: &Dispatch) -> Result<Uuid, String> {
    record.operation_id.ok_or_else(|| {
        "that dispatch is from before machines asked for approvals, and nothing on this board can reach it".into()
    })
}

fn about(record: &Dispatch, fetch: bool) -> Result<wire::DispatchRequest, String> {
    let dispatch = dispatch_of(record)?;
    Ok(wire::DispatchRequest { dispatch, fetch })
}

impl EnvironmentExecutor for RemoteExecutor {
    fn ready(&mut self, project: &Path) -> Result<AgentHost, DispatchError> {
        self.ask(wire::READY, named(project, None), QUERY)
            .map_err(Self::dispatch_error)
    }

    fn find_agent(
        &mut self,
        record: &Dispatch,
        _agent: Option<&str>,
    ) -> Result<FoundAgent, RootPaneError> {
        let request = about(record, false).map_err(RootPaneError::Failed)?;
        self.ask::<Result<_, _>>(wire::FIND_AGENT, request, QUERY)
            // Only the machine itself says that an agent is gone.
            .unwrap_or_else(|failure| Err(RootPaneError::Failed(failure.message())))
    }

    fn deliver(&mut self, message: &AgentMessage) -> Delivery {
        let dispatch = match dispatch_of(&message.record) {
            Ok(dispatch) => dispatch,
            Err(reason) => return Delivery::Refused(reason),
        };
        let text = message.text.clone();
        let action = ApprovedAction::Deliver { dispatch, text };
        match self.ask_approved(wire::DELIVER, action, QUERY) {
            Ok((delivery, _)) => delivery,
            Err(DispatchError::Unreachable(reason)) => Delivery::Unreachable(reason),
            Err(refused) => Delivery::Refused(refused.to_string()),
        }
    }

    fn launch(&mut self, launch: ClaimedLaunch<'_>) -> Result<Launched, DispatchError> {
        super::there::launch_remotely(self, launch, CONFIRM_TIMEOUT + LAUNCH)
    }

    fn lookup_launch(&mut self, query: &LaunchQuery) -> Result<FoundLaunch, DispatchError> {
        let (answer, linked) = self
            .call::<LookupAnswer>(wire::LOOKUP_LAUNCH, query.operation_id, NETWORK)
            .map_err(Self::dispatch_error)?;
        let launched = |answer| Box::new(self.launched(query, answer, &linked));
        Ok(match answer {
            LookupAnswer::Launched(answer) => FoundLaunch::Launched(launched(answer)),
            LookupAnswer::Worktree(answer) => FoundLaunch::Worktree(launched(answer)),
            LookupAnswer::Nothing => FoundLaunch::Nothing,
        })
    }

    fn undo_launch(&mut self, query: &LaunchQuery) -> Result<Option<LeftBehind>, DispatchError> {
        self.ask(wire::UNDO_LAUNCH, query.operation_id, LAUNCH)
            .map_err(Self::dispatch_error)
    }

    fn inspect_cleanup(&mut self, plan: &CleanupPlanRow) -> Result<CleanupPreview, CleanupError> {
        // A fetch takes longer than the event loop waits, so a look from there goes without.
        let waits = self.router.links().is_some_and(|(_, waits)| waits);
        let fetch = waits && plan.refs == CleanupRefs::Fetch;
        let request = about(&plan.record, fetch).map_err(CleanupError::Host)?;
        let inspection = self
            .ask::<Result<_, CleanupError>>(wire::INSPECT_CLEANUP, request, NETWORK)
            .map_err(|failure| CleanupError::Host(failure.message()))??;
        Ok(CleanupPreview {
            number: plan.number,
            title: plan.title.clone(),
            project: plan.project.clone(),
            record: plan.record.clone(),
            inspection,
        })
    }

    fn clean(&mut self, plan: &CleanupPlanRow) -> Result<CleanupResult, CleanupError> {
        let dispatch = dispatch_of(&plan.record).map_err(CleanupError::Host)?;
        let action = ApprovedAction::Clean { dispatch };
        self.ask_done(wire::CLEAN, action, CLEAN)
            .map_err(|error| CleanupError::Host(error.to_string()))?
    }

    /// A cleanup there, which finds that the worktree is gone and closes what it left open.
    fn close_workspace(
        &mut self,
        record: &Dispatch,
        _number: u64,
    ) -> Result<WorkspaceClosed, String> {
        let action = ApprovedAction::Clean {
            dispatch: dispatch_of(record)?,
        };
        let cleaned: Result<CleanupResult, CleanupError> = self
            .ask_done(wire::CLEAN, action, CLEAN)
            .map_err(|error| error.to_string())?;
        closed_there(cleaned.map_err(|error| error.to_string())?)
    }

    fn probe_pr(&mut self, _project: &Path, record: &Dispatch) -> PrProbeResult {
        about(record, false)
            .and_then(|request| {
                self.ask(wire::PROBE_PR, request, NETWORK)
                    .map_err(|failure| failure.message())
            })
            .unwrap_or_else(|reason| PrProbeResult {
                lookup: Err(PrLookupError::Failed(reason)),
                tip: None,
            })
    }

    fn merge_pr(
        &mut self,
        row: &MergeRow,
        method: MergeMethod,
    ) -> Result<MergeOutcome, MergeError> {
        let dispatch = dispatch_of(&row.record).map_err(MergeError::Failed)?;
        let found = self.probe_pr(&row.project, &row.record);
        let pr = mergeable(&found.lookup, &row.record).map_err(MergeError::Refused)?;
        let action = ApprovedAction::MergePr {
            dispatch,
            pr: pr.number,
            head: pr.head_oid.clone(),
            way: way_of(method),
        };
        self.ask_done(wire::MERGE_PR, action, NETWORK)
            .map_err(|error| MergeError::Failed(error.to_string()))?
    }
}

/// How `method` is said in an approval.
pub fn way_of(method: MergeMethod) -> MergeWay {
    match method {
        MergeMethod::Merge => MergeWay::Merge,
        MergeMethod::Squash => MergeWay::Squash,
        MergeMethod::Rebase => MergeWay::Rebase,
    }
}

fn named(project: &Path, base: Option<&str>) -> wire::ProjectRequest {
    wire::ProjectRequest {
        project: project.to_string_lossy().into_owned(),
        base: base.map(str::to_string),
    }
}

/// What a cleanup there closed, for a dispatch whose worktree is gone. A tab that was closed before
/// is [`WorkspaceCleanup::Missing`], as on this machine: nothing was closed now.
fn closed_there(cleaned: CleanupResult) -> Result<WorkspaceClosed, String> {
    match (cleaned.workspace, cleaned.workspace_warning) {
        (WorkspaceCleanup::Kept, Some(warning)) => Err(warning),
        (workspace, left) => Ok(WorkspaceClosed {
            closed: workspace != WorkspaceCleanup::Missing,
            left,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{BranchCleanup, WorktreeCleanup};
    use super::*;

    #[test]
    fn a_cleanup_there_says_what_it_closed_and_what_it_left_open() {
        let cleaned = |workspace, workspace_warning: Option<&str>, warning: Option<&str>| {
            closed_there(CleanupResult {
                warning: warning.map(str::to_string),
                workspace_warning: workspace_warning.map(str::to_string),
                branch_reason: None,
                remote: None,
                number: 1,
                title: String::new(),
                worktree_path: String::new(),
                branch_name: String::new(),
                base: None,
                workspace_id: String::new(),
                worktree: WorktreeCleanup::Missing,
                branch: BranchCleanup::Kept,
                workspace,
            })
        };
        let closed = |closed, left: Option<&str>| {
            Ok(WorkspaceClosed {
                closed,
                left: left.map(str::to_string),
            })
        };
        use WorkspaceCleanup::{Kept, Missing, Removed};
        assert_eq!(cleaned(Removed, None, None), closed(true, None));
        assert_eq!(cleaned(Missing, None, None), closed(false, None));
        // A fetch that failed says nothing about what is open.
        for fetch in [None, Some("fetch timed out")] {
            let left = Some("left r1");
            assert_eq!(cleaned(Removed, left, fetch), closed(true, left));
            assert_eq!(cleaned(Missing, left, fetch), closed(false, left));
            assert_eq!(cleaned(Removed, None, fetch), closed(true, None));
            assert_eq!(cleaned(Kept, Some("busy"), fetch), Err("busy".into()));
        }
    }
}
