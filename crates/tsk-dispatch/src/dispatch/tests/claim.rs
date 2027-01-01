//! One launch per task at a time, and what the next dispatch makes of an interrupted one.

use std::cell::Cell;
use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use uuid::Uuid;

use super::kit::FakeHost;
use super::record::{elsewhere, write, Board};
use crate::dispatch::check::{LaunchOn, ReleasedTurn};
use crate::dispatch::claim::LaunchStage;
use crate::dispatch::{
    check_with_host, dispatch_and_save, launch_with_host, record_interrupted, run_with_host,
    save_recording, save_released, save_releasing_planned, save_releasing_with_host, take_launches,
    unrecorded_save, ClaimError, CleanupError, DispatchError, DispatchResult, HostKind,
    LaunchClaim, ListedWorktree, ReleasedStart, Reuse, RootPaneError, StoredTask,
    SystemDispatchHost,
};
use crate::domain::{
    AgentHost, CleanupOutcome, Dispatch, DomainState, EnvId, HumanStatus, TaskScope,
};
use crate::store::TaskStore;

/// Where [`FakeHost`] puts a worktree.
const WORKTREE: &str = "/tmp/worktree";

fn listed(locked: bool) -> Option<ListedWorktree> {
    Some(ListedWorktree {
        path: WORKTREE.into(),
        locked,
        head: None,
    })
}

/// A host whose claims and stored dispatches are `board`'s, as the real host's are.
fn host(board: &Board) -> FakeHost {
    FakeHost {
        git: true,
        claims: Some(board.dir.clone()),
        base_commit: Some("abc123".into()),
        ..FakeHost::default()
    }
}

fn dispatch(
    board: &Board,
    again: bool,
    host: &mut FakeHost,
) -> Result<DispatchResult, DispatchError> {
    let mut state = board.store.load().expect("load");
    let (id, profiles) = (board.ids[0], &board.profiles);
    let job = check_with_host(&state, id, profiles, again, HostKind::Herdr, host)?;
    dispatch_and_save(&board.store, &mut state, job, None, host)
}

/// Stop the dispatch where the host panics. Unwinding frees the claim's lock and leaves its
/// note, as the system does for a process that is killed.
fn killed(board: &Board, again: bool, host: &mut FakeHost) {
    let run = catch_unwind(AssertUnwindSafe(|| dispatch(board, again, host)));
    assert!(run.is_err(), "the launch was to stop midway: {run:?}");
}

fn killed_while_creating(board: &Board) {
    let mut host = FakeHost {
        on_create: Some(Box::new(|| panic!("killed"))),
        ..host(board)
    };
    killed(board, false, &mut host);
    assert!(note(board).exists());
}

fn killed_after_the_launch_line(board: &Board) {
    let mut host = FakeHost {
        on_run: Some(Box::new(|_| panic!("killed"))),
        ..host(board)
    };
    killed(board, false, &mut host);
    assert!(note(board).exists());
}

fn note(board: &Board) -> PathBuf {
    let file = format!("{}.jsonl", board.ids[0]);
    board.dir.join("launching").join(file)
}

/// Move the note's launch an hour back, past the time its commands may still run.
fn an_hour_later(board: &Board) {
    let aged: String = fs::read_to_string(note(board))
        .expect("note")
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let mut value: serde_json::Value = serde_json::from_str(line).expect("a note");
            let at = value["record"]["at"][0].as_u64().expect("seconds");
            value["record"]["at"][0] = (at - 3600).into();
            format!("{value}\n")
        })
        .collect();
    fs::write(note(board), aged).expect("age the note");
}

#[test]
fn a_dispatch_leaves_no_claim_behind() {
    let board = Board::new(1);
    let mut host = host(&board);
    let result = dispatch(&board, false, &mut host).expect("dispatched");
    assert_eq!(result.warning, None);
    assert!(!note(&board).exists());
    let (_claim, note) = LaunchClaim::take(&board.dir, board.ids[0]).expect("free again");
    assert_eq!(note, None);
}

/// The second launch was checked while the first ran, or before it saved: either way it makes
/// nothing.
#[test]
fn a_task_is_launched_once_however_two_dispatches_overlap() {
    let board = Board::new(1);
    let (claim, _) = LaunchClaim::take(&board.dir, board.ids[0]).expect("the first launch");
    assert_eq!(
        LaunchClaim::take(&board.dir, board.ids[0]).map(drop),
        Err(ClaimError::Taken)
    );
    let mut second = host(&board);
    let refused = dispatch(&board, false, &mut second).expect_err("under way");
    assert_eq!(refused, DispatchError::AlreadyLaunching);
    assert_eq!(refused.code(), "already-dispatched");
    // Another task is nobody's business.
    LaunchClaim::take(&board.dir, Uuid::new_v4()).expect("another task");
    drop(claim);

    // Checked before the first one saved, claimed after.
    let mut state = board.store.load().expect("load");
    let job = check_with_host(
        &state,
        board.ids[0],
        &board.profiles,
        false,
        HostKind::Herdr,
        &mut second,
    )
    .expect("not dispatched yet");
    write(&board.dir, |state| {
        state
            .record_dispatch(board.ids[0], elsewhere())
            .expect("the first launch lands");
    });
    let refused = dispatch_and_save(&board.store, &mut state, job, None, &mut second)
        .expect_err("dispatched since");
    assert_eq!(
        refused,
        DispatchError::AlreadyDispatched(elsewhere().worktree)
    );
    assert_eq!((second.creates, second.runs.len()), (0, 0));
    assert!(!note(&board).exists(), "a refusal claims nothing for later");
}

#[test]
fn a_launch_stopped_after_its_worktree_was_made_continues_in_it() {
    let board = Board::new(1);
    killed_while_creating(&board);
    let mut host = FakeHost {
        listed: listed(false),
        ..host(&board)
    };
    let result = dispatch(&board, false, &mut host).expect("continued");
    assert_eq!(host.creates, 0, "no second worktree");
    assert_eq!(host.runs.len(), 1, "one agent");
    assert_eq!(host.opened, [PathBuf::from(WORKTREE)]);
    assert_eq!(result.record.worktree, WORKTREE);
    assert_eq!(result.record.branch, "tsk/t1-task-1");
    assert_eq!(result.record.base_commit.as_deref(), Some("abc123"));
    assert_eq!(
        result.warning.as_deref(),
        Some("an earlier launch was interrupted: continued in its worktree /tmp/worktree")
    );
    let task = board.saved(0);
    assert_eq!(task.dispatch, Some(result.record));
    assert_eq!(task.status, HumanStatus::Started);
    assert!(!note(&board).exists());
}

/// Its commands outlive tsk: until they had time to finish, or git says it is done, nothing
/// launches beside them.
#[test]
fn a_launch_whose_commands_may_still_run_is_waited_for() {
    let board = Board::new(1);
    killed_while_creating(&board);
    let mut nothing_yet = host(&board);
    let refused = dispatch(&board, false, &mut nothing_yet).expect_err("moments ago");
    assert_eq!(refused.code(), "host-failed");
    assert!(
        refused.to_string().contains("may still be finishing"),
        "{refused}"
    );

    an_hour_later(&board);
    let mut half_made = FakeHost {
        listed: listed(true),
        ..host(&board)
    };
    let refused = dispatch(&board, false, &mut half_made).expect_err("git holds it");
    assert!(
        refused
            .to_string()
            .starts_with("git is still creating /tmp/worktree "),
        "{refused}"
    );
    for host in [nothing_yet, half_made] {
        assert_eq!((host.creates, host.runs.len()), (0, 0));
        assert!(host.opened.is_empty() && host.deleted_at_tip.is_empty());
    }
    assert!(note(&board).exists(), "the next dispatch looks again");
}

#[test]
fn a_launch_that_left_nothing_starts_over_under_the_same_name() {
    let board = Board::new(1);
    killed_while_creating(&board);
    an_hour_later(&board);
    let mut host = host(&board);
    let result = dispatch(&board, false, &mut host).expect("a new launch");
    assert_eq!(
        host.deleted_at_tip,
        ["abc123"],
        "an empty branch it made is no longer in the way"
    );
    assert_eq!((host.creates, host.runs.len()), (1, 1));
    assert_eq!(result.record.branch, "tsk/t1-task-1");
    assert_eq!(result.warning, None);
    assert!(!note(&board).exists());
}

