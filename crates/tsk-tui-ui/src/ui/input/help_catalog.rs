//! Grouped help catalog and cached help-card line formatting.

use super::intent::BoardIntent;
use super::keymap::{NormalModifier, NORMAL_KEYMAP};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HelpGroup {
    Navigation,
    TaskActions,
    CreateEdit,
    ViewsFind,
    PickersEditing,
    AppControls,
}

impl HelpGroup {
    const ALL: [Self; 6] = [
        Self::Navigation,
        Self::TaskActions,
        Self::CreateEdit,
        Self::ViewsFind,
        Self::PickersEditing,
        Self::AppControls,
    ];

    const fn title(self) -> &'static str {
        match self {
            Self::Navigation => "NAVIGATION",
            Self::TaskActions => "TASK ACTIONS",
            Self::CreateEdit => "CREATE & EDIT",
            Self::ViewsFind => "VIEWS & FIND",
            Self::PickersEditing => "PICKERS & EDITING",
            Self::AppControls => "APP CONTROLS",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HelpBinding {
    group: HelpGroup,
    chord: String,
    action: &'static str,
    aliases: &'static str,
    /// Says something only on a board with other machines.
    environments: bool,
    /// Says something only where there are several Homes.
    homes: bool,
}

/// A binding a board of one machine has no use for, which its help card leaves out.
fn environment_binding(
    group: HelpGroup,
    chord: &str,
    action: &'static str,
    aliases: &'static str,
) -> HelpBinding {
    HelpBinding {
        environments: true,
        ..help_binding(group, chord, action, aliases)
    }
}

fn help_binding(
    group: HelpGroup,
    chord: impl Into<String>,
    action: &'static str,
    aliases: &'static str,
) -> HelpBinding {
    HelpBinding {
        group,
        chord: chord.into(),
        action,
        aliases,
        environments: false,
        homes: false,
    }
}

fn board_help_group(intent: &BoardIntent) -> HelpGroup {
    match intent {
        BoardIntent::SelectNext
        | BoardIntent::SelectPrev
        | BoardIntent::ToggleMarkMode
        | BoardIntent::MarkToggle
        | BoardIntent::MarkToggleAt(_)
        | BoardIntent::MarkExtend(_)
        | BoardIntent::MarkClear
        | BoardIntent::OpenTaskPage
        | BoardIntent::PeekDetail
        | BoardIntent::CollapseDetail => HelpGroup::Navigation,
        BoardIntent::PrimaryVerb
        | BoardIntent::OpenAssigneePicker
        | BoardIntent::OpenEnvPicker
        | BoardIntent::SetStatus(_)
        | BoardIntent::Complete
        | BoardIntent::Reopen
        | BoardIntent::ToggleBlock
        | BoardIntent::ToggleReview
        | BoardIntent::SoftDelete
        | BoardIntent::Undo
        | BoardIntent::UndoDelete
        | BoardIntent::File => HelpGroup::TaskActions,
        BoardIntent::OpenCapture | BoardIntent::BeginEditTitle => HelpGroup::CreateEdit,
        BoardIntent::ToggleDoneDrawer
        | BoardIntent::OpenGroupPicker
        | BoardIntent::OpenSortPicker
        | BoardIntent::OpenHomePicker
        | BoardIntent::FoldGroup
        | BoardIntent::FoldAllGroups
        | BoardIntent::ToggleMessages
        | BoardIntent::OpenProjectSelector
        | BoardIntent::OpenThreadFilterPicker
        | BoardIntent::FocusSearch
        | BoardIntent::OpenProjectsViewPicker
        | BoardIntent::OpenCommandPalette => HelpGroup::ViewsFind,
        BoardIntent::CloseLayer | BoardIntent::OpenHelp | BoardIntent::Quit => {
            HelpGroup::AppControls
        }
        _ => HelpGroup::PickersEditing,
    }
}

/// Every help binding, functionally grouped. The board entries continue to come from the
/// live keymap; surface-specific entries name their context so repeated keys stay clear.
fn help_bindings() -> Vec<HelpBinding> {
    let mut bindings = Vec::new();
    for entry in NORMAL_KEYMAP {
        let chord = if entry.modifier == NormalModifier::Ctrl {
            entry
                .help_chord
                .split(" / ")
                .map(|part| format!("ctrl+{part}"))
                .collect::<Vec<_>>()
                .join(" / ")
        } else {
            entry.help_chord.to_string()
        };
        let mut binding = help_binding(
            board_help_group(&entry.intent),
            chord,
            entry.help_label,
            match board_help_group(&entry.intent) {
                HelpGroup::TaskActions => "task status lifecycle complete finish",
                HelpGroup::CreateEdit => "task capture create editing",
                HelpGroup::ViewsFind => "board filter search open",
                HelpGroup::AppControls if entry.intent == BoardIntent::Quit => {
                    "exit close board page help picker non-editing surfaces"
                }
                _ => "board",
            },
        );
        binding.environments = entry.intent == BoardIntent::OpenEnvPicker;
        binding.homes = entry.intent == BoardIntent::OpenHomePicker;
        if !bindings
            .iter()
            .any(|seen: &HelpBinding| seen.chord == binding.chord && seen.action == binding.action)
        {
            bindings.push(binding);
        }
    }

    bindings.extend([
        help_binding(
            HelpGroup::Navigation,
            "click",
            "select row or header",
            "mouse",
        ),
        help_binding(HelpGroup::Navigation, "double-click", "open task", "mouse"),
        help_binding(
            HelpGroup::Navigation,
            "double-click (header)",
            "open its board, or fold / unfold",
            "mouse header group",
        ),
        help_binding(
            HelpGroup::Navigation,
            "← / → (header)",
            "fold / unfold header",
            "group inbox",
        ),
        help_binding(
            HelpGroup::ViewsFind,
            "1",
            "open desk",
            "switch view navigate board",
        ),
        help_binding(
            HelpGroup::ViewsFind,
            "2",
            "open last project",
            "switch view navigate board",
        ),
        help_binding(
            HelpGroup::ViewsFind,
            "3",
            "open projects",
            "switch view navigate board",
        ),
        help_binding(
            HelpGroup::AppControls,
            "ctrl+c",
            "quit (board, pages, Help, launch card)",
            "exit close app",
        ),
        help_binding(
            HelpGroup::AppControls,
            "ctrl+l",
            "redraw, restore the mouse",
            "repaint refresh blank screen",
        ),
        help_binding(
            HelpGroup::CreateEdit,
            "ctrl+e",
            "edit title / selected step (task page)",
            "rename checklist",
        ),
        help_binding(
            HelpGroup::CreateEdit,
            "ctrl+a",
            "add step below selected (task page)",
            "create insert checklist",
        ),
        help_binding(
            HelpGroup::TaskActions,
            "alt+↑ / alt+↓",
            "move step up / down (task page)",
            "reorder checklist up down",
        ),
        help_binding(
            HelpGroup::Navigation,
            "tab / ↓",
            "go to steps (task page)",
            "move checklist",
        ),
        help_binding(
            HelpGroup::Navigation,
            "shift+tab",
            "select previous step (task page)",
            "move checklist",
        ),
        help_binding(
            HelpGroup::TaskActions,
            "enter",
            "check / uncheck step (task page)",
            "check complete checklist",
        ),
        help_binding(
            HelpGroup::TaskActions,
            "ctrl+x",
            "delete step / reply / task (task page)",
            "remove checklist",
        ),
        help_binding(
            HelpGroup::TaskActions,
            "r",
            "reply / give feedback (task page)",
            "answer question blocked",
        ),
        help_binding(
            HelpGroup::TaskActions,
            "enter (option)",
            "reply with selected option (task page)",
            "answer question blocked",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "ctrl+x (assignee)",
            "remove a person from the list",
            "assign typo name hide forget",
        ),
        help_binding(
            HelpGroup::TaskActions,
            "w (blocked / review)",
            "change who it waits on (task page)",
            "hand off waiting on blocked review",
        ),
        help_binding(
            HelpGroup::TaskActions,
            "enter (top line)",
            "change who it waits on (task page)",
            "hand off waiting on blocked review",
        ),
        help_binding(
            HelpGroup::TaskActions,
            "1-9 (blocked)",
            "reply with option N (task page)",
            "answer question blocked choose number",
        ),
        help_binding(
            HelpGroup::TaskActions,
            "ctrl+s (blocked / review)",
            "unblock / send back",
            "answer blocked review send back",
        ),
        help_binding(
            HelpGroup::TaskActions,
            "ctrl+w (review)",
            "launch waiting-on agent as reviewer",
            "review launch agent pane",
        ),
        help_binding(
            HelpGroup::TaskActions,
            "enter (check)",
            "cycle check: open → passed → failed",
            "review check pass fail",
        ),
        help_binding(
            HelpGroup::TaskActions,
            "enter (n passed)",
            "show / hide passed checks (task page)",
            "review check",
        ),
        help_binding(
            HelpGroup::Navigation,
            "g",
            "show / hide paper trail (task page)",
            "activity history who what",
        ),
        help_binding(
            HelpGroup::Navigation,
            "o",
            "open selected artifact (task page)",
            "url link file browser reference",
        ),
        help_binding(
            HelpGroup::Navigation,
            "enter (paper trail)",
            "expand trail or record (task page)",
            "activity history",
        ),
        help_binding(
            HelpGroup::CreateEdit,
            "ctrl+e (blocked)",
            "edit block reason / reply (task page)",
            "block reason question",
        ),
        help_binding(
            HelpGroup::CreateEdit,
            "ctrl+e (review)",
            "edit review / feedback (task page)",
            "review check",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "shift+enter (reply)",
            "save reply",
            "answer blocked",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "ctrl+s (reply)",
            "save reply and unblock",
            "answer blocked ready",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "ctrl+s (feedback)",
            "send back to agent",
            "review send back started",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "ctrl+d (feedback)",
            "approve and mark done",
            "review approve done",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "tab (block card)",
            "next field (block card)",
            "block reason question",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "tab (review card)",
            "next field (review card)",
            "review check",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "shift+enter (review card)",
            "add check line",
            "review check",
        ),
        help_binding(
            HelpGroup::Navigation,
            "↑↓ / jk",
            "scroll page (task page)",
            "move view notes steps",
        ),
        help_binding(
            HelpGroup::Navigation,
            "←/h · →/l",
            "slide board / task panes (wide)",
            "move view slider",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "enter (title)",
            "go to next field",
            "editing form",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "enter (notes)",
            "insert line break",
            "editing form",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "enter (step)",
            "save step, add next",
            "editing form checklist",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "enter (thread)",
            "edit / stop editing thread",
            "footer group",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "shift+enter",
            "save changes",
            "editing form commit",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "tab",
            "go to next field (editing)",
            "form move",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "shift+tab",
            "go to previous field (editing)",
            "form move",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "space / ← / →",
            "cycle project / desk (editing)",
            "form project desk",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "enter (project)",
            "choose project / desk (editing)",
            "editing form project desk",
        ),
        help_binding(
            HelpGroup::CreateEdit,
            "enter",
            "add task (quick-add)",
            "capture create",
        ),
        help_binding(
            HelpGroup::CreateEdit,
            "shift+enter",
            "add task, keep open (quick-add)",
            "capture create another",
        ),
        help_binding(
            HelpGroup::CreateEdit,
            "tab",
            "add notes and details (quick-add)",
            "capture details",
        ),
        help_binding(
            HelpGroup::CreateEdit,
            "tab / ↑↓ (name list)",
            "complete a name (quick-add)",
            "capture token autocomplete suggest",
        ),
        help_binding(
            HelpGroup::CreateEdit,
            "@ # + = >",
            "sign for !a !t !p !b !w (quick-add)",
            "capture token sign short assignee thread project base after",
        ),
        help_binding(
            HelpGroup::CreateEdit,
            "!p name",
            "set project (quick-add)",
            "capture scope",
        ),
        help_binding(
            HelpGroup::CreateEdit,
            "!p",
            "put on desk (quick-add)",
            "capture scope",
        ),
        help_binding(
            HelpGroup::CreateEdit,
            "!t name",
            "set thread (quick-add)",
            "capture group",
        ),
        help_binding(
            HelpGroup::CreateEdit,
            "!t",
            "clear thread (quick-add)",
            "capture group none",
        ),
        environment_binding(
            HelpGroup::CreateEdit,
            "!e name",
            "choose where it runs (quick-add)",
            "capture environment machine",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "↑↓",
            "move up / down (picker)",
            "select navigation",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "jk",
            "move up / down (project picker)",
            "select navigation",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "type",
            "narrow list (picker / palette)",
            "search find query",
        ),
        help_binding(
            HelpGroup::AppControls,
            "type",
            "search keys (Help)",
            "keys actions groups aliases",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "enter",
            "choose / run (picker / palette)",
            "select run",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "enter (after picker)",
            "pin or unpin a task",
            "after wait select tick",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "ctrl+x (after picker)",
            "unpin every task",
            "after wait clear all",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "shift+enter (after picker)",
            "save what it runs after",
            "after wait apply",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "ctrl+f (picker)",
            "archive project",
            "hide file",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "ctrl+u (picker)",
            "unarchive project",
            "restore",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "ctrl+e (picker / Projects)",
            "edit project title",
            "rename name title",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "s (project picker)",
            "next project order",
            "sort projects name newest oldest",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "tab / ← / →",
            "switch tab (project picker)",
            "main archived view",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "tab / ← / →",
            "switch tab (filter / view picker)",
            "filter threads projects view",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "tab",
            "next option (picker / palette)",
            "select move",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "ctrl+c",
            "cancel editing",
            "close form input",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "ctrl+a",
            "go to line start (text input)",
            "cursor home quick-add editing",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "ctrl+e",
            "go to line end (text input)",
            "cursor quick-add editing",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "ctrl+← / alt+←",
            "move one word left (text input)",
            "cursor editing quick-add option meta esc b",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "ctrl+→ / alt+→",
            "move one word right (text input)",
            "cursor editing quick-add option meta esc f",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "alt+backspace / ctrl+w",
            "delete word left (text, search)",
            "erase editing quick-add option palette filter",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "ctrl+u / ctrl+k",
            "delete to line start / end (text)",
            "erase editing quick-add cmd backspace kill",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "alt+delete / alt+d",
            "delete word right (text)",
            "erase editing quick-add option",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "←",
            "move one character left (text input)",
            "cursor editing quick-add",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "→",
            "move one character right (text input)",
            "cursor editing quick-add",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "↑",
            "move up a line (notes)",
            "cursor editing text",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "↓",
            "move down a line (notes)",
            "cursor editing text",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "home",
            "go to line start (text input)",
            "cursor editing quick-add",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "end",
            "go to line end (text input)",
            "cursor editing quick-add",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "backspace",
            "delete previous character (text input)",
            "edit query filter",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "delete",
            "delete next character (text input)",
            "edit cursor",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "esc",
            "cancel editing",
            "close form input",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "q",
            "close project picker",
            "cancel",
        ),
        help_binding(
            HelpGroup::PickersEditing,
            "shift+tab",
            "previous option (picker / palette)",
            "select move",
        ),
        help_binding(
            HelpGroup::AppControls,
            "y",
            "unarchive this project (launch prompt)",
            "restore prompt",
        ),
        help_binding(
            HelpGroup::AppControls,
            "n",
            "keep archived (launch prompt)",
            "cancel prompt desk",
        ),
        help_binding(
            HelpGroup::AppControls,
            "r / enter",
            "retry failed save",
            "recovery persistence",
        ),
        help_binding(
            HelpGroup::AppControls,
            "c / esc",
            "cancel failed save",
            "recovery persistence",
        ),
        help_binding(
            HelpGroup::AppControls,
            "↑↓ / jk",
            "move up / down (failed save)",
            "recovery select",
        ),
        help_binding(
            HelpGroup::AppControls,
            "↑↓ / page keys",
            "scroll (Help)",
            "search results",
        ),
        help_binding(
            HelpGroup::AppControls,
            "esc",
            "clear search / close (Help)",
            "query cancel",
        ),
    ]);
    bindings
}

/// The help card's bindings, built once: the keymap they describe never changes in a process.
struct HelpCatalog {
    bindings: Vec<HelpBinding>,
    /// Each binding's group, chord, action, and aliases, lowercased, for the query filter.
    searchable: Vec<String>,
}

static HELP_CATALOG: std::sync::OnceLock<HelpCatalog> = std::sync::OnceLock::new();

fn help_catalog() -> &'static HelpCatalog {
    HELP_CATALOG.get_or_init(|| {
        let bindings = help_bindings();
        let searchable = bindings
            .iter()
            .map(|binding| {
                format!(
                    "{} {} {} {}",
                    binding.group.title(),
                    binding.chord,
                    binding.action,
                    binding.aliases
                )
                .to_ascii_lowercase()
            })
            .collect();
        HelpCatalog {
            bindings,
            searchable,
        }
    })
}

/// What a board has that not every one does, and the help card keys for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct HelpFor {
    /// Other machines.
    pub(crate) environments: bool,
    /// Other Homes.
    pub(crate) homes: bool,
}

