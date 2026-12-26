//! The branches of repositories on linked machines, as each machine last listed them. The board
//! never asks for them on its event loop.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::dispatch::exec::{BaseAt, Branches, EnvironmentExecutor, ExecutionRouter};
use crate::domain::{DomainState, EnvId, TaskScope};
use crate::worker_hub::{WorkerEvent, WorkerWaker};

/// Why a board shown on another machine than its own takes no base: the repositories, and the
/// links to those of other machines, are there.
pub const BASES_ELSEWHERE: &str = "a base is chosen only on the board's own machine";

/// Why it chooses no machine for a task either: which one runs a program is not for another
/// machine to say.
pub const RUNS_ELSEWHERE: &str = "where a task runs is chosen only on the board's own machine";

/// Clones share the lists. The default one knows no other machine.
#[derive(Debug, Clone, Default)]
pub struct LinkedBranches {
    router: ExecutionRouter,
    waker: WorkerWaker,
    lists: Arc<Mutex<Lists>>,
}

#[derive(Debug, Default)]
struct Lists {
    known: BTreeMap<BaseAt, Branches>,
    asking: BTreeSet<BaseAt>,
    /// Why the last list asked for did not come.
    failed: BTreeMap<BaseAt, String>,
}

impl LinkedBranches {
    pub fn new(router: ExecutionRouter, waker: WorkerWaker) -> Self {
        Self {
            router: router.waiting(),
            waker,
            lists: Arc::default(),
        }
    }

    fn lists(&self) -> MutexGuard<'_, Lists> {
        self.lists.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The branches last listed there.
    pub fn known(&self, at: &BaseAt) -> Option<Branches> {
        self.lists().known.get(at).cloned()
    }

    /// Ask the machine, and remember the answer. It takes as long as a fetch there does, so
    /// never call it on the event loop.
    pub(crate) fn list(&self, at: &BaseAt) -> Result<Branches, String> {
        let listed = self.router.remote(&at.env).branches(&at.project);
        let mut lists = self.lists();
        match &listed {
            Ok(branches) => {
                lists.failed.remove(at);
                lists.known.insert(at.clone(), branches.clone());
            }
            Err(reason) => {
                lists.failed.insert(at.clone(), reason.clone());
            }
        }
        listed
    }

    fn ask(&self, at: &BaseAt) {
        if !self.lists().asking.insert(at.clone()) {
            return;
        }
        let (branches, at) = (self.clone(), at.clone());
        std::thread::spawn(move || {
            let _ = branches.list(&at);
            branches.lists().asking.remove(&at);
            branches.waker.wake(WorkerEvent::BranchLookup);
        });
    }

    /// Whether `base` is a branch of the repository of a task in `scope`, sent to `env` itself.
    /// One on another machine goes by its last list. Without one, this asks for it and refuses
    /// for now.
    pub fn check(
        &self,
        state: &DomainState,
        scope: &TaskScope,
        env: Option<&EnvId>,
        base: &str,
    ) -> Result<(), String> {
        if crate::scope::projects_elsewhere() {
            return Err(BASES_ELSEWHERE.into());
        }
        let Some(at) = BaseAt::of(state, scope, env)? else {
            return crate::git_base::validate_task_base(scope, base, false);
        };
        let known = self.known(&at);
        if known.is_some_and(|branches| branches.names.iter().any(|name| name == base)) {
            return Ok(());
        }
        // It may be newer than the list.
        self.ask(&at);
        let name = state.environment_name(&at.env);
        let mut lists = self.lists();
        Err(match (lists.failed.remove(&at), lists.known.get(&at)) {
            (Some(reason), _) => reason,
            (None, Some(_)) => format!("unknown base branch {base} on {name}"),
            (None, None) => format!("asking {name} for its branches; try again in a moment"),
        })
    }
}
