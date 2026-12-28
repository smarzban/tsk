//! Quick-add and capture opening arms.

use crate::context::InvocationSnapshot;
use crate::domain::{DomainError, DomainState, TaskScope};
use crate::ui::capture::{CaptureField, TITLE_REQUIRED_MESSAGE};
use crate::ui::edit::flatten_line_breaks;
use crate::ui::input::BoardIntent;

use super::super::model::{BoardForm, BoardModel, IntentOutcome, DIRTY_TASK_SWITCH_REFUSAL};
use super::super::model::{FieldState, PageFocus};
use super::*;

pub(super) fn apply_quick_add(
    domain: &mut DomainState,
    model: &mut BoardModel,
    intent: BoardIntent,
    snapshot: Option<&InvocationSnapshot>,
) -> Result<ArmResult, DomainError> {
    // The open list of names takes these keys before the line does.
    let picked = match intent {
        BoardIntent::ExpandQuickAdd => model.pick_completion(None),
        BoardIntent::QuickAddSave if model.completion_takes_enter() => model.pick_completion(None),
        BoardIntent::QuickAddCompleteAt(index) => model.pick_completion(Some(index)),
        BoardIntent::QuickAddCompleteNext | BoardIntent::QuickAddCompletePrev => {
            model.move_completion(intent == BoardIntent::QuickAddCompleteNext);
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::CancelQuickAdd if model.close_completion() => {
            refresh_quick_add_scope(model, domain);
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        _ => false,
    };
    if picked {
        model.invalidate_quick_add_stash();
        refresh_quick_add_scope(model, domain);
        model.refresh_completion(domain);
        model.clear_message();
        return Ok(ArmResult::Handled(IntentOutcome::None));
    }
    let edits = matches!(
        intent,
        BoardIntent::QuickAddInsert(_)
            | BoardIntent::QuickAddInsertText(_)
            | BoardIntent::QuickAddBackspace
            | BoardIntent::QuickAddDeleteForward
            | BoardIntent::QuickAddMoveLeft
            | BoardIntent::QuickAddMoveRight
            | BoardIntent::QuickAddMoveLineStart
            | BoardIntent::QuickAddMoveLineEnd
            | BoardIntent::QuickAddMoveWordLeft
            | BoardIntent::QuickAddMoveWordRight
            | BoardIntent::QuickAddDeleteWordLeft
            | BoardIntent::QuickAddDeleteWordRight
            | BoardIntent::QuickAddDeleteToLineStart
            | BoardIntent::QuickAddDeleteToLineEnd
    );
    let applied = apply_to_line(domain, model, intent, snapshot)?;
    if edits {
        model.note_quick_add_word();
        model.refresh_completion(domain);
    }
    Ok(applied)
}

fn apply_to_line(
    domain: &mut DomainState,
    model: &mut BoardModel,
    intent: BoardIntent,
    snapshot: Option<&InvocationSnapshot>,
) -> Result<ArmResult, DomainError> {
    match intent {
        BoardIntent::OpenCapture => {
            model.close_popup();
            // The palette reaches this from a task page too: never drop a dirty session.
            if model.form.is_some() && model.has_unsaved_work() {
                model.set_message(DIRTY_TASK_SWITCH_REFUSAL);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.form = None;
            // A non-All board scope wins for this quick-add draft. All projects retains the
            // invocation default.
            let scope = model
                .quick_add_scope()
                .or_else(|| snapshot.map(crate::ui::capture::CaptureModel::default_scope))
                .unwrap_or(TaskScope::Global);
            // The default never resolves to an archived project, however the archive
            // arrived (launch card kept, picker verb, or a sibling process): fall back to
            // the desk.
            let scope = match scope {
                TaskScope::Project { ref path } if domain.is_project_archived(path) => {
                    TaskScope::Global
                }
                other => other,
            };
            model.quick_add = Some(super::super::model::QuickAddState::new(
                snapshot.cloned(),
                scope,
            ));
            model.quick_add_save = None;
            model.ui.set_quick_add();
            model.clear_message();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::QuickAddInsert(character) => {
            model.invalidate_quick_add_stash();
            if let Some(quick_add) = model.quick_add.as_mut() {
                quick_add.title.insert_char(character);
                refresh_quick_add_scope(model, domain);
                model.clear_message();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::QuickAddInsertText(text) => {
            model.invalidate_quick_add_stash();
            if let Some(quick_add) = model.quick_add.as_mut() {
                quick_add.names.keep_as_text(&text);
                quick_add.title.insert_text(&flatten_line_breaks(&text));
                refresh_quick_add_scope(model, domain);
                model.clear_message();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::QuickAddBackspace => {
            model.invalidate_quick_add_stash();
            if let Some(quick_add) = model.quick_add.as_mut() {
                quick_add.title.backspace();
                refresh_quick_add_scope(model, domain);
                model.clear_message();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::QuickAddDeleteWordLeft
        | BoardIntent::QuickAddDeleteWordRight
        | BoardIntent::QuickAddDeleteToLineStart
        | BoardIntent::QuickAddDeleteToLineEnd => {
            model.invalidate_quick_add_stash();
            if let Some(quick_add) = model.quick_add.as_mut() {
                match intent {
                    BoardIntent::QuickAddDeleteWordLeft => quick_add.title.delete_word_left(),
                    BoardIntent::QuickAddDeleteWordRight => quick_add.title.delete_word_right(),
                    BoardIntent::QuickAddDeleteToLineStart => {
                        quick_add.title.delete_to_line_start()
                    }
                    _ => quick_add.title.delete_to_line_end(),
                }
                refresh_quick_add_scope(model, domain);
                model.clear_message();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::QuickAddDeleteForward => {
            model.invalidate_quick_add_stash();
            if let Some(quick_add) = model.quick_add.as_mut() {
                quick_add.title.delete_forward();
                refresh_quick_add_scope(model, domain);
                model.clear_message();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::QuickAddMoveLeft => {
            if let Some(quick_add) = model.quick_add.as_mut() {
                quick_add.title.move_left();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::QuickAddMoveRight => {
            if let Some(quick_add) = model.quick_add.as_mut() {
                quick_add.title.move_right();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::QuickAddMoveLineStart => {
            if let Some(quick_add) = model.quick_add.as_mut() {
                quick_add.title.move_line_start();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::QuickAddMoveLineEnd => {
            if let Some(quick_add) = model.quick_add.as_mut() {
                quick_add.title.move_line_end();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::QuickAddMoveWordLeft => {
            if let Some(quick_add) = model.quick_add.as_mut() {
                quick_add.title.move_word_left();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::QuickAddMoveWordRight => {
            if let Some(quick_add) = model.quick_add.as_mut() {
                quick_add.title.move_word_right();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ExpandQuickAdd => {
            let Some(quick_add) = model.quick_add.as_ref() else {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            if model.form.as_ref().is_some_and(|form| !form.is_task()) {
                // The task page is view-first for persisted tasks. A capture draft has nothing
                // to view, so quick-add deliberately opens its page in Notes edit mode.
                model.focus_form_field(CaptureField::Notes);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let lifted = match model.lift_quick_add(domain) {
                Ok(lifted) => lifted,
                Err(message) => {
                    model.set_message(message);
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                }
            };
            let scope = lifted.scope.unwrap_or_else(|| quick_add.scope.clone());
            let snapshot = quick_add.snapshot.as_ref().clone();
            let mut form = BoardForm::capture(
                snapshot,
                model.this_repo.as_deref(),
                model.snapshot.tasks(),
                model.snapshot.archived_projects(),
            );
            form.title = crate::ui::edit::seeded_draft(&lifted.title);
            form.scope = scope;
            form.thread =
                crate::ui::edit::seeded_draft(lifted.thread.as_deref().unwrap_or_default());
            form.assignee = lifted.assignee;
            form.env = lifted.env;
            form.base = lifted.base;
            form.due = crate::ui::edit::seeded_draft(lifted.due.as_deref().unwrap_or_default());
            form.after = lifted.after;
            form.after_ids = lifted.after_ids;
            form.set_agent_names(&model.agent_names);
            form.focus = CaptureField::Notes;
            form.select_current_scope();
            model.form = Some(form);
            model.set_page(PageFocus::Field(CaptureField::Notes, FieldState::Edit));
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::CancelQuickAdd => {
            model.discard_quick_add();
            // A save+next acknowledgement has no free status row while the line is open.
            // Keep it for the restored board row when the user finally closes quick-add.
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::QuickAddSelectIndex(index) => {
            model.discard_quick_add();
            (apply_board_intent(domain, model, BoardIntent::SelectIndex(index), snapshot))
                .map(ArmResult::Handled)
        }
        BoardIntent::QuickAddSave | BoardIntent::QuickAddSaveNext => (quick_add_save(
            domain,
            model,
            matches!(intent, BoardIntent::QuickAddSaveNext),
        ))
        .map(ArmResult::Handled),
        other => Ok(ArmResult::Unhandled(other)),
    }
}

/// Keep the quick-add line's visible destination truthful while `!p` tokens are typed.
///
/// The row names where Enter will save (`Add to desk` / `Add to <project>`), so every
/// buffer change re-lifts the tokens: an override applies the moment it is typed and
/// reverts the moment it is deleted. An invalid `!p` leaves the last good destination
/// painted; the save itself refuses with the same words.
pub(super) fn refresh_quick_add_scope(model: &mut BoardModel, domain: &DomainState) {
    let Some(quick_add) = model.quick_add.as_ref() else {
        return;
    };
    let default = quick_add.default.clone();
    let lifted = model.lift_quick_add(domain);
    let (_, tokens) = model.without_signs(domain);
    if let Some(quick_add) = model.quick_add.as_mut() {
        quick_add.names.tokens = tokens;
    }
    let Ok(lifted) = lifted else {
        return;
    };
    if let Some(quick_add) = model.quick_add.as_mut() {
        quick_add.scope = lifted.scope.unwrap_or(default);
        quick_add.env = lifted.env;
    }
}

/// Save the line through the same capture pipeline the expanded form uses.
pub(super) fn quick_add_save(
    domain: &mut DomainState,
    model: &mut BoardModel,
    keep_open: bool,
) -> Result<IntentOutcome, DomainError> {
    let Some(quick_add) = model.quick_add.as_ref() else {
        return Ok(IntentOutcome::None);
    };
    let Some(snapshot) = quick_add.snapshot.as_ref().clone() else {
        model.set_message("capture context unavailable; press Esc and try again");
        return Ok(IntentOutcome::None);
    };
    let lifted = match model.lift_quick_add(domain) {
        Ok(lifted) => lifted,
        Err(message) => {
            model.set_message(message);
            return Ok(IntentOutcome::None);
        }
    };
    let scope = lifted.scope.unwrap_or_else(|| quick_add.scope.clone());
    match crate::capture::capture_save_configured(
        domain,
        None,
        &snapshot,
        lifted.title,
        None,
        Some(scope.clone()),
        lifted.thread,
        lifted.assignee,
        lifted.env,
        lifted.base,
        lifted.due,
        &model.linked_branches,
    ) {
        Ok(id) => {
            domain.set_after_on_create(id, &lifted.after)?;
            domain.set_after_ids_on_create(id, &lifted.after_ids)?;
            // Do not discard the draft until the app save boundary confirms persistence. A
            // failed save keeps this exact state behind SaveRecovery for retry or cancel.
            model.form = None;
            model.begin_quick_add_save(id, keep_open);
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
    }
}
