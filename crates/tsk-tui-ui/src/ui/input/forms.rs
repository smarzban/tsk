//! Shared form, quick-add, inline field, search, and paste keymaps.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::ui::board::BoardInputMode;
use crate::ui::capture::CaptureField;

use super::intent::BoardIntent;

/// Map the selected task-page After footer. It is a chooser, never a text editor.
pub(super) fn map_selected_after_key(key: KeyEvent) -> Option<BoardIntent> {
    if key.code == KeyCode::Char('?')
        && !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
    {
        return Some(BoardIntent::OpenHelp);
    }
    if key.code == KeyCode::Enter && key.modifiers.is_empty() {
        return Some(BoardIntent::OpenAfterPicker);
    }
    match map_form_edit_key(CaptureField::After, FormEditNavigation::Form, true, key) {
        intent @ Some(
            BoardIntent::BeginAddStep
            | BoardIntent::ConfirmEdit
            | BoardIntent::CancelEdit
            | BoardIntent::FormFocusNext
            | BoardIntent::FormFocusPrev,
        ) => intent,
        _ => None,
    }
}

/// Map the selected task-page Base footer. It is a chooser, never a text editor.
pub(super) fn map_selected_base_key(key: KeyEvent) -> Option<BoardIntent> {
    map_selected_chooser_key(CaptureField::Base, BoardIntent::OpenBasePicker, key)
}

/// Map the selected checkout footer, a chooser like Base.
pub(super) fn map_selected_checkout_key(key: KeyEvent) -> Option<BoardIntent> {
    map_selected_chooser_key(CaptureField::Checkout, BoardIntent::OpenCheckoutPicker, key)
}

/// Map the selected `runs on` footer, a chooser like Base.
pub(super) fn map_selected_env_key(key: KeyEvent) -> Option<BoardIntent> {
    map_selected_chooser_key(CaptureField::Env, BoardIntent::OpenEnvPicker, key)
}

fn map_selected_chooser_key(
    field: CaptureField,
    opens: BoardIntent,
    key: KeyEvent,
) -> Option<BoardIntent> {
    if key.code == KeyCode::Char('?')
        && !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
    {
        return Some(BoardIntent::OpenHelp);
    }
    if key.code == KeyCode::Enter && key.modifiers.is_empty() {
        return Some(opens);
    }
    match map_form_edit_key(field, FormEditNavigation::Form, true, key) {
        intent @ Some(
            BoardIntent::BeginAddStep
            | BoardIntent::ConfirmEdit
            | BoardIntent::CancelEdit
            | BoardIntent::FormFocusNext
            | BoardIntent::FormFocusPrev,
        ) => intent,
        _ => None,
    }
}

/// Map the selected task-page Thread footer. It is a navigation target until Enter or a
/// second click deliberately opens the text cursor.
pub(super) fn map_selected_thread_key(key: KeyEvent) -> Option<BoardIntent> {
    if key.code == KeyCode::Char('?')
        && !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
    {
        return Some(BoardIntent::OpenHelp);
    }
    if key.code == KeyCode::Enter && key.modifiers.is_empty() {
        return Some(BoardIntent::ToggleThreadEditing);
    }
    // No text cursor is open on a selected Thread, so ctrl+a still adds a step here.
    if key.code == KeyCode::Char('a') && key.modifiers == KeyModifiers::CONTROL {
        return Some(BoardIntent::BeginAddStep);
    }
    // A selected footer is navigation, not an invisible editor. Retain only session controls
    // from the shared field map, so printable input cannot mutate a draft without a cursor.
    match map_form_edit_key(CaptureField::Thread, FormEditNavigation::Form, true, key) {
        intent @ Some(
            BoardIntent::ConfirmEdit
            | BoardIntent::CancelEdit
            | BoardIntent::FormFocusNext
            | BoardIntent::FormFocusPrev,
        ) => intent,
        _ => None,
    }
}

