//! Board model submodule: `steps`.

use std::collections::{BTreeMap, BTreeSet};

use uuid::Uuid;

use crate::ui::edit::{seeded_draft, EditBuffer};
use crate::ui::tier::FocusedSurface;

use super::*;

/// The in-place add/rename step input in the task page's steps section (page-session only).
///
/// `rename` names the step being edited; `None` is an add (the buffer starts empty).
/// `refusal` is the line's own empty-text refusal (AC-13): painted on the line,
/// never the board status row, and cleared when the line closes or its buffer
/// changes.
#[derive(Debug, Clone)]
pub(in crate::ui::board) struct StepEditor {
    pub(in crate::ui::board) buffer: EditBuffer,
    pub(in crate::ui::board) rename: Option<Uuid>,
    /// Expanded capture has no durable step ids yet, so an existing staged row is addressed by
    /// its stable draft index until the capture saves.
    pub(in crate::ui::board) pending_index: Option<usize>,
    /// A task-page add row lands directly below this stored step (`ctrl+a` with a step
    /// selected); `None` appends. An id, not an index, so other writers cannot shift it.
    pub(in crate::ui::board) insert_after: Option<Uuid>,
    pub(in crate::ui::board) refusal: Option<String>,
}

/// An step-editor apply waiting for the app save boundary to confirm persistence
/// (AC-14). `step` + `text` name the mutation that must land before the line may
/// close — or, for Shift+Enter in add mode, reopen empty.
#[derive(Debug, Clone)]
pub(in crate::ui::board) struct StepEditorSave {
    pub(in crate::ui::board) step: Uuid,
    pub(in crate::ui::board) text: String,
    pub(in crate::ui::board) reopen: bool,
    /// Leave the task-edit session after this add lands (Shift+Enter on a new step).
    pub(in crate::ui::board) exit_editing: bool,
}

/// Page-session steps state for the task page, never persisted.
///
/// The step cursor lifecycle (spec: resolved decisions, amended 2026-08-22):
/// inactive when the page opens; a bare ↓ (re-)activates it on the first step —
/// including after an earlier ↑-deactivation, so activation is never one-shot;
/// ↑ from the first step deactivates it. While inactive ↑ scrolls the notes and
/// ↓ re-activates; a click on an step row moves the cursor onto that step
/// (AC-21). A task with no steps never activates a cursor.
#[derive(Debug, Clone, Default)]
pub(in crate::ui::board) struct StepsPageState {
    /// Highlighted stored step index; `None` = inactive or the trailing add target.
    pub(in crate::ui::board) cursor: Option<usize>,
    /// The trailing `+ step` target is selected instead of a stored step.
    pub(in crate::ui::board) add_selected: bool,
    /// Absolute content row of the steps label, recorded by the renderer so cursor
    /// movement can keep its selected step inside the shared viewport.
    pub(in crate::ui::board) content_start: std::cell::Cell<usize>,
    /// Step index visibly marked by the first press of the delete verb. Any intervening
    /// intent clears it; only the verb's second press removes.
    pub(in crate::ui::board) delete_mark: Option<usize>,
    /// The open in-place add/rename editor, if any.
    pub(in crate::ui::board) editor: Option<StepEditor>,
    /// Existing-step text staged by the task edit session. Leaving an inline rename parks its
    /// buffer here, so another field or step can receive the one terminal cursor without
    /// committing either change.
    pub(in crate::ui::board) drafts: BTreeMap<Uuid, EditBuffer>,
    /// Existing steps removed only when the enclosing task form saves. Esc drops this set.
    pub(in crate::ui::board) removals: BTreeSet<Uuid>,
    /// Capture-form steps staged until the create saves. Task pages persist adds immediately.
    pub(in crate::ui::board) pending_adds: Vec<String>,
    /// An editor apply the save boundary has not confirmed yet (AC-14). While it is
    /// set, the editor and its input mode are held exactly as the user left them.
    pub(in crate::ui::board) pending_save: Option<StepEditorSave>,
    /// Shared-content rows the last painted viewport showed (renderer-recorded).
    pub(in crate::ui::board) window_rows: std::cell::Cell<usize>,
    /// Wrapped row count for each stored step at the last painted width. The renderer records
    /// it so keyboard movement scrolls to the selected step's first wrapped row.
    pub(in crate::ui::board) row_counts: std::cell::RefCell<Vec<usize>>,
    /// Step text wrap width at the last paint, so a step added between paints can be
    /// measured before the renderer records its row count.
    pub(in crate::ui::board) text_width: std::cell::Cell<usize>,
}

