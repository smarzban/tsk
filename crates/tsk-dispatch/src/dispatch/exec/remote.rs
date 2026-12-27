//! Another machine, through the [`super::ExecServer`] it runs for this board.

use std::path::Path;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use crate::agents::MergeMethod;
use crate::domain::{AgentHost, Dispatch, EnvId};
use crate::git_base::ResolvedBase;

use super::super::{
    launch::LaunchUndo, pr::PrProbeResult, system::REMOVAL_TIMEOUT, CleanupError, CleanupPlanRow,
    CleanupPreview, CleanupResult, Delivery, DispatchError, FoundAgent, Launched, LeftBehind,
    MergeError, MergeOutcome, MergeRow, PrLookupError, RootPaneError, HERDR_WORKTREE_TIMEOUT,
};
use super::link::{json, CallFailure, LinkError, Linked};
use super::there::LaunchAck;
use super::wire::{self, refused_there, LaunchAnswer, LookupAnswer};
use super::{
    AgentMessage, Branches, ClaimedLaunch, EnvironmentExecutor, ExecutionRouter, FoundLaunch,
    LaunchQuery,
};

/// For one git or terminal host query there.
const QUERY: Duration = Duration::from_secs(60);
/// For a fetch, and gh.
const NETWORK: Duration = Duration::from_secs(180);
/// A worktree to make, and as long again twice to take it back: the machine gives up first, so
/// silence means the link.
const LAUNCH: Duration = Duration::from_secs(4 * HERDR_WORKTREE_TIMEOUT.as_secs());
/// A removal and its one retry.
const CLEAN: Duration = Duration::from_secs(3 * REMOVAL_TIMEOUT.as_secs());

