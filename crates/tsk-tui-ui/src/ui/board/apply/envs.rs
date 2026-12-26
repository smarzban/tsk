//! Choosing the machine a task runs on.

use uuid::Uuid;

use crate::domain::{DomainError, DomainState, ACTIVE_DISPATCH};
use crate::linked_branches::RUNS_ELSEWHERE;
use crate::scope::projects_elsewhere;
use crate::ui::capture::CaptureField;

use super::super::model::{
    BoardForm, BoardInputMode, BoardModel, EnvPickerTarget, IntentOutcome, LaunchAnswer,
    ListPickerValue,
};
use super::NO_SELECTION;

/// `e` on a board that is linked to no other machine.
pub const NO_ENVIRONMENTS: &str = "no environments linked; tsk env link adds one";

/// `e`, the page's `runs on` and palette **set environment**: choose where the selected task, the
/// marked set, the page's task or the new task's draft runs.
pub(super) fn open_env_picker(domain: &DomainState, model: &mut BoardModel) {
    if model.ui.project_picker().is_some() || model.ui.recovery.is_some() {
        return;
    }
    model.close_popup();
    model.close_help();
    let on_page = model.form.as_ref().is_some_and(BoardForm::is_task)
        && (model.ui.base_mode() == BoardInputMode::TaskPage || model.task_editing());
    let draft = model.capture_draft_open() && model.form.is_some();
    if !(on_page || draft || model.ui.base_mode() == BoardInputMode::Normal)
        || model.projects_overview()
    {
        return;
    }
    if projects_elsewhere() {
        model.set_message(RUNS_ELSEWHERE);
        return;
    }
    let ids: Vec<Uuid> = if draft {
        Vec::new()
    } else if model.task_editing() {
        let form = model.form.as_ref();
        form.and_then(BoardForm::task_id).into_iter().collect()
    } else {
        let targets = model.verb_target_ids().into_iter();
        targets
            .filter(|id| domain.get(*id).is_some_and(|task| !task.is_notice()))
            .collect()
    };
    if !model.env_choice(&ids) {
        model.set_message(NO_ENVIRONMENTS);
        return;
    }
    if let Some(form) = model.form.as_ref().filter(|_| draft) {
        let (current, default) = (form.env.clone(), domain.target_for(&form.scope, None));
        model.clear_message();
        model.open_env_picker(EnvPickerTarget::Draft, current.as_ref(), Some(&default));
        return;
    }
    let tasks: Vec<_> = ids.iter().filter_map(|id| domain.get(*id)).collect();
    let Some(first) = tasks.first() else {
        model.set_message(NO_SELECTION);
        return;
    };
    // Said before the choice, not after it. The save checks again.
    let running = |task: &&&crate::domain::Task| {
        let run = task.dispatch.as_ref();
        run.is_some_and(|run| !run.cleaned)
    };
    if let Some(task) = tasks.iter().find(running) {
        let which = task.board_identifier().filter(|_| tasks.len() > 1);
        let which = which.map(|which| format!("{which}: ")).unwrap_or_default();
        model.set_message(format!("{which}{ACTIVE_DISPATCH}"));
        return;
    }
    let cursor = model.selected_id().filter(|id| ids.contains(id));
    let current = cursor.and_then(|id| domain.get(id)).unwrap_or(first);
    let current = current.env.clone();
    let mut defaults = tasks
        .iter()
        .map(|task| domain.target_for(&task.scope, None));
    let default = defaults
        .next()
        .filter(|one| defaults.all(|other| other == *one));
    model.clear_message();
    let target = EnvPickerTarget::Tasks(ids);
    model.open_env_picker(target, current.as_ref(), default.as_ref());
}

/// `Enter` on the environment picker. The choice is one undo step for a marked set too, and is
/// saved at once on a page being edited: the page keeps no draft of it.
pub(super) fn confirm_env_picker(
    domain: &mut DomainState,
    model: &mut BoardModel,
) -> Result<IntentOutcome, DomainError> {
    let Some((_, option)) = model.selected_list_picker_option() else {
        return Ok(IntentOutcome::None);
    };
    let ListPickerValue::Env(env) = option.value else {
        return Ok(IntentOutcome::None);
    };
    let picker = model.ui.close_picker();
    let Some(target) = picker.and_then(|picker| picker.env_target) else {
        return Ok(IntentOutcome::None);
    };
    let launch = match target {
        EnvPickerTarget::Launch { id, again } => env.clone().map(|env| (id, again, env)),
        _ => None,
    };
    let ids = match target {
        EnvPickerTarget::Draft => {
            if let Some(form) = model.form.as_mut() {
                form.env = env;
                model.focus_form_field(CaptureField::Env);
            }
            return Ok(IntentOutcome::None);
        }
        EnvPickerTarget::Tasks(ids) => ids,
        EnvPickerTarget::Launch { id, .. } => vec![id],
    };
    let changed = domain.set_env_batch(&ids, env.clone())?;
    // Only now: a refused choice answers nothing.
    if let Some((id, again, env)) = launch {
        model.launch_answer = Some(LaunchAnswer { id, again, env });
    }
    model.clear_marks();
    if model.task_editing() {
        model.focus_form_field(CaptureField::Env);
    }
    if !changed {
        return Ok(IntentOutcome::None);
    }
    let subject = match ids.as_slice() {
        [id] => {
            let task = domain.get(*id).and_then(|task| task.board_identifier());
            format!("{} runs", task.unwrap_or_else(|| "task".to_string()))
        }
        ids => format!("{} tasks run", ids.len()),
    };
    model.set_message(match env {
        Some(env) => format!("{subject} on {}", model.env_paint().label(&env)),
        None => format!("{subject} on the default"),
    });
    Ok(IntentOutcome::Persist)
}
