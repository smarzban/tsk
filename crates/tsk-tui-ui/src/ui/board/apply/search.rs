//! Board search arms.

use crate::domain::DomainError;
use crate::ui::edit::delete_last_word;
use crate::ui::input::BoardIntent;

use super::super::model::InlineInput;
use super::super::model::{BoardModel, IntentOutcome, DIRTY_TASK_SWITCH_REFUSAL};
use super::*;

pub(super) fn apply_search(
    model: &mut BoardModel,
    intent: BoardIntent,
) -> Result<ArmResult, DomainError> {
    match intent {
        BoardIntent::FocusSearch => {
            if !matches!(model.ui.inline, Some(InlineInput::Search)) {
                model.ui.set_search();
            }
            model.search_pinned = false;
            model.clear_message();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::PinSearch => {
            if matches!(model.ui.inline, Some(InlineInput::Search)) {
                model.ui.clear_search();
                if model.search_query.trim().is_empty() {
                    model.search_query.clear();
                    model.search_pinned = false;
                } else {
                    model.search_pinned = true;
                }
                model.clear_message();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::SearchQueryInsert(character) => {
            if model.projects_preview_active()
                && model
                    .right_seat()
                    .is_some_and(|right| right.has_unsaved_work())
            {
                model.set_message(DIRTY_TASK_SWITCH_REFUSAL);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let previous_visible = model.visible_ids();
            let previous = model.selection_id;
            model.search_query.push(character);
            model.search_pinned = false;
            model.clear_message();
            if model.projects_overview() {
                model.projects_selected = 0;
                if model.projects_preview_active() {
                    model.bind_project_preview();
                }
            } else {
                model.reanchor_selection(previous, &previous_visible);
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::SearchQueryInsertText(text) => {
            if model.projects_preview_active()
                && model
                    .right_seat()
                    .is_some_and(|right| right.has_unsaved_work())
            {
                model.set_message(DIRTY_TASK_SWITCH_REFUSAL);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let previous_visible = model.visible_ids();
            let previous = model.selection_id;
            model.search_query.push_str(&text);
            model.search_pinned = false;
            model.clear_message();
            if model.projects_overview() {
                model.projects_selected = 0;
                if model.projects_preview_active() {
                    model.bind_project_preview();
                }
            } else {
                model.reanchor_selection(previous, &previous_visible);
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::SearchQueryBackspace | BoardIntent::SearchQueryDeleteWord => {
            if model.projects_preview_active()
                && model
                    .right_seat()
                    .is_some_and(|right| right.has_unsaved_work())
            {
                model.set_message(DIRTY_TASK_SWITCH_REFUSAL);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let previous_visible = model.visible_ids();
            let previous = model.selection_id;
            if intent == BoardIntent::SearchQueryDeleteWord {
                delete_last_word(&mut model.search_query);
            } else {
                model.search_query.pop();
            }
            model.search_pinned = false;
            model.clear_message();
            if model.projects_overview() {
                model.projects_selected = 0;
                if model.projects_preview_active() {
                    model.bind_project_preview();
                }
            } else {
                model.reanchor_selection(previous, &previous_visible);
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        other => Ok(ArmResult::Unhandled(other)),
    }
}