/// Map an active task-page Thread editor. Plain Enter returns to the selected footer, retaining
/// its draft and the surrounding task session; Shift+Enter remains the sole save route.
pub(super) fn map_thread_edit_key(key: KeyEvent) -> Option<BoardIntent> {
    if key.code == KeyCode::Enter && key.modifiers.is_empty() {
        return Some(BoardIntent::ToggleThreadEditing);
    }
    map_form_edit_key(CaptureField::Thread, FormEditNavigation::Form, true, key)
}

/// Map the selected task-page Due footer: navigation until Enter or a second click opens its
/// text cursor, like the selected Thread.
pub(super) fn map_selected_due_key(key: KeyEvent) -> Option<BoardIntent> {
    if key.code == KeyCode::Char('?')
        && !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
    {
        return Some(BoardIntent::OpenHelp);
    }
    if key.code == KeyCode::Enter && key.modifiers.is_empty() {
        return Some(BoardIntent::ToggleDueEditing);
    }
    // No text cursor is open on a selected Due, so ctrl+a still adds a step here.
    if key.code == KeyCode::Char('a') && key.modifiers == KeyModifiers::CONTROL {
        return Some(BoardIntent::BeginAddStep);
    }
    match map_form_edit_key(CaptureField::Due, FormEditNavigation::Form, true, key) {
        intent @ Some(
            BoardIntent::ConfirmEdit
            | BoardIntent::CancelEdit
            | BoardIntent::FormFocusNext
            | BoardIntent::FormFocusPrev,
        ) => intent,
        _ => None,
    }
}

/// Map an active task-page Due editor. Plain Enter returns to the selected footer, keeping its
/// draft; Shift+Enter saves the task session.
pub(super) fn map_due_edit_key(key: KeyEvent) -> Option<BoardIntent> {
    if key.code == KeyCode::Enter && key.modifiers.is_empty() {
        return Some(BoardIntent::ToggleDueEditing);
    }
    map_form_edit_key(CaptureField::Due, FormEditNavigation::Form, true, key)
}

/// Focus-navigation intents layered over the shared field editor map.
///
/// A real board form uses `Form`; single-field edits have no focus navigation. Compatibility
/// wrappers may translate the form focus intent after this shared mapper returns it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FormEditNavigation {
    None,
    Form,
}

/// A printable character typed through AltGr.
///
/// Windows reports AltGr as Ctrl+Alt, so a German layout's `AltGr+8` arrives as `[` with both
/// modifiers set. Text fields take that shape as input; Ctrl alone and Alt alone stay chords,
/// and Super never types. Callers check their chord table first, so a bound Ctrl chord still
/// wins over a bare-letter AltGr collision.
pub(super) fn altgr_text_char(key: &KeyEvent) -> Option<char> {
    let mods = key.modifiers;
    match key.code {
        KeyCode::Char(character)
            if !character.is_control()
                && mods.contains(KeyModifiers::CONTROL | KeyModifiers::ALT)
                && !mods.contains(KeyModifiers::SUPER) =>
        {
            Some(character)
        }
        _ => None,
    }
}

/// A word chord every text field shares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WordChord {
    Left,
    Right,
    DeleteLeft,
    DeleteRight,
}

