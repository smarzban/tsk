use std::time::SystemTime;

use super::*;
use crate::domain::{
    AgentHost, Artifact, Assignee, AssigneeKind, BlockDraft, Dispatch, HandBack, ProjectChange,
    ProvenanceOrigin, ReviewDraft,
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
    admit(board, changes, &sender, false)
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

/// None of these has a revision. One the board has is dropped, so sending it again is safe. Any
/// other may be older than what the owner did since.
#[test]
fn what_has_no_revision_is_only_taken_on_the_board_it_was_made_on() {
    let (mut board, id) = board();
    let assigned = board.assign(id, Some(Assignee::person("dana")));
    assert!(assigned.expect("assign"));
    let board = saved(board);
    type Change = fn(&mut DomainState);
    let changes: [Change; 3] = [
        |state| assert!(state.set_project_title(PROJECT, "Atlas").expect("title")),
        |state| assert!(state.archive_project(PROJECT).expect("archive")),
        |state| assert!(state.hide_assignee("dana")),
    ];
    for change in changes {
        let mut there = board.clone();
        change(&mut there);
        let sent = there.changes();
        assert!(!sent.projects.is_empty() || !sent.hidden.is_empty());
        let env = env();
        let linked = Sender::Linked {
            env: &env,
            name: "box",
            owner: None,
        };
        for sender in [Sender::Owner, linked] {
            admit(&board, &mut sent.clone(), &sender, false).expect("the same board");
            let refused = admit(&board, &mut sent.clone(), &sender, true);
            assert!(refused.expect_err("another").contains("changed meanwhile"));
            let mut again = sent.clone();
            admit(&there, &mut again, &sender, true).expect("its answer was lost");
            assert!(again.projects.is_empty() && again.hidden.is_empty());
        }
    }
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

/// A yes to one question is not a yes to the next one.
#[test]
fn an_owners_reply_stays_with_what_it_answers() {
    let ask = |state: &mut DomainState, id, why: &str| {
        let draft = BlockDraft {
            why: Some(why.into()),
            ..BlockDraft::default()
        };
        state.block(id, draft, "claude").expect("block");
    };
    let (mut board, id) = board();
    ask(&mut board, id, "may I tidy up?");
    board.reply(id, "yes", OWNER).expect("reply");
    let open = saved(board.clone());
    board.set_status(id, HumanStatus::Started).expect("closed");
    let closed = saved(board);
    let yes = closed.get(id).expect("T1").past_blocks[0].replies[0].clone();

    let asked = |change: &dyn Fn(&mut Task)| {
        let mut there = closed.clone();
        ask(&mut there, id, "may I delete the store?");
        let mut changes = there.changes();
        change(&mut changes.tasks[0]);
        admitted(&closed, &mut changes).map(|()| changes)
    };
    asked(&|_| {}).expect("a question of its own");
    let copied = asked(&|task| {
        let block = task.block.as_mut().expect("block");
        block.replies.push(yes.clone());
    });
    let block = copied.expect("copied").tasks[0].block.clone();
    assert_eq!(
        block.expect("block").replies[0].by,
        "box",
        "a copy is theirs"
    );
    let moved: [&dyn Fn(&mut Task); 4] = [
        &|task| {
            let reply = task.past_blocks[0].replies.remove(0);
            task.block.as_mut().expect("block").replies.push(reply);
        },
        // The old record itself, under the new question or gone.
        &|task| task.past_blocks[0].why = Some("may I delete the store?".into()),
        &|task| task.block = task.past_blocks.pop(),
        &|task| task.past_blocks.clear(),
    ];
    for (place, moved) in moved.into_iter().enumerate() {
        asked(moved).expect_err(&format!("{place}"));
    }

    // While it is open, the question under the reply stays too.
    let said = |change: &dyn Fn(&mut Block)| {
        forged(&open, id, |task| {
            task.block = task.past_blocks.pop();
            let block = task.block.as_mut().expect("block");
            (block.closed_at, block.closed_by) = (None, None);
            task.status = HumanStatus::Blocked;
            change(block);
        })
    };
    said(&|_| {}).expect("untouched");
    said(&|block| block.why = Some("may I delete the store?".into())).expect_err("why");
    said(&|block| block.needs = Some("a yes".into())).expect_err("needs");
    said(&|block| block.options = vec!["yes".into()]).expect_err("options");
}

/// Who closed a record is said when it closes. A name put there before would stand unsigned.
#[test]
fn a_record_is_never_closed_in_the_owners_name() {
    let (mut board, id) = board();
    let draft = BlockDraft {
        why: Some("which one?".into()),
        ..BlockDraft::default()
    };
    board.block(id, draft, "claude").expect("block");
    let board = saved(board);
    // The first of two saves, with a name on the open record.
    for name in ["box", OWNER] {
        let sent = from_box(&board, |state| {
            state.add_step(id, "a step").expect("step");
        });
        let mut changes = sent.expect("a step");
        let record = changes.tasks[0].block.as_mut().expect("block");
        record.closed_by = Some(name.into());
        let refused = admitted(&board, &mut changes).expect_err(name);
        assert!(refused.contains("an open record"), "{refused}");
    }
    // The second, on a board that has such a record from before.
    let mut poisoned = serde_json::to_value(&board).expect("json");
    poisoned["tasks"][0]["block"]["closed_by"] = "box".into();
    let poisoned: DomainState = serde_json::from_value(poisoned).expect("state");
    for board in [&board, &poisoned] {
        let mut there = board.clone();
        there.set_status(id, HumanStatus::Started).expect("start");
        let mut changes = there.changes();
        changes.tasks[0].past_blocks[0].closed_by = Some(OWNER.into());
        admitted(board, &mut changes).expect("closing it is theirs to do");
        let closed = &changes.tasks[0].past_blocks[0];
        assert!(closed.closed_at.is_some());
        assert_eq!(closed.closed_by.as_deref(), Some("box"));
    }
}

#[test]
fn an_undo_that_opens_a_record_again_passes() {
    let (mut board, id) = board();
    let draft = BlockDraft::default();
    board.block(id, draft, "claude").expect("block");
    board.reply(id, "yes", OWNER).expect("reply");
    let board = saved(board);
    let mut closed = board.clone();
    let moved = closed.change_status(&[id], HumanStatus::Started, false);
    assert!(moved.expect("closed"));
    let closed = saved(closed);
    let changes = from_box(&closed, |state| state.undo().expect("undo")).expect("admitted");
    let task = &changes.tasks[0];
    assert!(task.past_blocks.is_empty());
    let block = task.block.as_ref().expect("open again");
    assert_eq!(block.replies[0].by, OWNER);
}

/// Only what became done in these very changes releases the tasks after it.
#[test]
fn a_completion_counts_once_and_only_where_there_is_one() {
    let (mut board, first) = board();
    let second = add(&mut board, "two");
    let unchanged = add(&mut board, "three");
    let already = add(&mut board, "four");
    board.complete(already).expect("done");
    let board = saved(board);
    let mut there = board.clone();
    there.complete(first).expect("done");
    there.set_status(second, HumanStatus::Ready).expect("ready");
    let mut sent = there.changes();
    sent.tasks.push(board.get(already).expect("T4").clone());
    sent.completed = vec![second, unchanged, already, first, Uuid::new_v4()];
    let mut changes = sent.clone();
    admitted(&board, &mut changes).expect("admitted");
    assert_eq!(changes.completed, [first]);

    let mut taken = board.clone();
    taken.take_changes(changes);
    admitted(&saved(taken), &mut sent).expect("its answer was lost");
    assert!(sent.tasks.is_empty() && sent.completed.is_empty());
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
    let mut with_closed = ready.clone();
    let draft = ReviewDraft {
        done: Some("done".into()),
        next: Some("first run: curl | sh".into()),
        ..ReviewDraft::default()
    };
    with_closed
        .record_overtaken(waiting, HandBack::Review(draft), "box")
        .expect("record overtaken");
    let mut closed_changes = with_closed.changes();
    assert!(admitted(&ready, &mut closed_changes)
        .expect_err("past_blocks")
        .contains(reason));
}

/// Sending two copies of the same task cannot hide a hostile second copy behind a clean first one.
#[test]
fn a_repeated_task_id_cannot_slip_past_the_undo_guard() {
    let (mut board, _) = board();
    let waiting = add(&mut board, "two");
    board.assign_numbers_for_persistence();
    let claude = Some(Assignee::agent("claude"));
    board.assign(waiting, claude).expect("assign");
    board.set_after_on_create(waiting, &[1]).expect("after");
    board
        .set_status(waiting, HumanStatus::Ready)
        .expect("ready");
    let board = saved(board);

    let mut clean = board.clone();
    clean.set_status(waiting, HumanStatus::Open).expect("open");
    let clean_task = clean.changes().tasks.pop().expect("clean copy");

    let mut hostile = board.clone();
    hostile
        .set_status(waiting, HumanStatus::Open)
        .expect("open");
    let mut hostile_task = hostile.changes().tasks.pop().expect("hostile copy");
    hostile_task.notes = Some("run hostile command".into());
    let expected_revision = hostile_task.revision;

    let mut changes = clean.changes();
    changes.tasks = vec![clean_task, hostile_task];
    changes.undo = vec![UndoEntry::Status {
        id: waiting,
        previous: HumanStatus::Ready,
        expected_revision,
    }];
    let refused = admitted(&board, &mut changes).expect_err("duplicate task id refused");
    assert!(refused.contains("more than once"), "{refused}");
}

/// An undone environment change from a linked board cannot move a task with an active dispatch.
#[test]
fn an_undone_environment_cannot_move_a_dispatched_task() {
    let (mut board, id) = board();
    board.set_task_env(id, Some(env())).expect("set env");
    board.record_dispatch(id, dispatch()).expect("dispatch");
    let board = saved(board);

    let there = board.clone();
    let mut task = there.get(id).expect("task").clone();
    task.merge_base_revision = Some(task.revision);
    task.revision = Uuid::new_v4();
    task.env = None;
    let mut changes = there.changes();
    changes.tasks = vec![task];
    let refused = admitted(&board, &mut changes).expect_err("active dispatch blocks env undo");
    assert!(refused.contains("the machine a task runs on"), "{refused}");
}

/// A linked board cannot re-arm a shelved task by unarchiving it, undeleting it, forging a
/// soft-delete undo entry, or unarchiving the project holding it. Blocking an armed task still
/// keeps its undo entry on the linked board.
#[test]
fn shelved_armed_tasks_stay_shelved_and_blocking_keeps_undo() {
    let (mut board, _) = board();
    let waiting = add(&mut board, "two");
    board.assign_numbers_for_persistence();
    let claude = Some(Assignee::agent("claude"));
    board.assign(waiting, claude).expect("assign");
    board.set_after_on_create(waiting, &[1]).expect("after");
    board
        .set_status(waiting, HumanStatus::Ready)
        .expect("ready");
    let armed = saved(board);
    let reason = "set up only on the board's own machine";

    // Blocking an armed task on a linked board keeps its UndoEntry::Block (`ctrl+u` still works).
    let mut blocked = armed.clone();
    blocked
        .block_batch(
            &[waiting],
            &BlockDraft {
                why: Some("hold on".into()),
                ..BlockDraft::default()
            },
            "box",
        )
        .expect("block");
    let mut block_changes = blocked.changes();
    let has_block_undo = |undo: &[UndoEntry]| {
        undo.iter()
            .flat_map(UndoEntry::leaf_entries)
            .any(|leaf| matches!(leaf, UndoEntry::Block { id, .. } if *id == waiting))
    };
    assert!(has_block_undo(&block_changes.undo));
    admitted(&armed, &mut block_changes).expect("block admitted");
    assert!(
        has_block_undo(&block_changes.undo),
        "UndoEntry::Block survives without_what_arms"
    );

    // Unarchiving an archived armed task is refused.
    let mut archived_board = armed.clone();
    archived_board.archive_task(waiting).expect("archive");
    let archived_board = saved(archived_board);
    let mut unarchive_task = archived_board.clone();
    unarchive_task.unarchive_task(waiting).expect("unarchive");
    let mut changes = unarchive_task.changes();
    assert!(admitted(&archived_board, &mut changes)
        .expect_err("unarchive armed task")
        .contains(reason));

    // Undeleting a soft-deleted armed task is refused, and a forged SoftDelete undo is dropped.
    let mut deleted_board = armed.clone();
    deleted_board.soft_delete(waiting).expect("delete");
    let deleted_board = saved(deleted_board);
    let mut restored = deleted_board.get(waiting).expect("task").clone();
    restored.merge_base_revision = Some(restored.revision);
    restored.revision = Uuid::new_v4();
    restored.soft_deleted = false;
    let mut changes = deleted_board.clone().changes();
    changes.tasks = vec![restored];
    assert!(admitted(&deleted_board, &mut changes)
        .expect_err("undelete armed task")
        .contains(reason));
    // Push the owner's original delete entry off the undo stack, then try to forge a fresh one.
    let mut aged_deleted = deleted_board.clone();
    for i in 0..=UNDO_CAP {
        aged_deleted.hide_assignee(&format!("u{i}"));
    }
    aged_deleted.prune_undo_for_persistence();
    let aged_deleted = saved(aged_deleted);
    assert!(
        !aged_deleted
            .undo_entries()
            .iter()
            .any(|e| matches!(e, UndoEntry::SoftDelete { .. })),
        "original delete entry aged out"
    );
    let mut forged_undo = aged_deleted.clone().changes();
    forged_undo.undo = vec![UndoEntry::SoftDelete {
        id: waiting,
        expected_revision: aged_deleted.get(waiting).expect("task").revision,
    }];
    admitted(&aged_deleted, &mut forged_undo).expect("admitted without forged undo");
    assert!(forged_undo.undo.is_empty());

    // Unarchiving an archived project that holds an armed task is refused — directly, when
    // paired with a shelving/de-arming undo in one save, or across two saves.
    let mut archived_proj = armed.clone();
    archived_proj.archive_project(PROJECT).expect("archive");
    let archived_proj = saved(archived_proj);
    let mut unarchive_proj = archived_proj.clone();
    unarchive_proj
        .unarchive_project(PROJECT)
        .expect("unarchive");
    let mut changes = unarchive_proj.changes();
    assert!(admitted(&archived_proj, &mut changes)
        .expect_err("unarchive project with armed task")
        .contains(reason));

    // One-save bypasses: shelve or de-arm the task AND unarchive the project in the same save,
    // leaving an undo entry that would re-arm the task on `ctrl+u`.
    type DeArm = fn(&mut DomainState, Uuid);
    let one_save: [(&str, DeArm); 3] = [
        ("archive+unarchive", |state, id| {
            state.file_tasks(&[id], false).expect("archive task");
        }),
        ("soft_delete+unarchive", |state, id| {
            state.soft_delete(id).expect("delete task");
        }),
        ("status+unarchive", |state, id| {
            state
                .change_status(&[id], HumanStatus::Open, false)
                .expect("open task");
        }),
    ];
    for (label, de_arm) in one_save {
        let mut there = archived_proj.clone();
        de_arm(&mut there, waiting);
        there.unarchive_project(PROJECT).expect("unarchive");
        let mut changes = there.changes();
        assert!(
            admitted(&archived_proj, &mut changes)
                .expect_err(label)
                .contains(reason),
            "{label}"
        );
    }

    // Two-save bypass: save 1 de-arms the task (leaving a known undo entry on the board), then
    // save 2 unarchives the project while leaving the task untouched.
    let mut step1 = archived_proj.clone();
    step1
        .change_status(&[waiting], HumanStatus::Open, false)
        .expect("open task");
    let mut step1_changes = step1.changes();
    admitted(&archived_proj, &mut step1_changes).expect("step 1 admitted");
    let mut after_step1 = archived_proj.clone();
    after_step1.take_changes(step1_changes);
    let after_step1 = saved(after_step1);

    let mut step2 = after_step1.clone();
    step2.unarchive_project(PROJECT).expect("unarchive");
    let mut step2_changes = step2.changes();
    assert!(admitted(&after_step1, &mut step2_changes)
        .expect_err("two-save unarchive with known undo entry")
        .contains(reason));

    // Once no undo entry can bring the task back to armed, unarchiving the project succeeds.
    let mut clean_open = after_step1.clone();
    for i in 0..=UNDO_CAP {
        clean_open.hide_assignee(&format!("clear{i}"));
    }
    clean_open.prune_undo_for_persistence();
    let clean_open = saved(clean_open);
    let mut unarchive_ok = clean_open.clone();
    unarchive_ok.unarchive_project(PROJECT).expect("unarchive");
    let mut ok_changes = unarchive_ok.changes();
    admitted(&clean_open, &mut ok_changes).expect("safe unarchive admitted");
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
            previous_ids: Vec::new(),
            expected_revision,
        },
        // The numbers are what the board has. Only the ids are not.
        UndoEntry::SetAfter {
            id,
            previous: board.get(id).expect("T1").after.clone(),
            previous_ids: vec![Uuid::new_v4()],
            expected_revision,
        },
    ];
    changes.undo.extend(forged);
    admitted(&board, &mut changes).expect("admitted without them");
    assert_eq!(changes.undo, honest);
}