/// The launch line went out, so the agent may run: the next dispatch records it and types
/// nothing. Its own record names the agent that was asked for.
#[test]
fn a_launch_stopped_after_its_agent_started_is_recorded_not_repeated() {
    let board = Board::new(1);
    killed_after_the_launch_line(&board);
    assert_eq!(board.saved(0).dispatch, None);
    let mut host = FakeHost {
        listed: listed(false),
        ..host(&board)
    };
    let result = dispatch(&board, false, &mut host).expect("recorded");
    assert_eq!(
        (host.creates, host.runs.len(), host.opened.len()),
        (0, 0, 0)
    );
    assert_eq!(result.record.session, "w9");
    assert_eq!(
        result.record.argv.first().map(String::as_str),
        Some("runner")
    );
    let naming = result.naming.expect("the agent is still to be named");
    assert_eq!(
        (naming.pane_id.as_str(), naming.name.as_str()),
        ("w9:p1", "t1-implementer")
    );
    let warning = result.warning.expect("it says what it did");
    assert!(warning.contains("launched nothing new"), "{warning}");
    let task = board.saved(0);
    assert_eq!(task.dispatch, Some(result.record));
    assert_eq!(task.status, HumanStatus::Started);
    assert!(!note(&board).exists());
}

/// Someone removed the worktree by hand since: there is nothing to record, and no agent works
/// in a folder that is gone.
#[test]
fn an_interrupted_launch_whose_worktree_is_gone_starts_over() {
    let board = Board::new(1);
    killed_after_the_launch_line(&board);
    an_hour_later(&board);
    let mut host = host(&board);
    dispatch(&board, false, &mut host).expect("a new launch");
    assert_eq!((host.creates, host.runs.len()), (1, 1));
    assert!(
        host.deleted_at_tip.is_empty(),
        "its branch may hold the agent's commits"
    );
}

/// Killed between its save and letting go: the task has the record, and the note says nothing
/// the board does not.
#[test]
fn a_note_the_task_has_moved_on_from_is_ignored() {
    let board = Board::new(1);
    killed_after_the_launch_line(&board);
    write(&board.dir, |state| {
        state
            .record_dispatch(board.ids[0], elsewhere())
            .expect("recorded");
    });
    let mut host = FakeHost {
        listed: listed(false),
        ..host(&board)
    };
    let result = dispatch(&board, true, &mut host).expect("a plain relaunch");
    assert_eq!(result.record.worktree, elsewhere().worktree);
    assert_eq!(result.warning, None);
    assert_eq!(host.runs.len(), 1);
    assert!(!note(&board).exists());
}

/// A relaunch opened a new workspace on the kept worktree, then stopped. The board still names
/// the closed one; asking again relaunches in the new one, not in a third.
#[test]
fn an_interrupted_relaunch_is_asked_again_in_the_workspace_it_opened() {
    let board = Board::new(1);
    write(&board.dir, |state| {
        state
            .record_dispatch(board.ids[0], elsewhere())
            .expect("record");
    });
    let mut stopped = FakeHost {
        workspace_gone: true,
        on_run: Some(Box::new(|_| panic!("killed"))),
        ..host(&board)
    };
    killed(&board, true, &mut stopped);
    assert_eq!(stopped.opened.len(), 1);

    let mut host = FakeHost {
        listed: listed(false),
        reuse: Some(Ok(Reuse::Type("w10:p1".into()))),
        ..host(&board)
    };
    let result = dispatch(&board, true, &mut host).expect("relaunched");
    assert!(host.opened.is_empty(), "no third workspace");
    assert_eq!(result.record.session, "w10");
    assert_eq!(host.runs[0].0, "w10:p1");
    assert_eq!(board.saved(0).dispatch, Some(result.record));
}

/// Rex cannot see a Herdr workspace, nor say whether an agent runs there.
#[test]
fn an_interrupted_launch_is_picked_up_from_its_own_host_only() {
    for stopped in [killed_while_creating, killed_after_the_launch_line] {
        let board = Board::new(1);
        stopped(&board);
        an_hour_later(&board);
        let mut state = board.store.load().expect("load");
        let (id, profiles) = (board.ids[0], &board.profiles);
        let mut rex = host(&board);
        let job = check_with_host(&state, id, profiles, false, HostKind::Rex, &mut rex)
            .expect("nothing on the board says so");
        let refused = dispatch_and_save(&board.store, &mut state, job, None, &mut rex);
        assert_eq!(
            refused,
            Err(DispatchError::OtherHost(crate::domain::AgentHost::Herdr))
        );
        assert_eq!((rex.creates, rex.runs.len()), (0, 0));
        assert!(note(&board).exists(), "Herdr can still pick it up");
    }
}

/// The launch into an interrupted launch's worktree fails: that worktree is kept, and the next
/// dispatch uses it.
#[test]
fn a_continued_launch_that_fails_keeps_the_worktree_for_the_next() {
    let board = Board::new(1);
    killed_while_creating(&board);
    let mut failing = FakeHost {
        listed: listed(false),
        fail_run: Some("pane refused".into()),
        ..host(&board)
    };
    let error = dispatch(&board, false, &mut failing).expect_err("the pane refused");
    assert_eq!(
        error.to_string(),
        "pane refused; worktree /tmp/worktree kept from an interrupted launch; dispatch again \
         to use it"
    );
    assert_eq!(failing.removed_herdr, 0);

    let mut host = FakeHost {
        listed: listed(false),
        ..host(&board)
    };
    dispatch(&board, false, &mut host).expect("continued");
    assert_eq!((host.creates, host.runs.len()), (0, 1), "launched for real");
}

#[test]
fn a_launch_that_failed_and_was_taken_back_leaves_no_note() {
    let board = Board::new(1);
    let failing: [(&str, FakeHost); 2] = [
        (
            "create",
            FakeHost {
                fail_create: Some("herdr: bad base".into()),
                ..host(&board)
            },
        ),
        (
            "launch",
            FakeHost {
                fail_run: Some("pane refused".into()),
                ..host(&board)
            },
        ),
    ];
    for (label, mut host) in failing {
        dispatch(&board, false, &mut host).expect_err(label);
        assert!(!note(&board).exists(), "{label}");
    }
    // A create that timed out may still finish.
    let mut slow = FakeHost {
        fail_create: Some("herdr timed out".into()),
        ..host(&board)
    };
    dispatch(&board, false, &mut slow).expect_err("timed out");
    assert!(note(&board).exists());
}

/// tsk stopped waiting for a slow host, which may still do what it was asked. It gets its time
/// from then on, however long tsk had waited already.
#[test]
fn what_a_slow_host_may_still_do_is_waited_for_from_the_timeout_on() {
    let answered = Rc::new(Cell::new(SystemTime::UNIX_EPOCH));
    let slow = || {
        let answered = answered.clone();
        Some(Box::new(move || {
            std::thread::sleep(Duration::from_millis(5));
            answered.set(SystemTime::now());
        }) as Box<dyn FnMut()>)
    };
    let creating = |board: &Board| FakeHost {
        fail_create: Some("herdr timed out".into()),
        on_create: slow(),
        ..host(board)
    };
    let opening = |board: &Board| FakeHost {
        command_session: Some(Err("rex timed out; a tab may still open".into())),
        session_uncertain: true,
        on_session: slow(),
        ..host(board)
    };
    let hosts: [&dyn Fn(&Board) -> FakeHost; 2] = [&creating, &opening];
    for slow_host in hosts {
        let board = Board::new(1);
        dispatch(&board, false, &mut slow_host(&board)).expect_err("timed out");
        let (claim, note) = LaunchClaim::take(&board.dir, board.ids[0]).expect("free");
        assert!(note.expect("a note").record.at >= answered.get());
        drop(claim);

        let mut next = FakeHost {
            command_session: Some(Ok(("session:s/window:new".into(), "p".into()))),
            launched_tab: Some(Ok(None)),
            ..host(&board)
        };
        let refused = dispatch(&board, false, &mut next).expect_err("too early");
        assert!(
            refused.to_string().contains("may still be finishing"),
            "{refused}"
        );
        assert_eq!((next.creates, next.sessions.len()), (0, 0));
    }
}

