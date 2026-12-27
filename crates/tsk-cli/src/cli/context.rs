//! Who gives a command, where, and on which board: everything a verb would otherwise read from
//! its process. A command another machine relays runs the same verbs with a context of its own.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::agents::{AgentLoadError, AgentProfiles};
use crate::cli::common;
use crate::cli::home::HomeSession;
use crate::context::{snapshot_from_env, InvocationSnapshot};
use crate::dispatch::exec::{BaseChecks, ExecutionRouter};
use crate::dispatch::HostKind;
use crate::domain::{
    Admission, ArtifactDraft, ArtifactError, Assignee, DomainState, EnvId, OperationId,
    ProvenanceOrigin, TaskScope,
};
use crate::repository::{adopt_project, project_of_directory};
use crate::scope::{
    remote_project_key, resolve_flag_scope, resolve_permissive_project_path, ProjectResolveError,
};
use crate::spool::Seen;
use crate::store::{TaskStore, TrashLine};

pub struct InvocationContext {
    /// Who changes are recorded as made by: `you`, or an agent.
    pub actor: String,
    pub scope: InvocationScope,
    /// The other machine the command was given on. The relay gate applies to it.
    pub env_id: Option<EnvId>,
    /// Whether it may reach a terminal host: launch, prompt or clean up after an agent.
    pub allow_dispatch: bool,
    /// The change it stands for in that machine's outbox. It is saved in one with the change.
    pub op_id: Option<OperationId>,
    /// For a change that waited there: what it found when it was made, as far as anyone knows.
    pub seen: Option<Seen>,
    board: Board,
    outcome: Cell<Outcome>,
    relay_refusal: RefCell<Option<String>>,
}

/// Where a command was given.
pub enum InvocationScope {
    Here(InvocationSnapshot),
    /// In a repository on [`InvocationContext::env_id`], by each path that names it there, or
    /// outside any.
    There {
        roots: Vec<String>,
    },
}

/// Which board a command works on.
enum Board {
    /// `--state-dir`, or the default one.
    AsAsked,
    /// This one, whatever the command line says.
    At(PathBuf),
    /// A copy in memory. Nothing is read from or written to a store; `config.toml` is still
    /// read from `state_dir`.
    Copy {
        state: Box<RefCell<DomainState>>,
        state_dir: PathBuf,
    },
    /// The one of the Home that this machine was joined to. No store here is opened.
    Home(Rc<HomeSession>),
}

/// What became of the change [`InvocationContext::op_id`] names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Nothing was saved, so it is not counted.
    Unsaved,
    /// It is counted, and what it changed is saved with that.
    Saved,
    /// It was applied before. Nothing changed.
    Repeated,
    /// It is from a link that is over. Nothing changed.
    OtherLink,
}

impl InvocationContext {
    /// This process, as its environment and working directory have it.
    pub fn from_process() -> Self {
        Self {
            scope: InvocationScope::Here(snapshot_from_env()),
            ..Self::of(&crate::domain::actor_from_env())
        }
    }

    /// `actor` on this machine, outside any repository.
    pub(crate) fn of(actor: &str) -> Self {
        Self {
            actor: actor.to_string(),
            scope: InvocationScope::Here(InvocationSnapshot {
                default_scope: TaskScope::Global,
                this_repo: None,
                title_prefill: None,
                provenance: ProvenanceOrigin::Capture,
            }),
            env_id: None,
            allow_dispatch: true,
            op_id: None,
            seen: None,
            board: Board::AsAsked,
            outcome: Cell::new(Outcome::Unsaved),
            relay_refusal: RefCell::new(None),
        }
    }

    /// `actor` on the machine `env`, working on the board in `state_dir`.
    pub(crate) fn relayed(
        env: EnvId,
        actor: String,
        roots: Vec<String>,
        state_dir: PathBuf,
    ) -> Self {
        Self {
            scope: InvocationScope::There { roots },
            env_id: Some(env),
            allow_dispatch: false,
            board: Board::At(state_dir),
            ..Self::of(&actor)
        }
    }

