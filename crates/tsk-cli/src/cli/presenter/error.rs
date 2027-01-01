//! Usage error, refusal, and hint formatters for CLI commands.

use super::help::{
    ADD_USAGE, ARTIFACTS_USAGE, BACKUP_USAGE, CAPTURE_USAGE, CHECKS_USAGE, CLEAN_USAGE,
    DISPATCH_USAGE, EDIT_USAGE, FOCUS_USAGE, GUIDE_USAGE, LIST_USAGE, PROJECT_USAGE, REPLY_USAGE,
    RESTORE_USAGE, STATUS_USAGE, STEPS_USAGE, TRASH_USAGE, WATCH_USAGE,
};
use super::list_human::wrap_list_document;
use crate::cli::add::AddError;
use crate::cli::archive::{ArchiveCliError, ProjectTitleError};
use crate::cli::args::{flag_hint, unknown_flag};
use crate::cli::artifacts::ArtifactsError;
use crate::cli::checks::ChecksError;
use crate::cli::edit::EditError;
use crate::cli::list::ListError;
use crate::cli::parser::TaskAddress;
use crate::cli::status::StatusError;
use crate::cli::steps::StepsError;
use crate::cli::trash::TrashCliError;
use crate::cli::CliOutput;
use crate::dispatch::{CleanupError, DispatchError, FocusError};
use crate::domain::ArtifactError;
use crate::text::terminal_text;

pub(super) fn human_reason(reason: &str) -> String {
    terminal_text(reason)
}

/// `usage: <first>` then each further form indented under it.
fn usage_block(usage: &[impl AsRef<str>]) -> String {
    usage
        .iter()
        .enumerate()
        .map(|(index, line)| {
            let prefix = if index == 0 { "usage: " } else { "       " };
            format!("{prefix}{}\n", line.as_ref())
        })
        .collect()
}

/// A usage error: the reason, a `hint:` line for a mistyped flag, then every usage form of
/// the command (exit 2).
pub(super) fn usage_error(verb: &str, reason: &str, usage: &[&str]) -> CliOutput {
    let hint = unknown_flag(reason)
        .and_then(|flag| flag_hint(verb, flag, usage))
        .map(|hint| format!("hint: {}\n", terminal_text(&hint)))
        .unwrap_or_default();
    CliOutput {
        stdout: String::new(),
        stderr: format!(
            "tsk {verb}: {}\n{hint}{}",
            human_reason(reason),
            usage_block(usage)
        ),
        code: 2,
    }
}

pub fn help_usage(reason: &str) -> CliOutput {
    CliOutput {
        stdout: String::new(),
        stderr: format!(
            "tsk help: {}\nusage: tsk help [<command>]\n",
            human_reason(reason)
        ),
        code: 2,
    }
}

pub fn usage(reason: &str) -> CliOutput {
    usage_error("add", reason, ADD_USAGE)
}

pub fn steps_usage(reason: &str) -> CliOutput {
    let mut output = usage_error("steps", reason, STEPS_USAGE);
    output
        .stderr
        .push_str("place: --before <step-short-id> | --after <step-short-id> | --first | --last\n");
    output
}

/// Human tail for a task-verb refusal, painted after its stable code as
/// `code: message` so scripts branch on the code and people read the message.
fn task_refusal_message(code: &str, task: TaskAddress) -> String {
    let display = task.display();
    let message = match code {
        "unknown-task" => format!("{display} is not on the board"),
        "soft-deleted-task" => format!("{display} is deleted"),
        "empty-title" => "the title is empty".to_string(),
        "invalid-title" => "the title contains control characters".to_string(),
        "empty-step-text" => "the step text is empty".to_string(),
        "invalid-step-text" => "the step text contains control characters".to_string(),
        "unknown-step" => format!("no step on {display} matches that id"),
        "ambiguous-step" => format!("more than one step on {display} matches that id"),
        "text-too-long" => format!(
            "block and reply text is at most {} bytes",
            crate::domain::BLOCK_TEXT_MAX
        ),
        "invalid-blocker" => "--on must name another task on the board".to_string(),
        "not-blocked" => format!("{display} is not blocked or in review; nothing to reply to"),
        "empty-reply" => "the reply is empty".to_string(),
        "same-step" => "a step cannot be placed relative to itself".to_string(),
        "not-in-review" => format!("{display} has no open review round"),
        "unknown-check" => format!("{display}'s review round has no check at that position"),
        "unknown-artifact" => format!("{display} has no artifact at that position"),
        "invalid-artifact" => ArtifactError::Invalid.to_string(),
        "artifact-too-long" => ArtifactError::TooLong.to_string(),
        "empty-artifact-label" => ArtifactError::EmptyLabel.to_string(),
        "artifact-label-too-long" => ArtifactError::LabelTooLong.to_string(),
        _ => return code.to_string(),
    };
    format!("{code}: {message}")
}

