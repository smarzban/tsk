//! What a person decides about a change that Home did not take, and what is said of it.

use super::replay::{edit, status, step, text};
use super::*;
use crate::cli::home::sync::{parse, Asked, Choice, FlagSync, Report, Standing, Waiting};
use crate::cli::serve::rpc::change::{SetChecks, MAX_BASE_ITEMS};
use crate::domain::{BlockPatch, CheckState, ReviewDraft, ReviewPatch};
use crate::homes::ClientRoot;

impl World {
    fn settle(&self, choice: Choice) -> Result<Option<Waiting>, Failure> {
        let seq = self.first().seq;
        self.keeper().resolve(seq, choice, None)
    }

    fn refuses(&self, choice: Choice) -> String {
        match self.settle(choice) {
            Err(Failure::Refused { code, .. }) => code,
            other => panic!("not refused: {other:?}"),
        }
    }

    /// What `tsk sync status` says here.
    fn report(&self) -> Report {
        let asked = FlagSync {
            asked: Asked::Status,
            ..FlagSync::default()
        };
        let home = ClientRoot::new(&self.device).resolve(None);
        let home = home.expect("read").expect("a Home");
        crate::cli::home::sync::run_at(&home, &asked).unwrap_or_else(|why| panic!("{why:?}"))
    }

    /// A title that both sides changed, stopped.
    fn both_retitled() -> (Self, Uuid) {
        let world = Self::new(&["one"]);
        world.keep_the_board();
        let id = world.id(0);
        world.make(id, title(id, "mine"));
        retitle(&world, id, "theirs");
        assert!(world.send().stopped);
        (world, id)
    }
}

/// Both texts are there to be read, for people and for scripts, with and without Home.
#[test]
fn a_conflict_shows_both_sides() {
    let (world, id) = World::both_retitled();
    make(&world.keeper(), add(7, "behind it"));
    world.way.go_away();
    let report = world.report();
    assert_eq!(report.held_up, None, "nobody was asked");
    let [first, second] = &report.waiting[..] else {
        panic!("{report:?}");
    };
    assert!(
        matches!(&first.standing, Standing::Conflict(why) if why.contains("T1") && why.contains("title"))
    );
    assert_eq!(second.standing, Standing::Waiting);
    let told = first.json();
    assert_eq!(told["state"], "conflict");
    assert_eq!(told["code"], "sync-conflict");
    let expected = serde_json::json!([
        {"field": "title", "base": "one", "mine": "mine", "home": "theirs"}
    ]);
    assert_eq!(told["tasks"][0]["conflicts"], expected, "{told}");
    assert_eq!(told["tasks"][0]["id"], id.to_string());
    assert_eq!(second.json()["tasks"][0]["mine"]["title"], "behind it");
}

/// Mine is made on what Home has now, and what waits behind goes on from there.
#[test]
fn keep_mine_makes_the_change_on_what_home_has() {
    let (world, id) = World::both_retitled();
    world.make(id, title(id, "mine again"));
    world.make(id, edit(id, |it| it.notes = Some(text("more"))));
    assert_eq!(world.settle(Choice::KeepMine), Ok(None));
    let sent = world.send();
    assert_eq!((sent.count, sent.stuck), (3, None));
    let task = world.task(id);
    assert_eq!(
        (&*task.title, task.notes.as_deref()),
        ("mine again", Some("more"))
    );
}

/// It was settled over what Home had then. What someone changes there after that is another
/// conflict, and is not written over by a choice that was made before it.
#[test]
fn a_choice_is_about_what_was_seen() {
    let (world, id) = World::both_retitled();
    let shown = world.report().waiting.remove(0);
    world.settle(Choice::KeepMine).expect("settled");
    retitle(&world, id, "theirs again");
    assert!(world.send().stopped);
    assert_eq!(world.task(id).title, "theirs again");
    // Nor is one made on a card that shows the first one still.
    let late = world
        .keeper()
        .resolve(shown.seq, Choice::KeepMine, Some(&shown));
    assert!(matches!(late, Err(Failure::Refused { code, .. }) if code == "sync-changed"));
    assert!(world.first().stopped.is_some());
    let shown = world.report().waiting.remove(0);
    let now = world
        .keeper()
        .resolve(shown.seq, Choice::KeepMine, Some(&shown));
    assert_eq!(now, Ok(None));
    assert_eq!(world.send().count, 1);
    assert_eq!(world.task(id).title, "mine");
}

