//! Board, modal, and responsive key routing.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::domain::HumanStatus;
use crate::ui::board::BoardInputMode;
use crate::ui::capture::CaptureField;
use crate::ui::tier::{ResponsivePresentation, WideStage};

use super::forms::{
    altgr_text_char, map_board_form_key, map_due_edit_key, map_form_edit_key, map_quick_add_key,
    map_search, map_selected_after_key, map_selected_base_key, map_selected_checkout_key,
    map_selected_due_key, map_selected_env_key, map_selected_thread_key, map_thread_edit_key,
    query_deletes_word, FormEditNavigation,
};
use super::intent::BoardIntent;
use super::keymap::{NormalModifier, NORMAL_KEYMAP};

/// Map a key event to a board intent for the current input mode.
///
/// Only press (and repeat) events produce intents. Unknown keys → `None`.
pub fn map_key(mode: BoardInputMode, key: KeyEvent) -> Option<BoardIntent> {
    if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
        return None;
    }
    if key.code == KeyCode::Char('q')
        && key.modifiers == KeyModifiers::CONTROL
        && matches!(
            mode,
            BoardInputMode::Normal
                | BoardInputMode::TaskPage
                | BoardInputMode::CapturePage
                | BoardInputMode::SelectThread
                | BoardInputMode::SelectBase
                | BoardInputMode::SelectCheckout
                | BoardInputMode::SelectEnv
                | BoardInputMode::SelectDue
                | BoardInputMode::SelectAfter
                | BoardInputMode::EditScope
                | BoardInputMode::EditAssignee
                | BoardInputMode::FormDropdown
                | BoardInputMode::LaunchCard
                | BoardInputMode::SyncCard
                | BoardInputMode::TypedCard
                | BoardInputMode::CleanupConfirm
                | BoardInputMode::CleanupDirtyConfirm
                | BoardInputMode::DispatchConfirm
                | BoardInputMode::ProjectPicker
                | BoardInputMode::ListPicker
                | BoardInputMode::Help
        )
    {
        return Some(BoardIntent::Quit);
    }
    match mode {
        BoardInputMode::Normal => map_normal(key),
        BoardInputMode::EditProjectTitle => map_project_title_edit(key),
        BoardInputMode::TaskPage => map_task_page(key),
        BoardInputMode::CapturePage => map_capture_page(key),
        BoardInputMode::ProjectPicker => map_project_picker(key),
        BoardInputMode::ListPicker => map_list_picker(key),
        BoardInputMode::Search => map_search(key),
        BoardInputMode::SaveRecovery => map_save_recovery(key),
        BoardInputMode::LaunchCard => map_launch_card(key),
        BoardInputMode::SyncCard => map_sync_card(key),
        BoardInputMode::TypedCard => map_typed_card(key),
        BoardInputMode::CleanupConfirm => map_cleanup_confirm(key),
        // Nothing on the card can be cleaned or merged: `n` and the cursor only.
        BoardInputMode::CleanupDirtyConfirm => map_cleanup_confirm(key).filter(|intent| {
            !matches!(
                intent,
                BoardIntent::ConfirmCleanup | BoardIntent::MergeCleanup
            )
        }),
        BoardInputMode::DispatchConfirm => map_dispatch_confirm(key),
        BoardInputMode::Palette => map_palette(key),
        BoardInputMode::Help => map_help(key),
        BoardInputMode::QuickAdd => map_quick_add_key(key),
        BoardInputMode::FormDropdown => map_board_form_key(CaptureField::Scope, true, key),
        BoardInputMode::EditScope => map_board_form_key(CaptureField::Scope, false, key),
        BoardInputMode::EditAssignee => map_board_form_key(CaptureField::Assignee, false, key),
        BoardInputMode::SelectThread => map_selected_thread_key(key),
        BoardInputMode::SelectBase => map_selected_base_key(key),
        BoardInputMode::SelectCheckout => map_selected_checkout_key(key),
        BoardInputMode::SelectEnv => map_selected_env_key(key),
        BoardInputMode::SelectAfter => map_selected_after_key(key),
        BoardInputMode::SelectDue => map_selected_due_key(key),
        BoardInputMode::EditThread => map_thread_edit_key(key),
        BoardInputMode::EditDue => map_due_edit_key(key),
        BoardInputMode::EditTitle | BoardInputMode::EditNotes => map_edit(mode, key),
        BoardInputMode::BlockCard => map_block_card(key),
        BoardInputMode::EditReply => map_reply_edit(key),
        // A step edit belongs to the retained task form, not a modal editor. Enter saves one
        // independent add; Shift+Enter saves the session. Alt+Enter is not a save route on
        // the board.
        BoardInputMode::EditStep => {
            let shift_save = key.modifiers.contains(KeyModifiers::SHIFT)
                && !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
            if key.code == KeyCode::Enter && shift_save {
                Some(BoardIntent::ConfirmEditNext)
            } else if key.code == KeyCode::Enter && key.modifiers.is_empty() {
                Some(BoardIntent::ConfirmEdit)
            } else if matches!(key.code, KeyCode::Up | KeyCode::Down) && key.modifiers.is_empty() {
                Some(if key.code == KeyCode::Up {
                    BoardIntent::PageScrollUp
                } else {
                    BoardIntent::PageScrollDown
                })
            } else if key.modifiers.contains(KeyModifiers::CONTROL)
                && !key
                    .modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::SUPER)
            {
                match key.code {
                    KeyCode::Char('d') => Some(BoardIntent::Complete),
                    KeyCode::Char('o') => Some(BoardIntent::Reopen),
                    KeyCode::Char('x') | KeyCode::Delete => Some(BoardIntent::SoftDelete),
                    _ => {
                        map_form_edit_key(CaptureField::Title, FormEditNavigation::Form, true, key)
                    }
                }
            } else {
                map_form_edit_key(CaptureField::Title, FormEditNavigation::Form, true, key)
            }
        }
    }
}