/// The launch failed and its workspace would not close. The next dispatch uses that workspace,
/// and starts nothing in it when the agent may be running there.
#[test]
fn a_failed_launch_whose_workspace_stayed_is_picked_up() {
    for (reason, launches) in [("pane refused", 1), ("herdr timed out", 0)] {
        let board = Board::new(1);
        let mut failing = FakeHost {
            fail_run: Some(reason.into()),
            dirty: true,
            close_error: Some("herdr is busy".into()),
            ..host(&board)
        };
        let error = dispatch(&board, false, &mut failing).expect_err(reason);
        assert!(error.to_string().contains("left behind: "), "{error}");
        let mut next = FakeHost {
            listed: listed(false),
            ..host(&board)
        };
        let result = dispatch(&board, false, &mut next).expect(reason);
        assert_eq!((next.creates, next.runs.len()), (0, launches), "{reason}");
        assert_eq!(result.record.worktree, WORKTREE);
        assert!(!note(&board).exists());
    }
}

/// The record cannot be saved. A launch that could be undone is forgotten. One whose agent may
/// still run is not: the next dispatch records it.
#[test]
fn a_launch_that_could_not_be_saved_or_undone_is_recorded_by_the_next() {
    for undone in [true, false] {
        let board = Board::new(1);
        let (dir, whole) = (board.dir.clone(), board.dir.join("whole.json"));
        fs::copy(board.dir.join("tsk.json"), &whole).expect("copy");
        let mut host = FakeHost {
            on_run: Some(Box::new(move |_| {
                fs::write(dir.join("tsk.json"), "{").expect("break the store");
            })),
            dirty: !undone,
            close_error: (!undone).then(|| "herdr is not running".into()),
            ..host(&board)
        };
        let error = dispatch(&board, false, &mut host).expect_err("the save fails");
        assert_eq!(error.code(), "store-error");
        assert_eq!(
            error.to_string().ends_with("; launch undone"),
            undone,
            "{error}"
        );
        assert_eq!(note(&board).exists(), !undone);
        fs::copy(&whole, board.dir.join("tsk.json")).expect("repair");
        if undone {
            continue;
        }
        let mut next = FakeHost {
            listed: listed(false),
            ..super::claim::host(&board)
        };
        dispatch(&board, false, &mut next).expect("recorded");
        assert!(next.runs.is_empty(), "no second agent");
        assert!(board.saved(0).dispatch.is_some());
    }
}

/// tsk died while writing its second line: the first still says what to look for.
#[test]
fn half_a_note_falls_back_to_the_line_before_it() {
    let board = Board::new(1);
    killed_after_the_launch_line(&board);
    let whole = fs::read_to_string(note(&board)).expect("note");
    let lines: Vec<&str> = whole.lines().filter(|line| !line.is_empty()).collect();
    assert_eq!(lines.len(), 2, "one line per step");
    let torn = format!("{}\n{}", lines[0], &lines[1][..lines[1].len() / 2]);
    fs::write(note(&board), torn).expect("tear it");
    let mut host = FakeHost {
        listed: listed(false),
        ..host(&board)
    };
    dispatch(&board, false, &mut host).expect("continued from the first line");
    assert_eq!((host.creates, host.runs.len()), (0, 1));
}

/// The launch that picks up after half a line is stopped too, its agent already started: what it
/// noted below that half line is what the next one goes by.
#[test]
fn a_note_below_half_a_line_is_read() {
    let board = Board::new(1);
    killed_after_the_launch_line(&board);
    let whole = fs::read_to_string(note(&board)).expect("note");
    let kept = whole.trim_end().len() - 20;
    fs::write(note(&board), &whole[..kept]).expect("tear it");
    let mut second = FakeHost {
        listed: listed(false),
        on_run: Some(Box::new(|_| panic!("killed"))),
        ..host(&board)
    };
    killed(&board, false, &mut second);
    let mut third = FakeHost {
        listed: listed(false),
        ..host(&board)
    };
    dispatch(&board, false, &mut third).expect("recorded");
    assert!(third.runs.is_empty(), "no second agent");
}

/// Rex names a tab only once it opened. An interrupted launch asks it for the agent's tab: one
/// there is recorded, and only a Rex that had time to open one and shows none gets a new one.
#[test]
fn a_launch_that_never_learned_its_tab_looks_for_it() {
    let command_host = |board: &Board| FakeHost {
        command_session: Some(Ok(("session:s/window:new".into(), "p".into()))),
        reuse: Some(Err(RootPaneError::WorkspaceGone("never opened".into()))),
        listed: listed(false),
        ..host(board)
    };
    let interrupted = || {
        let board = Board::new(1);
        let mut host = FakeHost {
            on_session: Some(Box::new(|| panic!("killed"))),
            listed: None,
            ..command_host(&board)
        };
        killed(&board, false, &mut host);
        board
    };

    let board = interrupted();
    let mut host = FakeHost {
        launched_tab: Some(Ok(Some("session:s/window:old".into()))),
        ..command_host(&board)
    };
    let result = dispatch(&board, false, &mut host).expect("recorded");
    assert_eq!(result.record.session, "session:s/window:old");
    assert!(host.sessions.is_empty(), "no second tab");

    let board = interrupted();
    for (answer, expected) in [
        (Ok(None), "may still be finishing"),
        (Err("rex timed out".to_string()), "rex timed out"),
    ] {
        let mut host = FakeHost {
            launched_tab: Some(answer),
            ..command_host(&board)
        };
        let refused = dispatch(&board, false, &mut host).expect_err(expected);
        assert!(refused.to_string().contains(expected), "{refused}");
        assert!(host.sessions.is_empty());
    }

    an_hour_later(&board);
    let mut host = FakeHost {
        launched_tab: Some(Ok(None)),
        ..command_host(&board)
    };
    let result = dispatch(&board, false, &mut host).expect("launched");
    assert_eq!(host.sessions.len(), 1);
    assert_eq!(host.creates, 0, "in the worktree it already had");
    assert_eq!(result.record.session, "session:s/window:new");
}

/// Another process launches a released task's agent when the done lands. The released launch waits
/// for it: only one that ends without a dispatch leaves the agent to start.
#[test]
fn a_released_task_waits_for_the_launch_another_process_has() {
    for dispatched in [false, true] {
        let board = Board::releasing(2);
        let id = board.ids[1];
        let (claim, _) = LaunchClaim::take(&board.dir, id).expect("another process");
        let dir = board.dir.clone();
        let other = std::thread::spawn(move || {
            // The done is saved, and the task started, before the other launch ends.
            while TaskStore::new(&dir)
                .load()
                .expect("load")
                .get(id)
                .map(|task| task.status)
                != Some(HumanStatus::Started)
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            if dispatched {
                write(&dir, |state| {
                    state.record_dispatch(id, elsewhere()).expect("record");
                });
            }
            claim.clear();
        });
        let mut state = board.store.load().expect("load");
        state.complete(board.ids[0]).expect("done");
        let mut host = host(&board);
        let released = save_releasing_with_host(
            &board.store,
            &mut state,
            "you",
            HostKind::Herdr,
            None,
            &mut host,
        )
        .expect("done");
        other.join().expect("the other launch");
        assert_eq!(host.runs.len(), usize::from(!dispatched), "one agent");
        let task = board.saved(1);
        assert_eq!(task.status, HumanStatus::Started);
        match (dispatched, &released[0].start) {
            (false, ReleasedStart::Dispatched(result)) => {
                assert_eq!(task.dispatch.as_ref(), Some(&result.record));
            }
            (true, ReleasedStart::LaunchFailed(reason)) => {
                assert!(reason.starts_with("already dispatched in "), "{reason}");
                assert_eq!(task.dispatch, Some(elsewhere()));
            }
            (_, start) => panic!("{start:?}"),
        }
    }
}

/// The other launch outlasts the wait. It still has the task, which stays started for it.
#[test]
fn a_released_task_whose_turn_never_comes_stays_started() {
    let board = Board::releasing(2);
    let mut state = board.store.load().expect("load");
    state.complete(board.ids[0]).expect("done");
    let mut host = host(&board);
    save_releasing_planned(
        &board.store,
        &mut state,
        "you",
        HostKind::Herdr,
        None,
        &mut host,
    )
    .expect("done");
    let launch = take_launches(&mut state).remove(0);
    let (_claim, _) = LaunchClaim::take(&board.dir, board.ids[1]).expect("another process");
    let mut job = check_with_host(
        &state,
        launch.id,
        &board.profiles,
        false,
        HostKind::Herdr,
        &mut host,
    )
    .expect("eligible");
    let wait = Duration::from_millis(150);
    job.released = Some(Box::new(ReleasedTurn {
        wait,
        started: board.saved(1),
    }));
    let asked = std::time::Instant::now();
    let refused = launch_with_host(&job, None, &mut host).expect_err("no turn");
    assert!(asked.elapsed() >= wait);
    assert_eq!(refused, DispatchError::AlreadyLaunching);
    let released = save_released(&board.store, &mut state, vec![(launch, Err(refused))]);
    assert_eq!(
        released[0].start,
        ReleasedStart::LaunchFailed(DispatchError::AlreadyLaunching.to_string())
    );
    assert_eq!(board.saved(1).status, HumanStatus::Started);
    assert!(host.runs.is_empty());
}