/// Home's stays, the change is told once more in full as it goes, and the others get their turn. One
/// that was made on top of it is another conflict: it was never made on what Home has.
#[test]
fn keep_home_lets_the_others_through() {
    let (world, id) = World::both_retitled();
    world.make(id, edit(id, |it| it.notes = Some(text("mine too"))));
    world.make(id, title(id, "on top of mine"));
    let dropped = world
        .settle(Choice::KeepHome)
        .expect("settled")
        .expect("dropped");
    assert_eq!(dropped.about[0].said[0].mine_told, "mine");
    let sent = world.send();
    assert_eq!((sent.count, sent.stopped), (1, true));
    let task = world.task(id);
    assert_eq!(
        (&*task.title, task.notes.as_deref()),
        ("theirs", Some("mine too"))
    );
    let shown = world.kept().state.get(id).expect("task").clone();
    assert_eq!(shown.title, "on top of mine", "what still waits shows here");
    world.settle(Choice::Drop).expect("settled");
    world.keep_the_board();
    assert_eq!(world.keeper().waiting(), 0);
    assert_eq!(world.kept().state.get(id).expect("task").title, "theirs");
}

/// A deleted task is never brought back, and what was written on it is there until it is dropped.
#[test]
fn nothing_brings_a_deleted_task_back() {
    for purged in [false, true] {
        let world = World::new(&["one", "two"]);
        world.keep_the_board();
        let id = world.id(0);
        world.make(id, edit(id, |it| it.notes = Some(text("a long thought"))));
        world.make(id, status(id, HumanStatus::Started));
        at(&world, |state| state.soft_delete(id).map(|()| true));
        if purged {
            // More deletes than can be undone move the oldest to the trash.
            for _ in 0..crate::domain::UNDO_CAP + 1 {
                at(&world, |state| {
                    let origin = ProvenanceOrigin::Manual;
                    let one = state.create("x", None, TaskScope::Global, origin, None)?;
                    state.soft_delete(one).map(|()| true)
                });
            }
            assert!(world.at_home().get(id).is_none());
        }
        for left in [2, 1] {
            assert!(world.send().stopped);
            assert_eq!(world.refuses(Choice::KeepMine), "task-deleted");
            assert_eq!(world.keeper().waiting(), left);
            let first = world.report().waiting.remove(0);
            assert!(first.about[0].gone);
            if left == 2 {
                assert_eq!(first.about[0].said[0].mine_told, "a long thought");
            }
            world.settle(Choice::Drop).expect("settled");
        }
        assert_eq!(world.send().stuck, None);
        let home = world.at_home();
        assert!(
            home.get(id).is_none_or(|task| task.soft_deleted),
            "{purged}"
        );
    }
}

/// The review it ticked is over. The same place on another one is another check.
#[test]
fn a_tick_never_moves_to_another_review() {
    let world = World::new(&["one"]);
    let id = world.id(0);
    let review = |check: &'static str| {
        move |state: &mut DomainState| {
            let draft = ReviewDraft::from_input(None, &[check.into()], None, BlockOn::You);
            state.review(id, draft.expect("draft"), OWNER).map(|_| true)
        }
    };
    at(&world, review("it works"));
    world.keep_the_board();
    let tick = Change::Checks(SetChecks {
        task: TaskRef::Id(id),
        set: vec![(1, CheckState::Passed)],
    });
    world.make(id, tick);
    at(&world, |state| {
        state.set_status(id, HumanStatus::Started).map(|_| true)
    });
    at(&world, review("the door is locked"));
    assert!(world.send().stopped);
    assert_eq!(world.refuses(Choice::KeepMine), "cannot-keep-mine");
    let checks = world.task(id).block.expect("open").checks;
    assert_eq!(checks[0].state, CheckState::Open);
}

