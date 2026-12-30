pub(super) mod mouse;

use crate::domain::DomainState;
use crate::save_recovery::SaveRecovery;
use crate::ui::board::{resolve_board_command, BoardInputMode, BoardModel};
use crate::ui::input::{
    map_edit_paste, map_key, map_task_form_key, route_responsive_key, BoardIntent,
    ResponsiveKeyRoute,
};
use crate::ui::queue::NavTab;
use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};
use ratatui_core::layout::Rect;
use std::io;

use crate::app::backend::BoardBackend;
use crate::app::orchestrator::handle_board_intent_in;
use crate::app::persistence::domain_stamp;
use crate::app::session;

/// Which mapper owns a board keypress. The shared form field map applies only while a
/// field of the open form actually has focus (or its scope dropdown is open). The task
/// page's view mode keeps its own keymap even though a form is open -- otherwise a bare
/// `e` on the page would be inserted into the title draft instead of entering edit mode.
pub(in crate::app) fn board_keyboard_intent_for_area(
    model: &BoardModel,
    area: Rect,
    mode: BoardInputMode,
    key: crossterm::event::KeyEvent,
) -> Option<BoardIntent> {
    if let Some(intent) = header_fold_key_intent(model, mode, key) {
        return Some(intent);
    }
    let presentation = model.responsive_geometry(area).presentation;
    match route_responsive_key(mode, model.input_stage(), presentation, key) {
        ResponsiveKeyRoute::Intent(intent) => Some(intent),
        ResponsiveKeyRoute::Inert => None,
        ResponsiveKeyRoute::Surface => board_keyboard_intent(model, mode, key),
    }
}

/// `→` / `l` on a folded fold header unfolds it and `←` / `h` on an unfolded one folds it,
/// ahead of the wide slider and the peek. With nothing to fold or unfold the key keeps its
/// usual meaning, so a header never blocks the slider.
fn header_fold_key_intent(
    model: &BoardModel,
    mode: BoardInputMode,
    key: crossterm::event::KeyEvent,
) -> Option<BoardIntent> {
    use crossterm::event::KeyEventKind;
    if mode != BoardInputMode::Normal
        || !model.task_list_owns_input()
        || !key.modifiers.is_empty()
        || !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
    {
        return None;
    }
    let fold = match key.code {
        KeyCode::Left | KeyCode::Char('h') => true,
        KeyCode::Right | KeyCode::Char('l') => false,
        _ => return None,
    };
    (model.selected_header_folded() == Some(!fold)).then_some(if fold {
        BoardIntent::FoldHeader
    } else {
        BoardIntent::UnfoldHeader
    })
}

