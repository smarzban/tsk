//! Verb bars, nav chrome, status line text, and wide status hints.

use std::path::Path;

use crate::domain::{HumanStatus, TaskScope};
use crate::ui::capture::CaptureField;
use crate::ui::render::{
    self, BoardSurface, HomePaint, NavChipKind, NavChipPaint, NavPaint, VerbEntry,
};
use crate::ui::tier;

use super::super::chrome::{notice_framed, row_width, DELETE_NOTICE_UNDO};
use super::super::commands::CommandSurface;
use super::super::model::{
    project_option_label, BoardForm, BoardInputMode, BoardLocation, BoardModel, ProjectsView,
};

/// Verb bar for the base board list.
///
/// The bar is a prompt, not a keymap: the few things you are most likely to do next from
/// where the cursor is, then the way out, then `: commands · ? help`. Everything else lives
/// in `:` and `?`. Every surface reads the same shape (primary · status · create · out ·
/// commands · help). A narrow footer drops the status and create seats from the right,
/// whole; the primary action, the way out, `: commands`, and `? help` stay.
pub fn board_verb_items(model: &BoardModel) -> Vec<VerbEntry<'static>> {
    const HELP: VerbEntry<'static> = VerbEntry {
        key: "?",
        label: "help",
        shed: 0,
    };
    const COMMANDS: VerbEntry<'static> = render::COMMANDS_VERB;
    const ADD: VerbEntry<'static> = VerbEntry {
        key: "+",
        label: "add",
        shed: 1,
    };
    const OPEN: VerbEntry<'static> = VerbEntry {
        key: "enter",
        label: "open",
        shed: 0,
    };
    const UNDO: VerbEntry<'static> = VerbEntry {
        key: "u",
        label: "undo",
        shed: 0,
    };
    // After a delete the board's navigation legends lead with its undo. The seat follows the
    // delete's undo entry, not the status-row notice: the notice clears on the next move or
    // after a few seconds, while `ctrl+u` keeps meaning "undo that delete" until the entry is
    // undone, superseded, or stale. It is Normal-mode only, and an open palette covers it
    // just as it covers the notice.
    let undo_seat = model.undo_hint_live()
        && model.input_mode() == BoardInputMode::Normal
        && model.command_surface() == CommandSurface::None;

    if model.input_mode() == BoardInputMode::Search {
        return vec![
            VerbEntry {
                key: "enter",
                label: "pin",
                shed: 0,
            },
            VerbEntry {
                key: "esc",
                label: "clear",
                shed: 0,
            },
        ];
    }

    // The inline project title editor: Enter saves (an empty draft clears), Esc cancels.
    if model.input_mode() == BoardInputMode::EditProjectTitle {
        return vec![
            VerbEntry {
                key: "enter",
                label: "save title",
                shed: 0,
            },
            VerbEntry {
                key: "esc",
                label: "cancel",
                shed: 0,
            },
        ];
    }

    // The inline step editor: Enter saves this step (and opens the next row on an add),
    // Shift+Enter saves the whole task session.
    if model.input_mode() == BoardInputMode::EditStep {
        return vec![
            VerbEntry {
                key: "enter",
                label: "save step",
                shed: 0,
            },
            VerbEntry {
                key: "shift+enter",
                label: "save all",
                shed: 1,
            },
            VerbEntry {
                key: "esc",
                label: "cancel",
                shed: 0,
            },
        ];
    }

    if model.input_mode() == BoardInputMode::EditReply && model.reply_is_feedback() {
        return vec![
            VerbEntry {
                key: "shift+enter",
                label: "save",
                shed: 0,
            },
            VerbEntry {
                key: "ctrl+s",
                label: "send back",
                shed: 1,
            },
            VerbEntry {
                key: "ctrl+d",
                label: "approve",
                shed: 1,
            },
            VerbEntry {
                key: "esc",
                label: "cancel",
                shed: 0,
            },
        ];
    }

    if model.input_mode() == BoardInputMode::EditReply {
        return vec![
            VerbEntry {
                key: "shift+enter",
                label: "save",
                shed: 0,
            },
            VerbEntry {
                key: "ctrl+s",
                label: "save and unblock",
                shed: 1,
            },
            VerbEntry {
                key: "esc",
                label: "cancel",
                shed: 0,
            },
        ];
    }

    // The read-only archived focus offers only what works there. Its primary action is the
    // unarchive, so a narrow bar lets `enter open` go to keep `? help`.
    if model.focus_is_archived() {
        return vec![
            VerbEntry {
                key: "u",
                label: "unarchive",
                shed: 0,
            },
            VerbEntry { shed: 1, ..OPEN },
            VerbEntry {
                key: "esc",
                label: "close",
                shed: 0,
            },
            COMMANDS,
            HELP,
        ];
    }

    // The task page's view mode: its own legend, true for the bound task.
    let page_task = if model.input_mode() == BoardInputMode::TaskPage {
        model
            .form
            .as_ref()
            .filter(|form| form.is_task())
            .and_then(|form| form.task_id())
            .and_then(|id| model.snapshot.task(id))
    } else {
        None
    };
    if let Some(task) = page_task {
        return task_page_verb_items(model, task);
    }

    if model.nav_tab() == crate::ui::queue::NavTab::Projects
        && matches!(model.projects_view(), ProjectsView::Overview)
    {
        let mut items = Vec::with_capacity(6);
        if undo_seat {
            items.push(UNDO);
        }
        items.extend([
            OPEN,
            VerbEntry {
                key: "/",
                label: "search",
                shed: 1,
            },
            // Painted `ctrl+e title`; a click runs it like the key (the row's title editor).
            VerbEntry {
                key: "e",
                label: "title",
                shed: 2,
            },
            COMMANDS,
            HELP,
        ]);
        return items;
    }

    // Header rows hold the selection: their own verbs only. Every fold header folds with
    // ← and unfolds with →; a group sub-header that names a board also opens it.
    if let Some(folded) = model.selected_header_folded() {
        let opens = model
            .selection_id
            .and_then(|id| model.group_header_target(id))
            .is_some_and(|target| model.group_target_opens(&target));
        let mut items = Vec::with_capacity(6);
        if undo_seat {
            items.push(UNDO);
        }
        if opens {
            items.push(OPEN);
        }
        items.push(if folded {
            VerbEntry {
                key: "→",
                label: "unfold",
                shed: 1,
            }
        } else {
            VerbEntry {
                key: "←",
                label: "fold",
                shed: 1,
            }
        });
        items.extend([ADD, COMMANDS, HELP]);
        return items;
    }

    // On a task row the undo seat keeps only the selected row's first truthful status verb,
    // so the compact budget sheds only `+ add` and no tier clips an action. The
    // remaining status verbs stay on their keys and in `:`. On an archived row `ctrl+u`
    // restores that row instead, so the seat stands down there rather than name the wrong
    // action.
    let selected_task = model.selected_id().and_then(|id| model.snapshot.task(id));
    if undo_seat && !selected_task.is_some_and(|task| task.archived) {
        let mut armed = vec![UNDO];
        if let Some(task) = selected_task {
            armed.push(OPEN);
            if let Some(verb) = status_verbs(task.status).into_iter().next() {
                armed.push(verb);
            }
        }
        armed.push(ADD);
        armed.push(COMMANDS);
        armed.push(HELP);
        return armed;
    }
    let mut entries = Vec::with_capacity(7);
    if let Some(task) = selected_task {
        entries.push(OPEN);
        entries.extend(status_verbs(task.status));
        // Add is useful from the backlog and inbox, but the status-heavy in-motion and
        // done legends use that seat for their truthful lifecycle actions.
        if !matches!(task.status, HumanStatus::Started | HumanStatus::Done) {
            entries.push(ADD);
        }
    }
    entries.extend([COMMANDS, HELP]);
    entries
}