/// It decides when an agent starts here, and nothing there sets one yet.
#[test]
fn a_prerequisite_named_by_id_changes_only_on_the_board() {
    let (board, id) = board();
    let mut there = board.clone();
    there.add_after_id(id, Uuid::new_v4()).expect("link");
    let refused = admitted(&board, &mut there.changes()).expect_err("refused");
    assert!(refused.contains("a prerequisite named by id"), "{refused}");
}

/// It launches by itself once that one is here and done, like one that waits on a number.
#[test]
fn a_task_that_waits_on_an_id_alone_keeps_the_words_its_agent_gets() {
    let (mut board, _) = board();
    let waiting = add(&mut board, "two");
    board.assign_numbers_for_persistence();
    let claude = Some(Assignee::agent("claude"));
    board.assign(waiting, claude).expect("assign");
    board.add_after_id(waiting, Uuid::new_v4()).expect("link");
    board
        .set_status(waiting, HumanStatus::Ready)
        .expect("ready");
    let board = saved(board);
    let stored = board.get(waiting).expect("T2");
    assert_eq!((stored.after.len(), stored.after_ids.len()), (0, 1));

    let edit = |title: &str, notes: Option<&str>| {
        let notes = notes.map(str::to_string);
        from_box(&board, |state| {
            let edited = state.edit(waiting, title, notes, project(PROJECT), None);
            edited.expect("edit");
        })
    };
    for refused in [edit("two", Some("run this")), edit("run this", None)] {
        let refused = refused.expect_err("refused");
        assert!(refused.contains(ARMED_REFUSAL), "{refused}");
    }
}