/// A launch may wait minutes for its turn. The task has to be what it was when it was checked: a
/// person who finished it, put it away, or gave it to someone else did not ask for this agent.
#[test]
fn a_task_that_changed_while_its_launch_waited_is_not_launched() {
    type Change = fn(&mut DomainState, Uuid);
    let moved: Change = |state, id| {
        let scope = TaskScope::Project {
            path: "/repos/other".into(),
        };
        state.edit(id, "task 1", None, scope, None).expect("move");
    };
    let reassigned: Change = |state, id| {
        state
            .assign(id, Some("reviewer".into()))
            .map(drop)
            .expect("assign")
    };
    let sent: Change = |state, id| {
        let env = crate::domain::EnvId::parse("devbox-664a1c4a").expect("id");
        state.register_environment(&env, "devbox").expect("env");
        state.set_task_env(id, Some(env)).map(drop).expect("send");
    };
    let blocked: Change = |state, id| state.set_status(id, HumanStatus::Blocked).expect("block");
    let edited: Change = |state, id| state.add_step(id, "a step").map(drop).expect("step");
    // Whether a launch a person asked for, and one a done released, still run.
    let cases: [(&str, Change, bool, bool); 8] = [
        (
            "done",
            |state, id| state.complete(id).expect("done"),
            false,
            false,
        ),
        (
            "archive",
            |state, id| state.archive_task(id).map(drop).expect("archive"),
            false,
            false,
        ),
        (
            "delete",
            |state, id| state.soft_delete(id).expect("delete"),
            false,
            false,
        ),
        ("move", moved, false, false),
        ("send to another machine", sent, false, false),
        ("reassign", reassigned, false, false),
        ("block", blocked, true, false),
        ("edit", edited, true, false),
    ];
    for (label, change, asked, by_itself) in cases {
        for (released, launches) in [(false, asked), (true, by_itself)] {
            let board = Board::new(1);
            let mut host = host(&board);
            let state = board.store.load().expect("load");
            let (id, profiles) = (board.ids[0], &board.profiles);
            let mut job = check_with_host(&state, id, profiles, false, HostKind::Herdr, &mut host)
                .expect("eligible");
            if released {
                job.released = Some(Box::new(ReleasedTurn {
                    wait: Duration::from_secs(60),
                    started: board.saved(0),
                }));
            }
            write(&board.dir, |state| change(state, id));
            let launched = launch_with_host(&job, None, &mut host);
            assert_eq!(launched.is_ok(), launches, "{label}, released {released}");
            assert_eq!(host.creates, usize::from(launches), "{label}");
        }
    }
}

/// One done releases two tasks, and their agents launch one after the other. What a person does
/// to the second while the first launches is read with the first one's record: the second is
/// still held to how the done left it.
#[test]
fn a_released_task_that_changed_while_another_launched_is_not_launched() {
    type Change = fn(&mut DomainState, Uuid);
    let cases: [(Change, HumanStatus, &str); 4] = [
        (
            |state, id| state.set_status(id, HumanStatus::Blocked).expect("block"),
            HumanStatus::Blocked,
            "T3 was given a status just before its launch; nothing launched",
        ),
        (
            |state, id| {
                state
                    .assign(id, Some("reviewer".into()))
                    .map(drop)
                    .expect("assign")
            },
            HumanStatus::Ready,
            "T3 was reassigned just before its launch; nothing launched",
        ),
        (
            |state, id| {
                let scope = TaskScope::Project {
                    path: "/repos/other".into(),
                };
                state.edit(id, "task 3", None, scope, None).expect("move");
            },
            HumanStatus::Ready,
            "T3 moved to another project just before its launch; nothing launched",
        ),
        (
            |state, id| {
                state
                    .edit(
                        id,
                        "task 3",
                        Some("hostile prompt".into()),
                        TaskScope::Project {
                            path: "/repos/app".into(),
                        },
                        None,
                    )
                    .expect("edit notes");
            },
            HumanStatus::Ready,
            "T3 was edited just before its launch; nothing launched",
        ),
    ];
    for (change, status, why) in cases {
        let board = Board::releasing(3);
        let (dir, third) = (board.dir.clone(), board.ids[2]);
        let config = dir.join("config.toml");
        let mut agents = fs::read_to_string(&config).expect("profiles");
        agents.push_str("\n[agent.reviewer]\ncommand = [\"reviewer\"]\n");
        fs::write(config, agents).expect("a reviewer too");
        let mut host = FakeHost {
            on_run: Some(Box::new(move |_| {
                write(&dir, |state| change(state, third));
            })),
            ..host(&board)
        };
        let mut state = board.store.load().expect("load");
        state.complete(board.ids[0]).expect("done");
        let (store, you) = (&board.store, "you");
        let released =
            save_releasing_with_host(store, &mut state, you, HostKind::Herdr, None, &mut host)
                .expect("done");
        assert_eq!(host.runs.len(), 1, "only T2's agent: {why}");
        assert!(board.saved(1).dispatch.is_some());
        assert_eq!(board.saved(2).status, status, "{why}");
        let (ReleasedStart::LaunchFailed(reason) | ReleasedStart::BackToReady(reason)) =
            &released[1].start
        else {
            panic!("{:?}", released[1].start);
        };
        assert_eq!(reason, why);
    }
}

/// The same, from the done on: the other launch fails, and meanwhile the released task was
/// finished, or given to someone else. A status someone set stays; a task nobody started is
/// ready again.
#[test]
fn a_released_task_that_changed_while_it_waited_stays_as_it_was_left() {
    type Change = fn(&mut DomainState, Uuid);
    let cases: [(Change, HumanStatus, &str); 2] = [
        (
            |state, id| state.complete(id).expect("done"),
            HumanStatus::Done,
            "completed tasks cannot be dispatched",
        ),
        (
            |state, id| {
                state
                    .assign(id, Some("reviewer".into()))
                    .map(drop)
                    .expect("assign")
            },
            HumanStatus::Ready,
            "T2 was reassigned just before its launch; nothing launched",
        ),
    ];
    for (change, status, why) in cases {
        let board = Board::releasing(2);
        let id = board.ids[1];
        let (claim, _) = LaunchClaim::take(&board.dir, id).expect("another process");
        let dir = board.dir.clone();
        let other = std::thread::spawn(move || {
            let started = |dir: &PathBuf| {
                let state = TaskStore::new(dir).load().expect("load");
                state.get(id).map(|task| task.status) == Some(HumanStatus::Started)
            };
            while !started(&dir) {
                std::thread::sleep(Duration::from_millis(5));
            }
            write(&dir, |state| change(state, id));
            claim.clear();
        });
        let mut state = board.store.load().expect("load");
        state.complete(board.ids[0]).expect("done");
        let mut host = host(&board);
        let released = save_releasing_with_host(
            &board.store,
            &mut state,
            "you",
            HostKind::Herdr,
            None,
            &mut host,
        )
        .expect("done");
        other.join().expect("the other launch");
        assert_eq!((host.creates, host.runs.len()), (0, 0), "{why}");
        assert_eq!(board.saved(1).status, status, "{why}");
        let (ReleasedStart::LaunchFailed(reason) | ReleasedStart::BackToReady(reason)) =
            &released[0].start
        else {
            panic!("{released:?}");
        };
        assert_eq!(reason, why);
    }
}

