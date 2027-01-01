//! What becomes of a change that waited: made once, by the role that the device has by then, and
//! beside what others changed since. What both sides changed is a conflict, and changes nothing.

use super::*;
use crate::cli::home::offline::{conflict_of, CONFLICT};
use crate::cli::home::sync::Choice;
use crate::cli::serve::rpc::change::{
    EditReply, NewReply, OldReply, OneTask, SetChecks, Undo, MAX_BASE_ITEMS, MAX_CHANGES,
};
use crate::cli::serve::rpc::merge::{Conflicting, Field, TaskBase};
use crate::domain::{Assignee, CheckState, CheckoutMode, ReviewDraft};
use crate::spool::{read_all_waiting, QueuedChange};

const AWAY: fn() -> Failure = || Failure::Away(String::new());

impl World {
    pub(super) fn id(&self, at: usize) -> Uuid {
        self.at_home().tasks()[at].id
    }

    pub(super) fn task(&self, id: Uuid) -> Task {
        self.at_home().get(id).expect("task").clone()
    }

    pub(super) fn kept(&self) -> HomeBoard {
        self.keeper().kept(&AWAY()).expect("kept").board
    }

    /// Make `change` here while Home is away.
    pub(super) fn make(&self, id: Uuid, change: Change) {
        make(&self.keeper(), on(&self.kept(), id, change));
    }

    pub(super) fn send(&self) -> crate::cli::home::offline::Sent {
        let sent = self.keeper().send_waiting(&self.client(), WAIT);
        sent.expect("answered")
    }

    pub(super) fn first(&self) -> QueuedChange {
        let spool = self.keeper().spool().expect("kept");
        let first = spool.outbox.undelivered().next().cloned();
        first.expect("it waits")
    }

    /// The code the first change is stopped with, and what is in conflict on its tasks.
    fn stopped(&self) -> (String, Vec<Conflicting>) {
        let first = self.first();
        let conflict = conflict_of(&first).map_or_else(Vec::new, |conflict| conflict.tasks);
        (first.stopped.expect("stopped").code, conflict)
    }

    /// Send what waits, and see that the first is in conflict about `fields` and changed nothing.
    fn conflicts(&self, what: &str, fields: &[Field]) {
        let (before, waiting) = (self.document(), self.keeper().waiting());
        let sent = self.send();
        assert_eq!((sent.count, sent.stopped), (0, true), "{what}");
        assert_eq!(sent.stuck.expect("stuck").0, waiting, "{what}");
        assert_eq!(self.document(), before, "{what}: nothing is written");
        let (code, tasks) = self.stopped();
        assert_eq!(code, CONFLICT, "{what}");
        assert_eq!(tasks.len(), 1, "{what}");
        assert_eq!(tasks[0].fields, fields, "{what}");
        let gone = fields == [Field::Task];
        assert_eq!(tasks[0].home.is_none(), gone, "{what}");
    }

    pub(super) fn document(&self) -> Vec<u8> {
        std::fs::read(self.home.join("tsk.json")).expect("read")
    }

    /// Have the task `id` at Home have `count` steps, as if they had come over the years.
    pub(super) fn give_steps(&self, id: Uuid, count: usize) {
        let mut file: Value = serde_json::from_slice(&self.document()).expect("json");
        let step = |at: usize| {
            let id = Uuid::from_u128(at as u128 + 1);
            serde_json::json!({"id": id, "text": "s", "done": false})
        };
        let mut tasks = file["tasks"].as_array_mut().expect("tasks").iter_mut();
        let task = tasks.find(|task| task["id"] == id.to_string());
        task.expect("task")["steps"] = (0..count).map(step).collect();
        std::fs::write(self.home.join("tsk.json"), file.to_string()).expect("write");
    }

    pub(super) fn set_role(&self, role: &str) {
        let path = self.home.join("devices.json");
        let mut file: Value =
            serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("json");
        file["devices"][0]["role"] = role.into();
        std::fs::write(&path, file.to_string()).expect("write");
    }
}

pub(super) fn status(id: Uuid, status: HumanStatus) -> Change {
    Change::Status(SetStatus {
        task: TaskRef::Id(id),
        status,
        force: false,
        record: None,
        words: None,
        again: false,
        clean: false,
        merge: false,
    })
}

pub(super) fn edit(id: Uuid, edit: impl FnOnce(&mut EditTask)) -> Change {
    let mut made = nothing(id);
    edit(&mut made);
    Change::Edit(made)
}

pub(super) fn step(id: Uuid, text: &str, step: u128) -> Change {
    Change::Steps(ChangeSteps {
        task: TaskRef::Id(id),
        step: StepChange::Add {
            text: text.into(),
            at: None,
            id: Some(Uuid::from_u128(step)),
        },
    })
}

fn reply(id: Uuid, text: &str) -> Change {
    Change::Reply(NewReply {
        task: TaskRef::Id(id),
        id: Some(Uuid::from_u128(77)),
        text: text.into(),
        send: false,
    })
}

pub(super) fn text(text: &str) -> Option<String> {
    Some(text.to_string())
}

// 1. Once, and only on the board it was made for.

