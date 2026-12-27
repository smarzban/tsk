//! Block/review card, inline reply, cleanup card, and dispatch card arms.

use crate::domain::{DomainError, DomainState, HumanStatus};
use crate::ui::input::BoardIntent;

use super::super::model::steps_scroll_to_cursor;
use super::super::model::{BoardInputMode, BoardModel, IntentOutcome};
use super::*;

pub(super) fn apply_block_and_reply(
    domain: &mut DomainState,
    model: &mut BoardModel,
    intent: BoardIntent,
) -> Result<ArmResult, DomainError> {
    match intent {
        BoardIntent::BlockCardConfirm => {
            return (super::super::block::confirm_block_card(domain, model))
                .map(ArmResult::Handled);
        }
        BoardIntent::BlockCardCancel => {
            // Esc keeps the marks: the card returns to the same marked set.
            super::super::block::cancel_block_card(model);
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::BlockCardNextField | BoardIntent::BlockCardPrevField => {
            super::super::block::block_card_field(model, intent == BoardIntent::BlockCardNextField);
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::BlockCardLeft | BoardIntent::BlockCardRight => {
            super::super::block::block_card_arrow(model, intent == BoardIntent::BlockCardRight);
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::BlockCardNewline => {
            super::super::block::block_card_newline(model);
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::CycleCheck => {
            return (super::super::block::cycle_selected_check(domain, model))
                .map(ArmResult::Handled);
        }
        BoardIntent::TogglePassedChecks => {
            super::super::block::toggle_passed_checks(model);
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::ClickCheck(index) => {
            if !super::super::block::select_stop(
                model,
                super::super::block::BlockTarget::Check(index),
            ) {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            return (super::super::block::cycle_selected_check(domain, model))
                .map(ArmResult::Handled);
        }
        BoardIntent::ClickPassedFold => {
            if super::super::block::select_stop(model, super::super::block::BlockTarget::PassedFold)
            {
                super::super::block::toggle_passed_checks(model);
            }
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::ToggleTrail => {
            super::super::block::toggle_trail(model);
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::ToggleTrailRecord(index) => {
            super::super::block::toggle_trail_record(model, index);
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::ApproveReview(id) => {
            model.close_popup();
            if !domain
                .get(id)
                .is_some_and(|task| task.status == HumanStatus::Review)
            {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            domain.complete(id)?;
        }
        BoardIntent::ReplyApprove => {
            // The application boundary approves a review; anything else lands here.
            if model.ui.base_mode() == BoardInputMode::EditReply {
                model.set_message("only a task in review can be approved");
            }
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::BeginReply => {
            if model.input_mode() == BoardInputMode::Normal {
                // `r` on a board row answers the cursor task inline, whatever is marked.
                if !super::super::block::begin_row_reply(model) {
                    model.set_message("not blocked or in review");
                }
            } else if model.ui.base_mode() == BoardInputMode::TaskPage
                && !super::super::block::begin_reply(model, "", None)
            {
                model.set_message("only a blocked or review task takes replies");
            }
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::PickOption(index) => {
            // A number picks a block option only on a blocked page; anywhere else it is inert.
            if model.ui.base_mode() == BoardInputMode::TaskPage {
                if let Some(text) = super::super::block::option_text(model, index) {
                    super::super::block::begin_reply(model, &text, None);
                }
            }
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::PageReplyUnblock => {
            // The application boundary opens the box and saves it; a bare reducer only opens it.
            if model.ui.base_mode() == BoardInputMode::TaskPage {
                super::super::block::begin_reply(model, "", None);
            }
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::ReplyWithOption => {
            if let Some(text) = super::super::block::selected_option_text(model) {
                super::super::block::begin_reply(model, &text, None);
            }
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::ReplySave
        | BoardIntent::ReplySaveUnblock
        | BoardIntent::ReplySaveStart
        | BoardIntent::ReplySaveBeforeLaunch => {
            if model.ui.base_mode() != BoardInputMode::EditReply {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let unblock = match intent {
                BoardIntent::ReplySaveUnblock => Some(HumanStatus::Ready),
                BoardIntent::ReplySaveStart => Some(HumanStatus::Started),
                _ => None,
            };
            return (super::super::block::save_reply(
                domain,
                model,
                unblock,
                intent == BoardIntent::ReplySaveBeforeLaunch,
            ))
            .map(ArmResult::Handled);
        }
        other => return Ok(ArmResult::Unhandled(other)),
    }
    Ok(ArmResult::Fallthrough)
}

pub(super) fn apply_cards_and_steps(
    domain: &mut DomainState,
    model: &mut BoardModel,
    intent: BoardIntent,
) -> Result<ArmResult, DomainError> {
    match intent {
        BoardIntent::RetrySave | BoardIntent::CancelSave => {
            return Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ToggleStep => {
            model.close_popup();
            let Some((task_id, step_id)) = selected_step(domain, model) else {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            domain.with_steps_undo(task_id, |domain| domain.toggle_step(task_id, step_id))?;
        }
        BoardIntent::DispatchAgain => {
            // Host work and its one durable save are owned by the application boundary.
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::ApproveLaunch => {
            // The key and the save are the application boundary's.
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::LaunchReviewer => {
            // Host work (zero store mutation) is owned by the application boundary.
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::ConfirmCleanup | BoardIntent::KeepCleanup | BoardIntent::MergeCleanup => {
            // Cleanup host work and completion persistence are owned by the app boundary.
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::CancelCleanup => {
            model.cancel_cleanup_card();
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::ConfirmDispatch | BoardIntent::StartWithoutRelaunch => {
            // Launches, starts, and their saves are owned by the application boundary.
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::CancelDispatch => {
            // The card keeps the marks: Esc returns to the same marked set.
            model.close_popup();
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::CleanupScrollUp | BoardIntent::CleanupScrollDown => {
            model.scroll_cleanup(intent == BoardIntent::CleanupScrollDown);
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::CleanupSelectUp | BoardIntent::CleanupSelectDown => {
            model.step_cleanup_selection(intent == BoardIntent::CleanupSelectDown);
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        // The application boundary resolves these to the option they run.
        BoardIntent::CleanupRunSelected | BoardIntent::CleanupClickOption(_) => {
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::MoveStepUp | BoardIntent::MoveStepDown => {
            model.close_popup();
            let Some((task_id, step_id)) = selected_step(domain, model) else {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            let Some(form) = model.form.as_mut().filter(|form| form.is_task()) else {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            let steps = &domain.get(task_id).expect("selected_step checked").steps;
            let from = steps
                .iter()
                .position(|step| step.id == step_id)
                .expect("selected_step checked");
            // Swap with the nearest painted neighbour; staged removals are already gone from
            // the page, so a move never seems to stall behind an invisible row.
            let visible = |index: &usize| !form.steps.removals.contains(&steps[*index].id);
            let target = if intent == BoardIntent::MoveStepUp {
                (0..from).rev().find(visible)
            } else {
                (from + 1..steps.len()).find(visible)
            };
            let Some(target) = target else {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            // One undo step per move, like every other step change (T241).
            domain.with_steps_undo(task_id, |domain| domain.move_step(task_id, step_id, target))?;
            // The renderer-recorded heights are source-aligned; reorder them with the step so
            // the scroll below measures the new layout, not the one painted before the move.
            {
                let mut counts = form.steps.row_counts.borrow_mut();
                if from < counts.len() && target < counts.len() {
                    let moved = counts.remove(from);
                    counts.insert(target, moved);
                }
            }
            form.steps.cursor = Some(target);
            form.steps.add_selected = false;
            steps_scroll_to_cursor(form, target);
        }
        BoardIntent::PrimaryVerb => {
            model.close_popup();
            // Status verbs always act on tasks, even with a step selected: Enter owns steps.
            let (targets, bulk) = take_verb_targets(model);
            if targets.is_empty() {
                model.set_message(NO_SELECTION);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let mut moving = Vec::with_capacity(targets.len());
            let mut skipped_done = 0usize;
            let mut refusal = None;
            for id in targets {
                let Some(task) = domain.get(id) else {
                    model.set_message("that task is no longer here");
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                };
                if ctrl_s_starts(task.status) {
                    moving.push(id);
                } else {
                    if task.status == HumanStatus::Done {
                        skipped_done += 1;
                    }
                    // A notice's review or started status is its own; no hint applies.
                    if task.is_notice() {
                        continue;
                    }
                    let label = task
                        .board_identifier()
                        .unwrap_or_else(|| "this task".to_string());
                    refusal = Some(ctrl_s_refusal(&label, task.status));
                }
            }
            // The one cursor task that cannot start says why rather than doing nothing.
            if !bulk && moving.is_empty() {
                if let Some(refusal) = refusal {
                    model.set_message(refusal);
                }
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // A marked set that held done tasks says so: start never reopens them.
            if bulk && skipped_done > 0 {
                model.set_message(format!(
                    "started {} · skipped {skipped_done} done (ctrl+n or ctrl+o reopens them)",
                    moving.len()
                ));
            }
            if !domain.change_status(&moving, HumanStatus::Started, bulk)? {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
        }
        BoardIntent::ToggleBlock => {
            model.close_popup();
            let bulk = model.task_list_owns_input()
                && model.mark_mode_active()
                && model.marked_count() > 0;
            let targets = model.verb_target_ids();
            if targets.is_empty() {
                model.set_message(NO_SELECTION);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // A done task alone refuses; a marked set skips its done tasks, as start does.
            let (targets, skipped_done) = without_done(domain, targets);
            if targets.is_empty() {
                model.set_message("completed tasks cannot be blocked");
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let all_blocked = targets.iter().all(|id| {
                domain
                    .get(*id)
                    .is_some_and(|task| task.status == HumanStatus::Blocked)
            });
            if !all_blocked {
                // Blocking asks why first. The marks stay until the card confirms.
                super::super::block::open_block_card(model, targets);
                note_skipped_done(model, skipped_done);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.clear_marks();
            note_skipped_done(model, skipped_done);
            domain.change_status(&targets, HumanStatus::Ready, bulk)?;
        }
        BoardIntent::ToggleReview => {
            model.close_popup();
            let bulk = model.task_list_owns_input()
                && model.mark_mode_active()
                && model.marked_count() > 0;
            let targets = model.verb_target_ids();
            if targets.is_empty() {
                model.set_message(NO_SELECTION);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let (targets, skipped_done) = without_done(domain, targets);
            if targets.is_empty() {
                model.set_message("completed tasks cannot go to review");
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let all_review = targets.iter().all(|id| {
                domain
                    .get(*id)
                    .is_some_and(|task| task.status == HumanStatus::Review)
            });
            if !all_review {
                // Review asks what was done first. The marks stay until the card confirms.
                super::super::block::open_review_card(model, targets);
                note_skipped_done(model, skipped_done);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.clear_marks();
            note_skipped_done(model, skipped_done);
            domain.change_status(&targets, HumanStatus::Ready, bulk)?;
        }
        other => return Ok(ArmResult::Unhandled(other)),
    }
    Ok(ArmResult::Fallthrough)
}
