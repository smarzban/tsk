//! What somebody typed on a board that closed under their hands. Nothing of that board is shown any
//! more, and the text is theirs: it stays alone, on a card, until they discard it.
//!
//! Only what began empty is kept, as it was typed. A field that was filled in from the board goes with
//! the board, edits and all: nobody can tell for sure which of its letters are the board's.

use super::block::{BlockCard, ReplyEditor};
use super::model::{BoardForm, BoardModel};

/// The text of one field, by what the field is called.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TypedPart {
    field: &'static str,
    text: String,
}

/// All that was typed and not saved, in the order of the page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TypedText {
    parts: Vec<TypedPart>,
}

impl TypedText {
    /// This and what was typed on `other`, another view of the same board.
    pub fn and(mut self, other: Self) -> Self {
        self.parts.extend(other.parts);
        self
    }

    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    /// Each field with its text.
    pub fn parts(&self) -> impl Iterator<Item = (&'static str, &str)> {
        self.parts
            .iter()
            .map(|part| (part.field, part.text.as_str()))
    }

    /// The text alone, for the clipboard.
    pub fn plain(&self) -> String {
        let texts: Vec<&str> = self.parts.iter().map(|part| part.text.as_str()).collect();
        texts.join("\n")
    }

    fn add(&mut self, field: &'static str, text: &str) {
        if !text.trim().is_empty() {
            let text = text.to_string();
            self.parts.push(TypedPart { field, text });
        }
    }

    fn add_form(&mut self, form: &BoardForm) {
        // The fields of a stored task are the board's, whatever was done to them. A new capture
        // field seeded from a quick-add line that accepted board-supplied completion text leaves
        // with the board too.
        if !form.is_task() {
            if !form.title_from_board {
                self.add("title", form.title.value());
            }
            self.add("notes", form.notes.value());
            if !form.thread_from_board {
                self.add("thread", form.thread.value());
            }
            if !form.due_from_board {
                self.add("due", form.due.value());
            }
        }
        let steps = &form.steps;
        let editor = steps.editor.as_ref();
        let editor = editor.filter(|editor| editor.rename.is_none());
        for (at, text) in steps.pending_adds.iter().enumerate() {
            // The editor has the newer text of the one it is on.
            let newer = editor.filter(|editor| editor.pending_index == Some(at));
            self.add("step", newer.map_or(text, |editor| editor.buffer.value()));
        }
        if let Some(editor) = editor.filter(|editor| editor.pending_index.is_none()) {
            self.add("step", editor.buffer.value());
        }
        if let Some(reply) = &form.block.reply {
            self.add_reply(reply);
        }
    }

    fn add_reply(&mut self, reply: &ReplyEditor) {
        if reply.seed.is_empty() && reply.edit.is_none() {
            self.add("reply", reply.buffer.value());
        }
    }

    fn add_block(&mut self, card: &BlockCard) {
        if card.is_edit() {
            return;
        }
        self.add("why", card.why.value());
        self.add("needs", card.needs.value());
        self.add("done", card.done.value());
        self.add("check", card.checks.value());
        self.add("next", card.next.value());
        self.add("on", card.on_text.value());
    }
}

impl BoardModel {
    /// All that is new here, or on the project preview, and not saved. What was filled in from the board
    /// is left out, also where somebody changed it.
    pub fn typed_text(&self) -> TypedText {
        let mut typed = TypedText::default();
        self.add_typed_text(&mut typed);
        typed
    }

    fn add_typed_text(&self, typed: &mut TypedText) {
        if let Some(card) = self.typed_card() {
            typed.parts.extend(card.text.parts.iter().cloned());
        }
        // A new task that is expanded has its title on the page. The line below it is an older one.
        let is_expanded = self.form.as_ref().is_some_and(|form| !form.is_task());
        if !is_expanded && !self.quick_add_has_board_text() {
            typed.add("title", self.quick_add_title_value());
        }
        if let Some(form) = &self.form {
            typed.add_form(form);
        }
        if let Some(row) = self.ui.row_reply() {
            typed.add_reply(&row.editor);
        }
        if let Some(card) = self.block_card() {
            typed.add_block(card);
        }
        if let Some(right) = self.right_seat() {
            right.add_typed_text(typed);
        }
    }
}