/// Home saved it and the answer was lost. The board counts it in that very save: sent again it is
/// known by its id, whatever anyone did to the task by then, and nothing is made twice.
#[test]
fn a_change_whose_answer_was_lost_is_known_by_its_id() {
    for role in [Role::Owner, Role::Editor] {
        let world = World::of(&["one"], role);
        world.keep_the_board();
        let id = world.id(0);
        let new = Uuid::from_u128(7);
        make(&world.keeper(), add(7, "from here"));
        world.make(id, title(id, "edited"));
        let operation = world.first().operation_id;

        world.way.cut(Cut::BeforeTheAnswer);
        let lost = world.keeper().send_waiting(&world.client(), WAIT);
        lost.expect_err("cut");
        landed(&world, |home| home.get(new).is_some());
        let saved: Value = serde_json::from_slice(&world.document()).expect("json");
        let machine = world.own.machine();
        let counted = &saved["environments"][machine.as_str()];
        assert_eq!(counted["applied_seq"], 1, "{counted}");
        assert_eq!(counted["last"]["id"], operation.to_string(), "{counted}");
        assert_eq!(saved["format_version"], crate::domain::STORE_FORMAT_VERSION);

        // Even deleted there by now, it is not made again, and has the number that it got.
        at(&world, |state| state.soft_delete(new).map(|()| true));
        let sent = world.send();
        assert_eq!((sent.count, sent.stuck), (2, None), "{role:?}");
        assert_eq!(world.keeper().waiting(), 0);
        let home = world.at_home();
        assert!(home.get(new).is_none_or(|task| task.soft_deleted));
        assert_eq!(home.get(id).expect("task").title, "edited");
        let spool = world.keeper().spool().expect("kept");
        let named = spool.aliases.values().find(|alias| alias.id == new);
        assert_eq!(named.expect("a name").number, Some(2));
    }
}

/// Every try but the last loses its answer, before or after the save. What waits behind goes on
/// from there each time, and each is made once, in its order.
#[test]
fn many_lost_answers_make_nothing_twice() {
    let world = World::new(&["one"]);
    world.keep_the_board();
    let id = world.id(0);
    let words = ["dig", "plant", "water"];
    for (at, text) in words.into_iter().enumerate() {
        world.make(id, step(id, text, 90 + at as u128));
    }
    let cuts = [
        Cut::BeforeTheAnswer,
        Cut::BeforeTheSave,
        Cut::BeforeTheAnswer,
        Cut::BeforeTheAnswer,
    ];
    for cut in cuts {
        world.way.cut(cut);
        let lost = world.keeper().send_waiting(&world.client(), WAIT);
        lost.expect_err("cut");
    }
    let sent = world.send();
    assert_eq!(sent.stuck, None);
    assert_eq!(world.keeper().waiting(), 0);
    let task = world.task(id);
    let steps: Vec<_> = task.steps.iter().map(|step| &*step.text).collect();
    assert_eq!(steps, words);
    // Created, and one event for each step.
    assert_eq!(task.history.len(), 4);
}

/// Two devices of the owner's, which Home signs the same, make the very same change. Each is known
/// for its own: one that never came through is not taken for the other one's.
#[test]
fn two_devices_of_the_owner_are_never_mixed_up() {
    let world = World::new(&["one"]);
    world.keep_the_board();
    let id = world.id(0);
    let beside = temp_dir("phone");
    let own = world.way.join(&world.home, "phone", Role::Owner, &beside);
    let other = Keeper::new(&beside, &own);
    let client = || {
        world
            .way
            .client(&own, Deaf)
            .unwrap_or_else(|_| panic!("in"))
    };
    other.board(&client(), WAIT).expect("a board");
    let board = other.kept(&AWAY()).expect("kept").board;
    make(&other, on(&board, id, title(id, "edited")));
    make(
        &other,
        on(
            &other.kept(&AWAY()).expect("kept").board,
            id,
            title(id, "phone"),
        ),
    );
    world.make(id, title(id, "edited"));

    world.way.cut(Cut::BeforeTheSave);
    let lost = other.send_waiting(&client(), WAIT);
    lost.expect_err("cut");
    assert_eq!(world.send().count, 1);
    retitle(&world, id, "someone after that");
    // It says "edited" as well, and that is in the past: what is there now is of someone else.
    let sent = other.send_waiting(&client(), WAIT).expect("answered");
    assert_eq!((sent.count, sent.stopped), (0, true));
    assert_eq!(world.task(id).title, "someone after that");
    let _ = std::fs::remove_dir_all(beside);
}