/// The launcher deletes itself as the agent starts. While it is there, none has: nothing is
/// recorded, and no tab of that name is taken for this launch's, whenever it opened.
#[test]
fn an_interrupted_launch_whose_launcher_never_ran_started_no_agent() {
    let board = Board::new(1);
    killed_after_the_launch_line(&board);
    let host = |board: &Board| FakeHost {
        listed: listed(false),
        launcher_unused: true,
        launched_tab: Some(Ok(Some("session:s/window:theirs".into()))),
        ..host(board)
    };
    let mut early = host(&board);
    let refused = dispatch(&board, false, &mut early).expect_err("it may run yet");
    assert!(
        refused.to_string().contains("may still be finishing"),
        "{refused}"
    );
    assert!(early.removed_launchers.is_empty());

    an_hour_later(&board);
    let mut next = host(&board);
    let result = dispatch(&board, false, &mut next).expect("launched");
    assert_eq!(
        (next.creates, next.runs.len()),
        (0, 1),
        "in the worktree it had"
    );
    assert_eq!(
        next.removed_launchers,
        ["w9"],
        "the old one cannot run any more"
    );
    assert_ne!(result.record.session, "session:s/window:theirs");
}

/// The next launch takes that unused launcher away, and is lost before it starts anything. A
/// missing launcher must not read as an agent that started, not even when the disk is full and
/// what is left cannot be noted: then the launcher stays.
#[test]
fn a_pickup_that_is_lost_leaves_no_agent_that_never_started() {
    for full_disk in [false, true] {
        let board = Board::new(1);
        killed_after_the_launch_line(&board);
        an_hour_later(&board);
        let mut lost = FakeHost {
            listed: listed(false),
            launcher_unused: true,
            notes_fail_from: full_disk.then_some("claim"),
            reuse: Some(Err(RootPaneError::Failed("herdr timed out".into()))),
            ..host(&board)
        };
        let error = dispatch(&board, false, &mut lost).expect_err("lost");
        let (why, removed): (_, &[&str]) = match full_disk {
            true => ("could not note the launch", &[]),
            false => ("herdr timed out", &["w9"]),
        };
        assert!(error.to_string().contains(why), "{error}");
        assert_eq!(lost.removed_launchers, removed);

        let mut next = FakeHost {
            listed: listed(false),
            launcher_unused: full_disk,
            ..host(&board)
        };
        dispatch(&board, false, &mut next).expect("launched");
        assert_eq!((next.creates, next.runs.len()), (0, 1), "{why}");
    }
}

/// A tab that is slow to start may still run an interrupted launch's launcher: whoever reuses the
/// worktree takes it away first, and starts nothing while it cannot. That holds for the next
/// launch, and for the one after when that one noted that only the worktree is left and was
/// killed before the launcher was gone.
#[test]
fn a_worktree_is_reused_only_once_its_old_launcher_is_gone() {
    for (killed_again, launcher_stuck) in
        [(false, false), (false, true), (true, false), (true, true)]
    {
        let board = Board::new(1);
        killed_after_the_launch_line(&board);
        an_hour_later(&board);
        if killed_again {
            let mut stopped = FakeHost {
                listed: listed(false),
                launcher_unused: true,
                on_remove_launcher: Some(Box::new(|| panic!("killed"))),
                ..host(&board)
            };
            killed(&board, false, &mut stopped);
        }

        let mut next = FakeHost {
            listed: listed(false),
            launcher_unused: true,
            launcher_stuck,
            ..host(&board)
        };
        let launched = dispatch(&board, false, &mut next);
        assert_eq!(next.removed_launchers, ["w9"]);
        assert_eq!(next.runs.len(), usize::from(!launcher_stuck));
        if launcher_stuck {
            let error = launched.expect_err("the old one may still run").to_string();
            assert!(error.contains("could not remove the launcher"), "{error}");
        }
    }
}

/// Rex lists every session's tabs one by one, which may take longer than an interrupted launch is
/// waited for. That wait counts from the request for the new tab, not from the listing.
#[test]
fn a_launch_is_timed_from_after_the_tabs_are_listed() {
    let board = Board::new(1);
    let mut stopped = FakeHost {
        command_session: Some(Ok(("session:s/window:ours".into(), "p".into()))),
        on_session: Some(Box::new(|| panic!("killed"))),
        ..host(&board)
    };
    killed(&board, false, &mut stopped);
    let (_claim, note) = LaunchClaim::take(&board.dir, board.ids[0]).expect("free");
    let note = note.expect("a note");
    assert_eq!(note.stage, LaunchStage::Launching);
    assert!(note.record.at >= stopped.tabs_listed.expect("listed"));
}

/// Herdr refuses to run the launcher, and that cannot be noted either: the launcher stays, or
/// the note of the launch line would say that it ran.
#[test]
fn a_refused_launcher_goes_only_once_that_is_noted() {
    for full_disk in [false, true] {
        let board = Board::new(1);
        let mut refused = FakeHost {
            dirty: true,
            fail_run: Some("pane refused".into()),
            notes_fail_from: full_disk.then_some("run"),
            ..host(&board)
        };
        dispatch(&board, false, &mut refused).expect_err("refused");
        let removed: &[&str] = if full_disk { &[] } else { &["w9"] };
        assert_eq!(refused.removed_launchers, removed, "full disk {full_disk}");

        an_hour_later(&board);
        let mut next = FakeHost {
            listed: listed(false),
            launcher_unused: full_disk,
            ..host(&board)
        };
        dispatch(&board, false, &mut next).expect("launched");
        assert_eq!((next.creates, next.runs.len()), (0, 1));
    }
}

/// The workspace of an interrupted launch is closed: its agent, if it had one, is gone with it.
/// A new one starts in the same worktree, in a workspace opened for it, and that one is recorded.
#[test]
fn a_launch_whose_workspace_is_closed_goes_on_in_a_new_one() {
    for launcher_unused in [false, true] {
        let board = Board::new(1);
        killed_after_the_launch_line(&board);
        let closed = || FakeHost {
            listed: listed(false),
            launcher_unused,
            launched_tab: Some(Ok(None)),
            reuse: Some(Err(RootPaneError::WorkspaceGone("w9 not found".into()))),
            ..host(&board)
        };
        let early = dispatch(&board, false, &mut closed()).expect_err("too early");
        assert!(early.to_string().contains("may still be finishing"));

        an_hour_later(&board);
        let mut next = closed();
        let result = dispatch(&board, false, &mut next).expect("launched");
        assert_eq!(next.creates, 0, "in the worktree it had");
        assert_eq!(next.opened, [PathBuf::from(WORKTREE)]);
        assert_eq!(next.runs.len(), 1);
        assert_eq!(next.runs[0].0, "w10:p1", "never in the closed one");
        assert_eq!(result.record.session, "w10");
        let saved = board.saved(0).dispatch.expect("recorded");
        assert_eq!(saved.session, "w10");
    }
}

/// The board could not be saved, the agent was stopped, and the disk was too full to note that
/// only its worktree is left. The note still names its workspace, which the real host then finds
/// closed.
#[cfg(unix)]
#[test]
fn the_real_host_says_whether_a_noted_workspace_is_still_open() {
    use crate::dispatch::{DispatchHost, HostKind};
    let board = Board::new(1);
    killed_after_the_launch_line(&board);
    let (_claim, note) = LaunchClaim::take(&board.dir, board.ids[0]).expect("free");
    let mut note = note.expect("a note");
    let stub = board.dir.join("stub");
    let answers = |script: &str| {
        crate::test_stub::write_stub(&stub, format!("#!/bin/sh\n{script}\n"), 0o755);
    };
    let herdr = SystemDispatchHost::in_state_dir(&board.dir).with_herdr(&stub);
    let mut herdr = herdr.on(HostKind::Herdr);
    answers("[ \"$*\" = 'pane list --workspace w9' ] && echo '{\"result\":{\"panes\":[]}}'");
    assert_eq!(herdr.launched_session(&note), Ok(Some("w9".into())));
    answers("echo '{\"error\":{\"code\":\"workspace_not_found\"}}' >&2; exit 1");
    assert_eq!(herdr.launched_session(&note), Ok(None));
    answers("echo 'herdr is busy' >&2; exit 1");
    let error = herdr.launched_session(&note).expect_err("no answer");
    assert!(error.contains("herdr is busy"), "{error}");

    let root = board.dir.join("rex-stub");
    fs::create_dir_all(&root).expect("stub");
    let stub = super::rex::rex_stub(&root, &note.agent);
    note.record.session = "session:stub/window:w".into();
    let rex = SystemDispatchHost::in_state_dir(&board.dir).with_rex(stub);
    let mut rex = rex.on(HostKind::Rex);
    let open = rex.launched_session(&note);
    assert_eq!(open, Ok(Some("session:stub/window:w".into())));
    fs::write(root.join("gone"), "").expect("close it");
    assert_eq!(rex.launched_session(&note), Ok(None));
}