impl StepsPageState {
    /// The steps' half of [`BoardForm::follow_task`]. A step whose rename or removal is staged
    /// keeps in `base` the text it had when that began. An unchanged rename draft shows the
    /// step's current text, and goes with a step another writer removed.
    pub(super) fn follow_task(&mut self, seen: &Task, task: &Task, base: &mut Task) {
        let text_in = |task: &Task, id: Uuid| {
            let step = task.steps.iter().find(|step| step.id == id);
            step.map(|step| step.text.clone())
        };
        self.removals.retain(|id| text_in(task, *id).is_some());
        self.drafts.retain(|id, draft| {
            text_in(task, *id).is_some()
                || text_in(seen, *id).is_none_or(|text| draft.value() != text)
        });
        for step in &mut base.steps {
            let Some(before) = text_in(seen, step.id).filter(|before| *before != step.text) else {
                continue;
            };
            let editing = self
                .editor
                .as_mut()
                .filter(|editor| editor.rename == Some(step.id))
                .map(|editor| &mut editor.buffer);
            let draft = editing.or_else(|| self.drafts.get_mut(&step.id));
            let renamed = draft
                .as_ref()
                .is_some_and(|draft| draft.value() != before && draft.value() != step.text);
            if renamed || self.removals.contains(&step.id) {
                step.text = before;
            } else if let Some(draft) = draft {
                *draft = seeded_draft(&step.text);
            }
        }
    }
}

/// Keep the selected step in the renderer-recorded shared content viewport.
pub(in crate::ui::board) fn steps_scroll_to_cursor(form: &mut BoardForm, cursor: usize) {
    let counts = form.steps.row_counts.borrow();
    let wrapped_before: usize = if counts.len() >= cursor {
        counts.iter().take(cursor).copied().sum()
    } else {
        cursor
    };
    drop(counts);
    steps_scroll_to_row(form, wrapped_before, 0);
}

/// Keep the steps row `wrapped_before` wrapped rows below the first step inside the
/// viewport. `added_rows` is content the last paint did not see yet (a new add row or
/// step), which raises the recorded scroll horizon by as much.
pub(in crate::ui::board) fn steps_scroll_to_row(
    form: &mut BoardForm,
    wrapped_before: usize,
    added_rows: usize,
) {
    let target = form
        .steps
        .content_start
        .get()
        .saturating_add(1)
        .saturating_add(wrapped_before);
    let rows = form.steps.window_rows.get().max(1);
    if target < form.notes_scroll {
        form.notes_scroll = target;
    } else if target >= form.notes_scroll.saturating_add(rows) {
        form.notes_scroll = target + 1 - rows;
    }
    form.notes_scroll = form
        .notes_scroll
        .min(form.notes_max_scroll.get().saturating_add(added_rows));
}

impl BoardModel {
    /// Release a held inline step editor once persistence has confirmed its mutation
    /// (AC-14's release side).
    ///
    /// Mirrors [`Self::finish_quick_add_save`]'s identity check: the touched step
    /// must be present carrying its new text in the synced tasks before the row may
    /// close, or reopen empty for Shift+Enter. The Cancel path syncs the rolled-back
    /// baseline first, where the added step is absent, so the line stays held for
    /// [`Self::end_save_recovery`] to unwind to page view instead. The editor and its input mode outlive the save
    /// call precisely because nothing but this confirmed landing releases them.
    pub(super) fn finish_step_editor_save(&mut self) {
        let Some(form) = self.form.as_ref().filter(|form| form.is_task()) else {
            return;
        };
        let Some(task_id) = form.task_id() else {
            return;
        };
        let Some(pending) = form.steps.pending_save.clone() else {
            return;
        };
        let landed = self.snapshot.tasks().iter().any(|task| {
            task.id == task_id
                && task
                    .steps
                    .iter()
                    .any(|step| step.id == pending.step && step.text == pending.text)
        });
        if !landed {
            return;
        }
        let form = self.form.as_mut().expect("task form checked above");
        form.steps.pending_save = None;
        if pending.exit_editing {
            form.editing = false;
            form.steps.editor = None;
            form.steps.add_selected = false;
            self.set_page(PageFocus::View);
        } else if pending.reopen {
            // The rapid-capture loop: the in-place row reopens empty for the next step, its
            // mode never having left it. A positioned row follows the step it just added, so
            // consecutive steps keep their typed order and the selector rides along.
            let anchored = form
                .steps
                .editor
                .as_ref()
                .is_some_and(|editor| editor.insert_after.is_some());
            form.steps.add_selected = false;
            form.steps.editor = Some(StepEditor {
                buffer: seeded_draft(""),
                rename: None,
                pending_index: None,
                insert_after: anchored.then_some(pending.step),
                refusal: None,
            });
            let new_index = self
                .snapshot
                .task(task_id)
                .and_then(|task| task.steps.iter().position(|step| step.id == pending.step));
            if let Some(index) = new_index.filter(|_| anchored) {
                form.steps.cursor = Some(index);
                // Measure the saved step at the last painted width, then keep the reopened
                // row below it in view; the next paint re-records the real heights.
                let width = form.steps.text_width.get();
                let rows = if width == 0 {
                    1
                } else {
                    crate::ui::edit::wrap_text_line_count(&pending.text, width).max(1)
                };
                let through_new: usize = {
                    let mut counts = form.steps.row_counts.borrow_mut();
                    if index <= counts.len() {
                        counts.insert(index, rows);
                    }
                    counts.iter().take(index + 1).sum()
                };
                steps_scroll_to_row(form, through_new, rows);
            }
        } else {
            form.steps.editor = None;
            form.steps.cursor = self
                .snapshot
                .task(task_id)
                .and_then(|task| task.steps.iter().position(|step| step.id == pending.step));
            form.steps.add_selected = false;
            self.set_page(PageFocus::View);
        }
        self.clear_message();
    }