pub fn steps_rejected(error: StepsError, task: TaskAddress) -> CliOutput {
    let (detail, code) = match error {
        StepsError::Store(detail) => (detail, 3),
        other => (task_refusal_message(other.code(), task), 1),
    };
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk steps: {detail}\n"),
        code,
    }
}

pub fn checks_usage(reason: &str) -> CliOutput {
    usage_error("checks", reason, CHECKS_USAGE)
}

pub fn checks_rejected(error: ChecksError, task: TaskAddress) -> CliOutput {
    let (detail, code) = match error {
        ChecksError::Store(detail) => (detail, 3),
        other => (task_refusal_message(other.code(), task), 1),
    };
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk checks: {detail}\n"),
        code,
    }
}

pub fn artifacts_usage(reason: &str) -> CliOutput {
    usage_error("artifacts", reason, ARTIFACTS_USAGE)
}

pub fn artifacts_rejected(error: ArtifactsError, task: TaskAddress) -> CliOutput {
    let (detail, code) = match error {
        ArtifactsError::Store(detail) => (detail, 3),
        other => (task_refusal_message(other.code(), task), 1),
    };
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk artifacts: {detail}\n"),
        code,
    }
}

/// A `--merge` that merged nothing: exit 3 when the store failed, 1 otherwise.
pub fn merge_rejected(verb: &str, refused: &crate::cli::clean::MergeRefused) -> CliOutput {
    verb_rejected(verb, refused.code(), refused.is_store(), &refused.message())
}

pub fn clean_usage(reason: &str) -> CliOutput {
    usage_error("clean", reason, CLEAN_USAGE)
}

pub fn clean_rejected(error: CleanupError, task: TaskAddress) -> CliOutput {
    let store = matches!(error, CleanupError::Store(_));
    let detail = match &error {
        CleanupError::UnknownTask => format!("{} is not on the board", task.display()),
        other => other.to_string(),
    };
    verb_rejected("clean", error.code(), store, &detail)
}

/// A dispatch or cleanup refusal: exit 3 when the store failed, 1 otherwise.
fn verb_rejected(verb: &str, refusal: &str, store: bool, detail: &str) -> CliOutput {
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk {verb}: {refusal}: {}\n", human_reason(detail)),
        code: if store { 3 } else { 1 },
    }
}

pub fn focus_usage(reason: &str) -> CliOutput {
    usage_error("focus", reason, FOCUS_USAGE)
}

pub fn focus_rejected(error: FocusError, task: TaskAddress) -> CliOutput {
    let store = matches!(error, FocusError::Store(_));
    let detail = error.message(&task.display());
    verb_rejected("focus", error.code(), store, &detail)
}

pub fn dispatch_usage(reason: &str) -> CliOutput {
    usage_error("dispatch", reason, DISPATCH_USAGE)
}

pub fn dispatch_rejected(error: DispatchError, task: TaskAddress) -> CliOutput {
    let store = matches!(error, DispatchError::Store(_));
    let detail = match &error {
        DispatchError::UnknownTask => format!("{} is not on the board", task.display()),
        other => other.to_string(),
    };
    verb_rejected("dispatch", error.code(), store, &detail)
}

pub fn reply_usage(reason: &str) -> CliOutput {
    usage_error("reply", reason, REPLY_USAGE)
}

pub fn reply_rejected(error: crate::cli::reply::ReplyError, task: TaskAddress) -> CliOutput {
    let (detail, code) = match error {
        crate::cli::reply::ReplyError::Store(detail) => (detail, 3),
        other => (task_refusal_message(other.code(), task), 1),
    };
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk reply: {detail}\n"),
        code,
    }
}

pub fn status_usage(reason: &str) -> CliOutput {
    usage_error("status", reason, STATUS_USAGE)
}

pub fn status_rejected(error: StatusError, task: TaskAddress) -> CliOutput {
    let (detail, code) = match error {
        StatusError::Store(detail) => (detail, 3),
        StatusError::AfterNotDone(waiting) => (
            format!("after-not-done: {waiting}; --force starts it anyway"),
            1,
        ),
        StatusError::WouldDispatch(assignee) => (
            format!(
                "would-dispatch: starting {} launches @{}'s agent; start it on its own, or add --no-dispatch",
                task.display(),
                terminal_text(&assignee)
            ),
            1,
        ),
        StatusError::AgentGone(assignee) => (
            format!(
                "agent-gone: @{} is no longer running for {}; --again relaunches it, --no-dispatch only sets the status",
                terminal_text(&assignee),
                task.display()
            ),
            1,
        ),
        StatusError::Dispatch(error) => {
            let detail = match &error {
                DispatchError::UnknownTask => format!("{} is not on the board", task.display()),
                other => human_reason(&other.to_string()),
            };
            (
                format!(
                    "{}: {detail}; --no-dispatch only sets the status",
                    error.code()
                ),
                1,
            )
        }
        other => (task_refusal_message(other.code(), task), 1),
    };
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk status: {detail}\n"),
        code,
    }
}

