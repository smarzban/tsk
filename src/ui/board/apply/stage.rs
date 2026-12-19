//! Wide-slider stage transitions and task-page opening helpers.

use std::path::PathBuf;

use uuid::Uuid;

use crate::domain::{DomainError, DomainState};
use crate::ui::capture::CaptureField;
use crate::ui::input::BoardIntent;
use crate::ui::queue::GroupTarget;
use crate::ui::tier::WideStage;

use super::super::model::PageFocus;
use super::super::model::{
    BoardForm, BoardInputMode, BoardModel, IntentOutcome, ProjectScopeOption,
    DIRTY_TASK_SWITCH_REFUSAL,
};

/// Move the slider one stage to the right. Stages A, G and F need a selected task; the
/// pane binds (or rebinds) its page to the selection on the way into G.
pub(super) fn stage_right(domain: &DomainState, model: &mut BoardModel) {
    // A nested project board is painted in the outer task column, so its ordinary FullBoard
    // stage is exposed to input as a narrow Rail. Keep that translation local: a right arrow
    // opens the nested task page, never an unpainted intermediate Split stage.
    if model.preview_seat {
        if model.wide_stage != WideStage::FullTask {
            if let Some(id) = model.selected_id().filter(|id| domain.get(*id).is_some()) {
                open_full_task_page(domain, model, id);
            }
        }
        return;
    }
    if model.projects_overview() {
        match model.wide_stage {
            WideStage::FullBoard | WideStage::Split => {
                if model.bind_project_preview() {
                    model.wide_stage = match model.wide_stage {
                        WideStage::FullBoard => WideStage::Split,
                        WideStage::Split => WideStage::Rail,
                        WideStage::Rail | WideStage::FullTask => unreachable!(),
                    };
                }
            }
            WideStage::Rail | WideStage::FullTask => {}
        }
        return;
    }
    match model.wide_stage {
        WideStage::FullBoard => {
            if model.selected_id().is_some() {
                model.wide_stage = WideStage::Split;
            }
        }
        WideStage::Split => {
            if model.selected_id().is_some() {
                bind_selected_task_page(domain, model);
                model.wide_stage = WideStage::Rail;
            }
        }
        WideStage::Rail => {
            // A disk merge can remove the task G is showing; the parked form still pins it
            // as the selection, so ask the domain, not the pin. F needs a live task.
            if model
                .selected_id()
                .is_some_and(|id| domain.get(id).is_some())
            {
                model.stage_origin = Some(WideStage::Rail);
                model.wide_stage = WideStage::FullTask;
            }
        }
        WideStage::FullTask => {}
    }
}

/// Move the slider one stage to the left. The page session is parked, never dropped: G → A
/// keeps the pane bound to the same task (a dirty draft included), and F always returns to G.
pub(super) fn stage_left(model: &mut BoardModel) {
    // The nested board has no painted intermediate stages. Its page-owned left arrow returns to
    // the preview board; the outer app handles the board-owned left arrow and returns to the
    // projects index.
    if model.preview_seat {
        if model.wide_stage == WideStage::FullTask {
            leave_task_page(model);
        } else {
            model.wide_stage = WideStage::FullBoard;
            model.stage_origin = None;
        }
        return;
    }
    if model.projects_overview() {
        match model.wide_stage {
            WideStage::FullBoard => {}
            WideStage::Split => {
                if model
                    .right_seat()
                    .is_some_and(|right| right.has_unsaved_work())
                {
                    model.set_message(DIRTY_TASK_SWITCH_REFUSAL);
                } else {
                    model.wide_stage = WideStage::FullBoard;
                    model.drop_project_preview();
                }
            }
            WideStage::Rail => {
                model.clear_project_preview_ephemeral_state();
                model.wide_stage = WideStage::Split;
            }
            WideStage::FullTask => {
                model.stage_origin = None;
                model.wide_stage = WideStage::FullBoard;
                model.drop_project_preview();
            }
        }
        return;
    }
    match model.wide_stage {
        WideStage::FullBoard => {}
        WideStage::Split => model.wide_stage = WideStage::FullBoard,
        WideStage::Rail => model.wide_stage = WideStage::Split,
        WideStage::FullTask => {
            model.stage_origin = None;
            model.wide_stage = WideStage::Rail;
        }
    }
}