/// The board was restored. Nothing of the one before is made on it, on whatever way it comes, and
/// all of it can still be looked at, also once this machine is paired again.
#[test]
fn a_restored_board_takes_nothing_and_loses_nothing() {
    let world = World::new(&["one"]);
    world.keep_the_board();
    let id = world.id(0);
    world.make(id, title(id, "edited"));
    make(&world.keeper(), add(7, "from here"));
    let entries = || {
        let (spool, aside) = read_all_waiting(&world.device)
            .expect("read")
            .expect("joined");
        let own = spool.outbox.undelivered().cloned().collect::<Vec<_>>();
        (own, aside)
    };
    let before = entries().0;
    let client = world.client();

    let store = TaskStore::new(&world.home);
    let mut state = store.load().expect("load");
    state.set_board_generation(Uuid::from_u128(1));
    store.save(&state).expect("save");
    // Over a link from before, and over a new one.
    let sent = world.keeper().send_waiting(&client, WAIT);
    if let Ok(sent) = sent {
        assert_eq!((sent.count, sent.stopped), (0, false));
    }
    assert_eq!(refusal(opened_by_way(&world)), "board-restored");
    assert_eq!(refusal(opened_away(&world)), "board-restored");
    assert_eq!(world.task(id).title, "one");
    assert_eq!(world.at_home().tasks().len(), 1);
    assert_eq!(
        entries(),
        (before.clone(), Vec::new()),
        "all of it is there"
    );

    let beside = temp_dir("again");
    // The server that runs has the board as it was: a new one serves the restored one.
    let way = TestHome::open(&world.home);
    let own = way.join(&world.home, "laptop-2", Role::Owner, &beside);
    crate::devices::write_home(&world.device, &own).expect("write");
    let again = Keeper::new(&world.device, &own);
    let client = way.client(&own, Deaf).unwrap_or_else(|_| panic!("in"));
    again.board(&client, WAIT).expect("a board");
    make(&again, add(8, "made since"));
    assert_eq!(again.send_waiting(&client, WAIT).expect("sent").count, 1);
    let (own, aside) = entries();
    assert_eq!(own, []);
    let (_, set_aside) = aside[0].changes.clone().expect("readable");
    assert_eq!((aside.len(), set_aside), (1, before));
    let home = world.at_home();
    let titles: Vec<_> = home.tasks().iter().map(|task| &*task.title).collect();
    assert_eq!(titles, ["one", "made since"]);
    let _ = std::fs::remove_dir_all(beside);
}

/// Home looks at what the change itself says too, not only at the link it comes over.
#[test]
fn a_change_of_another_board_or_device_is_refused() {
    let world = World::new(&["one"]);
    let replay = |change: fn(&mut Replay)| {
        let mut replay = Replay {
            operation_id: Uuid::from_u128(1),
            seq: 1,
            home_id: world.own.home_id.clone(),
            board_generation: world.own.board_generation,
            device_id: world.own.device_id,
            base: Vec::new(),
            changes: add(7, "from here"),
        };
        change(&mut replay);
        match world.client().replay(&replay, WAIT) {
            Err(Failure::Refused { code, .. }) => code,
            other => panic!("not refused: {other:?}"),
        }
    };
    let restored = replay(|it| it.board_generation = Uuid::from_u128(9));
    assert_eq!(restored, "board-generation-mismatch");
    let elsewhere = replay(|it| it.home_id = crate::domain::EnvId::parse("box-1").expect("id"));
    assert_eq!(elsewhere, "board-generation-mismatch");
    assert_eq!(
        replay(|it| it.device_id = Uuid::from_u128(9)),
        "other-device"
    );
    assert_eq!(world.at_home().tasks().len(), 1);
}

/// The outbox was lost and began at 1 again, while Home counted further. A new change with an old
/// number is no old change.
#[test]
fn a_lost_outbox_loses_no_later_change() {
    let world = World::new(&[]);
    world.keep_the_board();
    for (id, title) in [(7, "first"), (8, "second")] {
        make(&world.keeper(), add(id, title));
    }
    assert_eq!(world.send().count, 2);
    for file in ["outbox.jsonl", "mirror.json"] {
        std::fs::remove_file(world.device.join(file)).expect("there");
    }
    world.keep_the_board();
    make(&world.keeper(), add(9, "third"));
    assert_eq!(world.first().seq, 1);
    assert_eq!(world.send().count, 1);
    make(&world.keeper(), add(10, "fourth"));
    assert_eq!(world.send().count, 1);
    assert_eq!(world.at_home().tasks().len(), 4);
}

// 2. By the role the device has now.

/// What it made as an editor is not made once it is a worker or reads only, and is told and kept.
#[test]
fn a_change_goes_by_the_role_of_today() {
    for role in ["read-only", "worker"] {
        let world = World::of(&["one"], Role::Editor);
        world.keep_the_board();
        let id = world.id(0);
        world.make(id, title(id, "edited"));
        make(&world.keeper(), add(7, "from here"));
        world.set_role(role);
        let before = world.document();
        for _ in 0..2 {
            let sent = world.send();
            assert_eq!((sent.count, sent.stopped), (0, true), "{role}");
        }
        assert_eq!(
            world.stopped(),
            ("role-refused".into(), Vec::new()),
            "{role}"
        );
        assert_eq!(world.keeper().waiting(), 2, "{role}: none is dropped");
        assert_eq!(world.document(), before, "{role}");
        world.set_role("editor");
        assert_eq!(world.send().count, 2, "{role}: let back, it is made");
        assert_eq!(world.task(id).title, "edited");
    }
}

/// Saved as an editor, and its answer lost. A worker by now is told that it is there, and not that
/// it may not: that would say that nothing came of it.
#[test]
fn what_was_made_in_time_is_not_refused_later() {
    let world = World::of(&["one"], Role::Editor);
    world.keep_the_board();
    let id = world.id(0);
    world.make(id, title(id, "edited"));
    world.way.cut(Cut::BeforeTheAnswer);
    let lost = world.keeper().send_waiting(&world.client(), WAIT);
    lost.expect_err("cut");
    landed(&world, |home| home.get(id).expect("task").title == "edited");
    world.set_role("worker");
    let sent = world.send();
    assert_eq!((sent.count, sent.stuck), (1, None));
}