/// Killed as the launcher is written: the note does not say yet that an agent may run.
#[test]
fn a_launch_is_noted_as_sent_only_once_its_launcher_is_there() {
    let board = Board::new(1);
    let mut stopped = FakeHost {
        on_launcher: Some(Box::new(|| panic!("killed"))),
        ..host(&board)
    };
    killed(&board, false, &mut stopped);
    let mut next = FakeHost {
        listed: listed(false),
        ..host(&board)
    };
    dispatch(&board, false, &mut next).expect("continued");
    assert_eq!(
        (next.creates, next.runs.len()),
        (0, 1),
        "launched, not recorded"
    );
}

/// The agent runs, and the save that was to record it fails again. Whatever happens to the note
/// that is added then, the one that names the agent is still above it.
#[test]
fn a_note_that_cannot_be_written_costs_none_before_it() {
    let board = Board::new(1);
    killed_after_the_launch_line(&board);
    let first = fs::read_to_string(note(&board)).expect("note");
    let (dir, whole) = (board.dir.clone(), board.dir.join("whole.json"));
    fs::copy(board.dir.join("tsk.json"), &whole).expect("copy");
    let mut state = board.store.load().expect("load");
    let mut adopting = FakeHost {
        listed: listed(false),
        ..host(&board)
    };
    let (id, profiles) = (board.ids[0], &board.profiles);
    let job = check_with_host(&state, id, profiles, false, HostKind::Herdr, &mut adopting)
        .expect("eligible");
    let launched = launch_with_host(&job, None, &mut adopting).expect("adopted");
    fs::write(dir.join("tsk.json"), "{").expect("break");
    let (_, saved) = save_recording(&board.store, &mut state, (), |_, ()| ());
    unrecorded_save(&mut adopting, 1, &launched, &saved.expect_err("broken"));
    drop(launched);
    fs::copy(&whole, dir.join("tsk.json")).expect("repair");

    let notes = fs::read_to_string(note(&board)).expect("notes");
    let added = notes.strip_prefix(first.as_str()).expect("kept above");
    assert!(added.len() > 2, "{added:?}");
    fs::write(note(&board), &notes[..first.len() + added.len() / 2]).expect("a full disk");
    let mut next = FakeHost {
        listed: listed(false),
        ..host(&board)
    };
    dispatch(&board, false, &mut next).expect("recorded");
    assert!(next.runs.is_empty(), "no second agent");
    assert!(board.saved(0).dispatch.is_some());
}

/// The user checked the kept branch out where the dispatch had it. That checkout is theirs: the
/// relaunch refuses, however often it is asked, and starts nothing there.
#[test]
fn a_checkout_the_user_made_at_the_old_path_is_not_taken_over() {
    let board = Board::new(1);
    write(&board.dir, |state| {
        state
            .record_dispatch(board.ids[0], elsewhere())
            .expect("record");
    });
    write(&board.dir, |state| {
        state
            .record_dispatch_cleaned(board.ids[0], CleanupOutcome::BranchKept)
            .expect("cleaned");
    });
    for _ in 0..2 {
        let mut host = FakeHost {
            listed: listed(false),
            ..host(&board)
        };
        let refused = dispatch(&board, true, &mut host).expect_err("theirs");
        assert_eq!(
            refused.to_string(),
            "tsk/elsewhere is checked out in /tmp/worktree already, not by a dispatch; remove \
             that worktree to relaunch"
        );
        assert_eq!(
            (host.creates, host.runs.len(), host.opened.len()),
            (0, 0, 0)
        );
        assert!(!note(&board).exists());
    }
    let mut host = host(&board);
    dispatch(&board, true, &mut host).expect("recreated");
    assert_eq!((host.creates, host.runs.len()), (1, 1));
}

/// A queued launch reaches its turn after the task went to trash elsewhere.
#[test]
fn a_task_that_left_the_board_is_not_launched() {
    let board = Board::new(2);
    let mut state = board.store.load().expect("load");
    let mut host = host(&board);
    let job = check_with_host(
        &state,
        board.ids[0],
        &board.profiles,
        false,
        HostKind::Herdr,
        &mut host,
    )
    .expect("eligible");
    write(&board.dir, |state| {
        state.soft_delete(board.ids[0]).expect("delete");
    });
    write(&board.dir, |state| {
        state.complete(board.ids[1]).expect("a later action");
    });
    let refused = dispatch_and_save(&board.store, &mut state, job, None, &mut host);
    assert_eq!(refused, Err(DispatchError::UnknownTask));
    assert_eq!((host.creates, host.runs.len()), (0, 0));
}

/// The task moved to another project after its launch was interrupted. What that launch left is
/// in the old one: it is named, never used, and never removed for this task.
#[test]
fn an_interrupted_launch_in_another_project_is_named_not_used() {
    let moved = || {
        let board = Board::new(1);
        killed_after_the_launch_line(&board);
        write(&board.dir, |state| {
            let scope = TaskScope::Project {
                path: "/repos/other".into(),
            };
            let id = board.ids[0];
            state.edit(id, "task 1", None, scope, None).expect("move");
        });
        board
    };
    let board = moved();
    let mut host = FakeHost {
        listed: listed(false),
        ..host(&board)
    };
    let mut state = board.store.load().expect("load");
    let clean = record_interrupted(
        &board.store,
        &mut state,
        board.ids[0],
        HostKind::Herdr,
        &mut host,
    );
    let Err(CleanupError::Host(left)) = clean else {
        panic!("nothing of this project to clean: {clean:?}");
    };
    assert!(
        left.starts_with("an interrupted launch left /tmp/worktree in /repos/app, "),
        "{left}"
    );
    let result = dispatch(&board, false, &mut host).expect("a new launch");
    assert_eq!((host.creates, host.runs.len()), (1, 1));
    assert!(host.opened.is_empty() && host.deleted_at_tip.is_empty());
    assert_eq!(result.warning, Some(left));

    // Removed by hand: nothing to say.
    let board = moved();
    let mut host = super::claim::host(&board);
    let mut state = board.store.load().expect("load");
    record_interrupted(
        &board.store,
        &mut state,
        board.ids[0],
        HostKind::Herdr,
        &mut host,
    )
    .expect("nothing left");
    let result = dispatch(&board, false, &mut host).expect("a new launch");
    assert_eq!(result.warning, None);
}

/// The branch may be checked out in the user's own checkout. Only the worktree at the path the
/// launch asked for is its own, and once an agent ran there only the path tells.
#[test]
fn an_interrupted_launch_looks_for_the_worktree_it_asked_for() {
    let asked = PathBuf::from("/worktrees/app/tsk-t1-task-1");
    let branch = Some("tsk/t1-task-1".to_string());
    let board = Board::new(1);
    killed_while_creating(&board);
    let mut next = FakeHost {
        listed: listed(false),
        ..host(&board)
    };
    dispatch(&board, false, &mut next).expect("continued");
    assert_eq!(next.looked_for, [(asked.clone(), branch.clone())]);

    let board = Board::new(1);
    killed_after_the_launch_line(&board);
    let mut next = FakeHost {
        listed: listed(false),
        ..host(&board)
    };
    dispatch(&board, false, &mut next).expect("recorded");
    assert_eq!(next.looked_for, [(PathBuf::from(WORKTREE), None)]);

    // A create that failed asks the same way whether it left anything.
    let board = Board::new(1);
    let mut failing = FakeHost {
        fail_create: Some("branch is checked out elsewhere".into()),
        ..host(&board)
    };
    dispatch(&board, false, &mut failing).expect_err("refused");
    assert_eq!(failing.looked_for, [(asked, branch)]);
    assert!(!note(&board).exists());
}

/// `tsk clean` loaded the board, then a dispatch was recorded elsewhere and its relaunch was
/// interrupted. The note is of that relaunch, not one the task has moved on from.
#[test]
fn a_cleanup_judges_a_note_by_the_board_as_it_is_now() {
    let board = Board::new(1);
    let mut stale = board.store.load().expect("load");
    write(&board.dir, |state| {
        state
            .record_dispatch(board.ids[0], elsewhere())
            .expect("record");
    });
    let mut stopped = FakeHost {
        workspace_gone: true,
        on_run: Some(Box::new(|_| panic!("killed"))),
        ..host(&board)
    };
    killed(&board, true, &mut stopped);
    let mut host = FakeHost {
        listed: listed(false),
        ..host(&board)
    };
    record_interrupted(
        &board.store,
        &mut stale,
        board.ids[0],
        HostKind::Herdr,
        &mut host,
    )
    .expect("recorded");
    let saved = board.saved(0).dispatch.expect("record");
    assert_eq!(saved.session, "w10", "the workspace the relaunch opened");
    let local = stale.get(board.ids[0]).expect("task").dispatch.clone();
    assert_eq!(local, Some(saved), "what is cleaned next");
}

