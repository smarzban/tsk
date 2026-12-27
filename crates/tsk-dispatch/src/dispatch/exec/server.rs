//! A runner: what a machine that joined a board does for that board's dispatches.
//!
//! It goes by its own files alone. The owner's keys and the place of each project were given to it
//! here, how to run an agent is in its own `config.toml`, and what it launched is in a list of its
//! own. Home passes on what the owner signed, and nothing it says beside that changes what is done.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use crate::agents::{AgentProfiles, ConfigDocument, MergeMethod};
use crate::domain::{
    AgentHost, ApprovedAction, Dispatch, EnvId, LaunchManifest, MergeWay, AGENT_ENV,
};
use crate::git_base::{default_branch_name, list_branches_with_warning, validate_branch_fresh};
use crate::repository::{git_directory, repository_root};
use crate::runner::{
    forget_run, keep_run, known_use, note_answer, read_runner, run_of, use_approval, used_by, Run,
    Trust, Use,
};
use crate::signing::verify;
use crate::store::STATE_DIR_ENV;
use crate::transport::RpcError;

use super::super::{
    check::{EligibleDispatch, LaunchOn},
    launch::launch_with_host,
    naming::{agent_name, ensure_platform_supported},
    AgentNaming, CleanupPlanRow, CleanupRefs, Delivery, DispatchError, DispatchHost, FoundAgent,
    HostKind, Launched, MergeError, MergeRow, PaneAgent, RootPaneError,
};
use super::link::json;
use super::there::{local, AskedLaunch};
use super::wire::{self, refuse, ApprovedRequest, DispatchRequest, LaunchAnswer, LookupAnswer};
use super::{
    AgentMessage, Branches, EnvironmentExecutor, FoundLaunch, LaunchQuery, LocalExecutor,
    CONFIRM_TIMEOUT,
};

/// Asks whoever sits here whether it may be done, until the time given. Says why not.
pub type Confirm = Box<dyn Fn(&LaunchManifest, Instant) -> Result<(), String> + Send + Sync>;

/// What a server needs to know of the machine it runs on.
pub struct ServedMachine {
    pub state_dir: PathBuf,
    /// The terminal hosts it may launch in.
    pub hosts: Vec<AgentHost>,
    /// Which connection to Home this is.
    pub link: u64,
    /// Asked unless `[runner] confirm` is off.
    pub confirm: Confirm,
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
    /// Held while an approval is looked at and used up, so that a request that comes twice at once
    /// is asked about once.
    deciding: Mutex<()>,
}

struct Held<H> {
    query: LaunchQuery,
    launched: Launched,
    host: H,
}

type Answer = Result<Value, RpcError>;

/// Noted for an approval that does nothing any more, in the place of an answer to repeat.
const OVER: &str = "over";