/// Home looks again at all that a person kept: the role of the device, and whom a task may run
/// after.
#[test]
fn keep_mine_takes_nothing_past_home() {
    let world = World::of(&["one", "two"], Role::Editor);
    world.keep_the_board();
    let ids = [world.id(0), world.id(1)];
    world.make(ids[0], edit(ids[0], |it| it.after = Some(vec![2])));
    at(&world, |state| state.set_after(ids[1], &[1]));
    for _ in 0..2 {
        assert!(world.send().stopped);
        assert!(
            !world.report().waiting[0].can_keep_mine,
            "it is not offered"
        );
        assert_eq!(world.refuses(Choice::KeepMine), "cannot-keep-mine");
    }
    assert_eq!(world.task(ids[0]).after, [0; 0], "no circle");
    world.set_role("read-only");
    assert!(world.send().stopped);
    assert_eq!(world.first().stopped.expect("stopped").code, "role-refused");
    assert_eq!(world.settle(Choice::KeepMine), Ok(None));
    assert!(world.send().stopped, "tried again, and refused again");
}

/// Only what Home said no to is anybody's to settle. Any other change may be there by now.
#[test]
fn a_change_that_has_its_turn_is_nobodys_to_settle() {
    let world = World::new(&["one"]);
    world.keep_the_board();
    let id = world.id(0);
    world.make(id, title(id, "mine"));
    for choice in [Choice::KeepMine, Choice::KeepHome, Choice::Drop] {
        assert_eq!(world.refuses(choice), "not-stopped");
        let unknown = world.keeper().resolve(99, choice, None);
        assert!(matches!(unknown, Err(Failure::Refused { code, .. }) if code == "unknown-change"));
    }
    assert_eq!(world.keeper().waiting(), 1);
    // A device that is out for good sends nothing any more, and may be rid of it.
    crate::cli::serve::revoke(&world.home, "laptop").expect("revoked");
    assert_eq!(refusal(opened_by_way(&world)), "revoked");
    let report = world.report();
    assert_eq!(report.held_up.expect("said").0, "revoked");
    assert_eq!(report.waiting.len(), 1);
    assert_eq!(world.refuses(Choice::KeepMine), "not-stopped");
    assert!(world.settle(Choice::Drop).expect("settled").is_some());
}

/// New words for the review or block that is open here, as an edit of it sends them.
fn words(id: Uuid, is_review: bool, said: &str) -> Change {
    let said = text(said);
    let (why, done) = match is_review {
        true => (None, said),
        false => (said, None),
    };
    let words = Words {
        why,
        done,
        ..Words::default()
    };
    let to = match is_review {
        true => HumanStatus::Review,
        false => HumanStatus::Blocked,
    };
    match status(id, to) {
        Change::Status(set) => Change::Status(SetStatus {
            words: Some(words),
            ..set
        }),
        other => other,
    }
}

/// Words for a round that is over are not put on the one after it. On the round they were written
/// for, a person may put them over what Home has.
#[test]
fn new_words_never_move_to_another_round() {
    for is_review in [true, false] {
        for is_over in [true, false] {
            let what = format!("review {is_review}, over {is_over}");
            let world = World::new(&["one"]);
            let id = world.id(0);
            let open = |said: &'static str| {
                move |state: &mut DomainState| match is_review {
                    true => {
                        let checks = [format!("{said} works")];
                        let draft =
                            ReviewDraft::from_input(Some(said), &checks, None, BlockOn::You);
                        state.review(id, draft.expect("draft"), OWNER).map(|_| true)
                    }
                    false => {
                        let draft = BlockDraft::from_input(Some(said), None, &[], BlockOn::You);
                        state.block(id, draft.expect("draft"), OWNER).map(|_| true)
                    }
                }
            };
            at(&world, open("first"));
            world.keep_the_board();
            world.make(id, words(id, is_review, "mine"));
            match is_over {
                true => {
                    at(&world, |state| {
                        state.set_status(id, HumanStatus::Started).map(|_| true)
                    });
                    at(&world, open("second"));
                }
                false => at(&world, |state| match is_review {
                    true => {
                        let done = Some(text("theirs"));
                        state.edit_review(
                            id,
                            ReviewPatch {
                                done,
                                ..Default::default()
                            },
                        )
                    }
                    false => {
                        let why = Some(text("theirs"));
                        state.edit_block(
                            id,
                            BlockPatch {
                                why,
                                ..Default::default()
                            },
                        )
                    }
                }),
            }
            assert!(world.send().stopped, "{what}");
            assert_eq!(world.report().waiting[0].can_keep_mine, !is_over, "{what}");
            let before = world.task(id).block;
            if is_over {
                assert_eq!(
                    world.refuses(Choice::KeepMine),
                    "cannot-keep-mine",
                    "{what}"
                );
                assert!(world.send().stopped);
                assert_eq!(world.task(id).block, before, "{what}");
            } else {
                assert_eq!(world.settle(Choice::KeepMine), Ok(None), "{what}");
                assert_eq!(world.send().count, 1, "{what}");
                let now = world.task(id).block.expect("open");
                assert_eq!(now.done.or(now.why).as_deref(), Some("mine"), "{what}");
            }
        }
    }
}