/// Classify the word chords: `ctrl+←/→` and `alt+←/→` move, `alt+b` / `alt+f` are the Meta
/// spelling of the same motion (`Esc b` / `Esc f`, which many macOS terminals send for
/// Option+arrow and crossterm reports as Alt, so a lone Esc still arrives on its own),
/// `alt+Backspace` and `ctrl+w` delete the word before the cursor, `alt+Delete` and `alt+d`
/// the word after it.
///
/// Alt chords require Alt alone (Shift aside) and `ctrl+w` Ctrl alone: Windows reports AltGr
/// as Ctrl+Alt, so `AltGr+b`, `AltGr+d`, `AltGr+w` must stay text ([`altgr_text_char`]).
/// Only these exact keys match, so `alt+↑` / `alt+↓` keep their own routes.
pub(super) fn word_chord(key: &KeyEvent) -> Option<WordChord> {
    let mods = key.modifiers;
    let ctrl = mods.contains(KeyModifiers::CONTROL);
    let alt = mods.contains(KeyModifiers::ALT);
    let super_key = mods.contains(KeyModifiers::SUPER);
    let alt_only = alt && !ctrl && !super_key;
    match key.code {
        KeyCode::Left if ctrl || alt_only => Some(WordChord::Left),
        KeyCode::Right if ctrl || alt_only => Some(WordChord::Right),
        KeyCode::Char('b') if alt_only => Some(WordChord::Left),
        KeyCode::Char('f') if alt_only => Some(WordChord::Right),
        KeyCode::Backspace if alt_only => Some(WordChord::DeleteLeft),
        KeyCode::Char('w') if ctrl && !alt && !super_key => Some(WordChord::DeleteLeft),
        KeyCode::Delete | KeyCode::Char('d') if alt_only => Some(WordChord::DeleteRight),
        _ => None,
    }
}

/// Line deletes in a text field: `ctrl+u` to line start (what macOS terminals such as Ghostty
/// send for Cmd+Backspace) and `ctrl+k` to line end. Ctrl alone, so AltGr (Ctrl+Alt) letters
/// keep typing. Outside text fields `ctrl+u` stays undo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LineDelete {
    ToStart,
    ToEnd,
}

pub(super) fn line_delete(key: &KeyEvent) -> Option<LineDelete> {
    if !key.modifiers.contains(KeyModifiers::CONTROL)
        || key
            .modifiers
            .intersects(KeyModifiers::ALT | KeyModifiers::SUPER)
    {
        return None;
    }
    match key.code {
        KeyCode::Char('u') => Some(LineDelete::ToStart),
        KeyCode::Char('k') => Some(LineDelete::ToEnd),
        _ => None,
    }
}

/// A one-line search query has no cursor: only deleting its last word applies.
pub(super) fn query_deletes_word(key: &KeyEvent) -> bool {
    word_chord(key) == Some(WordChord::DeleteLeft)
}

/// Map one key for either kind of board form.
///
/// Unlike standalone quick capture, board capture and task editing emit [`BoardIntent`]s. They
/// differ only in the immutable value held by the form, so this is a thin form-navigation wrapper
/// over [`map_form_edit_key`], the sole field-edit implementation.
/// Map the one-line quick-add status input. Its editing chords intentionally match Title.
pub fn map_quick_add_key(key: KeyEvent) -> Option<BoardIntent> {
    let mods = key.modifiers;
    let ctrl = mods.contains(KeyModifiers::CONTROL);
    let alt = mods.contains(KeyModifiers::ALT);
    let shift = mods.contains(KeyModifiers::SHIFT);
    match key.code {
        KeyCode::Enter if shift && !ctrl && !alt => return Some(BoardIntent::QuickAddSaveNext),
        KeyCode::Tab if mods.is_empty() => return Some(BoardIntent::ExpandQuickAdd),
        KeyCode::Char('a') if ctrl => return Some(BoardIntent::QuickAddMoveLineStart),
        KeyCode::Char('e') if ctrl => return Some(BoardIntent::QuickAddMoveLineEnd),
        _ => {}
    }
    if let Some(delete) = line_delete(&key) {
        return Some(match delete {
            LineDelete::ToStart => BoardIntent::QuickAddDeleteToLineStart,
            LineDelete::ToEnd => BoardIntent::QuickAddDeleteToLineEnd,
        });
    }
    if let Some(chord) = word_chord(&key) {
        return Some(match chord {
            WordChord::Left => BoardIntent::QuickAddMoveWordLeft,
            WordChord::Right => BoardIntent::QuickAddMoveWordRight,
            WordChord::DeleteLeft => BoardIntent::QuickAddDeleteWordLeft,
            WordChord::DeleteRight => BoardIntent::QuickAddDeleteWordRight,
        });
    }
    if let Some(character) = altgr_text_char(&key) {
        return Some(BoardIntent::QuickAddInsert(character));
    }
    if mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) {
        return None;
    }
    match key.code {
        KeyCode::Enter => Some(BoardIntent::QuickAddSave),
        KeyCode::Esc => Some(BoardIntent::CancelQuickAdd),
        KeyCode::Backspace => Some(BoardIntent::QuickAddBackspace),
        KeyCode::Delete => Some(BoardIntent::QuickAddDeleteForward),
        KeyCode::Down => Some(BoardIntent::QuickAddCompleteNext),
        KeyCode::Up => Some(BoardIntent::QuickAddCompletePrev),
        KeyCode::Left => Some(BoardIntent::QuickAddMoveLeft),
        KeyCode::Right => Some(BoardIntent::QuickAddMoveRight),
        KeyCode::Home => Some(BoardIntent::QuickAddMoveLineStart),
        KeyCode::End => Some(BoardIntent::QuickAddMoveLineEnd),
        KeyCode::Char(character) if !character.is_control() => {
            Some(BoardIntent::QuickAddInsert(character))
        }
        _ => None,
    }
}

