//! Launches recorded on the board as it is when they land, not as it was when they started.

use std::path::{Path, PathBuf};

use uuid::Uuid;

use super::kit::{profiles, FakeHost};
use crate::agents::AgentProfiles;
use crate::dispatch::{
    check_with_host, dispatch_and_save, save_cleaned, save_recording, save_releasing_with_host,
    DispatchError, DispatchResult, HostKind, KeptState, Released, ReleasedStart,
};
use crate::domain::{
    CleanupOutcome, Dispatch, DomainState, HumanStatus, ProvenanceOrigin, TaskScope,
};
use crate::store::TaskStore;

/// A store holding assigned tasks in one project, and its profiles.
pub(super) struct Board {
    pub(super) dir: PathBuf,
    pub(super) store: TaskStore,
    pub(super) profiles: AgentProfiles,
    pub(super) ids: Vec<Uuid>,
}

impl Drop for Board {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn project() -> TaskScope {
    TaskScope::Project {
        path: "/repos/app".into(),
    }
}

impl Board {
    pub(super) fn new(count: usize) -> Self {
        let (dir, profiles) = profiles();
        let store = TaskStore::new(&dir);
        let mut state = DomainState::new();
        let ids = (1..=count)
            .map(|n| {
                state
                    .create_assigned(
                        format!("task {n}"),
                        None,
                        project(),
                        ProvenanceOrigin::Manual,
                        None,
                        Some("implementer".into()),
                    )
                    .expect("create")
            })
            .collect();
        store.reload_merge_save(&mut state).expect("seed");
        Self {
            dir,
            store,
            profiles,
            ids,
        }
    }

    /// T1 releases every other task, all ready and assigned.
    pub(super) fn releasing(count: usize) -> Self {
        let board = Self::new(count);
        write(&board.dir, |state| {
            for id in &board.ids[1..] {
                state.set_after(*id, &[1]).expect("after");
            }
        });
        write(&board.dir, |state| {
            for id in &board.ids[1..] {
                state.set_status(*id, HumanStatus::Ready).expect("ready");
            }
        });
        board
    }

    /// Dispatch T1 the way `tsk dispatch` does, `meanwhile` running in another process as the
    /// agent launches.
    fn dispatch(
        &self,
        host: &mut FakeHost,
        mut meanwhile: impl FnMut(&Path) + 'static,
    ) -> Result<DispatchResult, DispatchError> {
        let mut state = self.store.load().expect("load");
        let job = check_with_host(
            &state,
            self.ids[0],
            &self.profiles,
            false,
            HostKind::Herdr,
            host,
        )?;
        let dir = self.dir.clone();
        host.on_run = Some(Box::new(move |_| meanwhile(&dir)));
        dispatch_and_save(&self.store, &mut state, job, None, host)
    }

    /// Mark T1 done and launch what it releases, `meanwhile` running before each launch is
    /// refused or runs, with its number from 1.
    fn done(
        &self,
        host: &mut FakeHost,
        mut meanwhile: impl FnMut(&Path, usize) + 'static,
    ) -> Vec<Released> {
        let mut state = self.store.load().expect("load");
        state.complete(self.ids[0]).expect("done");
        let dir = self.dir.clone();
        host.on_run = Some(Box::new(move |run| meanwhile(&dir, run)));
        save_releasing_with_host(&self.store, &mut state, "you", HostKind::Herdr, None, host)
            .expect("the done saves")
    }