/// Home said no, was asked again, took it, and the answer was lost. Nobody is told that it was
/// dropped, with Home there or without, until Home says what became of it.
#[test]
fn what_may_be_there_by_now_is_not_dropped() {
    let conflict = || {
        let (world, id) = World::both_retitled();
        // It is as it was, so the change fits again.
        (world, id, "one")
    };
    let role = || {
        let world = World::of(&["one"], Role::Editor);
        world.keep_the_board();
        let id = world.id(0);
        world.make(id, title(id, "mine"));
        world.set_role("read-only");
        assert!(world.send().stopped);
        world.set_role("editor");
        (world, id, "one")
    };
    for ((world, id, before), what) in [(conflict(), "conflict"), (role(), "role")] {
        retitle(&world, id, before);
        world.way.cut(Cut::BeforeTheAnswer);
        let lost = world.keeper().send_waiting(&world.client(), WAIT);
        lost.expect_err("cut");
        landed(&world, |home| home.get(id).expect("task").title == "mine");
        for is_away in [false, true] {
            if is_away {
                world.way.go_away();
            }
            for choice in [Choice::Drop, Choice::KeepHome, Choice::KeepMine] {
                assert_eq!(world.refuses(choice), "not-stopped", "{what}");
            }
            let first = world.report().waiting.remove(0);
            assert_eq!(first.standing, Standing::Waiting, "{what}");
            assert_eq!(world.keeper().to_settle(), None, "{what}");
        }
        world.way.come_back();
        let sent = world.send();
        assert_eq!((sent.count, sent.stuck), (1, None), "{what}");
        assert_eq!(world.keeper().waiting(), 0, "{what}");
        assert_eq!(world.task(id).title, "mine", "{what}");
        assert!(!world.device.join("retry.json").exists(), "{what}");
    }
}

/// The retry did not come through, or the store failed under it. It is for Home to say so, and then
/// it can be settled again. A note that cannot be read counts as one.
#[test]
fn a_retry_that_came_to_nothing_can_be_settled_again() {
    let (world, id) = World::both_retitled();
    let note = world.device.join("retry.json");
    assert!(!note.exists());
    let retries: [fn(&World); 3] = [
        |world| {
            world.way.cut(Cut::BeforeTheSave);
            let lost = world.keeper().send_waiting(&world.client(), WAIT);
            lost.expect_err("cut");
        },
        |world| {
            world.way.refuse_changes(1);
            let sent = world.send();
            assert!(!sent.stopped && sent.stuck.is_some());
        },
        |world| std::fs::write(world.device.join("retry.json"), "{").expect("write"),
    ];
    for retry in retries {
        retry(&world);
        assert!(note.exists());
        assert_eq!(world.refuses(Choice::Drop), "not-stopped");
        assert!(world.send().stopped, "Home says no once more");
        assert!(!note.exists());
        assert!(world.report().waiting[0].can_keep_mine);
    }
    assert!(world.settle(Choice::Drop).expect("settled").is_some());
    assert_eq!(world.task(id).title, "theirs");
}

