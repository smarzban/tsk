//! Task and capture form focus, dropdown, and edit arms.

use std::time::Duration;

use uuid::Uuid;

use crate::context::InvocationSnapshot;
use crate::domain::{
    normalize_thread, thread_refusal_message, DomainError, DomainState, Task, TaskEdit, ThreadError,
};
use crate::ui::capture::{CaptureField, TITLE_REQUIRED_MESSAGE};
use crate::ui::edit::{flatten_line_breaks, EditBuffer};
use crate::ui::input::BoardIntent;

use super::super::model::{steps_scroll_to_row, PageFocus};
use super::super::model::{BoardForm, BoardInputMode, BoardModel, IntentOutcome, TaskEditSave};
use super::*;

pub(super) fn apply_form_focus(
    model: &mut BoardModel,
    intent: BoardIntent,
) -> Result<ArmResult, DomainError> {
    match intent {
        BoardIntent::FormFocusNext => {
            if model.ui.base_mode() == BoardInputMode::EditStep {
                if model.park_rename_step_draft() {
                    model.set_page(PageFocus::View);
                    if !move_step_within_edit_group(model, true) {
                        select_add_step(model);
                    }
                }
            } else if matches!(
                model.ui.base_mode(),
                BoardInputMode::TaskPage | BoardInputMode::CapturePage
            ) {
                if model.capture_draft_open() {
                    if model
                        .form
                        .as_ref()
                        .is_some_and(|form| form.steps.add_selected)
                    {
                        model.focus_form_field(CaptureField::Assignee);
                    } else if !move_capture_step_with_tab(model, true) {
                        select_add_step(model);
                    }
                } else if model.task_editing() {
                    if model
                        .form
                        .as_ref()
                        .is_some_and(|form| form.steps.add_selected)
                    {
                        model.focus_form_field(CaptureField::Assignee);
                    } else if !move_step_within_edit_group(model, true) {
                        select_add_step(model);
                    }
                } else if let Some(trail) = trail_tab(model, true) {
                    // The PAPER TRAIL closes the ring: past its last record Tab wraps to the
                    // BLOCKED section, the first step, or `+ step`.
                    if matches!(trail, super::super::block::PageTab::LeaveBlock)
                        && !super::super::block::enter_block_ring(model, true)
                        && !select_first_step_from_page(model)
                    {
                        model.enter_page_field_focus();
                    }
                } else {
                    match super::super::block::move_block_tab(model, true) {
                        super::super::block::PageTab::Moved => {}
                        super::super::block::PageTab::LeaveBlock => {
                            if !select_first_step_from_page(model) {
                                model.enter_page_field_focus();
                            }
                        }
                        super::super::block::PageTab::NotHandled => {
                            let on_add = model
                                .form
                                .as_ref()
                                .is_some_and(|form| form.steps.add_selected);
                            let nothing_selected = model.form.as_ref().is_some_and(|form| {
                                form.steps.cursor.is_none() && !form.steps.add_selected
                            });
                            // `+ step` leads into the PAPER TRAIL's records. The ring leads with
                            // the BLOCKED section: from nothing, and after them it wraps.
                            if !(on_add && super::super::block::enter_trail(model, true))
                                && !((nothing_selected || on_add)
                                    && super::super::block::enter_block_ring(model, true))
                                && !move_step_with_tab(model, true)
                                && !select_first_step_from_page(model)
                            {
                                model.enter_page_field_focus();
                            }
                        }
                    }
                }
            } else if model.ui.base_mode() == BoardInputMode::EditNotes
                && model.form.as_ref().is_some_and(|form| form.is_task())
            {
                select_step_from_tab(model, true);
            } else if model.ui.base_mode() == BoardInputMode::EditNotes
                && model.capture_draft_open()
            {
                select_first_capture_step_or_add(model);
            } else if model.ui.base_mode() == BoardInputMode::EditScope
                && model.form.as_ref().is_some_and(|form| form.is_task())
            {
                model.focus_form_field(CaptureField::Title);
            } else if model.ui.base_mode() == BoardInputMode::EditAssignee && model.form.is_some() {
                let env = model.env_field_shown();
                model.focus_form_field(if env {
                    CaptureField::Env
                } else {
                    CaptureField::Base
                });
            } else if model.ui.base_mode() == BoardInputMode::SelectEnv && model.form.is_some() {
                model.focus_form_field(CaptureField::Base);
            } else if model.ui.base_mode() == BoardInputMode::SelectBase && model.form.is_some() {
                model.focus_form_field(CaptureField::Checkout);
            } else if model.ui.base_mode() == BoardInputMode::SelectCheckout && model.form.is_some()
            {
                model.focus_form_field(CaptureField::Due);
            } else if matches!(
                model.ui.base_mode(),
                BoardInputMode::SelectDue | BoardInputMode::EditDue
            ) && model.form.is_some()
            {
                model.focus_form_field(CaptureField::After);
            } else if model.ui.base_mode() == BoardInputMode::SelectAfter && model.form.is_some() {
                model.focus_form_field(CaptureField::Thread);
            } else if matches!(
                model.ui.base_mode(),
                BoardInputMode::SelectThread | BoardInputMode::EditThread
            ) && model.form.as_ref().is_some_and(|form| form.is_task())
            {
                model.focus_form_field(CaptureField::Scope);
            } else if model.form.is_some() && model.ui.base_mode() != BoardInputMode::FormDropdown {
                model.move_form_focus(true);
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::FormFocusPrev => {
            if model.ui.base_mode() == BoardInputMode::EditStep {
                if model.park_rename_step_draft() {
                    model.set_page(PageFocus::View);
                    if !move_step_within_edit_group(model, false) {
                        model.focus_form_field(CaptureField::Notes);
                    }
                }
                return Ok(ArmResult::Handled(IntentOutcome::None));
            } else if matches!(
                model.ui.base_mode(),
                BoardInputMode::TaskPage | BoardInputMode::CapturePage
            ) {
                if model.capture_draft_open() {
                    if model
                        .form
                        .as_ref()
                        .is_some_and(|form| form.steps.add_selected)
                    {
                        if !select_last_capture_step(model) {
                            model.focus_form_field(CaptureField::Notes);
                        }
                    } else if !move_capture_step_with_tab(model, false) {
                        model.focus_form_field(CaptureField::Notes);
                    }
                } else if model.task_editing() {
                    if model
                        .form
                        .as_ref()
                        .is_some_and(|form| form.steps.add_selected)
                    {
                        select_last_step_for_edit(model);
                    } else if !move_step_within_edit_group(model, false) {
                        model.focus_form_field(CaptureField::Notes);
                    }
                } else if let Some(trail) = trail_tab(model, false) {
                    // Shift+Tab from the newest record climbs back to `+ step`.
                    if matches!(trail, super::super::block::PageTab::LeaveBlock) {
                        select_add_step(model);
                    }
                } else {
                    match super::super::block::move_block_tab(model, false) {
                        super::super::block::PageTab::Moved => {}
                        // Shift+Tab before the top line wraps to the ring's last stop.
                        super::super::block::PageTab::LeaveBlock => select_last_page_stop(model),
                        super::super::block::PageTab::NotHandled
                            if super::super::block::page_ring_open(model)
                                && model.form.as_ref().is_some_and(|form| {
                                    form.steps.cursor.is_none() && !form.steps.add_selected
                                }) =>
                        {
                            // Nothing selected yet (most pages open so): the last stop.
                            select_last_page_stop(model);
                        }
                        super::super::block::PageTab::NotHandled => {
                            let no_steps = model
                                .form
                                .as_ref()
                                .and_then(|form| form.task_id())
                                .and_then(|id| model.snapshot.task(id))
                                .is_some_and(|task| task.steps.is_empty());
                            let first_step = model.form.as_ref().is_some_and(|form| {
                                (form.steps.cursor == Some(0) && !form.steps.add_selected)
                                    || (form.steps.add_selected && no_steps)
                            });
                            // Shift+Tab from the first step (or `+ step` with none) climbs back
                            // into the section.
                            let climbed =
                                first_step && super::super::block::enter_block_ring(model, false);
                            if !(climbed || move_step_with_tab(model, false)) {
                                model.enter_page_field_focus();
                            }
                        }
                    }
                }
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if model.ui.base_mode() == BoardInputMode::EditTitle
                && model.form.as_ref().is_some_and(|form| form.is_task())
            {
                model.focus_form_field(CaptureField::Scope);
            } else if matches!(
                model.ui.base_mode(),
                BoardInputMode::SelectThread | BoardInputMode::EditThread
            ) && model.form.is_some()
            {
                model.focus_form_field(CaptureField::After);
            } else if model.ui.base_mode() == BoardInputMode::SelectAfter && model.form.is_some() {
                model.focus_form_field(CaptureField::Due);
            } else if matches!(
                model.ui.base_mode(),
                BoardInputMode::SelectDue | BoardInputMode::EditDue
            ) && model.form.is_some()
            {
                model.focus_form_field(CaptureField::Checkout);
            } else if model.ui.base_mode() == BoardInputMode::SelectCheckout && model.form.is_some()
            {
                model.focus_form_field(CaptureField::Base);
            } else if model.ui.base_mode() == BoardInputMode::SelectBase && model.form.is_some() {
                let env = model.env_field_shown();
                model.focus_form_field(if env {
                    CaptureField::Env
                } else {
                    CaptureField::Assignee
                });
            } else if model.ui.base_mode() == BoardInputMode::SelectEnv && model.form.is_some() {
                model.focus_form_field(CaptureField::Assignee);
            } else if model.ui.base_mode() == BoardInputMode::EditScope
                && model.form.as_ref().is_some_and(|form| form.is_task())
            {
                model.focus_form_field(CaptureField::Thread);
            } else if model.ui.base_mode() == BoardInputMode::EditAssignee && model.form.is_some() {
                select_add_step(model);
            } else if model.form.is_some() && model.ui.base_mode() != BoardInputMode::FormDropdown {
                model.move_form_focus(false);
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::FocusFormCursor(field, row, column) => {
            let cursor = model.form.as_ref().and_then(|form| {
                let (draft, width) = match field {
                    CaptureField::Title => (&form.title, form.title_wrap_width.get()),
                    CaptureField::Notes => (&form.notes, form.notes_width.get()),
                    _ => return None,
                };
                crate::ui::edit::wrap_text(draft.value(), width.max(1))
                    .get(row)
                    .map(|row| row.cursor_at(column))
            });
            model.focus_form_field(field);
            let focused = matches!(
                (field, model.ui.base_mode()),
                (CaptureField::Title, BoardInputMode::EditTitle)
                    | (CaptureField::Notes, BoardInputMode::EditNotes)
            );
            if let Some(cursor) = cursor.filter(|_| focused) {
                edit_draft(model, |draft| draft.set_cursor(cursor));
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::FocusFormField(field) => {
            model.focus_form_field(field);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ToggleThreadEditing => {
            model.toggle_thread_editing();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ToggleDueEditing => {
            model.toggle_due_editing();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::FormAssigneeNext | BoardIntent::FormAssigneePrev => {
            model.cycle_form_assignee(matches!(intent, BoardIntent::FormAssigneeNext));
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::FormCycleScope => {
            if model
                .form
                .as_ref()
                .is_some_and(|form| form.focus == CaptureField::Scope)
                && model.ui.base_mode() != BoardInputMode::FormDropdown
            {
                model.cycle_form_scope();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::OpenFormDropdown(field) => {
            model.open_form_dropdown(field);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::FormDropdownNext => {
            model.move_form_dropdown(true);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::FormDropdownPrev => {
            model.move_form_dropdown(false);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ConfirmFormDropdown => {
            if model.ui.base_mode() == BoardInputMode::FormDropdown {
                model.close_form_dropdown(true);
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::CancelFormDropdown => {
            if model.ui.base_mode() == BoardInputMode::FormDropdown {
                model.close_form_dropdown(false);
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::SelectFormDropdownOption(index) => {
            model.select_form_dropdown_option(index);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }

        other => Ok(ArmResult::Unhandled(other)),
    }
}

pub(super) fn apply_form_edit(
    domain: &mut DomainState,
    model: &mut BoardModel,
    intent: BoardIntent,
    snapshot: Option<&InvocationSnapshot>,
) -> Result<ArmResult, DomainError> {
    match intent {
        BoardIntent::BeginAddStep | BoardIntent::BeginAppendStep => {
            model.close_popup();
            // Ctrl+A and the trailing target both open the independent add row from a task
            // page or an expanded capture. Park a rename first, so Ctrl+A never drops an
            // existing staged rename while replacing its cursor with the add row.
            // A selected stored step anchors the row: the new step lands directly below it.
            // A click on the trailing `+ step` row means the end of the list.
            let anchor = (intent == BoardIntent::BeginAddStep)
                .then(|| selected_step(domain, model).map(|(_, step_id)| step_id))
                .flatten();
            if model.form.is_some() && model.park_rename_step_draft() {
                open_step_editor(model, "", None);
                if let Some(editor) = model
                    .form
                    .as_mut()
                    .filter(|form| form.is_task())
                    .and_then(|form| form.steps.editor.as_mut())
                    .filter(|editor| editor.rename.is_none())
                {
                    editor.insert_after = anchor;
                }
                // Keep the new row, painted directly below its anchor, inside the viewport.
                let anchor_index = anchor.and_then(|anchor| {
                    let task = domain.get(model.form.as_ref()?.task_id()?)?;
                    task.steps.iter().position(|step| step.id == anchor)
                });
                if let (Some(index), Some(form)) = (anchor_index, model.form.as_mut()) {
                    let rows_through_anchor =
                        form.steps.row_counts.borrow().iter().take(index + 1).sum();
                    steps_scroll_to_row(form, rows_through_anchor, 1);
                }
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        // ctrl+e on a Projects view row edits that project's title.
        BoardIntent::BeginEditTitle
            if model.projects_overview() && model.ui.base_mode() == BoardInputMode::Normal =>
        {
            model.begin_project_title_edit();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::BeginEditTitle | BoardIntent::BeginEditNotes | BoardIntent::BeginEditScope => {
            model.close_popup();
            model.clear_marks();
            // Ctrl+E on the BLOCKED section: the heading edits why, on and needs in the
            // block card; one of your replies opens the reply box on it.
            if intent == BoardIntent::BeginEditTitle
                && model.ui.base_mode() == BoardInputMode::TaskPage
            {
                if let Some(task) = super::super::block::heading_selected_task(model) {
                    super::super::block::open_block_edit_card(model, &task);
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                }
                if let Some((index, text)) = super::super::block::selected_own_reply(model) {
                    super::super::block::begin_reply(model, &text, Some(index));
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                }
                if super::super::block::agent_reply_selected(model) {
                    model.set_message("agent replies cannot be edited");
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                }
            }
            // Ctrl+E on an already-open inline row keeps that row focused. Field traversal is
            // explicit through Tab or clicks, so this never discards or redirects its draft.
            if intent == BoardIntent::BeginEditTitle
                && model.ui.base_mode() == BoardInputMode::EditStep
            {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let focus = match intent {
                BoardIntent::BeginEditTitle => CaptureField::Title,
                BoardIntent::BeginEditNotes => CaptureField::Notes,
                BoardIntent::BeginEditScope => CaptureField::Scope,
                _ => unreachable!("matched task-form entry intent"),
            };
            // Ctrl+E on a selected step begins the whole task edit session and opens that
            // row's in-place editor, including when the selection was made in task view.
            if intent == BoardIntent::BeginEditTitle {
                if let Some((task_id, step_id)) = selected_step(domain, model) {
                    let text = domain.get(task_id).and_then(|task| {
                        task.steps
                            .iter()
                            .find(|step| step.id == step_id)
                            .map(|step| step.text.clone())
                    });
                    if let Some(text) = text {
                        if let Some(form) = model.form.as_mut().filter(|form| form.is_task()) {
                            form.editing = true;
                        }
                        open_step_editor(model, &text, Some(step_id));
                        return Ok(ArmResult::Handled(IntentOutcome::None));
                    }
                }
            }
            // The page already open: move focus into the asked field, keep every draft, and
            // transfer input ownership before the editor can accept a key.
            if model.form.as_ref().is_some_and(BoardForm::is_task) {
                enter_task_stage(model);
                model.focus_form_field(focus);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if let Some(id) = model.selected_id() {
                if let Some(task) = domain.get(id) {
                    // One immutable id and three independent drafts are captured at open.
                    // `sync_from_domain` deliberately never writes this form, so background
                    // refresh can reanchor selection without redirecting its later save.
                    let mut form = BoardForm::task(
                        task,
                        model.this_repo.as_deref(),
                        model.snapshot.tasks(),
                        focus,
                        model.snapshot.archived_projects(),
                        &model.agent_names,
                    );
                    // A direct board edit is a real edit session too, so its confirmed task
                    // page keeps step interaction available after the field saves.
                    form.editing = true;
                    let focus = PageFocus::from_form_parent(&form);
                    model.form = Some(form);
                    model.set_page(focus);
                    enter_task_stage(model);
                    model.clear_message();
                }
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::EditInsert(c) => {
            edit_draft(model, |draft| draft.insert_char(c));
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::EditInsertText(text) => {
            // Title, Thread, and Due stay one line in either form; Notes preserves pasted line
            // breaks. The step editor is one line by construction, so it flattens like Title.
            let single_line = model.ui.project_title_edit().is_some()
                || model.ui.base_mode() == BoardInputMode::EditStep
                || model.input_mode() == BoardInputMode::BlockCard
                || (model.ui.base_mode() != BoardInputMode::EditReply
                    && model.form.as_ref().is_some_and(|form| {
                        matches!(
                            form.focus,
                            CaptureField::Title | CaptureField::Thread | CaptureField::Due
                        )
                    }));
            edit_draft(model, |draft| {
                if single_line {
                    draft.insert_text(&flatten_line_breaks(&text));
                } else {
                    draft.insert_text(&text);
                }
            });
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::EditInsertLineBreak => {
            if model.ui.base_mode() == BoardInputMode::EditReply
                || model
                    .form
                    .as_ref()
                    .is_some_and(|form| form.focus == CaptureField::Notes)
            {
                edit_draft(model, |draft| draft.insert_char('\n'));
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::EditBackspace => {
            edit_draft(model, EditBuffer::backspace);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::EditDeleteForward => {
            edit_draft(model, EditBuffer::delete_forward);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::EditMoveLeft => {
            edit_draft(model, EditBuffer::move_left);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::EditMoveRight => {
            edit_draft(model, EditBuffer::move_right);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::EditMoveUp | BoardIntent::EditMoveDown => {
            // Vertical movement wraps at the painted notes width the renderer
            // recorded; until a frame has been drawn (width 0) it stays inert.
            let delta: isize = if matches!(intent, BoardIntent::EditMoveDown) {
                1
            } else {
                -1
            };
            let reply = super::super::block::active_reply(model)
                .filter(|_| model.ui.base_mode() == BoardInputMode::EditReply)
                .and_then(|(_, editor)| {
                    crate::ui::edit::wrapped_vertical_move(
                        &editor.buffer,
                        editor.width.get(),
                        delta,
                    )
                });
            let target = reply.or_else(|| {
                model
                    .form
                    .as_ref()
                    .filter(|form| {
                        form.focus == CaptureField::Notes
                            && model.ui.base_mode() == BoardInputMode::EditNotes
                    })
                    .and_then(|form| {
                        crate::ui::edit::wrapped_vertical_move(
                            &form.notes,
                            form.notes_width.get(),
                            delta,
                        )
                    })
            });
            if let Some(target) = target {
                edit_draft(model, |draft| draft.set_cursor(target));
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::EditMoveLineStart => {
            edit_draft(model, EditBuffer::move_line_start);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::EditMoveLineEnd => {
            edit_draft(model, EditBuffer::move_line_end);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::EditMoveWordLeft => {
            edit_draft(model, EditBuffer::move_word_left);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::EditMoveWordRight => {
            edit_draft(model, EditBuffer::move_word_right);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::EditDeleteWordLeft => {
            edit_draft(model, EditBuffer::delete_word_left);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::EditDeleteWordRight => {
            edit_draft(model, EditBuffer::delete_word_right);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::EditDeleteToLineStart => {
            edit_draft(model, EditBuffer::delete_to_line_start);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::EditDeleteToLineEnd => {
            edit_draft(model, EditBuffer::delete_to_line_end);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ShiftEnterAsCtrlJ => {
            model.set_ephemeral_message(SHIFT_ENTER_AS_CTRL_J_HINT, Duration::from_secs(5));
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::CancelEdit => {
            // AC-45: Esc leaves the read-only archived focus, which hides that project's
            // tasks again. Nothing else on the board is open in that state.
            if model.focus_is_archived() && model.ui.base_mode() == BoardInputMode::Normal {
                model.leave_archived_focus();
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // The reply box cancels to page view (or the board), its draft discarded.
            if model.ui.base_mode() == BoardInputMode::EditReply {
                if super::super::block::active_reply(model)
                    .is_some_and(|(_, editor)| editor.pending.is_none())
                {
                    super::super::block::cancel_reply(model);
                }
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // The inline step editor cancels to page view: draft discarded, no mutation,
            // and the page's step cursor state stays intact.
            if model.ui.base_mode() == BoardInputMode::EditStep && model.form.is_some() {
                let capture = model.form.as_ref().is_some_and(|form| !form.is_task());
                close_step_editor(model);
                if capture {
                    if let Some(form) = model.form.as_ref() {
                        let focus = PageFocus::from_form_parent(form);
                        model.set_page(focus);
                    }
                }
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // Field edit on the task page: Esc cancels the field being edited (its draft
            // resets to the saved value) and steps back to view mode. Drafts on other
            // fields survive; the second Esc closes the page.
            if matches!(
                model.ui.base_mode(),
                BoardInputMode::EditTitle
                    | BoardInputMode::EditNotes
                    | BoardInputMode::SelectThread
                    | BoardInputMode::EditThread
                    | BoardInputMode::SelectDue
                    | BoardInputMode::EditDue
                    | BoardInputMode::EditScope
                    | BoardInputMode::EditAssignee
                    | BoardInputMode::SelectBase
                    | BoardInputMode::SelectCheckout
                    | BoardInputMode::SelectEnv
                    | BoardInputMode::SelectAfter
            ) && model.form.as_ref().is_some_and(BoardForm::is_task)
            {
                let field = model
                    .form
                    .as_ref()
                    .map(|form| form.focus)
                    .unwrap_or(CaptureField::Title);
                let saved = model
                    .form
                    .as_ref()
                    .and_then(|form| form.task_id())
                    .and_then(|id| model.snapshot.task(id))
                    .cloned();
                if let (Some(form), Some(task)) = (model.form.as_mut(), saved) {
                    form.reset_field_to_saved(field, &task);
                }
                model.set_page(PageFocus::View);
                model.clear_message();
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // Esc from an expanded capture returns to its retained quick-add line. Keep the
            // complete form as a stash so Tab can restore its notes and scope.
            if model.quick_add.is_some() && model.form.as_ref().is_some_and(|form| !form.is_task())
            {
                model.ui.set_quick_add();
                model.clear_message();
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // All other complete forms discard as before. Dropdown Esc has its own intent.
            if model.form.take().is_some() {
                if model.quick_add.is_some() {
                    model.ui.set_quick_add();
                } else {
                    model.ui.set_board();
                }
                model.clear_message();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ConfirmEditNext => {
            // Shift+Enter on an existing step, or on a typed new step, commits the complete
            // task edit session. Keep the active row allocated until persistence confirms.
            if model.ui.base_mode() == BoardInputMode::EditStep {
                if model.stage_active_rename_draft() {
                    let outcome = confirm_edit(domain, model, None)?;
                    model.sync_from_domain(domain);
                    return Ok(ArmResult::Handled(outcome));
                }
                return (confirm_add_step(domain, model, snapshot, true)).map(ArmResult::Handled);
            }
            (apply_intent(domain, model, BoardIntent::ConfirmEdit, snapshot))
                .map(ArmResult::Handled)
        }
        BoardIntent::ConfirmEdit => {
            if model.ui.base_mode() == BoardInputMode::EditStep {
                // Plain Enter parks an existing-step rename. New-step adds save and open the
                // next empty row, including an empty draft which stays on the line as a refusal.
                if model.has_active_step_rename() {
                    if model.park_rename_step_draft() {
                        model.set_page(PageFocus::View);
                    }
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                }
                return (confirm_add_step(domain, model, snapshot, false)).map(ArmResult::Handled);
            }
            if model.form.as_ref().is_some_and(|form| !form.is_task()) {
                // Capture keeps its immutable invocation snapshot in the shared form. Without
                // it there is nothing to save against, so the draft remains visible and intact.
                let form = model.form.as_ref().expect("capture form checked above");
                let Some(snap) = form.snapshot().cloned() else {
                    model.set_message("capture context unavailable; press Esc and try again");
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                };
                let title = form.title.value().to_string();
                let notes =
                    (!form.notes.value().trim().is_empty()).then(|| form.notes.value().to_string());
                let scope_override = Some(form.scope.clone());
                let thread = match normalize_optional_thread(form.thread.value()) {
                    Ok(thread) => thread,
                    Err(error) => {
                        if let Some(form) = model.form.as_mut() {
                            form.thread_refusal = Some(thread_refusal_message(error));
                        }
                        return Ok(ArmResult::Handled(IntentOutcome::None));
                    }
                };
                let assignee = form.assignee.clone();
                let env = form.env.clone();
                let base = form.base.clone();
                let checkout = form.checkout;
                let due = match form_due(form.due.value()) {
                    Ok(due) => due,
                    Err(message) => {
                        refuse_form_due(model, message);
                        return Ok(ArmResult::Handled(IntentOutcome::None));
                    }
                };
                let after = form.after.clone();
                let after_ids = form.after_ids.clone();
                let checked = domain.check_new_after(&after);
                if let Err(error) = checked.and_then(|()| domain.check_after_ids(None, &after_ids))
                {
                    model.set_message(error.to_string());
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                }
                let pending_adds = form.steps.pending_adds.clone();
                return (match crate::capture::capture_save_configured(
                    domain,
                    None,
                    &snap,
                    title,
                    notes,
                    scope_override,
                    thread,
                    assignee,
                    env,
                    base,
                    checkout,
                    due,
                    &model.linked_branches,
                ) {
                    Ok(id) => {
                        domain.set_after_on_create(id, &after)?;
                        domain.set_after_ids_on_create(id, &after_ids)?;
                        for text in &pending_adds {
                            domain.add_step(id, text)?;
                        }
                        let expanded_quick_add = model.quick_add.is_some();
                        if expanded_quick_add {
                            // The app save boundary still owns this create. Retain the expanded
                            // form until it succeeds so recovery Cancel can return to a complete
                            // quick-add stash instead of an edit mode with no form.
                            model.begin_quick_add_save(id, false);
                        } else {
                            model.ui.set_board();
                            model.clear_message();
                        }
                        Ok(IntentOutcome::Persist)
                    }
                    Err(crate::capture::CaptureError::Domain(DomainError::EmptyTitle)) => {
                        model.set_message(TITLE_REQUIRED_MESSAGE);
                        Ok(IntentOutcome::None)
                    }
                    Err(error) => {
                        model.set_message(error.to_string());
                        Ok(IntentOutcome::None)
                    }
                })
                .map(ArmResult::Handled);
            }
            let outcome = confirm_edit(domain, model, None)?;
            model.sync_from_domain(domain);
            Ok(ArmResult::Handled(outcome))
        }

        other => Ok(ArmResult::Unhandled(other)),
    }
}

pub(super) fn edit_draft(model: &mut BoardModel, operation: impl FnOnce(&mut EditBuffer)) {
    // The project title editor owns input over the picker and the Projects view. Any edit
    // takes a refusal it painted down, and drops a save still waiting on a cancelled retry.
    if let Some(edit) = model.ui.project_title_edit_mut() {
        operation(&mut edit.buffer);
        edit.pending = None;
        model.clear_message();
        return;
    }
    if model.ui.base_mode() == BoardInputMode::FormDropdown {
        return;
    }
    // The steps step editor owns the keyboard in its mode: its draft is the page
    // form's steps editor buffer, not the task form's title/notes fields. Any
    // edit-draft intent takes the line's refusal down (AC-13) — including a cursor
    // move that changes no text — the same lifetime quick-add's message follows.
    if model.ui.base_mode() == BoardInputMode::EditStep {
        if let Some(editor) = model
            .form
            .as_mut()
            .and_then(|form| form.steps.editor.as_mut())
        {
            editor.refusal = None;
            operation(&mut editor.buffer);
        }
        return;
    }
    if model.input_mode() == BoardInputMode::BlockCard {
        if let Some(buffer) = model
            .block_card_mut()
            .and_then(|card| card.focused_buffer_mut())
        {
            operation(buffer);
        }
        return;
    }
    if model.ui.base_mode() == BoardInputMode::EditReply {
        if let Some(buffer) = super::super::block::reply_buffer_mut(model) {
            operation(buffer);
        }
        return;
    }
    let Some(form) = model.form.as_mut() else {
        return;
    };
    form.manual_page_scroll = false;
    match form.focus {
        CaptureField::Title => operation(&mut form.title),
        CaptureField::Notes => operation(&mut form.notes),
        CaptureField::Thread => {
            form.thread_refusal = None;
            operation(&mut form.thread);
        }
        CaptureField::Due => {
            form.due_refusal = None;
            operation(&mut form.due);
        }
        CaptureField::Scope
        | CaptureField::Assignee
        | CaptureField::Env
        | CaptureField::Base
        | CaptureField::Checkout
        | CaptureField::After => {}
    }
}

pub(super) fn normalize_optional_thread(value: &str) -> Result<Option<String>, ThreadError> {
    let value = value.trim();
    if value.is_empty() {
        Ok(None)
    } else {
        normalize_thread(value).map(Some)
    }
}

/// The form's due draft as a stored day: empty clears it, and a day that is not a real
/// `YYYY-MM-DD` refuses with the wording the quick-add `!d` token uses.
pub(super) fn form_due(value: &str) -> Result<Option<String>, String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    crate::domain::parse_due(value)
        .map(Some)
        .map_err(|error| format!("due {value}: {error}"))
}

/// Refuse a save on its bad due day: the Due editor opens with the refusal under it, and the
/// form and its edit session stay as they were.
pub(super) fn refuse_form_due(model: &mut BoardModel, message: String) {
    model.focus_form_field(CaptureField::Due);
    if model.ui.base_mode() == BoardInputMode::SelectDue {
        model.toggle_due_editing();
    }
    if model.ui.base_mode() == BoardInputMode::EditDue {
        if let Some(form) = model.form.as_mut() {
            form.due_refusal = Some(message);
        }
    } else {
        // A typed step draft that cannot be parked keeps its row: say it on the status row.
        model.set_message(message);
    }
}

/// The task as a page save would leave it, and what stands in the way.
struct PageSave {
    edit: TaskEdit,
    /// What the user and another writer both changed, by the name the page gives it.
    conflicts: Vec<&'static str>,
    /// Steps the user renamed and another writer removed.
    removed_steps: Vec<Uuid>,
}

/// Work out what the page changes on `now`, the task as it is stored: the fields whose draft
/// differs from the value the page showed when the user changed it (`seen`). `Err` when the
/// thread or the due day is not one; its editor says why.
fn page_save(form: &BoardForm, seen: &Task, now: &Task) -> Result<PageSave, PageSaveRefusal> {
    let mut conflicts = Vec::new();
    let title = form.field_differs(CaptureField::Title, seen).then(|| {
        let title = form.title.value().trim().to_string();
        changed(title, &seen.title, &now.title, "title", &mut conflicts)
    });
    let notes = form.field_differs(CaptureField::Notes, seen).then(|| {
        let notes = form.notes.value();
        let notes = (!notes.trim().is_empty()).then(|| notes.to_string());
        changed(notes, &seen.notes, &now.notes, "notes", &mut conflicts)
    });
    let scope = form.scope.clone();
    let scope = changed(scope, &seen.scope, &now.scope, "project", &mut conflicts);
    let thread = if form.field_differs(CaptureField::Thread, seen) {
        let thread = normalize_optional_thread(form.thread.value())
            .map_err(|error| PageSaveRefusal::Thread(thread_refusal_message(error)))?;
        changed(thread, &seen.thread, &now.thread, "thread", &mut conflicts)
    } else {
        None
    };
    let assignee = form.assignee.clone();
    let assignee = changed(
        assignee,
        &seen.assigned(),
        &now.assigned(),
        "assignee",
        &mut conflicts,
    );
    let base = changed(
        form.base.clone(),
        &seen.base,
        &now.base,
        "base",
        &mut conflicts,
    );
    let checkout = changed(
        form.checkout,
        &seen.checkout,
        &now.checkout,
        "checkout",
        &mut conflicts,
    );
    let due = if form.field_differs(CaptureField::Due, seen) {
        let due = form_due(form.due.value()).map_err(PageSaveRefusal::Due)?;
        changed(due, &seen.due, &now.due, "due", &mut conflicts)
    } else {
        None
    };
    // The list as the domain keeps it, so the landing check compares like with like.
    let (after, after_ids) = changed(
        (
            crate::domain::dedupe_after(&form.after),
            form.after_ids.clone(),
        ),
        &(seen.after.clone(), seen.after_ids.clone()),
        &(now.after.clone(), now.after_ids.clone()),
        "after",
        &mut conflicts,
    )
    .unzip();

    let text_in = |task: &Task, id: Uuid| {
        let step = task.steps.iter().find(|step| step.id == id);
        step.map(|step| step.text.clone())
    };
    // One line on the status row, however many steps.
    let mut step_conflicts = Vec::new();
    let mut removed_steps = Vec::new();
    let mut step_renames = Vec::new();
    for (id, draft) in &form.steps.drafts {
        if form.steps.removals.contains(id) {
            continue;
        }
        let Some(current) = text_in(now, *id) else {
            removed_steps.push(*id);
            continue;
        };
        let text = draft.value().trim().to_string();
        let before = text_in(seen, *id).unwrap_or_else(|| current.clone());
        if let Some(text) = changed(text, &before, &current, "a step", &mut step_conflicts) {
            step_renames.push((*id, text));
        }
    }
    let mut step_removals = Vec::new();
    for id in &form.steps.removals {
        // One already gone needs no removing.
        if let Some(current) = text_in(now, *id) {
            if text_in(seen, *id).is_some_and(|before| before != current) {
                step_conflicts.push("a step");
            }
            step_removals.push(*id);
        }
    }
    conflicts.extend(step_conflicts.first());
    Ok(PageSave {
        edit: TaskEdit {
            title: title.flatten(),
            notes: notes.flatten(),
            scope,
            thread,
            assignee,
            base,
            checkout,
            due,
            after,
            after_ids,
            step_renames,
            step_removals,
            ..TaskEdit::default()
        },
        conflicts,
        removed_steps,
    })
}

/// `draft` when the user changed the field and the task does not already hold it, noting a
/// conflict under `name` when another writer changed it too.
fn changed<T: PartialEq>(
    draft: T,
    seen: &T,
    now: &T,
    name: &'static str,
    conflicts: &mut Vec<&'static str>,
) -> Option<T> {
    if draft == *seen || draft == *now {
        return None;
    }
    if seen != now {
        conflicts.push(name);
    }
    Some(draft)
}

/// A field the page cannot save as typed, with the words its editor shows.
enum PageSaveRefusal {
    Thread(String),
    Due(String),
}

/// A rename has no step left to go on: another writer removed it. Its row is gone already.
const RENAMED_STEP_REMOVED: &str =
    "a step you renamed was removed elsewhere · shift+Enter saves the rest";

/// Let go of the renames of `removed` steps, and of the editor on one.
fn drop_removed_steps(model: &mut BoardModel, removed: &[Uuid]) {
    let Some(form) = model.form.as_mut() else {
        return;
    };
    for id in removed {
        form.steps.drafts.remove(id);
    }
    let editing_one = form
        .steps
        .editor
        .as_ref()
        .and_then(|editor| editor.rename)
        .is_some_and(|id| removed.contains(&id));
    if editing_one {
        form.steps.editor = None;
        model.set_page(PageFocus::View);
    }
}

/// The status row's line for fields both sides changed, and for a renamed step that went with
/// them: its row is gone, so this is the one time it is said.
fn conflict_message(conflicts: &[&str], renamed_step_gone: bool) -> String {
    let fields = match conflicts {
        [rest @ .., last] if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        fields => fields.concat(),
    };
    if renamed_step_gone {
        return format!(
            "{fields} changed, a renamed step removed elsewhere · shift+Enter saves yours"
        );
    }
    format!("{fields} changed elsewhere · shift+Enter again saves yours · esc keeps theirs")
}

pub(super) fn confirm_edit(
    domain: &mut DomainState,
    model: &mut BoardModel,
    extra_step: Option<(&str, Option<Uuid>)>,
) -> Result<IntentOutcome, DomainError> {
    // The task bound at open, not `model.selected_id()`: refresh may move the visible pin, but
    // it never changes the form's immutable id or any of its drafts.
    let Some(form) = model.form.as_ref().filter(|form| form.is_task()) else {
        return Ok(IntentOutcome::None);
    };
    let id = form.task_id().expect("task form has immutable id");
    let task = domain.get(id).ok_or(DomainError::UnknownId(id))?.clone();
    // `DomainState::edit_task` does not reject a soft-deleted task itself. Refuse before
    // touching the form so its bound-task and draft-recovery guarantees remain intact.
    if task.soft_deleted {
        return Err(DomainError::SoftDeleted(id));
    }
    let seen = form.task_snapshot.as_deref().unwrap_or(&task);
    let PageSave {
        mut edit,
        conflicts,
        removed_steps,
    } = match page_save(form, seen, &task) {
        Ok(save) => save,
        Err(PageSaveRefusal::Thread(message)) => {
            if let Some(form) = model.form.as_mut() {
                form.thread_refusal = Some(message);
            }
            return Ok(IntentOutcome::None);
        }
        Err(PageSaveRefusal::Due(message)) => {
            refuse_form_due(model, message);
            return Ok(IntentOutcome::None);
        }
    };
    // An existing step emptied in this session is refused the way a new empty step is: on
    // its own row, with its editor open, never by a status-row message beside a blank row.
    let emptied = task.steps.iter().enumerate().find(|(_, step)| {
        edit.step_renames
            .iter()
            .any(|(step_id, text)| *step_id == step.id && text.is_empty())
    });
    if let Some((index, step)) = emptied {
        refuse_empty_step_rename(model, index, step.id);
        return Ok(IntentOutcome::None);
    }
    if !removed_steps.is_empty() {
        drop_removed_steps(model, &removed_steps);
        if conflicts.is_empty() {
            model.set_message(RENAMED_STEP_REMOVED);
            return Ok(IntentOutcome::None);
        }
    }
    // Both sides changed one field: neither is dropped. The page stays as it is.
    if !conflicts.is_empty() {
        model.set_message(conflict_message(&conflicts, !removed_steps.is_empty()));
        // The user has seen it said: saving again puts their version over the one stored now.
        // A change after this one is a new conflict.
        if let Some(form) = model.form.as_mut() {
            form.start_from(&task);
        }
        return Ok(IntentOutcome::None);
    }
    let selected_step = model
        .form
        .as_ref()
        .and_then(|form| form.steps.cursor)
        .and_then(|source_index| task.steps.get(source_index))
        .map(|step| step.id);
    // Only a change to the base or the project makes the pair worth checking, as they will be
    // saved together.
    if edit.base.is_some() || edit.scope.is_some() {
        let scope = edit.scope.as_ref().unwrap_or(&task.scope);
        if let Some(branch) = edit.base.as_ref().unwrap_or(&task.base) {
            let checked = model
                .linked_branches
                .check(domain, scope, task.env.as_ref(), branch);
            if let Err(message) = checked {
                model.set_message(message);
                return Ok(IntentOutcome::None);
            }
        }
    }

    // Refused before anything changes: the draft stays for another choice.
    if let Some(after) = &edit.after {
        let ids = edit.after_ids.as_deref().unwrap_or_default();
        let checked = domain.check_after(id, after);
        if let Err(error) = checked.and_then(|()| domain.check_after_ids(Some(id), ids)) {
            model.set_message(error.to_string());
            return Ok(IntentOutcome::None);
        }
    }

    if let Some((text, insert_after)) = extra_step {
        edit.step_adds.push(text.trim().to_string());
        edit.step_adds_after = insert_after;
    }
    // The full page session changes under one revision, then the app persists exactly once.
    // A chained `edit` plus `rename_step` sequence would advance the merge base after each
    // draft and make the store correctly refuse the later revision as a conflicting writer.
    // A session that changed nothing records nothing, and still closes once its save returns.
    if !edit.is_empty() {
        // Only the steps part of the save is undoable.
        domain.with_steps_undo(id, |domain| domain.edit_task(id, &edit))?;
    }

    // Retain the complete form and mode until the persistence boundary confirms this exact
    // task-session save. A failed save can then Retry or Cancel without orphaning drafts.
    model.task_edit_save = Some(TaskEditSave {
        id,
        edit,
        selected_step,
    });
    Ok(IntentOutcome::Persist)
}

// ---------------------------------------------------------------------------
// Steps step cursor, verbs, and one-line editor (T-3)
// ---------------------------------------------------------------------------
