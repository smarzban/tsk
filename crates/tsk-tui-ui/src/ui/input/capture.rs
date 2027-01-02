//! Standalone capture form keymap and primary-action helpers.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::ui::capture::{CaptureField, CaptureScopeChoice};

use super::forms::altgr_text_char;
use super::intent::{CaptureIntent, PrimaryCaptureAction};

/// Map a key event to a capture form intent for the focused field.
///
/// Only press (and repeat) events produce intents. Unknown keys → `None`.
/// Printable characters insert when title/notes are focused so letters like `s`
/// remain typeable; scope override keys apply when the scope row is focused.
pub fn map_capture_key(focused: CaptureField, key: KeyEvent) -> Option<CaptureIntent> {
    map_capture_key_state(focused, false, false, key)
}

/// Like [`map_capture_key`], with scope path-edit and save-recovery awareness.
///
/// When `path_editing` is true (scope path buffer active), printable keys insert
/// into the path buffer instead of cycling scope.
pub fn map_capture_key_state(
    focused: CaptureField,
    path_editing: bool,
    save_recovery: bool,
    key: KeyEvent,
) -> Option<CaptureIntent> {
    if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
        return None;
    }
    let mods = key.modifiers;
    if save_recovery {
        if mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) {
            return None;
        }
        return match key.code {
            KeyCode::Char('r') | KeyCode::Enter => Some(CaptureIntent::RetrySave),
            KeyCode::Char('c') | KeyCode::Esc => Some(CaptureIntent::CancelSave),
            _ => None,
        };
    }
    if key.code == KeyCode::Char('c') && mods.contains(KeyModifiers::CONTROL) {
        return Some(CaptureIntent::Cancel);
    }
    // Shift-Tab is BackTab; allow SHIFT for BackTab only.
    if key.code == KeyCode::BackTab {
        return Some(CaptureIntent::FocusPrev);
    }
    // The two text fields carry the board's editing chords, so their table runs before the
    // modified-chord rejection below; the scope row is deliberately not part of it.
    if matches!(
        focused,
        CaptureField::Title | CaptureField::Notes | CaptureField::Thread
    ) {
        if let Some(intent) = map_capture_edit_chord(key) {
            return Some(intent);
        }
    }
    let text_field = matches!(
        focused,
        CaptureField::Title | CaptureField::Notes | CaptureField::Thread
    ) || path_editing;
    if text_field {
        if let Some(character) = altgr_text_char(&key) {
            return Some(CaptureIntent::Insert(character));
        }
    }

    if mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) {
        return None;
    }

    // Global (focus-independent) keys. Cancel also aborts a path edit when the model has a
    // path buffer (handled in apply_capture_intent); Enter is per-field, because it opens a
    // line in Notes instead of saving.
    match key.code {
        KeyCode::Esc => return Some(CaptureIntent::Cancel),
        KeyCode::Tab => return Some(CaptureIntent::FocusNext),
        _ => {}
    }

    match focused {
        // Title is one line, so Enter saves the draft; Notes is multi-line, so Enter opens
        // a line and the chord pair above saves instead (ADR 0006).
        CaptureField::Title | CaptureField::Notes | CaptureField::Thread => match key.code {
            KeyCode::Enter => Some(match focused {
                CaptureField::Notes => CaptureIntent::InsertLineBreak,
                _ => CaptureIntent::Save,
            }),
            KeyCode::Backspace => Some(CaptureIntent::Backspace),
            KeyCode::Delete => Some(CaptureIntent::DeleteForward),
            KeyCode::Left => Some(CaptureIntent::MoveLeft),
            KeyCode::Right => Some(CaptureIntent::MoveRight),
            // Vertical arrows navigate WRAPPED rows in the multiline Notes draft;
            // Title and Thread are one line, so they stay inert there.
            KeyCode::Up if focused == CaptureField::Notes => Some(CaptureIntent::MoveUp),
            KeyCode::Down if focused == CaptureField::Notes => Some(CaptureIntent::MoveDown),
            KeyCode::Home => Some(CaptureIntent::MoveLineStart),
            KeyCode::End => Some(CaptureIntent::MoveLineEnd),
            KeyCode::Char(c) if !c.is_control() => Some(CaptureIntent::Insert(c)),
            _ => None,
        },
        // Scope keeps its append-and-backspace path buffer, and Enter confirms the path.
        CaptureField::Scope if path_editing => match key.code {
            KeyCode::Enter => Some(CaptureIntent::Save),
            KeyCode::Backspace => Some(CaptureIntent::Backspace),
            KeyCode::Char(c) if !c.is_control() => Some(CaptureIntent::Insert(c)),
            _ => None,
        },
        CaptureField::Scope => match key.code {
            KeyCode::Enter => Some(CaptureIntent::Save),
            // Explicit scope controls.
            KeyCode::Char('1') => Some(CaptureIntent::SelectScope(CaptureScopeChoice::ThisProject)),
            KeyCode::Char('2') => Some(CaptureIntent::SelectScope(CaptureScopeChoice::Global)),
            KeyCode::Char('3') => Some(CaptureIntent::SelectScope(CaptureScopeChoice::Other)),
            // Scope cycle Global ↔ this_repo.
            KeyCode::Char('s') | KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right => {
                Some(CaptureIntent::CycleScope)
            }
            // Begin arbitrary project path edit.
            KeyCode::Char('p') | KeyCode::Char('e') => Some(CaptureIntent::BeginScopePathEdit),
            _ => None,
        },
        CaptureField::Assignee
        | CaptureField::Env
        | CaptureField::Base
        | CaptureField::Checkout
        | CaptureField::Due
        | CaptureField::After => None,
    }
}

