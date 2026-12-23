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
use crate::dispatch::{
    check_with_host, dispatch_and_save, record_interrupted, save_releasing_with_host, ClaimError,
    CleanupError, DispatchError, DispatchResult, HostKind, LaunchClaim, ListedWorktree,
    ReleasedStart, Reuse, RootPaneError,
};
use crate::domain::HumanStatus;

/// Where [`FakeHost`] puts a worktree.
const WORKTREE: &str = "/tmp/worktree";

fn listed(locked: bool) -> Option<ListedWorktree> {
    Some(ListedWorktree {
        path: WORKTREE.into(),
        locked,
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
    let lines: Vec<&str> = whole.lines().collect();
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

/// Another process launches a released task's agent first. That launch owns the task, so it is
/// not put back to ready under it.
#[test]
fn a_released_task_another_launch_has_stays_started() {
    let board = Board::releasing(2);
    let (claim, _) = LaunchClaim::take(&board.dir, board.ids[1]).expect("another process");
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
    assert_eq!(
        released[0].start,
        ReleasedStart::LaunchFailed(DispatchError::AlreadyLaunching.to_string())
    );
    assert_eq!(board.saved(1).status, HumanStatus::Started);
    assert!(host.runs.is_empty());
    drop(claim);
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
