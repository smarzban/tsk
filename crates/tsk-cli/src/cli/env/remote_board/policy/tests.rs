use std::time::SystemTime;

use super::*;
use crate::domain::{
    AgentHost, Artifact, Assignee, AssigneeKind, BlockDraft, Dispatch, ProjectChange,
    ProvenanceOrigin,
};
use crate::scope::remote_project_key;

const PROJECT: &str = "/w/app";

fn env() -> EnvId {
    EnvId::parse("box-664a1c4a").expect("id")
}

fn project(path: &str) -> TaskScope {
    TaskScope::Project { path: path.into() }
}

fn saved(mut state: DomainState) -> DomainState {
    state.assign_numbers_for_persistence();
    state.clear_merge_bases();
    state.take_completed();
    state
}

fn add(state: &mut DomainState, title: &str) -> Uuid {
    state
        .create(
            title,
            None,
            project(PROJECT),
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create")
}

/// A board with one started task, T1, and the machine `box` linked to it.
fn board() -> (DomainState, Uuid) {
    let mut state = DomainState::new();
    state.register_environment(&env(), "box").expect("env");
    let id = add(&mut state, "one");
    state.set_status(id, HumanStatus::Started).expect("start");
    (saved(state), id)
}

fn admitted(board: &DomainState, changes: &mut ChangeSet) -> Result<(), String> {
    let env = env();
    let sender = Sender::Linked {
        env: &env,
        name: "box",
        owner: Some("sam"),
    };
    admit(board, changes, &sender)
}

/// What `change` makes of the board, sent from `box`.
fn from_box(
    board: &DomainState,
    change: impl FnOnce(&mut DomainState),
) -> Result<ChangeSet, String> {
    let mut there = board.clone();
    change(&mut there);
    let mut changes = there.changes();
    admitted(board, &mut changes).map(|()| changes)
}

/// The change set a program that is no tsk would send: a new status for T1, and `forge` done to it.
fn forged(board: &DomainState, id: Uuid, forge: impl FnOnce(&mut Task)) -> Result<(), String> {
    let mut there = board.clone();
    there.set_status(id, HumanStatus::Ready).expect("status");
    let mut changes = there.changes();
    forge(&mut changes.tasks[0]);
    admitted(board, &mut changes)
}

fn dispatch() -> Dispatch {
    Dispatch {
        argv: vec!["claude".into()],
        worktree: "/elsewhere".into(),
        branch: "t1-one".into(),
        base: None,
        base_ref: None,
        base_commit: None,
        base_remote: None,
        host: AgentHost::Herdr,
        session: "w1".into(),
        at: SystemTime::UNIX_EPOCH,
        cleaned: false,
        env: None,
        operation_id: None,
    }
}

fn a_file() -> Artifact {
    Artifact {
        target: "/etc/hosts".into(),
        label: None,
        by: "claude".into(),
        round: 0,
        at: SystemTime::UNIX_EPOCH,
        env: None,
    }
}

#[test]
fn what_a_board_does_passes_and_is_signed_as_that_machines() {
    let (board, id) = board();
    let changes = from_box(&board, |state| {
        state.set_status(id, HumanStatus::Ready).expect("status");
        add(state, "two");
        state.set_project_title(PROJECT, "Atlas").expect("title");
    })
    .expect("admitted");
    assert_eq!(changes.tasks.len(), 2);
    let one = changes.tasks.iter().find(|task| task.id == id).expect("T1");
    let last = one.history.last().expect("event");
    assert_eq!(last.by.as_deref(), Some("box"), "never the owner");
}

#[test]
fn a_new_reply_is_signed_and_the_owners_stay_as_they_are() {
    let (mut board, id) = board();
    let draft = BlockDraft {
        why: Some("which one?".into()),
        ..BlockDraft::default()
    };
    board.block(id, draft, "claude").expect("block");
    board.reply(id, "the left one", OWNER).expect("reply");
    let board = saved(board);

    let changes = from_box(&board, |state| {
        state.reply(id, "the right one", OWNER).expect("reply");
    })
    .expect("admitted");
    let replies = &changes.tasks[0].block.as_ref().expect("block").replies;
    let by: Vec<&str> = replies.iter().map(|reply| reply.by.as_str()).collect();
    assert_eq!(by, [OWNER, "box"]);

    let edited = from_box(&board, |state| {
        state.edit_reply(id, 0, "the right one").expect("edit")
    });
    let deleted = from_box(&board, |state| state.delete_reply(id, 0).expect("delete"));
    for refused in [edited, deleted] {
        let reason = refused.expect_err("the owner's words");
        assert!(reason.contains("owner's replies"), "{reason}");
    }
}

/// Each of these makes the board's machine act on what another one said.
#[test]
fn what_the_boards_machine_acts_on_cannot_be_sent() {
    let (board, id) = board();
    type Forge = fn(&mut Task);
    let forgeries: [(Forge, &str); 9] = [
        (|task| task.dispatch = Some(dispatch()), "a dispatch record"),
        (|task| task.artifacts.push(a_file()), "an artifact"),
        (|task| task.env = Some(env()), "the machine a task runs on"),
        (|task| task.number = Some(9), "a number"),
        (|task| drop(task.history.remove(0)), "a paper trail"),
        (
            |task| task.scope = project("/home/sam/secret"),
            "no project /home/sam/secret",
        ),
        (
            |task| task.base = Some("--upload-pack=id".into()),
            "no branch name",
        ),
        (
            |task| task.assignee = Some("a b".into()),
            "no assignee name",
        ),
        (|task| task.title = " ".into(), "title"),
    ];
    for (forge, reason) in forgeries {
        let refused = forged(&board, id, forge).expect_err(reason);
        assert!(refused.contains(reason), "{reason}: {refused}");
    }
    forged(&board, id, |_| {}).expect("the same change with nothing forged");
}

#[test]
fn a_recorded_dispatch_stays_as_it_is() {
    let (mut board, id) = board();
    board.record_dispatch(id, dispatch()).expect("record");
    let board = saved(board);
    let refused = forged(&board, id, |task| {
        task.dispatch.as_mut().expect("record").worktree = "/w".into();
    });
    assert!(refused.expect_err("refused").contains("a dispatch record"));
    forged(&board, id, |_| {}).expect("a status beside it changes");
}

#[test]
fn a_task_goes_only_to_a_project_of_the_board_or_of_that_machine() {
    let (board, id) = board();
    let own = remote_project_key(&env(), "/home/sam/api").expect("key");
    let other = EnvId::parse("other-664a1c4b").expect("id");
    let other = remote_project_key(&other, "/home/sam/api").expect("key");
    forged(&board, id, |task| task.scope = project(&own)).expect("its own");
    forged(&board, id, |task| task.scope = project(&other)).expect_err("another machine's");
    forged(&board, id, |task| task.scope = TaskScope::Global).expect("the desk");
}

#[test]
fn a_change_from_before_the_boards_own_is_refused_and_a_repeated_one_is_dropped() {
    let (board, id) = board();
    let mut there = board.clone();
    there.set_status(id, HumanStatus::Ready).expect("status");

    let mut taken = board.clone();
    taken.take_changes(there.changes());
    let taken = saved(taken);
    let mut changes = there.changes();
    admitted(&taken, &mut changes).expect("its answer was lost");
    assert!(changes.tasks.is_empty());

    let mut moved = board.clone();
    moved.set_status(id, HumanStatus::Open).expect("status");
    let moved = saved(moved);
    let mut changes = there.changes();
    let refused = admitted(&moved, &mut changes).expect_err("changed meanwhile");
    assert!(refused.contains("T1 changed on the board"), "{refused}");
}

#[test]
fn projects_and_names_that_the_board_does_not_know_are_refused() {
    let (board, _) = board();
    let titled = |key: &str, title: &str| {
        let mut changes = board.changes();
        let change = ProjectChange {
            title: Some(title.into()),
            ..ProjectChange::default()
        };
        changes.projects.insert(key.into(), change);
        admitted(&board, &mut changes)
    };
    titled(PROJECT, "Atlas").expect("a project");
    titled("/home/sam/secret", "Atlas").expect_err("unknown");
    titled(PROJECT, " Atlas ").expect_err("not a title");
    let mut changes = board.changes();
    changes.hidden.insert("a b".into(), true);
    admitted(&board, &mut changes).expect_err("no name");
    let mut changes = board.changes();
    changes.format += 1;
    admitted(&board, &mut changes).expect_err("another format");
}

/// The owner finishes T1 on the board's machine, and T2 launches an agent there with whatever
/// T2 says by then.
#[test]
fn a_task_that_launches_by_itself_is_not_a_linked_machines_to_write() {
    let (mut board, _) = board();
    let waiting = add(&mut board, "two");
    board.assign_numbers_for_persistence();
    let claude = || Some(Assignee::agent("claude"));
    board.assign(waiting, claude()).expect("assign");
    board.set_after_on_create(waiting, &[1]).expect("after");
    let board = saved(board);
    let reason = "set up only on the board's own machine";
    let refused = |change: fn(&mut Task)| {
        let mut there = board.clone();
        there
            .set_status(waiting, HumanStatus::Ready)
            .expect("status");
        let mut changes = there.changes();
        change(&mut changes.tasks[0]);
        admitted(&board, &mut changes)
    };
    assert!(refused(|_| {}).expect_err("ready").contains(reason));
    refused(|task| task.after.clear()).expect("it waits on nothing");
    refused(|task| task.assignee = None).expect("nobody to launch");
    refused(|task| task.scope = project(&remote_project_key(&env(), "/w").expect("key")))
        .expect("it launches on that machine itself");

    // One the owner set up keeps its words, whatever else changes.
    let mut ready = board.clone();
    ready
        .set_status(waiting, HumanStatus::Ready)
        .expect("status");
    let ready = saved(ready);
    let said = |change: fn(&mut Task)| {
        let mut there = ready.clone();
        there.archive_task(waiting).expect("archive");
        let mut changes = there.changes();
        change(&mut changes.tasks[0]);
        admitted(&ready, &mut changes)
    };
    said(|_| {}).expect("archived");
    let notes = said(|task| task.notes = Some("and run this".into()));
    assert!(notes.expect_err("its prompt").contains(reason));
}

/// An undo on the board's machine puts back what the entry says, with nobody looking at it.
#[test]
fn an_undo_entry_cannot_carry_what_the_board_never_had() {
    let (board, id) = board();
    let mut there = board.clone();
    there
        .change_status(&[id], HumanStatus::Ready, false)
        .expect("status");
    let mut changes = there.changes();
    let honest = changes.undo.clone();
    assert!(!honest.is_empty());
    let expected_revision = changes.tasks[0].revision;
    let forged = [
        UndoEntry::Artifacts {
            id,
            previous: vec![a_file()],
            expected_revision,
        },
        UndoEntry::Assign {
            id,
            previous: Some("claude".into()),
            previous_kind: AssigneeKind::Agent,
            expected_revision,
        },
        UndoEntry::Status {
            id,
            previous: HumanStatus::Done,
            expected_revision,
        },
        UndoEntry::SetAfter {
            id,
            previous: vec![1],
            expected_revision,
        },
    ];
    changes.undo.extend(forged);
    admitted(&board, &mut changes).expect("admitted without them");
    assert_eq!(changes.undo, honest);
}

/// Otherwise the undo hint would go away under whoever just made the change.
#[test]
fn what_a_board_does_can_still_be_undone_there() {
    let (mut board, id) = board();
    let other = add(&mut board, "two");
    board.assign_numbers_for_persistence();
    let board = saved(board);
    type Change = fn(&mut DomainState, Uuid, Uuid);
    let changes: [(Change, &str); 9] = [
        (|state, id, _| state.complete(id).expect("done"), "done"),
        (
            |state, id, _| state.soft_delete(id).expect("delete"),
            "delete",
        ),
        (
            |state, id, _| drop(state.file_tasks(&[id], false).expect("archive")),
            "archive",
        ),
        (
            |state, id, _| {
                drop(
                    state
                        .assign(id, Some(Assignee::agent("pi")))
                        .expect("assign"),
                )
            },
            "assign",
        ),
        (
            |state, id, _| drop(state.set_base(id, Some("main".into())).expect("base")),
            "base",
        ),
        (
            |state, id, _| {
                let added = state.with_steps_undo(id, |state| state.add_step(id, "a step"));
                drop(added.expect("step"));
            },
            "step",
        ),
        (
            |state, id, _| drop(state.set_project_title(PROJECT, "Atlas").map(|_| id)),
            "title",
        ),
        (
            |state, id, other| state.complete_batch(&[id, other]).expect("both"),
            "a set",
        ),
        (
            |state, id, _| {
                let moved = state.change_status(&[id], HumanStatus::Ready, false);
                drop(moved.expect("ready"));
            },
            "ready",
        ),
    ];
    for (change, what) in changes {
        let mut there = board.clone();
        change(&mut there, id, other);
        let mut changes = there.changes();
        let made = changes.undo.clone();
        assert!(!made.is_empty(), "{what}");
        admitted(&board, &mut changes).expect(what);
        assert_eq!(changes.undo, made, "{what}");
    }
}
