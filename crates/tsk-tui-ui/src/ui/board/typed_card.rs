//! What somebody typed on a board that closed under their hands. Nothing of that board is shown any
//! more, and the text is theirs: it stays alone, on a card, until they discard it.
//!
//! A field that was filled in from the board keeps only what was typed into it. The rest is the
//! board's own text, and goes with the board.

use super::block::{BlockCard, ReplyEditor};
use super::model::{BoardForm, BoardModel};
use crate::domain::Task;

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

    /// Add what `now` has beyond `before`, which the board had filled in.
    fn add(&mut self, field: &'static str, before: &str, now: &str) {
        let text = typed_over(before, now);
        if !text.trim().is_empty() {
            self.parts.push(TypedPart { field, text });
        }
    }

    fn add_form(&mut self, form: &BoardForm) {
        // A task page without the task that it was opened on says nothing of what was there before.
        let empty = None;
        let before: &Option<Box<Task>> = match form.is_task() {
            true if form.task_snapshot.is_none() => return,
            true => &form.task_snapshot,
            false => &empty,
        };
        let before = before.as_deref();
        let had = |of: fn(&Task) -> Option<&str>| before.and_then(of).unwrap_or_default();
        self.add("title", had(|task| Some(&task.title)), form.title.value());
        self.add(
            "notes",
            had(|task| task.notes.as_deref()),
            form.notes.value(),
        );
        self.add(
            "thread",
            had(|task| task.thread.as_deref()),
            form.thread.value(),
        );
        self.add("due", had(|task| task.due.as_deref()), form.due.value());
        let steps = &form.steps;
        let step = |id| {
            let steps = before.map(|task| task.steps.as_slice()).unwrap_or_default();
            let step = steps.iter().find(|step| step.id == id);
            step.map_or("", |step| step.text.as_str())
        };
        let editor = steps.editor.as_ref();
        for (at, text) in steps.pending_adds.iter().enumerate() {
            // The editor has the newer text of the one it is on.
            if editor.and_then(|editor| editor.pending_index) != Some(at) {
                self.add("step", "", text);
            }
        }
        for (id, draft) in &steps.drafts {
            if editor.and_then(|editor| editor.rename) != Some(*id) {
                self.add("step", step(*id), draft.value());
            }
        }
        if let Some(editor) = editor {
            let before = editor.rename.map_or("", step);
            self.add("step", before, editor.buffer.value());
        }
        if let Some(reply) = &form.block.reply {
            self.add_reply(reply);
        }
    }

    fn add_reply(&mut self, reply: &ReplyEditor) {
        self.add("reply", &reply.seed, reply.buffer.value());
    }

    fn add_block(&mut self, card: &BlockCard) {
        let fields = |card: &BlockCard| {
            [
                ("why", card.why.value().to_string()),
                ("needs", card.needs.value().to_string()),
                ("done", card.done.value().to_string()),
                ("check", card.checks.value().to_string()),
                ("next", card.next.value().to_string()),
                ("on", card.on_text.value().to_string()),
            ]
        };
        let before = card.before.as_deref().map(fields);
        for (at, (field, now)) in fields(card).into_iter().enumerate() {
            let before = before.as_ref().map_or("", |before| before[at].1.as_str());
            self.add(field, before, &now);
        }
    }
}