pub fn map_board_form_key(
    focused: CaptureField,
    dropdown_open: bool,
    key: KeyEvent,
) -> Option<BoardIntent> {
    if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
        return None;
    }
    if dropdown_open {
        return map_form_dropdown_key(key);
    }
    map_form_edit_key(focused, FormEditNavigation::Form, false, key)
}

/// Map a retained task form, where Ctrl+A owns inline step capture.
pub fn map_task_form_key(
    focused: CaptureField,
    dropdown_open: bool,
    key: KeyEvent,
) -> Option<BoardIntent> {
    if dropdown_open {
        map_form_dropdown_key(key)
    } else {
        map_form_edit_key(focused, FormEditNavigation::Form, true, key)
    }
}

/// Form dropdown keys own a temporary selection rather than an editable field.
fn map_form_dropdown_key(key: KeyEvent) -> Option<BoardIntent> {
    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
    {
        return None;
    }
    match key.code {
        KeyCode::Char('?') => Some(BoardIntent::OpenHelp),
        KeyCode::Esc => Some(BoardIntent::CancelFormDropdown),
        KeyCode::Enter => Some(BoardIntent::ConfirmFormDropdown),
        KeyCode::Up | KeyCode::Char('k') => Some(BoardIntent::FormDropdownPrev),
        KeyCode::Down | KeyCode::Char('j') => Some(BoardIntent::FormDropdownNext),
        _ => None,
    }
}

