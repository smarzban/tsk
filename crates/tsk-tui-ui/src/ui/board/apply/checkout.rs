//! Choosing where a task's agent works.

use uuid::Uuid;

use crate::domain::{DomainError, DomainState};
use crate::ui::capture::CaptureField;

use super::super::model::{
    BoardForm, BoardInputMode, BoardModel, CheckoutPickerTarget, IntentOutcome, ListPickerValue,
};
use super::NO_SELECTION;

/// The page's checkout field and palette **set checkout**: choose for the selected task, the marked
/// set, the page's task or the new task's draft.
pub(super) fn open_checkout_picker(domain: &DomainState, model: &mut BoardModel) {
    if model.ui.project_picker().is_some() || model.ui.recovery.is_some() {
        return;
    }
    model.close_popup();
    model.close_help();
    let on_page = model.ui.base_mode() == BoardInputMode::TaskPage
        && model.form.as_ref().is_some_and(BoardForm::is_task);
    let draft = model
        .form
        .as_ref()
        .filter(|_| model.task_editing() || model.capture_draft_open());
    if !(on_page || draft.is_some() || model.ui.base_mode() == BoardInputMode::Normal)
        || model.projects_overview()
    {
        return;
    }
    let (target, current) = match draft {
        Some(form) => {
            let ids = form.task_id().into_iter().collect();
            let edit_draft = true;
            (CheckoutPickerTarget { ids, edit_draft }, form.checkout)
        }
        None => {
            let ids: Vec<Uuid> = model
                .verb_target_ids()
                .into_iter()
                .filter(|id| domain.get(*id).is_some_and(|task| !task.is_notice()))
                .collect();
            let cursor = model.selected_id().filter(|id| ids.contains(id));
            let Some(first) = cursor.or_else(|| ids.first().copied()) else {
                model.set_message(NO_SELECTION);
                return;
            };
            let current = domain.get(first).and_then(|task| task.checkout);
            let edit_draft = false;
            (CheckoutPickerTarget { ids, edit_draft }, current)
        }
    };
    model.clear_message();
    model.open_checkout_picker(target, current);
}

/// `Enter` on the checkout picker. An edit session keeps the choice as a draft; anywhere else it is
/// one undo step, for a marked set too.
pub(super) fn confirm_checkout_picker(
    domain: &mut DomainState,
    model: &mut BoardModel,
) -> Result<IntentOutcome, DomainError> {
    let Some((_, option)) = model.selected_list_picker_option() else {
        return Ok(IntentOutcome::None);
    };
    let ListPickerValue::Checkout(checkout) = option.value else {
        return Ok(IntentOutcome::None);
    };
    let picker = model.ui.close_picker();
    let Some(target) = picker.and_then(|picker| picker.checkout_target) else {
        return Ok(IntentOutcome::None);
    };
    if target.edit_draft {
        if let Some(form) = model.form.as_mut() {
            form.checkout = checkout;
            model.focus_form_field(CaptureField::Checkout);
        }
        return Ok(IntentOutcome::None);
    }
    let changed = domain.set_checkout_batch(&target.ids, checkout)?;
    model.clear_marks();
    if !changed {
        return Ok(IntentOutcome::None);
    }
    let subject = match target.ids.as_slice() {
        [id] => domain
            .get(*id)
            .and_then(|task| task.board_identifier())
            .unwrap_or_else(|| "task".to_string()),
        ids => format!("{} tasks", ids.len()),
    };
    let to = checkout.map_or("default", |checkout| checkout.name());
    model.set_message(format!("set {subject} checkout to {to}"));
    Ok(IntentOutcome::Persist)
}
