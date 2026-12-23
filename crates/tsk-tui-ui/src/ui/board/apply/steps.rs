//! Task-page and capture-page step navigation and inline editor helpers.

use uuid::Uuid;

use crate::context::InvocationSnapshot;
use crate::domain::{DomainError, DomainState};
use crate::ui::capture::CaptureField;
use crate::ui::input::BoardIntent;
use crate::ui::tier::FocusedSurface;

use super::super::model::{steps_scroll_to_cursor, PageFocus};
use super::super::model::{BoardInputMode, BoardModel, IntentOutcome, StepEditor, StepEditorSave};
use super::*;

/// Move from the form's end fields into its existing-step group or trailing add target.
pub(super) fn select_step_from_tab(model: &mut BoardModel, forward: bool) {
    let target = model.form.as_ref().and_then(|form| {
        if !form.is_task()
            || !form.editing
            || (forward && form.focus != CaptureField::Notes)
            || (!forward && form.focus != CaptureField::Thread)
        {
            None
        } else {
            let task_id = form.task_id()?;
            let visible: Vec<usize> = model
                .snapshot
                .task(task_id)?
                .steps
                .iter()
                .enumerate()
                .filter(|(_, step)| !form.steps.removals.contains(&step.id))
                .map(|(source_index, _)| source_index)
                .collect();
            Some(if forward {
                visible.first().copied()
            } else {
                visible.last().copied()
            })
        }
    });
    let Some(target) = target else {
        return;
    };
    let Some(index) = target else {
        select_add_step(model);
        return;
    };
    let text = model.form.as_ref().and_then(|form| {
        form.task_id().and_then(|task_id| {
            model.snapshot.task(task_id).and_then(|task| {
                task.steps
                    .get(index)
                    .map(|step| (step.id, step.text.clone()))
            })
        })
    });
    if let Some((step_id, text)) = text {
        if let Some(form) = model.form.as_mut() {
            form.steps.cursor = Some(index);
            form.steps.add_selected = false;
            steps_scroll_to_cursor(form, index);
        }
        open_step_editor(model, &text, Some(step_id));
    }
}

/// Start a task-page Tab cycle on its first stored step, or its trailing add target when
/// the checklist is empty, without entering the task edit session.
pub(super) fn select_first_step_from_page(model: &mut BoardModel) -> bool {
    let count = model.form.as_ref().and_then(|form| {
        let task_id = form.task_id()?;
        model.snapshot.task(task_id).map(|task| task.steps.len())
    });
    let Some(count) = count else {
        return false;
    };
    if count == 0 {
        select_add_step(model);
    } else if let Some(form) = model.form.as_mut().filter(|form| form.is_task()) {
        form.steps.cursor = Some(0);
        form.steps.add_selected = false;
        steps_scroll_to_cursor(form, 0);
    }
    true
}

/// The page ring's last stop, where Shift+Tab wraps from its first: the PAPER TRAIL's last stop
/// (its heading, or its last record while expanded), else `+ step`.
pub(super) fn select_last_page_stop(model: &mut BoardModel) {
    if !super::super::block::enter_trail(model, false) {
        select_add_step(model);
    }
}

/// Move Tab within the PAPER TRAIL when one of its records is selected; `None` otherwise.
pub(super) fn trail_tab(
    model: &mut BoardModel,
    forward: bool,
) -> Option<super::super::block::PageTab> {
    match super::super::block::move_trail_tab(model, forward) {
        super::super::block::PageTab::NotHandled => None,
        moved => Some(moved),
    }
}

/// Cycle view-mode Tab through every stored step and then its trailing add target.
pub(super) fn move_step_with_tab(model: &mut BoardModel, forward: bool) -> bool {
    let state = model.form.as_ref().and_then(|form| {
        if !form.is_task() {
            return None;
        }
        let task_id = form.task_id()?;
        let count = model.snapshot.task(task_id)?.steps.len();
        Some((form.steps.cursor, form.steps.add_selected, count))
    });
    let Some((cursor, add_selected, count)) = state else {
        return false;
    };
    if add_selected {
        if count == 0 {
            return true;
        }
        let index = if forward { 0 } else { count - 1 };
        let form = model.form.as_mut().expect("task form remains open");
        form.steps.cursor = Some(index);
        form.steps.add_selected = false;
        steps_scroll_to_cursor(form, index);
        return true;
    }
    let Some(index) = cursor else {
        return false;
    };
    if (forward && index + 1 == count) || (!forward && index == 0) {
        select_add_step(model);
    } else {
        let next = if forward { index + 1 } else { index - 1 };
        let form = model.form.as_mut().expect("task form remains open");
        form.steps.cursor = Some(next);
        form.steps.add_selected = false;
        steps_scroll_to_cursor(form, next);
    }
    true
}