/// Home went on while nobody looked, and the change was sent again meanwhile. What is settled is the
/// conflict that a person may have read, and what is newer is told before it is written over.
#[test]
fn keep_mine_never_covers_what_nobody_was_shown() {
    let (world, id) = World::both_retitled();
    let home_has = |report: Report| report.waiting[0].about[0].said[0].home_told.clone();
    assert_eq!(home_has(world.report()), text("theirs"));
    let outbox = || std::fs::read(world.device.join("outbox.jsonl")).expect("read");
    let kept = outbox();
    retitle(&world, id, "newer");
    assert!(world.send().stopped);
    assert_eq!(outbox(), kept, "nothing is written for it");
    // Nor when Home refused it for something else in between.
    world.set_role("read-only");
    assert!(world.send().stopped);
    let first = world.report().waiting.remove(0);
    assert!(matches!(&first.standing, Standing::Refused(code, _) if code == "role-refused"));
    // It is asked for again by itself. A choice would be about whatever came of it by then.
    assert!(!first.can_keep_mine);
    let told = crate::cli::presenter::synced(&world.report(), false, false).stdout;
    assert!(
        told.contains("resolve 1 --drop, or let tsk sync try again"),
        "{told}"
    );
    world.set_role("owner");
    assert!(world.send().stopped);
    assert_eq!(home_has(world.report()), text("theirs"));

    assert_eq!(world.settle(Choice::KeepMine), Ok(None));
    assert!(world.send().stopped);
    assert_eq!(world.task(id).title, "newer");
    assert_eq!(home_has(world.report()), text("newer"));
    assert_eq!(world.settle(Choice::KeepMine), Ok(None));
    assert_eq!(world.send().count, 1);
    assert_eq!(world.task(id).title, "mine");
}

/// The task was deleted when Home was asked first, and somebody there brought it back since. What is
/// told is what can be settled by now. The same for one that could not run after a task that was done.
#[test]
fn a_conflict_that_left_no_choice_goes_with_its_reason() {
    type Mine = fn(Uuid) -> Change;
    type AtHome = fn(&mut DomainState, [Uuid; 3]) -> Result<bool, DomainError>;
    let retitled = |state: &mut DomainState, id: Uuid| {
        let edit = TaskEdit {
            title: text("theirs"),
            ..TaskEdit::default()
        };
        state.edit_task(id, &edit).map(|_| true)
    };
    let mine: [Mine; 2] = [
        |id| title(id, "mine"),
        |id| edit(id, |it| it.after = Some(vec![2])),
    ];
    let cases: [(&str, Mine, AtHome, AtHome); 2] = [
        (
            "title",
            mine[0],
            |state, [one, ..]| state.soft_delete(one).map(|()| true),
            |state, [one, ..]| state.restore(one).map(|()| true),
        ),
        (
            "after",
            mine[1],
            |state, [_, two, _]| state.set_status(two, HumanStatus::Done).map(|_| true),
            |state, [one, two, _]| {
                state.set_status(two, HumanStatus::Open)?;
                state.set_after(one, &[3])
            },
        ),
    ];
    for (field, mine, before, since) in cases {
        let world = World::new(&["one", "two", "three"]);
        world.keep_the_board();
        let ids = [world.id(0), world.id(1), world.id(2)];
        world.make(ids[0], mine(ids[0]));
        at(&world, |state| before(state, ids));
        assert!(world.send().stopped, "{field}");
        assert!(!world.report().waiting[0].can_keep_mine, "{field}");
        // The very same again is written once.
        let outbox = || std::fs::read(world.device.join("outbox.jsonl")).expect("read");
        let kept = outbox();
        assert!(world.send().stopped, "{field}");
        assert_eq!(outbox(), kept, "{field}");

        at(&world, |state| since(state, ids));
        at(&world, |state| retitled(state, ids[0]));
        assert!(world.send().stopped, "{field}");
        let first = world.report().waiting.remove(0);
        assert!(first.can_keep_mine, "{field}: {first:?}");
        assert!(!first.about[0].gone, "{field}");
        let both = first.about[0]
            .said
            .iter()
            .filter(|said| said.is_in_conflict);
        let both: Vec<_> = both.map(|said| said.field()).collect();
        assert_eq!(both, [field]);
        assert_eq!(world.settle(Choice::KeepMine), Ok(None), "{field}");
        assert_eq!(world.send().count, 1, "{field}");
        let task = world.task(ids[0]);
        match field {
            "title" => assert_eq!(task.title, "mine"),
            _ => assert_eq!(task.after, [2]),
        }
    }
}