/// tsk took the launch back, but the worktree had changes in it and stays. Its workspace is
/// closed and the agent with it, so the next dispatch launches there.
#[test]
fn a_worktree_that_outlives_its_launch_is_launched_in_again() {
    for lost in ["launch", "save"] {
        let board = Board::new(1);
        let (dir, whole) = (board.dir.clone(), board.dir.join("whole.json"));
        fs::copy(board.dir.join("tsk.json"), &whole).expect("copy");
        let mut failing = FakeHost {
            dirty: true,
            fail_run: (lost == "launch").then(|| "pane refused".into()),
            on_run: (lost == "save").then(|| {
                Box::new(move |_: usize| fs::write(dir.join("tsk.json"), "{").expect("break")) as _
            }),
            ..host(&board)
        };
        let error = dispatch(&board, false, &mut failing).expect_err(lost);
        assert!(
            error.to_string().contains("left behind: worktree"),
            "{error}"
        );
        assert_eq!(failing.closed_ids, ["w9"], "{lost}: the agent is stopped");
        fs::copy(&whole, board.dir.join("tsk.json")).expect("repair");

        let mut next = FakeHost {
            listed: listed(false),
            ..host(&board)
        };
        let result = dispatch(&board, false, &mut next).expect(lost);
        assert_eq!((next.creates, next.runs.len()), (0, 1), "{lost}");
        assert_eq!(next.looked_for, [(PathBuf::from(WORKTREE), None)]);
        assert_eq!(result.record.worktree, WORKTREE);
        assert!(!note(&board).exists());
    }
}

/// A launch continued in an interrupted launch's worktree is lost in turn: that worktree is
/// still on no record, whatever was undone of the second launch.
#[test]
fn a_continued_launch_that_is_lost_leaves_the_worktree_to_the_next() {
    for lost in ["save", "timeout"] {
        let board = Board::new(1);
        killed_while_creating(&board);
        let (dir, whole) = (board.dir.clone(), board.dir.join("whole.json"));
        fs::copy(board.dir.join("tsk.json"), &whole).expect("copy");
        let mut failing = FakeHost {
            listed: listed(false),
            reuse: Some(Err(RootPaneError::WorkspaceGone("closed meanwhile".into()))),
            fail_run: (lost == "timeout").then(|| "herdr timed out".into()),
            on_run: (lost == "save").then(|| {
                Box::new(move |_: usize| fs::write(dir.join("tsk.json"), "{").expect("break")) as _
            }),
            ..host(&board)
        };
        let error = dispatch(&board, false, &mut failing).expect_err(lost);
        assert!(
            error
                .to_string()
                .contains("worktree /tmp/worktree kept from an interrupted launch"),
            "{error}"
        );
        assert_eq!(failing.closed, 1, "{lost}: its workspace is closed");
        fs::copy(&whole, board.dir.join("tsk.json")).expect("repair");

        let mut next = FakeHost {
            listed: listed(false),
            ..host(&board)
        };
        dispatch(&board, false, &mut next).expect(lost);
        assert_eq!((next.creates, next.runs.len()), (0, 1), "{lost}");
    }
}

/// The launcher holds what the agent is started with. A host that may still run it needs it;
/// once nothing may, it goes.
#[test]
fn a_launcher_stays_while_the_host_may_still_run_it() {
    let removed = |host: FakeHost, board: &Board| {
        let mut host = host;
        dispatch(board, false, &mut host).expect_err("failed");
        !host.removed_launchers.is_empty()
    };
    let tab = |board: &Board, uncertain| FakeHost {
        command_session: Some(Err("rex timed out".into())),
        session_uncertain: uncertain,
        ..host(board)
    };
    let pane = |board: &Board, closes: bool| FakeHost {
        fail_run: Some("herdr timed out".into()),
        dirty: true,
        close_error: (!closes).then(|| "herdr is busy".into()),
        ..host(board)
    };
    let board = Board::new(1);
    assert!(removed(tab(&board, false), &board), "no tab opened");
    let board = Board::new(1);
    assert!(removed(pane(&board, true), &board), "its pane is closed");
    let board = Board::new(1);
    assert!(!removed(pane(&board, false), &board), "its pane is open");
    let board = Board::new(1);
    assert!(!removed(tab(&board, true), &board), "a tab may open");

    // Time is up, the launcher is gone, and there is no tab: whatever ran is closed.
    an_hour_later(&board);
    let mut next = FakeHost {
        command_session: Some(Ok(("session:s/window:new".into(), "p".into()))),
        reuse: Some(Err(RootPaneError::WorkspaceGone("never opened".into()))),
        launched_tab: Some(Ok(None)),
        listed: listed(false),
        ..host(&board)
    };
    dispatch(&board, false, &mut next).expect("launched");
    assert!(next.removed_launchers.is_empty(), "it ran, or never was");
}

/// Another board's task with the same number and profile has a tab of the same name. The note
/// says which tabs were there before.
#[test]
fn a_launch_notes_the_tabs_that_already_have_its_name() {
    let board = Board::new(1);
    let mut stopped = FakeHost {
        named_tabs: vec!["session:s/window:theirs".into()],
        command_session: Some(Ok(("session:s/window:ours".into(), "p".into()))),
        on_session: Some(Box::new(|| panic!("killed"))),
        ..host(&board)
    };
    killed(&board, false, &mut stopped);
    let (_claim, note) = LaunchClaim::take(&board.dir, board.ids[0]).expect("free");
    assert_eq!(
        note.expect("a note").tabs_before,
        Some(vec!["session:s/window:theirs".to_string()])
    );
}

/// A relaunch opens a pane that no record names yet: the note says which ones were there.
#[test]
fn a_relaunch_into_a_new_pane_notes_the_panes_that_already_have_its_name() {
    for (session, reuse, noted) in [
        ("session:s/block:old", Reuse::Replace as fn(_) -> _, true),
        ("session:s/block:old", Reuse::Add, true),
        ("session:s/window:w", Reuse::Replace, false),
    ] {
        let board = Board::new(1);
        write(&board.dir, |state| {
            let record = Dispatch {
                session: session.into(),
                host: AgentHost::Rex,
                ..elsewhere()
            };
            state.record_dispatch(board.ids[0], record).expect("record");
        });
        let before = ["session:s/window:w", "session:s/block:old"].map(String::from);
        let mut stopped = FakeHost {
            named_tabs: before.to_vec(),
            command_session: Some(Err("unused".into())),
            reuse: Some(Ok(reuse("session:s/block:old".into()))),
            on_session: Some(Box::new(|| panic!("killed"))),
            ..host(&board)
        };
        let run = catch_unwind(AssertUnwindSafe(|| {
            let mut state = board.store.load().expect("load");
            let (id, profiles) = (board.ids[0], &board.profiles);
            run_with_host(&mut state, id, profiles, true, HostKind::Rex, &mut stopped)
        }));
        assert!(run.is_err(), "the relaunch was to stop midway: {run:?}");
        let (_claim, note) = LaunchClaim::take(&board.dir, board.ids[0]).expect("free");
        let note = note.expect("a note");
        assert_eq!(note.stage, LaunchStage::Launching);
        assert_eq!(note.tabs_before, noted.then(|| before.to_vec()));
    }
}

