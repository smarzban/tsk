use crate::context::InvocationSnapshot;
use crate::domain::{DomainError, DomainState};
use crate::save_recovery::SaveRecovery;
use crate::ui::board::{
    apply_intent, resolve_board_command, BoardInputMode, BoardModel, IntentOutcome, SaveResolution,
};
use crate::ui::capture::TITLE_REQUIRED_MESSAGE;
use crate::ui::input::BoardIntent;

/// One board intent plus the persistence baseline it must recover to on a failed save.
pub struct BoardSaveContext<'a> {
    pub baseline: DomainState,
    pub intent: BoardIntent,
    pub snapshot: Option<&'a InvocationSnapshot>,
}

/// Resolve a failed save on the board that owns it, which need not be the board the user
/// answered from: a project preview parked by a narrowing frame keeps its held form and
/// drafts while the visible board shows a proxy of its banner (and the reverse after the
/// frame widens). Owners unwind their session; proxies only take the banner down.
fn resolve_save_recovery(model: &mut BoardModel, domain: &DomainState, resolution: SaveResolution) {
    let seat_owns = model
        .preview_seat_mut()
        .is_some_and(|seat| seat.owns_save_recovery());
    // A board answering with no other owner in sight owns it.
    let outer_owns =
        model.owns_save_recovery() || (!seat_owns && !model.shows_save_recovery_proxy());
    let retried = resolution == SaveResolution::Retried;
    let before_sync = |board: &mut BoardModel| {
        if retried {
            board.release_task_edit_save();
        }
    };
    let after_sync = |board: &mut BoardModel| {
        board.finish_form_assignee_sync(retried);
        board.finish_form_base_sync(retried);
        board.finish_form_after_sync(retried);
        let cancelled_quick_add = board.end_save_recovery(resolution);
        if retried && !board.has_saved_task() {
            board.set_message("saved");
        } else if !retried && !cancelled_quick_add {
            board.set_message("save cancelled");
        }
    };
    let proxy_message = if retried { "saved" } else { "save cancelled" };
    if outer_owns {
        before_sync(model);
    }
    if seat_owns {
        before_sync(model.preview_seat_mut().expect("seat owns recovery"));
    }
    // The outer sync carries the preview seat with it.
    model.sync_from_domain(domain);
    if outer_owns {
        after_sync(model);
    } else if model.shows_save_recovery_proxy() {
        model.end_proxy_save_recovery();
        model.set_message(proxy_message);
    }
    if let Some(seat) = model.preview_seat_mut() {
        if seat_owns {
            after_sync(seat);
        } else if seat.shows_save_recovery_proxy() {
            seat.end_proxy_save_recovery();
            seat.set_message(proxy_message);
        }
    }
}

