//! What is changed on a copy of the board comes to the same at Home, through the typed changes it
//! is sent as.

use serde_json::json;
use uuid::Uuid;

use super::rpc::{add, project, World};
use super::*;
use crate::cli::home::translate::{translate, Untranslated};
use crate::cli::home::HomeBoard;
use crate::cli::serve::rpc::change::Changes;
use crate::domain::{
    normalize_thread, ArtifactDraft, Assignee, BlockDraft, BlockKind, BlockOn, BlockPatch,
    CheckState, CheckoutMode, DomainState, HumanStatus, ProvenanceOrigin, ReviewDraft, ReviewPatch,
    Task, TaskEdit, TaskScope, OWNER,
};

/// A task without what Home gives it by itself: when, by which device, and how it is told.
fn told(task: &Task) -> Value {
    let mut task = json!(task);
    let fields = task.as_object_mut().expect("a task");
    for own in [
        "revision",
        "merge_base_revision",
        "history",
        "created_at",
        "updated_at",
        "provenance",
        "execution_generation",
    ] {
        fields.remove(own);
    }
    fn strip(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                for own in ["at", "by", "edited_at", "closed_at", "closed_by", "edited"] {
                    fields.remove(own);
                }
                fields.values_mut().for_each(strip);
            }
            Value::Array(all) => all.iter_mut().for_each(strip),
            _ => {}
        }
    }
    strip(&mut task);
    task
}

struct Copied {
    world: World,
    client: super::rpc::Client,
}

impl Copied {
    fn new(seed: impl FnOnce(&mut DomainState)) -> Self {
        let mut world = World::new();
        world.at_home(seed);
        let client = world.client("laptop", Role::Owner);
        Self { world, client }
    }

    fn copy(&self) -> HomeBoard {
        let answer = self.client.read("board");
        HomeBoard::of(serde_json::from_value(answer).expect("a view"))
    }

    fn translated(
        &self,
        change: impl FnOnce(&mut DomainState),
    ) -> (DomainState, Result<Changes, Untranslated>) {
        let copy = self.copy();
        let mut next = copy.state.clone();
        change(&mut next);
        let made = translate(
            &copy.state,
            &next.made_since(&copy.state),
            OWNER,
            copy.machine(),
        );
        (next, made)
    }

    /// Make `change` on a copy and at Home, and see that both are the same then.
    fn same(&self, what: &str, change: impl FnOnce(&mut DomainState)) {
        let (next, made) = self.translated(change);
        let made = made.unwrap_or_else(|why| panic!("{what}: {why:?}"));
        assert!(!made.changes.is_empty(), "{what}: nothing to send");
        let answer = self.client.ask("change", json!(made));
        answer.unwrap_or_else(|code| panic!("{what}: {code} for {made:?}"));
        let now = self.world.state();
        for task in next.tasks() {
            let there = now.get(task.id).unwrap_or_else(|| panic!("{what}: lost"));
            assert_eq!(told(there), told(task), "{what}: {made:?}");
        }
        for (key, record) in next.projects() {
            // A project that nothing was said about has no record at Home.
            let there = now.projects().get(key).cloned().unwrap_or_default();
            let shown = (there.archived, &there.title);
            assert_eq!(shown, (record.archived, &record.title), "{what}: {key}");
        }
        assert_eq!(now.hidden_assignees(), next.hidden_assignees(), "{what}");
    }
}

fn text(text: &str) -> Option<String> {
    Some(text.to_string())
}