/// Merging takes nothing past the judge: what an editor may not set up, it may not set up by two
/// halves either.
#[test]
fn a_merge_is_judged_like_any_change() {
    let world = World::of(&["first", "second"], Role::Editor);
    std::fs::write(
        world.home.join("config.toml"),
        "[agent.claude]\ncommand = [\"claude\"]\n",
    )
    .expect("config");
    let ids = [world.id(0), world.id(1)];
    at(&world, |state| state.set_after(ids[1], &[1]));
    world.keep_the_board();
    world.make(ids[1], edit(ids[1], |it| it.thread = Some(text("docs"))));
    world.make(ids[1], status(ids[1], HumanStatus::Ready));
    // Neither side changed what the other did, and together its agent would start by itself.
    at(&world, |state| {
        state.assign(ids[1], Some(Assignee::agent("claude")))
    });
    let sent = world.send();
    assert_eq!((sent.count, sent.stopped), (1, true));
    let (code, tasks) = world.stopped();
    assert_eq!(code, CONFLICT);
    assert_eq!(tasks[0].fields, [Field::Status, Field::Assignee]);
    // A person may put the two together, and then it is the judge who says no.
    let seq = world.first().seq;
    let kept = world.keeper().resolve(seq, Choice::KeepMine, None);
    assert_eq!(kept, Ok(None));
    let before = world.document();
    assert!(world.send().stopped);
    assert_eq!(world.stopped(), ("armed-task".into(), Vec::new()));
    assert_eq!(world.document(), before);
    let task = world.task(ids[1]);
    assert_eq!(
        (task.status, task.thread.as_deref()),
        (HumanStatus::Open, Some("docs"))
    );
}

/// A revoked device is let in no more, so nothing of it is even asked for. All of it stays.
#[test]
fn a_revoked_device_changes_nothing_and_keeps_its_changes() {
    let world = World::of(&["one"], Role::Editor);
    world.keep_the_board();
    let id = world.id(0);
    world.make(id, title(id, "edited"));
    let client = world.client();
    crate::cli::serve::revoke(&world.home, "laptop").expect("revoked");
    let sent = world.keeper().send_waiting(&client, WAIT);
    assert!(sent.is_err() || sent.is_ok_and(|sent| sent.count == 0));
    assert_eq!(refusal(opened_by_way(&world)), "revoked");
    assert_eq!(world.task(id).title, "one");
    assert_eq!(world.keeper().waiting(), 1);
}

// 3. Beside what others changed.

/// Each side changed another part of the task. Both are there, and nobody has to settle anything.
#[test]
fn changes_of_different_fields_come_together() {
    type Mine = fn(Uuid) -> Change;
    type Theirs = fn(&mut DomainState, Uuid) -> Result<bool, DomainError>;
    let due = |state: &mut DomainState, id| {
        let edit = TaskEdit {
            due: Some(text("2027-01-31")),
            ..TaskEdit::default()
        };
        state.edit_task(id, &edit).map(|_| true)
    };
    let retitled = |state: &mut DomainState, id| {
        let edit = TaskEdit {
            title: text("theirs"),
            ..TaskEdit::default()
        };
        state.edit_task(id, &edit).map(|_| true)
    };
    let cases: [(&str, Mine, Theirs); 7] = [
        ("title and due", |id| title(id, "mine"), due),
        (
            "notes and title",
            |id| edit(id, |it| it.notes = Some(text("mine"))),
            retitled,
        ),
        (
            "thread and title",
            |id| edit(id, |it| it.thread = Some(text("mine"))),
            retitled,
        ),
        (
            "checkout and title",
            |id| edit(id, |it| it.checkout = Some(Some(CheckoutMode::Branch))),
            retitled,
        ),
        (
            "status and title",
            |id| status(id, HumanStatus::Ready),
            retitled,
        ),
        ("steps and due", |id| step(id, "mine", 9), due),
        (
            "after and title",
            |id| edit(id, |it| it.after = Some(vec![2])),
            retitled,
        ),
    ];
    for (what, mine, theirs) in cases {
        let world = World::new(&["one", "two"]);
        world.keep_the_board();
        let id = world.id(0);
        world.make(id, mine(id));
        let here = world.kept().state.get(id).expect("task").clone();
        at(&world, |state| theirs(state, id));
        let there = world.task(id);
        // What it shows until then has both already.
        world.keep_the_board();
        let shown = world.kept().state.get(id).expect("task").clone();
        let sent = world.send();
        assert_eq!((sent.count, sent.stuck), (1, None), "{what}");
        let now = world.task(id);
        let told = |task: &Task| {
            let parts = (task.title.clone(), task.notes.clone(), task.thread.clone());
            (
                parts,
                task.due.clone(),
                task.status,
                task.steps.clone(),
                task.after.clone(),
                task.checkout,
            )
        };
        assert_eq!(told(&now), told(&shown), "{what}");
        assert_ne!(told(&now), told(&here), "{what}: theirs is there");
        assert_ne!(told(&now), told(&there), "{what}: mine is there");
    }
}