pub(in crate::app) fn board_keyboard_intent(
    model: &BoardModel,
    mode: BoardInputMode,
    key: crossterm::event::KeyEvent,
) -> Option<BoardIntent> {
    // Mark mode owns its exit keys even when a page or popup currently outranks the board.
    // This keeps progressive close behavior from leaving a latent marked set behind.
    if model.mark_mode_active() {
        let text_entry_owns_capital_m = matches!(
            mode,
            BoardInputMode::EditTitle
                | BoardInputMode::EditNotes
                | BoardInputMode::EditThread
                | BoardInputMode::EditDue
                | BoardInputMode::EditStep
                | BoardInputMode::Palette
                | BoardInputMode::Help
                | BoardInputMode::ListPicker
                | BoardInputMode::Search
                | BoardInputMode::QuickAdd
                | BoardInputMode::CleanupConfirm
                | BoardInputMode::CleanupDirtyConfirm
                | BoardInputMode::DispatchConfirm
                | BoardInputMode::SyncCard
                | BoardInputMode::TypedCard
                | BoardInputMode::BlockCard
                | BoardInputMode::EditReply
        );
        // A list picker's or bulk cleanup card's Esc is its own cancel: clearing marks
        // underneath would leave it open, still bound to the set it captured.
        let surface_owns_escape = matches!(
            mode,
            BoardInputMode::ListPicker
                | BoardInputMode::CleanupConfirm
                | BoardInputMode::CleanupDirtyConfirm
                | BoardInputMode::DispatchConfirm
                | BoardInputMode::SyncCard
                | BoardInputMode::TypedCard
                | BoardInputMode::BlockCard
                | BoardInputMode::EditReply
        );
        if !text_entry_owns_capital_m
            && mode != BoardInputMode::SaveRecovery
            && key.code == KeyCode::Char('M')
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        {
            return Some(BoardIntent::ToggleMarkMode);
        }
        if mode != BoardInputMode::SaveRecovery
            && !surface_owns_escape
            && key.code == KeyCode::Esc
            && key.modifiers.is_empty()
        {
            return Some(BoardIntent::MarkClear);
        }
    }

    // Ctrl+Q belongs to the resolved surface before an open form can redirect input to its
    // retained field mapper. Text editors and save recovery remain inert because `map_key`
    // deliberately returns no Quit intent for those modes.
    if key.code == KeyCode::Char('q') && key.modifiers == KeyModifiers::CONTROL {
        return map_key(mode, key);
    }

    // Allowlist, not a denylist: the form mapper owns the keyboard ONLY while the resolved
    // mode is genuinely one of the form's own field/dropdown states. `input_mode()` lets a
    // popup or command surface OUTRANK the form's mode (see its `match self.popup`), so an
    // overriding mode can arrive with a form still open. Excluding just one such mode left
    // every other one swallowed: under `SaveRecovery` the form mapper ate `r`, `c` and Esc,
    // so `map_save_recovery`'s Retry/Cancel never ran and a failed save could not be
    // resolved (or escaped) from the keyboard at all.
    let form_field_mode = matches!(
        mode,
        BoardInputMode::EditTitle
            | BoardInputMode::EditNotes
            | BoardInputMode::EditThread
            | BoardInputMode::EditDue
            | BoardInputMode::SelectBase
            | BoardInputMode::EditScope
            | BoardInputMode::EditAssignee
            | BoardInputMode::FormDropdown
    );
    // A selected task-page add target has no field mapper, but its enclosing edit session
    // still owns the one Shift+Enter task-save chord.
    if mode == BoardInputMode::TaskPage
        && model.task_editing()
        && key.code == KeyCode::Enter
        && key.modifiers == KeyModifiers::SHIFT
    {
        return Some(BoardIntent::ConfirmEdit);
    }
    // Bare Enter on a block option opens the reply box prefilled with it.
    if mode == BoardInputMode::TaskPage
        && key.code == KeyCode::Enter
        && key.modifiers.is_empty()
        && model.block_option_selected()
    {
        return Some(BoardIntent::ReplyWithOption);
    }
    // Bare Enter on a review check cycles it; on the `N passed` line it folds or unfolds them.
    if mode == BoardInputMode::TaskPage && key.code == KeyCode::Enter && key.modifiers.is_empty() {
        if model.review_check_selected() {
            return Some(BoardIntent::CycleCheck);
        }
        if model.passed_checks_selected() {
            return Some(BoardIntent::TogglePassedChecks);
        }
        if model.trail_record_selected() {
            return Some(BoardIntent::ToggleTrailRecord(None));
        }
        if model.trail_heading_selected() {
            return Some(BoardIntent::ToggleTrail);
        }
        if model.block_heading_selected() {
            return Some(BoardIntent::OpenOnPicker);
        }
    }
    // The assignee picker's own chords: `ctrl+x` removes the person under the cursor from the
    // list, `ctrl+u` puts back a name it just removed. Other pickers leave both alone.
    if mode == BoardInputMode::ListPicker
        && model.list_picker_kind() == Some(crate::ui::board::ListPickerKind::Assignee)
        && key.modifiers == KeyModifiers::CONTROL
    {
        match key.code {
            KeyCode::Char('x') => return Some(BoardIntent::RemoveAssigneeName),
            KeyCode::Char('u') => return Some(BoardIntent::ListPickerUndo),
            _ => {}
        }
    }
    // The task picker's own keys: `Enter` pins or unpins, `ctrl+x` unpins every task, and
    // `shift+Enter` saves, with the task page's `ctrl+j` hint for a terminal that sends it.
    if mode == BoardInputMode::ListPicker
        && model.list_picker_kind() == Some(crate::ui::board::ListPickerKind::After)
    {
        match (key.code, key.modifiers) {
            (KeyCode::Enter, KeyModifiers::NONE) => return Some(BoardIntent::AfterPickerPin),
            (KeyCode::Enter, KeyModifiers::SHIFT) => return Some(BoardIntent::ConfirmListPicker),
            (KeyCode::Char('x'), KeyModifiers::CONTROL) => {
                return Some(BoardIntent::AfterPickerClear)
            }
            (KeyCode::Char('j'), KeyModifiers::CONTROL) => {
                return Some(BoardIntent::ShiftEnterAsCtrlJ)
            }
            (KeyCode::Enter, _) => return None,
            _ => {}
        }
    }
    // Bare `w` on a page showing its BLOCKED or REVIEW section opens the waiting-on picker
    // wherever the cursor rests, like `Enter` on the top line.
    if mode == BoardInputMode::TaskPage
        && key.code == KeyCode::Char('w')
        && key.modifiers.is_empty()
        && model.page_section_open()
    {
        return Some(BoardIntent::OpenOnPicker);
    }
    // `ctrl+s` on a page showing its BLOCKED or REVIEW section unblocks, or sends the review
    // back, the way the reply box's `ctrl+s` does with nothing typed.
    if mode == BoardInputMode::TaskPage
        && key.code == KeyCode::Char('s')
        && key.modifiers == KeyModifiers::CONTROL
        && model.page_section_open()
    {
        return Some(BoardIntent::PageReplyUnblock);
    }
    // `ctrl+w` on a page showing its REVIEW section launches the waiting-on agent profile
    // as an independent reviewer; text editors keep `ctrl+w` as delete-word.
    if mode == BoardInputMode::TaskPage
        && key.code == KeyCode::Char('w')
        && key.modifiers == KeyModifiers::CONTROL
        && model.page_review_open()
    {
        return Some(BoardIntent::LaunchReviewer);
    }
    // Bare Enter on a stored step toggles it. Resolved here, where the model is in reach,
    // so the persisting intent is classified before the save boundary sees it.
    if mode == BoardInputMode::TaskPage
        && key.code == KeyCode::Enter
        && key.modifiers.is_empty()
        && model.stored_step_selected()
    {
        return Some(BoardIntent::ToggleStep);
    }
    // Task-page Thread and Due have a selected state before their text cursor opens. They own
    // Enter and Tab themselves, while capture's direct editors keep the shared form mapper.
    if matches!(
        mode,
        BoardInputMode::SelectThread
            | BoardInputMode::EditThread
            | BoardInputMode::SelectDue
            | BoardInputMode::EditDue
    ) && model.task_editing()
    {
        return map_key(mode, key);
    }
    // `form_focus()` is Some whenever a form is open, so this reads as an invariant. It is still
    // not worth an `expect` here: this runs on every keypress inside the raw-mode event loop, so
    // a panic would abort with the terminal still in raw mode and take the user's shell with it.
    // Falling through to `map_key` degrades to normal-mode routing instead of dying.
    // Persistent navigation: `1` desk · `2` selected project · `3` projects, from
    // every normal-mode surface. Tab 2 with no selected project opens the picker
    // (the reducer answers the intent), so the digits never change meaning.
    if mode == BoardInputMode::Normal {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        {
            // fall through
        } else if let KeyCode::Char(c) = key.code {
            let tab = match c {
                '1' => Some(NavTab::Desk),
                '2' => Some(NavTab::ProjectBoard),
                '3' => Some(NavTab::Projects),
                _ => None,
            };
            if let Some(tab) = tab {
                return Some(BoardIntent::SelectNavTab(tab));
            }
        }
    }

    match model.form_focus().filter(|_| form_field_mode) {
        Some(focus) => map_task_form_key(focus, mode == BoardInputMode::FormDropdown, key),
        None => map_key(mode, key),
    }
}

