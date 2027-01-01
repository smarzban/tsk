//! Normal-mode key table and derived lookup/help lists.

use crossterm::event::KeyCode;

use crate::domain::HumanStatus;

use super::intent::{BoardIntent, MarkDirection};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NormalModifier {
    Bare,
    Shift,
    Ctrl,
}

/// One normal-mode key → intent entry. Help text and `map_normal` share this table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NormalKeyEntry {
    pub(super) code: KeyCode,
    pub(super) intent: BoardIntent,
    pub(super) help_chord: &'static str,
    pub(super) help_label: &'static str,
    pub(super) modifier: NormalModifier,
}

/// Canonical the normal-mode map. Single source for keys and help.
pub(super) const NORMAL_KEYMAP: &[NormalKeyEntry] = &[
    NormalKeyEntry {
        code: KeyCode::Char('j'),
        intent: BoardIntent::SelectNext,
        help_chord: "↑↓ / jk",
        help_label: "move up / down",
        modifier: NormalModifier::Bare,
    },
    NormalKeyEntry {
        code: KeyCode::Down,
        intent: BoardIntent::SelectNext,
        help_chord: "↑↓ / jk",
        help_label: "move up / down",
        modifier: NormalModifier::Bare,
    },
    NormalKeyEntry {
        code: KeyCode::Char('k'),
        intent: BoardIntent::SelectPrev,
        help_chord: "↑↓ / jk",
        help_label: "move up / down",
        modifier: NormalModifier::Bare,
    },
    NormalKeyEntry {
        code: KeyCode::Up,
        intent: BoardIntent::SelectPrev,
        help_chord: "↑↓ / jk",
        help_label: "move up / down",
        modifier: NormalModifier::Bare,
    },
    NormalKeyEntry {
        code: KeyCode::Char('M'),
        intent: BoardIntent::ToggleMarkMode,
        help_chord: "shift+M",
        help_label: "start / stop multi-select",
        modifier: NormalModifier::Bare,
    },
    NormalKeyEntry {
        code: KeyCode::Down,
        intent: BoardIntent::MarkExtend(MarkDirection::Down),
        help_chord: "shift+↑↓",
        help_label: "mark and move (multi-select)",
        modifier: NormalModifier::Shift,
    },
    NormalKeyEntry {
        code: KeyCode::Up,
        intent: BoardIntent::MarkExtend(MarkDirection::Up),
        help_chord: "shift+↑↓",
        help_label: "mark and move (multi-select)",
        modifier: NormalModifier::Shift,
    },
    NormalKeyEntry {
        code: KeyCode::Char(' '),
        intent: BoardIntent::MarkToggle,
        help_chord: "space",
        help_label: "mark / unmark (multi-select)",
        modifier: NormalModifier::Bare,
    },
    NormalKeyEntry {
        code: KeyCode::Enter,
        intent: BoardIntent::OpenTaskPage,
        help_chord: "enter",
        help_label: "open task or group's board",
        modifier: NormalModifier::Bare,
    },
    NormalKeyEntry {
        code: KeyCode::Right,
        intent: BoardIntent::PeekDetail,
        help_chord: "←/h · →/l",
        help_label: "close / peek · fold / unfold header",
        modifier: NormalModifier::Bare,
    },
    NormalKeyEntry {
        code: KeyCode::Char('l'),
        intent: BoardIntent::PeekDetail,
        help_chord: "←/h · →/l",
        help_label: "close / peek · fold / unfold header",
        modifier: NormalModifier::Bare,
    },
    NormalKeyEntry {
        code: KeyCode::Left,
        intent: BoardIntent::CollapseDetail,
        help_chord: "←/h · →/l",
        help_label: "close / peek · fold / unfold header",
        modifier: NormalModifier::Bare,
    },
    NormalKeyEntry {
        code: KeyCode::Char('h'),
        intent: BoardIntent::CollapseDetail,
        help_chord: "←/h · →/l",
        help_label: "close / peek · fold / unfold header",
        modifier: NormalModifier::Bare,
    },
    NormalKeyEntry {
        code: KeyCode::Esc,
        intent: BoardIntent::CloseLayer,
        help_chord: "esc",
        help_label: "close, or quit from the board",
        modifier: NormalModifier::Bare,
    },
    NormalKeyEntry {
        code: KeyCode::Char('s'),
        intent: BoardIntent::PrimaryVerb,
        help_chord: "s",
        help_label: "start",
        modifier: NormalModifier::Ctrl,
    },
    // `@` opens the assignee picker, an input surface like `t`: nothing changes until its
    // Enter, so it stays bare rather than taking the verb modifier.
    NormalKeyEntry {
        code: KeyCode::Char('@'),
        intent: BoardIntent::OpenAssigneePicker,
        help_chord: "@",
        help_label: "assign an agent, you, or a person",
        modifier: NormalModifier::Bare,
    },
    // `e` opens the environment picker, an input surface like `@`. The help card lists it on a
    // board with other machines only.
    NormalKeyEntry {
        code: KeyCode::Char('e'),
        intent: BoardIntent::OpenEnvPicker,
        help_chord: "e",
        help_label: "choose where it runs",
        modifier: NormalModifier::Bare,
    },
    // `r` opens the reply box under a blocked row (the feedback box under a review row): an
    // editor like `@`'s picker, so bare.
    NormalKeyEntry {
        code: KeyCode::Char('r'),
        intent: BoardIntent::BeginReply,
        help_chord: "r",
        help_label: "reply (blocked) / give feedback",
        modifier: NormalModifier::Bare,
    },
    NormalKeyEntry {
        code: KeyCode::Char('d'),
        intent: BoardIntent::Complete,
        help_chord: "d",
        help_label: "mark done",
        modifier: NormalModifier::Ctrl,
    },
    NormalKeyEntry {
        code: KeyCode::Char('n'),
        intent: BoardIntent::SetStatus(HumanStatus::Ready),
        help_chord: "n",
        help_label: "mark ready (next)",
        modifier: NormalModifier::Ctrl,
    },
    NormalKeyEntry {
        code: KeyCode::Char('o'),
        intent: BoardIntent::Reopen,
        help_chord: "o",
        help_label: "send to inbox",
        modifier: NormalModifier::Ctrl,
    },
    NormalKeyEntry {
        code: KeyCode::Char('b'),
        intent: BoardIntent::ToggleBlock,
        help_chord: "b",
        help_label: "block / unblock",
        modifier: NormalModifier::Ctrl,
    },
    NormalKeyEntry {
        code: KeyCode::Char('r'),
        intent: BoardIntent::ToggleReview,
        help_chord: "r",
        help_label: "send to review / back to ready",
        modifier: NormalModifier::Ctrl,
    },
    NormalKeyEntry {
        code: KeyCode::Char('e'),
        intent: BoardIntent::BeginEditTitle,
        help_chord: "e",
        help_label: "edit title",
        modifier: NormalModifier::Ctrl,
    },
    NormalKeyEntry {
        code: KeyCode::Char('x'),
        intent: BoardIntent::SoftDelete,
        help_chord: "x / delete",
        help_label: "delete task (press twice)",
        modifier: NormalModifier::Ctrl,
    },
    NormalKeyEntry {
        code: KeyCode::Delete,
        intent: BoardIntent::SoftDelete,
        help_chord: "x / delete",
        help_label: "delete task (press twice)",
        modifier: NormalModifier::Ctrl,
    },
    NormalKeyEntry {
        code: KeyCode::Char('u'),
        intent: BoardIntent::Undo,
        help_chord: "u",
        help_label: "undo last change",
        modifier: NormalModifier::Ctrl,
    },
    NormalKeyEntry {
        code: KeyCode::Char('f'),
        intent: BoardIntent::File,
        help_chord: "f",
        help_label: "archive / restore task",
        modifier: NormalModifier::Ctrl,
    },
    // `+` opens an input surface, like bare `:` palette, `d` drawer, and `?` help. It is
    // not a task-mutating verb, so it does not take the configured verb modifier.
    NormalKeyEntry {
        code: KeyCode::Char('+'),
        intent: BoardIntent::OpenCapture,
        help_chord: "+",
        help_label: "add task",
        modifier: NormalModifier::Bare,
    },
    // Bare `d` opens the done drawer; the same letter with Ctrl is the done verb. The
    // map keys on (code, modifier class), so both live here.
    NormalKeyEntry {
        code: KeyCode::Char('d'),
        intent: BoardIntent::ToggleDoneDrawer,
        help_chord: "d",
        help_label: "show / hide done drawer",
        modifier: NormalModifier::Bare,
    },
    // Takes Ctrl though it changes nothing: bare `g` groups the board and folds the page's trail.
    NormalKeyEntry {
        code: KeyCode::Char('g'),
        intent: BoardIntent::FocusAgent,
        help_chord: "g",
        help_label: "go to the task's agent",
        modifier: NormalModifier::Ctrl,
    },
    // Bare `g` / `s` open the group and sort pickers; bare `f` / `F` fold. Like `d`, the
    // bare letters are navigation beside their Ctrl verbs (`ctrl+s` start, `ctrl+f` archive).
    NormalKeyEntry {
        code: KeyCode::Char('g'),
        intent: BoardIntent::OpenGroupPicker,
        help_chord: "g",
        help_label: "group by",
        modifier: NormalModifier::Bare,
    },
    NormalKeyEntry {
        code: KeyCode::Char('s'),
        intent: BoardIntent::OpenSortPicker,
        help_chord: "s",
        help_label: "sort by",
        modifier: NormalModifier::Bare,
    },
    NormalKeyEntry {
        code: KeyCode::Char('f'),
        intent: BoardIntent::FoldGroup,
        help_chord: "f",
        help_label: "fold / unfold group",
        modifier: NormalModifier::Bare,
    },
    NormalKeyEntry {
        code: KeyCode::Char('F'),
        intent: BoardIntent::FoldAllGroups,
        help_chord: "shift+F",
        help_label: "fold / unfold all groups",
        modifier: NormalModifier::Bare,
    },
    // `z` hides the message lines under board rows: a view key like `g` / `s`, so bare.
    NormalKeyEntry {
        code: KeyCode::Char('z'),
        intent: BoardIntent::ToggleMessages,
        help_chord: "z",
        help_label: "hide / show agent messages",
        modifier: NormalModifier::Bare,
    },
    // The project slot is mouse-clickable; `p` gives the keyboard the same route.
    NormalKeyEntry {
        code: KeyCode::Char('p'),
        intent: BoardIntent::OpenProjectSelector,
        help_chord: "p",
        help_label: "choose project",
        modifier: NormalModifier::Bare,
    },
    // `t` opens the project board's thread filter; `v` the projects index's View
    // selector. Both are navigation (bare, not verbs); the reducer gates each to its
    // own destination, so they are inert everywhere else.
    NormalKeyEntry {
        code: KeyCode::Char('t'),
        intent: BoardIntent::OpenThreadFilterPicker,
        help_chord: "t",
        help_label: "filter board",
        modifier: NormalModifier::Bare,
    },
    NormalKeyEntry {
        code: KeyCode::Char('v'),
        intent: BoardIntent::OpenProjectsViewPicker,
        help_chord: "v",
        help_label: "choose view (projects)",
        modifier: NormalModifier::Bare,
    },
    // `H` chooses the Home whose board shows. The help card lists it where there are several.
    NormalKeyEntry {
        code: KeyCode::Char('H'),
        intent: BoardIntent::OpenHomePicker,
        help_chord: "shift+H",
        help_label: "switch Home",
        modifier: NormalModifier::Bare,
    },
    NormalKeyEntry {
        code: KeyCode::Char('/'),
        intent: BoardIntent::FocusSearch,
        help_chord: "/",
        help_label: "search board",
        modifier: NormalModifier::Bare,
    },
    NormalKeyEntry {
        code: KeyCode::Char(':'),
        intent: BoardIntent::OpenCommandPalette,
        help_chord: ":",
        help_label: "open command palette",
        modifier: NormalModifier::Bare,
    },
    NormalKeyEntry {
        code: KeyCode::Char('?'),
        intent: BoardIntent::OpenHelp,
        help_chord: "?",
        help_label: "show all keys",
        modifier: NormalModifier::Bare,
    },
    NormalKeyEntry {
        code: KeyCode::Char('q'),
        intent: BoardIntent::Quit,
        help_chord: "q",
        help_label: "quit",
        modifier: NormalModifier::Ctrl,
    },
];

/// The complete unmodified normal-mode table, for documentation and regression guards.
pub fn normal_mode_keymap() -> Vec<(KeyCode, BoardIntent)> {
    NORMAL_KEYMAP
        .iter()
        .map(|entry| (entry.code, entry.intent.clone()))
        .collect()
}

/// Every active-tier help binding (chord, label) of a board of one machine, derived from the
/// key map. Where a task runs is no question there, and there is no other Home.
pub fn normal_help_bindings() -> Vec<(&'static str, &'static str)> {
    let mut bindings = Vec::new();
    let elsewhere = |entry: &&NormalKeyEntry| {
        matches!(
            entry.intent,
            BoardIntent::OpenEnvPicker | BoardIntent::OpenHomePicker
        )
    };
    for entry in NORMAL_KEYMAP.iter().filter(|entry| !elsewhere(entry)) {
        let binding = (entry.help_chord, entry.help_label);
        if !bindings.contains(&binding) {
            bindings.push(binding);
        }
    }
    bindings
}