/// The status verbs a task's current status makes meaningful. `n` picks a task for ON DECK,
/// while `o` sends it to the inbox.
fn status_verbs(status: HumanStatus) -> Vec<VerbEntry<'static>> {
    const START: VerbEntry<'static> = VerbEntry {
        key: "s",
        label: "start",
        shed: 1,
    };
    const NEXT: VerbEntry<'static> = VerbEntry {
        key: "n",
        label: "next",
        shed: 1,
    };
    const INBOX: VerbEntry<'static> = VerbEntry {
        key: "o",
        label: "inbox",
        shed: 1,
    };
    const DONE: VerbEntry<'static> = VerbEntry {
        key: "d",
        label: "done",
        shed: 1,
    };
    match status {
        HumanStatus::Open => vec![START, NEXT, DONE],
        HumanStatus::Ready => vec![START, INBOX, DONE],
        HumanStatus::Started => vec![
            DONE,
            NEXT,
            INBOX,
            VerbEntry {
                key: "b",
                label: "block",
                shed: 1,
            },
        ],
        HumanStatus::Blocked => vec![
            DONE,
            VerbEntry {
                key: "b",
                label: "unblock",
                shed: 1,
            },
            INBOX,
        ],
        HumanStatus::Review => vec![
            DONE,
            VerbEntry {
                key: "b",
                label: "block",
                shed: 1,
            },
            INBOX,
        ],
        HumanStatus::Done => vec![
            NEXT,
            INBOX,
            VerbEntry {
                key: "u",
                label: "undo",
                shed: 1,
            },
        ],
    }
}