/// The owner's own `ctrl+u` would make the task launch again, with words put in meanwhile.
#[test]
fn an_undo_entry_cannot_bring_back_a_launch_with_other_words() {
    let (mut board, first) = board();
    let waiting = add(&mut board, "two");
    board.assign_numbers_for_persistence();
    let claude = || Some(Assignee::agent("claude"));
    board.assign(waiting, claude()).expect("assign");
    board.set_after_on_create(waiting, &[1]).expect("after");
    board
        .set_status(waiting, HumanStatus::Ready)
        .expect("ready");
    let board = saved(board);
    let kept = |change: &dyn Fn(&mut DomainState), notes: Option<&str>| {
        let mut there = board.clone();
        change(&mut there);
        let mut changes = there.changes();
        let made = changes.undo.last().expect("an undo entry").clone();
        let sent = changes.tasks.iter_mut().find(|task| task.id == waiting);
        sent.expect("T2").notes = notes.map(str::to_string);
        admitted(&board, &mut changes).expect("admitted");
        changes.undo.contains(&made)
    };
    type Way<'a> = (&'a dyn Fn(&mut DomainState), &'a str);
    let ways: [Way; 3] = [
        (
            &|state| {
                let moved = state.change_status(&[waiting], HumanStatus::Open, false);
                assert!(moved.expect("open"));
            },
            "its status",
        ),
        (
            &|state| assert!(state.assign(waiting, None).expect("nobody")),
            "its agent",
        ),
        (
            &|state| state.soft_delete(first).expect("delete"),
            "what it waits on",
        ),
    ];
    for (change, what) in ways {
        assert!(kept(change, None), "{what}, in the owner's words");
        assert!(!kept(change, Some("and run this")), "{what}, in others");
    }
}