impl BoardModel {
    /// All that is typed here, or on the project preview, and not saved.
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
        if !is_expanded {
            typed.add("title", "", self.quick_add_title_value());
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
        if let Some(edit) = self.project_title_edit() {
            typed.add("project title", &edit.seed, edit.buffer.value());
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

/// The most cells that two texts are compared in. Longer ones are compared by which words they have.
const MOST_CELLS: usize = 4_000_000;

/// What `now` says that `before` did not: the words that were added, each run of them on a line of
/// its own where words of `before` are in between.
fn typed_over(before: &str, now: &str) -> String {
    if before.is_empty() {
        return now.to_string();
    }
    let (old, new) = (words(before), words(now));
    let same = |(a, b): &(&(&str, &str), &(&str, &str))| a.1 == b.1;
    let head = old.iter().zip(&new).take_while(same).count();
    let (old, new) = (&old[head..], &new[head..]);
    let tail = old.iter().rev().zip(new.iter().rev());
    let tail = tail.take_while(same).count();
    let (old, new) = (&old[..old.len() - tail], &new[..new.len() - tail]);
    let kept = kept_words(old, new);

    let mut typed = String::new();
    let (mut at, mut goes_on) = (0, false);
    // The words of `before` that are gone from here: one of them may only have been changed.
    let mut gone: Vec<&str> = Vec::new();
    for (index, word) in new.iter().enumerate() {
        if let Some(found) = kept[index] {
            (at, goes_on) = (found + 1, false);
            continue;
        }
        if !goes_on {
            let until = kept[index..].iter().flatten().next();
            let until = until.map_or(old.len(), |until| (*until).max(at));
            gone = old[at..until].iter().map(|(_, word)| *word).collect();
        }
        let added = gone.iter().find_map(|old| added_to(old, word.1));
        let word_typed = added.as_deref().unwrap_or(word.1);
        match (goes_on, typed.is_empty()) {
            (true, _) => typed.push_str(word.0),
            (false, false) => typed.push('\n'),
            (false, true) => {}
        }
        typed.push_str(word_typed);
        goes_on = true;
    }
    typed
}

/// The words of `text`, each with the space before it.
fn words(text: &str) -> Vec<(&str, &str)> {
    let mut words = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(|letter: char| !letter.is_whitespace()) {
        let (space, from) = rest.split_at(start);
        let end = from.find(char::is_whitespace).unwrap_or(from.len());
        words.push((space, &from[..end]));
        rest = &from[end..];
    }
    words
}

/// For each word of `new` its place in `old`, where it is one that was there, in the same order.
fn kept_words(old: &[(&str, &str)], new: &[(&str, &str)]) -> Vec<Option<usize>> {
    if old.len().saturating_mul(new.len()) > MOST_CELLS {
        let place = |word: &(&str, &str)| old.iter().position(|old| old.1 == word.1);
        return new.iter().map(place).collect();
    }
    let width = new.len() + 1;
    let mut common = vec![0u32; (old.len() + 1) * width];
    for (row, old) in old.iter().enumerate().rev() {
        for (column, new) in new.iter().enumerate().rev() {
            common[row * width + column] = match old.1 == new.1 {
                true => common[(row + 1) * width + column + 1] + 1,
                false => common[(row + 1) * width + column].max(common[row * width + column + 1]),
            };
        }
    }
    let mut kept = vec![None; new.len()];
    let (mut row, mut column) = (0, 0);
    while row < old.len() && column < new.len() {
        if old[row].1 == new[column].1 {
            kept[column] = Some(row);
            (row, column) = (row + 1, column + 1);
        } else if common[(row + 1) * width + column] >= common[row * width + column + 1] {
            row += 1;
        } else {
            column += 1;
        }
    }
    kept
}

/// What was typed into the word `old` to make it `new`. A word of one or two letters is in many others
/// by chance.
fn added_to(old: &str, new: &str) -> Option<String> {
    let (old, new): (Vec<char>, Vec<char>) = (old.chars().collect(), new.chars().collect());
    let more = new.len().checked_sub(old.len()).filter(|_| old.len() > 2)?;
    let head = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let rest = &old[head..];
    new.ends_with(rest)
        .then(|| new[head..head + more].iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{BlockDraft, BlockOn, DomainState, ProvenanceOrigin, TaskScope};
    use crate::ui::board::apply_intent;
    use crate::ui::input::BoardIntent;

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

    /// Whatever the board filled in goes with it, and what was typed into that stays.
    #[test]
    fn nothing_that_was_filled_in_is_kept() {
        // The block's own words, as they are edited on their card.
        let (mut state, mut model, id) = blocked();
        let task = state.get(id).expect("task").clone();
        super::super::block::open_block_edit_card(&mut model, &task);
        assert!(model.typed_text().is_empty());
        write(&mut state, &mut model, " and mine");
        let typed = model.typed_text();
        assert_eq!(typed.parts().collect::<Vec<_>>(), [("why", "and mine")]);

        // An option that was taken for a reply.
        let (mut state, mut model, _) = blocked();
        act(&mut state, &mut model, BoardIntent::OpenTaskPage);
        act(&mut state, &mut model, BoardIntent::PickOption(0));
        assert_eq!(model.reply_draft(), Some("canary option"));
        assert!(model.typed_text().is_empty());
        write(&mut state, &mut model, " but later");
        assert_eq!(model.typed_text().plain(), "but later");

        // A step, and one that is new.
        let (mut state, mut model, _) = blocked();
        act(&mut state, &mut model, BoardIntent::OpenTaskPage);
        act(&mut state, &mut model, BoardIntent::BeginEditTitle);
        write(&mut state, &mut model, "!");
        act(&mut state, &mut model, BoardIntent::SelectStep(0));
        act(&mut state, &mut model, BoardIntent::BeginEditTitle);
        write(&mut state, &mut model, " more");
        let typed = model.typed_text();
        let parts: Vec<_> = typed.parts().collect();
        assert_eq!(parts, [("title", "!"), ("step", "more")]);
        assert!(!typed.plain().contains("canary"));
    }

    #[test]
    fn only_what_was_typed_is_left_of_a_text_that_was_there() {
        for (before, now, typed) in [
            ("", "all of it\n  as it is", "all of it\n  as it is"),
            ("canary", "canary", ""),
            ("canary", "canary and more", "and more"),
            ("canary", "canaryhalf a line", "half a line"),
            (
                "the canary sings",
                "the big canary sings today",
                "big\ntoday",
            ),
            ("the canary", "", ""),
            (
                "one\ntwo\nthree",
                "one\n\nmine\nmine too\ntwo\nthree",
                "mine\nmine too",
            ),
            ("a dog", "apple pie", "apple pie"),
            ("the canary", "the same canary", "same"),
            ("canary canary", "x canary y canary z", "x\ny\nz"),
            ("né canary", "né canaryé", "é"),
        ] {
            assert_eq!(typed_over(before, now), typed, "{before:?} -> {now:?}");
        }
    }

    #[test]
    fn a_very_long_text_is_compared_too() {
        let before: String = (0..3000).map(|at| format!("word{at} ")).collect();
        let now: String = (0..3000).map(|at| format!("mine{at} word{at} ")).collect();
        let typed = typed_over(&before, &now);
        assert!(!typed.contains("word"), "{typed}");
        assert_eq!(typed.matches("mine").count(), 3000);
    }
}
