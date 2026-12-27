//! The branches a task's base may name: those of its repository on the machine it runs on.

use std::path::PathBuf;

use crate::domain::{DomainState, EnvId, TaskScope};

use super::super::check::checkout_there;
use super::{EnvironmentExecutor, ExecutionRouter};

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
        let project = checkout_there(state, scope, &env)?;
        Ok(Some(Self { env, project }))
    }
}

/// Bases checked before the store's lock is taken, since a fetch or another machine takes long.
/// Under the lock [`Self::check`] goes by what they said.
#[derive(Debug, Default)]
pub struct BaseChecks {
    router: ExecutionRouter,
    /// The bases whose refs on this machine's disk were refreshed.
    refreshed: Vec<(TaskScope, String)>,
    answers: Vec<(BaseAt, String, Result<(), String>)>,
    /// Nothing here can tell: the board is on another machine.
    unchecked: bool,
}

impl BaseChecks {
    pub fn through(router: ExecutionRouter) -> Self {
        Self {
            router,
            ..Self::default()
        }
    }

    /// Takes every base, for a board on another machine, which looks at it there.
    pub fn unchecked() -> Self {
        Self {
            unchecked: true,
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
        if self.unchecked {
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
                    let mut machine = self.router.remote(&at.env);
                    let answer = machine.validate_base(&at.project, base);
                    self.answers.push((at, base.to_string(), answer));
                }
            }
            // Said again under the lock.
            Err(_) => {}
        }
    }

    fn answer(&self, at: &BaseAt, base: &str) -> Option<&Result<(), String>> {
        self.answers
            .iter()
            .find(|(asked, name, _)| asked == at && name == base)
            .map(|(_, _, answer)| answer)
    }

    /// Whether `base` is a branch of the task's repository. Asks no other machine.
    pub fn check(
        &self,
        state: &DomainState,
        scope: &TaskScope,
        env: Option<&EnvId>,
        base: &str,
    ) -> Result<(), String> {
        if self.unchecked {
            return Ok(());
        }
        match BaseAt::of(state, scope, env)? {
            None => crate::git_base::validate_task_base(state, scope, base),
            Some(at) => self.answer(&at, base).cloned().unwrap_or_else(|| {
                Err("the task moved to another machine meanwhile; try again".into())
            }),
        }
    }
}