pub(super) fn task_page_verb_items(
    model: &BoardModel,
    task: &crate::domain::Task,
) -> Vec<VerbEntry<'static>> {
    // A parked edit session (dirty draft, no editor open) is about saving or discarding.
    if model.task_editing() {
        return vec![
            VerbEntry {
                key: "shift+enter",
                label: "save",
                shed: 0,
            },
            VerbEntry {
                key: "a",
                label: "add step",
                shed: 1,
            },
            VerbEntry {
                key: "esc",
                label: "cancel",
                shed: 0,
            },
            render::COMMANDS_VERB,
        ];
    }
    let mut entries = Vec::with_capacity(8);
    entries.push(VerbEntry {
        key: "e",
        label: "edit",
        shed: 0,
    });
    if model.selected_artifact().is_some() {
        entries.push(render::OPEN_ARTIFACT_VERB);
    }
    entries.extend(status_verbs(task.status));
    entries.push(VerbEntry {
        key: "esc",
        label: "close",
        shed: 0,
    });
    entries.push(render::COMMANDS_VERB);
    entries
}

/// Idle status-row context for the active lens. Stored paths and thread names reach the
/// renderer only through its `present_line` path before they are painted.
pub(super) fn status_idle(model: &BoardModel, surface: BoardSurface, has_message: bool) -> String {
    if !has_message {
        if let Some(notice) = model.update_notice() {
            return format!(" {notice}");
        }
    }
    footer_context(model, surface)
}

/// The idle context `status_idle` swaps in or out when a status message comes and goes
/// while an update notice is pending, so the footer can reserve rows for both.
pub(super) fn status_reserve(
    model: &BoardModel,
    surface: BoardSurface,
    has_message: bool,
) -> Option<String> {
    let notice = model.update_notice()?;
    Some(if has_message {
        format!(" {notice}")
    } else {
        footer_context(model, surface)
    })
}

pub(super) fn footer_context(model: &BoardModel, surface: BoardSurface) -> String {
    // The project title editor names the full path of the project it renames.
    if let Some(edit) = model.project_title_edit() {
        return format!(" {}", model.env_paint().project_path(&edit.path));
    }
    let mut context = match surface {
        BoardSurface::Desk if model.is_all_painted() => {
            return format!(" all desks{}", model.homes_standing());
        }
        BoardSurface::Desk => match model.home_name().filter(|_| model.is_on_all()) {
            Some(home) => format!(" {home} · desk"),
            None => " desk".to_string(),
        },
        BoardSurface::Projects | BoardSurface::ThreadView => " projects".to_string(),
        BoardSurface::Project => {
            let path = model.archived_focus().or_else(|| model.active_project());
            let name = path
                .map(|path| model.project_name(path))
                .unwrap_or_else(|| "desk".to_string());
            let mut context = format!(" {name}");
            if model.focus_is_archived() {
                context.push_str(" · archived");
            } else if !model.board_filter().is_all() || model.viewed_label().is_some() {
                context.push_str(&format!(" · {}", model.board_filter_label()));
            }
            context
        }
    };
    if let Some(links) = model.env_paint().links_status() {
        context.push_str(&format!(" · {links}"));
    }
    context
}