    pub(super) fn saved(&self, index: usize) -> crate::domain::Task {
        let state = self.store.load().expect("load");
        state.get(self.ids[index]).expect("task").clone()
    }
}

/// A change another process makes and saves.
pub(super) fn write(dir: &Path, change: impl FnOnce(&mut DomainState)) {
    let store = TaskStore::new(dir);
    let mut state = store.load().expect("load elsewhere");
    change(&mut state);
    store.reload_merge_save(&mut state).expect("save elsewhere");
}

fn git_host() -> FakeHost {
    FakeHost {
        git: true,
        ..FakeHost::default()
    }
}

pub(super) fn elsewhere() -> Dispatch {
    Dispatch {
        argv: vec!["runner".into()],
        worktree: "/tmp/elsewhere".into(),
        branch: "tsk/elsewhere".into(),
        base: Some("main".into()),
        base_ref: None,
        base_commit: None,
        base_remote: None,
        host: crate::domain::AgentHost::Herdr,
        session: "w1".into(),
        at: std::time::SystemTime::UNIX_EPOCH,
        cleaned: false,
        env: None,
        operation_id: None,
    }
}

#[test]
fn an_edit_while_the_agent_launches_costs_neither_the_edit_nor_the_launch() {
    let board = Board::new(1);
    let id = board.ids[0];
    let mut host = git_host();
    let result = board
        .dispatch(&mut host, move |dir| {
            write(dir, |state| {
                state.add_step(id, "read the logs").expect("step");
            });
        })
        .expect("recorded");
    assert_eq!((result.status, result.kept), (HumanStatus::Started, None));
    assert_eq!(result.warning, None);
    let task = board.saved(0);
    assert_eq!(task.status, HumanStatus::Started);
    assert_eq!(task.dispatch, Some(result.record));
    assert_eq!(task.steps.len(), 1, "the step stays");
    assert_eq!(host.removed_herdr, 0, "the launch stands");
}

#[test]
fn what_someone_made_of_the_task_while_its_agent_launched_stays() {
    type Change = fn(&mut DomainState, Uuid);
    let cases: [(Change, KeptState, &str); 4] = [
        (
            |state, id| state.complete(id).expect("done"),
            KeptState::Status(HumanStatus::Done),
            "T1 stays done: it changed while its agent launched",
        ),
        (
            |state, id| {
                state.archive_task(id).expect("archive");
            },
            KeptState::Archived,
            "T1 stays archived: it changed while its agent launched",
        ),
        (
            |state, id| state.soft_delete(id).expect("delete"),
            KeptState::Deleted,
            "T1 stays deleted: it changed while its agent launched",
        ),
        // The launched agent's own start may land first.
        (
            |state, id| state.set_status(id, HumanStatus::Started).expect("start"),
            KeptState::Status(HumanStatus::Started),
            "",
        ),
    ];
    for (change, kept, warning) in cases {
        let board = Board::new(1);
        let id = board.ids[0];
        let result = board
            .dispatch(&mut git_host(), move |dir| {
                write(dir, |state| change(state, id));
            })
            .expect("recorded");
        assert_eq!(result.kept, Some(kept));
        assert_eq!(result.warning.unwrap_or_default(), warning);
        let task = board.saved(0);
        assert_eq!(task.status, result.status, "{kept:?}");
        assert_eq!(task.dispatch, Some(result.record), "{kept:?}: recorded");
        let mut state = board.store.load().expect("load");
        match kept {
            KeptState::Deleted => assert!(task.soft_deleted),
            KeptState::Archived => assert!(task.archived),
            KeptState::Status(status) => assert_eq!(task.status, status),
        }
        // The other two changes push no undo entry.
        if matches!(
            kept,
            KeptState::Deleted | KeptState::Status(HumanStatus::Done)
        ) {
            state.undo().expect("undo what they did");
            let task = state.get(id).expect("task");
            assert_eq!(task.status, HumanStatus::Open, "{kept:?}");
            assert!(!task.soft_deleted, "{kept:?}");
        }
    }
}

/// The other launch is on the board: this one is taken back, so one agent runs.
#[test]
fn a_launch_that_lost_to_another_is_taken_back() {
    let board = Board::new(2);
    let id = board.ids[0];
    let mut host = git_host();
    let error = board
        .dispatch(&mut host, move |dir| {
            write(dir, |state| {
                state.record_dispatch(id, elsewhere()).expect("record");
            });
        })
        .expect_err("another dispatch is recorded");
    assert_eq!(error.code(), "store-error");
    assert_eq!(
        error.to_string(),
        "T1 launched, but it was dispatched elsewhere meanwhile; launch undone"
    );
    assert_eq!(host.removed_herdr, 1);
    assert_eq!(board.saved(0).dispatch, Some(elsewhere()));
}

#[test]
fn a_launch_for_a_task_that_went_to_trash_is_taken_back() {
    let board = Board::new(2);
    let (id, other) = (board.ids[0], board.ids[1]);
    let mut host = git_host();
    let error = board
        .dispatch(&mut host, move |dir| {
            write(dir, |state| state.soft_delete(id).expect("delete"));
            write(dir, |state| state.complete(other).expect("a later action"));
        })
        .expect_err("the task is in trash");
    assert_eq!(
        error.to_string(),
        "T1 launched, but the task is gone; launch undone"
    );
    assert_eq!(host.removed_herdr, 1);
    assert!(board.store.load().expect("load").get(id).is_none());
}

/// The rule reads the board and writes the record under one hold of the store lock: no other
/// process can change the task in between.
#[test]
fn a_launch_is_recorded_under_the_store_lock() {
    let board = Board::new(1);
    let mut state = board.store.load().expect("load");
    write(&board.dir, |state| {
        state.add_step(board.ids[0], "elsewhere").expect("step");
    });
    let lock = std::fs::OpenOptions::new()
        .write(true)
        .open(board.dir.join("tsk.json.lock"))
        .expect("lock file");
    let (steps, saved) = save_recording(&board.store, &mut state, (), |state, ()| {
        assert!(
            matches!(lock.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
            "the store is locked"
        );
        state.get(board.ids[0]).expect("task").steps.len()
    });
    saved.expect("saved");
    assert_eq!(steps, 1, "the board as it is now");
}

/// An agent works on its task while the next one launches: every record is saved.
#[test]
fn work_on_one_released_task_while_the_next_launches_keeps_every_record() {
    let board = Board::releasing(3);
    let first_released = board.ids[1];
    let released = board.done(&mut git_host(), move |dir, run| {
        if run == 2 {
            write(dir, |state| {
                state
                    .add_step(first_released, "started on it")
                    .expect("step");
            });
        }
    });
    assert_eq!(released.len(), 2);
    for (index, released) in released.iter().enumerate() {
        let ReleasedStart::Dispatched(result) = &released.start else {
            panic!("{released:?}");
        };
        let task = board.saved(index + 1);
        assert_eq!(task.dispatch.as_ref(), Some(&result.record));
        assert_eq!(task.status, HumanStatus::Started);
    }
    assert_eq!(board.saved(1).steps.len(), 1);
}

/// The store breaks as the first released agent launches. Its record is lost, so no other agent
/// launches into the same loss.
#[test]
fn after_a_lost_record_no_later_released_agent_launches() {
    let board = Board::releasing(3);
    let mut host = git_host();
    let released = board.done(&mut host, |dir, _| {
        std::fs::write(dir.join("tsk.json"), "{").expect("break the store");
    });
    assert_eq!(host.runs.len(), 1, "one agent launched");
    assert!(
        matches!(released[0].start, ReleasedStart::Unrecorded(..)),
        "{released:?}"
    );
    let ReleasedStart::NotLaunched(reason, _) = &released[1].start else {
        panic!("{released:?}");
    };
    assert!(
        reason.starts_with("an earlier record did not save: "),
        "{reason}"
    );
}

/// A refused launch puts its task back to ready, unless someone took it over meanwhile.
#[test]
fn a_failed_released_launch_never_takes_a_task_someone_moved_back_to_ready() {
    type Change = fn(&mut DomainState, Uuid);
    let cases: [(&str, Change, HumanStatus, bool); 3] = [
        (
            "an edit",
            |state, id| state.add_step(id, "a step").map(drop).expect("step"),
            HumanStatus::Ready,
            true,
        ),
        (
            "a status",
            |state, id| state.set_status(id, HumanStatus::Blocked).expect("block"),
            HumanStatus::Blocked,
            false,
        ),
        (
            "a dispatch",
            |state, id| state.record_dispatch(id, elsewhere()).expect("dispatch"),
            HumanStatus::Started,
            false,
        ),
    ];
    for (label, change, status, back) in cases {
        let board = Board::releasing(2);
        let id = board.ids[1];
        let mut host = FakeHost {
            fail_run: Some("pane refused".into()),
            ..git_host()
        };
        let released = board.done(&mut host, move |dir, _| {
            write(dir, |state| change(state, id));
        });
        assert_eq!(board.saved(1).status, status, "{label}");
        assert_eq!(
            matches!(released[0].start, ReleasedStart::BackToReady(_)),
            back,
            "{label}: {released:?}"
        );
        assert_eq!(
            matches!(released[0].start, ReleasedStart::LaunchFailed(_)),
            !back,
            "{label}: {released:?}"
        );
    }
}

/// The done stands, and the task it released waits for a person: that machine has no checkout.
#[test]
fn a_released_task_of_another_machine_goes_back_to_ready() {
    let board = Board::releasing(2);
    write(&board.dir, |state| {
        let env = crate::domain::EnvId::parse("devbox-664a1c4a").expect("id");
        state.register_environment(&env, "devbox").expect("env");
        state.set_task_env(board.ids[1], Some(env)).expect("send");
    });
    let mut host = git_host();
    let released = board.done(&mut host, |_, _| {});
    assert!(
        matches!(&released[0].start, ReleasedStart::BackToReady(reason)
            if reason.contains("devbox, where its project has no checkout")),
        "{released:?}"
    );
    assert_eq!(board.saved(0).status, HumanStatus::Done);
    assert_eq!(board.saved(1).status, HumanStatus::Ready);
    assert_eq!((host.creates, host.runs.len()), (0, 0));
}

/// A slow host is asked after the done saved, so it holds up no other tsk process. Whether the
/// agent still runs only changes what is reported.
#[test]
fn a_done_asks_after_a_released_agent_only_once_it_released_the_store_lock() {
    for (agent, expected) in [
        (true, ReleasedStart::Started),
        (false, ReleasedStart::AgentGone("implementer".into())),
    ] {
        let board = Board::releasing(2);
        let id = board.ids[1];
        write(&board.dir, |state| {
            state.record_dispatch(id, elsewhere()).expect("record");
        });
        write(&board.dir, |state| {
            state.set_status(id, HumanStatus::Ready).expect("ready");
        });
        let asked = std::rc::Rc::new(std::cell::Cell::new(0));
        let (seen, dir) = (asked.clone(), board.dir.clone());
        let mut host = FakeHost {
            pane_agent: Some(agent),
            on_agent_check: Some(Box::new(move || {
                let lock = std::fs::OpenOptions::new()
                    .write(true)
                    .open(dir.join("tsk.json.lock"))
                    .expect("lock file");
                lock.try_lock().expect("the store is not locked");
                drop(lock);
                let state = TaskStore::new(&dir).load().expect("load");
                assert_eq!(state.tasks()[0].status, HumanStatus::Done, "saved");
                seen.set(seen.get() + 1);
            })),
            ..git_host()
        };
        let released = board.done(&mut host, |_, _| {});
        assert_eq!(asked.get(), 1);
        assert_eq!(released.len(), 1);
        assert_eq!(released[0].start, expected);
        assert_eq!(board.saved(1).status, HumanStatus::Started);
        assert!(host.runs.is_empty(), "nothing launches");
    }
}

/// Undoing the done puts a released task back to ready, but not one someone moved since.
#[test]
fn undoing_a_done_leaves_a_released_task_someone_blocked_meanwhile() {
    for blocked in [false, true] {
        let board = Board::releasing(2);
        let id = board.ids[1];
        board.done(&mut git_host(), move |dir, _| {
            if blocked {
                write(dir, |state| {
                    state.set_status(id, HumanStatus::Blocked).expect("block");
                });
            }
        });
        let mut state = board.store.load().expect("load");
        let _ = state.undo();
        let status = state.get(id).expect("task").status;
        let expected = match blocked {
            true => HumanStatus::Blocked,
            false => HumanStatus::Ready,
        };
        assert_eq!(status, expected);
    }
}

/// A removal takes up to minutes. An edit meanwhile keeps the task from nothing: it is still
/// marked cleaned. A dispatch recorded meanwhile is not the one that was cleaned.
#[test]
fn a_cleanup_marks_the_dispatch_it_removed_and_no_other() {
    let board = Board::new(1);
    let id = board.ids[0];
    write(&board.dir, |state| {
        state.record_dispatch(id, elsewhere()).expect("record");
    });
    let cleaned = board.saved(0).dispatch.expect("record");
    let mut state = board.store.load().expect("load before the removal");
    write(&board.dir, |state| {
        state.add_step(id, "meanwhile").expect("step");
    });
    save_cleaned(
        &board.store,
        &mut state,
        id,
        &cleaned,
        CleanupOutcome::Removed,
    )
    .expect("save");
    assert!(board.saved(0).dispatch.expect("record").cleaned);
    assert_eq!(board.saved(0).steps.len(), 1);

    let again = Dispatch {
        session: "w2".into(),
        ..elsewhere()
    };
    let relaunched = again.clone();
    write(&board.dir, |state| {
        state.record_dispatch(id, relaunched).expect("relaunch");
    });
    save_cleaned(
        &board.store,
        &mut state,
        id,
        &cleaned,
        CleanupOutcome::Removed,
    )
    .expect("save");
    assert_eq!(
        board.saved(0).dispatch,
        Some(again),
        "the new one stays live"
    );
}