/// Shared field-edit key map for board forms and the legacy mode-only edit entry point.
///
/// The chord table runs before modified-key rejection so bound Ctrl presses cannot fall
/// through to printable insertion.
pub(super) fn map_form_edit_key(
    focused: CaptureField,
    navigation: FormEditNavigation,
    task_steps: bool,
    key: KeyEvent,
) -> Option<BoardIntent> {
    if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
        return None;
    }
    let mods = key.modifiers;
    let ctrl = mods.contains(KeyModifiers::CONTROL);
    let alt = mods.contains(KeyModifiers::ALT);
    let shift = mods.contains(KeyModifiers::SHIFT);
    let super_key = mods.contains(KeyModifiers::SUPER);
    // Only these rows have a text cursor; Scope, Assignee, Env, Base and After are choosers.
    let text_field = matches!(
        focused,
        CaptureField::Title | CaptureField::Notes | CaptureField::Thread | CaptureField::Due
    );

    match key.code {
        // Shift+Enter is the one task-session save chord. Alt+Enter is not a fallback here
        // (standalone Capture keeps its own); a modified Enter that is not Shift is inert.
        KeyCode::Enter if shift && !alt && !ctrl && !super_key => {
            return Some(BoardIntent::ConfirmEdit)
        }
        KeyCode::Tab => match navigation {
            FormEditNavigation::None => {}
            FormEditNavigation::Form => return Some(BoardIntent::FormFocusNext),
        },
        KeyCode::BackTab => match navigation {
            FormEditNavigation::None => {}
            FormEditNavigation::Form => return Some(BoardIntent::FormFocusPrev),
        },
        KeyCode::Char('c') if ctrl => return Some(BoardIntent::CancelEdit),
        KeyCode::Char('j') if ctrl && !alt && !super_key => {
            return Some(BoardIntent::ShiftEnterAsCtrlJ)
        }
        // A text cursor owns ctrl+a as line start: macOS terminals send Cmd+← as ctrl+a, the
        // partner of ctrl+e (Cmd+→). Only the cursorless Scope row keeps it as add-step.
        KeyCode::Char('a') if ctrl && task_steps && focused == CaptureField::Scope => {
            return Some(BoardIntent::BeginAddStep)
        }
        KeyCode::Char('a') if ctrl && text_field => return Some(BoardIntent::EditMoveLineStart),
        KeyCode::Char('e') if ctrl && text_field => return Some(BoardIntent::EditMoveLineEnd),
        _ => {}
    }

    if text_field {
        if let Some(delete) = line_delete(&key) {
            return Some(match delete {
                LineDelete::ToStart => BoardIntent::EditDeleteToLineStart,
                LineDelete::ToEnd => BoardIntent::EditDeleteToLineEnd,
            });
        }
        if let Some(chord) = word_chord(&key) {
            return Some(match chord {
                WordChord::Left => BoardIntent::EditMoveWordLeft,
                WordChord::Right => BoardIntent::EditMoveWordRight,
                WordChord::DeleteLeft => BoardIntent::EditDeleteWordLeft,
                WordChord::DeleteRight => BoardIntent::EditDeleteWordRight,
            });
        }
        if let Some(character) = altgr_text_char(&key) {
            return Some(BoardIntent::EditInsert(character));
        }
    }
    // Shift is how a capital letter arrives, so it is not treated as a chord here.
    if mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) {
        return None;
    }

    match focused {
        CaptureField::Scope => match key.code {
            KeyCode::Char('?') => Some(BoardIntent::OpenHelp),
            KeyCode::Esc => Some(BoardIntent::CancelEdit),
            KeyCode::Enter => Some(BoardIntent::OpenFormDropdown(CaptureField::Scope)),
            KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right => {
                Some(BoardIntent::FormCycleScope)
            }
            _ => None,
        },
        CaptureField::Assignee => match key.code {
            KeyCode::Char('?') => Some(BoardIntent::OpenHelp),
            KeyCode::Esc => Some(BoardIntent::CancelEdit),
            KeyCode::Enter => Some(BoardIntent::OpenFormDropdown(CaptureField::Assignee)),
            KeyCode::Char(' ') | KeyCode::Right => Some(BoardIntent::FormAssigneeNext),
            KeyCode::Left => Some(BoardIntent::FormAssigneePrev),
            _ => None,
        },
        CaptureField::Base => match key.code {
            KeyCode::Char('?') => Some(BoardIntent::OpenHelp),
            KeyCode::Esc => Some(BoardIntent::CancelEdit),
            KeyCode::Enter => Some(BoardIntent::OpenBasePicker),
            _ => None,
        },
        CaptureField::Checkout => match key.code {
            KeyCode::Char('?') => Some(BoardIntent::OpenHelp),
            KeyCode::Esc => Some(BoardIntent::CancelEdit),
            KeyCode::Enter => Some(BoardIntent::OpenCheckoutPicker),
            _ => None,
        },
        CaptureField::Env => match key.code {
            KeyCode::Char('?') => Some(BoardIntent::OpenHelp),
            KeyCode::Esc => Some(BoardIntent::CancelEdit),
            KeyCode::Enter => Some(BoardIntent::OpenEnvPicker),
            _ => None,
        },
        CaptureField::After => match key.code {
            KeyCode::Char('?') => Some(BoardIntent::OpenHelp),
            KeyCode::Esc => Some(BoardIntent::CancelEdit),
            KeyCode::Enter => Some(BoardIntent::OpenAfterPicker),
            _ => None,
        },
        CaptureField::Title | CaptureField::Notes | CaptureField::Thread | CaptureField::Due => {
            match key.code {
                KeyCode::Enter if focused == CaptureField::Notes => {
                    Some(BoardIntent::EditInsertLineBreak)
                }
                // A one-line Title is finished by Enter: focus moves on to Notes. Saving stays
                // Shift+Enter (matched above).
                KeyCode::Enter
                    if focused == CaptureField::Title && navigation == FormEditNavigation::Form =>
                {
                    Some(BoardIntent::FormFocusNext)
                }
                // A plain Enter must neither save a thread or due day nor close an inline step
                // editor.
                KeyCode::Enter => None,
                KeyCode::Esc => Some(BoardIntent::CancelEdit),
                KeyCode::Backspace => Some(BoardIntent::EditBackspace),
                KeyCode::Delete => Some(BoardIntent::EditDeleteForward),
                KeyCode::Left => Some(BoardIntent::EditMoveLeft),
                KeyCode::Right => Some(BoardIntent::EditMoveRight),
                // Vertical arrows navigate WRAPPED rows in the multiline Notes draft;
                // Title, Thread, and Due are one line, so they stay inert there.
                KeyCode::Up if focused == CaptureField::Notes => Some(BoardIntent::EditMoveUp),
                KeyCode::Down if focused == CaptureField::Notes => Some(BoardIntent::EditMoveDown),
                KeyCode::Home => Some(BoardIntent::EditMoveLineStart),
                KeyCode::End => Some(BoardIntent::EditMoveLineEnd),
                KeyCode::Char(character) if !character.is_control() => {
                    Some(BoardIntent::EditInsert(character))
                }
                _ => None,
            }
        }
    }
}

