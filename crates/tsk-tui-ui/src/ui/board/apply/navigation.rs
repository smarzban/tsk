//! List navigation, groups, stage, help, and layered-close arms.

use std::path::PathBuf;
use std::time::Instant;

use crate::domain::{DomainError, DomainState};
use crate::scope::paths_equivalent;
use crate::ui::capture::CaptureField;
use crate::ui::edit::{delete_last_word, flatten_line_breaks};
use crate::ui::input::{BoardIntent, MarkDirection};
use crate::ui::queue::{NavTab, ARCHIVED_HEADER_ROW_ID, INBOX_HEADER_ROW_ID};
use crate::ui::tier::{FocusedSurface, WideStage};

use super::super::commands::CommandSurface;
use super::super::model::{steps_scroll_to_cursor, InlineInput, PageFocus};
use super::super::model::{
    BoardForm, BoardInputMode, BoardModel, IntentOutcome, ProjectScopeOption, ProjectsView,
    DIRTY_TASK_SWITCH_REFUSAL,
};
use super::*;

pub(super) fn apply_list_navigation(
    domain: &mut DomainState,
    model: &mut BoardModel,
    intent: BoardIntent,
) -> Result<ArmResult, DomainError> {
    match intent {
        BoardIntent::SelectNext => {
            // The projects index is keyboard-navigable in place: its rows are project
            // rows, never tasks, so the pin stays untouched while the cursor moves.
            if model.nav_tab() == NavTab::Projects
                && matches!(model.projects_view, ProjectsView::Overview)
            {
                model.move_projects_cursor(true);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.select_next();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::SelectPrev => {
            if model.nav_tab() == NavTab::Projects
                && matches!(model.projects_view, ProjectsView::Overview)
            {
                model.move_projects_cursor(false);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.select_prev();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ToggleMarkMode => {
            if !model.mark_mode_active() && !model.task_list_owns_input() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // Shift+M on a sub-header marks that whole group as one set, whether or not
            // multi-select is already on.
            if model.task_list_owns_input() && model.group_header_selected() {
                if let Some(header_id) = model.selection_id {
                    model.mark_group(header_id);
                }
                model.clear_message();
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.toggle_mark_mode();
            model.clear_message();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::MarkToggle => {
            if !model.task_list_owns_input() || !model.mark_mode_active() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.toggle_selected_mark();
            model.clear_message();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::MarkToggleAt(idx) => {
            if !model.task_list_owns_input() || !model.mark_mode_active() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if model.select_index(idx) {
                model.toggle_selected_mark();
                model.gesture.last_row_click = None;
                model.clear_message();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::MarkExtend(direction) => {
            if !model.task_list_owns_input() || !model.mark_mode_active() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.mark_selected();
            match direction {
                MarkDirection::Up => model.select_prev(),
                MarkDirection::Down => model.select_next(),
            };
            model.clear_message();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::MarkClear => {
            model.clear_marks();
            model.clear_message();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::SelectIndex(idx) => {
            if !model.select_index(idx) {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // A row click also expands that row's peek; a second click on the same row
            // inside the double-click window opens the task page instead.
            if let Some(id) = model.selected_id() {
                let now = Instant::now();
                let is_double = model.gesture.last_row_click.is_some_and(|(at, last)| {
                    last == id && now.duration_since(at) <= ROW_DOUBLE_CLICK_WINDOW
                });
                if is_double {
                    model.gesture.last_row_click = None;
                    open_full_task_page(domain, model, id);
                } else {
                    model.gesture.last_row_click = Some((now, id));
                    if model.detail_open == Some(id) {
                        model.detail_open = None;
                    } else {
                        model.detail_open = Some(id);
                    }
                }
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::FocusBoardAndSelectIndex(idx) => {
            if !model.select_index(idx) {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // A row click opens or retargets the task beside the board, with board focus.
            // A second click on the same row inside the double-click window opens the
            // full task page.
            model.detail_open = None;
            if matches!(model.wide_stage, WideStage::FullBoard | WideStage::Rail) {
                model.wide_stage = WideStage::Split;
            }
            if let Some(id) = model.selected_id() {
                let now = Instant::now();
                let is_double = model.gesture.last_row_click.is_some_and(|(at, last)| {
                    last == id && now.duration_since(at) <= ROW_DOUBLE_CLICK_WINDOW
                });
                if is_double {
                    model.gesture.last_row_click = None;
                    open_full_task_page(domain, model, id);
                } else {
                    model.gesture.last_row_click = Some((now, id));
                }
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::GoToRow(id) => {
            if let Some(index) = model.visible_ids().position(id) {
                model.select_index(index);
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        // Whoever has the boards of all Homes answers these. On one board they mean nothing.
        BoardIntent::PressHomeRow(..)
        | BoardIntent::PressHomeProject(..)
        | BoardIntent::UndoDeleteIn(_)
        | BoardIntent::OpenSyncCardOf(_) => Ok(ArmResult::Handled(IntentOutcome::None)),
        BoardIntent::ListScrollTo(offset) => {
            if model.focused_surface() != FocusedSurface::Board {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.set_list_scroll(offset);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        other => Ok(ArmResult::Unhandled(other)),
    }
}

pub(super) fn apply_groups_and_rows(
    model: &mut BoardModel,
    intent: BoardIntent,
) -> Result<ArmResult, DomainError> {
    match intent {
        BoardIntent::SelectProjectRow(index) => {
            // Mouse route onto an index row: a click selects it (the status row then names
            // its path), a second click inside the ordinary index view opens the project in
            // slot 2. In the live Rail preview, a row click is deliberately only a focus
            // transfer back to the index, so it cannot unexpectedly leave the projects tab.
            let Some(row) = model.project_rows().into_iter().nth(index) else {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            let path = PathBuf::from(row.path);
            if model.projects_preview_active() && model.wide_stage == WideStage::Rail {
                let previous = model.projects_selected;
                let changing_project = model.selected_project_row().is_some_and(|current| {
                    !paths_equivalent(&current.path, &path.to_string_lossy())
                });
                if changing_project
                    && model
                        .right_seat()
                        .is_some_and(|right| right.has_unsaved_work())
                {
                    model.set_message(DIRTY_TASK_SWITCH_REFUSAL);
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                }
                model.projects_selected = index;
                if !model.bind_project_preview() {
                    model.projects_selected = previous;
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                }
                model.clear_project_preview_ephemeral_state();
                model.wide_stage = WideStage::Split;
                model.gesture.last_project_row_click = None;
                model.clear_message();
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let previous = model.projects_selected;
            let preview_active = model.projects_preview_active();
            if preview_active
                && model
                    .right_seat()
                    .is_some_and(|right| right.has_unsaved_work())
                && model.selected_project_row().is_some_and(|current| {
                    !paths_equivalent(&current.path, &path.to_string_lossy())
                })
            {
                model.set_message(DIRTY_TASK_SWITCH_REFUSAL);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.projects_selected = index;
            if preview_active && !model.bind_project_preview() {
                model.projects_selected = previous;
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.clear_message();
            let now = Instant::now();
            let is_double =
                model
                    .gesture
                    .last_project_row_click
                    .as_ref()
                    .is_some_and(|(at, last)| {
                        *last == path && now.duration_since(*at) <= ROW_DOUBLE_CLICK_WINDOW
                    });
            if is_double {
                model.gesture.last_project_row_click = None;
                if model
                    .right_seat()
                    .is_some_and(|right| right.has_unsaved_work())
                {
                    model.set_message(DIRTY_TASK_SWITCH_REFUSAL);
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                }
                model.set_board_scope(ProjectScopeOption::Project(path));
            } else {
                model.gesture.last_project_row_click = Some((now, path));
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::FoldGroup => {
            if !model.task_list_owns_input() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let previous_visible = model.visible_ids();
            match model.fold_cursor_group() {
                Some(target) => {
                    model.clear_marks();
                    model.select_row(target);
                    model.reanchor_selection(Some(target), &previous_visible);
                    model.clear_message();
                }
                None => model.set_message("nothing to fold here"),
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::FoldAllGroups => {
            if !model.task_list_owns_input() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let previous_visible = model.visible_ids();
            let previous = model.selection_id;
            if model.toggle_all_folds() {
                model.clear_marks();
                // A row the fold hid hands the selection to its own group's header.
                let hidden_into = previous
                    .filter(|id| !model.visible_ids().contains(id))
                    .and_then(|id| model.fold_landing(id));
                model.reanchor_selection(hidden_into.or(previous), &previous_visible);
                model.clear_message();
            } else {
                model.set_message("nothing to fold here");
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ToggleMessages => {
            if !model.task_list_owns_input() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // Rows keep their place and marks: only the lines under them come and go.
            if model.toggle_messages_hidden() {
                model.set_message("agent messages hidden");
            } else {
                model.set_message("agent messages shown");
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ClickHeader(header_id) => {
            // One click only selects the header. A double-click opens what it names; a
            // header that opens nothing (inbox, archived, `no thread`, the desk on the desk)
            // folds or unfolds instead.
            let target = model.group_header_target(header_id);
            if crate::ui::queue::is_group_header_id(header_id) && target.is_none() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let now = Instant::now();
            let is_double = model
                .gesture
                .last_group_header_click
                .is_some_and(|(at, last)| {
                    last == header_id && now.duration_since(at) <= ROW_DOUBLE_CLICK_WINDOW
                });
            let previous_visible = model.visible_ids();
            model.select_row(header_id);
            model.reanchor_selection(Some(header_id), &previous_visible);
            if !is_double {
                model.gesture.last_group_header_click = Some((now, header_id));
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.gesture.last_group_header_click = None;
            if let Some(target) = target.filter(|target| model.group_target_opens(target)) {
                return (open_group_target(model, target)).map(ArmResult::Handled);
            }
            let Some(folded) = model.selected_header_folded() else {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            let previous_visible = model.visible_ids();
            if model.set_selected_header_folded(!folded) {
                model.clear_marks();
                model.reanchor_selection(Some(header_id), &previous_visible);
                model.clear_message();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::FoldHeader | BoardIntent::UnfoldHeader => {
            if !model.task_list_owns_input() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let previous_visible = model.visible_ids();
            let header = model.selection_id;
            if model.set_selected_header_folded(intent == BoardIntent::FoldHeader) {
                model.clear_marks();
                model.reanchor_selection(header, &previous_visible);
                model.clear_message();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::OpenGroupTarget(target) => {
            (open_group_target(model, target)).map(ArmResult::Handled)
        }
        BoardIntent::OpenGroupPicker | BoardIntent::OpenSortPicker => {
            // The Projects view sorts its rows; it has no grouping.
            let owner = model.task_list_owns_input()
                || (intent == BoardIntent::OpenSortPicker && model.projects_index_owns_input());
            if model.ui.project_picker().is_some() || model.ui.recovery.is_some() || !owner {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.close_command_surface();
            model.close_popup();
            model.close_help();
            if matches!(intent, BoardIntent::OpenGroupPicker) {
                model.open_group_picker();
            } else {
                model.open_sort_picker();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::SwitchListPickerTab(forward) => {
            // The waiting-on picker has no tabs: `←`/`→` cycle its choices.
            if !model.switch_list_picker_tab(None, forward)
                && model.list_picker_kind() == Some(crate::ui::board::ListPickerKind::WaitingOn)
            {
                model.move_list_picker(forward);
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        // The app-level save-recovery boundary handles these while unresolved.
        other => Ok(ArmResult::Unhandled(other)),
    }
}

pub(super) fn apply_stage_and_help(
    domain: &mut DomainState,
    model: &mut BoardModel,
    intent: BoardIntent,
) -> Result<ArmResult, DomainError> {
    match intent {
        BoardIntent::StageRight => {
            stage_right(domain, model);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::StageLeft => {
            stage_left(model);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::OpenTaskPage => {
            // The projects index: Enter opens the selected project in slot 2. Index
            // rows are navigation; the task-page surface never opens from them.
            if model.nav_tab() == NavTab::Projects
                && matches!(model.projects_view, ProjectsView::Overview)
            {
                if let Some(row) = model.selected_project_row() {
                    if model
                        .right_seat()
                        .is_some_and(|right| right.has_unsaved_work())
                    {
                        model.set_message(DIRTY_TASK_SWITCH_REFUSAL);
                        return Ok(ArmResult::Handled(IntentOutcome::None));
                    }
                    model.set_board_scope(ProjectScopeOption::Project(PathBuf::from(row.path)));
                    model.clear_message();
                }
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // Headers are chrome, never a task. Enter on a group sub-header opens the
            // group's board; on the inbox or archived header it does nothing (←/→ fold).
            if model.archived_header_selected() || model.inbox_header_selected() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if let Some(target) = model
                .selection_id
                .and_then(|id| model.group_header_target(id))
            {
                return (open_group_target(model, target)).map(ArmResult::Handled);
            }
            // A capture's staged rows have no domain task identity. Their page owns Enter, so
            // it must never fall through to the board selection hidden behind the draft.
            if model.capture_draft_open() && model.ui.base_mode() == BoardInputMode::CapturePage {
                if model
                    .form
                    .as_ref()
                    .is_some_and(|form| form.steps.add_selected)
                {
                    open_step_editor(model, "", None);
                } else if let Some(index) = model.form.as_ref().and_then(|form| form.steps.cursor) {
                    open_capture_pending_step_editor(model, index);
                }
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // Enter never opens inline step editing. A selected step remains selected in either
            // page state; Ctrl+E is the deliberate route into its editor.
            if selected_step(domain, model).is_some() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if model
                .form
                .as_ref()
                .is_some_and(|form| form.steps.add_selected)
            {
                open_step_editor(model, "", None);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if model.form.as_ref().is_some_and(BoardForm::is_task) {
                // Enter beside the rail opens the full page; on the full page (or the
                // single-pane page) it toggles the page shut, as it always has.
                if model.focused_surface() == FocusedSurface::Board
                    || model.wide_stage == WideStage::Rail
                {
                    let Some(id) = model.selected_id() else {
                        return Ok(ArmResult::Handled(IntentOutcome::None));
                    };
                    open_full_task_page(domain, model, id);
                } else {
                    leave_task_page(model);
                }
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let Some(id) = model.selected_id() else {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            open_full_task_page(domain, model, id);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::SelectStep(index) => {
            // Existing steps belong to the enclosing task draft. Parking a rename before
            // selecting another row permits several step edits before one final Shift+Enter.
            // New-step add remains a focused save-and-next line and cannot be abandoned by a
            // row click.
            let editing = model.task_editing();
            if editing && !model.park_rename_step_draft() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let selected = model
                .form
                .as_ref()
                .filter(|form| form.is_task())
                .and_then(|form| {
                    form.task_id()
                        .map(|task_id| (task_id, &form.steps.removals))
                })
                .and_then(|(task_id, removals)| {
                    domain.get(task_id).and_then(|task| {
                        task.steps
                            .iter()
                            .enumerate()
                            .filter(|(_, step)| !removals.contains(&step.id))
                            .nth(index)
                            .map(|(source_index, step)| (source_index, step.id, step.text.clone()))
                    })
                });
            if let Some((source_index, step_id, text)) = selected {
                if let Some(form) = model.form.as_mut() {
                    form.steps.cursor = Some(source_index);
                    form.steps.add_selected = false;
                    steps_scroll_to_cursor(form, source_index);
                }
                if editing {
                    open_step_editor(model, &text, Some(step_id));
                }
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::PageScrollTo(offset) => {
            if model.focused_surface() != FocusedSurface::Task && !model.expanded_capture_open() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if let Some(form) = model.form.as_mut() {
                if matches!(
                    model.ui.base_mode(),
                    BoardInputMode::TaskPage
                        | BoardInputMode::EditStep
                        | BoardInputMode::EditTitle
                        | BoardInputMode::EditNotes
                        | BoardInputMode::EditScope
                        | BoardInputMode::EditThread
                        | BoardInputMode::SelectThread
                        | BoardInputMode::EditDue
                        | BoardInputMode::SelectDue
                ) {
                    form.manual_page_scroll = true;
                    let horizon = form.notes_max_scroll.get();
                    form.notes_scroll = offset.min(horizon);
                }
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::PageWheelScrollUp | BoardIntent::PageWheelScrollDown => {
            if model.focused_surface() != FocusedSurface::Task && !model.expanded_capture_open() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if let Some(form) = model.form.as_mut() {
                if matches!(
                    model.ui.base_mode(),
                    BoardInputMode::TaskPage
                        | BoardInputMode::EditStep
                        | BoardInputMode::EditTitle
                        | BoardInputMode::EditNotes
                        | BoardInputMode::EditScope
                        | BoardInputMode::EditThread
                        | BoardInputMode::SelectThread
                        | BoardInputMode::EditDue
                        | BoardInputMode::SelectDue
                ) {
                    form.manual_page_scroll = true;
                    let horizon = form.notes_max_scroll.get();
                    form.notes_scroll = match intent {
                        BoardIntent::PageWheelScrollUp => form.notes_scroll.saturating_sub(1),
                        BoardIntent::PageWheelScrollDown => {
                            form.notes_scroll.saturating_add(1).min(horizon)
                        }
                        _ => unreachable!("wheel intents matched above"),
                    };
                }
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::PageScrollUp => {
            if model.focused_surface() != FocusedSurface::Task {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // A fresh add is independent of the surrounding task edit session, so it may be
            // open directly from task view. It has no rename draft to park: keep its cursor
            // alive and scroll the same shared body that task view uses.
            if model.ui.base_mode() == BoardInputMode::EditStep && !model.park_rename_step_draft() {
                if let Some(form) = model.form.as_mut() {
                    form.notes_scroll = form.notes_scroll.saturating_sub(1);
                }
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if model.task_editing() {
                model.set_page(PageFocus::View);
                if model
                    .form
                    .as_ref()
                    .is_some_and(|form| form.steps.add_selected)
                {
                    select_last_step_for_edit(model);
                } else if !move_step_within_edit_group(model, false) {
                    model.focus_form_field(CaptureField::Notes);
                }
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if let Some(form) = model.form.as_mut().filter(|form| form.is_task()) {
                if model.ui.base_mode() == BoardInputMode::TaskPage {
                    // Keyboard arrows own an active step cursor before they move the
                    // shared stream. Wheel intents above remain the explicit reading
                    // route, so an active cursor does not become inert just because
                    // notes overflow (AC-18, AC-26).
                    match form.steps.cursor {
                        Some(0) => form.steps.cursor = None,
                        Some(index) => {
                            let cursor = index - 1;
                            form.steps.cursor = Some(cursor);
                            steps_scroll_to_cursor(form, cursor);
                        }
                        None => form.notes_scroll = form.notes_scroll.saturating_sub(1),
                    }
                }
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::PageScrollDown => {
            if model.focused_surface() != FocusedSurface::Task {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // See Up above. This must precede `task_editing()`, because Ctrl+A and the trailing
            // add target also open a fresh editor directly from task view.
            if model.ui.base_mode() == BoardInputMode::EditStep && !model.park_rename_step_draft() {
                if let Some(form) = model.form.as_mut() {
                    let horizon = form.notes_max_scroll.get();
                    form.notes_scroll = form.notes_scroll.saturating_add(1).min(horizon);
                }
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if model.task_editing() {
                model.set_page(PageFocus::View);
                if !model
                    .form
                    .as_ref()
                    .is_some_and(|form| form.steps.add_selected)
                {
                    let _ = move_step_within_edit_group(model, true);
                }
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if let Some(form) = model.form.as_mut().filter(|form| form.is_task()) {
                if model.ui.base_mode() == BoardInputMode::TaskPage {
                    let steps = form
                        .task_id()
                        .and_then(|id| domain.get(id))
                        .map(|task| task.steps.len())
                        .unwrap_or(0);
                    match form.steps.cursor {
                        Some(index) if steps > 0 => {
                            let cursor = (index + 1).min(steps - 1);
                            form.steps.cursor = Some(cursor);
                            steps_scroll_to_cursor(form, cursor);
                        }
                        None if steps > 0 && !form.steps.add_selected => {
                            form.steps.cursor = Some(0);
                            steps_scroll_to_cursor(form, 0);
                        }
                        _ => {
                            let horizon = form.notes_max_scroll.get();
                            form.notes_scroll = form.notes_scroll.saturating_add(1).min(horizon);
                        }
                    }
                }
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::PeekDetail => {
            let Some(id) = model.selected_id() else {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            model.detail_open = Some(id);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::CollapseDetail => {
            model.detail_open = None;
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ToggleDoneDrawer => {
            model.clear_marks();
            let previous_visible = model.visible_ids();
            let previous = model.selection_id;
            model.drawer_open = !model.drawer_open;
            model.reanchor_selection(previous, &previous_visible);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ToggleArchivedGroup => {
            // Flip that one group and select its header. The drawer is already open,
            // because the header only paints inside it.
            model.clear_marks();
            let previous_visible = model.visible_ids();
            model.toggle_archived_collapsed();
            model.select_archived_header();
            model.reanchor_selection(Some(ARCHIVED_HEADER_ROW_ID), &previous_visible);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ToggleInboxGroup => {
            model.clear_marks();
            let previous_visible = model.visible_ids();
            model.toggle_inbox_collapsed();
            model.select_inbox_header();
            model.reanchor_selection(Some(INBOX_HEADER_ROW_ID), &previous_visible);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::OpenHelp => {
            let active_mode = model.input_mode();
            model.close_command_surface();
            if !matches!(
                active_mode,
                BoardInputMode::ProjectPicker | BoardInputMode::LaunchCard
            ) {
                model.close_popup();
            }
            model.ui.open_help();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::HelpQueryInsert(character) => {
            if let Some(help) = model.ui.help_mut() {
                help.query.push(character);
                help.scroll = 0;
                help.max_scroll.set(usize::MAX);
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::HelpQueryInsertText(text) => {
            if let Some(help) = model.ui.help_mut() {
                help.query.push_str(&flatten_line_breaks(&text));
                help.scroll = 0;
                help.max_scroll.set(usize::MAX);
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::HelpQueryBackspace | BoardIntent::HelpQueryDeleteWord => {
            if let Some(help) = model.ui.help_mut() {
                if intent == BoardIntent::HelpQueryDeleteWord {
                    delete_last_word(&mut help.query);
                } else {
                    help.query.pop();
                }
                help.scroll = 0;
                help.max_scroll.set(usize::MAX);
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::CloseHelp => {
            model.close_help();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::HelpScrollUp | BoardIntent::HelpScrollDown => {
            let Some(help) = model.ui.help_mut() else {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            // The painter records the wrapped-row horizon for the last frame. Source catalog
            // rows are not a valid second bound because one description may occupy several
            // screen rows at compact widths.
            let horizon = help.max_scroll.get();
            help.scroll = match intent {
                BoardIntent::HelpScrollUp => help.scroll.saturating_sub(1),
                _ => help.scroll.saturating_add(1).min(horizon),
            };
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::CloseLayer => {
            if model.clear_marks() {
                model.clear_message();
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // Progressive close: transient surface (palette/help/dropdown) →
            // open detail → quit. SaveRecovery is not dismissible here; the save-recovery
            // gate owns Retry/Cancel.
            // A clean parked edit is not a visible layer. Check root before resetting it;
            // the application boundary has already refused any dirty root quit.
            if model.root_escape_requests_quit() {
                return Ok(ArmResult::Handled(IntentOutcome::Quit));
            }
            if model.command_surface() != CommandSurface::None {
                model.close_command_surface();
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if model.ui.help().is_some() {
                if model.ui.help().is_some_and(|help| help.query.is_empty()) {
                    model.close_help();
                } else if let Some(help) = model.ui.help_mut() {
                    help.query.clear();
                    help.scroll = 0;
                    help.max_scroll.set(usize::MAX);
                }
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if matches!(model.ui.inline, Some(InlineInput::Search)) {
                let previous_visible = model.visible_ids();
                let previous = model.selection_id;
                model.search_query.clear();
                model.search_pinned = false;
                model.projects_selected = 0;
                model.ui.clear_search();
                model.clear_message();
                if model.projects_overview() {
                    if model.projects_preview_active() {
                        model.bind_project_preview();
                    }
                } else {
                    model.reanchor_selection(previous, &previous_visible);
                }
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if model.search_pinned {
                let previous_visible = model.visible_ids();
                let previous = model.selection_id;
                model.search_query.clear();
                model.search_pinned = false;
                model.projects_selected = 0;
                model.clear_message();
                if model.projects_overview() {
                    if model.projects_preview_active() {
                        model.bind_project_preview();
                    }
                } else {
                    model.reanchor_selection(previous, &previous_visible);
                }
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if model.ui.base_mode() == BoardInputMode::FormDropdown {
                model.close_form_dropdown(false);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // Split's task session is parked, not the active editor. Collapsing the
            // right column must keep that draft, just like the left arrow does.
            if model.task_editing()
                && !(model.wide_stage == WideStage::Split
                    && model.focused_surface() == FocusedSurface::Board)
            {
                let saved = model
                    .form
                    .as_ref()
                    .and_then(BoardForm::task_id)
                    .and_then(|id| model.snapshot.task(id))
                    .cloned();
                if let (Some(form), Some(task)) = (model.form.as_mut(), saved) {
                    // Still the same task: the PAPER TRAIL keeps how it was expanded.
                    let trail_expanded = form.block.trail_expanded;
                    let trail_open = std::mem::take(&mut form.block.trail_open);
                    *form = BoardForm::task(
                        &task,
                        model.this_repo.as_deref(),
                        model.snapshot.tasks(),
                        CaptureField::Title,
                        model.snapshot.archived_projects(),
                        &model.agent_names,
                    );
                    form.block.trail_expanded = trail_expanded;
                    form.block.trail_open = trail_open;
                    model.set_page(PageFocus::View);
                    model.clear_message();
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                }
            }
            if model.form.as_ref().is_some_and(BoardForm::is_task)
                && model.focused_surface() == FocusedSurface::Task
            {
                leave_task_page(model);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if model.focused_surface() == FocusedSurface::Board
                && model.form.as_ref().is_some_and(BoardForm::is_task)
            {
                // A parked page is not a visible layer on the board: Esc falls through to
                // the board's own close order instead of silently dropping the session.
            } else if model.form.take().is_some() {
                if model.quick_add.is_some() {
                    model.ui.set_quick_add();
                } else {
                    model.ui.set_board();
                }
                model.clear_message();
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if model.quick_add.take().is_some() {
                model.ui.set_board();
                model.clear_message();
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let before = model.popup();
            model.close_popup();
            if model.popup() != before {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if model.detail_open.is_some() {
                model.detail_open = None;
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // After visible layers, a split is the next layer to close. Use the shared
            // transition so task drafts stay parked and dirty project previews refuse.
            if model.frame_wide() && model.wide_stage == WideStage::Split {
                stage_left(model);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // AC-45: with no layer above it, Esc leaves the read-only archived focus for
            // the desk, which hides that project's tasks again. It never quits from there.
            if model.focus_is_archived() {
                model.leave_archived_focus();
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        // The five intents below aim at the selection, and an empty board has none. Each
        // says so rather than returning to a row that has just been cleared for an action
        // that then did nothing: a silent no-op is the failure the row exists to prevent.
        // Palette **set status: blocked** asks why like `ctrl+b`, over the targets not yet
        // blocked; it never unblocks.
        other => Ok(ArmResult::Unhandled(other)),
    }
}