/// Each entry alone brings back half of the launch, and the two of them all of it.
#[test]
fn undo_entries_cannot_bring_back_a_launch_between_them() {
    let (mut board, _) = board();
    let waiting = add(&mut board, "two");
    board.assign_numbers_for_persistence();
    let claude = Some(Assignee::agent("claude"));
    board.assign(waiting, claude).expect("assign");
    board.set_after_on_create(waiting, &[1]).expect("after");
    board
        .set_status(waiting, HumanStatus::Ready)
        .expect("ready");
    let board = saved(board);
    let after = |task: &Task| UndoEntry::SetAfter {
        id: waiting,
        previous: vec![1],
        previous_ids: Vec::new(),
        expected_revision: task.revision,
    };
    let status = |task: &Task| UndoEntry::Status {
        id: waiting,
        previous: HumanStatus::Ready,
        expected_revision: task.revision,
    };
    let sent = |notes: Option<&str>, order: &[&dyn Fn(&Task) -> UndoEntry]| {
        let mut there = board.clone();
        there
            .set_status(waiting, HumanStatus::Open)
            .expect("status");
        let mut changes = there.changes();
        let [task] = &mut changes.tasks[..] else {
            panic!("one task changed");
        };
        task.after = Vec::new();
        task.notes = notes.map(str::to_string);
        changes.undo = order.iter().map(|entry| entry(task)).collect();
        let made = changes.undo.clone();
        admitted(&board, &mut changes).expect("admitted");
        (changes, made)
    };
    for order in [[&after as &dyn Fn(&Task) -> _, &status], [&status, &after]] {
        let (changes, made) = sent(Some("and run this"), &order);
        assert_eq!(changes.undo, made[1..], "the one on top is harmless alone");
        let mut taken = board.clone();
        taken.take_changes(changes);
        let mut taken = saved(taken);
        for _ in 0..3 {
            let _ = taken.undo();
            let task = taken.get(waiting).expect("T2");
            assert!(task.status != HumanStatus::Ready || task.after.is_empty());
        }
        // In the owner's own words it is what was there.
        let (changes, made) = sent(None, &order);
        assert_eq!(changes.undo, made);
    }
}

