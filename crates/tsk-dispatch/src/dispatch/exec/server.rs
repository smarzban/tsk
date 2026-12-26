//! A linked machine's side: what `tsk env serve` does for its board's dispatches.
//!
//! It works with this machine's own git, terminal host and `config.toml`, and only in
//! repositories under `[serve] allowed_roots`. It never reads tasks from a store: they are the
//! board's.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::de::DeserializeOwned;
use serde_json::Value;
use uuid::Uuid;

use crate::agents::{AgentProfiles, ConfigDocument};
use crate::domain::{AgentHost, Dispatch, EnvId, AGENT_ENV};
use crate::environments::read_primary;
use crate::store::STATE_DIR_ENV;
use crate::transport::RpcError;

use super::super::{
    check::{EligibleDispatch, LaunchOn},
    launch::launch_with_host,
    naming::ensure_platform_supported,
    AgentNaming, CleanupError, CleanupPlanRow, CleanupRefs, DispatchError, DispatchHost, HostKind,
    Launched, MergeError, MergeRow,
};
use super::link::json;
use super::there::{local, AskedLaunch};
use super::wire::{self, refuse, LaunchAnswer, LaunchRequest, LookupAnswer};
use super::{AgentMessage, EnvironmentExecutor, FoundLaunch, LaunchQuery, LocalExecutor};

/// Names the socket of the `tsk env serve` to use, for a process whose state directory is not
/// the linked one.
pub const ENDPOINT_ENV: &str = "TSK_ENDPOINT";

/// What a server needs to know of the machine it runs on.
pub struct ServedMachine {
    pub state_dir: PathBuf,
    /// This machine's id.
    pub env: EnvId,
    /// Where agents launched here reach the board.
    pub endpoint: PathBuf,
    /// The terminal hosts found here.
    pub hosts: Vec<AgentHost>,
}

/// Answers [`super::METHODS`] for one connection.
pub struct ExecServer<H> {
    machine: ServedMachine,
    /// This machine's host, for work in the terminal host given.
    host: Box<dyn Fn(HostKind) -> H + Send + Sync>,
    /// Names a launched agent in its terminal host, without waiting for it to show up.
    name_agent: Box<dyn Fn(&AgentNaming) + Send + Sync>,
    /// The launches the board has not answered for yet, by task. Each keeps its claim, so no
    /// other launch of that task starts, and the host that can take it back.
    held: Mutex<HashMap<Uuid, Held<H>>>,
}

struct Held<H> {
    query: LaunchQuery,
    launched: Launched,
    host: H,
}

type Answer = Result<Value, RpcError>;