pub fn edit_usage(reason: &str) -> CliOutput {
    usage_error("edit", reason, EDIT_USAGE)
}

pub fn edit_rejected(error: EditError, task: TaskAddress) -> CliOutput {
    let (detail, code) = match error {
        EditError::UnknownBase(detail) => (format!("unknown-base: {}", terminal_text(&detail)), 1),
        EditError::UnknownEnvironment(detail) => (
            format!("unknown-environment: {}", terminal_text(&detail)),
            1,
        ),
        EditError::ActiveDispatch => (
            format!(
                "active-dispatch: {}: {}",
                task.display(),
                crate::domain::ACTIVE_DISPATCH
            ),
            1,
        ),
        EditError::InvalidDue(detail) => (format!("invalid-due: {}", terminal_text(&detail)), 1),
        EditError::InvalidAfter(detail) => (format!("invalid-after: {detail}"), 1),
        EditError::AfterLoop(detail) => (format!("after-loop: {detail}"), 1),
        EditError::NotBlocked => (
            format!(
                "not-blocked: {} has no open block or review; nothing to change",
                task.display()
            ),
            1,
        ),
        EditError::AgentConfig(detail) => (detail, 2),
        EditError::Store(detail) => (detail, 3),
        other => (task_refusal_message(other.code(), task), 1),
    };
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk edit: {detail}\n"),
        code,
    }
}

pub fn backup_usage(reason: &str) -> CliOutput {
    usage_error("backup", reason, BACKUP_USAGE)
}

/// `tsk --home` that opens no board.
pub fn board_usage(reason: &str) -> CliOutput {
    CliOutput {
        stdout: String::new(),
        stderr: format!(
            "tsk: {}\nusage: tsk [--home <name> | --home all]\n",
            human_reason(reason)
        ),
        code: 2,
    }
}

pub fn capture_usage(reason: &str) -> CliOutput {
    usage_error("capture", reason, CAPTURE_USAGE)
}

pub fn restore_usage(reason: &str) -> CliOutput {
    usage_error("restore", reason, RESTORE_USAGE)
}

pub fn trash_usage(reason: &str) -> CliOutput {
    usage_error("trash", reason, TRASH_USAGE)
}

pub fn watch_usage(reason: &str) -> CliOutput {
    usage_error("watch", reason, WATCH_USAGE)
}

pub fn watch_rejected(error: ListError) -> CliOutput {
    match error {
        ListError::Store(detail) => CliOutput {
            stdout: String::new(),
            stderr: format!("tsk watch: {}\n", human_reason(&detail)),
            code: 3,
        },
        ListError::UnknownTask(task) => CliOutput {
            stdout: String::new(),
            stderr: format!(
                "tsk watch: {}\n",
                task_refusal_message("unknown-task", task)
            ),
            code: 1,
        },
        ListError::UnknownProject(detail) => CliOutput {
            stdout: String::new(),
            stderr: format!("tsk watch: unknown-project: {}\n", terminal_text(&detail)),
            code: 1,
        },
        ListError::UnknownEnvironment(detail) => CliOutput {
            stdout: String::new(),
            stderr: format!(
                "tsk watch: unknown-environment: {}\n",
                terminal_text(&detail)
            ),
            code: 1,
        },
    }
}

pub fn trash_rejected(error: TrashCliError) -> CliOutput {
    let (detail, code) = match error {
        TrashCliError::Store(detail) => (detail, 3),
        TrashCliError::NotInTrash(detail) => (detail, 1),
    };
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk trash: {detail}\n"),
        code,
    }
}

pub fn archive_usage(verb: &str, reason: &str) -> CliOutput {
    let usage = format!("tsk {verb} <task>... [--json] [--compact] [--state-dir <dir>]");
    usage_error(verb, reason, &[usage.as_str()])
}

pub fn project_usage(reason: &str) -> CliOutput {
    usage_error("project", reason, PROJECT_USAGE)
}

pub fn project_title_rejected(error: ProjectTitleError) -> CliOutput {
    let code = error.code();
    let (detail, exit) = match error {
        ProjectTitleError::Store(detail) => (detail, 3),
        ProjectTitleError::UnknownProject(detail)
        | ProjectTitleError::TitleTaken(detail)
        | ProjectTitleError::InvalidTitle(detail) => (format!("{code}: {detail}"), 1),
    };
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk project: {}\n", terminal_text(&detail)),
        code: exit,
    }
}