/// How one key routes at the responsive boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponsiveKeyRoute {
    /// A stage-slider intent (or a stage key the current surface already maps).
    Intent(BoardIntent),
    /// A stage key that does nothing in this stage (`←` in 0, `→` in F).
    Inert,
    /// Not a stage key: the surface's own map owns it.
    Surface,
}

/// Route the stage-slider keys of the wide layout.
///
/// Only bare `→` / `l` and `←` / `h` in the Normal and TaskPage view modes are stage keys,
/// and only while
/// the frame is wide. The mode check does the scoping: `Normal` slides the board-owned stages
/// and `TaskPage` the task-owned ones, so every field editor (its own mode, never these two)
/// keeps its existing arrow semantics without being named here. A task edit session parked in
/// view mode (a dirty draft with no editor open) still slides: the pane stays bound, so
/// nothing is lost. `Enter` and `Esc` keep their surface meaning (`OpenTaskPage` records the
/// origin stage; `CloseLayer` restores it), and `Tab` is never a stage key. Below the wide
/// threshold nothing here fires.
pub fn route_responsive_key(
    mode: BoardInputMode,
    stage: WideStage,
    presentation: ResponsivePresentation,
    key: KeyEvent,
) -> ResponsiveKeyRoute {
    if presentation != ResponsivePresentation::WideSplit
        || !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
        || !key.modifiers.is_empty()
    {
        return ResponsiveKeyRoute::Surface;
    }
    let board_owned =
        mode == BoardInputMode::Normal && matches!(stage, WideStage::FullBoard | WideStage::Split);
    let task_owned =
        mode == BoardInputMode::TaskPage && matches!(stage, WideStage::Rail | WideStage::FullTask);
    if !board_owned && !task_owned {
        return ResponsiveKeyRoute::Surface;
    }
    match (key.code, stage) {
        (KeyCode::Right | KeyCode::Char('l'), WideStage::FullTask)
        | (KeyCode::Left | KeyCode::Char('h'), WideStage::FullBoard) => ResponsiveKeyRoute::Inert,
        (KeyCode::Right | KeyCode::Char('l'), _) => {
            ResponsiveKeyRoute::Intent(BoardIntent::StageRight)
        }
        (KeyCode::Left | KeyCode::Char('h'), _) => {
            ResponsiveKeyRoute::Intent(BoardIntent::StageLeft)
        }
        _ => ResponsiveKeyRoute::Surface,
    }
}