/// Move within stored task-edit steps without wrapping, opening the reached row inline.
pub(super) fn move_step_within_edit_group(model: &mut BoardModel, forward: bool) -> bool {
    let target = model.form.as_ref().and_then(|form| {
        if !form.is_task() || !form.editing {
            return None;
        }
        let index = form.steps.cursor?;
        let task_id = form.task_id()?;
        let task = model.snapshot.task(task_id)?;
        let visible: Vec<usize> = task
            .steps
            .iter()
            .enumerate()
            .filter(|(_, step)| !form.steps.removals.contains(&step.id))
            .map(|(source_index, _)| source_index)
            .collect();
        let position = visible
            .iter()
            .position(|source_index| *source_index == index)?;
        let target = if forward {
            *visible.get(position + 1)?
        } else {
            *visible.get(position.checked_sub(1)?)?
        };
        task.steps
            .get(target)
            .map(|step| (target, step.id, step.text.clone()))
    });
    let Some((target, step_id, text)) = target else {
        return false;
    };
    if let Some(form) = model.form.as_mut() {
        form.steps.cursor = Some(target);
        form.steps.add_selected = false;
        steps_scroll_to_cursor(form, target);
    }
    open_step_editor(model, &text, Some(step_id));
    true
}

pub(super) fn select_add_step(model: &mut BoardModel) {
    if let Some(form) = model.form.as_mut() {
        form.steps.cursor = None;
        form.steps.add_selected = true;
        let focus = if form.is_task() {
            PageFocus::View
        } else {
            PageFocus::CaptureSteps
        };
        model.set_page(focus);
    }
}

/// Expanded capture stages new steps locally, so its ring selects those rows without trying to
/// resolve task-backed step identities that do not exist until the capture is saved.
pub(super) fn select_first_capture_step_or_add(model: &mut BoardModel) {
    let count = model
        .form
        .as_ref()
        .filter(|form| !form.is_task())
        .map(|form| form.steps.pending_adds.len())
        .unwrap_or(0);
    if count == 0 {
        select_add_step(model);
    } else if let Some(form) = model.form.as_mut() {
        form.steps.cursor = Some(0);
        form.steps.add_selected = false;
        model.set_page(PageFocus::CaptureSteps);
    }
}

pub(super) fn select_last_capture_step(model: &mut BoardModel) -> bool {
    let count = model
        .form
        .as_ref()
        .filter(|form| !form.is_task())
        .map(|form| form.steps.pending_adds.len())
        .unwrap_or(0);
    let Some(index) = count.checked_sub(1) else {
        return false;
    };
    if let Some(form) = model.form.as_mut() {
        form.steps.cursor = Some(index);
        form.steps.add_selected = false;
        model.set_page(PageFocus::CaptureSteps);
    }
    true
}

/// Move among locally staged capture steps without wrapping. The caller handles the field at
/// either end of the group, matching task-page step traversal.
pub(super) fn move_capture_step_with_tab(model: &mut BoardModel, forward: bool) -> bool {
    let state = model.form.as_ref().and_then(|form| {
        (!form.is_task()).then_some((form.steps.cursor, form.steps.pending_adds.len()))
    });
    let Some((Some(index), count)) = state else {
        return false;
    };
    if forward && index + 1 == count {
        select_add_step(model);
        return true;
    }
    if !forward && index == 0 {
        return false;
    }
    let next = if forward { index + 1 } else { index - 1 };
    if let Some(form) = model.form.as_mut() {
        form.steps.cursor = Some(next);
        form.steps.add_selected = false;
        model.set_page(PageFocus::CaptureSteps);
    }
    true
}

pub(super) fn select_last_step_for_edit(model: &mut BoardModel) {
    let target = model.form.as_ref().and_then(|form| {
        let task = model
            .snapshot
            .tasks()
            .iter()
            .find(|task| Some(task.id) == form.task_id())?;
        task.steps
            .iter()
            .enumerate()
            .rev()
            .find(|(_, step)| !form.steps.removals.contains(&step.id))
            .map(|(source_index, step)| (source_index, step.id, step.text.clone()))
    });
    let Some((index, step_id, text)) = target else {
        model.focus_form_field(CaptureField::Notes);
        return;
    };
    if let Some(form) = model.form.as_mut() {
        form.steps.cursor = Some(index);
        form.steps.add_selected = false;
        steps_scroll_to_cursor(form, index);
    }
    open_step_editor(model, &text, Some(step_id));
}