pub fn archive_rejected(error: ArchiveCliError, verb: &str) -> CliOutput {
    // Task-verb refusals name the invoked verb (`tsk archive:` / `tsk unarchive:`);
    // project refusals keep their own prefix.
    let error_code = error.code();
    let (verb, detail, code) = match error {
        ArchiveCliError::Store(detail) => (verb.to_string(), detail, 3),
        ArchiveCliError::UnknownTask(detail) | ArchiveCliError::SoftDeleted(detail) => {
            (verb.to_string(), format!("{error_code}: {detail}"), 1)
        }
        ArchiveCliError::UnknownProject(detail) => {
            ("project".to_string(), terminal_text(&detail), 1)
        }
    };
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk {verb}: {detail}\n"),
        code,
    }
}

pub fn list_usage(reason: &str, terminal_width: Option<usize>) -> CliOutput {
    let usage = usage_error("list", reason, LIST_USAGE);
    CliOutput {
        stderr: wrap_list_document(&usage.stderr, terminal_width),
        ..usage
    }
}

pub fn list_rejected(error: ListError, terminal_width: Option<usize>) -> CliOutput {
    match error {
        ListError::Store(detail) => CliOutput {
            stdout: String::new(),
            stderr: wrap_list_document(
                &format!("tsk list: {}\n", human_reason(&detail)),
                terminal_width,
            ),
            code: 3,
        },
        ListError::UnknownTask(task) => CliOutput {
            stdout: String::new(),
            stderr: wrap_list_document(
                &format!("tsk list: {}\n", task_refusal_message("unknown-task", task)),
                terminal_width,
            ),
            code: 1,
        },
        ListError::UnknownProject(detail) => CliOutput {
            stdout: String::new(),
            stderr: wrap_list_document(
                &format!("tsk list: unknown-project: {}\n", terminal_text(&detail)),
                terminal_width,
            ),
            code: 1,
        },
        ListError::UnknownEnvironment(detail) => CliOutput {
            stdout: String::new(),
            stderr: wrap_list_document(
                &format!(
                    "tsk list: unknown-environment: {}\n",
                    terminal_text(&detail)
                ),
                terminal_width,
            ),
            code: 1,
        },
    }
}

pub fn rejected(error: AddError) -> CliOutput {
    let (detail, code) = match &error {
        AddError::UnknownProject(detail) => {
            (format!("unknown-project: {}", terminal_text(detail)), 1)
        }
        AddError::ProjectArchived(name) => {
            let name = terminal_text(name);
            (
                format!(
                    "project-archived: project {name} is archived. Use --desk, -p <other project>, or tsk project unarchive {name}"
                ),
                1,
            )
        }
        AddError::UnknownBase(detail) => (format!("unknown-base: {}", terminal_text(detail)), 1),
        AddError::UnknownEnvironment(detail) => {
            (format!("unknown-environment: {}", terminal_text(detail)), 1)
        }
        AddError::InvalidDue(detail) => (format!("invalid-due: {}", terminal_text(detail)), 1),
        AddError::InvalidAfter(detail) => (format!("invalid-after: {}", terminal_text(detail)), 1),
        AddError::InvalidStepText => (
            "invalid-step-text: a --step contains control characters".into(),
            1,
        ),
        AddError::EmptyStepText => ("empty-step-text: a --step is empty".into(), 1),
        AddError::AgentConfig(detail) => (detail.clone(), 2),
        AddError::Store(detail) => (detail.clone(), 3),
        other => (other.code().into(), 1),
    };
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk add: {detail}\n"),
        code,
    }
}

pub fn guide_usage(reason: &str) -> CliOutput {
    usage_error("guide", reason, GUIDE_USAGE)
}

pub(super) fn batch_blocked_error(blocked: &[String]) -> String {
    if blocked.is_empty() {
        String::new()
    } else {
        format!(
            "tsk setup: blocked agent skill roots: {}\n",
            blocked.join(", ")
        )
    }
}

pub fn setup_error(reason: &str, code: u8) -> CliOutput {
    // Agent-skill reasons can carry user text (a `--skill-dir` path, for one), so every
    // control character is escaped, newlines included. The fixed usage text is the one
    // reason that legitimately spans two lines.
    let rendered = if reason == crate::setup_agent::USAGE {
        reason.to_string()
    } else {
        terminal_text(reason)
    };
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk setup: {rendered}\n"),
        code,
    }
}
/// `tsk setup herdr` failures. Those reasons are built from fixed text, paths tsk chose,
/// and Herdr's own output, which `setup::herdr` already escapes per line so its
/// diagnostics keep their line breaks; nothing in them is typed by the user.
pub fn setup_herdr_error(reason: &str, code: u8) -> CliOutput {
    let rendered = reason
        .split('\n')
        .map(terminal_text)
        .collect::<Vec<_>>()
        .join("\n");
    CliOutput {
        stdout: String::new(),
        stderr: format!("tsk setup: {rendered}\n"),
        code,
    }
}