/// The persistent navigation row's paint for this model: fixed tabs, slot 2's label,
/// and the active destination's right-side control.
pub(super) fn nav_paint(model: &BoardModel) -> NavPaint {
    let names = model.project_names();
    let slot2_label = match &model.board_location {
        // AC-41: the read-only focus says so in its slot.
        BoardLocation::ArchivedProject(path) => {
            format!(
                "{} \u{b7} archived",
                project_option_label(path.as_path(), &names)
            )
        }
        BoardLocation::Project(path) => project_option_label(path.as_path(), &names),
        // Slot 2 carries the remembered project even while another destination is active.
        BoardLocation::Desk | BoardLocation::Projects => model
            .selected_project()
            .map(|path| project_option_label(path, &names))
            .unwrap_or_else(|| "select project".to_string()),
    };
    let viewed = model.viewed_label();
    let on_machine = |label: String| match &viewed {
        Some(machine) => format!("{label} {machine}"),
        None => label,
    };
    let chip = match (&model.board_location, model.projects_view()) {
        // A filter is by the projects, threads and people of one Home.
        _ if model.is_on_all() => None,
        (BoardLocation::Desk, _) => Some(NavChipPaint {
            label: model
                .desk_filter()
                .label_on(&model.project_names(), model.viewed_label()),
            kind: NavChipKind::ThreadFilter,
            optional: model.desk_filter().is_all() && model.viewed_label().is_none(),
        }),
        (BoardLocation::Project(_), _) => Some(NavChipPaint {
            label: model.board_filter_label(),
            kind: NavChipKind::ThreadFilter,
            optional: false,
        }),
        (BoardLocation::Projects, ProjectsView::Overview) => Some(NavChipPaint {
            label: on_machine("Overview".to_string()),
            kind: NavChipKind::ProjectsView,
            optional: false,
        }),
        (BoardLocation::Projects, ProjectsView::Thread(name)) => Some(NavChipPaint {
            label: on_machine(format!("#{name}")),
            kind: NavChipKind::ProjectsView,
            optional: false,
        }),
        (BoardLocation::Projects, ProjectsView::Assignee(name)) => Some(NavChipPaint {
            label: on_machine(render::assignee_handle(name)),
            kind: NavChipKind::ProjectsView,
            optional: false,
        }),
        _ => None,
    };
    NavPaint {
        // The preview is a column of the board that says it.
        home: model
            .home_chip()
            .filter(|_| !model.preview_seat)
            .map(|label| HomePaint {
                label,
                is_closed: model.is_home_closed()
                    && model.all_view().is_none_or(|all| all.homes().is_empty()),
            }),
        active: model.nav_tab(),
        slot2_label,
        slot2_project: model.selected_project().is_some() || model.focus_is_archived(),
        chip,
        layout: Some(if model.projects_overview() {
            render::LayoutPaint {
                group: None,
                sort: model.project_sort().word(),
                default_sort: crate::ui::queue::ProjectSort::default().word(),
            }
        } else {
            render::LayoutPaint {
                group: Some(model.layout().group.word()),
                sort: model.layout().sort.word(),
                default_sort: crate::ui::queue::SortBy::default().word(),
            }
        }),
    }
}

/// Status row content: delete recovery notice (title + u undo hint) when armed; otherwise
/// the last action message, otherwise counts. When both channels are set (stale undo
/// refusal after delete), compose notice first then message so the refusal is visible.
pub(super) fn status_row_content(
    model: &BoardModel,
) -> (Option<String>, Option<usize>, Option<usize>) {
    let editing_on_page = model.open_field_edit().is_some() && model.form.is_some();
    let bulk_count = model.visible_delete_notice_count();
    let notice = model.visible_delete_notice().map(|title| match bulk_count {
        Some(count) => format!(
            "deleted {count} {}{} · {DELETE_NOTICE_UNDO}",
            if count == 1 { "task" } else { "tasks" },
            // On the list of all Homes.
            model
                .delete_notice_label()
                .map(|home| format!(" in {home}"))
                .unwrap_or_default(),
        ),
        None => notice_framed(model.delete_notice_label(), title, true),
    });
    // The marks of the list of all Homes are those of one of them, which the cursor may have left.
    let marks = match (
        model.all_view().and_then(|all| all.marks()),
        model.marked_count(),
    ) {
        (Some((home, count)), _) => format!("{count} in {}", home.name),
        (None, 0) => String::new(),
        (None, count) => count.to_string(),
    };
    let status_owned = match (notice.as_deref(), model.message()) {
        (Some(notice), Some(msg)) => Some(format!("{notice}  ·  {msg}")),
        (Some(notice), None) => Some(notice.to_string()),
        (None, Some(msg)) => Some(msg.to_string()),
        (None, None) if editing_on_page => Some("editing…".to_string()),
        // Under a bulk cleanup card, Esc cancels the card and keeps the marks.
        (None, None)
            if model.mark_mode_active()
                && (model.cleanup_prompt().is_some() || model.dispatch_prompt().is_some()) =>
        {
            Some(format!("multi-select · {marks} selected"))
        }
        (None, None) if model.mark_mode_active() && !marks.is_empty() => {
            Some(format!("multi-select · {marks} selected · esc clear"))
        }
        (None, None) if model.mark_mode_active() => {
            Some("multi-select · space/click mark · esc exit".to_string())
        }
        _ => None,
    };
    // Compute the clickable control from the exact notice text, never by searching user text.
    let undo_control = notice.as_ref().map(|_| DELETE_NOTICE_UNDO);
    let status_undo_offset = notice
        .as_deref()
        .zip(undo_control)
        .map(|(notice, control)| row_width(notice).saturating_sub(row_width(control)));
    let status_undo_width = undo_control.map(row_width);
    (status_owned, status_undo_offset, status_undo_width)
}