/// What there is to say of any other machine without a way to it.
const NO_LINKS: &str = "that is on another machine, and tsk works with agents only on its own";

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

    pub(super) fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        params: impl FnOnce(&Linked) -> Value,
        timeout: Duration,
    ) -> Result<(T, std::sync::Arc<Linked>), CallFailure> {
        let Some((links, waits)) = self.router.links() else {
            return Err(CallFailure::NotSent(LinkError::NotSetUp(NO_LINKS.into())));
        };
        links.call(&self.env, waits, method, params, timeout)
    }

    fn ask<T: DeserializeOwned>(
        &self,
        method: &str,
        params: impl Serialize,
        timeout: Duration,
    ) -> Result<T, CallFailure> {
        self.call(method, |_| json(params), timeout)
            .map(|(answer, _)| answer)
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

    fn cleanup_error(failure: CallFailure) -> CleanupError {
        CleanupError::Host(failure.message())
    }

    /// `record` as the machine it ran on says it, with where it ran.
    pub(super) fn launched(
        &self,
        query: &LaunchQuery,
        answer: LaunchAnswer,
        linked: &Linked,
    ) -> Launched {
        let ack = LaunchAck::new(linked.connection.peer().clone(), query.clone());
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

impl EnvironmentExecutor for RemoteExecutor {
    fn ready(
        &mut self,
        project: &Path,
        wanted: Option<AgentHost>,
    ) -> Result<AgentHost, DispatchError> {
        let project = project.to_path_buf();
        let request = |linked: &Linked| {
            json(wire::ReadyRequest {
                project,
                host: wanted.or(linked.host),
            })
        };
        self.call(wire::READY, request, QUERY)
            .map(|(host, _)| host)
            .map_err(Self::dispatch_error)
    }

    fn branches(&mut self, project: &Path) -> Result<Branches, String> {
        self.ask(wire::BRANCHES, base_request(project, None), NETWORK)
            .map_err(|failure| failure.message())
    }

    fn resolve_base(
        &mut self,
        project: &Path,
        explicit: Option<&str>,
    ) -> Result<ResolvedBase, String> {
        self.ask(wire::RESOLVE_BASE, base_request(project, explicit), QUERY)
            .map_err(|failure| failure.message())
    }

    fn validate_base(&mut self, project: &Path, base: &str) -> Result<(), String> {
        self.ask(
            wire::VALIDATE_BASE,
            base_request(project, Some(base)),
            NETWORK,
        )
        .map_err(|failure| failure.message())
    }

    fn find_agent(
        &mut self,
        record: &Dispatch,
        agent: Option<&str>,
    ) -> Result<FoundAgent, RootPaneError> {
        let request = wire::AgentRequest {
            record: record.clone(),
            agent: agent.map(str::to_string),
        };
        self.ask::<Result<_, _>>(wire::FIND_AGENT, request, QUERY)
            // Only the machine itself says that an agent is gone.
            .unwrap_or_else(|failure| Err(RootPaneError::Failed(failure.message())))
    }

    fn deliver(&mut self, message: &AgentMessage) -> Delivery {
        self.ask(wire::DELIVER, message, QUERY)
            .unwrap_or_else(|failure| Delivery::Unreachable(failure.message()))
    }

    fn launch(&mut self, launch: ClaimedLaunch<'_>) -> Result<Launched, DispatchError> {
        super::there::launch_remotely(self, launch, LAUNCH)
    }

    fn lookup_launch(&mut self, query: &LaunchQuery) -> Result<FoundLaunch, DispatchError> {
        let (answer, linked) = self
            .call::<LookupAnswer>(wire::LOOKUP_LAUNCH, |_| json(query), NETWORK)
            .map_err(Self::dispatch_error)?;
        let launched = |answer| Box::new(self.launched(query, answer, &linked));
        Ok(match answer {
            LookupAnswer::Launched(answer) => FoundLaunch::Launched(launched(answer)),
            LookupAnswer::Worktree(answer) => FoundLaunch::Worktree(launched(answer)),
            LookupAnswer::Nothing => FoundLaunch::Nothing,
        })
    }

    fn ack_launch(&mut self, query: &LaunchQuery) -> Result<(), DispatchError> {
        self.ask(wire::ACK_LAUNCH, query, QUERY)
            .map_err(Self::dispatch_error)
    }

    fn undo_launch(&mut self, query: &LaunchQuery) -> Result<Option<LeftBehind>, DispatchError> {
        self.ask(wire::UNDO_LAUNCH, query, LAUNCH)
            .map_err(Self::dispatch_error)
    }

    fn inspect_cleanup(&mut self, plan: &CleanupPlanRow) -> Result<CleanupPreview, CleanupError> {
        // A fetch takes longer than the event loop waits, so a look from there goes without.
        let waits = self.router.links().is_some_and(|(_, waits)| waits);
        let request = wire::CleanupRequest::new(plan, waits);
        let inspection = self
            .ask::<Result<_, CleanupError>>(wire::INSPECT_CLEANUP, request, NETWORK)
            .map_err(Self::cleanup_error)??;
        Ok(CleanupPreview {
            number: plan.number,
            title: plan.title.clone(),
            project: plan.project.clone(),
            record: plan.record.clone(),
            inspection,
        })
    }

    fn clean(&mut self, plan: &CleanupPlanRow) -> Result<CleanupResult, CleanupError> {
        self.ask::<Result<_, _>>(wire::CLEAN, wire::CleanupRequest::new(plan, true), CLEAN)
            .map_err(Self::cleanup_error)?
    }

    fn close_workspace(&mut self, record: &Dispatch, number: u64) -> Result<(), String> {
        let request = wire::WorkspaceRequest {
            record: record.clone(),
            number,
        };
        self.ask(wire::CLOSE_WORKSPACE, request, QUERY)
            .map_err(|failure| failure.message())
    }

    fn probe_pr(&mut self, project: &Path, record: &Dispatch) -> PrProbeResult {
        let request = wire::PrRequest {
            project: project.to_path_buf(),
            record: record.clone(),
        };
        self.ask(wire::PROBE_PR, request, NETWORK)
            .unwrap_or_else(|failure| PrProbeResult {
                lookup: Err(PrLookupError::Failed(failure.message())),
                tip: None,
            })
    }

    fn merge_pr(
        &mut self,
        row: &MergeRow,
        method: MergeMethod,
    ) -> Result<MergeOutcome, MergeError> {
        let request = wire::MergeRequest::new(row, method);
        self.ask::<Result<_, _>>(wire::MERGE_PR, request, NETWORK)
            .map_err(|failure| MergeError::Failed(failure.message()))?
    }
}

fn base_request(project: &Path, base: Option<&str>) -> wire::BaseRequest {
    wire::BaseRequest {
        project: project.to_path_buf(),
        base: base.map(str::to_string),
    }
}