pub(super) fn map_search(key: KeyEvent) -> Option<BoardIntent> {
    if query_deletes_word(&key) {
        return Some(BoardIntent::SearchQueryDeleteWord);
    }
    if let Some(character) = altgr_text_char(&key) {
        return Some(BoardIntent::SearchQueryInsert(character));
    }
    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
    {
        return None;
    }
    match key.code {
        KeyCode::Esc => Some(BoardIntent::CloseLayer),
        KeyCode::Enter => Some(BoardIntent::PinSearch),
        KeyCode::Backspace => Some(BoardIntent::SearchQueryBackspace),
        KeyCode::Char(character) if !character.is_control() => {
            Some(BoardIntent::SearchQueryInsert(character))
        }
        _ => None,
    }
}

/// Map a bracketed-paste payload to the intent that inserts it.
///
/// A paste arrives as `Event::Paste`, never as a key press, so it cannot go through
/// [`map_key`]. Text edit modes, the palette, and board search consume one.
pub fn map_edit_paste(mode: BoardInputMode, text: &str) -> Option<BoardIntent> {
    match mode {
        BoardInputMode::QuickAdd => Some(BoardIntent::QuickAddInsertText(text.to_string())),
        BoardInputMode::EditTitle
        | BoardInputMode::EditNotes
        | BoardInputMode::EditThread
        | BoardInputMode::EditDue
        | BoardInputMode::EditStep
        | BoardInputMode::BlockCard
        | BoardInputMode::EditReply
        | BoardInputMode::EditProjectTitle => Some(BoardIntent::EditInsertText(text.to_string())),
        BoardInputMode::SelectThread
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
        | BoardInputMode::TaskPage
        | BoardInputMode::CapturePage => None,
        BoardInputMode::ListPicker => {
            Some(BoardIntent::ListPickerQueryInsertText(text.to_string()))
        }
        BoardInputMode::Search => Some(BoardIntent::SearchQueryInsertText(text.to_string())),
        BoardInputMode::Palette => Some(BoardIntent::CommandQueryInsertText(text.to_string())),
        BoardInputMode::Help => Some(BoardIntent::HelpQueryInsertText(text.to_string())),
        BoardInputMode::Normal | BoardInputMode::ProjectPicker | BoardInputMode::SaveRecovery => {
            None
        }
    }
}