/// The card while it is up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedCard {
    pub text: TypedText,
    pub scroll: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{BlockDraft, BlockOn, DomainState, ProvenanceOrigin, TaskScope};
    use crate::ui::board::apply_intent;
    use crate::ui::edit::seeded_draft;
    use crate::ui::input::BoardIntent;
    use crate::ui::queue::NavTab;

    /// The board of one blocked task, every word of which is the board's own.
    fn blocked() -> (DomainState, BoardModel, uuid::Uuid) {
        let mut state = DomainState::new();
        let origin = ProvenanceOrigin::Manual;
        let made = state.create("canary", None, TaskScope::Global, origin, None);
        let id = made.expect("task");
        state.add_step(id, "canary step").expect("step");
        let draft = BlockDraft {
            why: Some("canary why".into()),
            on: BlockOn::You,
            needs: Some("canary needs".into()),
            options: vec!["canary option".into()],
            ..Default::default()
        };
        state.block(id, draft, "claude").expect("block");
        let model = BoardModel::from_domain(&state, None);
        (state, model, id)
    }

    fn act(state: &mut DomainState, model: &mut BoardModel, intent: BoardIntent) {
        apply_intent(state, model, intent, None).expect("applied");
    }

    fn write(state: &mut DomainState, model: &mut BoardModel, text: &str) {
        act(state, model, BoardIntent::EditInsertText(text.into()));
    }

    /// The fields and texts of the card there would be, and that none of the board's words is on it.
    fn kept(model: &BoardModel) -> Vec<(&'static str, String)> {
        let typed = model.typed_text();
        assert!(!typed.plain().contains("canary"), "{typed:?}");
        let parts = typed.parts();
        parts.map(|(field, text)| (field, text.into())).collect()
    }

    /// The page of a task whose title and notes are `text`, with the cursor behind the title.
    fn editing(text: &str) -> (DomainState, BoardModel, uuid::Uuid) {
        let mut state = DomainState::new();
        let origin = ProvenanceOrigin::Manual;
        let notes = Some(text.to_string());
        let made = state.create(text, notes, TaskScope::Global, origin, None);
        let id = made.expect("task");
        let mut model = BoardModel::from_domain(&state, None);
        act(&mut state, &mut model, BoardIntent::OpenTaskPage);
        act(&mut state, &mut model, BoardIntent::BeginEditTitle);
        (state, model, id)
    }

    fn form(model: &mut BoardModel) -> &mut BoardForm {
        model.form.as_mut().expect("a form")
    }

    /// Any part of a text of the board may be left once somebody changed it: a word without its
    /// punctuation or its last letter, or two words as one. So nothing of it is kept.
    #[test]
    fn a_changed_field_of_the_board_leaves_nothing() {
        for (before, back, typed) in [
            ("canary!", 1, ""),
            ("canary", 1, ""),
            ("canary bird", 5, ""),
            ("canary", 0, " and mine"),
            ("plan", 0, "et"),
        ] {
            let (mut state, mut model, _) = editing(before);
            for _ in 0..back {
                act(&mut state, &mut model, BoardIntent::EditBackspace);
            }
            write(&mut state, &mut model, typed);
            let shown = form(&mut model).title.value().to_string();
            assert_ne!(shown, before);
            form(&mut model).notes = seeded_draft(&shown);
            assert_eq!(kept(&model), [], "{before} -> {shown}");
        }
        let (_, mut model, _) = editing("foo bar");
        form(&mut model).title = seeded_draft("foobar");
        form(&mut model).thread = seeded_draft("foobar");
        form(&mut model).due = seeded_draft("tomorrow");
        assert_eq!(kept(&model), []);
    }

    /// Nor does a step, also when another writer took it away under the open draft.
    #[test]
    fn a_step_that_was_renamed_leaves_nothing() {
        for is_open in [true, false] {
            let (mut state, mut model, id) = blocked();
            act(&mut state, &mut model, BoardIntent::OpenTaskPage);
            act(&mut state, &mut model, BoardIntent::SelectStep(0));
            act(&mut state, &mut model, BoardIntent::BeginEditTitle);
            write(&mut state, &mut model, " more");
            if !is_open {
                assert!(model.park_rename_step_draft());
            }
            let has_draft = |model: &mut BoardModel| {
                let steps = &form(model).steps;
                steps.editor.is_some() == is_open && steps.drafts.is_empty() == is_open
            };
            assert!(has_draft(&mut model));
            assert_eq!(kept(&model), []);

            let step = state.get(id).expect("task").steps[0].id;
            state.remove_step(id, step).expect("removed");
            model.sync_from_domain(&state);
            assert!(has_draft(&mut model), "the draft outlives its step");
            let seen = form(&mut model).task_snapshot.clone().expect("a task");
            assert!(seen.steps.is_empty());
            assert_eq!(kept(&model), []);
        }
    }

    #[test]
    fn a_block_or_a_reply_that_was_filled_in_leaves_nothing() {
        // The block's own words, as they are edited on their card.
        let (mut state, mut model, id) = blocked();
        let task = state.get(id).expect("task").clone();
        super::super::block::open_block_edit_card(&mut model, &task);
        write(&mut state, &mut model, " and mine");
        assert_eq!(kept(&model), []);

        // An option that was taken for a reply.
        let (mut state, mut model, _) = blocked();
        act(&mut state, &mut model, BoardIntent::OpenTaskPage);
        act(&mut state, &mut model, BoardIntent::PickOption(0));
        write(&mut state, &mut model, " but later");
        assert_eq!(model.reply_draft(), Some("canary option but later"));
        assert_eq!(kept(&model), []);

        // A reply that is there already. It may have had no text of its own.
        super::super::block::begin_reply(&mut model, "", Some(0));
        write(&mut state, &mut model, "canary");
        assert_eq!(kept(&model), []);
    }

    /// The same holds for the board beside the list of projects, and for the name of a project.
    #[test]
    fn a_projects_name_leaves_nothing_and_its_preview_is_looked_at_too() {
        let mut state = DomainState::new();
        let scope = TaskScope::Project {
            path: "/repos/canary".into(),
        };
        let origin = ProvenanceOrigin::Manual;
        let made = state.create("canary", None, scope, origin, None);
        made.expect("task");
        let mut model = BoardModel::from_domain(&state, None);
        let projects = BoardIntent::SelectNavTab(NavTab::Projects);
        act(&mut state, &mut model, projects);
        act(&mut state, &mut model, BoardIntent::BeginEditProjectTitle);
        write(&mut state, &mut model, " and mine");
        let edit = model.project_title_edit().expect("a name");
        assert_eq!(edit.buffer.value(), "canary and mine");
        assert_eq!(kept(&model), []);
        act(&mut state, &mut model, BoardIntent::CancelEdit);

        for _ in 0..2 {
            act(&mut state, &mut model, BoardIntent::StageRight);
        }
        assert!(model.project_right_seat_focused());
        let mut on_preview = |model: &mut BoardModel, intent: BoardIntent| {
            act(&mut state, model.input_target_mut(), intent);
        };
        on_preview(&mut model, BoardIntent::OpenTaskPage);
        on_preview(&mut model, BoardIntent::BeginEditTitle);
        on_preview(&mut model, BoardIntent::EditInsertText("!".into()));
        let preview = model.right_seat().expect("a preview");
        let form = preview.form.as_ref().expect("its page");
        assert_eq!(form.title.value(), "canary!");
        assert_eq!(kept(&model), []);
        on_preview(&mut model, BoardIntent::CancelEdit);
        on_preview(&mut model, BoardIntent::BeginAddStep);
        on_preview(&mut model, BoardIntent::EditInsertText("planet".into()));
        assert_eq!(kept(&model), [("step", "planet".to_string())]);
    }

    /// What began empty is all of it somebody's own, to the letter.
    #[test]
    fn what_began_empty_is_kept_as_it_was_typed() {
        let text = "planet,  as it is\n  on two lines ";
        // A new step and a blank reply, on the page of a task of the board.
        let (mut state, mut model, _) = blocked();
        act(&mut state, &mut model, BoardIntent::OpenTaskPage);
        act(&mut state, &mut model, BoardIntent::BeginAddStep);
        write(&mut state, &mut model, "planet");
        assert_eq!(kept(&model), [("step", "planet".to_string())]);

        let (mut state, mut model, _) = blocked();
        act(&mut state, &mut model, BoardIntent::OpenTaskPage);
        super::super::block::begin_reply(&mut model, "", None);
        write(&mut state, &mut model, text);
        assert_eq!(kept(&model), [("reply", text.to_string())]);

        // A new block.
        let (mut state, mut model, id) = blocked();
        super::super::block::open_block_card(&mut model, vec![id]);
        write(&mut state, &mut model, "planet");
        assert_eq!(kept(&model), [("why", "planet".to_string())]);

        // A blank reply under a row.
        let (mut state, mut model, _) = blocked();
        assert!(super::super::block::begin_row_reply(&mut model));
        write(&mut state, &mut model, text);
        assert_eq!(kept(&model), [("reply", text.to_string())]);

        // A new task, with one of its steps open again.
        let mut state = DomainState::new();
        let mut model = BoardModel::from_domain(&state, None);
        act(&mut state, &mut model, BoardIntent::OpenCapture);
        let line = BoardIntent::QuickAddInsertText("planet".into());
        act(&mut state, &mut model, line);
        assert_eq!(kept(&model), [("title", "planet".to_string())]);
        act(&mut state, &mut model, BoardIntent::ExpandQuickAdd);
        let new = form(&mut model);
        assert!(!new.is_task());
        new.notes = seeded_draft(text);
        new.thread = seeded_draft("chores");
        new.due = seeded_draft("tomorrow");
        new.steps.pending_adds = vec!["one".into(), "two".into(), "three".into()];
        act(&mut state, &mut model, BoardIntent::BeginAddStep);
        write(&mut state, &mut model, "two and more");
        let editor = form(&mut model).steps.editor.as_mut();
        editor.expect("a step").pending_index = Some(1);
        let parts = [
            ("title", "planet"),
            ("notes", text),
            ("thread", "chores"),
            ("due", "tomorrow"),
            ("step", "one"),
            ("step", "two and more"),
            ("step", "three"),
        ];
        let typed = model.typed_text();
        assert_eq!(typed.parts().collect::<Vec<_>>(), parts);

        // The card has it all when its board closes once more.
        let mut closed = BoardModel::from_domain(&state, None);
        closed.keep_typed_text(typed.clone());
        assert_eq!(closed.typed_text(), typed);
    }

    /// However long it is.
    #[test]
    fn a_very_long_text_is_kept_or_left_as_a_whole() {
        let words = |word: &str| -> String { (0..5000).map(|at| format!("{word}{at} ")).collect() };
        let (_, mut model, _) = editing(&words("canary"));
        form(&mut model).notes = seeded_draft(&words("mine"));
        assert_eq!(kept(&model), []);

        let mut state = DomainState::new();
        let mut model = BoardModel::from_domain(&state, None);
        act(&mut state, &mut model, BoardIntent::OpenCapture);
        act(&mut state, &mut model, BoardIntent::ExpandQuickAdd);
        form(&mut model).notes = seeded_draft(&words("mine"));
        assert_eq!(kept(&model), [("notes", words("mine"))]);
    }
}
