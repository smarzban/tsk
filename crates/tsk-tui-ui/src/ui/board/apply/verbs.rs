//! Status, delete, launch-card, archive/file, and undo arms.

use uuid::Uuid;

use crate::domain::{DomainError, DomainState, HumanStatus, TaskScope, UndoEntry};
use crate::ui::input::BoardIntent;
use crate::ui::tier::WideStage;

use super::super::model::{
    BoardForm, BoardInputMode, BoardModel, IntentOutcome, PickerTab, ProjectScopeOption,
};
use super::super::model::{PageFocus, PendingDelete};
use super::*;

pub(super) fn apply_verbs(
    domain: &mut DomainState,
    model: &mut BoardModel,
    intent: BoardIntent,
) -> Result<ArmResult, DomainError> {
    match intent {
        BoardIntent::SetStatus(HumanStatus::Blocked) => {
            model.close_popup();
            let targets = model.verb_target_ids();
            if targets.is_empty() {
                model.set_message(NO_SELECTION);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let targets: Vec<Uuid> = targets
                .into_iter()
                .filter(|id| {
                    domain
                        .get(*id)
                        .is_some_and(|task| task.status != HumanStatus::Blocked)
                })
                .collect();
            if !targets.is_empty() {
                super::super::block::open_block_card(model, targets);
            }
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        // Palette **set status: review** asks what was done like `ctrl+r`, over the targets not
        // yet in review; it never returns a review to ready.
        BoardIntent::SetStatus(HumanStatus::Review) => {
            model.close_popup();
            let targets = model.verb_target_ids();
            if targets.is_empty() {
                model.set_message(NO_SELECTION);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let targets: Vec<Uuid> = targets
                .into_iter()
                .filter(|id| {
                    domain
                        .get(*id)
                        .is_some_and(|task| task.status != HumanStatus::Review)
                })
                .collect();
            if !targets.is_empty() {
                super::super::block::open_review_card(model, targets);
            }
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::SetStatus(status) => {
            let (targets, bulk) = take_verb_targets(model);
            if targets.is_empty() {
                model.set_message(NO_SELECTION);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if !domain.change_status(&targets, status, bulk)? {
                model.close_popup();
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.close_popup();
        }
        BoardIntent::Complete => {
            model.close_popup();
            // Task-level, even with a step selected (Enter owns the step).
            let (targets, bulk) = take_verb_targets(model);
            if targets.is_empty() {
                model.set_message(NO_SELECTION);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if targets.iter().all(|id| {
                domain
                    .get(*id)
                    .is_some_and(|task| task.status == HumanStatus::Done)
            }) {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if bulk {
                domain.complete_batch(&targets)?;
            } else {
                domain.complete(targets[0])?;
            }
        }
        BoardIntent::Reopen => {
            model.close_popup();
            let (targets, bulk) = take_verb_targets(model);
            if targets.is_empty() {
                model.set_message(NO_SELECTION);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if !domain.change_status(&targets, HumanStatus::Open, bulk)? {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
        }
        BoardIntent::SoftDelete => {
            model.close_popup();
            // On the BLOCKED section a selected reply is the target, never the task: yours
            // soft-deletes to a stub, an agent's refuses.
            if model.ui.base_mode() == BoardInputMode::TaskPage {
                if super::super::block::selected_own_reply(model).is_some() {
                    model.chrome.clear_pending_delete();
                    model.clear_marks();
                    return (super::super::block::delete_selected_reply(domain, model))
                        .map(ArmResult::Handled);
                }
                if super::super::block::agent_reply_selected(model) {
                    model.chrome.clear_pending_delete();
                    model.set_message("agent replies cannot be deleted");
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                }
            }
            // In a new-step row the delete verb discards that draft row, as Esc does. It
            // never reaches the step the row was opened below, nor the task.
            if model.ui.base_mode() == BoardInputMode::EditStep
                && model
                    .form
                    .as_ref()
                    .and_then(|form| form.steps.editor.as_ref())
                    .is_some_and(|editor| editor.rename.is_none())
            {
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
            // On the page with the step cursor active, the delete verb is the
            // steps's mark-then-confirm: the first press visibly marks the
            // highlighted step, a second press removes it, and the task-level soft
            // delete below never runs.
            match page_step_delete(domain, model)? {
                PageStepDelete::Marked | PageStepDelete::Staged => {
                    model.clear_marks();
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                }
                PageStepDelete::Removed => {
                    model.clear_marks();
                }
                PageStepDelete::NotApplicable => {
                    let pending = model.chrome.pending_delete.as_ref().map(|p| p.ids.clone());
                    let bulk = if pending.is_some() {
                        model
                            .chrome
                            .pending_delete
                            .as_ref()
                            .is_some_and(|pending| pending.bulk)
                    } else {
                        model.task_list_owns_input()
                            && model.mark_mode_active()
                            && model.marked_count() > 0
                    };
                    let targets = pending
                        .as_ref()
                        .map(|targets| targets.iter().copied().collect())
                        .unwrap_or_else(|| model.verb_target_ids());
                    if targets.is_empty() {
                        model.set_message(NO_SELECTION);
                        return Ok(ArmResult::Handled(IntentOutcome::None));
                    }
                    if pending.is_none() {
                        model.chrome.pending_delete = Some(PendingDelete {
                            ids: targets.iter().copied().collect(),
                            bulk,
                        });
                        model.clear_marks();
                        if bulk {
                            let noun = if targets.len() == 1 { "task" } else { "tasks" };
                            model.set_message(format!(
                                "press ctrl+x again to delete {} {noun}",
                                targets.len()
                            ));
                        } else {
                            model.set_message("press ctrl+x again to delete");
                        }
                        return Ok(ArmResult::Handled(IntentOutcome::None));
                    }
                    model.chrome.clear_pending_delete();
                    model.clear_marks();
                    // Read the title before the delete, and only arm the notice once the delete
                    // itself succeeded: a refused delete has nothing to recover from.
                    // A numbered task is named by its `T` number too; a notice task (`N…`)
                    // keeps its title alone.
                    let named = targets.first().and_then(|id| domain.get(*id)).map(|task| {
                        let label = task
                            .notice
                            .is_none()
                            .then(|| task.board_identifier())
                            .flatten();
                        (label, task.title.clone())
                    });
                    // A ready task the delete leaves waiting on nothing stays ready: say so.
                    let unwaited = domain.unwaited_by_delete(&targets);
                    if bulk {
                        domain.soft_delete_batch(&targets)?;
                        model.arm_bulk_delete_notice(targets.len());
                    } else {
                        let id = targets[0];
                        domain.soft_delete(id)?;
                        if let Some((label, title)) = named {
                            model.arm_delete_notice(label.as_deref(), &title);
                        }
                    }
                    if !unwaited.is_empty() {
                        let waiting = unwaited
                            .iter()
                            .map(|(waiting, _)| format!("T{waiting}"))
                            .collect::<Vec<_>>()
                            .join(", ");
                        let mut deleted: Vec<u64> =
                            unwaited.iter().map(|(_, deleted)| *deleted).collect();
                        deleted.sort_unstable();
                        deleted.dedup();
                        let deleted = deleted
                            .iter()
                            .map(|number| format!("T{number}"))
                            .collect::<Vec<_>>()
                            .join(", ");
                        model.set_message(format!("{waiting} no longer waits ({deleted} deleted)"));
                    }
                    model.chrome.undo_hint = domain.last_undo().cloned();
                    // Deleting from the page deletes the page's own task: the surface closes and
                    // the undo route back to it lives on the board row, same as the notice says.
                    // A task-owned stage (G or F) hands the slider back to the board the same
                    // way `Esc` would, so the arrows keep answering on the row with the undo.
                    if !bulk
                        && model
                            .form
                            .as_ref()
                            .filter(|form| form.is_task())
                            .and_then(BoardForm::task_id)
                            == Some(targets[0])
                    {
                        model.form = None;
                        model.ui.set_board();
                        if matches!(model.wide_stage, WideStage::Rail | WideStage::FullTask) {
                            // Normal mode is board-owned, so the stage must be too: back to
                            // the full board when F was entered from it, otherwise to A.
                            model.wide_stage = match model.stage_origin.take() {
                                Some(WideStage::FullBoard) => WideStage::FullBoard,
                                _ => WideStage::Split,
                            };
                        }
                    }
                }
            }
        }
        BoardIntent::LaunchUnarchive => {
            let Some(path) = model.launch_card().map(|card| card.path.clone()) else {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            let scope_path = path.to_string_lossy().into_owned();
            domain.unarchive_project(&scope_path)?;
            // A failed save lands in Save Recovery via the existing boundary; the session
            // default stays the project until the durable write lands.
            model.close_launch_card();
            model.clear_message();
        }
        BoardIntent::LaunchKeepArchived => {
            let Some(path) = model.take_launch_card().map(|card| card.path) else {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            model.session_default_scope = Some(TaskScope::Global);
            let name = model.project_name(&path);
            model.set_message(format!(
                "project {name} is archived · quick-add goes to your desk this session"
            ));
            // Session-only change: nothing durable to write.
            return Ok(ArmResult::Handled(IntentOutcome::None));
        }
        BoardIntent::File => {
            // Picker open: archive the selected main-tab project, or unarchive the
            // selected archived-tab entry. The picker stays open either way.
            if model.ui.project_picker().is_some() {
                model.clear_marks();
            }
            if let Some(picker) = model.ui.project_picker() {
                let tab = picker.tab;
                let chosen = match tab {
                    PickerTab::Main => picker.options.get(picker.selected).cloned(),
                    PickerTab::Archived => picker
                        .archived
                        .get(picker.archived_selected)
                        .map(|path| ProjectScopeOption::Project(path.clone())),
                };
                let Some(ProjectScopeOption::Project(path)) = chosen else {
                    // Main + Home (or an empty tab) is inert.
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                };
                let scope_path = path.to_string_lossy().into_owned();
                let previous_visible = model.visible_ids();
                let previous = model.selection_id;
                let result = match tab {
                    PickerTab::Main => domain.archive_project(&scope_path),
                    PickerTab::Archived => domain.unarchive_project(&scope_path).map(|_| true),
                };
                if let Err(error) = result {
                    // Unknown project and friends leave the picker untouched and paint
                    // the refusal on the status slot, per the status-slot rule.
                    if error == DomainError::UnknownProject(scope_path.clone()) {
                        let name = domain.project_name(&scope_path);
                        model.set_message(format!("nothing to archive in {name}"));
                    } else {
                        model.set_message(error.to_string());
                    }
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                }
                // `sync_from_domain` resets a focus that now points at an archived project.
                model.sync_from_domain(domain);
                model.reanchor_selection(previous, &previous_visible);
                return Ok(ArmResult::Handled(IntentOutcome::Persist));
            }
            model.close_popup();
            let (targets, bulk) = take_verb_targets(model);
            if targets.is_empty() {
                model.set_message(NO_SELECTION);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if !domain.file_tasks(&targets, bulk)? {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // Success has no message: disappearing rows are the feedback.
        }
        // Only its own machine knows whether that delete is still the last thing that was done.
        BoardIntent::UndoDelete if crate::scope::projects_elsewhere() => {
            model.clear_marks();
            return Ok(ArmResult::Handled(IntentOutcome::UndoDeleteElsewhere));
        }
        BoardIntent::Undo | BoardIntent::UndoDelete => {
            model.clear_marks();
            // Picker open: the archived tab's ctrl+u is the unarchive route; the main
            // tab stays inert (undo exactly as before the feature).
            if let Some(picker) = model.ui.project_picker() {
                if picker.tab == PickerTab::Main {
                    // A title change made in the picker undoes in the picker; every other
                    // undo waits for the board.
                    return (undo_project_title_in_picker(domain, model)).map(ArmResult::Handled);
                }
                let Some(path) = picker.archived.get(picker.archived_selected).cloned() else {
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                };
                let scope_path = path.to_string_lossy().into_owned();
                if domain.unarchive_project(&scope_path).is_err() {
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                }
                model.sync_from_domain(domain);
                return Ok(ArmResult::Handled(IntentOutcome::Persist));
            }
            // AC-43: in the read-only archived focus ctrl+u unarchives that project in
            // place and the focus becomes a normal project focus.
            if let Some(path) = model.archived_focus().map(std::path::Path::to_path_buf) {
                let scope_path = path.to_string_lossy().into_owned();
                if domain.unarchive_project(&scope_path).is_err() {
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                }
                model.sync_from_domain(domain);
                model.enter_project_focus(path);
                model.clear_message();
                return Ok(ArmResult::Handled(IntentOutcome::Persist));
            }
            model.close_popup();
            // ctrl+u right after an archive undoes it. Otherwise ctrl+u on an archived
            // selection is the unarchive route, never an undo: the stack is not popped (AC-3).
            let archive_on_top = domain.top_undo_is_live()
                && domain.last_undo().is_some_and(|entry| {
                    entry
                        .leaf_entries()
                        .iter()
                        .all(|leaf| matches!(leaf, UndoEntry::Archive { .. }))
                });
            if let Some(id) = model.selected_id().filter(|_| !archive_on_top) {
                if domain.get(id).is_some_and(|task| task.archived) {
                    domain.unarchive_task(id)?;
                    let name = task_names(domain, &[id]);
                    model.sync_from_domain(domain);
                    model.set_message(format!("{name} unarchived"));
                    return Ok(ArmResult::Handled(IntentOutcome::Persist));
                }
            }
            let Some(entry) = domain.last_undo().cloned() else {
                if crate::scope::projects_elsewhere() {
                    return Ok(ArmResult::Handled(IntentOutcome::UndoElsewhere));
                }
                model.set_message(NOTHING_TO_UNDO);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            let note = UndoNote::read(domain, &entry);
            if let Err(error) = domain.undo() {
                if let DomainError::StaleUndo(id) = error {
                    model.sync_from_domain(domain);
                    // Nothing moved, so this reports nothing to persist -- which is what
                    // puts the way back on the row beside the refusal that explains why
                    // this attempt did not take.
                    model.set_message(stale_undo_message(domain, id));
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                }
                if let DomainError::StaleProjectUndo(path) = error {
                    model.sync_from_domain(domain);
                    model.set_message(format!(
                        "{} changed since its title change; nothing undone",
                        domain.project_name(&path)
                    ));
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                }
                return (Err(error)).map(ArmResult::Handled);
            }
            model.sync_from_domain(domain);
            if let Some(note) = note {
                model.set_message(note.message(domain));
            }
            return Ok(ArmResult::Handled(IntentOutcome::Persist));
        }
        other => return Ok(ArmResult::Unhandled(other)),
    }
    Ok(ArmResult::Fallthrough)
}