/// An approval that holds here, with where its project is and the dispatch it is about.
struct Allowed {
    manifest: LaunchManifest,
    project: PathBuf,
    run: Option<Run>,
}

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
            deciding: Mutex::default(),
        }
    }

    /// Answer `method` for the machine `board`, as the connection's hello named it and never as
    /// `params` does. `None` when it is not one of [`super::METHODS`].
    pub fn request(&self, board: &EnvId, method: &str, params: Value) -> Option<Answer> {
        super::METHODS.contains(&method).then(|| {
            let wire::Asked { link, ask } = read(method, params)?;
            if link != self.machine.link {
                return Err(refuse(elsewhere(
                    "stale-link",
                    "that was meant for an earlier connection of this machine",
                )));
            }
            // Each time: this machine may have joined another board since it connected.
            self.works_for(board).map_err(refuse)?;
            self.answer(method, ask)
        })
    }

    fn answer(&self, method: &str, ask: Value) -> Answer {
        match method {
            wire::READY => said(self.ready(&read::<wire::ProjectRequest>(method, ask)?.project)),
            wire::BRANCHES | wire::RESOLVE_BASE | wire::VALIDATE_BASE => {
                self.base(method, &read(method, ask)?)
            }
            wire::FIND_AGENT => {
                let request: DispatchRequest = read(method, ask)?;
                said(self.run(request.dispatch).map(|run| self.find(&run)))
            }
            wire::INSPECT_CLEANUP => said(self.inspect(&read(method, ask)?)),
            wire::PROBE_PR => {
                let request: DispatchRequest = read(method, ask)?;
                said(self.place(request.dispatch).map(|(run, project)| {
                    let (mut host, kind) = self.host_of(&run);
                    LocalExecutor::new(&mut host, kind).probe_pr(&project, &run.record)
                }))
            }
            wire::LAUNCH => said(self.launch(&read(method, ask)?)),
            wire::DELIVER => self.deliver(&read(method, ask)?),
            wire::CLEAN => self.clean(&read(method, ask)?),
            wire::MERGE_PR => self.merge(&read(method, ask)?),
            wire::LOOKUP_LAUNCH => said(self.lookup(read(method, ask)?)),
            wire::ACK_LAUNCH => said(self.ack(read(method, ask)?)),
            wire::UNDO_LAUNCH => said(self.undo(read(method, ask)?)),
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

    /// Whether this machine runs agents, and for `board`.
    fn works_for(&self, board: &EnvId) -> Result<(), DispatchError> {
        let settings = self.config().runner_settings();
        let settings = settings.map_err(|error| DispatchError::AgentConfig(error.to_string()))?;
        if !settings.enabled {
            return Err(elsewhere(
                "runner-off",
                "this machine runs no agents for a board: [runner] enabled is not true there",
            ));
        }
        let runner = read_runner(&self.machine.state_dir).map_err(store)?;
        match runner.is_some_and(|runner| runner.home_id == *board) {
            true => Ok(()),
            false => Err(elsewhere(
                "other-home",
                "this machine does not run agents for that board",
            )),
        }
    }

    fn config(&self) -> ConfigDocument {
        ConfigDocument::read(&self.machine.state_dir)
    }

    /// Where the project is that the board calls `id`, by what a person said on this machine. The
    /// directory has to be the repository itself, without a link on the way there, and be in one of
    /// the allowed folders: then so are its Git directory and whatever is launched from it.
    fn project(&self, id: &str) -> Result<PathBuf, DispatchError> {
        let trust = Trust::read(&self.machine.state_dir).map_err(store)?;
        let project = trust.projects.get(id).cloned().ok_or_else(|| {
            elsewhere(
                "unknown-project",
                "nobody said on this machine where that project is; tsk runner project does, in its directory there",
            )
        })?;
        let not_allowed = |why: &str| {
            let project = project.display();
            Err(elsewhere("not-allowed", &format!("{project} {why}")))
        };
        let roots = self.config().serve_settings();
        let roots = roots.map_err(|error| DispatchError::AgentConfig(error.to_string()))?;
        if !is_under(&project, &roots.allowed_roots) {
            return not_allowed("is not under [serve] allowed_roots in config.toml there");
        }
        if repository_root(&project).as_ref() != Some(&project) {
            return not_allowed("is not the repository that was named there any more");
        }
        // A submodule keeps its Git directory elsewhere, and so may a repository made that way.
        if !git_directory(&project).is_some_and(|git| is_under(&git, &roots.allowed_roots)) {
            return not_allowed("has its Git directory outside [serve] allowed_roots there");
        }
        Ok(project)
    }

    /// The dispatch that the request `operation` made here.
    fn run(&self, operation: Uuid) -> Result<Run, DispatchError> {
        let run = run_of(&self.machine.state_dir, operation).map_err(store)?;
        run.ok_or_else(|| DispatchError::Host("that dispatch did not run on this machine".into()))
    }

    /// The dispatch of `operation`, and its repository, which has to be where it was launched from.
    fn place(&self, operation: Uuid) -> Result<(Run, PathBuf), DispatchError> {
        let run = self.run(operation)?;
        let project = self.project(&run.project_id)?;
        if project != run.project {
            return Err(elsewhere(
                "not-allowed",
                "the project is in another directory there since it was dispatched",
            ));
        }
        Ok((run, project))
    }

    fn host_of(&self, run: &Run) -> (H, HostKind) {
        let kind = HostKind::of(run.record.host);
        ((self.host)(kind), kind)
    }

    /// The terminal host for a new launch.
    fn terminal(&self) -> Result<HostKind, DispatchError> {
        match self.machine.hosts.as_slice() {
            &[host] => Ok(HostKind::of(host)),
            [] => Err(elsewhere(
                "no-host",
                "neither Herdr nor Rex is installed there",
            )),
            _ => Err(elsewhere(
                "no-host",
                "Herdr and Rex are both there; tsk runner start --host says which one to use",
            )),
        }
    }

    fn ready(&self, project: &str) -> Result<AgentHost, DispatchError> {
        let project = self.project(project)?;
        ensure_platform_supported()?;
        let kind = self.terminal()?;
        LocalExecutor::new(&mut (self.host)(kind), kind).ready(&project)
    }

    fn base(&self, method: &str, request: &wire::ProjectRequest) -> Answer {
        let project = self.project(&request.project).map_err(refuse)?;
        let base = request.base.as_deref();
        let answer = match method {
            wire::BRANCHES => branches(&project).map(json),
            wire::RESOLVE_BASE => (self.host)(HostKind::Standalone)
                .resolve_base_choice(&project, base)
                .map(json),
            _ => validate_branch_fresh(&project, base.unwrap_or_default()).map(json),
        };
        answer.map_err(|reason| RpcError::new(wire::UNKNOWN_BASE, reason))
    }

    fn find(&self, run: &Run) -> Result<FoundAgent, RootPaneError> {
        let (mut host, kind) = self.host_of(run);
        let agent = agent_name(run.number, &run.profile_name);
        LocalExecutor::new(&mut host, kind).find_agent(&run.record, Some(&agent))
    }

    /// Whether the owner signed `request` for this machine, and all that it names is here. Nothing is
    /// used up and nobody is asked yet.
    fn allowed(&self, request: &ApprovedRequest) -> Result<Allowed, DispatchError> {
        let not_approved = |why: &str| elsewhere("not-approved", why);
        let state_dir = &self.machine.state_dir;
        let trust = Trust::read(state_dir).map_err(store)?;
        let manifest = verify(&request.approval, &trust.keys).map_err(not_approved)?;
        let runner = read_runner(state_dir).map_err(store)?;
        let is_here = runner.is_some_and(|runner| {
            (runner.device_id, runner.board_generation)
                == (manifest.runner_device_id, manifest.board_generation)
        });
        if !is_here {
            return Err(not_approved(
                "the approval is for another machine, or for the board before it was restored",
            ));
        }
        if manifest.execution_generation != request.execution_generation {
            return Err(stale());
        }
        let (project, run) = match &manifest.action {
            ApprovedAction::Launch { .. } => (self.project(&manifest.project_id)?, None),
            ApprovedAction::Relaunch { dispatch, .. }
            | ApprovedAction::Deliver { dispatch, .. }
            | ApprovedAction::Clean { dispatch }
            | ApprovedAction::MergePr { dispatch, .. } => {
                let (run, project) = self.place(*dispatch)?;
                if (run.task_id, &run.project_id) != (manifest.task_id, &manifest.project_id) {
                    return Err(not_approved("the approval is about another dispatch"));
                }
                (project, Some(run))
            }
        };
        Ok(Allowed {
            manifest,
            project,
            run,
        })
    }

    /// Use up the approval of `allowed`, once whoever sits here agrees. Gives the answer when this
    /// very request got as far as one before, and whether it is the first time that it came.
    fn use_up(&self, allowed: &Allowed) -> Result<Used, DispatchError> {
        let (state_dir, manifest) = (&self.machine.state_dir, &allowed.manifest);
        let until = Instant::now() + CONFIRM_TIMEOUT;
        let _deciding = self.deciding.lock().unwrap_or_else(PoisonError::into_inner);
        let used = match known_use(state_dir, manifest).map_err(store)? {
            Use::First => {
                let settings = self.config().runner_settings();
                let settings =
                    settings.map_err(|error| DispatchError::AgentConfig(error.to_string()))?;
                if settings.confirm {
                    // Home has stopped waiting by then, and would not hear what was done.
                    let asked = match Instant::now() < until {
                        true => (self.machine.confirm)(manifest, until),
                        false => Err("nobody at the machine answered in time".into()),
                    };
                    asked.map_err(|why| elsewhere("not-confirmed", &why))?;
                }
                // On the disk before anything is done.
                use_approval(state_dir, manifest).map_err(store)?
            }
            used => used,
        };
        match used {
            Use::First => Ok(Used::Now),
            Use::Again(answer) => Ok(Used::Before(answer)),
            Use::Outdated => Err(stale()),
            Use::Spent => Err(used_up()),
        }
    }

    /// Do `act` for an approval, once. One that came before gets the answer of then, when it did
    /// what it was for. `may_repeat` says that it does no harm to go on with one that was cut off.
    fn once<T: Serialize>(
        &self,
        allowed: &Allowed,
        may_repeat: bool,
        act: impl FnOnce() -> T,
        done: impl FnOnce(&T) -> bool,
    ) -> Answer {
        match self.use_up(allowed).map_err(refuse)? {
            Used::Before(Some(answer)) if answer == OVER => return Err(refuse(used_up())),
            Used::Before(Some(answer)) => return Ok(answer),
            Used::Before(None) if !may_repeat => {
                return Err(refuse(DispatchError::Host(
                    "it was cut off the first time, and may be done already".into(),
                )))
            }
            Used::Before(None) | Used::Now => {}
        }
        let answer = act();
        // What failed then may work by now, but that takes another approval.
        let noted = match done(&answer) {
            true => json(&answer),
            false => OVER.into(),
        };
        // It is done, whatever becomes of this: a repeat is then told that it may be.
        let _ = note_answer(&self.machine.state_dir, &allowed.manifest, &noted);
        Ok(json(answer))
    }

    fn launch(&self, request: &ApprovedRequest) -> Result<LaunchAnswer, DispatchError> {
        let allowed = self.allowed(request)?;
        let (brief, base, base_commit, again) = match &allowed.manifest.action {
            ApprovedAction::Launch {
                base,
                base_commit,
                brief,
            } => (brief, base.clone(), base_commit.clone(), false),
            ApprovedAction::Relaunch { brief, .. } => (brief, None, None, true),
            _ => return Err(other_action()),
        };
        let query = query_of(&allowed.manifest);
        // Asked twice over one connection.
        if let Some(held) = self.held().get(&query.task) {
            if held.query.operation_id == query.operation_id {
                return Ok(answer_of(&held.launched));
            }
        }
        ensure_platform_supported()?;
        let record = allowed.run.as_ref().map(|run| run.record.clone());
        let kind = match &record {
            Some(record) if !record.cleaned => HostKind::of(record.host),
            _ => self.terminal()?,
        };
        let Allowed {
            manifest, project, ..
        } = &allowed;
        let assignee = manifest.profile_name.clone();
        let profiles = AgentProfiles::load(&self.machine.state_dir)
            .map_err(|error| DispatchError::AgentConfig(error.to_string()))?;
        let mut profile = profiles.get(&assignee).cloned().ok_or_else(|| {
            let why = format!(
                "config.toml there has no [agent.{assignee}]; an agent runs with that machine's own profile"
            );
            elsewhere("unknown-agent", &why)
        })?;
        let state_dir = std::path::absolute(&self.machine.state_dir)
            .unwrap_or_else(|_| self.machine.state_dir.clone());
        // A login shell may reset any of them, and the agent's `tsk` must reach the board.
        for (name, value) in [
            (AGENT_ENV, assignee.clone()),
            (STATE_DIR_ENV, state_dir.to_string_lossy().into_owned()),
        ] {
            profile.env.insert(name.into(), value);
        }
        let mut host = (self.host)(kind);
        if host.is_git_repo(project) != Ok(true) {
            return Err(DispatchError::NeedsGitProject);
        }
        // Its worktree and workspace are used as they are, and only the project was checked.
        if let Some(record) = record.as_ref().filter(|record| !record.cleaned) {
            host.confirm_dispatch(project, record)
                .map_err(DispatchError::Host)?;
        }
        // One the board never answered for. It moved on; the note there says what is left.
        self.held().remove(&query.task);
        // One that launched before is found by asking after it, and never launched again.
        if let Used::Before(Some(_)) = self.use_up(&allowed)? {
            return Err(used_up());
        }
        let eligible = EligibleDispatch {
            id: query.task,
            number: query.number,
            assignee,
            profile,
            settings: profiles.project(project).cloned(),
            project: project.clone(),
            again,
            on: LaunchOn::Here(kind.agent_host().ok_or(DispatchError::NoHost)?),
            asked: Some(AskedLaunch {
                operation_id: query.operation_id,
                env: EnvId::of_device(manifest.runner_device_id),
                base_commit,
                brief: brief.clone(),
            }),
            released: None,
            task: manifest.task(record),
        };
        let launched = launch_with_host(&eligible, base.as_deref(), &mut host)?;
        self.hold(&allowed.manifest, query, launched, host)
    }

    /// Keep `launched` claimed until the board answers for it.
    fn hold(
        &self,
        manifest: &LaunchManifest,
        query: LaunchQuery,
        launched: Launched,
        host: H,
    ) -> Result<LaunchAnswer, DispatchError> {
        // Now, not once the board saved it: that word may be lost, and an agent without its name
        // never gets a reply.
        if let Some(naming) = &launched.naming {
            (self.name_agent)(naming);
        }
        let project = self.project(&manifest.project_id)?;
        // Before the answer, or nothing could be done about an agent that runs.
        let kept = keep_run(
            &self.machine.state_dir,
            run_with(manifest, project, &launched),
        );
        kept.map_err(store)?;
        self.is_over(manifest)?;
        let answer = answer_of(&launched);
        let held = Held {
            launched,
            host,
            query,
        };
        self.held().insert(held.query.task, held);
        Ok(answer)
    }

    /// The approval of `manifest` launches nothing any more, however late it comes again. What
    /// [`crate::dispatch::claim`] knows of a request is forgotten one day, and this is not.
    fn is_over(&self, manifest: &LaunchManifest) -> Result<(), DispatchError> {
        note_answer(&self.machine.state_dir, manifest, &OVER.into()).map_err(store)
    }

    /// The launch that the request `operation` was approved for. `None` when no such request ever
    /// got as far here.
    fn asked(&self, operation: Uuid) -> Result<Option<LaunchManifest>, DispatchError> {
        let used = used_by(&self.machine.state_dir, operation).map_err(store)?;
        Ok(used.filter(|manifest| manifest.action.brief().is_some()))
    }

    fn lookup(&self, operation: Uuid) -> Result<LookupAnswer, DispatchError> {
        let Some(manifest) = self.asked(operation)? else {
            // It may be on its way still. From now on it launches nothing.
            let mut host = (self.host)(HostKind::Standalone);
            host.end_operation(operation, None)
                .map_err(DispatchError::Host)?;
            return Ok(LookupAnswer::Nothing);
        };
        let query = query_of(&manifest);
        if let Some(held) = self.held().get(&query.task) {
            if held.query.operation_id == query.operation_id {
                return Ok(LookupAnswer::Launched(answer_of(&held.launched)));
            }
        }
        self.held().remove(&query.task);
        let (mut host, kind) = self.noted(&query)?;
        let found = LocalExecutor::new(&mut host, kind).lookup_launch(&query)?;
        Ok(match found {
            FoundLaunch::Launched(launched) => {
                LookupAnswer::Launched(self.hold(&manifest, query, *launched, host)?)
            }
            FoundLaunch::Worktree(launched) => {
                let project = self.project(&manifest.project_id)?;
                let run = run_with(&manifest, project, &launched);
                keep_run(&self.machine.state_dir, run).map_err(store)?;
                self.is_over(&manifest)?;
                LookupAnswer::Worktree(answer_of(&launched))
            }
            FoundLaunch::Nothing => {
                self.is_over(&manifest)?;
                LookupAnswer::Nothing
            }
        })
    }

    fn ack(&self, operation: Uuid) -> Result<(), DispatchError> {
        let Some(manifest) = self.asked(operation)? else {
            return Ok(());
        };
        let query = query_of(&manifest);
        if let Some(mut held) = self.take_held(&query) {
            let record = held.launched.record;
            held.host
                .end_operation(query.operation_id, Some(&record))
                .map_err(DispatchError::Host)?;
            held.launched.claim.clear();
            return Ok(());
        }
        let (mut host, kind) = self.noted(&query)?;
        LocalExecutor::new(&mut host, kind).ack_launch(&query)
    }

    fn undo(&self, operation: Uuid) -> Result<Option<super::super::LeftBehind>, DispatchError> {
        let Some(manifest) = self.asked(operation)? else {
            return self.lookup(operation).map(|_| None);
        };
        let query = query_of(&manifest);
        let left = if let Some(mut held) = self.take_held(&query) {
            let kind = HostKind::of(held.launched.record.host);
            LocalExecutor::new(&mut held.host, kind).take_back(&query, &held.launched, true)?
        } else {
            let (mut host, kind) = self.noted(&query)?;
            LocalExecutor::new(&mut host, kind).undo_launch(&query)?
        };
        if left.is_none() {
            self.is_over(&manifest)?;
            forget_run(&self.machine.state_dir, operation).map_err(store)?;
        }
        Ok(left)
    }

    /// The host the launch noted for `query`'s task was made in.
    fn noted(&self, query: &LaunchQuery) -> Result<(H, HostKind), DispatchError> {
        let mut host = (self.host)(HostKind::Standalone);
        let (_claim, note) = host.claim_launch(query.task)?;
        let kind = note.map_or(HostKind::Standalone, |note| HostKind::of(note.record.host));
        Ok(((self.host)(kind), kind))
    }

    fn deliver(&self, request: &ApprovedRequest) -> Answer {
        let allowed = self.allowed(request).map_err(refuse)?;
        let (ApprovedAction::Deliver { text, .. }, Some(run)) =
            (&allowed.manifest.action, &allowed.run)
        else {
            return Err(refuse(other_action()));
        };
        self.once(
            &allowed,
            false,
            || {
                let expected = agent_name(run.number, &run.profile_name);
                // By this machine's own look, never by what the board saw.
                let (pane, label) = match self.find(run) {
                    Ok(FoundAgent {
                        pane,
                        label,
                        agent: PaneAgent::Present { .. },
                    }) => (pane, label),
                    Ok(_) | Err(RootPaneError::WorkspaceGone(_)) => return Delivery::NotInPane,
                    Err(RootPaneError::Failed(reason)) => return Delivery::Unreachable(reason),
                };
                let (mut host, kind) = self.host_of(run);
                LocalExecutor::new(&mut host, kind).deliver(&AgentMessage {
                    record: run.record.clone(),
                    agent: expected,
                    pane,
                    label,
                    text: text.clone(),
                })
            },
            |sent| *sent == Delivery::Sent,
        )
    }

    fn inspect(
        &self,
        request: &DispatchRequest,
    ) -> Result<Result<super::super::CleanupInspection, super::super::CleanupError>, DispatchError>
    {
        let (run, project) = self.place(request.dispatch)?;
        let refs = match request.fetch {
            true => CleanupRefs::Fetch,
            false => CleanupRefs::Cached,
        };
        let (mut host, kind) = self.host_of(&run);
        let inspected =
            LocalExecutor::new(&mut host, kind).inspect_cleanup(&cleanup_of(&run, project, refs));
        Ok(inspected.map(|preview| preview.inspection))
    }

    fn clean(&self, request: &ApprovedRequest) -> Answer {
        let allowed = self.allowed(request).map_err(refuse)?;
        let (ApprovedAction::Clean { .. }, Some(run)) = (&allowed.manifest.action, &allowed.run)
        else {
            return Err(refuse(other_action()));
        };
        // What is cleaned already is found to be.
        self.once(
            &allowed,
            true,
            || {
                let (mut host, kind) = self.host_of(run);
                let plan = cleanup_of(run, allowed.project.clone(), CleanupRefs::Fetch);
                let cleaned = LocalExecutor::new(&mut host, kind).clean(&plan);
                if cleaned.is_ok() {
                    let mut run = run.clone();
                    run.record.cleaned = true;
                    let _ = keep_run(&self.machine.state_dir, run);
                }
                cleaned
            },
            Result::is_ok,
        )
    }

    fn merge(&self, request: &ApprovedRequest) -> Answer {
        let allowed = self.allowed(request).map_err(refuse)?;
        let (ApprovedAction::MergePr { pr, head, way, .. }, Some(run)) =
            (&allowed.manifest.action, &allowed.run)
        else {
            return Err(refuse(other_action()));
        };
        // GitHub merges a commit once.
        self.once(
            &allowed,
            true,
            || {
                let (mut host, kind) = self.host_of(run);
                let mut machine = LocalExecutor::new(&mut host, kind);
                let found = machine.probe_pr(&allowed.project, &run.record);
                let is_it =
                    |it: &super::super::PullRequest| it.number == *pr && it.head_oid == *head;
                if let Ok(Some(found)) = &found.lookup {
                    if !is_it(found) {
                        return Err(MergeError::HeadMismatch);
                    }
                }
                let row = MergeRow {
                    task_id: run.task_id,
                    number: run.number,
                    project: allowed.project.clone(),
                    record: run.record.clone(),
                };
                machine.merge_pr(&row, method_of(*way))
            },
            Result::is_ok,
        )
    }
}

/// What became of an approval as it was used.
enum Used {
    Now,
    /// By the same request, with the answer if it got as far.
    Before(Option<Value>),
}

fn elsewhere(code: &'static str, message: &str) -> DispatchError {
    DispatchError::Elsewhere {
        code,
        message: message.into(),
    }
}

fn used_up() -> DispatchError {
    let why = "that approval was used up before; it holds for one request";
    elsewhere("approval-used", why)
}

fn stale() -> DispatchError {
    let why = "the task was changed since the owner approved it; it has to be approved again";
    elsewhere("approval-stale", why)
}

fn other_action() -> DispatchError {
    elsewhere("not-approved", "the approval is for something else")
}

fn store(error: std::io::Error) -> DispatchError {
    DispatchError::Store(error.to_string())
}

fn said(answer: Result<impl Serialize, DispatchError>) -> Answer {
    answer.map(json).map_err(refuse)
}

fn query_of(manifest: &LaunchManifest) -> LaunchQuery {
    LaunchQuery {
        operation_id: manifest.operation_id,
        task: manifest.task_id,
        number: manifest.number,
        title: manifest
            .action
            .brief()
            .map_or_else(String::new, |brief| brief.title.clone()),
    }
}

fn run_with(manifest: &LaunchManifest, project: PathBuf, launched: &Launched) -> Run {
    let query = query_of(manifest);
    Run {
        operation_id: query.operation_id,
        task_id: query.task,
        number: query.number,
        title: query.title,
        project_id: manifest.project_id.clone(),
        project,
        profile_name: manifest.profile_name.clone(),
        record: local(&launched.record),
    }
}

fn cleanup_of(run: &Run, project: PathBuf, refs: CleanupRefs) -> CleanupPlanRow {
    CleanupPlanRow {
        task_id: run.task_id,
        number: run.number,
        title: run.title.clone(),
        project,
        record: run.record.clone(),
        refs,
    }
}

/// How the pull request is merged, in the words of `config.toml`.
fn method_of(way: MergeWay) -> MergeMethod {
    match way {
        MergeWay::Merge => MergeMethod::Merge,
        MergeWay::Squash => MergeMethod::Squash,
        MergeWay::Rebase => MergeMethod::Rebase,
    }
}

fn answer_of(launched: &Launched) -> LaunchAnswer {
    LaunchAnswer {
        record: Dispatch {
            argv: Vec::new(),
            ..launched.record.clone()
        },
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

/// The branches of the repository at `project`, its remote fetched first.
fn branches(project: &Path) -> Result<Branches, String> {
    let (names, warning) = list_branches_with_warning(project)?;
    Ok(Branches {
        names,
        default: default_branch_name(project),
        warning,
    })
}