/// Resolve the page's selected step to live task and step ids, declining a stale index after
/// a domain change. Task view and task edit sessions share this selection.
pub(super) fn selected_step(domain: &DomainState, model: &BoardModel) -> Option<(Uuid, Uuid)> {
    if model.focused_surface() != FocusedSurface::Task
        || !matches!(
            model.ui.base_mode(),
            BoardInputMode::TaskPage | BoardInputMode::EditStep
        )
    {
        return None;
    }
    let form = model.form.as_ref().filter(|form| form.is_task())?;
    if form.steps.add_selected {
        return None;
    }
    let task_id = form.task_id()?;
    let index = form.steps.cursor?;
    let step_id = domain.get(task_id)?.steps.get(index).map(|step| step.id)?;
    (!form.steps.removals.contains(&step_id)).then_some((task_id, step_id))
}

/// Outcome of routing the delete verb through the page's step cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PageStepDelete {
    /// The cursor is not active on the page: the verb is the task soft delete.
    NotApplicable,
    /// The edit session owns this removal until its final save.
    Staged,
    /// First view-mode press: the cursor's step is visibly marked; nothing was removed.
    Marked,
    /// Second view-mode press: the marked step was removed through the domain command.
    Removed,
}

/// Mark-then-confirm delete for the step under the page's cursor (AC-11). Any
/// intervening intent already cleared the mark in [`apply_intent`], so a mark found
/// here equal to the cursor's step can only be this verb's own first press.
pub(super) fn page_step_delete(
    domain: &mut DomainState,
    model: &mut BoardModel,
) -> Result<PageStepDelete, DomainError> {
    let Some((task_id, step_id)) = selected_step(domain, model) else {
        return Ok(PageStepDelete::NotApplicable);
    };
    let form = model
        .form
        .as_ref()
        .filter(|form| form.is_task())
        .expect("selected_step checked a task form");
    let index = form
        .steps
        .cursor
        .expect("selected_step checked an active cursor");
    if model.task_editing() {
        let task = domain
            .get(task_id)
            .expect("selected_step checked a live task");
        let form = model.form.as_mut().expect("task form checked above");
        form.steps.removals.insert(step_id);
        form.steps.drafts.remove(&step_id);
        form.steps.editor = None;
        form.steps.delete_mark = None;
        // Keep the selector on the nearest remaining stored row. Its source index remains
        // stable while the renderer filters staged removals, so it cannot point at the row
        // that just vanished or silently select a different draft.
        let remaining: Vec<usize> = task
            .steps
            .iter()
            .enumerate()
            .filter(|(_, step)| !form.steps.removals.contains(&step.id))
            .map(|(source_index, _)| source_index)
            .collect();
        form.steps.cursor = remaining
            .iter()
            .copied()
            .find(|source_index| *source_index >= index)
            .or_else(|| remaining.last().copied());
        form.steps.add_selected = false;
        if let Some(cursor) = form.steps.cursor {
            steps_scroll_to_cursor(form, cursor);
        }
        model.set_page(PageFocus::View);
        return Ok(PageStepDelete::Staged);
    }
    if form.steps.delete_mark != Some(index) {
        model
            .form
            .as_mut()
            .expect("task form checked above")
            .steps
            .delete_mark = Some(index);
        // AC-23: the footer's message slot carries the press-again hint for exactly
        // as long as the mark is armed — the removal press and every intervening
        // intent clear it with the mark. The verb's own modifier names the key, so
        model.set_message("press ctrl+x again to remove");
        return Ok(PageStepDelete::Marked);
    }
    domain.with_steps_undo(task_id, |domain| domain.remove_step(task_id, step_id))?;
    let len = domain
        .get(task_id)
        .map(|task| task.steps.len())
        .unwrap_or(0);
    let form = model
        .form
        .as_mut()
        .filter(|form| form.is_task())
        .expect("task form checked above");
    form.steps.delete_mark = None;
    if len == 0 {
        form.steps.cursor = None;
    } else {
        let cursor = form.steps.cursor.unwrap_or(0).min(len - 1);
        form.steps.cursor = Some(cursor);
        steps_scroll_to_cursor(form, cursor);
    }
    Ok(PageStepDelete::Removed)
}