/// Both sides changed the same part. Neither is written over by the other, on whichever clock.
#[test]
fn changes_of_the_same_field_are_a_conflict() {
    type Mine = fn(Uuid) -> Change;
    type Theirs = fn(&mut DomainState, Uuid) -> Result<bool, DomainError>;
    let cases: [(&str, Mine, Theirs, &[Field]); 11] = [
        (
            "title",
            |id| title(id, "mine"),
            |state, id| {
                state
                    .edit_task(
                        id,
                        &TaskEdit {
                            title: text("theirs"),
                            ..TaskEdit::default()
                        },
                    )
                    .map(|_| true)
            },
            &[Field::Title],
        ),
        (
            "notes",
            |id| edit(id, |it| it.notes = Some(text("mine"))),
            |state, id| {
                state
                    .edit_task(
                        id,
                        &TaskEdit {
                            notes: Some(text("theirs")),
                            ..TaskEdit::default()
                        },
                    )
                    .map(|_| true)
            },
            &[Field::Notes],
        ),
        (
            "status",
            |id| status(id, HumanStatus::Started),
            |state, id| state.set_status(id, HumanStatus::Done).map(|_| true),
            &[Field::Status],
        ),
        (
            "status and a block",
            |id| status(id, HumanStatus::Started),
            |state, id| state.block(id, BlockDraft::default(), OWNER).map(|_| true),
            &[Field::Status, Field::Block],
        ),
        (
            "steps",
            |id| step(id, "mine", 9),
            |state, id| state.add_step(id, "theirs").map(|_| true),
            &[Field::Steps],
        ),
        (
            "after",
            |id| edit(id, |it| it.after = Some(vec![2])),
            |state, id| state.set_after(id, &[3]),
            &[Field::After],
        ),
        (
            "archived beside status",
            |id| status(id, HumanStatus::Ready),
            |state, id| {
                state.set_status(id, HumanStatus::Started)?;
                state.file_tasks(&[id], false).map(|_| true)
            },
            &[Field::Status],
        ),
        // Together they would launch what neither side chose.
        (
            "base and assignee",
            |id| edit(id, |it| it.base = Some(text("main"))),
            |state, id| state.assign(id, Some(Assignee::person("sam"))),
            &[Field::Assignee, Field::Base],
        ),
        (
            "checkout",
            |id| edit(id, |it| it.checkout = Some(Some(CheckoutMode::Branch))),
            |state, id| state.set_checkout_batch(&[id], Some(CheckoutMode::Worktree)),
            &[Field::Checkout],
        ),
        (
            "checkout and base",
            |id| edit(id, |it| it.checkout = Some(Some(CheckoutMode::Branch))),
            |state, id| state.set_base(id, text("main")),
            &[Field::Base, Field::Checkout],
        ),
        (
            "deleted",
            |id| title(id, "mine"),
            |state, id| state.soft_delete(id).map(|()| true),
            &[Field::Task],
        ),
    ];
    for (what, mine, theirs, fields) in cases {
        let world = World::new(&["one", "two", "three"]);
        world.keep_the_board();
        let id = world.id(0);
        world.make(id, mine(id));
        make(&world.keeper(), add(7, "behind it"));
        at(&world, |state| theirs(state, id));
        for _ in 0..2 {
            world.conflicts(what, fields);
        }
        // What was made here is all there still.
        let first = world.first();
        assert_eq!(
            first.change["changes"],
            serde_json::json!([mine(id)]),
            "{what}"
        );
    }
}

/// An agent would start by itself and work by all of these. What two sides made of them is not put
/// together, also when each changed another one.
#[test]
fn a_task_whose_agent_starts_by_itself_is_one_thing() {
    let world = World::new(&["first", "second"]);
    let ids = [world.id(0), world.id(1)];
    at(&world, |state| {
        state.assign(ids[1], Some(Assignee::agent("claude")))?;
        state.set_after(ids[1], &[1])?;
        state.set_status(ids[1], HumanStatus::Ready).map(|_| true)
    });
    world.keep_the_board();
    world.make(ids[1], edit(ids[1], |it| it.notes = Some(text("mine"))));
    retitle(&world, ids[1], "theirs");
    world.conflicts("armed", &[Field::Title, Field::Notes]);
}

/// Whom a task may run after is looked at again: what was right here may be a circle by now, or
/// end at a task that is done or deleted.
#[test]
fn whom_a_task_runs_after_is_checked_again() {
    type Theirs = fn(&mut DomainState, [Uuid; 2]) -> Result<bool, DomainError>;
    let cases: [(&str, Theirs); 3] = [
        ("circle", |state, [_, two]| state.set_after(two, &[1])),
        ("done", |state, [_, two]| {
            state.set_status(two, HumanStatus::Done).map(|_| true)
        }),
        ("deleted", |state, [_, two]| {
            state.soft_delete(two).map(|()| true)
        }),
    ];
    for (what, theirs) in cases {
        let world = World::new(&["one", "two"]);
        world.keep_the_board();
        let ids = [world.id(0), world.id(1)];
        world.make(ids[0], edit(ids[0], |it| it.after = Some(vec![2])));
        at(&world, |state| theirs(state, ids));
        world.conflicts(what, &[Field::After]);
    }
}