impl<H: DispatchHost + Send + 'static> ExecServer<H> {
    pub fn new(
        machine: ServedMachine,
        host: impl Fn(HostKind) -> H + Send + Sync + 'static,
        name_agent: impl Fn(&AgentNaming) + Send + Sync + 'static,
    ) -> Self {
        Self {
            machine,
            host: Box::new(host),
            name_agent: Box::new(name_agent),
            held: Mutex::default(),
        }
    }

    /// Answer `method` for the machine `board`, as the connection's hello named it and never as
    /// `params` does. `None` when it is not one of [`super::METHODS`].
    pub fn request(&self, board: &EnvId, method: &str, params: Value) -> Option<Answer> {
        super::METHODS.contains(&method).then(|| {
            // Each time: this machine may have been linked to another board since it connected.
            self.linked_to(board).map_err(refuse)?;
            self.answer(method, params)
        })
    }

    fn answer(&self, method: &str, params: Value) -> Answer {
        match method {
            wire::READY => read(method, params).and_then(|request| self.ready(request)),
            wire::BRANCHES | wire::RESOLVE_BASE | wire::VALIDATE_BASE => {
                read(method, params).and_then(|request| self.base(method, request))
            }
            wire::FIND_AGENT => read(method, params).and_then(|request| self.agent(request)),
            wire::DELIVER => read(method, params).and_then(|message| self.deliver(message)),
            wire::LAUNCH => read(method, params).and_then(|request| {
                let launched = self.launch(request).map_err(refuse)?;
                Ok(json(launched))
            }),
            wire::LOOKUP_LAUNCH => {
                read(method, params).and_then(|query| self.lookup(&query).map(json).map_err(refuse))
            }
            wire::ACK_LAUNCH => {
                read(method, params).and_then(|query| self.ack(&query).map(json).map_err(refuse))
            }
            wire::UNDO_LAUNCH => {
                read(method, params).and_then(|query| self.undo(&query).map(json).map_err(refuse))
            }
            wire::INSPECT_CLEANUP | wire::CLEAN => {
                read(method, params).and_then(|request| self.cleanup(method, request))
            }
            wire::CLOSE_WORKSPACE => read(method, params).and_then(|request| self.close(request)),
            wire::PROBE_PR => read(method, params).and_then(|request| self.probe(request)),
            wire::MERGE_PR => read(method, params).and_then(|request| self.merge(request)),
            _ => Err(RpcError::unknown_method(method)),
        }
    }

    fn held(&self) -> MutexGuard<'_, HashMap<Uuid, Held<H>>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Take the launch of `query` this connection still holds.
    fn take_held(&self, query: &LaunchQuery) -> Option<Held<H>> {
        let mut held = self.held();
        let same = |held: &Held<H>| held.query.operation_id == query.operation_id;
        held.get(&query.task).is_some_and(same).then(|| {
            held.remove(&query.task)
                .expect("the entry was just looked at")
        })
    }

    /// Whether the board may have work done in `project`.
    fn allowed(&self, project: &Path) -> Result<(), DispatchError> {
        let roots = ConfigDocument::read(&self.machine.state_dir)
            .serve_settings()
            .map_err(|error| DispatchError::AgentConfig(error.to_string()))?
            .allowed_roots;
        if is_under(project, &roots) {
            return Ok(());
        }
        Err(DispatchError::Elsewhere {
            code: "not-allowed",
            message: format!(
                "{} is not under [serve] allowed_roots in config.toml there",
                project.display()
            ),
        })
    }

    /// Whether this machine is `board`'s to work on.
    fn linked_to(&self, board: &EnvId) -> Result<(), DispatchError> {
        let primary = read_primary(&self.machine.state_dir)
            .map_err(|error| DispatchError::Store(error.to_string()))?;
        if primary.is_some_and(|primary| primary.id == *board) {
            return Ok(());
        }
        Err(DispatchError::Elsewhere {
            code: "not-linked",
            message: "this machine is not linked to that board any more; link it again".into(),
        })
    }

    /// The terminal host for a new launch.
    fn terminal(&self, wanted: Option<AgentHost>) -> Result<HostKind, DispatchError> {
        let no_host = |message: &str| {
            Err(DispatchError::Elsewhere {
                code: "no-host",
                message: message.into(),
            })
        };
        match (wanted, self.machine.hosts.as_slice()) {
            (Some(host), _) | (None, &[host]) => Ok(HostKind::of(host)),
            (None, []) => no_host("neither Herdr nor Rex is installed there"),
            (None, _) => {
                no_host("Herdr and Rex are both there; set host in its [env.<name>] table")
            }
        }
    }

    /// The host a recorded dispatch runs in, and its record as this machine sees it.
    fn recorded(&self, record: &Dispatch) -> Result<(HostKind, Dispatch), DispatchError> {
        if record.env.as_ref() != Some(&self.machine.env) {
            return Err(DispatchError::Host(
                "that dispatch ran on another machine".into(),
            ));
        }
        Ok((HostKind::of(record.host), local(record)))
    }

    fn ready(&self, request: wire::ReadyRequest) -> Answer {
        let ready = || {
            self.allowed(&request.project)?;
            ensure_platform_supported()?;
            let kind = self.terminal(request.host)?;
            LocalExecutor::new(&mut (self.host)(kind), kind).ready(&request.project, request.host)
        };
        ready().map(json).map_err(refuse)
    }

    fn base(&self, method: &str, request: wire::BaseRequest) -> Answer {
        self.allowed(&request.project).map_err(refuse)?;
        let mut host = (self.host)(HostKind::Standalone);
        let mut machine = LocalExecutor::new(&mut host, HostKind::Standalone);
        let base = request.base.as_deref();
        let answer = match method {
            wire::BRANCHES => machine.branches(&request.project).map(json),
            wire::RESOLVE_BASE => machine.resolve_base(&request.project, base).map(json),
            _ => machine
                .validate_base(&request.project, base.unwrap_or_default())
                .map(json),
        };
        answer.map_err(|reason| RpcError::new("unknown-base", reason))
    }

    fn agent(&self, request: wire::AgentRequest) -> Answer {
        let (kind, record) = self.recorded(&request.record).map_err(refuse)?;
        let mut host = (self.host)(kind);
        let found =
            LocalExecutor::new(&mut host, kind).find_agent(&record, request.agent.as_deref());
        Ok(json(found))
    }

    fn deliver(&self, message: AgentMessage) -> Answer {
        let (kind, record) = self.recorded(&message.record).map_err(refuse)?;
        let message = AgentMessage { record, ..message };
        let mut host = (self.host)(kind);
        Ok(json(LocalExecutor::new(&mut host, kind).deliver(&message)))
    }

    fn launch(&self, request: LaunchRequest) -> Result<LaunchAnswer, DispatchError> {
        let LaunchRequest {
            query, mut task, ..
        } = request;
        // Asked twice over one connection.
        if let Some(held) = self.held().get(&query.task) {
            if held.query.operation_id == query.operation_id {
                return Ok(answer_of(&held.launched));
            }
        }
        // One the board never answered for. It moved on; the note there says what is left.
        self.held().remove(&query.task);
        self.allowed(&request.project)?;
        ensure_platform_supported()?;
        if let Some(record) = &task.dispatch {
            task.dispatch = Some(self.recorded(record)?.1);
        }
        let kind = match &task.dispatch {
            Some(record) if !record.cleaned => HostKind::of(record.host),
            _ => self.terminal(request.host)?,
        };
        let profiles = AgentProfiles::load(&self.machine.state_dir)
            .map_err(|error| DispatchError::AgentConfig(error.to_string()))?;
        let mut profile =
            profiles
                .get(&request.assignee)
                .cloned()
                .ok_or_else(|| DispatchError::Elsewhere {
                    code: "unknown-agent",
                    message: format!(
                    "config.toml there has no [agent.{}]; an agent runs with that machine's own \
                     profile",
                    request.assignee
                ),
                })?;
        let state_dir = std::path::absolute(&self.machine.state_dir)
            .unwrap_or_else(|_| self.machine.state_dir.clone());
        // A login shell may reset any of them, and the agent's `tsk` must reach the board.
        for (name, value) in [
            (AGENT_ENV, request.assignee.clone()),
            (STATE_DIR_ENV, state_dir.to_string_lossy().into_owned()),
            (
                ENDPOINT_ENV,
                self.machine.endpoint.to_string_lossy().into_owned(),
            ),
        ] {
            profile.env.insert(name.into(), value);
        }
        let mut host = (self.host)(kind);
        if host.is_git_repo(&request.project) != Ok(true) {
            return Err(DispatchError::NeedsGitProject);
        }
        // Its worktree and workspace are used as they are, and only the project was checked.
        if let Some(record) = task.dispatch.as_ref().filter(|record| !record.cleaned) {
            host.confirm_dispatch(&request.project, record)
                .map_err(DispatchError::Host)?;
        }
        let eligible = EligibleDispatch {
            id: query.task,
            number: query.number,
            assignee: request.assignee,
            profile,
            settings: profiles.project(&request.project).cloned(),
            project: request.project,
            again: request.again,
            on: LaunchOn::Here(kind.agent_host().ok_or(DispatchError::NoHost)?),
            asked: Some(AskedLaunch {
                operation_id: query.operation_id,
                env: self.machine.env.clone(),
            }),
            released: None,
            task,
        };
        let launched = launch_with_host(&eligible, request.base.as_deref(), &mut host)?;
        Ok(self.hold(query, launched, host))
    }

    /// Keep `launched` claimed until the board answers for it.
    fn hold(&self, query: LaunchQuery, launched: Launched, host: H) -> LaunchAnswer {
        // Now, not once the board saved it: that word may be lost, and an agent without its name
        // never gets a reply.
        if let Some(naming) = &launched.naming {
            (self.name_agent)(naming);
        }
        let answer = answer_of(&launched);
        let held = Held {
            launched,
            host,
            query,
        };
        self.held().insert(held.query.task, held);
        answer
    }

    fn lookup(&self, query: &LaunchQuery) -> Result<LookupAnswer, DispatchError> {
        if let Some(held) = self.held().get(&query.task) {
            if held.query.operation_id == query.operation_id {
                return Ok(LookupAnswer::Launched(answer_of(&held.launched)));
            }
        }
        self.held().remove(&query.task);
        let (mut host, kind) = self.noted(query)?;
        let found = LocalExecutor::new(&mut host, kind).lookup_launch(query)?;
        Ok(match found {
            FoundLaunch::Launched(launched) => {
                LookupAnswer::Launched(self.hold(query.clone(), *launched, host))
            }
            FoundLaunch::Worktree(launched) => LookupAnswer::Worktree(answer_of(&launched)),
            FoundLaunch::Nothing => LookupAnswer::Nothing,
        })
    }

    fn ack(&self, query: &LaunchQuery) -> Result<(), DispatchError> {
        if let Some(mut held) = self.take_held(query) {
            let record = held.launched.record;
            held.host
                .end_operation(query.operation_id, Some(&record))
                .map_err(DispatchError::Host)?;
            held.launched.claim.clear();
            return Ok(());
        }
        let (mut host, kind) = self.noted(query)?;
        LocalExecutor::new(&mut host, kind).ack_launch(query)
    }

    fn undo(&self, query: &LaunchQuery) -> Result<Option<super::super::LeftBehind>, DispatchError> {
        if let Some(mut held) = self.take_held(query) {
            let kind = HostKind::of(held.launched.record.host);
            return LocalExecutor::new(&mut held.host, kind).take_back(query, &held.launched, true);
        }
        let (mut host, kind) = self.noted(query)?;
        LocalExecutor::new(&mut host, kind).undo_launch(query)
    }

    /// The host the launch noted for `query`'s task was made in.
    fn noted(&self, query: &LaunchQuery) -> Result<(H, HostKind), DispatchError> {
        let mut host = (self.host)(HostKind::Standalone);
        let (_claim, note) = host.claim_launch(query.task)?;
        let kind = note.map_or(HostKind::Standalone, |note| HostKind::of(note.record.host));
        Ok(((self.host)(kind), kind))
    }

    fn cleanup(&self, method: &str, request: wire::CleanupRequest) -> Answer {
        let (kind, record) = self.recorded(&request.record).map_err(refuse)?;
        self.allowed(&request.project).map_err(refuse)?;
        let plan = CleanupPlanRow {
            task_id: request.task,
            number: request.number,
            title: request.title,
            project: request.project,
            record,
            refs: match request.fetch {
                true => CleanupRefs::Fetch,
                false => CleanupRefs::Cached,
            },
        };
        let mut host = (self.host)(kind);
        let mut machine = LocalExecutor::new(&mut host, kind);
        Ok(if method == wire::CLEAN {
            json(machine.clean(&plan))
        } else {
            let inspected: Result<_, CleanupError> = machine.inspect_cleanup(&plan);
            json(inspected.map(|preview| preview.inspection))
        })
    }

    fn close(&self, request: wire::WorkspaceRequest) -> Answer {
        let (kind, record) = self.recorded(&request.record).map_err(refuse)?;
        let mut host = (self.host)(kind);
        LocalExecutor::new(&mut host, kind)
            .close_workspace(&record, request.number)
            .map(json)
            .map_err(|reason| refuse(DispatchError::Host(reason)))
    }

    fn probe(&self, request: wire::PrRequest) -> Answer {
        let (kind, record) = self.recorded(&request.record).map_err(refuse)?;
        self.allowed(&request.project).map_err(refuse)?;
        let mut host = (self.host)(kind);
        Ok(json(
            LocalExecutor::new(&mut host, kind).probe_pr(&request.project, &record),
        ))
    }

    fn merge(&self, request: wire::MergeRequest) -> Answer {
        let (kind, record) = self.recorded(&request.record).map_err(refuse)?;
        self.allowed(&request.project).map_err(refuse)?;
        let row = MergeRow {
            task_id: request.task,
            number: request.number,
            project: request.project,
            record,
        };
        let mut host = (self.host)(kind);
        let merged: Result<_, MergeError> =
            LocalExecutor::new(&mut host, kind).merge_pr(&row, request.method);
        Ok(json(merged))
    }
}

fn answer_of(launched: &Launched) -> LaunchAnswer {
    LaunchAnswer {
        record: launched.record.clone(),
        warning: launched.warning.clone(),
    }
}

fn read<T: DeserializeOwned>(method: &str, params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params)
        .map_err(|error| RpcError::new("invalid-params", format!("{method}: {error}")))
}

/// Whether `path` is one of `roots` or inside one, links resolved on both sides.
pub fn is_under(path: &Path, roots: &[PathBuf]) -> bool {
    path.canonicalize().is_ok_and(|path| {
        roots
            .iter()
            .filter_map(|root| root.canonicalize().ok())
            .any(|root| path.starts_with(root))
    })
}