/// True when Ctrl is held without Alt (mutating verb chords).
pub(super) fn verb_mod_held(mods: KeyModifiers) -> bool {
    mods.contains(KeyModifiers::CONTROL) && !mods.contains(KeyModifiers::ALT)
}

fn map_normal(key: KeyEvent) -> Option<BoardIntent> {
    let mods = key.modifiers;
    if key.code == KeyCode::Char('c') && mods.contains(KeyModifiers::CONTROL) {
        return Some(BoardIntent::Quit);
    }
    // One key can carry bare, Shift, and Ctrl routes. Shift remains acceptable for
    // punctuation characters such as `:` and `?`; only shifted arrows form their own class.
    let modifier = if verb_mod_held(mods) {
        NormalModifier::Ctrl
    } else if mods.contains(KeyModifiers::SHIFT) && matches!(key.code, KeyCode::Up | KeyCode::Down)
    {
        NormalModifier::Shift
    } else {
        NormalModifier::Bare
    };
    let entry = NORMAL_KEYMAP
        .iter()
        .find(|entry| entry.code == key.code && entry.modifier == modifier)?;
    match entry.modifier {
        NormalModifier::Ctrl => Some(entry.intent.clone()),
        NormalModifier::Shift if mods == KeyModifiers::SHIFT => Some(entry.intent.clone()),
        NormalModifier::Shift => None,
        NormalModifier::Bare
            if !mods
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) =>
        {
            Some(entry.intent.clone())
        }
        NormalModifier::Bare => None,
    }
}

/// Task page view mode: the page is a focused single-task surface. Ctrl verbs act on the
/// page's task. Ctrl+E enters its edit session, while Ctrl+N sets ready and Tab selects and
/// cycles steps in task view. Bare arrows scroll unless a step has been selected. Esc closes.
///
/// The step verbs reuse this map's existing intents: Ctrl+S, Ctrl+E, and Ctrl+X act on a
/// selected step, otherwise on the task. The reducer disambiguates using the model cursor.
/// The expanded quick-add page owns a selected staged step or `+ step` target. It deliberately
/// exposes no board status verbs, so an unseen board selection cannot be mutated behind it.
fn map_capture_page(key: KeyEvent) -> Option<BoardIntent> {
    let mods = key.modifiers;
    let extra = mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
    match key.code {
        KeyCode::Char('c') if mods.contains(KeyModifiers::CONTROL) => Some(BoardIntent::Quit),
        KeyCode::Esc if !extra => Some(BoardIntent::CancelEdit),
        KeyCode::Enter if !extra => Some(BoardIntent::OpenTaskPage),
        KeyCode::Char('a') if mods.contains(KeyModifiers::CONTROL) => {
            Some(BoardIntent::BeginAddStep)
        }
        KeyCode::Tab if !extra => Some(BoardIntent::FormFocusNext),
        KeyCode::BackTab if !extra => Some(BoardIntent::FormFocusPrev),
        KeyCode::Up | KeyCode::Char('k') if !extra => Some(BoardIntent::PageScrollUp),
        KeyCode::Down | KeyCode::Char('j') if !extra => Some(BoardIntent::PageScrollDown),
        KeyCode::Char('?') if !extra => Some(BoardIntent::OpenHelp),
        _ => None,
    }
}