/// Ticks and replies are about the round that was open here. In another one they are about nothing.
#[test]
fn what_was_said_of_a_review_stays_with_its_round() {
    let checks = |id| {
        Change::Checks(SetChecks {
            task: TaskRef::Id(id),
            set: vec![(1, CheckState::Passed)],
        })
    };
    type Mine = fn(Uuid) -> Change;
    type Theirs = fn(&mut DomainState, Uuid) -> Result<bool, DomainError>;
    let another = |state: &mut DomainState, id: Uuid| {
        state.set_status(id, HumanStatus::Started)?;
        let draft = ReviewDraft::from_input(None, &["other".into()], None, BlockOn::You);
        state.review(id, draft.expect("draft"), OWNER).map(|_| true)
    };
    let answered =
        |state: &mut DomainState, id: Uuid| state.reply(id, "theirs", OWNER).map(|_| true);
    let ticked = |state: &mut DomainState, id: Uuid| state.set_check(id, 0, CheckState::Failed);
    let cases: [(&str, Mine, Theirs); 4] = [
        ("ticks, another round", checks, another),
        ("a reply, another round", |id| reply(id, "mine"), another),
        ("ticks, ticked there", checks, ticked),
        (
            "back to work, answered there",
            |id| status(id, HumanStatus::Started),
            answered,
        ),
    ];
    for (what, mine, theirs) in cases {
        let world = World::new(&["one"]);
        let id = world.id(0);
        at(&world, |state| {
            let draft = ReviewDraft::from_input(None, &["it works".into()], None, BlockOn::You);
            state.review(id, draft.expect("draft"), OWNER).map(|_| true)
        });
        world.keep_the_board();
        world.make(id, mine(id));
        at(&world, |state| theirs(state, id));
        world.conflicts(what, &[Field::Block]);
    }

    // Two replies on one round stand beside each other.
    let world = World::new(&["one"]);
    let id = world.id(0);
    at(&world, |state| {
        state.block(id, BlockDraft::default(), OWNER).map(|_| true)
    });
    world.keep_the_board();
    world.make(id, reply(id, "mine"));
    at(&world, |state| answered(state, id));
    assert_eq!(world.send().count, 1);
    let block = world.task(id).block.expect("open");
    let said: Vec<_> = block.replies.iter().map(|reply| &*reply.text).collect();
    assert_eq!(said, ["theirs", "mine"]);
}

/// A worker is told of a task that is gone and of one that is no longer its own in the same words.
#[test]
fn a_conflict_tells_nothing_of_a_hidden_task() {
    let world = World::of(&["one", "two"], Role::Worker);
    let machine = world.own.machine();
    let ids = [world.id(0), world.id(1)];
    at(&world, |state| {
        state.register_environment(&machine, "laptop")?;
        state.set_task_env(ids[0], Some(machine.clone()))?;
        state.set_task_env(ids[1], Some(machine.clone()))
    });
    world.keep_the_board();
    for id in ids {
        world.make(id, status(id, HumanStatus::Review));
    }
    at(&world, |state| {
        state.set_task_env(ids[0], None)?;
        state.edit_task(
            ids[0],
            &TaskEdit {
                title: text("SECRET"),
                ..TaskEdit::default()
            },
        )?;
        state.soft_delete(ids[1]).map(|()| true)
    });
    let mut told = Vec::new();
    for id in ids {
        world.conflicts("hidden", &[Field::Task]);
        let stopped = world.first().stopped.expect("stopped");
        assert!(!format!("{stopped:?}").contains("SECRET"), "{stopped:?}");
        told.push(stopped.message);
        assert_eq!(world.stopped().1[0].id, id);
        let link = crate::spool::Link::of(&world.own);
        let dropped = crate::spool::change_waiting(&world.device, &link, |waiting| {
            waiting.remove(0);
            Ok::<_, Failure>(())
        });
        dropped.map(drop).expect("write");
    }
    assert_eq!(told[0], told[1]);
}

/// Give the task `id` at Home an open block, or a review.
fn open_record(world: &World, id: Uuid, is_review: bool) {
    at(world, |state| match is_review {
        true => {
            let draft = ReviewDraft::from_input(None, &["it works".into()], None, BlockOn::You);
            state.review(id, draft.expect("draft"), OWNER).map(|_| true)
        }
        false => state.block(id, BlockDraft::default(), OWNER).map(|_| true),
    });
}

/// A reply that was written here and then changed or taken back here, while someone at Home wrote
/// one before it came. Theirs has its place there by then, and is never touched.
#[test]
fn a_reply_from_here_is_still_the_one_that_is_changed() {
    let theirs = |world: &World, id| {
        at(world, |state| {
            state.reply(id, "theirs", OWNER).map(|_| true)
        })
    };
    let better = |id| {
        Change::EditReply(EditReply {
            task: TaskRef::Id(id),
            reply: 0,
            text: "mine, better".into(),
        })
    };
    let gone = |id| {
        Change::DeleteReply(OldReply {
            task: TaskRef::Id(id),
            reply: 0,
        })
    };
    for is_review in [false, true] {
        for deletes in [false, true] {
            for is_lost in [false, true] {
                let what = format!("review {is_review}, delete {deletes}, lost {is_lost}");
                let world = World::new(&["one"]);
                let id = world.id(0);
                open_record(&world, id, is_review);
                world.keep_the_board();
                world.make(id, reply(id, "mine"));
                world.make(id, if deletes { gone(id) } else { better(id) });
                theirs(&world, id);
                if is_lost {
                    // Known by its name then, without the task as it became.
                    world.way.cut(Cut::BeforeTheAnswer);
                    let lost = world.keeper().send_waiting(&world.client(), WAIT);
                    lost.expect_err("cut");
                    landed(&world, |home| {
                        let block = home.get(id).expect("task").block.as_ref();
                        block.is_some_and(|block| block.replies.len() == 2)
                    });
                    assert!(world.send().stopped, "{what}");
                    let seq = world.first().seq;
                    let kept = world.keeper().resolve(seq, Choice::KeepMine, None);
                    assert_eq!(kept, Ok(None), "{what}");
                }
                let sent = world.send();
                assert_eq!(sent.stuck, None, "{what}");
                assert_eq!(world.keeper().waiting(), 0, "{what}");
                let replies = world.task(id).block.expect("open").replies;
                let said: Vec<_> = replies.iter().map(|it| (&*it.text, it.deleted)).collect();
                assert_eq!(said[0], ("theirs", false), "{what}");
                assert!(!replies[0].edited, "{what}");
                assert_eq!(said.len(), 2, "{what}");
                match deletes {
                    true => assert!(said[1].1, "{what}"),
                    false => assert_eq!(said[1], ("mine, better", false), "{what}"),
                }
            }
        }
    }
}