/// Cleanup only removes what a record names, so an interrupted launch is recorded for it. The
/// task's status is not a launch's to change here.
#[test]
fn a_cleanup_first_records_what_an_interrupted_launch_left() {
    let record = |board: &Board, host_kind, host: &mut FakeHost| {
        let mut state = board.store.load().expect("load");
        record_interrupted(&board.store, &mut state, board.ids[0], host_kind, host)
    };
    for stopped in [killed_while_creating, killed_after_the_launch_line] {
        let board = Board::new(1);
        stopped(&board);
        let mut here = FakeHost {
            listed: listed(false),
            ..host(&board)
        };
        assert_eq!(
            record(&board, HostKind::Standalone, &mut here),
            Err(CleanupError::OtherHost(crate::domain::AgentHost::Herdr))
        );
        assert_eq!(board.saved(0).dispatch, None);
        record(&board, HostKind::Herdr, &mut here).expect("recorded");
        let task = board.saved(0);
        assert_eq!(task.dispatch.expect("record").worktree, WORKTREE);
        assert_eq!(task.status, HumanStatus::Open);
        assert!(!note(&board).exists());
    }

    // A note the task has moved on from says nothing about the dispatch it has.
    let board = Board::new(1);
    killed_after_the_launch_line(&board);
    write(&board.dir, |state| {
        state
            .record_dispatch(board.ids[0], elsewhere())
            .expect("recorded");
    });
    let mut unasked = FakeHost {
        listed: listed(false),
        ..host(&board)
    };
    record(&board, HostKind::Rex, &mut unasked).expect("nothing to record");
    assert_eq!(board.saved(0).dispatch, Some(elsewhere()));
    assert!(!note(&board).exists());

    // One under way is not to be cleaned, and one that left nothing has nothing to clean.
    let board = Board::new(1);
    let (claim, _) = LaunchClaim::take(&board.dir, board.ids[0]).expect("under way");
    assert_eq!(
        record(&board, HostKind::Herdr, &mut host(&board)),
        Err(CleanupError::Host(
            DispatchError::AlreadyLaunching.to_string()
        ))
    );
    drop(claim);
    killed_while_creating(&board);
    an_hour_later(&board);
    record(&board, HostKind::Herdr, &mut host(&board)).expect("nothing left");
    assert_eq!(board.saved(0).dispatch, None);
    assert!(!note(&board).exists());
}

/// What the real host reads before a launch: the task as it is saved, or that nothing can say.
#[test]
fn the_host_reads_a_task_as_the_store_holds_it() {
    use crate::dispatch::DispatchHost;
    let board = Board::new(1);
    let id = board.ids[0];
    let mut host = SystemDispatchHost::in_state_dir(&board.dir);
    let held = |board: &Board| Ok(StoredTask::Held(Box::new(board.saved(0))));
    assert_eq!(host.stored_task(id), held(&board));
    write(&board.dir, |state| {
        state.record_dispatch(id, elsewhere()).expect("record");
    });
    assert_eq!(host.stored_task(id), held(&board));
    assert_eq!(board.saved(0).dispatch, Some(elsewhere()));
    assert_eq!(host.stored_task(Uuid::new_v4()), Ok(StoredTask::Gone));

    let live = board.dir.join("tsk.json");
    fs::write(&live, "{").expect("break");
    assert!(
        host.stored_task(id).is_err(),
        "unreadable: nothing launches"
    );
    fs::remove_file(&live).expect("lose it");
    assert!(board.dir.join("tsk.json.1").exists());
    assert_eq!(host.stored_task(id), Ok(StoredTask::NoStore));
    fs::remove_file(board.dir.join("tsk.json.1")).expect("lose that too");
    assert_eq!(host.stored_task(id), Ok(StoredTask::NoStore));
}

/// T1 in a project that no path names, checked out in `directory` here and at `/srv/app` on `box`.
fn neutral(directory: &str) -> Board {
    let board = Board::new(1);
    write(&board.dir, |state| {
        let box_env = EnvId::parse("box-22222222").expect("id");
        state.register_environment(&box_env, "box").expect("env");
        let path = state.add_neutral_project("App").expect("project");
        let scope = TaskScope::Project { path: path.clone() };
        let id = board.ids[0];
        state.edit(id, "task 1", None, scope, None).expect("move");
        for (env, at) in [(None, directory), (Some(&box_env), "/srv/app")] {
            assert_eq!(state.add_checkout(&path, env, at), Ok(true));
        }
    });
    board
}

/// Its key is no path, and what an interrupted launch notes is the directory it ran in.
#[test]
fn an_interrupted_launch_of_a_neutral_project_is_found_in_its_checkout() {
    let clean = |board: &Board| {
        let mut host = FakeHost {
            listed: listed(false),
            ..host(board)
        };
        let mut state = board.store.load().expect("load");
        let id = board.ids[0];
        record_interrupted(&board.store, &mut state, id, HostKind::Herdr, &mut host)
    };
    let board = neutral("/repos/app");
    killed_after_the_launch_line(&board);
    an_hour_later(&board);
    clean(&board).expect("its own launch");
    let record = board.saved(0).dispatch.expect("recorded for the cleanup");
    assert_eq!(record.worktree, WORKTREE);

    // One in a directory the project is not in stays another project's.
    let board = neutral("/repos/app");
    killed_after_the_launch_line(&board);
    write(&board.dir, |state| {
        let path = state.add_neutral_project("Other").expect("project");
        let scope = TaskScope::Project { path };
        let id = board.ids[0];
        state.edit(id, "task 1", None, scope, None).expect("move");
    });
    let Err(CleanupError::Host(left)) = clean(&board) else {
        panic!("nothing of this project to clean");
    };
    assert!(
        left.contains("left /tmp/worktree in /repos/app, "),
        "{left}"
    );
    assert_eq!(board.saved(0).dispatch, None);
}

/// The same when the task launches on another machine next: what is left here is settled first.
#[test]
fn a_neutral_projects_launch_here_is_settled_before_one_on_another_machine() {
    let real = Board::new(0);
    let board = neutral(&real.dir.to_string_lossy());
    killed_after_the_launch_line(&board);
    an_hour_later(&board);
    write(&board.dir, |state| {
        let env = EnvId::parse("box-22222222").expect("id");
        assert_eq!(state.set_task_env(board.ids[0], Some(env)), Ok(true));
    });
    let mut host = FakeHost {
        listed: listed(false),
        ..host(&board)
    };
    let result = dispatch(&board, false, &mut host).expect("its own agent, found");
    assert_eq!(result.record.env, None, "it runs here");
    assert_eq!(result.record.worktree, WORKTREE);
    assert_eq!(host.creates, 0);
}

/// The real host's answer: there from the moment it is written until it ran or was removed.
#[test]
fn a_launcher_is_unused_until_it_is_gone() {
    use crate::dispatch::DispatchHost;
    let board = Board::new(1);
    let mut host = SystemDispatchHost::in_state_dir(&board.dir);
    assert!(!host.launcher_unused("w9"));
    let launcher = host.write_launcher("w9", "exit 0").expect("launcher");
    assert!(host.launcher_unused("w9"));
    assert!(!host.launcher_unused("w1"), "another one's");
    fs::remove_file(launcher).expect("it ran");
    assert!(!host.launcher_unused("w9"));
}

/// The task is sent to another machine, and the repository its launch here was cut off in is gone.
/// The worktree is outside it, so an agent may still run there: only the host can rule that out.
#[test]
fn a_launch_cut_off_in_a_repository_that_is_gone_still_counts() {
    use crate::domain::AgentHost;
    let launch_there = |board: &Board, here: HostKind, host: &mut FakeHost| {
        let state = board.store.load().expect("load");
        let (id, profiles) = (board.ids[0], &board.profiles);
        let job = check_with_host(&state, id, profiles, false, HostKind::Herdr, host);
        let mut job = job.expect("eligible");
        let env = EnvId::parse("box-22222222").expect("id");
        job.on = LaunchOn::There {
            env,
            here,
            checkouts_here: vec!["/repos/app".into()],
        };
        launch_with_host(&job, None, host).map(drop)
    };
    let board = Board::new(1);
    killed_after_the_launch_line(&board);
    let mut open = host(&board);
    let refused = launch_there(&board, HostKind::Rex, &mut open);
    assert_eq!(refused, Err(DispatchError::OtherHost(AgentHost::Herdr)));
    let refused = launch_there(&board, HostKind::Herdr, &mut open).expect_err("it may run");
    assert!(
        refused.to_string().contains("close workspace w9 first"),
        "{refused}"
    );
    assert!(note(&board).exists(), "the only word of that agent stays");

    // This board has no way to the other machine, which is as far as a launch there gets.
    let went_on = |refused: Result<(), DispatchError>| {
        let gone_on = matches!(&refused, Err(DispatchError::OtherEnvironment(_)));
        assert!(gone_on, "{refused:?}");
        assert!(!note(&board).exists());
    };
    let mut closed = FakeHost {
        launched_tab: Some(Ok(None)),
        ..host(&board)
    };
    went_on(launch_there(&board, HostKind::Herdr, &mut closed));
    // No agent was asked for yet, so there is nothing to ask the host.
    killed_while_creating(&board);
    went_on(launch_there(&board, HostKind::Standalone, &mut open));
}
