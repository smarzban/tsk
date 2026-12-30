//! Who gives a command, where, and on which board: everything a verb would otherwise read from
//! its process. On a machine that was joined to a Home the same verbs work on the board there.

use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::agents::{AgentLoadError, AgentProfiles};
use crate::cli::common;
use crate::cli::home::words::split_home;
use crate::cli::home::HomeSession;
use crate::cli::parser::parse_after;
use crate::context::{snapshot_from_env, InvocationSnapshot};
use crate::dispatch::exec::{home_router, BaseChecks};
use crate::dispatch::HostKind;
use crate::domain::{
    ArtifactDraft, ArtifactError, Assignee, DomainState, ProvenanceOrigin, TaskScope,
};
use crate::repository::{adopt_project, project_of_directory};
use crate::scope::{resolve_flag_scope, resolve_permissive_project_path, ProjectResolveError};
use crate::signing::OwnerKey;
use crate::store::{TaskStore, TrashLine};

pub struct InvocationContext {
    /// Who changes are recorded as made by: `you`, or an agent.
    pub actor: String,
    /// Where the command was given.
    pub scope: InvocationSnapshot,
    /// Whether it may reach a terminal host: launch, prompt or clean up after an agent.
    pub allow_dispatch: bool,
    /// The board of the Home that this machine was joined to: no store here is opened then.
    /// `None` works on the one of `--state-dir`, or the default one.
    home: Option<Rc<HomeSession>>,
}

impl InvocationContext {
    /// This process, as its environment and working directory have it.
    pub fn from_process() -> Self {
        Self {
            scope: snapshot_from_env(),
            ..Self::of(&crate::domain::actor_from_env())
        }
    }

    /// `actor` on this machine, outside any repository.
    pub(crate) fn of(actor: &str) -> Self {
        Self {
            actor: actor.to_string(),
            scope: InvocationSnapshot {
                default_scope: TaskScope::Global,
                this_repo: None,
                title_prefill: None,
                provenance: ProvenanceOrigin::Capture,
            },
            allow_dispatch: true,
            home: None,
        }
    }

    /// `actor` on a machine that works on the board of its Home.
    pub(crate) fn at_home(actor: &str, session: Rc<HomeSession>) -> Self {
        Self {
            allow_dispatch: false,
            home: Some(session),
            ..Self::of(actor)
        }
    }

    /// The board of Home, on a machine that was joined to one.
    pub(crate) fn home(&self) -> Option<&HomeSession> {
        self.home.as_deref()
    }

    pub(crate) fn home_session(&self) -> Option<Rc<HomeSession>> {
        self.home.clone()
    }

    /// `word` without the name of the Home it works on, where it is a task of that: `T12` of
    /// `work:T12`. Any other word is as it was.
    pub(crate) fn own_task<'a>(&self, word: &'a str) -> &'a str {
        let own = self.home().and_then(HomeSession::called);
        let named =
            split_home(word).filter(|(home, rest)| Some(home) == own && parse_after(rest).is_ok());
        named.map_or(word, |(_, rest)| rest)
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

    /// What tells whether a base is a branch: git here, or the runner that the task goes to. Of
    /// one that nobody could tell, any name that could be a branch is taken.
    pub(crate) fn base_checks(&self, state_dir: &Path) -> BaseChecks {
        match self.home_session() {
            Some(home) => {
                BaseChecks::at_home(move |scope, env, base| home.knows_base(scope, env, base))
            }
            // It only looks, which takes no approval.
            None => BaseChecks::through(home_router(state_dir, false)),
        }
    }

    /// The state directory to use where the command line asks for `asked`.
    pub(crate) fn state_dir(&self, asked: Option<PathBuf>) -> PathBuf {
        common::state_dir_or_default(asked)
    }

    /// The owner's key for the board. With a Home it is that Home's own, and no other one ever stands
    /// in for it.
    pub(crate) fn owner_key(&self, asked: Option<PathBuf>) -> io::Result<Option<OwnerKey>> {
        match self.home() {
            Some(home) => OwnerKey::read_of(home.home_dir(), home.home_id()),
            None => OwnerKey::read(&self.state_dir(asked)),
        }
    }

    /// [`Self::owner_key`], made now when there is none.
    pub(crate) fn make_owner_key(&self, asked: Option<PathBuf>) -> io::Result<OwnerKey> {
        match self.home() {
            Some(home) => OwnerKey::read_or_make_of(home.home_dir(), home.home_id()),
            None => OwnerKey::read_or_make(&self.state_dir(asked)),
        }
    }

    pub(crate) fn store(&self, asked: Option<PathBuf>) -> TaskStore {
        TaskStore::new(self.state_dir(asked))
    }

    pub(crate) fn load(&self, store: &TaskStore) -> Result<DomainState, String> {
        match self.home() {
            Some(home) => Ok(home.state()),
            None => store.load().map_err(|error| error.to_string()),
        }
    }

    pub(crate) fn load_trash(&self, store: &TaskStore) -> Result<Vec<TrashLine>, String> {
        match self.home() {
            Some(_) => Ok(Vec::new()),
            None => store.load_trash().map_err(|error| error.to_string()),
        }
    }

    /// [`TaskStore::locked_transition_if_changed`], or the same on the board of Home.
    pub(crate) fn transition<T>(
        &self,
        store: &TaskStore,
        change: impl FnOnce(&mut DomainState) -> Result<(T, bool), String>,
    ) -> Result<T, String> {
        match self.home() {
            Some(home) => home.transition(&self.actor, change),
            None => store.locked_transition_if_changed(change),
        }
    }

    pub(crate) fn host_kind(&self) -> HostKind {
        if self.allow_dispatch {
            HostKind::detect()
        } else {
            HostKind::Standalone
        }
    }

    /// The scope a listing reads when the command names none.
    pub(crate) fn default_scope(&self, domain: &DomainState) -> TaskScope {
        if let Some(home) = self.home() {
            return home.scope(domain);
        }
        let mut scope = self.scope.default_scope.clone();
        if let TaskScope::Project { path } = &mut scope {
            if let Some(project) = project_of_directory(path, domain) {
                *path = project;
            }
        }
        crate::scope::adopt_checkout(&mut scope, domain);
        scope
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
        resolve_permissive_project_path(token, domain, Some(&self.scope))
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
                    .project_of_new(token, domain)
                    .map(|path| TaskScope::Project { path }),
                None if global => Ok(TaskScope::Global),
                None => Ok(home.scope(domain)),
            };
        }
        let mut snapshot = self.scope.clone();
        adopt_project(&mut snapshot, domain);
        resolve_flag_scope(project, global, domain, &snapshot)
    }

    /// An artifact given with the command. A path is one of the machine it was given on.
    pub(crate) fn artifact(
        &self,
        target: &str,
        label: Option<&str>,
    ) -> Result<ArtifactDraft, ArtifactError> {
        let machine = self.home().map(HomeSession::machine);
        ArtifactDraft::on(machine.as_ref(), target, label)
    }
}