/// Apply one board intent through the save-recovery boundary.
///
/// A failed save transfers the working state into [`SaveRecovery`] and leaves the caller's
/// domain empty until explicit Retry promotes that state or Cancel restores the baseline. The
/// board model continues to render the retained working snapshot throughout recovery.
pub fn apply_board_intent_with_save_recovery(
    domain: &mut DomainState,
    model: &mut BoardModel,
    recovery: &mut SaveRecovery<DomainState>,
    context: BoardSaveContext<'_>,
    mut persist: impl FnMut(&mut DomainState) -> Result<(), String>,
) -> Result<IntentOutcome, DomainError> {
    let BoardSaveContext {
        baseline,
        intent,
        snapshot,
    } = context;
    // Resolve a command-surface confirmation before the recovery gate, so the surface
    // dispatches the same intent the direct route would and gains no exemption.
    let Some(intent) = resolve_board_command(model, intent) else {
        return Ok(IntentOutcome::None);
    };
    if recovery.is_pending() {
        match intent {
            // A failed save must be resolved through Retry or Cancel. Ctrl+Q is unmapped in
            // SaveRecovery, and a Help card opened over recovery cannot bypass that gate.
            BoardIntent::Quit => return Ok(IntentOutcome::None),
            BoardIntent::RetrySave => {
                // The mouse hands this intent in already resolved, so close the surface here
                // exactly as the keyboard's ConfirmCommand route does.
                model.close_command_surface();
                if let Some(working) = recovery.retry(|working| persist(working)) {
                    *domain = working;
                    resolve_save_recovery(model, domain, SaveResolution::Retried);
                    return Ok(IntentOutcome::Persisted);
                }
                model.begin_save_recovery(recovery.error().unwrap_or("save failed"));
                return Ok(IntentOutcome::None);
            }
            BoardIntent::CancelSave => {
                model.close_command_surface();
                *domain = recovery.cancel().expect("pending recovery has a baseline");
                // The failed mutation may have dropped the footer's undo hint; the baseline
                // decides whether it is live again.
                model.restore_undo_hint_before_save();
                resolve_save_recovery(model, domain, SaveResolution::Cancelled);
                return Ok(IntentOutcome::None);
            }
            // Navigation and presentation state mutate nothing.
            BoardIntent::SelectNext
            | BoardIntent::SelectPrev
            | BoardIntent::ToggleMarkMode
            | BoardIntent::MarkClear
            | BoardIntent::SelectIndex(_)
            | BoardIntent::FocusBoardAndSelectIndex(_)
            | BoardIntent::ListScrollTo(_)
            | BoardIntent::PageScrollTo(_)
            | BoardIntent::OpenCommandPalette
            | BoardIntent::CommandNext
            | BoardIntent::CommandPrev
            | BoardIntent::CommandQueryInsert(_)
            | BoardIntent::CommandQueryInsertText(_)
            | BoardIntent::CommandQueryBackspace
            | BoardIntent::CommandQueryDeleteWord
            | BoardIntent::CloseCommandSurface
            | BoardIntent::OpenHelp
            | BoardIntent::CloseHelp
            | BoardIntent::HelpQueryInsert(_)
            | BoardIntent::HelpQueryInsertText(_)
            | BoardIntent::HelpQueryBackspace
            | BoardIntent::HelpQueryDeleteWord
            | BoardIntent::HelpScrollUp
            | BoardIntent::HelpScrollDown
            | BoardIntent::CloseLayer
            | BoardIntent::OpenTaskPage
            | BoardIntent::StageRight
            | BoardIntent::StageLeft
            | BoardIntent::PeekDetail
            | BoardIntent::CollapseDetail
            | BoardIntent::PageScrollUp
            | BoardIntent::PageScrollDown
            | BoardIntent::PageWheelScrollUp
            | BoardIntent::PageWheelScrollDown
            | BoardIntent::ToggleDoneDrawer
            | BoardIntent::ToggleArchivedGroup
            | BoardIntent::ToggleInboxGroup
            | BoardIntent::FoldGroup
            | BoardIntent::FoldAllGroups
            | BoardIntent::ToggleMessages
            | BoardIntent::FoldHeader
            | BoardIntent::UnfoldHeader
            | BoardIntent::ClickHeader(_) => return apply_intent(domain, model, intent, None),
            _ => {
                model.begin_save_recovery(recovery.error().unwrap_or("save failed"));
                return Ok(IntentOutcome::None);
            }
        }
    }

    // decision 8: judged against the durable record, before the reducer runs, so no mutation
    // happens and the session (mode, draft, cursor, binding) survives the refusal intact. The
    // caller presents the returned error on the message row. Both save chords on a line
    // editor are this one surface, so they refuse identically: Enter (`ConfirmEdit`)
    // and Shift+Enter (`ConfirmEditNext`).
    if matches!(
        intent,
        BoardIntent::ConfirmEdit | BoardIntent::ConfirmEditNext
    ) {
        if let Some(refusal) = confirm_edit_refusal_against_the_record(&baseline, model) {
            return Err(refusal);
        }
    }

    let holds_task_edit = matches!(
        intent,
        BoardIntent::ConfirmEdit | BoardIntent::ConfirmEditNext
    ) && model.edit_target().is_some()
        // New-step adds own their save state. Existing-step renames belong to the task session,
        // so Shift+Enter must retain that complete form through the persistence boundary.
        && (model.input_mode() != BoardInputMode::EditStep
            || (intent == BoardIntent::ConfirmEditNext && model.has_active_step_rename()));
    if holds_task_edit {
        model.hold_task_edit_save();
    }
    let outcome = match apply_intent(domain, model, intent, snapshot) {
        Ok(outcome) => outcome,
        Err(error) => {
            if holds_task_edit {
                model.release_task_edit_save();
            }
            return Err(error);
        }
    };
    if outcome != IntentOutcome::Persist {
        if holds_task_edit {
            model.release_task_edit_save();
        }
        return Ok(outcome);
    }
    if let Err(error) = persist(domain) {
        fail_board_save(domain, model, recovery, baseline, error);
        return Ok(IntentOutcome::None);
    }
    model.release_task_edit_save();
    model.sync_from_domain(domain);
    model.finish_form_assignee_sync(true);
    model.finish_form_base_sync(true);
    model.finish_form_after_sync(true);
    Ok(IntentOutcome::Persisted)
}