/// Every field of a task, every kind of record and every list on it.
#[test]
fn a_change_on_a_copy_comes_to_the_same_at_home() {
    let mut ids = [Uuid::nil(); 4];
    let copied = Copied::new(|state| {
        for (at, id) in ids.iter_mut().enumerate() {
            *id = add(state, &format!("task {at}"), project("/HOME/app"));
        }
        add(state, "elsewhere", project("/HOME/other"));
        // The copy leaves it out, and its number is taken all the same.
        let gone = add(state, "gone", TaskScope::Global);
        state.soft_delete(gone).expect("delete");
    });
    let [one, two, three, four] = ids;
    let machine = copied.client.device.machine();

    copied.same("fields", |state| {
        let edit = TaskEdit {
            title: text("a new title"),
            notes: Some(text("line\n\nline")),
            scope: Some(project("/HOME/other")),
            thread: Some(Some(normalize_thread("docs").expect("name"))),
            due: Some(text("2027-01-31")),
            ..TaskEdit::default()
        };
        state.edit_task(one, &edit).expect("edit");
        let sam = Assignee::person("sam");
        state.assign(one, Some(sam)).expect("assign");
        state.set_base(one, text("main")).expect("base");
        let branch = Some(CheckoutMode::Branch);
        state.set_checkout_batch(&[one], branch).expect("checkout");
        state.set_task_env(one, Some(machine.clone())).expect("env");
        state.set_after(one, &[2, 3]).expect("after");
    });
    copied.same("fields cleared", |state| {
        let edit = TaskEdit {
            notes: Some(None),
            scope: Some(TaskScope::Global),
            thread: Some(None),
            due: Some(None),
            ..TaskEdit::default()
        };
        state.edit_task(one, &edit).expect("edit");
        state.assign(one, None).expect("assign");
        state.set_base(one, None).expect("base");
        state.set_checkout_batch(&[one], None).expect("checkout");
        state.set_task_env(one, None).expect("env");
        state.set_after(one, &[3]).expect("after");
    });

    copied.same("steps", |state| {
        for step in ["a", "b", "c", "d", "e"] {
            state.add_step(one, step).expect("step");
        }
    });
    let steps = |state: &DomainState| -> Vec<Uuid> {
        let task = state.get(one).expect("task");
        task.steps.iter().map(|step| step.id).collect()
    };
    copied.same("a step to the end", |state| {
        let first = steps(state)[0];
        state.move_step(one, first, 4).expect("move");
    });
    copied.same("all about steps at once", |state| {
        let now = steps(state);
        state.toggle_step(one, now[1]).expect("tick");
        state.toggle_step(one, now[2]).expect("tick");
        state.rename_step(one, now[1], "renamed").expect("rename");
        state.remove_step(one, now[0]).expect("remove");
        state.insert_step(one, "between", 1).expect("insert");
        state.move_step(one, now[4], 0).expect("move");
        state.move_step(one, now[2], 0).expect("move");
    });
    copied.same("unticked", |state| {
        let ticked = state.get(one).expect("task").steps.clone();
        for step in ticked.iter().filter(|step| step.done) {
            state.toggle_step(one, step.id).expect("untick");
        }
    });

    copied.same("artifacts", |state| {
        for (target, label) in [("https://example.com/1", Some("one")), ("/tmp/a.png", None)] {
            let draft = ArtifactDraft::on(Some(&machine), target, label).expect("draft");
            state.add_artifact_draft(one, draft, 0, OWNER).expect("add");
        }
    });
    copied.same("artifacts changed", |state| {
        let target = "https://example.com/1";
        let draft = ArtifactDraft::on(Some(&machine), target, Some("two")).expect("draft");
        state.add_artifact_draft(one, draft, 0, OWNER).expect("add");
        state.remove_artifact(one, 2, OWNER).expect("remove");
    });

    copied.same("blocked without a word", |state| {
        state
            .set_status_by(two, HumanStatus::Blocked, OWNER)
            .expect("block");
    });
    copied.same("a reply that unblocks", |state| {
        state.reply(two, "go on", OWNER).expect("reply");
        state
            .set_status_by(two, HumanStatus::Started, OWNER)
            .expect("start");
    });
    copied.same("blocked", |state| {
        let options = ["yes".to_string(), "no".to_string()];
        let on = BlockOn::Task(3);
        let draft = BlockDraft::from_input(Some("why"), Some("a word"), &options, on);
        state
            .block(two, draft.expect("draft"), OWNER)
            .expect("block");
    });
    copied.same("block edited", |state| {
        let patch = BlockPatch {
            why: Some(None),
            options: Some(vec!["maybe".into()]),
            on: Some(BlockOn::Other("the vendor".into())),
            ..BlockPatch::default()
        };
        state.edit_block(two, patch).expect("edit");
    });
    copied.same("replies", |state| {
        state.reply(two, "first", OWNER).expect("reply");
        state.reply(two, "second", OWNER).expect("reply");
    });
    copied.same("replies edited", |state| {
        state.edit_reply(two, 0, "other").expect("edit");
        state.delete_reply(two, 1).expect("delete");
    });
    copied.same("up for review", |state| {
        let checks = ["one".to_string(), "two".to_string()];
        let draft = ReviewDraft::from_input(Some("did it"), &checks, Some("next"), BlockOn::You);
        let draft = ReviewDraft {
            artifacts: vec![ArtifactDraft::on(None, "https://example.com/2", None).expect("url")],
            ..draft.expect("draft")
        };
        state.review(two, draft, OWNER).expect("review");
    });
    copied.same("checks", |state| {
        state.set_check(two, 0, CheckState::Passed).expect("check");
        state.set_check(two, 1, CheckState::Failed).expect("check");
    });
    copied.same("review edited", |state| {
        let patch = ReviewPatch {
            done: Some(text("did more")),
            on: Some(BlockOn::Other("dana".into())),
            ..ReviewPatch::default()
        };
        state.edit_review(two, patch).expect("edit");
    });
    copied.same("sent back", |state| {
        state.reply(two, "not yet", OWNER).expect("reply");
        state
            .set_status_by(two, HumanStatus::Started, OWNER)
            .expect("start");
    });
    copied.same("a second round", |state| {
        let draft = ReviewDraft::from_input(Some("again"), &[], None, BlockOn::You);
        state
            .review(two, draft.expect("draft"), OWNER)
            .expect("review");
        let round = state.get(two).expect("task").block.as_ref().expect("round");
        assert_eq!((round.kind, round.round), (BlockKind::Review, 2));
    });

    copied.same("a start of one that waits", |state| {
        state.set_after(four, &[3]).expect("after");
    });
    copied.same("started all the same", |state| {
        state.set_status(four, HumanStatus::Started).expect("start");
    });
    copied.same("archived", |state| {
        state.archive_task(three).expect("archive");
    });
    copied.same("back", |state| {
        state.unarchive_task(three).expect("unarchive");
    });
    copied.same("projects", |state| {
        state
            .set_project_title("/HOME/app", "Atlas")
            .expect("title");
        state.archive_project("/HOME/other").expect("archive");
        state
            .assign(three, Some(Assignee::person("dana")))
            .expect("assign");
        state.assign(three, None).expect("assign");
        assert!(state.hide_assignee("dana"));
    });
    copied.same("a name that shows again", |state| {
        state
            .assign(three, Some(Assignee::person("dana")))
            .expect("assign");
    });
    copied.same("a title taken away", |state| {
        state.set_project_title("/HOME/app", "").expect("title");
        state.unarchive_project("/HOME/other").expect("unarchive");
    });

    copied.same("new tasks", |state| {
        let scope = project("/HOME/app");
        let origin = ProvenanceOrigin::Capture;
        let id = state
            .create("new", text("notes"), scope, origin, None)
            .expect("new");
        state.assign_numbers_for_persistence();
        let number = state.get(id).and_then(|task| task.number).expect("number");
        assert_eq!(number, 7, "past the deleted one");
        state.add_step(id, "a").expect("step");
        state.add_step(id, "b").expect("step");
        state.set_status(id, HumanStatus::Ready).expect("ready");
        let origin = ProvenanceOrigin::Manual;
        let scope = TaskScope::Global;
        let after = state
            .create("after it", None, scope, origin, None)
            .expect("new");
        state.assign_numbers_for_persistence();
        state.set_after(after, &[number]).expect("after");
    });
    copied.same("a new task that is done with much already", |state| {
        let origin = ProvenanceOrigin::Capture;
        let id = state.create("whole", None, TaskScope::Global, origin, None);
        let id = id.expect("new");
        state.assign_numbers_for_persistence();
        let step = state.add_step(id, "a").expect("step");
        state.toggle_step(id, step).expect("tick");
        let draft = BlockDraft::from_input(Some("why"), None, &[], BlockOn::You);
        state
            .block(id, draft.expect("draft"), OWNER)
            .expect("block");
        state.reply(id, "because", OWNER).expect("reply");
    });
    copied.same("done", |state| {
        state.complete(four).expect("done");
    });

    let (_, made) = copied.translated(|state| {
        state.soft_delete(four).expect("delete");
    });
    let made = made.expect("translated");
    copied.client.ask("change", json!(made)).expect("deleted");
    assert!(copied.world.state().get(four).expect("task").soft_deleted);
}