/// The Capture text fields' modified-chord table.
///
/// A pure function of the key event: it never queries a terminal capability. It runs before
/// Capture's modified-chord rejection so a bound Ctrl or Alt press cannot fall through to the
/// printable-character route. `Ctrl+C` is not listed: Capture already cancels on it first.
fn map_capture_edit_chord(key: KeyEvent) -> Option<CaptureIntent> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let super_key = key.modifiers.contains(KeyModifiers::SUPER);

    match key.code {
        KeyCode::Enter if ctrl != alt && !shift && !super_key => Some(CaptureIntent::Save),
        KeyCode::Char('a') if ctrl => Some(CaptureIntent::MoveLineStart),
        KeyCode::Char('e') if ctrl => Some(CaptureIntent::MoveLineEnd),
        KeyCode::Left if ctrl => Some(CaptureIntent::MoveWordLeft),
        KeyCode::Right if ctrl => Some(CaptureIntent::MoveWordRight),
        _ => None,
    }
}

/// Map a bracketed-paste payload to the capture intent that inserts it.
///
/// A paste arrives as `Event::Paste`, never as a key press, so it cannot go through
/// [`map_capture_key`]. Only the two text fields consume one; the scope row does not, unless
/// its path editor is open — pasting a project path into the "other project path" row is the
/// likeliest paste in the product, and it worked before bracketed paste routed the payload
/// away from the key path, so the open path editor accepts a paste exactly as it accepts
/// typed characters.
pub fn map_capture_paste_state(
    focused: CaptureField,
    path_editing: bool,
    text: &str,
) -> Option<CaptureIntent> {
    match focused {
        CaptureField::Title | CaptureField::Notes | CaptureField::Thread => {
            Some(CaptureIntent::InsertText(text.to_string()))
        }
        CaptureField::Scope if path_editing => Some(CaptureIntent::InsertText(text.to_string())),
        CaptureField::Scope
        | CaptureField::Assignee
        | CaptureField::Env
        | CaptureField::Base
        | CaptureField::Checkout
        | CaptureField::Due
        | CaptureField::After => None,
    }
}

/// Which primary capture action an intent advances, if any.
pub fn intent_primary_capture_action(intent: &CaptureIntent) -> Option<PrimaryCaptureAction> {
    match intent {
        CaptureIntent::Save | CaptureIntent::RetrySave => Some(PrimaryCaptureAction::SaveCapture),
        CaptureIntent::Cancel | CaptureIntent::CancelSave => {
            Some(PrimaryCaptureAction::CancelCapture)
        }
        CaptureIntent::Insert(_)
        | CaptureIntent::InsertText(_)
        | CaptureIntent::InsertLineBreak
        | CaptureIntent::Backspace
        | CaptureIntent::DeleteForward
        | CaptureIntent::MoveLeft
        | CaptureIntent::MoveRight
        | CaptureIntent::MoveUp
        | CaptureIntent::MoveDown
        | CaptureIntent::MoveLineStart
        | CaptureIntent::MoveLineEnd
        | CaptureIntent::MoveWordLeft
        | CaptureIntent::MoveWordRight
        | CaptureIntent::FocusNext
        | CaptureIntent::FocusPrev
        | CaptureIntent::FocusField(
            CaptureField::Title | CaptureField::Notes | CaptureField::Thread,
        ) => Some(PrimaryCaptureAction::EditField),
        // Scope row click cycles; path edit and focusing scope are scope interaction.
        CaptureIntent::FocusField(
            CaptureField::Scope
            | CaptureField::Assignee
            | CaptureField::Env
            | CaptureField::Base
            | CaptureField::Checkout
            | CaptureField::Due
            | CaptureField::After,
        )
        | CaptureIntent::CycleScope
        | CaptureIntent::SelectScope(_)
        | CaptureIntent::BeginScopePathEdit => Some(PrimaryCaptureAction::ChangeScope),
    }
}

/// Representative binding for each primary capture action (table test source).
///
/// ChangeScope sample assumes scope field focus; EditField assumes title/notes focus.
pub fn primary_capture_action_sample_key(action: PrimaryCaptureAction) -> KeyEvent {
    let (code, mods) = match action {
        PrimaryCaptureAction::SaveCapture => (KeyCode::Enter, KeyModifiers::NONE),
        PrimaryCaptureAction::CancelCapture => (KeyCode::Esc, KeyModifiers::NONE),
        PrimaryCaptureAction::EditField => (KeyCode::Char('a'), KeyModifiers::NONE),
        PrimaryCaptureAction::ChangeScope => (KeyCode::Char('s'), KeyModifiers::NONE),
    };
    KeyEvent::new(code, mods)
}

/// Focus assumed when sampling a primary capture action key (for table tests).
pub fn primary_capture_action_sample_focus(action: PrimaryCaptureAction) -> CaptureField {
    match action {
        PrimaryCaptureAction::ChangeScope => CaptureField::Scope,
        PrimaryCaptureAction::SaveCapture
        | PrimaryCaptureAction::CancelCapture
        | PrimaryCaptureAction::EditField => CaptureField::Title,
    }
}