/// One change that is about the replies of two tasks finds them on both.
#[test]
fn replies_on_two_tasks_are_found_on_both() {
    let world = World::new(&["one", "two"]);
    let ids = [world.id(0), world.id(1)];
    for id in ids {
        open_record(&world, id, false);
    }
    world.keep_the_board();
    let better = |id| {
        Change::EditReply(EditReply {
            task: TaskRef::Id(id),
            reply: 0,
            text: "mine, better".into(),
        })
    };
    let written = |at: usize| {
        let Change::Reply(new) = reply(ids[at], "mine") else {
            unreachable!()
        };
        let id = Some(Uuid::from_u128(700 + at as u128));
        Change::Reply(NewReply { id, ..new })
    };
    make(&world.keeper(), many([written(0), written(1)]));
    make(&world.keeper(), many(ids.map(better)));
    for id in ids {
        at(&world, |state| {
            state.reply(id, "theirs", OWNER).map(|_| true)
        });
    }
    let sent = world.send();
    assert_eq!((sent.count, sent.stuck), (2, None));
    for id in ids {
        let replies = world.task(id).block.expect("open").replies;
        let said: Vec<_> = replies.iter().map(|it| &*it.text).collect();
        assert_eq!(said, ["theirs", "mine, better"]);
    }
}

// 4. What Home takes no part of.

impl World {
    /// What Home says to `changes`, made on `base`, sent the way a device sends what waited.
    fn replays(&self, base: Vec<TaskBase>, changes: Changes) -> Result<Replayed, String> {
        let replay = Replay {
            operation_id: Uuid::new_v4(),
            seq: 1,
            home_id: self.own.home_id.clone(),
            board_generation: self.own.board_generation,
            device_id: self.own.device_id,
            base,
            changes,
        };
        self.client()
            .replay(&replay, WAIT)
            .map_err(|failure| match failure {
                Failure::Refused { code, .. } => code,
                other => panic!("{other:?}"),
            })
    }

    /// The task `id` as a device has it.
    fn base(&self, id: Uuid) -> TaskBase {
        let client = self.client();
        let task = client.call("task", serde_json::json!({ "task": id }), WAIT);
        let task = serde_json::from_value(task.expect("a task"));
        TaskBase::of(&task.expect("a view"))
    }
}

/// A Home with an older tsk refuses a field that it does not know, and with it every change that waited.
#[test]
fn a_base_names_a_checkout_only_when_the_task_has_one() {
    let world = World::new(&["one"]);
    let id = world.id(0);
    let sent = || serde_json::to_value(world.base(id)).expect("json");
    assert_eq!(sent().get("checkout"), None);
    at(&world, |state| {
        state.set_checkout_batch(&[id], Some(CheckoutMode::Branch))
    });
    assert_eq!(sent()["checkout"], "branch");
}

fn many(changes: impl IntoIterator<Item = Change>) -> Changes {
    Changes {
        agent: None,
        expect: Default::default(),
        changes: changes.into_iter().collect(),
    }
}

