//! What a person decides about a change that Home did not take, and what is said of it.

use super::replay::{edit, status, text};
use super::*;
use crate::cli::home::sync::{parse, Asked, Choice, FlagSync, Report, Standing, Waiting};
use crate::cli::serve::rpc::change::SetChecks;
use crate::domain::{CheckState, ReviewDraft};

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
            state_dir: Some(self.device.clone()),
            ..FlagSync::default()
        };
        crate::cli::home::sync::run(&asked).unwrap_or_else(|failure| panic!("{failure:?}"))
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
        assert_eq!(world.settle(Choice::KeepMine), Ok(None));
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
