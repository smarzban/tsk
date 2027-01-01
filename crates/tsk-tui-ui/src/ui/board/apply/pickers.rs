//! Project picker and list picker arms.

use std::path::PathBuf;

use uuid::Uuid;

use crate::context::InvocationSnapshot;
use crate::domain::{DomainError, DomainState, Task, TaskScope, UndoEntry};
use crate::scope::paths_equivalent;
use crate::ui::capture::CaptureField;
use crate::ui::edit::flatten_line_breaks;
use crate::ui::input::BoardIntent;
use crate::ui::queue::NavTab;
use crate::ui::render;
use crate::ui::tier::WideStage;

use super::super::model::{ActiveModal, FieldState, PageFocus};
use super::super::model::{
    AfterKey, BoardForm, BoardInputMode, BoardLocation, BoardModel, IntentOutcome, ListPickerValue,
    OnPickerTarget, PickerTab, ProjectPickerState, ProjectScopeOption, DIRTY_TASK_SWITCH_REFUSAL,
};
use super::*;

pub(super) fn apply_project_picker(
    domain: &mut DomainState,
    model: &mut BoardModel,
    intent: BoardIntent,
    snapshot: Option<&InvocationSnapshot>,
) -> Result<ArmResult, DomainError> {
    match intent {
        BoardIntent::OpenProjectSelector => {
            // the project-scope chip opens this dropdown from any board surface.
            // A save-failure modal owns its decision rather than being dismissed by the chip.
            if model.ui.recovery.is_some() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if model.projects_overview() {
                if model
                    .right_seat()
                    .is_some_and(|right| right.has_unsaved_work())
                {
                    model.set_message(DIRTY_TASK_SWITCH_REFUSAL);
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                }
                model.wide_stage = WideStage::FullBoard;
                model.stage_origin = None;
                model.drop_project_preview();
            }
            // AC-45: `P` leaves the read-only archived lens before the picker paints, so
            // its tasks are hidden again and Esc from the picker lands home, not back in
            // a lens the user thought they had left.
            if model.focus_is_archived() {
                model.leave_archived_focus();
            }
            let options = model.project_options();
            // Highlight the option that matches the current destination.
            let selected = match &model.board_location {
                BoardLocation::Desk | BoardLocation::Projects => 0,
                BoardLocation::Project(path) | BoardLocation::ArchivedProject(path) => options
                    .iter()
                    .position(|option| match option {
                        ProjectScopeOption::Project(option) => {
                            paths_equivalent(&option.to_string_lossy(), &path.to_string_lossy())
                        }
                        ProjectScopeOption::Home => false,
                    })
                    .unwrap_or(0),
            };
            model.close_popup();
            model.close_command_surface();
            model.close_help();
            let archived = model.archived_project_options();
            model.ui.modal = Some(ActiveModal::ProjectPicker {
                state: ProjectPickerState {
                    options,
                    selected,
                    tab: PickerTab::Main,
                    archived,
                    archived_selected: 0,
                },
                title_edit: None,
            });
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ProjectPickerNext => {
            model.move_project_picker(true);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ProjectPickerPrev => {
            model.move_project_picker(false);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ProjectPickerCycleSort => {
            if model.ui.project_picker().is_some() {
                model.set_project_sort(model.project_sort().next());
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ProjectPickerSwitchTab | BoardIntent::SelectPickerTab(_) => {
            if let Some(picker) = model.ui.project_picker_mut() {
                picker.tab = match intent {
                    BoardIntent::SelectPickerTab(tab) => tab,
                    _ => match picker.tab {
                        PickerTab::Main => PickerTab::Archived,
                        PickerTab::Archived => PickerTab::Main,
                    },
                };
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ConfirmProjectChoice => {
            // Session-only navigation: nothing durable is touched, so no outcome persists.
            // AC-41: on the archived tab, Enter opens that project in read-only focus.
            if model.picker_tab() == Some(PickerTab::Archived) {
                let chosen = model
                    .ui
                    .project_picker()
                    .and_then(|picker| picker.archived.get(picker.archived_selected).cloned());
                if let Some(path) = chosen {
                    model.clear_marks();
                    let _ = model.ui.take_project_picker();
                    model.open_archived_focus(path);
                    model.clear_message();
                }
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let Some(picker) = model.ui.take_project_picker() else {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            let chosen = picker.options.get(picker.selected).cloned();
            model.clear_marks();
            model.set_board_scope(chosen.unwrap_or(ProjectScopeOption::Home));
            model.clear_message();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::CancelProjectPicker => {
            if model.ui.project_picker().is_some() {
                model.close_popup();
                model.clear_message();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::SelectProjectOption(index) => {
            // Mouse-only jump: a dropdown row click chooses its option directly, the way
            // `SelectIndex` chooses a task row directly, instead of stepping
            // `ProjectPickerNext`/`Prev` to it first. Session-only
            // navigation: nothing durable is touched, so no outcome persists.
            // The archived tab has no choose action: its rows are inert.
            if model.picker_tab() == Some(PickerTab::Archived) {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let Some(picker) = model.ui.take_project_picker() else {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            let Some(chosen) = picker.options.get(index).cloned() else {
                // Out of range against the picker this click actually opened: put it back
                // rather than silently discard an open selection.
                model.ui.modal = Some(ActiveModal::ProjectPicker {
                    state: picker,
                    title_edit: None,
                });
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            model.clear_marks();
            model.set_board_scope(chosen);
            model.clear_message();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::SelectNavTab(tab) => {
            if matches!(model.board_location, BoardLocation::Projects)
                && tab != NavTab::Projects
                && model
                    .right_seat()
                    .is_some_and(|right| right.has_unsaved_work())
            {
                model.set_message(DIRTY_TASK_SWITCH_REFUSAL);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let switched = model.select_nav_tab(tab);
            // Slot 2 never changes meaning: with no project selected it opens the
            // picker, and picking it again while its project is open answers the
            // painted `▾` with the same picker. From the read-only archived focus,
            // `2` stays put (the focus already occupies slot 2).
            if !switched && tab == NavTab::ProjectBoard && !model.focus_is_archived() {
                return (apply_board_intent(
                    domain,
                    model,
                    BoardIntent::OpenProjectSelector,
                    snapshot,
                ))
                .map(ArmResult::Handled);
            }
            if switched {
                model.clear_marks();
            }
            model.clear_message();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        other => Ok(ArmResult::Unhandled(other)),
    }
}

pub(super) fn apply_list_pickers(
    domain: &mut DomainState,
    model: &mut BoardModel,
    intent: BoardIntent,
    snapshot: Option<&InvocationSnapshot>,
) -> Result<ArmResult, DomainError> {
    match intent {
        BoardIntent::OpenThreadFilterPicker => {
            if model.ui.project_picker().is_some() || model.ui.recovery.is_some() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.close_command_surface();
            model.close_popup();
            model.close_help();
            if matches!(model.board_location, BoardLocation::Desk) {
                model.open_desk_filter_picker(crate::ui::board::FilterTab::Threads);
            } else {
                model.open_thread_filter_picker();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::OpenHomePicker => {
            if !model.has_several_homes() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.close_command_surface();
            if !model.refuse_home_switch() {
                model.close_help();
                model.open_home_picker();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ConfirmListPicker
            if model.list_picker_kind() == Some(crate::ui::board::ListPickerKind::Home) =>
        {
            model.choose_home();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ConfirmListPicker
            if model.list_picker_kind() == Some(crate::ui::board::ListPickerKind::AddTo) =>
        {
            model.choose_where_to_add();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::OpenProjectsViewPicker => {
            if model.ui.project_picker().is_some() || model.ui.recovery.is_some() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.close_command_surface();
            model.close_popup();
            model.close_help();
            model.open_projects_view_picker();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::OpenAssigneePicker => {
            if model.ui.project_picker().is_some() || model.ui.recovery.is_some() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.close_popup();
            model.close_help();
            // An open edit session owns its assignee draft: `@` opens that field's dropdown
            // rather than writing behind the draft.
            if model.ui.base_mode() == BoardInputMode::TaskPage && model.task_editing() {
                return (apply_board_intent(
                    domain,
                    model,
                    BoardIntent::OpenFormDropdown(CaptureField::Assignee),
                    snapshot,
                ))
                .map(ArmResult::Handled);
            }
            let task_page = model.ui.base_mode() == BoardInputMode::TaskPage
                && model.form.as_ref().is_some_and(BoardForm::is_task);
            if !(task_page || model.ui.base_mode() == BoardInputMode::Normal)
                || model.projects_overview()
            {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let ids: Vec<Uuid> = model
                .verb_target_ids()
                .into_iter()
                .filter(|id| domain.get(*id).is_some_and(|task| !task.is_notice()))
                .collect();
            if ids.is_empty() {
                model.set_message(NO_SELECTION);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let current = model
                .selected_id()
                .filter(|id| ids.contains(id))
                .or_else(|| ids.first().copied())
                .and_then(|id| domain.get(id))
                .and_then(Task::assigned);
            model.clear_message();
            model.open_assignee_picker(ids, current);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::OpenEnvPicker => {
            super::envs::open_env_picker(domain, model);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ConfirmListPicker
            if model.list_picker_kind() == Some(crate::ui::board::ListPickerKind::Env) =>
        {
            super::envs::confirm_env_picker(domain, model).map(ArmResult::Handled)
        }
        BoardIntent::OpenCheckoutPicker => {
            super::checkout::open_checkout_picker(domain, model);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ConfirmListPicker
            if model.list_picker_kind() == Some(crate::ui::board::ListPickerKind::Checkout) =>
        {
            super::checkout::confirm_checkout_picker(domain, model).map(ArmResult::Handled)
        }
        BoardIntent::OpenBasePicker => {
            if model.ui.project_picker().is_some() || model.ui.recovery.is_some() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.close_popup();
            model.close_help();
            let task_page = model.ui.base_mode() == BoardInputMode::TaskPage
                && model.form.as_ref().is_some_and(BoardForm::is_task);
            let edit_draft =
                (model.task_editing() || model.capture_draft_open()) && model.form.is_some();
            if !(task_page || edit_draft || model.ui.base_mode() == BoardInputMode::Normal)
                || model.projects_overview()
            {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let ids: Vec<Uuid> = if edit_draft {
                model
                    .form
                    .as_ref()
                    .and_then(BoardForm::task_id)
                    .into_iter()
                    .collect()
            } else {
                model
                    .verb_target_ids()
                    .into_iter()
                    .filter(|id| domain.get(*id).is_some_and(|task| !task.is_notice()))
                    .collect()
            };
            if ids.is_empty() && !edit_draft {
                model.set_message(NO_SELECTION);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let repository = if edit_draft {
                let form = model.form.as_ref();
                let env = match ids.first().and_then(|id| domain.get(*id)) {
                    Some(task) => task.env.as_ref(),
                    None => form.and_then(|form| form.env.as_ref()),
                };
                let scope = form.map(|form| &form.scope);
                Repository::of(domain, scope.unwrap_or(&TaskScope::Global), env)
            } else {
                base_target_project(domain, &ids)
            };
            let repository = match repository {
                Ok(repository) => repository,
                Err(message) => {
                    model.set_message(message);
                    return Ok(ArmResult::Handled(IntentOutcome::None));
                }
            };
            let current = if edit_draft {
                model.form.as_ref().and_then(|form| form.base.clone())
            } else {
                ids.first()
                    .and_then(|id| domain.get(*id))
                    .and_then(|task| task.base.clone())
            };
            model.clear_message();
            model.open_base_picker(ids, current, repository, edit_draft);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::OpenOnPicker => {
            if model.ui.project_picker().is_some() || model.ui.recovery.is_some() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.close_popup();
            model.close_help();
            open_on_picker(domain, model);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::OpenAfterPicker => {
            if model.ui.project_picker().is_some() || model.ui.recovery.is_some() {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.close_popup();
            model.close_help();
            let task_page = model.ui.base_mode() == BoardInputMode::TaskPage
                && model.form.as_ref().is_some_and(BoardForm::is_task);
            let edit_draft =
                (model.task_editing() || model.capture_draft_open()) && model.form.is_some();
            if !(task_page || edit_draft || model.ui.base_mode() == BoardInputMode::Normal)
                || model.projects_overview()
            {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let ids: Vec<Uuid> = if edit_draft {
                model
                    .form
                    .as_ref()
                    .and_then(BoardForm::task_id)
                    .into_iter()
                    .collect()
            } else {
                model
                    .verb_target_ids()
                    .into_iter()
                    .filter(|id| domain.get(*id).is_some_and(|task| !task.is_notice()))
                    .collect()
            };
            if ids.is_empty() && !edit_draft {
                model.set_message(NO_SELECTION);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let first = ids.first().and_then(|id| domain.get(*id));
            let (current, scope) = if edit_draft {
                let form = model.form.as_ref().expect("edit draft has a form");
                let current = AfterKey::all(&form.after, &form.after_ids, domain);
                (current, form.scope.clone())
            } else {
                (
                    first
                        .filter(|_| ids.len() == 1)
                        .map(|task| AfterKey::all(&task.after, &task.after_ids, domain))
                        .unwrap_or_default(),
                    first.map_or(TaskScope::Global, |task| task.scope.clone()),
                )
            };
            let own = first
                .and_then(|task| task.name())
                .filter(|_| ids.len() == 1);
            model.clear_message();
            model.open_after_picker(ids, current, &scope, edit_draft, own);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::OpenBeforeTask(number) => {
            let Some(task) = domain.task_by_number(number) else {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            if model.form.is_some() && model.has_unsaved_work() {
                model.set_message(DIRTY_TASK_SWITCH_REFUSAL);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let (id, scope) = (task.id, task.scope.clone());
            // The page follows the board selection, so the board moves to the task's own
            // project (or the desk) when the current one does not paint it. Selection only
            // rests on a painted row: a task hidden there too opens without moving it.
            if !model.visible_ids().contains(&id) {
                model.clear_marks();
                model.set_board_scope(match scope {
                    TaskScope::Project { path } => ProjectScopeOption::Project(PathBuf::from(path)),
                    TaskScope::Global => ProjectScopeOption::Home,
                });
            }
            if model.visible_ids().contains(&id) {
                model.select_row(id);
            }
            open_full_task_page(domain, model, id);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::AfterPickerPin => {
            model.toggle_after_pin();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::AfterPickerClear => {
            model.clear_after_pins();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::SelectListOption(index)
            if model.list_picker_kind() == Some(crate::ui::board::ListPickerKind::After) =>
        {
            if model.select_list_picker_option(index) {
                model.toggle_after_pin();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ConfirmListPicker
            if model.list_picker_kind() == Some(crate::ui::board::ListPickerKind::After) =>
        {
            let Some(target) = model
                .ui
                .picker_state()
                .and_then(|picker| picker.after_target.clone())
            else {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            let after = match target.ids.as_slice() {
                [id] if !target.edit_draft => domain
                    .get(*id)
                    .map(|task| target.applied_to(&task.after, &task.after_ids, domain))
                    .unwrap_or_default(),
                // Several tasks take one list, whatever each had.
                [_, _, ..] => target.pinned_now(domain),
                _ => model
                    .form
                    .as_ref()
                    .map(|form| target.applied_to(&form.after, &form.after_ids, domain))
                    .unwrap_or_else(|| target.pinned_now(domain)),
            };
            let (after, after_ids) = AfterKey::apart(&after);
            // A refusal (a loop, or a task done meanwhile) keeps the picker open.
            let checked = match target.ids.as_slice() {
                [] => domain
                    .check_new_after(&after)
                    .and_then(|()| domain.check_after_ids(None, &after_ids)),
                ids if target.edit_draft => domain
                    .check_after(ids[0], &after)
                    .and_then(|()| domain.check_after_ids(Some(ids[0]), &after_ids)),
                ids => {
                    let mut work = domain.clone();
                    let set = work.set_after_named(ids, &after, Some(&after_ids));
                    set.map(|_| ())
                }
            };
            if let Err(error) = checked {
                model.set_message(error.to_string());
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.close_after_picker();
            if target.edit_draft {
                if let Some(form) = model.form.as_mut() {
                    form.after = after;
                    form.after_ids = after_ids;
                    form.focus = CaptureField::After;
                    form.editing = true;
                    model.set_page(PageFocus::Field(CaptureField::After, FieldState::Select));
                }
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let changed = domain.set_after_named(&target.ids, &after, Some(&after_ids))?;
            model.clear_marks();
            if !changed {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let subject = match target.ids.as_slice() {
                [id] => domain
                    .get(*id)
                    .and_then(|task| task.board_identifier())
                    .unwrap_or_else(|| "task".to_string()),
                ids => format!("{} tasks", ids.len()),
            };
            let named = render::prerequisites(&[], &after_ids, domain.tasks()).into_iter();
            let numbered = after.iter().map(|number| format!("T{number}"));
            let named = numbered.chain(named.map(|it| it.name.to_string()));
            let named: Vec<String> = named.collect();
            model.set_message(match named.is_empty() {
                true => format!("{subject} runs after nothing"),
                false => format!("{subject} runs after {}", named.join(", ")),
            });
            Ok(ArmResult::Handled(IntentOutcome::Persist))
        }
        BoardIntent::ChainAfter => {
            model.close_popup();
            let ids = if model.bulk_verb_active() {
                model.marked_in_order()
            } else {
                Vec::new()
            };
            if ids.len() < 2 {
                model.set_message(CHAIN_NEEDS_MARKS);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if let Err(error) = domain.chain_after(&ids) {
                model.set_message(error.to_string());
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            model.clear_marks();
            let chain = ids
                .iter()
                .filter_map(|id| domain.get(*id).and_then(|task| task.board_identifier()))
                .collect::<Vec<_>>()
                .join(" → ");
            model.sync_from_domain(domain);
            model.set_message(format!("chained {chain}"));
            Ok(ArmResult::Handled(IntentOutcome::Persist))
        }
        BoardIntent::RemoveAssigneeName => {
            Ok(ArmResult::Handled(remove_assignee_name(domain, model)))
        }
        BoardIntent::ListPickerUndo => (undo_assignee_name(domain, model)).map(ArmResult::Handled),
        BoardIntent::ListPickerNext => {
            model.move_list_picker(true);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ListPickerPrev => {
            model.move_list_picker(false);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ListPickerTabNext | BoardIntent::ListPickerTabPrev => {
            if !model.switch_list_picker_tab(None, intent == BoardIntent::ListPickerTabNext) {
                model.move_list_picker(intent == BoardIntent::ListPickerTabNext);
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::SelectListPickerTab(tab) => {
            model.switch_list_picker_tab(Some(tab), true);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ListPickerQueryInsert(character) => {
            model.list_picker_query_insert(character);
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ListPickerQueryInsertText(text) => {
            model.list_picker_query_insert_text(&flatten_line_breaks(&text));
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ListPickerQueryBackspace => {
            model.list_picker_query_backspace();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ListPickerQueryDeleteWord => {
            model.list_picker_query_delete_word();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::SelectListOption(index) => {
            // Mouse-only jump onto a visible picker row, same discipline as
            // `SelectCommand`/`SelectProjectOption`: name the row directly.
            if model.select_list_picker_option(index) {
                return (apply_board_intent(
                    domain,
                    model,
                    BoardIntent::ConfirmListPicker,
                    snapshot,
                ))
                .map(ArmResult::Handled);
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::ConfirmListPicker
            if model.list_picker_kind() == Some(crate::ui::board::ListPickerKind::Base) =>
        {
            let Some((_, option)) = model.selected_list_picker_option() else {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            let ListPickerValue::Base(base) = option.value else {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            let Some(target) = model.close_base_picker() else {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            if target.edit_draft {
                if let Some(form) = model.form.as_mut() {
                    form.base = base;
                    form.focus = CaptureField::Base;
                    form.editing = true;
                    model.set_page(PageFocus::Field(CaptureField::Base, FieldState::Select));
                }
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            if let Some(branch) = base.as_deref() {
                for id in &target.ids {
                    let Some(task) = domain.get(*id) else {
                        model.set_message("base requires a project task");
                        return Ok(ArmResult::Handled(IntentOutcome::None));
                    };
                    let checked =
                        model
                            .linked_branches
                            .check(domain, &task.scope, task.env.as_ref(), branch);
                    if let Err(message) = checked {
                        model.set_message(message);
                        return Ok(ArmResult::Handled(IntentOutcome::None));
                    }
                }
            }
            let changed = domain.set_base_batch(&target.ids, base.clone())?;
            model.clear_marks();
            if !changed {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            let subject = match target.ids.as_slice() {
                [id] => domain
                    .get(*id)
                    .and_then(|task| task.number)
                    .map_or_else(|| "task".to_string(), |number| format!("T{number}")),
                ids => format!("{} tasks", ids.len()),
            };
            model.set_message(match base {
                Some(branch) => format!("set {subject} base to {branch}"),
                None => format!("set {subject} base to default"),
            });
            Ok(ArmResult::Handled(IntentOutcome::Persist))
        }
        BoardIntent::ConfirmListPicker
            if model.list_picker_kind() == Some(crate::ui::board::ListPickerKind::Assignee) =>
        {
            let Some((_, option)) = model.selected_list_picker_option() else {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            let assignee = match option.value {
                ListPickerValue::Assignee(assignee) => assignee,
                ListPickerValue::TypedName => match model.typed_picker_value() {
                    Some(Ok(ListPickerValue::Assignee(assignee))) => assignee,
                    Some(Err(refusal)) => {
                        model.set_message(refusal);
                        return Ok(ArmResult::Handled(IntentOutcome::None));
                    }
                    _ => {
                        model.set_message(TYPE_A_NAME_FIRST);
                        return Ok(ArmResult::Handled(IntentOutcome::None));
                    }
                },
                _ => return Ok(ArmResult::Handled(IntentOutcome::None)),
            };
            let Some(target) = model.close_assignee_picker() else {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            };
            let changed = domain.assign_batch(&target.ids, assignee.clone())?;
            model.clear_marks();
            if !changed {
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // Every task already had the name: the assignment only put it back on the list.
            if let Some(UndoEntry::ShowAssignee { name, .. }) = domain.last_undo() {
                model.set_message(format!(
                    "{} back on the list",
                    crate::domain::display_name(name)
                ));
                return Ok(ArmResult::Handled(IntentOutcome::Persist));
            }
            let subject = match target.ids.as_slice() {
                [id] => domain
                    .get(*id)
                    .and_then(|task| task.number)
                    .map_or_else(|| "task".to_string(), |number| format!("T{number}")),
                ids => format!("{} tasks", ids.len()),
            };
            model.set_message(match assignee {
                Some(assignee) => format!(
                    "assigned {subject} to {}",
                    crate::ui::render::assignee_handle(&assignee.name)
                ),
                None => format!("unassigned {subject}"),
            });
            Ok(ArmResult::Handled(IntentOutcome::Persist))
        }
        BoardIntent::ConfirmListPicker
            if model.list_picker_kind() == Some(crate::ui::board::ListPickerKind::WaitingOn) =>
        {
            (confirm_on_picker(domain, model)).map(ArmResult::Handled)
        }
        BoardIntent::ConfirmListPicker => {
            let drops_project_preview = model.projects_preview_active()
                && model.list_picker_kind() == Some(crate::ui::board::ListPickerKind::ProjectsView)
                && model
                    .visible_list_picker_options()
                    .get(model.list_picker_selected())
                    .is_some_and(|(_, option)| {
                        matches!(
                            &option.value,
                            ListPickerValue::ProjectsOverview
                                | ListPickerValue::ProjectsThread(_)
                                | ListPickerValue::ProjectsAssignee(_)
                        )
                    });
            if drops_project_preview
                && model
                    .right_seat()
                    .is_some_and(|right| right.has_unsaved_work())
            {
                model.set_message(DIRTY_TASK_SWITCH_REFUSAL);
                return Ok(ArmResult::Handled(IntentOutcome::None));
            }
            // The order the user was looking at, before the choice changes the lens: the
            // cursor's nearest survivor is read in it.
            let previous = model.selection_id;
            let previous_visible = model.visible_ids();
            if let Some(value) = model.confirm_list_picker() {
                model.clear_marks();
                model.reanchor_selection(previous, &previous_visible);
                if matches!(
                    value,
                    ListPickerValue::ProjectsOverview
                        | ListPickerValue::ProjectsThread(_)
                        | ListPickerValue::ProjectsAssignee(_)
                ) || (model.projects_overview()
                    && matches!(
                        value,
                        ListPickerValue::EnvFilterAll
                            | ListPickerValue::EnvFilterLocal
                            | ListPickerValue::EnvFilterOn(_)
                    ))
                {
                    model.wide_stage = WideStage::FullBoard;
                    model.stage_origin = None;
                    model.drop_project_preview();
                }
                model.ui.set_board();
            }
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        BoardIntent::CancelListPicker => {
            model.cancel_list_picker();
            Ok(ArmResult::Handled(IntentOutcome::None))
        }
        other => Ok(ArmResult::Unhandled(other)),
    }
}

/// `Enter` on the task page's BLOCKED or REVIEW top line opens the waiting-on picker for that
/// task; palette **set waiting on…** opens it for the selected task or the marked set. Every
/// target needs an open block or review: one without refuses the whole set.
pub(super) fn open_on_picker(domain: &DomainState, model: &mut BoardModel) {
    let task_page = model.ui.base_mode() == BoardInputMode::TaskPage
        && model.form.as_ref().is_some_and(BoardForm::is_task);
    if !(task_page || model.ui.base_mode() == BoardInputMode::Normal) || model.projects_overview() {
        return;
    }
    // The page acts on its own task; the board on the selection or the marked set.
    let ids: Vec<Uuid> = if task_page {
        model
            .form
            .as_ref()
            .and_then(BoardForm::task_id)
            .into_iter()
            .collect()
    } else {
        model.verb_target_ids()
    }
    .into_iter()
    .filter(|id| domain.get(*id).is_some_and(|task| !task.is_notice()))
    .collect();
    if ids.is_empty() {
        model.set_message(NO_SELECTION);
        return;
    }
    let mut records = Vec::with_capacity(ids.len());
    for id in &ids {
        let Some(task) = domain.get(*id) else {
            continue;
        };
        match task.block.as_ref() {
            Some(block) => records.push((*id, block.key(), block.kind)),
            None => {
                model.set_message(no_open_record(task));
                return;
            }
        }
    }
    let current = match records.as_slice() {
        [(id, _, _)] => domain
            .get(*id)
            .and_then(|task| task.block.as_ref())
            .map(|block| block.on.clone()),
        _ => None,
    };
    model.clear_message();
    model.open_on_picker(OnPickerTarget { records }, current);
}

/// `ctrl+x` in the assignee picker: take the person under the cursor off the list. Tasks keep
/// the name; assigning it again puts it back. Profiles, `@you`, and the fixed rows refuse.
pub(super) fn remove_assignee_name(
    domain: &mut DomainState,
    model: &mut BoardModel,
) -> IntentOutcome {
    if model.list_picker_kind() != Some(crate::ui::board::ListPickerKind::Assignee) {
        return IntentOutcome::None;
    }
    let Some(name) = model.assignee_picker_person() else {
        let agent = matches!(
            model.selected_list_picker_option(),
            Some((_, option)) if matches!(
                &option.value,
                ListPickerValue::Assignee(Some(assignee)) if !assignee.is_person()
            )
        );
        model.set_message(if agent {
            "agents are removed in config.toml"
        } else {
            "only a person's name can be removed"
        });
        return IntentOutcome::None;
    };
    if !domain.hide_assignee(&name) {
        return IntentOutcome::None;
    }
    model.sync_from_domain(domain);
    model.refresh_assignee_picker();
    model.set_message(format!(
        "{} removed from the list",
        crate::domain::display_name(&name)
    ));
    IntentOutcome::Persist
}

/// `ctrl+u` in the assignee picker: undo a name removal on top of the undo stack and show the
/// name again. Any other undo waits until the picker closes.
pub(super) fn undo_assignee_name(
    domain: &mut DomainState,
    model: &mut BoardModel,
) -> Result<IntentOutcome, DomainError> {
    if model.list_picker_kind() != Some(crate::ui::board::ListPickerKind::Assignee) {
        return Ok(IntentOutcome::None);
    }
    let Some(entry @ UndoEntry::HideAssignee { .. }) = domain.last_undo().cloned() else {
        model.set_message("nothing to undo here");
        return Ok(IntentOutcome::None);
    };
    let note = UndoNote::read(domain, &entry);
    domain.undo()?;
    model.sync_from_domain(domain);
    model.refresh_assignee_picker();
    if let Some(note) = note {
        model.set_message(note.message(domain));
    }
    Ok(IntentOutcome::Persist)
}

/// The refusal for a task with no open block or review to change.
pub(super) fn no_open_record(task: &Task) -> String {
    match task.number {
        Some(number) => format!("T{number} has no open block or review"),
        None => "no open block or review".to_string(),
    }
}

/// Enter on the waiting-on picker: change who every target's open record waits on, in place
/// and as one undo entry. A task must be live, and a block never waits on itself. A record
/// closed or replaced since the picker opened refuses the whole set.
pub(super) fn confirm_on_picker(
    domain: &mut DomainState,
    model: &mut BoardModel,
) -> Result<IntentOutcome, DomainError> {
    let Some((_, option)) = model.selected_list_picker_option() else {
        return Ok(IntentOutcome::None);
    };
    let on = match option.value {
        ListPickerValue::WaitingOn(on) => on,
        ListPickerValue::TypedName => match model.typed_picker_value() {
            Some(Ok(ListPickerValue::WaitingOn(on))) => on,
            _ => {
                model.set_message(TYPE_A_NAME_FIRST);
                return Ok(IntentOutcome::None);
            }
        },
        _ => return Ok(IntentOutcome::None),
    };
    let on = match on {
        crate::domain::BlockOn::Other(text) => {
            match crate::domain::block_text(Some(&text), crate::domain::BlockField::On) {
                Ok(Some(text)) => crate::domain::BlockOn::Other(text),
                Ok(None) => crate::domain::BlockOn::You,
                Err(field) => {
                    model.set_message(DomainError::TextTooLong(field).to_string());
                    return Ok(IntentOutcome::None);
                }
            }
        }
        on => on,
    };
    let Some(target) = model
        .ui
        .picker_state()
        .and_then(|picker| picker.on_target.clone())
    else {
        return Ok(IntentOutcome::None);
    };
    if let crate::domain::BlockOn::Task(number) = on {
        let found = domain
            .tasks()
            .iter()
            .find(|task| task.number == Some(number) && !task.soft_deleted && !task.is_notice());
        match found {
            Some(task) if target.records.iter().any(|(id, _, _)| *id == task.id) => {
                model.set_message(format!("T{number} cannot wait on itself"));
                return Ok(IntentOutcome::None);
            }
            Some(_) => {}
            None => {
                model.set_message(format!("T{number} is not on the board"));
                return Ok(IntentOutcome::None);
            }
        }
    }
    let changed_elsewhere = target.records.iter().any(|(id, key, _)| {
        domain
            .get(*id)
            .and_then(|task| task.block.as_ref())
            .map(crate::domain::Block::key)
            .as_ref()
            != Some(key)
    });
    model.close_on_picker();
    if changed_elsewhere {
        model.set_message("that block or review changed elsewhere");
        return Ok(IntentOutcome::None);
    }
    let changes: Vec<(Uuid, crate::domain::BlockOn)> = target
        .records
        .iter()
        .map(|(id, _, _)| (*id, on.clone()))
        .collect();
    let changed = domain.set_on_batch(&changes)?;
    model.clear_marks();
    if !changed {
        return Ok(IntentOutcome::None);
    }
    let subject = match target.records.as_slice() {
        [(id, _, _)] => domain
            .get(*id)
            .and_then(|task| task.number)
            .map_or_else(|| "task".to_string(), |number| format!("T{number}")),
        records => format!("{} tasks", records.len()),
    };
    model.set_message(format!(
        "set {subject} waiting {}",
        crate::activity::on_text(&on)
    ));
    Ok(IntentOutcome::Persist)
}
