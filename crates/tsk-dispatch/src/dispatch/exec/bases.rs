//! The branches a task's base may name: those of its repository on the machine it runs on.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::domain::{DomainState, EnvId, TaskScope};

use super::super::check::project_there;
use super::ExecutionRouter;

/// The repository of a task on a joined machine.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BaseAt {
    pub env: EnvId,
    pub project: PathBuf,
}

impl BaseAt {
    /// Where the branches of a task in `scope`, sent to `env` itself, are. `None` for a
    /// repository on this machine, and for the desk.
    pub fn of(
        state: &DomainState,
        scope: &TaskScope,
        env: Option<&EnvId>,
    ) -> Result<Option<Self>, String> {
        if *scope == TaskScope::Global {
            return Ok(None);
        }
        let Some(env) = state.env_for(scope, env) else {
            return Ok(None);
        };
        let project = project_there(state, scope, &env)?;
        Ok(Some(Self { env, project }))
    }
}

/// What is known of a base in a repository on another machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BaseWord {
    /// It is a branch there.
    Known,
    /// It is none, as that machine says it.
    Unknown(String),
    /// Nobody there could say. The base is taken: a launch looks at it again.
    Nobody,
}

/// Why there is no list of the branches on another machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotListed {
    /// The machine says so.
    Refused(String),
    /// It is not there to say.
    Nobody(String),
}

impl NotListed {
    pub fn reason(&self) -> &str {
        match self {
            Self::Refused(reason) | Self::Nobody(reason) => reason,
        }
    }
}

/// Asks the Home of a board that is there about a base of a task in a scope, sent to a machine.
type AskHome = dyn Fn(&TaskScope, Option<&EnvId>, &str) -> BaseWord;

/// Bases checked before the store's lock is taken, since a fetch or another machine takes long.
/// Under the lock [`Self::check`] goes by what they said.
#[derive(Default)]
pub struct BaseChecks {
    router: ExecutionRouter,
    /// The bases whose refs on this machine's disk were refreshed.
    refreshed: Vec<(TaskScope, String)>,
    answers: Vec<(BaseAt, String, BaseWord)>,
    /// For a board on another machine. Its projects are not looked for on this one.
    home: Option<Box<AskHome>>,
    told: Vec<(TaskScope, Option<EnvId>, String, BaseWord)>,
}

impl BaseChecks {
    /// For the board of this machine.
    pub fn through(router: ExecutionRouter) -> Self {
        Self {
            router,
            ..Self::default()
        }
    }

    /// For a board on another machine.
    pub fn at_home(ask: impl Fn(&TaskScope, Option<&EnvId>, &str) -> BaseWord + 'static) -> Self {
        Self {
            home: Some(Box::new(ask)),
            ..Self::default()
        }
    }

    /// Refresh what `base` needs, for a task in `scope` sent to `env` itself: the refs on this
    /// machine's disk, or another machine's answer.
    pub fn prepare(
        &mut self,
        state: &DomainState,
        scope: &TaskScope,
        env: Option<&EnvId>,
        base: &str,
    ) {
        if let Some(ask) = &self.home {
            if self.told(scope, env, base).is_none() {
                let word = ask(scope, env, base);
                let asked = (scope.clone(), env.cloned(), base.to_string(), word);
                self.told.push(asked);
            }
            return;
        }
        match BaseAt::of(state, scope, env) {
            Ok(None) => {
                let refresh = (scope.clone(), base.to_string());
                if !self.refreshed.contains(&refresh) {
                    crate::git_base::refresh_task_base(state, scope, base);
                    self.refreshed.push(refresh);
                }
            }
            Ok(Some(at)) => {
                if self.answer(&at, base).is_none() {
                    let word = self.router.remote(&at.env).knows_base(&at.project, base);
                    self.answers.push((at, base.to_string(), word));
                }
            }
            // Said again under the lock.
            Err(_) => {}
        }
    }

    fn answer(&self, at: &BaseAt, base: &str) -> Option<&BaseWord> {
        self.answers
            .iter()
            .find(|(asked, name, _)| asked == at && name == base)
            .map(|(_, _, word)| word)
    }

    fn told(&self, scope: &TaskScope, env: Option<&EnvId>, base: &str) -> Option<&BaseWord> {
        self.told
            .iter()
            .find(|(of, on, name, _)| (of, on.as_ref(), name.as_str()) == (scope, env, base))
            .map(|(_, _, _, word)| word)
    }

    /// Whether a task in `scope` may have `base`: only what its machine says is no branch is
    /// refused. Asks no other machine.
    pub fn check(
        &self,
        state: &DomainState,
        scope: &TaskScope,
        env: Option<&EnvId>,
        base: &str,
    ) -> Result<(), String> {
        let word = if self.home.is_some() {
            self.told(scope, env, base)
        } else {
            match BaseAt::of(state, scope, env)? {
                None => return crate::git_base::validate_task_base(state, scope, base),
                Some(at) => self.answer(&at, base),
            }
        };
        match word {
            Some(BaseWord::Unknown(why)) => Err(why.clone()),
            // The task may have moved to another machine meanwhile, which nobody asked.
            Some(BaseWord::Known | BaseWord::Nobody) | None => Ok(()),
        }
    }
}