/// Others may add to a long task as they like. What nobody here said anything about does not make a
/// title too long to be settled.
#[test]
fn what_others_add_is_in_the_way_of_no_other_part() {
    let world = World::new(&["one"]);
    let id = world.id(0);
    world.give_steps(id, MAX_BASE_ITEMS);
    world.keep_the_board();
    world.make(id, title(id, "mine"));
    world.give_steps(id, MAX_BASE_ITEMS + 1);
    retitle(&world, id, "theirs");
    assert!(world.send().stopped);
    assert!(world.report().waiting[0].can_keep_mine);
    assert_eq!(world.settle(Choice::KeepMine), Ok(None));
    let sent = world.send();
    assert_eq!((sent.count, sent.stuck), (1, None));
    let task = world.task(id);
    assert_eq!(task.title, "mine");
    assert_eq!(task.steps.len(), MAX_BASE_ITEMS + 1);
}

/// Made on what Home has now it would be too long to be sent, and be stuck for good. It is not
/// offered, and is left as it was.
#[test]
fn mine_is_not_kept_where_it_would_be_too_long() {
    let by_entries = |world: &World, id| {
        world.make(id, step(id, "mine", u128::MAX));
        world.give_steps(id, MAX_BASE_ITEMS + 1);
    };
    let by_bytes = |world: &World, id| {
        world.make(id, edit(id, |it| it.notes = Some(text("MINE"))));
        at(world, |state| {
            let edit = TaskEdit {
                notes: Some(text("HOME")),
                ..TaskEdit::default()
            };
            state.edit_task(id, &edit).map(|_| true)
        });
    };
    type BothChange<'a> = &'a dyn Fn(&World, Uuid);
    let cases: [(&str, BothChange<'_>); 2] = [("steps", &by_entries), ("notes", &by_bytes)];
    for (field, both_change) in cases {
        let world = World::new(&["one"]);
        world.keep_the_board();
        let id = world.id(0);
        both_change(&world, id);
        assert!(world.send().stopped, "{field}");
        // Each more than half of what one change may be. They need not come over the link for that.
        let path = world.device.join("outbox.jsonl");
        let mut kept = std::fs::read_to_string(&path).expect("read");
        for word in ["MINE", "HOME"] {
            let long = "x".repeat(crate::transport::MAX_FRAME / 10 * 3);
            kept = kept.replace(&format!("\"{word}\""), &format!("\"{long}\""));
        }
        std::fs::write(&path, kept).expect("write");
        let report = world.report();
        assert!(!report.waiting[0].can_keep_mine, "{field}");
        assert_eq!(report.waiting[0].json()["state"], "conflict", "{field}");
        let told = crate::cli::presenter::synced(&report, false, false).stdout;
        assert!(told.contains("tsk sync resolve 1 --drop\n"), "{field}");
        assert!(!told.contains("--keep-mine"), "{field}");
        let outbox = || std::fs::read(world.device.join("outbox.jsonl")).expect("read");
        let before = outbox();
        assert_eq!(world.refuses(Choice::KeepMine), "cannot-keep-mine");
        assert!(outbox() == before, "{field}: it was written");
        assert!(world.settle(Choice::Drop).expect("settled").is_some());
    }
}

/// One of its tasks could be settled and the other one is gone. Nothing of it is.
#[test]
fn what_cannot_be_settled_as_a_whole_is_left_as_it_was() {
    let world = World::new(&["one", "two"]);
    world.keep_the_board();
    let mut ids = [world.id(0), world.id(1)];
    // They are looked at in this order.
    ids.sort();
    let mut both = on(&world.kept(), ids[0], title(ids[0], "mine"));
    both.changes.push(title(ids[1], "mine too"));
    make(&world.keeper(), both);
    retitle(&world, ids[0], "theirs");
    at(&world, |state| state.soft_delete(ids[1]).map(|()| true));
    assert!(world.send().stopped);
    let outbox = || std::fs::read(world.device.join("outbox.jsonl")).expect("read");
    let before = outbox();
    assert_eq!(world.refuses(Choice::KeepMine), "task-deleted");
    assert_eq!(outbox(), before);
    assert!(!world.report().waiting[0].can_keep_mine);
}

/// What can only be dropped is not offered to be kept, and says why it is stuck.
#[test]
fn only_a_choice_that_does_something_is_offered() {
    let world = World::new(&["one", "two"]);
    world.keep_the_board();
    let two = world.id(1);
    let mut new = add(7, "after two");
    if let Change::Add(new) = &mut new.changes[0] {
        new.after = vec![2];
    }
    make(&world.keeper(), new);
    at(&world, |state| {
        state.set_status(two, HumanStatus::Done).map(|_| true)
    });
    assert!(world.send().stopped);
    let first = world.report().waiting.remove(0);
    assert!(!first.can_keep_mine);
    let told = first.json();
    assert_eq!(told["state"], "conflict");
    assert_eq!(told["can_keep_mine"], false);
    let expected = serde_json::json!([
        {"field": "after", "base": null, "mine": [2], "home": null}
    ]);
    assert_eq!(told["tasks"][0]["conflicts"], expected, "{told}");
    assert_eq!(world.refuses(Choice::KeepMine), "cannot-keep-mine");
    assert!(world.settle(Choice::Drop).expect("settled").is_some());
    assert_eq!(world.at_home().tasks().len(), 2);
}

/// Home changed the notes as well, and nobody here did. Mine is kept without Home: the board here
/// shows Home's notes still, and what is made on it next is made on those.
#[test]
fn keep_mine_shows_the_rest_as_home_has_it() {
    let world = World::new(&["one"]);
    let id = world.id(0);
    let notes = |to: &str| {
        let notes = Some(text(to));
        at(&world, |state| {
            let edit = TaskEdit {
                notes,
                ..TaskEdit::default()
            };
            state.edit_task(id, &edit).map(|_| true)
        });
    };
    notes("old");
    world.keep_the_board();
    world.make(id, title(id, "mine"));
    retitle(&world, id, "theirs");
    notes("new");
    assert!(world.send().stopped);
    world.keep_the_board();
    world.way.go_away();
    let shown = |world: &World| {
        let task = world.kept().state.get(id).expect("task").clone();
        (task.title, task.notes.unwrap_or_default(), task.revision)
    };
    let before = shown(&world);
    assert_eq!((&*before.0, &*before.1), ("mine", "new"));
    assert_eq!(world.settle(Choice::KeepMine), Ok(None));
    let after = shown(&world);
    assert_eq!((&*after.0, &*after.1), ("mine", "new"));
    world.make(id, edit(id, |it| it.append_notes = text("and more")));
    assert!(shown(&world).1.starts_with("new"), "{:?}", shown(&world));
    world.way.come_back();
    let sent = world.send();
    assert_eq!((sent.count, sent.stuck), (2, None));
    let task = world.task(id);
    assert_eq!(task.title, "mine");
    let notes = task.notes.expect("notes");
    assert!(
        notes.starts_with("new") && notes.ends_with("and more"),
        "{notes}"
    );
}

#[test]
fn sync_is_asked_for_in_one_way_at_a_time() {
    let parsed = |words: &str| {
        let words = format!("tsk sync {words}");
        let words: Vec<String> = words.split_whitespace().map(str::to_string).collect();
        parse(&words).map(|parsed| parsed.asked)
    };
    assert_eq!(parsed(""), Ok(Asked::Send));
    assert_eq!(parsed("status --json"), Ok(Asked::Status));
    let resolve = |choice| Ok(Asked::Resolve(3, choice));
    assert_eq!(parsed("resolve 3 --keep-mine"), resolve(Choice::KeepMine));
    assert_eq!(parsed("resolve --keep-home 3"), resolve(Choice::KeepHome));
    assert_eq!(parsed("resolve #3 --drop --json"), resolve(Choice::Drop));
    for wrong in [
        "resolve",
        "resolve 3",
        "resolve --drop",
        "resolve x --drop",
        "resolve 0 --drop",
        "resolve 3 --drop --keep-mine",
        "resolve 3 4 --drop",
        "--drop",
        "status --drop",
        "now",
        "--all",
    ] {
        assert!(parsed(wrong).is_err(), "{wrong}");
    }
}