fn map_task_page(key: KeyEvent) -> Option<BoardIntent> {
    let mods = key.modifiers;
    if key.code == KeyCode::Char('c') && mods.contains(KeyModifiers::CONTROL) {
        return Some(BoardIntent::Quit);
    }
    let verb = verb_mod_held(mods);
    let extra = mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
    match key.code {
        KeyCode::Esc if !extra => Some(BoardIntent::CloseLayer),
        // The one mutating chord without Ctrl: macOS reserves ctrl+arrows for Mission Control.
        KeyCode::Up | KeyCode::Down
            if mods.contains(KeyModifiers::ALT)
                && !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER) =>
        {
            Some(if key.code == KeyCode::Up {
                BoardIntent::MoveStepUp
            } else {
                BoardIntent::MoveStepDown
            })
        }
        KeyCode::Char('q') if verb => Some(BoardIntent::Quit),
        KeyCode::Enter if !extra => Some(BoardIntent::OpenTaskPage),
        KeyCode::Char('s') if verb => Some(BoardIntent::PrimaryVerb),
        KeyCode::Char('a') if verb => Some(BoardIntent::BeginAddStep),
        KeyCode::Char('d') if verb => Some(BoardIntent::Complete),
        KeyCode::Char('n') if verb => Some(BoardIntent::SetStatus(HumanStatus::Ready)),
        KeyCode::Char('o') if verb => Some(BoardIntent::Reopen),
        KeyCode::Char('b') if verb => Some(BoardIntent::ToggleBlock),
        KeyCode::Char('r') if verb => Some(BoardIntent::ToggleReview),
        KeyCode::Char('x') | KeyCode::Delete if verb => Some(BoardIntent::SoftDelete),
        KeyCode::Char('u') if verb => Some(BoardIntent::Undo),
        KeyCode::Char('f') if verb => Some(BoardIntent::File),
        KeyCode::Char('e') if verb => Some(BoardIntent::BeginEditTitle),
        KeyCode::Char('?') if !extra => Some(BoardIntent::OpenHelp),
        KeyCode::Char('@') if !extra => Some(BoardIntent::OpenAssigneePicker),
        KeyCode::Char('r') if !extra => Some(BoardIntent::BeginReply),
        KeyCode::Char('g') if !extra => Some(BoardIntent::ToggleTrail),
        KeyCode::Char('o') if !extra => Some(BoardIntent::OpenArtifact),
        KeyCode::Char(digit @ '1'..='9') if !extra => {
            Some(BoardIntent::PickOption(digit as usize - '1' as usize))
        }
        KeyCode::Char(':') if !extra => Some(BoardIntent::OpenCommandPalette),
        KeyCode::Char('H') if !extra => Some(BoardIntent::OpenHomePicker),
        KeyCode::Tab if !extra => Some(BoardIntent::FormFocusNext),
        KeyCode::BackTab
            if !mods
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) =>
        {
            Some(BoardIntent::FormFocusPrev)
        }
        KeyCode::Up | KeyCode::Char('k') if !extra => Some(BoardIntent::PageScrollUp),
        KeyCode::Down | KeyCode::Char('j') if !extra => Some(BoardIntent::PageScrollDown),
        _ => None,
    }
}

/// The block card: Enter blocks, Tab moves between why, on and needs, Esc cancels. The on
/// field cycles you, task and other with `←`/`→`; every field takes typed text.
fn map_block_card(key: KeyEvent) -> Option<BoardIntent> {
    let mods = key.modifiers;
    let extra = mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
    match key.code {
        KeyCode::Char('c') if mods.contains(KeyModifiers::CONTROL) => {
            Some(BoardIntent::BlockCardCancel)
        }
        KeyCode::Esc if !extra => Some(BoardIntent::BlockCardCancel),
        KeyCode::Enter if !extra && mods.contains(KeyModifiers::SHIFT) => {
            Some(BoardIntent::BlockCardNewline)
        }
        KeyCode::Enter if !extra => Some(BoardIntent::BlockCardConfirm),
        KeyCode::Tab if !extra => Some(BoardIntent::BlockCardNextField),
        KeyCode::BackTab if !extra => Some(BoardIntent::BlockCardPrevField),
        KeyCode::Left if !extra => Some(BoardIntent::BlockCardLeft),
        KeyCode::Right if !extra => Some(BoardIntent::BlockCardRight),
        _ => map_form_edit_key(CaptureField::Title, FormEditNavigation::None, false, key),
    }
}