/// Enter the task-owned stage nearest to the current board-owned one, when a task-side
/// action (a field edit from the board) needs the task to own input.
pub(super) fn enter_task_stage(model: &mut BoardModel) {
    match model.wide_stage {
        WideStage::FullBoard => {
            model.stage_origin = Some(WideStage::FullBoard);
            model.wide_stage = WideStage::FullTask;
        }
        WideStage::Split => model.wide_stage = WideStage::Rail,
        WideStage::Rail | WideStage::FullTask => {}
    }
}

/// Close the task page from a task-owned stage. F returns to the stage `Enter` left; G
/// returns to A. A page that returns to the bare board is closed, one that returns to a
/// pane-bearing stage stays parked so its scroll and step cursor survive.
pub(super) fn leave_task_page(model: &mut BoardModel) {
    let target = match model.wide_stage {
        WideStage::FullTask => model.stage_origin.take().unwrap_or(WideStage::FullBoard),
        WideStage::Rail => WideStage::Split,
        stage @ (WideStage::Split | WideStage::FullBoard) => stage,
    };
    model.stage_origin = None;
    model.wide_stage = target;
    if target == WideStage::FullBoard {
        model.form = None;
        if model.quick_add.is_some() {
            model.ui.set_quick_add();
        } else {
            model.ui.set_board();
        }
    }
    model.clear_message();
}

/// Make sure the task page is bound to the selected task before a task-owned stage paints it.
pub(super) fn bind_selected_task_page(domain: &DomainState, model: &mut BoardModel) {
    // `BoardModel::input_mode()` reports Normal while a task form is parked, so every
    // refocus route must restore the raw TaskPage mode before task input can dispatch.
    let Some(id) = model.selected_id() else {
        return;
    };
    if model.edit_target() != Some(id) || model.ui.base_mode() != BoardInputMode::TaskPage {
        open_task_page_on(domain, model, id);
    }
}

/// Open the full task page (stage F) on `id`, remembering the stage it left. Shared by the
/// keyboard route (`Enter`) and the mouse route (a row double-click).
pub(super) fn open_full_task_page(domain: &DomainState, model: &mut BoardModel, id: Uuid) {
    if domain.get(id).is_none() {
        return;
    }
    if model.wide_stage != WideStage::FullTask {
        model.stage_origin = Some(model.wide_stage);
    }
    if model.edit_target() != Some(id) || model.ui.base_mode() != BoardInputMode::TaskPage {
        open_task_page_on(domain, model, id);
    }
    model.wide_stage = WideStage::FullTask;
}

pub(super) fn open_task_page_on(domain: &DomainState, model: &mut BoardModel, id: Uuid) {
    let Some(task) = domain.get(id) else {
        return;
    };
    model.close_popup();
    model.close_command_surface();
    model.close_help();
    // The page replaces the peek: both would otherwise describe the same task twice.
    model.detail_open = None;
    let form = BoardForm::task(
        task,
        model.this_repo.as_deref(),
        model.snapshot.tasks(),
        CaptureField::Title,
        model.snapshot.archived_projects(),
        &model.agent_names,
    );
    model.form = Some(form);
    model.ui.set_page(PageFocus::View);
    model.clear_message();
}

/// Enter or a double-click on a group sub-header: open its project's board, the desk, or
/// its thread's or assignee's cross-project view. A preview seat cannot leave the projects tab itself, so
/// it hands the request to the outer board.
pub(super) fn open_group_target(
    model: &mut BoardModel,
    target: GroupTarget,
) -> Result<IntentOutcome, DomainError> {
    // Nothing to open leaves the search, marks, and fold untouched.
    if !model.group_target_opens(&target) {
        return Ok(IntentOutcome::None);
    }
    if model.preview_seat {
        model.outer_request = Some(BoardIntent::OpenGroupTarget(target));
        return Ok(IntentOutcome::None);
    }
    if model
        .right_seat()
        .is_some_and(|right| right.has_unsaved_work())
    {
        model.set_message(DIRTY_TASK_SWITCH_REFUSAL);
        return Ok(IntentOutcome::None);
    }
    model.clear_marks();
    match target {
        GroupTarget::Project(path) => {
            model.set_board_scope(ProjectScopeOption::Project(PathBuf::from(path)))
        }
        GroupTarget::Desk => model.set_board_scope(ProjectScopeOption::Home),
        GroupTarget::Thread(name) => model.open_thread_view(name),
        GroupTarget::Assignee(name) => model.open_assignee_view(name),
        GroupTarget::None => {}
    }
    model.clear_message();
    Ok(IntentOutcome::None)
}