/// Input mode the resolved board mode owns for this area.
///
/// the legacy Resize band used to force `Normal` here on the premise that a modal open
/// before the pane shrank was no longer painted. The Tier
/// Layout Resolver's queue overlay paints an open field editor as a full-screen takeover at
/// every size regardless of `BoardMode`, so that premise no longer holds: forcing
/// `Normal` while the overlay still shows, say, an open title editor would make its keys
/// silently reach the board reducer instead of the field, both losing the keystroke and (once
/// the intent gate below is gone too) risking a stray mutation behind a visibly open editor.
/// Every area now keeps the model's own input mode, the same as Wide and Browse always did.
pub(in crate::app) fn board_input_mode_for_area(
    _area: Rect,
    mode: BoardInputMode,
) -> BoardInputMode {
    mode
}

/// Resolve the surface this area actually paints, before any input is mapped against it.
///
/// the legacy Resize band (<50x18) used to force-close popup/help/detail/command surfaces
/// here and swallow every mutating intent in [`board_intent_for_area`] below it,
/// which left's compact-tier controls dead down to 40x10. `BoardMode` still classifies
/// the painted layout (`board_input_mode_for_area`, `board_layout*`), but no longer gates or
/// force-closes anything: every surface is routed the same way at every supported size.
pub(in crate::app) fn resolve_board_surface(area: Rect, model: &mut BoardModel) -> BoardInputMode {
    board_input_mode_for_area(area, model.input_mode())
}