/// The reply box: a multi-line draft. Shift+Enter stores the reply, Ctrl+S stores it and
/// unblocks the task (sends a review back), Ctrl+D approves a review, Enter breaks the line,
/// Esc cancels.
fn map_reply_edit(key: KeyEvent) -> Option<BoardIntent> {
    let mods = key.modifiers;
    let only_ctrl = mods.contains(KeyModifiers::CONTROL)
        && !mods.intersects(KeyModifiers::ALT | KeyModifiers::SUPER);
    match key.code {
        KeyCode::Enter
            if mods.contains(KeyModifiers::SHIFT)
                && !mods.intersects(
                    KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                ) =>
        {
            Some(BoardIntent::ReplySave)
        }
        KeyCode::Char('s') if only_ctrl => Some(BoardIntent::ReplySaveUnblock),
        KeyCode::Char('d') if only_ctrl => Some(BoardIntent::ReplyApprove),
        _ => map_form_edit_key(CaptureField::Notes, FormEditNavigation::None, false, key),
    }
}

/// Cleanup card: `m`/`y`/`n` run their option, `↑`/`↓` move the option cursor and `Enter`
/// runs it, page keys scroll. Which keys act is the card's to say (`CleanupPrompt::accepts`).
fn map_cleanup_confirm(key: KeyEvent) -> Option<BoardIntent> {
    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
    {
        return None;
    }
    match key.code {
        KeyCode::Char('y') => Some(BoardIntent::ConfirmCleanup),
        KeyCode::Char('n') => Some(BoardIntent::KeepCleanup),
        KeyCode::Char('m') => Some(BoardIntent::MergeCleanup),
        KeyCode::Esc => Some(BoardIntent::CancelCleanup),
        KeyCode::Up => Some(BoardIntent::CleanupSelectUp),
        KeyCode::Down => Some(BoardIntent::CleanupSelectDown),
        KeyCode::Enter => Some(BoardIntent::CleanupRunSelected),
        KeyCode::PageUp => Some(BoardIntent::CleanupScrollUp),
        KeyCode::PageDown => Some(BoardIntent::CleanupScrollDown),
        _ => None,
    }
}

/// Start cards (relaunch, start anyway, the bulk start card): `y` launches (or relaunches, or
/// starts anyway), `n` on the relaunch card only starts, `↑`/`↓` move the option cursor and
/// `Enter` runs it, page keys scroll, `Esc` cancels. Which keys act is the card's to say.
fn map_dispatch_confirm(key: KeyEvent) -> Option<BoardIntent> {
    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
    {
        return None;
    }
    match key.code {
        KeyCode::Char('y') => Some(BoardIntent::ConfirmDispatch),
        KeyCode::Char('n') => Some(BoardIntent::StartWithoutRelaunch),
        KeyCode::Esc => Some(BoardIntent::CancelDispatch),
        KeyCode::Up => Some(BoardIntent::CleanupSelectUp),
        KeyCode::Down => Some(BoardIntent::CleanupSelectDown),
        KeyCode::Enter => Some(BoardIntent::CleanupRunSelected),
        KeyCode::PageUp => Some(BoardIntent::CleanupScrollUp),
        KeyCode::PageDown => Some(BoardIntent::CleanupScrollDown),
        _ => None,
    }
}

/// The sync card: `m` keeps what was made here, `h` what Home has, `↑`/`↓` move the option cursor
/// and `Enter` runs it, page keys scroll, `c` and `Esc` close. Which keys act is the card's to say.
fn map_sync_card(key: KeyEvent) -> Option<BoardIntent> {
    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
    {
        return None;
    }
    match key.code {
        KeyCode::Char('m') => Some(BoardIntent::SyncKeepMine),
        KeyCode::Char('h') => Some(BoardIntent::SyncKeepHome),
        KeyCode::Char('c') | KeyCode::Esc => Some(BoardIntent::CloseSyncCard),
        KeyCode::Up => Some(BoardIntent::CleanupSelectUp),
        KeyCode::Down => Some(BoardIntent::CleanupSelectDown),
        KeyCode::Enter => Some(BoardIntent::CleanupRunSelected),
        KeyCode::PageUp => Some(BoardIntent::CleanupScrollUp),
        KeyCode::PageDown => Some(BoardIntent::CleanupScrollDown),
        _ => None,
    }
}