    /// Park an existing-step draft before another task field becomes active. An empty new-step
    /// add is discarded so a click or Tab can leave it. A typed add stays on its row.
    pub(in crate::ui::board) fn park_rename_step_draft(&mut self) -> bool {
        if self.ui.base_mode() != BoardInputMode::EditStep {
            return true;
        }
        if self.empty_add_step_editor() {
            if let Some(form) = self.form.as_mut() {
                form.steps.editor = None;
            }

            let focus = match self.form.as_ref() {
                Some(form) if form.is_task() => PageFocus::View,
                Some(form) => PageFocus::from_form_parent(form),
                None => PageFocus::View,
            };
            self.set_page(focus);
            return true;
        }
        let Some(form) = self.form.as_mut() else {
            return false;
        };
        let Some(editor) = form.steps.editor.take() else {
            return true;
        };
        let Some(step_id) = editor.rename else {
            form.steps.editor = Some(editor);
            return false;
        };
        if !form.is_task() {
            form.steps.editor = Some(editor);
            return false;
        }
        form.steps.drafts.insert(step_id, editor.buffer);
        true
    }

    /// True when the inline add row is open and still empty after trim.
    pub fn empty_add_step_editor(&self) -> bool {
        self.ui.base_mode() == BoardInputMode::EditStep
            && self.form.as_ref().is_some_and(|form| {
                form.steps.editor.as_ref().is_some_and(|editor| {
                    editor.rename.is_none() && editor.buffer.value().trim().is_empty()
                })
            })
    }

    /// Copy the active existing-step buffer into the task session without releasing its row.
    /// The persistence boundary uses this for Shift+Enter so a failed save retains the editor.
    pub(in crate::ui::board) fn stage_active_rename_draft(&mut self) -> bool {
        let Some(form) = self.form.as_mut().filter(|form| form.is_task()) else {
            return false;
        };
        let Some(editor) = form.steps.editor.as_ref() else {
            return false;
        };
        let Some(step_id) = editor.rename else {
            return false;
        };
        form.steps.drafts.insert(step_id, editor.buffer.clone());
        true
    }

    /// Whether the active inline row is an existing-step draft owned by the task session.
    pub fn has_active_step_rename(&self) -> bool {
        self.ui.base_mode() == BoardInputMode::EditStep
            && self
                .form
                .as_ref()
                .and_then(|form| form.steps.editor.as_ref())
                .is_some_and(|editor| editor.rename.is_some())
    }

    /// Whether the task page's cursor rests on a stored (not removed, not the `+ step`
    /// row) step. Enter toggles that step instead of acting on the page.
    pub fn stored_step_selected(&self) -> bool {
        if self.focused_surface() != FocusedSurface::Task
            || !matches!(
                self.ui.base_mode(),
                BoardInputMode::TaskPage | BoardInputMode::EditStep
            )
        {
            return false;
        }
        let Some(form) = self.form.as_ref().filter(|form| form.is_task()) else {
            return false;
        };
        if form.steps.add_selected {
            return false;
        }
        let (Some(task_id), Some(index)) = (form.task_id(), form.steps.cursor) else {
            return false;
        };
        self.snapshot
            .task(task_id)
            .and_then(|task| task.steps.get(index))
            .is_some_and(|step| !form.steps.removals.contains(&step.id))
    }

    /// Test surface. Retained task-page viewport offset.
    pub fn page_scroll(&self) -> usize {
        self.form
            .as_ref()
            .map(|form| form.notes_scroll)
            .unwrap_or(0)
    }

    #[doc(hidden)]
    pub fn page_scroll_horizon(&self) -> usize {
        self.form
            .as_ref()
            .filter(|form| form.is_task())
            .map(|form| form.notes_max_scroll.get())
            .unwrap_or(0)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_page_scroll_horizon_for_test(&self, horizon: usize) {
        if let Some(form) = self.form.as_ref().filter(|form| form.is_task()) {
            form.notes_max_scroll.set(horizon);
        }
    }

    /// Test surface. Retained stored-step cursor, if active.
    pub fn step_cursor(&self) -> Option<usize> {
        self.form
            .as_ref()
            .filter(|form| form.is_task())
            .and_then(|form| form.steps.cursor)
    }
}
