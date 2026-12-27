//! What becomes of a change that waited: made once, by the role that the device has by then, and
//! beside what others changed since. What both sides changed is a conflict, and changes nothing.

use super::*;
use crate::cli::home::offline::{conflict_of, CONFLICT};
use crate::cli::serve::rpc::change::{NewReply, SetChecks};
use crate::cli::serve::rpc::merge::{Conflicting, Field};
use crate::domain::{Assignee, CheckState, ReviewDraft};
use crate::spool::{read_all_waiting, QueuedChange};

const AWAY: fn() -> Failure = || Failure::Away(String::new());

impl World {
    fn id(&self, at: usize) -> Uuid {
        self.at_home().tasks()[at].id
    }

    fn task(&self, id: Uuid) -> Task {
        self.at_home().get(id).expect("task").clone()
    }

    fn kept(&self) -> HomeBoard {
        self.keeper().kept(&AWAY()).expect("kept").board
    }

    /// Make `change` here while Home is away.
    fn make(&self, id: Uuid, change: Change) {
        make(&self.keeper(), on(&self.kept(), id, change));
    }

    fn send(&self) -> super::super::offline::Sent {
        let sent = self.keeper().send_waiting(&self.client(), WAIT);
        sent.expect("answered")
    }

    fn first(&self) -> QueuedChange {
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

    fn document(&self) -> Vec<u8> {
        std::fs::read(self.home.join("tsk.json")).expect("read")
    }

    fn set_role(&self, role: &str) {
        let path = self.home.join("devices.json");
        let mut file: Value =
            serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("json");
        file["devices"][0]["role"] = role.into();
        std::fs::write(&path, file.to_string()).expect("write");
    }
}

fn status(id: Uuid, status: HumanStatus) -> Change {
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

fn edit(id: Uuid, edit: impl FnOnce(&mut EditTask)) -> Change {
    let mut made = nothing(id);
    edit(&mut made);
    Change::Edit(made)
}

fn step(id: Uuid, text: &str, step: u128) -> Change {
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

fn set(id: Uuid, field: TaskEdit) -> impl FnOnce(&mut DomainState) -> Result<bool, DomainError> {
    move |state| state.edit_task(id, &field).map(|_| true)
}

fn text(text: &str) -> Option<String> {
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
        assert_eq!(saved["format_version"], 10);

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
    let cases: [(&str, Mine, Theirs); 6] = [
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
    let cases: [(&str, Mine, Theirs, &[Field]); 9] = [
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
        });
        dropped.expect("write");
    }
    assert_eq!(told[0], told[1]);
}
