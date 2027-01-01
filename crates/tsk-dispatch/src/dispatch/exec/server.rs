//! A runner: what a machine that joined a board does for that board's dispatches.
//!
//! It goes by its own files alone. The owner's keys and the place of each project were given to it
//! here, how to run an agent is in its own `config.toml`, and what it launched is in a list of its
//! own. Home passes on what the owner signed, and nothing it says beside that changes what is done.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use crate::agents::{ConfigDocument, MergeMethod};
use crate::devices::read_home;
use crate::domain::{
    AgentHost, ApprovedAction, Dispatch, EnvId, LaunchManifest, MergeWay, AGENT_ENV,
};
use crate::git_base::{default_branch_name, list_branches_with_warning, validate_branch_fresh};
use crate::repository::{git_directory, repository_root};
use crate::runner::{
    acknowledge_run, forget_run, keep_run, known_use, note_answer, read_runner, run_of,
    use_approval, used_by, Run, RunnerCredentials, Trust, Use,
};
use crate::signing::verify;
use crate::store::STATE_DIR_ENV;
use crate::transport::{Peer, RpcError};

use super::super::{
    check::{EligibleDispatch, LaunchOn},
    launch::launch_with_host,
    naming::{agent_name, ensure_platform_supported},
    pr::merge_here,
    AgentNaming, CleanupPlanRow, CleanupRefs, Delivery, DispatchError, DispatchHost, FoundAgent,
    HostKind, Launched, MergeRow, PaneAgent, RootPaneError,
};
use super::link::json;
use super::local::still_runs;
use super::there::{local, AskedLaunch, Starting};
use super::wire::{
    self, refuse, refuse_spent, ApprovedRequest, DispatchRequest, LaunchAnswer, LookupAnswer,
};
use super::{
    AgentMessage, Branches, EnvironmentExecutor, FoundLaunch, LaunchQuery, LocalExecutor,
    CONFIRM_TIMEOUT,
};

/// Asks whoever sits here whether it may be done, until the time given and only while the last
/// argument says that somebody still waits for the answer. The dispatch is the one that it is done to,
/// as this machine knows it. Says why not.
pub type Confirm = Box<
    dyn Fn(&LaunchManifest, Option<&Run>, Instant, &dyn Fn() -> bool) -> Result<(), String>
        + Send
        + Sync,
>;

/// How soon someone who waits for another request notices that their own connection ended.
const LOOK_EVERY: Duration = Duration::from_millis(100);

/// What all connections of one runner share. The last one alone does anything.
#[derive(Clone, Default)]
pub struct RunnerLinks(Arc<Shared>);

#[derive(Default)]
struct Shared {
    /// The number of the last one. 0 while there is none.
    last: AtomicU64,
    /// The approvals that something is done for right now.
    at_work: Mutex<HashSet<Uuid>>,
    /// Told when one of them is done with.
    done: Condvar,
    /// Held while a person is asked: one question at a time.
    asking: Mutex<()>,
}

impl RunnerLinks {
    /// The last connection ended. Nothing that came over it is begun any more.
    pub fn ended(&self) {
        self.0.last.store(0, Ordering::SeqCst);
    }

    fn at_work(&self) -> MutexGuard<'_, HashSet<Uuid>> {
        self.0
            .at_work
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Held by the one request that works for an approval.
struct Turn<'l> {
    links: &'l RunnerLinks,
    approval: Uuid,
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.links.at_work().remove(&self.approval);
        self.links.0.done.notify_all();
    }
}