/// Route an intent through unchanged; the area no longer gates it.
///
/// Kept as the named choke point every key/paste/mouse route already passes through, so a
/// future area-dependent rule (if any) has one place to land, and so the call sites and their
/// tests do not need to change shape.
pub(in crate::app) fn board_intent_for_area(
    _area: Rect,
    intent: BoardIntent,
) -> Option<BoardIntent> {
    Some(intent)
}

/// Apply the one presentation-dependent input gate before an intent reaches the reducer.
/// Projects preview opening is the only route whose meaning changes with width: a narrow
/// projects index remains a FullBoard with no right seat, while a wide frame may enter Split.
pub(in crate::app) fn board_intent_for_presentation(
    area: Rect,
    model: &BoardModel,
    intent: BoardIntent,
) -> Option<BoardIntent> {
    let intent = board_intent_for_area(area, intent)?;
    if model.projects_overview()
        && model.wide_stage() == crate::ui::tier::WideStage::FullBoard
        && model.responsive_geometry(area).presentation
            != crate::ui::tier::ResponsivePresentation::WideSplit
        && intent == BoardIntent::StageRight
    {
        return None;
    }
    Some(intent)
}

/// Open a projects preview only after the input boundary has seen the responsive presentation.
/// Selection and row-click reducers stay width-agnostic, so direct model updates cannot create
/// a right seat on a narrow frame.
#[cfg(test)]
pub(in crate::app) fn auto_open_projects_preview(
    area: Rect,
    model: &mut BoardModel,
    intent: &BoardIntent,
) {
    if opens_projects_preview(intent) {
        open_projects_preview_if_wide(area, model);
    }
}

/// The intents after which a wide projects overview opens its preview.
fn opens_projects_preview(intent: &BoardIntent) -> bool {
    matches!(
        intent,
        BoardIntent::SelectNext
            | BoardIntent::SelectPrev
            | BoardIntent::SelectProjectRow(_)
            | BoardIntent::StageRight
    )
}

