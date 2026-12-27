//! A board opened on another machine than its store: nothing it does may reach a terminal host,
//! git or a joined machine, neither where it is shown nor where the store is.

use std::cell::RefCell;
use std::path::Path;

use uuid::Uuid;

use crate::domain::{acting_as, DomainState, HumanStatus, StoreSignature};
use crate::store::{StoreError, TaskStore};

use super::released::{plan_released, LaunchBlock};
use super::route::{route_without_host, KnownRoute, StartRoute};
use super::seam::{CreatedWorktree, DispatchHost, RootPaneError};
use super::{HostKind, Released};

/// Why a board on another machine launches nothing.
pub const LAUNCHES_ELSEWHERE: &str = "an agent launches only from the board's own machine";

/// The host of such a board. It has none, and knows no way to any other machine.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoDispatchHost;

fn refused() -> String {
    LAUNCHES_ELSEWHERE.to_string()
}

impl DispatchHost for NoDispatchHost {
    fn is_git_repo(&mut self, _: &Path) -> Result<bool, String> {
        Err(refused())
    }

    fn create_worktree(
        &mut self,
        _: &Path,
        _: &str,
        _: Option<&str>,
        _: &str,
    ) -> Result<CreatedWorktree, String> {
        Err(refused())
    }

    fn root_pane(&mut self, _: &str) -> Result<String, RootPaneError> {
        Err(RootPaneError::Failed(refused()))
    }

    fn run_in_pane(&mut self, _: &str, _: &str) -> Result<(), String> {
        Err(refused())
    }
}

/// What is on the board after such a save.
pub struct SavedElsewhere {
    pub state: DomainState,
    pub signature: Option<StoreSignature>,
    /// What the save started. `None` when there was nothing to save.
    pub released: Option<Vec<Released>>,
}

/// Save what such a board changed, as `make` puts it on the state of the store
/// ([`TaskStore::make_and_save`]) with who made it, and start what its completions released in
/// their name, all in the one save.
/// Nothing launches on this machine, now or later: a task that would need an agent here stays ready
/// for the board to start, and no host is asked after the agents that run. One that the owner
/// approved for another machine is started, and its launch is held on the state
/// ([`super::take_launches`]).
pub fn save_releasing_elsewhere<E: From<StoreError>>(
    store: &TaskStore,
    make: impl FnOnce(&DomainState) -> Result<Option<(DomainState, String)>, E>,
) -> Result<SavedElsewhere, E> {
    let by = RefCell::new(String::new());
    let make = |board: &DomainState| {
        let made = make(board);
        made.map(|made| {
            made.map(|(state, actor)| {
                by.replace(actor);
                state
            })
        })
    };
    let (state, signature, planned) = store.make_and_save(make, |merged| {
        let actor = by.take();
        // As if a host were here, which tells a start that would launch from a plain one.
        let blocked = Some(LaunchBlock::Here(LAUNCHES_ELSEWHERE));
        let plan = |merged| plan_released(merged, &actor, HostKind::Herdr, blocked);
        acting_as(&actor, || plan(merged))
    })?;
    Ok(SavedElsewhere {
        state,
        signature,
        released: planned.map(|planned| planned.without_asking()),
    })
}

/// Start on `state`, a copy of such a board, what the completions made on it release there in the
/// name of `actor`, and say which tasks that was, each with the one that released it. As [`save_releasing_elsewhere`] will do it: what
/// is done to them on the copy later is then done to the task the board has by then.
pub fn release_on_a_copy(state: &mut DomainState, actor: &str) -> Vec<(Uuid, Uuid)> {
    let done = state.take_completed();
    let mut started = Vec::new();
    for (id, by) in state.released_ids(&done) {
        let route = state
            .get(id)
            .map(|task| route_without_host(state, task, actor, HostKind::Herdr));
        let launches = matches!(route, Some(KnownRoute::Decided(StartRoute::Dispatch, _)));
        if !launches && state.set_status(id, HumanStatus::Started).is_ok() {
            started.push((id, by));
        }
    }
    started
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Assignee, ProvenanceOrigin, TaskScope};

    #[test]
    fn a_release_starts_plain_tasks_and_leaves_agent_tasks_ready() {
        let dir = std::env::temp_dir().join(format!("tsk-elsewhere-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = TaskStore::new(&dir);
        let mut state = DomainState::new();
        let scope = TaskScope::Project {
            path: "/w/app".into(),
        };
        let mut add = |title: &str| {
            let origin = ProvenanceOrigin::Manual;
            state.create(title, None, scope.clone(), origin, None)
        };
        let [first, plain, agents] = ["first", "plain", "agents"].map(|title| {
            let id = add(title);
            id.expect("create")
        });
        state.assign_numbers_for_persistence();
        for id in [plain, agents] {
            state.set_status(id, HumanStatus::Ready).expect("ready");
            state.set_after_on_create(id, &[1]).expect("after");
        }
        state
            .assign(agents, Some(Assignee::agent("claude")))
            .expect("assign");
        store.save(&state).expect("save");

        let done = save_releasing_elsewhere(&store, |board| {
            let mut local = board.clone();
            local.complete(first).expect("done");
            Ok::<_, StoreError>(Some((local, "box".into())))
        });
        let mut done = done.expect("save");
        assert_eq!(done.released.map(|released| released.len()), Some(2));
        assert_eq!(done.signature, store.state_signature());
        let saved = store.load().expect("load");
        assert_eq!(done.state.tasks(), saved.tasks());
        let status = |id| saved.get(id).expect("task").status;
        assert_eq!(status(first), HumanStatus::Done);
        assert_eq!(status(plain), HumanStatus::Started);
        assert_eq!(status(agents), HumanStatus::Ready);
        assert!(super::super::take_launches(&mut done.state).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The copy on a device goes the way that the board itself will.
    #[test]
    fn a_release_on_a_copy_starts_plain_tasks_and_leaves_agent_tasks_ready() {
        let mut state = DomainState::new();
        let scope = TaskScope::Project {
            path: "/w/app".into(),
        };
        let [first, plain, agents] = ["first", "plain", "agents"].map(|title| {
            let origin = ProvenanceOrigin::Manual;
            let made = state.create(title, None, scope.clone(), origin, None);
            made.expect("create")
        });
        state.assign_numbers_for_persistence();
        for id in [plain, agents] {
            state.set_status(id, HumanStatus::Ready).expect("ready");
            state.set_after_on_create(id, &[1]).expect("after");
        }
        let agent = Some(Assignee::agent("claude"));
        state.assign(agents, agent).expect("assign");
        assert_eq!(release_on_a_copy(&mut state, "laptop"), []);

        state.complete(first).expect("done");
        assert_eq!(release_on_a_copy(&mut state, "laptop"), [(plain, first)]);
        let status = |id| state.get(id).expect("task").status;
        assert_eq!(status(plain), HumanStatus::Started);
        assert_eq!(status(agents), HumanStatus::Ready);
    }
}