/// Apply one board intent and present any refusal instead of discarding it.
///
/// A refused intent changes nothing: an open edit keeps its mode, its draft, and its cursor,
/// because the domain rejected before [`crate::ui::board::apply_intent`] could clear them. All
/// this boundary adds is the reason, on the board's message line, so a field that will not
/// close says why. It owns no rule of its own: the domain decides what is
/// refused, and this only presents what came back.
pub(in crate::app) fn apply_board_intent_presenting_rejection(
    domain: &mut DomainState,
    model: &mut BoardModel,
    recovery: &mut SaveRecovery<DomainState>,
    context: BoardSaveContext<'_>,
    persist: impl FnMut(&mut DomainState) -> Result<(), String>,
) -> IntentOutcome {
    match apply_board_intent_with_save_recovery(domain, model, recovery, context, persist) {
        Ok(outcome) => outcome,
        Err(error) => {
            // Safe to write here: every other producer on this line (park, dispatch, save
            // recovery) reports through `Ok`, so nothing that reaches this arm is competing
            // with a message about a different action. The line describes the intent the
            // user just issued, which is this one.
            model.set_message(board_rejection_message(&error));
            IntentOutcome::None
        }
    }
}

/// The line the board shows for a refused intent.
///
/// An empty title borrows Capture's phrasing so both surfaces say the same thing about the
/// same refusal. The two refusals that name a task by uuid get a short human phrase
/// instead: their `Display` spends more than a narrow board's whole message row on an id
/// the user cannot act on. Every other reason falls back to its own `Display`, so a refusal
/// this boundary has never seen is still explained rather than silently swallowed.
pub(in crate::app) fn board_rejection_message(error: &DomainError) -> String {
    match error {
        DomainError::EmptyTitle => TITLE_REQUIRED_MESSAGE.to_string(),
        DomainError::UnknownId(_) => "that task is no longer here".to_string(),
        DomainError::SoftDeleted(_) => "that task is deleted".to_string(),
        other => other.to_string(),
    }
}

/// The intents whose **decision** depends on state another actor may have changed, and which
/// therefore must not be decided against a possibly stale in-memory snapshot.
///
/// Undo compares against the latest durable revision before mutating.
///
/// This is deliberately **narrower than "may persist"**: every intent in
/// [`board_intent_may_persist`] loads the durable baseline, because a save needs it, but only
/// these three are *decided* against it. Merging is not free and it re-derives the visible list,
/// so an intent that merely writes does not pay for one.
///
/// **`ConfirmEdit` is deliberately NOT here**, though resolved decision 8 requires it to judge
/// the bound task's availability against the durable record. Merging would satisfy the letter of
/// that and break something else: `merge_tasks_from_disk` replaces the local task wholesale, so
/// the subsequent `edit` records a merge base taken from the *disk* revision, `merge_for_save`
/// then sees a base that matches, and a concurrent same-task edit by another actor is silently
/// overwritten instead of raising a save conflict. That was measured, not assumed — see
/// `a_concurrent_edit_to_the_bound_task_still_reaches_the_save_conflict` in
/// `tests/edit_target_binding.rs`. The availability judgment is made instead by
/// [`confirm_edit_refusal_against_the_record`], which *reads* the baseline and never merges it.
pub fn board_intent_needs_fresh_state(intent: &BoardIntent) -> bool {
    matches!(
        intent,
        BoardIntent::Undo
            | BoardIntent::DispatchAgain
            | BoardIntent::ConfirmDispatch
            | BoardIntent::StartWithoutRelaunch
            | BoardIntent::ConfirmCleanup
            | BoardIntent::KeepCleanup
    )
}