/// The card of a text that was typed on a board that closed: `c` copies all of it, page keys and
/// arrows scroll, `Esc` discards it.
fn map_typed_card(key: KeyEvent) -> Option<BoardIntent> {
    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
    {
        return None;
    }
    match key.code {
        KeyCode::Char('c') => Some(BoardIntent::CopyTyped),
        KeyCode::Esc => Some(BoardIntent::DiscardTyped),
        KeyCode::Up | KeyCode::PageUp => Some(BoardIntent::CleanupScrollUp),
        KeyCode::Down | KeyCode::PageDown => Some(BoardIntent::CleanupScrollDown),
        _ => None,
    }
}

fn map_launch_card(key: KeyEvent) -> Option<BoardIntent> {
    if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
        return Some(BoardIntent::Quit);
    }
    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
    {
        return None;
    }
    match key.code {
        KeyCode::Char('?') => Some(BoardIntent::OpenHelp),
        KeyCode::Char('y') => Some(BoardIntent::LaunchUnarchive),
        KeyCode::Char('n') | KeyCode::Esc => Some(BoardIntent::LaunchKeepArchived),
        KeyCode::Up => Some(BoardIntent::CleanupSelectUp),
        KeyCode::Down => Some(BoardIntent::CleanupSelectDown),
        KeyCode::Enter => Some(BoardIntent::CleanupRunSelected),
        KeyCode::PageUp => Some(BoardIntent::CleanupScrollUp),
        KeyCode::PageDown => Some(BoardIntent::CleanupScrollDown),
        _ => None,
    }
}

/// Help opens with its search field focused. Printable keys, including `?`, `j`, and `q`,
/// edit that query; arrows and page keys scroll the filtered list. Esc clears, then closes.
fn map_help(key: KeyEvent) -> Option<BoardIntent> {
    if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
        return Some(BoardIntent::Quit);
    }
    if query_deletes_word(&key) {
        return Some(BoardIntent::HelpQueryDeleteWord);
    }
    if let Some(character) = altgr_text_char(&key) {
        return Some(BoardIntent::HelpQueryInsert(character));
    }
    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
    {
        return None;
    }
    match key.code {
        KeyCode::Esc => Some(BoardIntent::CloseLayer),
        KeyCode::Backspace => Some(BoardIntent::HelpQueryBackspace),
        KeyCode::Up | KeyCode::PageUp => Some(BoardIntent::HelpScrollUp),
        KeyCode::Down | KeyCode::PageDown => Some(BoardIntent::HelpScrollDown),
        KeyCode::Char(character) if !character.is_control() => {
            Some(BoardIntent::HelpQueryInsert(character))
        }
        _ => None,
    }
}

/// Project selector modal.
fn map_project_picker(key: KeyEvent) -> Option<BoardIntent> {
    let mods = key.modifiers;
    if mods.contains(KeyModifiers::CONTROL)
        && !mods.intersects(KeyModifiers::ALT | KeyModifiers::SUPER)
    {
        return match key.code {
            KeyCode::Char('f') => Some(BoardIntent::File),
            KeyCode::Char('u') => Some(BoardIntent::Undo),
            KeyCode::Char('e') => Some(BoardIntent::BeginEditProjectTitle),
            _ => None,
        };
    }
    if mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) {
        return None;
    }
    match key.code {
        KeyCode::Char('?') => Some(BoardIntent::OpenHelp),
        KeyCode::Esc | KeyCode::Char('q') => Some(BoardIntent::CancelProjectPicker),
        KeyCode::Enter => Some(BoardIntent::ConfirmProjectChoice),
        KeyCode::Char('j') | KeyCode::Down => Some(BoardIntent::ProjectPickerNext),
        KeyCode::Char('k') | KeyCode::Up => Some(BoardIntent::ProjectPickerPrev),
        KeyCode::Tab | KeyCode::Left | KeyCode::Right => Some(BoardIntent::ProjectPickerSwitchTab),
        KeyCode::Char('s') => Some(BoardIntent::ProjectPickerCycleSort),
        _ => None,
    }
}