/// Open an in-place step row seeded with `text`, renaming `step` when given and adding
/// a transient row when `None`.
pub(super) fn open_step_editor(model: &mut BoardModel, text: &str, rename: Option<Uuid>) {
    if let Some(form) = model.form.as_mut() {
        form.steps.add_selected = false;
        if form
            .steps
            .editor
            .as_ref()
            .is_some_and(|editor| editor.rename == rename)
        {
            model.set_page(PageFocus::Step);
            model.clear_message();
            return;
        }
        let buffer = rename
            .and_then(|step_id| form.steps.drafts.remove(&step_id))
            .unwrap_or_else(|| crate::ui::edit::seeded_draft(text));
        form.steps.editor = Some(StepEditor {
            buffer,
            rename,
            pending_index: None,
            insert_after: None,
            refusal: None,
        });
        model.set_page(PageFocus::Step);
        model.clear_message();
    }
}

/// Reopen the emptied existing step at `index` with the inline `text required` refusal.
///
/// A typed new-step row that is open when the session save is refused would lose its text if
/// the emptied step took its place, so it stays open and the status row says what is wrong.
pub(super) fn refuse_empty_step_rename(model: &mut BoardModel, index: usize, step_id: Uuid) {
    let typed_add_open = model.form.as_ref().is_some_and(|form| {
        form.steps.editor.as_ref().is_some_and(|editor| {
            editor.rename.is_none() && !editor.buffer.value().trim().is_empty()
        })
    });
    if typed_add_open {
        model.set_message(EMPTIED_STEP_REFUSAL);
        return;
    }
    if let Some(form) = model.form.as_mut() {
        form.steps.cursor = Some(index);
        steps_scroll_to_cursor(form, index);
    }
    open_step_editor(model, "", Some(step_id));
    if let Some(editor) = model
        .form
        .as_mut()
        .and_then(|form| form.steps.editor.as_mut())
    {
        editor.refusal = Some(STEP_TEXT_REQUIRED.to_string());
    }
}

/// Close the inline step editor back to page view, discarding its draft. Any pending editor
/// save goes with it: a closed row has nothing left for the save boundary to release (the only
/// path that can be here with one pending is a defensive direct
/// intent, never the keyboard).
pub(super) fn open_capture_pending_step_editor(model: &mut BoardModel, index: usize) {
    let text = model
        .form
        .as_ref()
        .filter(|form| !form.is_task())
        .and_then(|form| form.steps.pending_adds.get(index))
        .cloned();
    let Some(text) = text else {
        return;
    };
    if let Some(form) = model.form.as_mut() {
        form.steps.add_selected = false;
        form.steps.editor = Some(StepEditor {
            buffer: crate::ui::edit::seeded_draft(&text),
            rename: None,
            pending_index: Some(index),
            insert_after: None,
            refusal: None,
        });
        model.set_page(PageFocus::Step);
        model.clear_message();
    }
}

pub(super) fn close_step_editor(model: &mut BoardModel) {
    if let Some(form) = model.form.as_mut() {
        form.steps.pending_save = None;
        let renamed = form.steps.editor.take().and_then(|editor| editor.rename);
        let task = form.task_id().and_then(|id| model.snapshot.task(id));
        if let (Some(step), Some(task)) = (renamed, task) {
            form.reset_step_to_saved(step, task);
        }
    }
    model.set_page(PageFocus::View);
    model.clear_message();
}

/// What the inline step row paints when its draft is empty after trim: a short dim refusal
/// on the row itself, never the board status row.
const STEP_TEXT_REQUIRED: &str = "text required";

/// The status-row form of the same refusal, for when an open new-step row keeps the editor.
const EMPTIED_STEP_REFUSAL: &str = "a cleared step needs text";

/// Enter saves a new step and opens the next empty row. Shift+Enter saves it and
/// then the enclosing form (task session or expanded capture).
pub(super) fn confirm_add_step(
    domain: &mut DomainState,
    model: &mut BoardModel,
    snapshot: Option<&InvocationSnapshot>,
    save_session: bool,
) -> Result<IntentOutcome, DomainError> {
    if !save_session {
        return confirm_step_editor(domain, model, true, false);
    }
    if model.form.as_ref().is_some_and(|form| !form.is_task()) {
        let outcome = confirm_step_editor(domain, model, false, false)?;
        if model
            .form
            .as_ref()
            .is_some_and(|form| form.steps.editor.is_some())
        {
            return Ok(outcome);
        }
        return apply_intent(domain, model, BoardIntent::ConfirmEdit, snapshot);
    }
    let extra_step = model.form.as_ref().and_then(|form| {
        form.steps
            .editor
            .as_ref()
            .filter(|editor| editor.rename.is_none())
            .map(|editor| {
                (
                    editor.buffer.value().trim().to_string(),
                    editor.insert_after,
                )
            })
    });
    let Some((text, insert_after)) = extra_step.filter(|(text, _)| !text.is_empty()) else {
        return confirm_step_editor(domain, model, false, true);
    };
    confirm_edit(domain, model, Some((&text, insert_after)))
}