    /// `actor` on this very machine, `env` to its board, working on a copy of that board.
    pub(crate) fn on_copy(
        env: EnvId,
        actor: String,
        roots: Vec<String>,
        state: DomainState,
        state_dir: PathBuf,
    ) -> Self {
        let state = Box::new(RefCell::new(state));
        Self {
            board: Board::Copy { state, state_dir },
            ..Self::relayed(env, actor, roots, PathBuf::new())
        }
    }

    /// `actor` on a machine that works on the board of its Home.
    pub(crate) fn at_home(actor: &str, session: Rc<HomeSession>) -> Self {
        Self {
            allow_dispatch: false,
            board: Board::Home(session),
            ..Self::of(actor)
        }
    }

    /// The board of Home, on a machine that was joined to one.
    pub(crate) fn home(&self) -> Option<&HomeSession> {
        match &self.board {
            Board::Home(session) => Some(session),
            _ => None,
        }
    }

    pub(crate) fn home_session(&self) -> Option<Rc<HomeSession>> {
        match &self.board {
            Board::Home(session) => Some(Rc::clone(session)),
            _ => None,
        }
    }

    /// The agent profiles a task can be assigned to: the ones where the board is.
    pub(crate) fn profiles(&self, state_dir: &Path) -> Result<AgentProfiles, AgentLoadError> {
        match self.home() {
            Some(home) => Ok(AgentProfiles::named(&home.board().agents)),
            None => AgentProfiles::load(state_dir),
        }
    }

    pub(crate) fn assignee(&self, state_dir: &Path, name: &str) -> Result<Assignee, String> {
        let profiles = self
            .profiles(state_dir)
            .map_err(|error| error.to_string())?;
        profiles.resolve_assignee(name)
    }

    /// What tells whether a base is a branch. Home takes any name that could be one: it runs no
    /// git for another machine.
    pub(crate) fn base_checks(&self, state_dir: &Path) -> BaseChecks {
        match self.home() {
            Some(_) => BaseChecks::unchecked(),
            None => BaseChecks::through(ExecutionRouter::linked(state_dir)),
        }
    }

    pub(crate) fn outcome(&self) -> Outcome {
        self.outcome.get()
    }

    pub(crate) fn take_relay_refusal(&self) -> Option<String> {
        self.relay_refusal.borrow_mut().take()
    }

    /// The copy as the commands run on it left it.
    pub(crate) fn into_copy(self) -> Option<DomainState> {
        match self.board {
            Board::Copy { state, .. } => Some(state.into_inner()),
            _ => None,
        }
    }

    /// The state directory to use where the command line asks for `asked`.
    pub(crate) fn state_dir(&self, asked: Option<PathBuf>) -> PathBuf {
        match &self.board {
            Board::AsAsked | Board::Home(_) => common::state_dir_or_default(asked),
            Board::At(state_dir) | Board::Copy { state_dir, .. } => state_dir.clone(),
        }
    }

    pub(crate) fn store(&self, asked: Option<PathBuf>) -> TaskStore {
        TaskStore::new(self.state_dir(asked))
    }

    pub(crate) fn load(&self, store: &TaskStore) -> Result<DomainState, String> {
        match &self.board {
            Board::Copy { state, .. } => Ok(state.borrow().clone()),
            Board::Home(home) => Ok(home.state()),
            _ => store.load().map_err(|error| error.to_string()),
        }
    }

    pub(crate) fn load_trash(&self, store: &TaskStore) -> Result<Vec<TrashLine>, String> {
        match &self.board {
            Board::Copy { .. } | Board::Home(_) => Ok(Vec::new()),
            _ => store.load_trash().map_err(|error| error.to_string()),
        }
    }