/// However it is made, one request keeps nobody waiting for long, and an answer is never longer than
/// what is on the board.
#[test]
fn what_is_too_long_or_named_twice_is_refused_as_a_whole() {
    let world = World::new(&["one"]);
    let id = world.id(0);
    let base = world.base(id);
    let mine = || many([title(id, "mine")]);
    let with = |change: fn(&mut TaskBase, usize), count: usize| {
        let mut base = base.clone();
        change(&mut base, count);
        vec![base]
    };
    let numbered = |count: usize| -> Vec<TaskBase> {
        let ids = (0..count).map(|at| Uuid::from_u128(1000 + at as u128));
        let first = std::iter::once(base.id).chain(ids).take(count);
        first.map(|id| TaskBase { id, ..base.clone() }).collect()
    };
    let new = |id: u128| add(id, "again").changes.remove(0);
    let before = world.document();
    let lists: [fn(&mut TaskBase, usize); 3] = [
        |base, count| base.after = (0..count as u64).collect(),
        |base, count| base.after_ids = (0..count as u128).map(Uuid::from_u128).collect(),
        |base, count| {
            let step = |at: usize| crate::domain::Step {
                id: Uuid::from_u128(at as u128),
                text: String::new(),
                done: false,
            };
            base.steps = (0..count).map(step).collect();
        },
    ];
    let mut refused = vec![
        ("a new task twice", vec![], many([new(7), new(7)])),
        ("one of the board twice", vec![], {
            let again = || add(id.as_u128(), "again").changes.remove(0);
            many((0..MAX_CHANGES).map(|_| again()))
        }),
        ("a base twice", vec![base.clone(), base.clone()], mine()),
        ("too many bases", numbered(MAX_CHANGES + 1), mine()),
        (
            "too many changes",
            vec![base.clone()],
            many((0..=MAX_CHANGES).map(|_| title(id, "mine"))),
        ),
        (
            "a delete",
            vec![base.clone()],
            many([Change::Delete(OneTask {
                task: TaskRef::Id(id),
            })]),
        ),
        (
            "an undo",
            vec![],
            many([Change::Undo(Undo { entry: "x".into() })]),
        ),
    ];
    for list in lists {
        refused.push(("a long list", with(list, MAX_BASE_ITEMS + 1), mine()));
    }
    // The lists of many tasks are one bound.
    let mut together = numbered(2);
    for base in &mut together {
        base.after = (0..=MAX_BASE_ITEMS as u64 / 2).collect();
    }
    refused.push(("long together", together, mine()));
    for (what, base, changes) in refused {
        let said = world.replays(base, changes);
        assert_eq!(said, Err("invalid-params".into()), "{what}");
        assert_eq!(world.document(), before, "{what}");
    }

    // As much as is allowed is taken.
    let long = with(lists[0], MAX_BASE_ITEMS);
    let taken = world.replays(long, mine());
    assert!(matches!(taken, Ok(Replayed::Applied(_))), "{taken:?}");
    assert_eq!(world.task(id).title, "mine");
}

/// The same is said here, to whoever makes it: once it waits, it would wait for good.
#[test]
fn a_change_too_long_to_be_sent_is_not_kept() {
    let world = World::new(&["one", "two"]);
    let ids = [world.id(0), world.id(1)];
    // What it was and what it says are each short enough, and are not together.
    let half = || "x".repeat(crate::transport::MAX_FRAME / 10 * 3);
    at(&world, |state| {
        let edit = TaskEdit {
            notes: Some(Some(half())),
            ..TaskEdit::default()
        };
        state.edit_task(ids[0], &edit).map(|_| true)
    });
    world.give_steps(ids[1], MAX_BASE_ITEMS + 1);
    world.keep_the_board();

    let notes = half().replace('x', "y");
    for change in [
        edit(ids[0], |it| it.notes = Some(Some(notes))),
        title(ids[1], "mine"),
    ] {
        let board = world.kept();
        let id = match &change {
            Change::Edit(edit) if edit.title.is_some() => ids[1],
            _ => ids[0],
        };
        let kept = world
            .keeper()
            .queue(|_| Ok::<_, Failure>(((), Some((on(&board, id, change), Default::default())))));
        let refused = kept.map(drop).expect_err("too long");
        assert!(
            matches!(&refused, Failure::Refused { code, .. } if code == "change-too-long"),
            "{refused:?}"
        );
        assert_eq!(world.keeper().waiting(), 0);
    }
}

/// A new task whose id Home knows, although Home never counted the change. Deleted there it stays
/// so, and where it says something else nothing is written over.
#[test]
fn a_new_task_that_home_knows_is_never_made_again() {
    for purged in [false, true] {
        let world = World::new(&["one"]);
        // The board notes the machine of a device that comes for the first time.
        world.keep_the_board();
        let id = world.id(0);
        at(&world, |state| state.soft_delete(id).map(|()| true));
        if purged {
            for _ in 0..crate::domain::UNDO_CAP + 1 {
                at(&world, |state| {
                    let origin = ProvenanceOrigin::Manual;
                    let one = state.create("x", None, TaskScope::Global, origin, None)?;
                    state.soft_delete(one).map(|()| true)
                });
            }
            assert!(world.at_home().get(id).is_none(), "it is in the trash");
        }
        let before = world.document();
        let said = world.replays(vec![], add(id.as_u128(), "one"));
        let Ok(Replayed::Conflict(conflict)) = said else {
            panic!("{said:?}");
        };
        assert_eq!(conflict.tasks.len(), 1);
        assert_eq!(conflict.tasks[0].fields, [Field::Task]);
        assert_eq!(conflict.tasks[0].home, None);
        assert_eq!(world.document(), before, "purged {purged}");
    }

    let world = World::new(&["one"]);
    world.keep_the_board();
    let id = world.id(0);
    let before = world.document();
    let mut other = add(id.as_u128(), "another");
    if let Change::Add(new) = &mut other.changes[0] {
        new.notes = text("mine");
    }
    let said = world.replays(vec![], other);
    let Ok(Replayed::Conflict(conflict)) = said else {
        panic!("{said:?}");
    };
    assert_eq!(conflict.tasks[0].fields, [Field::Title, Field::Notes]);
    let home = conflict.tasks[0].home.as_ref().expect("it is there");
    assert_eq!(home.title, "one");
    assert_eq!(world.document(), before);
    // The very same is there already, and is counted.
    let said = world.replays(vec![], add(id.as_u128(), "one"));
    assert!(matches!(said, Ok(Replayed::Applied(_))), "{said:?}");
    assert_eq!(world.at_home().tasks().len(), 1);
}