/// What a server needs to know of the machine it runs on.
pub struct ServedMachine {
    pub state_dir: PathBuf,
    /// The terminal hosts it may launch in.
    pub hosts: Vec<AgentHost>,
    /// Which connection to Home this is.
    pub link: u64,
    pub links: RunnerLinks,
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
        machine.links.0.last.store(machine.link, Ordering::SeqCst);
        Self {
            machine,
            host: Box::new(host),
            name_agent: Box::new(name_agent),
            held: Mutex::default(),
        }
    }

    /// Answer `method` for `board`, the machine that the connection's hello named and never one that
    /// `params` does. `None` when it is not one of [`super::METHODS`].
    pub fn request(&self, board: &Peer, method: &str, params: Value) -> Option<Answer> {
        super::METHODS.contains(&method).then(|| {
            let wire::Asked { link, ask } = read(method, params)?;
            // Also for a word that wants no answer. One of an earlier connection is about what was then.
            if link != self.machine.link || !self.is_live(board) {
                return Err(refuse(stale_link()));
            }
            // Each time: this machine may have joined another board since it connected.
            self.works_for(board.machine_id()).map_err(refuse)?;
            self.answer(board, method, ask)
        })
    }

    /// Whether this is still the connection that the runner has, with `board` at the other end.
    fn is_live(&self, board: &Peer) -> bool {
        board.is_open() && self.machine.links.0.last.load(Ordering::SeqCst) == self.machine.link
    }

    /// Be the only one who works for `approval`, once whoever does so now is done. That may be a
    /// request over an earlier connection.
    fn turn(&self, board: &Peer, approval: Uuid) -> Result<Turn<'_>, DispatchError> {
        let links = &self.machine.links;
        let mut at_work = links.at_work();
        while at_work.contains(&approval) {
            if !self.is_live(board) {
                return Err(stale_link());
            }
            let waited = links.0.done.wait_timeout(at_work, LOOK_EVERY);
            at_work = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
        at_work.insert(approval);
        Ok(Turn { links, approval })
    }

    fn answer(&self, board: &Peer, method: &str, ask: Value) -> Answer {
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
            wire::LAUNCH => self.launch(board, &read(method, ask)?),
            wire::DELIVER => self.deliver(board, &read(method, ask)?),
            wire::CLEAN => self.clean(board, &read(method, ask)?),
            wire::MERGE_PR => self.merge(board, &read(method, ask)?),
            wire::LOOKUP_LAUNCH => self.lookup(read(method, ask)?).map(json),
            wire::ACK_LAUNCH => said(self.ack(read(method, ask)?)),
            wire::UNDO_LAUNCH => self.undo(read(method, ask)?),
            _ => Err(RpcError::unknown_method(method)),
        }
    }

    fn held(&self) -> MutexGuard<'_, HashMap<Uuid, Held<H>>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Take the launch of `query` that this connection still holds.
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
        let state_dir = &self.machine.state_dir;
        let runner = read_runner(state_dir).map_err(store)?;
        let home = read_home(state_dir).map_err(store)?;
        // The board that this machine is a device of now, as the same device.
        let is_of =
            |runner: &RunnerCredentials| home.as_ref().is_some_and(|home| runner.is_of(home));
        match runner.is_some_and(|runner| runner.home_id == *board && is_of(&runner)) {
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
                let is_it = (run.task_id, run.number, &run.project_id)
                    == (manifest.task_id, manifest.number, &manifest.project_id);
                // Another agent may take a task up again. What is done to a dispatch is done to its own.
                let same_agent =
                    manifest.action.brief().is_some() || run.profile_name == manifest.profile_name;
                if !is_it || !same_agent {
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
    ///
    /// That may take minutes. So all that allowed it is looked at once more right before.
    fn use_up(
        &self,
        board: &Peer,
        request: &ApprovedRequest,
        allowed: &Allowed,
    ) -> Result<Used, DispatchError> {
        let (state_dir, manifest) = (&self.machine.state_dir, &allowed.manifest);
        let until = Instant::now() + CONFIRM_TIMEOUT;
        let links = &self.machine.links;
        let _asking = links
            .0
            .asking
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let live = || self.is_live(board);
        let known = known_use(state_dir, manifest).map_err(store)?;
        // It may have waited for the question before.
        if !live() {
            return Err(stale_link());
        }
        let used = match known {
            Use::First => {
                let settings = self.config().runner_settings();
                let settings =
                    settings.map_err(|error| DispatchError::AgentConfig(error.to_string()))?;
                if settings.confirm {
                    // Home has stopped waiting by then, and would not hear what was done.
                    let asked = match Instant::now() < until {
                        true => {
                            (self.machine.confirm)(manifest, allowed.run.as_ref(), until, &live)
                        }
                        false => Err("nobody at the machine answered in time".into()),
                    };
                    asked.map_err(|why| elsewhere("not-confirmed", &why))?;
                }
                self.works_for(board.machine_id())?;
                let now = self.allowed(request)?;
                let same_run = match (&now.run, &allowed.run) {
                    (Some(now), Some(then)) => now.is_still(then),
                    (now, then) => now.is_none() && then.is_none(),
                };
                if now.project != allowed.project || !same_run {
                    return Err(elsewhere(
                        "not-allowed",
                        "where the project is there was changed just now; try again",
                    ));
                }
                if !live() {
                    return Err(stale_link());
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
        (board, request): (&Peer, &ApprovedRequest),
        allowed: &Allowed,
        may_repeat: bool,
        act: impl FnOnce() -> T,
        done: impl FnOnce(&T) -> bool,
    ) -> Answer {
        // Whoever sends it a second time waits, and gets the answer that is noted by then.
        let turn = self.turn(board, allowed.manifest.approval_id);
        let _turn = turn.map_err(refuse)?;
        match self.use_up(board, request, allowed).map_err(refuse)? {
            Used::Before(Some(answer)) if answer == OVER => return Err(refuse(used_up())),
            Used::Before(Some(answer)) => return Ok(answer),
            Used::Before(None) if !may_repeat => {
                return Err(refuse(DispatchError::Host(
                    "it was cut off the first time, and may be done already".into(),
                )))
            }
            Used::Before(None) | Used::Now => {}
        }
        self.still_live(board, &allowed.manifest)?;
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

    /// The last look before something is done for `manifest`, which is used up by now.
    fn still_live(&self, board: &Peer, manifest: &LaunchManifest) -> Result<(), RpcError> {
        if self.is_live(board) {
            return Ok(());
        }
        let _ = self.is_over(manifest);
        Err(refuse_spent(stale_link()))
    }

    fn launch(&self, board: &Peer, request: &ApprovedRequest) -> Answer {
        let allowed = self.allowed(request).map_err(refuse)?;
        let turn = self.turn(board, allowed.manifest.approval_id);
        let _turn = turn.map_err(refuse)?;
        let (query, project) = (query_of(&allowed.manifest), allowed.project.clone());
        // Asked twice over one connection.
        if let Some(held) = self.held().get(&query.task) {
            if held.query.operation_id == query.operation_id {
                return Ok(json(answer_of(&held.launched)));
            }
        }
        let ready = self.prepared(&allowed, &query).map_err(refuse)?;
        // One the board never answered for. It moved on; the note there says what is left.
        self.held().remove(&query.task);
        match self.use_up(board, request, &allowed).map_err(refuse)? {
            Used::Now => {}
            // One that launched before is found by asking after it, and never launched again.
            Used::Before(Some(_)) => return Err(refuse(used_up())),
            Used::Before(None) => {
                let why = "that launch was cut off, and may have started the agent; ask what became of it";
                return Err(uncertain(why));
            }
        }
        let Ready {
            eligible,
            base,
            mut host,
        } = ready;
        self.still_live(board, &allowed.manifest)?;
        match launch_with_host(&eligible, base.as_deref(), &mut host) {
            Ok(launched) => {
                let held = self.hold(&allowed.manifest, project, query, launched, host);
                held.map(json)
            }
            Err(error) => {
                // It does not come back to life when what was in its way is gone.
                let _ = self.is_over(&allowed.manifest);
                Err(refuse_spent(error))
            }
        }
    }

    /// Everything a launch needs, before its approval is used up.
    fn prepared(&self, allowed: &Allowed, query: &LaunchQuery) -> Result<Ready<H>, DispatchError> {
        let (brief, base, base_commit, again) = match &allowed.manifest.action {
            ApprovedAction::Launch {
                base,
                base_commit,
                brief,
            } => (brief, base.clone(), base_commit.clone(), false),
            ApprovedAction::Relaunch { brief, .. } => (brief, None, None, true),
            _ => return Err(other_action()),
        };
        ensure_platform_supported()?;
        let record = allowed.run.as_ref().map(|run| run.record.clone());
        let kind = match &record {
            Some(record) if !record.cleaned => HostKind::of(record.host),
            _ => self.terminal()?,
        };
        let Allowed {
            manifest, project, ..
        } = allowed;
        let assignee = manifest.profile_name.clone();
        let document = ConfigDocument::read(&self.machine.state_dir);
        let profiles = document
            .agent_profiles()
            .map_err(|error| DispatchError::AgentConfig(error.to_string()))?;
        let dispatch_settings = document
            .dispatch_settings()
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
        let eligible = EligibleDispatch {
            id: query.task,
            number: query.number,
            assignee,
            profile,
            settings: profiles.project(project).cloned(),
            dispatch_settings: Some(Ok(dispatch_settings)),
            project: project.clone(),
            again,
            on: LaunchOn::Here(kind.agent_host().ok_or(DispatchError::NoHost)?),
            asked: Some(AskedLaunch {
                operation_id: query.operation_id,
                env: EnvId::of_device(manifest.runner_device_id),
                base_commit,
                brief: brief.clone(),
                starting: self.starting(manifest, project),
            }),
            released: None,
            task: manifest.task(record),
        };
        Ok(Ready {
            eligible,
            base,
            host,
        })
    }

    /// Notes for good that the agent of `manifest` is about to run.
    fn starting(&self, manifest: &LaunchManifest, project: &Path) -> Starting {
        let state_dir = self.machine.state_dir.clone();
        let (manifest, project) = (manifest.clone(), project.to_path_buf());
        Starting(Arc::new(move |record| {
            let run = run_with(&manifest, project.clone(), record, true);
            keep_run(&state_dir, run).map_err(|error| error.to_string())
        }))
    }

    /// Keep `launched` claimed until the board answers for it. The agent runs by now: when that
    /// cannot be noted the board hears that nothing is certain, and asks again.
    fn hold(
        &self,
        manifest: &LaunchManifest,
        project: PathBuf,
        query: LaunchQuery,
        launched: Launched,
        host: H,
    ) -> Result<LaunchAnswer, RpcError> {
        // Now, not once the board saved it: that word may be lost, and an agent without its name
        // never gets a reply.
        if let Some(naming) = &launched.naming {
            (self.name_agent)(naming);
        }
        let run = run_with(manifest, project, &launched.record, true);
        let kept = keep_run(&self.machine.state_dir, run).map_err(store);
        kept.and_then(|()| self.is_over(manifest))
            .map_err(|error| uncertain(&format!("the agent was launched, and then: {error}")))?;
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

    fn lookup(&self, operation: Uuid) -> Result<LookupAnswer, RpcError> {
        let Some(manifest) = self.asked(operation).map_err(refuse)? else {
            // It may be on its way still. From now on it launches nothing.
            let mut host = (self.host)(HostKind::Standalone);
            let ended = host.end_operation(operation, None);
            ended.map_err(|reason| refuse(DispatchError::Host(reason)))?;
            return Ok(LookupAnswer::Nothing);
        };
        let query = query_of(&manifest);
        if let Some(held) = self.held().get(&query.task) {
            if held.query.operation_id == query.operation_id {
                return Ok(LookupAnswer::Launched(answer_of(&held.launched)));
            }
        }
        self.held().remove(&query.task);
        // Where it was launched from, whatever is said of the project by now.
        let known =
            run_of(&self.machine.state_dir, operation).map_err(|error| refuse(store(error)))?;
        if let Some(run) = known.as_ref().filter(|run| run.acknowledged) {
            return Ok(LookupAnswer::Launched(LaunchAnswer {
                record: without_command(&run.record),
                warning: None,
            }));
        }
        let (mut host, kind) = self.noted(&query).map_err(refuse)?;
        let found = LocalExecutor::new(&mut host, kind).lookup_launch(&query);
        let from = |launched: &Launched| match known {
            Some(run) => run.project,
            None => launched.undo.project.clone(),
        };
        Ok(match found.map_err(refuse)? {
            FoundLaunch::Launched(launched) => {
                let project = from(&launched);
                LookupAnswer::Launched(self.hold(&manifest, project, query, *launched, host)?)
            }
            FoundLaunch::Worktree(launched) => {
                let run = run_with(&manifest, from(&launched), &launched.record, false);
                let kept = keep_run(&self.machine.state_dir, run).map_err(store);
                kept.and_then(|()| self.is_over(&manifest))
                    .map_err(refuse)?;
                LookupAnswer::Worktree(answer_of(&launched))
            }
            FoundLaunch::Nothing => {
                self.is_over(&manifest).map_err(refuse)?;
                LookupAnswer::Nothing
            }
        })
    }

    fn ack(&self, operation: Uuid) -> Result<(), DispatchError> {
        let Some(manifest) = self.asked(operation)? else {
            return Ok(());
        };
        // For good. What else tells of it is cleared below, or forgotten one day.
        acknowledge_run(&self.machine.state_dir, operation).map_err(store)?;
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

    /// Take back what a launch left that was cut off before its launcher ran. Any other takes the
    /// owner's word for a cleanup: nobody signed this. That goes by what was noted for good, and not by
    /// whether the agent can still be seen: one that ended left its work.
    fn undo(&self, operation: Uuid) -> Answer {
        let Some(manifest) = self.asked(operation).map_err(refuse)? else {
            return self.lookup(operation).map(|_| Value::Null);
        };
        let run = run_of(&self.machine.state_dir, operation);
        if let Some(run) = run.map_err(|error| refuse(store(error)))? {
            if run.is_kept() {
                return Ok(json(still_runs(&run.record)));
            }
        }
        let query = query_of(&manifest);
        said(self.noted(&query).and_then(|(mut host, kind)| {
            let left = LocalExecutor::new(&mut host, kind).undo_launch(&query)?;
            if left.is_none() {
                self.is_over(&manifest)?;
                forget_run(&self.machine.state_dir, operation).map_err(store)?;
            }
            Ok(left)
        }))
    }

    /// The host the launch noted for `query`'s task was made in.
    fn noted(&self, query: &LaunchQuery) -> Result<(H, HostKind), DispatchError> {
        let mut host = (self.host)(HostKind::Standalone);
        let (_claim, note) = host.claim_launch(query.task)?;
        let kind = note.map_or(HostKind::Standalone, |note| HostKind::of(note.record.host));
        Ok(((self.host)(kind), kind))
    }

    fn deliver(&self, board: &Peer, request: &ApprovedRequest) -> Answer {
        let allowed = self.allowed(request).map_err(refuse)?;
        let (ApprovedAction::Deliver { text, .. }, Some(run)) =
            (&allowed.manifest.action, &allowed.run)
        else {
            return Err(refuse(other_action()));
        };
        self.once(
            (board, request),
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

    fn clean(&self, board: &Peer, request: &ApprovedRequest) -> Answer {
        let allowed = self.allowed(request).map_err(refuse)?;
        let (ApprovedAction::Clean { .. }, Some(run)) = (&allowed.manifest.action, &allowed.run)
        else {
            return Err(refuse(other_action()));
        };
        // What is cleaned already is found to be.
        self.once(
            (board, request),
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

    fn merge(&self, board: &Peer, request: &ApprovedRequest) -> Answer {
        let allowed = self.allowed(request).map_err(refuse)?;
        let (ApprovedAction::MergePr { pr, head, way, .. }, Some(run)) =
            (&allowed.manifest.action, &allowed.run)
        else {
            return Err(refuse(other_action()));
        };
        // GitHub merges a commit once.
        self.once(
            (board, request),
            &allowed,
            true,
            || {
                let row = MergeRow {
                    task_id: run.task_id,
                    number: run.number,
                    project: allowed.project.clone(),
                    record: run.record.clone(),
                };
                let only = Some((*pr, head.as_str()));
                merge_here(&mut self.host_of(run).0, &row, method_of(*way), only)
            },
            Result::is_ok,
        )
    }
}

/// A launch that is ready to go.
struct Ready<H> {
    eligible: EligibleDispatch,
    base: Option<String>,
    host: H,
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

/// Something may have been done, and nobody can say so for certain. The board keeps its note of it.
fn uncertain(why: &str) -> RpcError {
    RpcError::new("internal", why)
}

fn stale_link() -> DispatchError {
    let why = "that was meant for an earlier connection of this machine";
    elsewhere("stale-link", why)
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

fn run_with(manifest: &LaunchManifest, project: PathBuf, record: &Dispatch, launched: bool) -> Run {
    let query = query_of(manifest);
    Run {
        operation_id: query.operation_id,
        task_id: query.task,
        number: query.number,
        title: query.title,
        project_id: manifest.project_id.clone(),
        project,
        profile_name: manifest.profile_name.clone(),
        record: local(record),
        launched,
        acknowledged: false,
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
        record: without_command(&launched.record),
        warning: launched.warning.clone(),
    }
}

/// How it is run here stays here.
fn without_command(record: &Dispatch) -> Dispatch {
    Dispatch {
        argv: Vec::new(),
        ..record.clone()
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