/// Field named in the task header's `editing <field>` state slot while an editor is active.
pub(super) fn editing_field(model: &BoardModel) -> Option<&'static str> {
    match model.input_mode() {
        BoardInputMode::EditTitle => Some("title"),
        BoardInputMode::EditNotes => Some("notes"),
        BoardInputMode::SelectThread | BoardInputMode::EditThread => Some("thread"),
        BoardInputMode::SelectDue | BoardInputMode::EditDue => Some("due"),
        BoardInputMode::EditScope => Some("project"),
        BoardInputMode::EditAssignee => Some("assignee"),
        BoardInputMode::FormDropdown => match model.form_focus() {
            Some(CaptureField::Scope) => Some("project"),
            Some(CaptureField::Assignee) => Some("assignee"),
            _ => None,
        },
        BoardInputMode::EditStep => Some("step"),
        _ => None,
    }
}

/// Header state slot for the task column: `status · project`, `editing <field>`, or
/// `unsaved` while a dirty draft waits with no editor active.
pub(super) fn task_header_state(
    model: &BoardModel,
    form: &BoardForm,
    task: &crate::domain::Task,
) -> String {
    if let Some(field) = editing_field(model).filter(|_| form.task_id() == Some(task.id)) {
        return format!("editing {field}");
    }
    let is_retained = model
        .form
        .as_ref()
        .is_some_and(|retained| retained.task_id() == Some(task.id));
    if is_retained && model.task_session_dirty() {
        return "unsaved".to_string();
    }
    let status = if task.archived {
        "archived"
    } else {
        match task.status {
            HumanStatus::Open => "open",
            HumanStatus::Ready => "ready",
            HumanStatus::Started => "started",
            HumanStatus::Blocked => "blocked",
            HumanStatus::Review => "review",
            HumanStatus::Done => "done",
        }
    };
    let project = match &task.scope {
        TaskScope::Project { path } => model.project_name(Path::new(path)),
        TaskScope::Global => "desk".to_string(),
    };
    format!("{status} · {project}")
}

/// The dim stage crumb and key hints for the wide status row.
pub(super) fn wide_status_hint(model: &BoardModel) -> (Option<&'static str>, &'static str) {
    if model.projects_overview() {
        return match model.wide_stage() {
            tier::WideStage::FullBoard => (None, "→ project pane"),
            tier::WideStage::Split => (Some("index ▸ project"), "→ project · ← close"),
            tier::WideStage::Rail if model.has_unsaved_work() => (Some("index ◂ project"), ""),
            tier::WideStage::Rail => (Some("index ◂ project"), "← index"),
            tier::WideStage::FullTask => (None, ""),
        };
    }
    // Save/cancel keys apply only while a field editor is actually open or the parked draft
    // is dirty; a clean parked session shows the stage's normal keys again.
    let field_editor =
        model.open_field_edit().is_some() || model.input_mode() == BoardInputMode::FormDropdown;
    let editing = field_editor || model.task_session_dirty();
    // Stage navigation only: the verb row already carries the surface's keys, so the hint
    // never repeats them.
    match model.wide_stage() {
        tier::WideStage::FullBoard => (None, "→ task pane"),
        tier::WideStage::Split => (Some("board ▸ task"), "→ task · ← close"),
        tier::WideStage::Rail if editing => (Some("board ◂ task"), ""),
        tier::WideStage::Rail => (Some("board ◂ task"), "← board · → full page"),
        tier::WideStage::FullTask if editing => (None, ""),
        tier::WideStage::FullTask => (None, "← rail"),
    }
}