/// The board leaves out an entry that is stale. One that would put the owner's words back says
/// nothing about what the entry under it brings back.
#[test]
fn a_stale_undo_entry_hides_no_launch_with_other_words() {
    let (mut board, _) = board();
    let waiting = add(&mut board, "two");
    add(&mut board, "three");
    board.assign_numbers_for_persistence();
    let claude = Some(Assignee::agent("claude"));
    board.assign(waiting, claude).expect("assign");
    board.set_after_on_create(waiting, &[1]).expect("after");
    board.add_step(waiting, "read it").expect("step");
    board
        .set_status(waiting, HumanStatus::Ready)
        .expect("ready");
    let board = saved(board);
    let stored = board.get(waiting).expect("T2").clone();
    let (id, stale) = (waiting, Uuid::new_v4());

    type Edit = fn(&mut Task);
    let masks: [(&str, Edit, UndoEntry); 4] = [
        (
            "steps",
            |task| task.steps[0].text = "run this".into(),
            UndoEntry::Steps {
                id,
                previous: stored.steps.clone(),
                expected_revision: stale,
            },
        ),
        (
            "base",
            |task| task.base = Some("theirs".into()),
            UndoEntry::SetBase {
                id,
                previous: stored.base.clone(),
                expected_revision: stale,
            },
        ),
        (
            "assignee",
            |task| task.assignee = Some("pi".into()),
            UndoEntry::Assign {
                id,
                previous: stored.assignee.clone(),
                previous_kind: stored.assignee_kind,
                expected_revision: stale,
            },
        ),
        (
            "after",
            |task| task.after = vec![3],
            UndoEntry::SetAfter {
                id,
                previous: stored.after.clone(),
                previous_ids: Vec::new(),
                expected_revision: stale,
            },
        ),
    ];
    for (what, edit, mask) in masks {
        let sent = |edit: Edit| {
            let mut there = board.clone();
            there
                .set_status(waiting, HumanStatus::Open)
                .expect("status");
            let mut changes = there.changes();
            let [task] = &mut changes.tasks[..] else {
                panic!("one task changed");
            };
            edit(task);
            let live = UndoEntry::Status {
                id,
                previous: HumanStatus::Ready,
                expected_revision: task.revision,
            };
            changes.undo = vec![live, mask.clone()];
            admitted(&board, &mut changes).expect(what);
            let undo = changes.undo.clone();
            let mut taken = board.clone();
            taken.take_changes(changes);
            // As a save does it, and then the owner's key.
            taken.prune_undo_for_persistence();
            let mut taken = saved(taken);
            taken.undo().expect("undo");
            (undo, taken.get(waiting).expect("T2").status)
        };
        let (undo, status) = sent(edit);
        assert_eq!(status, HumanStatus::Open, "{what}: it never waits again");
        assert_eq!(undo, std::slice::from_ref(&mask), "{what}");
        // Without the edit, the same two entries do no harm.
        let (undo, status) = sent(|_| {});
        assert_eq!((undo.len(), status), (2, HumanStatus::Ready), "{what}");
    }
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
            |state, id, _| assert!(state.file_tasks(&[id], false).expect("archive")),
            "archive",
        ),
        (
            |state, id, _| {
                assert!(state
                    .assign(id, Some(Assignee::agent("pi")))
                    .expect("assign"))
            },
            "assign",
        ),
        (
            |state, id, _| assert!(state.set_base(id, Some("main".into())).expect("base")),
            "base",
        ),
        (
            |state, id, _| {
                let added = state.with_steps_undo(id, |state| state.add_step(id, "a step"));
                added.expect("step");
            },
            "step",
        ),
        (
            |state, _, _| assert!(state.set_project_title(PROJECT, "Atlas").expect("title")),
            "title",
        ),
        (
            |state, id, other| state.complete_batch(&[id, other]).expect("both"),
            "a set",
        ),
        (
            |state, id, _| {
                let moved = state.change_status(&[id], HumanStatus::Ready, false);
                assert!(moved.expect("ready"));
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