/// The inline project title editor: a one-line draft. `Enter` (or `shift+Enter`) saves,
/// `Esc` or `ctrl+c` cancels, and every other key edits like a task title.
fn map_project_title_edit(key: KeyEvent) -> Option<BoardIntent> {
    if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
        return None;
    }
    let plain_or_shift = !key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
    if key.code == KeyCode::Enter && plain_or_shift {
        return Some(BoardIntent::ConfirmProjectTitle);
    }
    match map_form_edit_key(CaptureField::Thread, FormEditNavigation::None, false, key)? {
        BoardIntent::CancelEdit => Some(BoardIntent::CancelProjectTitle),
        BoardIntent::ConfirmEdit | BoardIntent::ShiftEnterAsCtrlJ => {
            Some(BoardIntent::ConfirmProjectTitle)
        }
        intent => Some(intent),
    }
}

/// Searchable list picker (thread filter / projects View). Printable keys narrow the
/// query, arrows move, Enter applies, Esc cancels — the palette's contract with counts.
fn map_list_picker(key: KeyEvent) -> Option<BoardIntent> {
    if query_deletes_word(&key) {
        return Some(BoardIntent::ListPickerQueryDeleteWord);
    }
    if let Some(character) = altgr_text_char(&key) {
        return Some(BoardIntent::ListPickerQueryInsert(character));
    }
    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
    {
        return None;
    }
    match key.code {
        KeyCode::Esc => Some(BoardIntent::CancelListPicker),
        KeyCode::Enter => Some(BoardIntent::ConfirmListPicker),
        KeyCode::Down => Some(BoardIntent::ListPickerNext),
        KeyCode::Up => Some(BoardIntent::ListPickerPrev),
        KeyCode::Left => Some(BoardIntent::SwitchListPickerTab(false)),
        KeyCode::Right => Some(BoardIntent::SwitchListPickerTab(true)),
        KeyCode::Backspace => Some(BoardIntent::ListPickerQueryBackspace),
        KeyCode::Tab => Some(BoardIntent::ListPickerTabNext),
        KeyCode::BackTab => Some(BoardIntent::ListPickerTabPrev),
        KeyCode::Char(character) if !character.is_control() => {
            Some(BoardIntent::ListPickerQueryInsert(character))
        }
        _ => None,
    }
}

fn map_save_recovery(key: KeyEvent) -> Option<BoardIntent> {
    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
    {
        return None;
    }
    match key.code {
        KeyCode::Char('?') => Some(BoardIntent::OpenHelp),
        KeyCode::Char('r') | KeyCode::Enter => Some(BoardIntent::RetrySave),
        KeyCode::Char('c') | KeyCode::Esc => Some(BoardIntent::CancelSave),
        KeyCode::Char('j') | KeyCode::Down => Some(BoardIntent::SelectNext),
        KeyCode::Char('k') | KeyCode::Up => Some(BoardIntent::SelectPrev),
        _ => None,
    }
}

/// Palette: printable keys type the query, so movement stays on arrows and Tab.
fn map_palette(key: KeyEvent) -> Option<BoardIntent> {
    if query_deletes_word(&key) {
        return Some(BoardIntent::CommandQueryDeleteWord);
    }
    if let Some(character) = altgr_text_char(&key) {
        return Some(BoardIntent::CommandQueryInsert(character));
    }
    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
    {
        return None;
    }
    match key.code {
        KeyCode::Esc => Some(BoardIntent::CloseCommandSurface),
        KeyCode::Enter => Some(BoardIntent::ConfirmCommand),
        KeyCode::Down | KeyCode::Tab => Some(BoardIntent::CommandNext),
        KeyCode::Up | KeyCode::BackTab => Some(BoardIntent::CommandPrev),
        KeyCode::Backspace => Some(BoardIntent::CommandQueryBackspace),
        KeyCode::Char(character) if !character.is_control() => {
            Some(BoardIntent::CommandQueryInsert(character))
        }
        _ => None,
    }
}

/// Thin mode-only wrapper for the title and notes task editors.
fn map_edit(mode: BoardInputMode, key: KeyEvent) -> Option<BoardIntent> {
    let focused = match mode {
        BoardInputMode::EditTitle => CaptureField::Title,
        BoardInputMode::EditNotes => CaptureField::Notes,
        _ => return None,
    };
    map_form_edit_key(focused, FormEditNavigation::None, true, key)
}