/// What cannot be said is refused, never left out.
#[test]
fn what_home_has_no_word_for_is_refused() {
    let mut id = Uuid::nil();
    let copied = Copied::new(|state| id = add(state, "one", TaskScope::Global));
    let refused = |change: &dyn Fn(&mut DomainState)| {
        let (_, made) = copied.translated(change);
        assert!(matches!(made, Err(Untranslated::Unsayable(_))), "{made:?}");
    };
    refused(&|state| {
        let run = super::rpc::dispatched(None);
        state.record_dispatch(id, run).expect("dispatch");
    });
    refused(&|state| {
        let file = std::env::temp_dir().join("a.png");
        let draft = ArtifactDraft::on(None, &file.to_string_lossy(), None).expect("draft");
        state.add_artifact_draft(id, draft, 0, OWNER).expect("add");
    });
}

/// A change is made on what its maker saw, or not at all.
#[test]
fn a_task_that_moved_on_is_not_written_over() {
    let mut id = Uuid::nil();
    let copied = Copied::new(|state| id = add(state, "one", TaskScope::Global));
    let title = |to: &str| TaskEdit {
        title: text(to),
        ..TaskEdit::default()
    };
    let (_, made) = copied.translated(|state| {
        state.edit_task(id, &title("from the copy")).expect("edit");
    });
    let made = made.expect("translated");
    copied
        .world
        .at_home(|state| state.edit_task(id, &title("from Home")).expect("edit"));
    let answer = copied.client.ask("change", json!(made));
    assert_eq!(answer.expect_err("refused"), "task-changed");
    assert_eq!(copied.world.task(1).title, "from Home");

    // And a number that someone else got meanwhile is not promised twice.
    let new = |state: &mut DomainState| {
        add(state, "new", TaskScope::Global);
    };
    let (_, made) = copied.translated(new);
    let made = made.expect("translated");
    copied
        .world
        .at_home(|state| add(state, "first", TaskScope::Global));
    let answer = copied.client.ask("change", json!(made));
    assert_eq!(answer.expect_err("refused"), "task-changed");
    assert_eq!(copied.world.state().tasks().len(), 2);

    // Sent once more after its answer was lost, it is there already, also from the trash.
    let (_, made) = copied.translated(new);
    let made = json!(made.expect("translated"));
    copied.client.ask("change", made.clone()).expect("added");
    let again = copied.client.ask("change", made);
    assert_eq!(again.expect_err("refused"), "id-taken");
}