pub(in crate::app) fn open_projects_preview_if_wide(area: Rect, model: &mut BoardModel) {
    if model.projects_overview()
        && model.wide_stage() == crate::ui::tier::WideStage::FullBoard
        && model.responsive_geometry(area).presentation
            == crate::ui::tier::ResponsivePresentation::WideSplit
    {
        let _ = model.open_project_preview();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum BoardIntentTarget {
    Outer,
    Focused,
}

/// A key the board acts on: a press, or the repeat of a held key. A repeat only reaches
/// the intents [`crate::ui::input::intent_repeats`] lists (see [`board_key_intent`]).
pub(in crate::app) fn board_takes_key(key: &crossterm::event::KeyEvent) -> bool {
    matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
}

/// The routed, resolved intent `key` asks for, or `None`.
///
/// The painted mode owns the keyboard: `resolve_board_surface` resolves the same input mode
/// at every terminal size, so no held-open modal can end up invisible under a shrunk pane
/// and leave q / Esc unreachable. A held key's repeat is dropped before anything resolves
/// unless its intent only moves, scrolls or edits text, so a verb, a confirm or a quit
/// fires once per press.
pub(in crate::app) fn board_key_intent(
    model: &mut BoardModel,
    area: Rect,
    key: crossterm::event::KeyEvent,
) -> Option<RoutedBoardIntent> {
    let mode = resolve_board_surface(area, model);
    let intent = if let Some(right) = model
        .right_seat()
        .filter(|_| model.project_right_seat_focused())
    {
        board_keyboard_intent_for_area(right, area, mode, key)
    } else {
        board_keyboard_intent_for_area(model, area, mode, key)
    }?;
    let intent = board_intent_for_presentation(area, model, intent)?;
    let RoutedBoardIntent {
        intent,
        target,
        return_to_index,
    } = route_board_intent(model, intent);
    if key.kind == KeyEventKind::Repeat && !crate::ui::input::intent_repeats(&intent) {
        return None;
    }
    let intent = resolve_board_command(board_intent_target_mut(model, target), intent)?;
    Some(RoutedBoardIntent {
        intent,
        target,
        return_to_index,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) struct RoutedBoardIntent {
    pub(in crate::app) intent: BoardIntent,
    pub(in crate::app) target: BoardIntentTarget,
    pub(in crate::app) return_to_index: bool,
}

#[derive(Debug, Clone, Copy)]
pub(in crate::app) struct BoardDispatchRoute {
    pub(in crate::app) area: Rect,
    pub(in crate::app) target: BoardIntentTarget,
}

/// Resolve the nested projects-preview escape and ownership rules once for every keyboard route.
/// The reducer still receives an ordinary board intent, but this helper keeps the outer/index
/// target and the second Escape transition together and directly testable.
pub(in crate::app) fn route_board_intent(
    model: &BoardModel,
    intent: BoardIntent,
) -> RoutedBoardIntent {
    let escape_leave_requested = model.project_right_board_leave_requested();
    let arrow_leave_requested = model.project_right_board_arrow_leave_requested();
    let intent = if intent == BoardIntent::CollapseDetail && arrow_leave_requested {
        BoardIntent::StageLeft
    } else {
        intent
    };
    let return_to_index = intent == BoardIntent::CloseLayer
        && escape_leave_requested
        && model
            .right_seat()
            .is_some_and(|right| !right.mark_mode_active());
    let leave_from_arrow = intent == BoardIntent::StageLeft && arrow_leave_requested;
    let global_navigation = model.project_right_seat_focused()
        && matches!(
            intent,
            BoardIntent::SelectNavTab(_) | BoardIntent::OpenProjectSelector
        );
    let target = if leave_from_arrow || global_navigation {
        BoardIntentTarget::Outer
    } else {
        BoardIntentTarget::Focused
    };
    RoutedBoardIntent {
        intent,
        target,
        return_to_index,
    }
}

pub(in crate::app) fn board_intent_target_mut(
    model: &mut BoardModel,
    target: BoardIntentTarget,
) -> &mut BoardModel {
    match target {
        BoardIntentTarget::Outer => model,
        BoardIntentTarget::Focused => model.input_target_mut(),
    }
}

/// Route a bracketed paste to the board intent the painted surface accepts.
///
/// A paste arrives as `Event::Paste`, so it cannot go through `map_key`; it still passes the
/// same surface resolution, area gate, and command resolution the key route applies, so a
/// paste can never reach a route a key press could not.
pub(in crate::app) fn board_paste_intent(
    area: Rect,
    model: &mut BoardModel,
    text: &str,
) -> Option<BoardIntent> {
    let target = model.input_target_mut();
    let mode = resolve_board_surface(area, target);
    let intent = map_edit_paste(mode, text)?;
    let intent = board_intent_for_area(area, intent)?;
    resolve_board_command(target, intent)
}

/// Refresh the outer model after a right-seat action. The nested board owns a cloned task
/// snapshot so its reducer can remain the ordinary board reducer; this keeps the projects index
/// counts and the right seat on the same durable state before the next paint. Save recovery is
/// excluded because its caller intentionally leaves the working snapshot outside `domain`.
pub(in crate::app) fn sync_focused_project_preview(
    model: &mut BoardModel,
    domain: &DomainState,
    recovery: &SaveRecovery<DomainState>,
) {
    if model.project_right_seat_focused() && !recovery.is_pending() {
        model.sync_from_domain(domain);
    }
}

/// Dispatch one mapped event-loop intent, then run the shared preview opening and synchronization
/// handoff before the next paint. Keeping this boundary in one function makes post-action sync
/// part of the dispatch path rather than a test-only follow-up.
#[cfg(test)]
pub(in crate::app) fn dispatch_board_intent(
    store: &dyn BoardBackend,
    domain: &mut DomainState,
    model: &mut BoardModel,
    route: BoardDispatchRoute,
    intent: BoardIntent,
    save_recovery: &mut SaveRecovery<DomainState>,
    quick_capture: bool,
) -> io::Result<bool> {
    dispatch_board_intent_in(
        &session::SessionEnv::detect(),
        store,
        domain,
        model,
        route,
        intent,
        save_recovery,
        quick_capture,
    )
}

/// [`dispatch_board_intent`] in a session whose environment was read once at its start.
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn dispatch_board_intent_in(
    env: &session::SessionEnv,
    store: &dyn BoardBackend,
    domain: &mut DomainState,
    model: &mut BoardModel,
    route: BoardDispatchRoute,
    intent: BoardIntent,
    save_recovery: &mut SaveRecovery<DomainState>,
    quick_capture: bool,
) -> io::Result<bool> {
    let opens_preview = opens_projects_preview(&intent);
    let domain_before = domain_stamp(domain);
    // A palette Retry or Cancel is the same answer as the key: resolve it on the board whose
    // palette chose it, then route it like the key below.
    let palette_recovery = matches!(
        intent,
        BoardIntent::ConfirmCommand | BoardIntent::SelectCommand(_)
    ) && board_intent_target_mut(model, route.target)
        .selected_command_for(&intent)
        .is_some_and(|command| {
            matches!(
                command.intent,
                BoardIntent::RetrySave | BoardIntent::CancelSave
            )
        });
    let intent = if palette_recovery {
        match resolve_board_command(board_intent_target_mut(model, route.target), intent) {
            Some(resolved) => resolved,
            None => return Ok(false),
        }
    } else {
        intent
    };
    // Quit belongs to the whole application, even when a focused preview supplied it.
    // Its guard must see both the outer parked form and the nested preview's draft.
    // Retry and Cancel resolve the failed save on whichever board owns it, so they start from
    // the outer board, which reaches its preview seat whether or not that seat has focus.
    let target = if matches!(
        intent,
        BoardIntent::Quit | BoardIntent::RetrySave | BoardIntent::CancelSave
    ) {
        BoardIntentTarget::Outer
    } else {
        route.target
    };
    let mut quit = handle_board_intent_in(
        env,
        store,
        domain,
        board_intent_target_mut(model, target),
        intent,
        save_recovery,
        quick_capture,
    )?;
    model.adopt_seat_messages();
    // A preview seat's sub-header asked for a board only the outer board can show.
    if let Some(request) = model.take_outer_request().filter(|_| !quit) {
        quit = handle_board_intent_in(
            env,
            store,
            domain,
            model,
            request,
            save_recovery,
            quick_capture,
        )?;
    }
    if opens_preview {
        open_projects_preview_if_wide(route.area, model);
    }
    // Only a change to the tasks or projects leaves the outer board behind its preview.
    if domain_stamp(domain) != domain_before {
        sync_focused_project_preview(model, domain, save_recovery);
    }
    Ok(quit)
}