pub(super) fn stage_capture_step(
    model: &mut BoardModel,
    keep_open: bool,
) -> Result<IntentOutcome, DomainError> {
    let Some(form) = model.form.as_mut().filter(|form| !form.is_task()) else {
        return Ok(IntentOutcome::None);
    };
    let Some(editor) = form.steps.editor.as_ref() else {
        return Ok(IntentOutcome::None);
    };
    let text = editor.buffer.value().trim().to_string();
    let pending_index = editor.pending_index;
    if text.is_empty() {
        if let Some(editor) = form.steps.editor.as_mut() {
            editor.refusal = Some(STEP_TEXT_REQUIRED.to_string());
        }
        return Ok(IntentOutcome::None);
    }
    if let Some(index) = pending_index {
        if let Some(existing) = form.steps.pending_adds.get_mut(index) {
            *existing = text;
        }
    } else {
        form.steps.pending_adds.push(text);
    }
    if keep_open {
        form.steps.editor = Some(StepEditor {
            buffer: crate::ui::edit::seeded_draft(""),
            rename: None,
            pending_index: None,
            insert_after: None,
            refusal: None,
        });
        model.set_page(PageFocus::Step);
    } else {
        form.steps.editor = None;
        let focus = PageFocus::from_form_parent(form);
        model.set_page(focus);
    }
    Ok(IntentOutcome::None)
}

/// Persist a new-step editor draft through the domain command.
///
/// Existing-step editors are parked into the enclosing task session before this function is
/// reached. A successful add records the touched step on the page's pending-save slot and
/// leaves the line exactly as the user left it. Only the persistence boundary's confirmed
/// sync releases it, closing for Enter or reopening empty for Shift+Enter. A failed save
/// therefore holds the line behind SaveRecovery until Retry/Cancel resolve it.
///
/// An empty-after-trim draft is the line's own refusal (AC-13), painted on the line
/// and cleared when it closes or its buffer changes; it never reaches the board
/// message. Every other domain refusal — an step another actor removed — propagates
/// before anything is cleared, exactly as the task form's edit does.
pub(super) fn confirm_step_editor(
    domain: &mut DomainState,
    model: &mut BoardModel,
    keep_open: bool,
    exit_editing: bool,
) -> Result<IntentOutcome, DomainError> {
    if model.form.as_ref().is_some_and(|form| !form.is_task()) {
        return stage_capture_step(model, keep_open);
    }
    let Some(form) = model.form.as_ref().filter(|form| form.is_task()) else {
        return Ok(IntentOutcome::None);
    };
    let Some(task_id) = form.task_id() else {
        return Ok(IntentOutcome::None);
    };
    let Some(editor) = form.steps.editor.as_ref() else {
        return Ok(IntentOutcome::None);
    };
    let text = editor.buffer.value().to_string();
    debug_assert!(
        editor.rename.is_none(),
        "existing-step drafts are staged by the task session"
    );
    let index = editor
        .insert_after
        .and_then(|anchor| {
            domain
                .get(task_id)?
                .steps
                .iter()
                .position(|step| step.id == anchor)
        })
        .map_or(usize::MAX, |anchor| anchor + 1);
    let touched =
        match domain.with_steps_undo(task_id, |domain| domain.insert_step(task_id, &text, index)) {
            Ok(step) => step,
            Err(DomainError::EmptyStepText) => {
                if let Some(editor) = model
                    .form
                    .as_mut()
                    .and_then(|form| form.steps.editor.as_mut())
                {
                    editor.refusal = Some(STEP_TEXT_REQUIRED.to_string());
                }
                return Ok(IntentOutcome::None);
            }
            Err(other) => return Err(other),
        };
    let form = model.form.as_mut().expect("task form checked above");
    form.steps.pending_save = Some(StepEditorSave {
        step: touched,
        text: text.trim().to_string(),
        reopen: keep_open,
        exit_editing,
    });
    Ok(IntentOutcome::Persist)
}