/// resolved decision 8: a soft-deleted task is not editable, and a stale in-memory snapshot is
/// not an excuse for editing one.
///
/// Between an edit's open and its confirm, another actor can soft-delete the bound task and
/// persist it. The user can confirm first, and nothing else on this path would catch it in
/// time. So the confirm consults the freshly loaded durable record for this one judgment.
///
/// It **reads** the record and returns a verdict; it does not merge it. That distinction is the
/// whole design: merging would hand `merge_for_save` a merge base this board never earned and
/// silently defeat same-task conflict detection (see [`board_intent_needs_fresh_state`]).
/// Consulting leaves every local revision exactly where it was, so a concurrent edit still
/// collides at save time the way it always did.
///
/// Absence from the record is deliberately *not* refused here: nothing in the product hard-deletes
/// a task, so an id missing from disk means a store this board has state for and disk does not,
/// which the reducer's own unknown-id path already answers. Only the soft-deleted verdict,
/// the one a second writer can actually produce, is read from the record.
pub fn confirm_edit_refusal_against_the_record(
    record: &DomainState,
    model: &BoardModel,
) -> Option<DomainError> {
    let bound = model.edit_target()?;
    record
        .get(bound)
        .filter(|task| task.soft_deleted)
        .map(|_| DomainError::SoftDeleted(bound))
}

/// Merge the freshly loaded durable baseline into local state before a mutating intent is
/// decided, for the intents [`board_intent_needs_fresh_state`] names. Returns whether it merged.
///
/// Order is load-bearing and matches the board loop's: merge, re-derive presentation, *then* run
/// the reducer. The merge never touches an open edit session — `sync_from_domain` re-derives the
/// task list and the selection and leaves the input mode, the draft, the cursor, and the binding
/// alone — so a refusal that follows still finds the draft byte-identical, which is what makes
///'s "refuse visibly and keep the draft" survivable across a merge.
///
/// A caller holding an unresolved save must not call this: that state allows only navigation plus
/// Retry/Cancel, and re-merging underneath it would move the ground the retry stands on.
pub fn refresh_before_mutation(
    intent: &BoardIntent,
    baseline: &DomainState,
    domain: &mut DomainState,
    model: &mut BoardModel,
) -> bool {
    if !board_intent_needs_fresh_state(intent) {
        return false;
    }
    domain.merge_tasks_from_disk(baseline);
    model.sync_from_domain(domain);
    true
}

/// Identifies one state of `domain`: its change counter, and the task list it holds, so a
/// state swapped in whole (a save recovery's working copy) never reads as unchanged.
pub(in crate::app) fn domain_stamp(
    domain: &DomainState,
) -> (u64, *const std::sync::Arc<crate::domain::Task>, usize) {
    let tasks = domain.tasks();
    (domain.version(), tasks.as_ptr(), tasks.len())
}

/// A board save failed: keep the working state aside and show save recovery for it.
pub(in crate::app) fn fail_board_save(
    domain: &mut DomainState,
    model: &mut BoardModel,
    recovery: &mut SaveRecovery<DomainState>,
    baseline: DomainState,
    error: String,
) {
    let working = std::mem::take(domain);
    recovery.fail(baseline, working, error);
    model.begin_save_recovery(recovery.error().unwrap_or("save failed"));
}