/// Complete, one-binding-per-row help content, filtered by shortcut, action, functional
/// group, or aliases. Group headings only appear when they retain a matching binding.
pub fn help_card_lines_for_query(query: &str) -> Vec<String> {
    help_card_lines_shared(query, HelpFor::default()).to_vec()
}

/// [`help_card_lines_for_query`] shared with the last caller that asked for the same query,
/// so an open help card does not rebuild its lines on every frame.
pub(crate) fn help_card_lines_shared(query: &str, of: HelpFor) -> std::sync::Arc<[String]> {
    type Last = Option<(String, HelpFor, std::sync::Arc<[String]>)>;
    thread_local! {
        static LAST: std::cell::RefCell<Last> = const { std::cell::RefCell::new(None) };
    }
    if let Some(lines) = LAST.with_borrow(|last| {
        last.as_ref()
            .filter(|(last_query, with, _)| last_query == query && *with == of)
            .map(|(_, _, lines)| std::sync::Arc::clone(lines))
    }) {
        return lines;
    }
    let lines: std::sync::Arc<[String]> = build_help_card_lines(query, of).into();
    let last = (query.to_string(), of, std::sync::Arc::clone(&lines));
    LAST.set(Some(last));
    lines
}

fn build_help_card_lines(query: &str, of: HelpFor) -> Vec<String> {
    let catalog = help_catalog();
    let query = query.trim().to_ascii_lowercase();
    let matches = |index: usize| {
        query
            .split_whitespace()
            .all(|term| catalog.searchable[index].contains(term))
    };
    let mut lines = Vec::new();
    for group in HelpGroup::ALL {
        let matching: Vec<_> = catalog
            .bindings
            .iter()
            .enumerate()
            .filter(|(_, binding)| of.environments || !binding.environments)
            .filter(|(_, binding)| of.homes || !binding.homes)
            .filter(|(index, binding)| binding.group == group && matches(*index))
            .map(|(_, binding)| binding)
            .collect();
        if matching.is_empty() {
            continue;
        }
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push(format!(" {}", group.title()));
        lines.extend(
            matching
                .into_iter()
                .map(|binding| format!(" {:<17}  {}", binding.chord, binding.action)),
        );
    }
    if lines.is_empty() {
        lines.push(" no shortcuts match".to_string());
    }
    lines
}

/// Unfiltered help content, retained as the public keymap coverage surface for tests.
pub fn help_card_lines() -> Vec<String> {
    help_card_lines_for_query("")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `tests/v1_keymap_guard.rs` holds the card of a one-machine board to the same width.
    #[test]
    fn the_linked_boards_help_card_fits_the_modal_body_too() {
        let all = HelpFor {
            environments: true,
            homes: true,
        };
        let lines = help_card_lines_shared("", all);
        for (chord, action) in [
            ("shift+H", "switch Home"),
            ("e", "choose where it runs"),
            ("!e name", "choose where it runs (quick-add)"),
        ] {
            let row = format!(" {chord:<17}  {action}");
            assert!(lines.contains(&row), "no {row:?} in {lines:#?}");
        }
        for line in lines.iter() {
            let width = crate::ui::display_width(line);
            assert!(width <= 58, "{width} cells: {line:?}");
        }
    }
}