    /// [`TaskStore::locked_transition_if_changed`], counting [`Self::op_id`] in the same save.
    /// A refusal counts too, or it would be asked again for ever.
    pub(crate) fn transition<T>(
        &self,
        store: &TaskStore,
        change: impl FnOnce(&mut DomainState) -> Result<(T, bool), String>,
    ) -> Result<T, String> {
        if let Board::Home(home) = &self.board {
            return home.transition(&self.actor, change);
        }
        if let Board::Copy { state, .. } = &self.board {
            let mut state = state.borrow_mut();
            let mut next = state.clone();
            let (result, changed) = change(&mut next)?;
            if changed {
                if let Some(env) = &self.env_id {
                    if let Err(reason) = crate::cli::env::remote_board::policy::check_relayed_armed(
                        &state, &next, env,
                    ) {
                        self.relay_refusal.replace(Some(reason));
                        return Err("refused by relay policy".into());
                    }
                }
                *state = next;
            }
            return Ok(result);
        }
        let Some(operation) = &self.op_id else {
            let mut armed_refusal = None;
            let result = store.locked_transition_if_changed(|state| {
                let before = self.env_id.as_ref().map(|_| state.clone());
                let (result, changed) = change(state)?;
                if changed {
                    if let (Some(env), Some(before)) = (&self.env_id, before.as_ref()) {
                        if let Err(reason) =
                            crate::cli::env::remote_board::policy::check_relayed_armed(
                                before, state, env,
                            )
                        {
                            *state = before.clone();
                            armed_refusal = Some(reason);
                            return Ok((None, false));
                        }
                    }
                }
                Ok((Some(result), changed))
            })?;
            if let Some(reason) = armed_refusal {
                self.relay_refusal.replace(Some(reason));
                return Err("refused by relay policy".into());
            }
            return Ok(result.expect("saved without refusal"));
        };
        let mut armed_refusal = None;
        let result = store.locked_transition_if_changed(|state| {
            match state.admit(operation) {
                Admission::New => {}
                Admission::Applied => {
                    self.outcome.set(Outcome::Repeated);
                    return Err("this change was applied before".into());
                }
                Admission::OtherLink => {
                    self.outcome.set(Outcome::OtherLink);
                    return Err("this change is from an earlier link".into());
                }
            }
            let counted = state.clone();
            let (result, changed) = change(state)?;
            if changed {
                if let Some(env) = &self.env_id {
                    if let Err(reason) = crate::cli::env::remote_board::policy::check_relayed_armed(
                        &counted, state, env,
                    ) {
                        *state = counted;
                        armed_refusal = Some(reason);
                        return Ok((None, true));
                    }
                }
            } else {
                *state = counted;
            }
            Ok((Some(result), true))
        })?;
        self.outcome.set(Outcome::Saved);
        if let Some(reason) = armed_refusal {
            self.relay_refusal.replace(Some(reason));
            return Err("refused by relay policy".into());
        }
        Ok(result.expect("saved without refusal"))
    }

    pub(crate) fn host_kind(&self) -> HostKind {
        if self.allow_dispatch {
            HostKind::detect()
        } else {
            HostKind::Standalone
        }
    }

    /// The invocation as `add` and the project verbs read it.
    pub(crate) fn snapshot(&self) -> InvocationSnapshot {
        match &self.scope {
            InvocationScope::Here(snapshot) => snapshot.clone(),
            InvocationScope::There { .. } => Self::of(&self.actor).snapshot(),
        }
    }

    /// The scope a listing reads when the command names none.
    pub(crate) fn default_scope(&self, domain: &DomainState) -> TaskScope {
        if let Some(home) = self.home() {
            return home.scope(domain);
        }
        match (&self.scope, &self.env_id) {
            (InvocationScope::Here(snapshot), _) => {
                let mut scope = snapshot.default_scope.clone();
                if let TaskScope::Project { path } = &mut scope {
                    if let Some(project) = project_of_directory(path, domain) {
                        *path = project;
                    }
                }
                crate::scope::adopt_checkout(&mut scope, domain);
                scope
            }
            (InvocationScope::There { roots }, Some(env)) => {
                let known = roots.iter().find_map(|root| domain.project_at(env, root));
                known
                    .or_else(|| remote_project_key(env, roots.first()?))
                    .map_or(TaskScope::Global, |path| TaskScope::Project { path })
            }
            (InvocationScope::There { .. }, None) => TaskScope::Global,
        }
    }

    /// The project `-p <token>` names. A path is one of the machine the command was given on.
    pub(crate) fn project(
        &self,
        token: &str,
        domain: &DomainState,
    ) -> Result<String, ProjectResolveError> {
        if let Some(home) = self.home() {
            return home.project(token, domain);
        }
        if let Some(there) = self
            .env_id
            .as_ref()
            .and_then(|env| Some((env, remote_project_key(env, token)?)))
        {
            let (env, key) = there;
            return Ok(domain.project_at(env, token).unwrap_or(key));
        }
        let snapshot = match &self.scope {
            InvocationScope::Here(snapshot) => Some(snapshot),
            InvocationScope::There { .. } => None,
        };
        resolve_permissive_project_path(token, domain, snapshot)
    }

    /// The project a new task goes to that says `project`, or nothing.
    pub(crate) fn new_task_scope(
        &self,
        project: Option<&str>,
        global: bool,
        domain: &DomainState,
    ) -> Result<TaskScope, ProjectResolveError> {
        if let Some(home) = self.home() {
            return match project {
                Some(token) => home
                    .project(token, domain)
                    .map(|path| TaskScope::Project { path }),
                None if global => Ok(TaskScope::Global),
                None => Ok(home.scope(domain)),
            };
        }
        let mut snapshot = self.snapshot();
        adopt_project(&mut snapshot, domain);
        resolve_flag_scope(project, global, domain, &snapshot)
    }

    /// An artifact given with the command. A path is one of the machine it was given on.
    pub(crate) fn artifact(
        &self,
        target: &str,
        label: Option<&str>,
    ) -> Result<ArtifactDraft, ArtifactError> {
        let here = self.home().map(HomeSession::machine);
        ArtifactDraft::on(here.as_ref().or(self.env_id.as_ref()), target, label)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn a_relayed_change_and_its_count_are_one_save() {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "tsk-cli-context-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let store = TaskStore::new(&dir);
        let env = EnvId::parse("devbox-664a1c4a").expect("id");
        let link = uuid::Uuid::new_v4();
        store
            .locked_transition(|state| {
                state.register_environment(&env, "devbox").expect("name");
                state.begin_link(&env, link);
                Ok(())
            })
            .expect("save");
        let relayed = |link, seq| {
            let actor = "claude".to_string();
            let mut context =
                InvocationContext::relayed(env.clone(), actor, Vec::new(), dir.clone());
            let env = env.clone();
            context.op_id = Some(OperationId { env, link, seq });
            context
        };
        let hide = |context: &InvocationContext, name: &str| {
            context.transition(&store, |state| Ok(((), state.hide_assignee(name))))
        };
        let on_disk = || {
            let state = store.load().expect("load");
            (
                state.hidden_assignees().len(),
                state.environments()[&env].applied_seq,
            )
        };

        let saves = store.durable_saves();
        let context = relayed(link, 1);
        store.fail_next_save();
        hide(&context, "dana").expect_err("the save fails");
        assert_eq!(context.outcome(), Outcome::Unsaved);
        assert_eq!(on_disk(), (0, 0), "neither without the other");
        hide(&context, "dana").expect("again");
        assert_eq!(context.outcome(), Outcome::Saved);
        assert_eq!((on_disk(), store.durable_saves() - saves), ((1, 1), 1));

        let context = relayed(link, 1);
        hide(&context, "sam").expect_err("applied before");
        assert_eq!(context.outcome(), Outcome::Repeated);
        let context = relayed(uuid::Uuid::new_v4(), 2);
        hide(&context, "sam").expect_err("another link");
        assert_eq!(context.outcome(), Outcome::OtherLink);
        assert_eq!(on_disk(), (1, 1));

        // One that is refused is dealt with, and leaves nothing of itself behind.
        let context = relayed(link, 2);
        let refused = context.transition(&store, |state| {
            state.hide_assignee("half done");
            Ok(("refused", false))
        });
        assert_eq!(refused, Ok("refused"));
        assert_eq!((context.outcome(), on_disk()), (Outcome::Saved, (1, 2)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
