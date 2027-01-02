//! Human-readable output formatters for mutating CLI commands and `tsk watch`.

use super::json::{added_json, merge_json, named, receipt, status_value, StatusExtras};
use super::list_json::{compact_row, keep_fields};
use crate::cli::add::FlagAddResult;
use crate::cli::archive::{ArchiveResult, ProjectResult, ProjectTitleResult};
use crate::cli::artifacts::{AddOutcome, ArtifactsDone, ArtifactsResult};
use crate::cli::checks::ChecksResult;
use crate::cli::edit::EditResult;
use crate::cli::list::{ListFormat, ListOutput};
use crate::cli::status::StatusResult;
use crate::cli::steps::StepsResult;
use crate::cli::trash::TrashRestoreResult;
use crate::cli::CliOutput;
use crate::dispatch::{
    BranchCleanup, CheckoutSource, CleanupResult, DispatchResult, PromptPreview, WorkspaceCleanup,
    WorktreeCleanup, WorktreeSource,
};
use crate::domain::{CheckoutMode, HumanStatus, TaskName};
use crate::text::terminal_text;

pub fn added(result: FlagAddResult, json: bool) -> CliOutput {
    let stdout = match result {
        FlagAddResult::Created {
            id,
            number,
            title,
            project,
            project_title,
            assignee,
            shape,
        } if json => added_json(
            named(
                number,
                serde_json::json!({
                    "outcome": "created",
                    "id": id,
                    "title": title,
                    "project": project,
                    "assignee": assignee.as_ref().map(|assignee| &assignee.name),
                    "assignee_kind": assignee.as_ref().map(|assignee| assignee.kind.name()),
                }),
            ),
            project_title,
            &shape,
        ),
        FlagAddResult::Existing {
            id,
            number,
            title,
            project,
            project_title,
            assignee,
            shape,
        } if json => added_json(
            named(
                number,
                serde_json::json!({
                    "outcome": "existing",
                    "id": id,
                    "title": title,
                    "project": project,
                    "assignee": assignee.as_ref().map(|assignee| &assignee.name),
                    "assignee_kind": assignee.as_ref().map(|assignee| assignee.kind.name()),
                }),
            ),
            project_title,
            &shape,
        ),
        FlagAddResult::Created {
            number,
            title,
            assignee,
            ..
        } => {
            // Nothing else tells what to call it until Home numbers it.
            let handle = match number {
                TaskName::Number(_) => String::new(),
                TaskName::Local(handle) => format!("{handle} "),
            };
            format!(
                "added {handle}{}\n{}",
                terminal_text(&title),
                person_line(number, assignee.as_ref())
            )
        }
        FlagAddResult::Existing { .. } => "task already exists\n".into(),
    };
    CliOutput {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}

pub fn plan(result: crate::cli::add::PlanResult) -> CliOutput {
    let code = if result.has_failures() { 1 } else { 0 };
    CliOutput {
        stdout: format!(
            "{}\n",
            serde_json::to_string(&result).expect("plan result is serializable")
        ),
        stderr: String::new(),
        code,
    }
}

pub fn steps(result: crate::cli::steps::StepsDone) -> CliOutput {
    let stdout = match result.action {
        StepsResult::Added { short_id, text } => {
            format!("added {short_id} {}\n", terminal_text(&text))
        }
        StepsResult::Toggled {
            short_id,
            text,
            done,
        } => format!(
            "toggled {short_id} [{}] {}\n",
            if done { "x" } else { " " },
            terminal_text(&text)
        ),
        StepsResult::Renamed { short_id, text } => {
            format!("renamed {short_id} {}\n", terminal_text(&text))
        }
        StepsResult::Moved {
            short_id,
            text,
            position,
            count,
        } => format!(
            "moved {short_id} to {position}/{count} {}\n",
            terminal_text(&text)
        ),
        StepsResult::Removed { short_id, text } => {
            format!("removed {short_id} {}\n", terminal_text(&text))
        }
        StepsResult::Checked { steps, done } => steps
            .iter()
            .map(|(short_id, text)| {
                format!(
                    "{} {short_id} [{}] {}\n",
                    if done { "checked" } else { "unchecked" },
                    if done { "x" } else { " " },
                    terminal_text(text)
                )
            })
            .collect(),
    };
    CliOutput {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}

/// One `check <n> <state>: <text>` line per check the command set.
pub fn checks_many(result: ChecksResult) -> CliOutput {
    CliOutput {
        stdout: result
            .set
            .iter()
            .map(|(position, text, state)| {
                format!(
                    "check {position} {}: {}\n",
                    state.name(),
                    terminal_text(text)
                )
            })
            .collect(),
        stderr: String::new(),
        code: 0,
    }
}

pub fn checks(result: ChecksResult) -> CliOutput {
    CliOutput {
        stdout: format!(
            "check {} {}: {}\n",
            result.position,
            result.state.name(),
            terminal_text(&result.text)
        ),
        stderr: String::new(),
        code: 0,
    }
}

/// `2 PR #42 · https://…`: an artifact's position, its label when it has one, its target.
fn artifact_line(position: usize, artifact: &crate::domain::Artifact) -> String {
    let target = terminal_text(&artifact.target);
    match artifact.distinct_label() {
        Some(label) => format!("{position} {} · {target}\n", terminal_text(label)),
        None => format!("{position} {target}\n"),
    }
}

/// `added 2 PR #42 · https://…` for a change; one line per artifact for the list.
pub fn artifacts(done: &ArtifactsDone) -> CliOutput {
    let stdout = match &done.result {
        ArtifactsResult::Listed(artifacts) if artifacts.is_empty() => {
            format!("{} has no artifacts\n", done.number)
        }
        ArtifactsResult::Listed(artifacts) => artifacts
            .iter()
            .enumerate()
            .map(|(index, artifact)| artifact_line(index + 1, artifact))
            .collect(),
        ArtifactsResult::Added {
            position,
            artifact,
            outcome,
        } => {
            let verb = match outcome {
                AddOutcome::Added => "added",
                AddOutcome::Labeled => "labeled",
                AddOutcome::Unchanged => "unchanged",
            };
            format!("{verb} {}", artifact_line(*position, artifact))
        }
        ArtifactsResult::Removed { position, artifact } => {
            format!("removed {}", artifact_line(*position, artifact))
        }
    };
    CliOutput {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}

pub fn status_name(status: HumanStatus) -> &'static str {
    match status {
        HumanStatus::Open => "open",
        HumanStatus::Ready => "ready",
        HumanStatus::Started => "started",
        HumanStatus::Blocked => "blocked",
        HumanStatus::Review => "review",
        HumanStatus::Done => "done",
    }
}

/// `--merge`'s first line: which PR merged and how, and a remote branch the merge left.
pub fn merged(merged: &crate::cli::clean::Merged) -> String {
    let outcome = &merged.outcome;
    let mut line = format!(
        "merged T{} pull request #{} ({})",
        merged.number,
        outcome.pr.number,
        outcome.method.name()
    );
    if let Some(note) = outcome.remote_note(&merged.record) {
        line.push_str(&format!(" · {note}"));
    }
    format!("{}\n", terminal_text(&line))
}

pub fn cleaned(result: CleanupResult, json: bool) -> CliOutput {
    cleaned_merged(result, None, json)
}

/// The cleanup result; after `--merge`, the JSON form also carries what merged.
pub fn cleaned_merged(
    result: CleanupResult,
    merged: Option<&crate::cli::clean::Merged>,
    json: bool,
) -> CliOutput {
    let (worktree, worktree_detail) = match result.worktree {
        WorktreeCleanup::Removed => ("removed", "removed"),
        WorktreeCleanup::Missing => ("missing", "already gone"),
        WorktreeCleanup::ProjectFolder => ("kept", "the project folder, kept"),
    };
    let branch = match result.branch {
        BranchCleanup::Removed => "removed",
        BranchCleanup::Kept => "kept",
    };
    let (workspace, workspace_detail) = match result.workspace {
        WorkspaceCleanup::Removed => ("removed", "removed"),
        WorkspaceCleanup::Kept => ("kept", "kept"),
        WorkspaceCleanup::Missing => ("missing", "already closed"),
    };
    let branch_reason = result
        .branch_reason
        .map(|reason| reason.message(result.base.as_deref(), result.remote.as_deref()));
    let warning = crate::dispatch::join_warnings(result.warning, result.workspace_warning);
    let stdout = if json {
        format!("{}\n", {
            let mut value = serde_json::json!({
                "number": result.number,
                "title": result.title,
                "worktree": {"path": result.worktree_path, "outcome": worktree},
                "branch": {"name": result.branch_name, "outcome": branch, "reason": branch_reason},
                "workspace": {"id": result.workspace_id, "outcome": workspace},
                "warning": warning,
            });
            if let Some(merged) = merged {
                value["merge"] = merge_json(merged);
                value["status"] = serde_json::json!("done");
            }
            value
        })
    } else {
        let branch_detail = match branch_reason {
            Some(reason) => format!("{branch}, {}", terminal_text(&reason)),
            None => branch.to_string(),
        };
        let warning = warning
            .as_deref()
            .map(|warning| format!("warning: {}\n", terminal_text(warning)))
            .unwrap_or_default();
        format!(
            "{warning}cleaned T{}: worktree {} ({}), branch {} ({}), {} {} ({})\n",
            result.number,
            terminal_text(&result.worktree_path),
            worktree_detail,
            terminal_text(&result.branch_name),
            branch_detail,
            crate::domain::AgentHost::noun_of(&result.workspace_id),
            terminal_text(&result.workspace_id),
            workspace_detail,
        )
    };
    CliOutput {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}

pub fn dispatched(result: DispatchResult) -> CliOutput {
    CliOutput {
        stdout: format!(
            "dispatched T{} to @{} in {}\n",
            result.number,
            terminal_text(&result.assignee),
            terminal_text(&result.record.worktree)
        ),
        stderr: result
            .warning
            .map(|warning| format!("tsk dispatch: warning: {}\n", terminal_text(&warning)))
            .unwrap_or_default(),
        code: 0,
    }
}

/// `tsk dispatch --show-prompt`: the command line, the `env` names, then the prompt verbatim.
pub fn prompt_preview(preview: PromptPreview) -> CliOutput {
    let (prompt, command) = preview
        .argv
        .split_last()
        .expect("a rendered launch ends with its prompt");
    let command = command
        .iter()
        .map(|argument| {
            let argument = terminal_text(argument);
            if argument.is_empty() || argument.contains(char::is_whitespace) {
                format!("'{}'", argument.replace('\'', "'\\''"))
            } else {
                argument
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let mut stdout = format!(
        "T{} for @{}, nothing launched\ncommand: {command}\nenv: {} (values not shown)\n",
        preview.number,
        terminal_text(&preview.assignee),
        terminal_text(&preview.env_names.join(", ")),
    );
    if preview.predicted {
        let source = match preview.checkout_source {
            CheckoutSource::Task => "from the task".into(),
            CheckoutSource::Profile => {
                format!("from [agent.{}] checkout", terminal_text(&preview.assignee))
            }
            CheckoutSource::Project => "from [project] checkout".into(),
            CheckoutSource::Dispatch => "from [dispatch] checkout".into(),
            CheckoutSource::Default => "default".into(),
        };
        stdout.push_str(&format!(
            "checkout: {} ({source})\n",
            preview.checkout.name()
        ));
    }
    if let Some(worktree) = &preview.worktree {
        let source = if preview.checkout == CheckoutMode::Branch {
            " (the project folder)"
        } else if !preview.predicted {
            ""
        } else {
            match preview.worktree_source {
                WorktreeSource::Project => " (from [project] worktrees)",
                WorktreeSource::Dispatch => " (from [dispatch] worktrees)",
                WorktreeSource::Default => {
                    " (default; set [dispatch] or [project] worktrees in config.toml)"
                }
            }
        };
        stdout.push_str(&format!("worktree: {}{source}\n", terminal_text(worktree)));
    }
    if preview.cleaned && preview.checkout == CheckoutMode::Branch {
        stdout
            .push_str("previous dispatch was cleaned: --again goes back to the recorded branch\n");
    } else if preview.cleaned {
        stdout.push_str(
            "previous dispatch was cleaned: --again recreates the worktree here on the recorded branch\n",
        );
    } else if preview.predicted {
        stdout.push_str("not dispatched yet: worktree and branch are what a dispatch would pick\n");
    }
    if preview.desk {
        stdout.push_str("desk task: a start only sets the status, so worktree, branch, and base stay unfilled\n");
    }
    stdout.push_str("prompt:\n");
    for line in prompt.split('\n') {
        stdout.push_str(&terminal_text(line));
        stdout.push('\n');
    }
    CliOutput {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}

/// A stored reply, then whether `--send` reached the agent. Exit 0 either way: the reply is
/// on the task.
pub fn replied_and_sent(
    result: crate::cli::reply::ReplyResult,
    outcome: &crate::cli::reply::SendOutcome,
) -> CliOutput {
    let mut output = replied(result);
    output.stdout.push_str(&terminal_text(&outcome.line()));
    output.stdout.push('\n');
    output
}

pub fn replied(result: crate::cli::reply::ReplyResult) -> CliOutput {
    CliOutput {
        stdout: format!(
            "replied {} as {} {}\n",
            result.number,
            terminal_text(&crate::domain::display_name(&result.by)),
            terminal_text(&result.title)
        ),
        stderr: String::new(),
        code: 0,
    }
}

/// `tsk status T12 T205 <status>`: one row per task, its delivery or no-launch line under it,
/// then what a done released.
pub fn status_many(many: crate::cli::status::ManyStatus) -> CliOutput {
    let mut output = joined(many.results.iter().map(|result| {
        let mut output = status(result.clone());
        if let Some((_, reason)) = many
            .no_launch
            .iter()
            .find(|(number, _)| *number == result.number)
        {
            output.stdout.push_str(&format!("no launch: {reason}\n"));
        }
        if let Some((_, line)) = many
            .delivered
            .iter()
            .find(|(number, _)| *number == result.number)
        {
            output.stdout.push_str(&terminal_text(line));
            output.stdout.push('\n');
        }
        output
    }));
    if let Some(line) = crate::dispatch::released_message(&many.released) {
        output.stdout.push_str(&terminal_text(&line));
        output.stdout.push('\n');
    }
    output.stderr = released_warning_lines(&many.released);
    output
}

pub(super) fn released_warning_lines(released: &[crate::dispatch::Released]) -> String {
    crate::dispatch::released_warnings(released)
        .into_iter()
        .map(|warning| terminal_text(&format!("tsk status: warning: {warning}\n")))
        .collect()
}

/// `tsk status T12 started --reply "…"`: the reply, the start, and how the replies went out.
pub fn status_replied(
    result: &StatusResult,
    reply: crate::cli::status::StartReply,
    json: bool,
    compact: bool,
) -> CliOutput {
    if json {
        let mut value = status_value(
            result,
            StatusExtras {
                no_launch: reply.no_launch.map(str::to_string),
                delivered: reply.delivered.clone(),
                ..Default::default()
            },
        );
        value["reply"] = serde_json::json!({
            "kind": if reply.review { "review" } else { "block" },
            "by": reply.by,
        });
        if let Some(outcome) = &reply.send {
            value["sent"] = matches!(outcome, crate::cli::reply::SendOutcome::Sent { .. }).into();
            value["send_note"] = outcome.line().into();
        }
        return CliOutput {
            stdout: receipt(value, compact),
            stderr: String::new(),
            code: 0,
        };
    }
    let mut stdout = format!(
        "replied {} as {} {}\n",
        result.number,
        terminal_text(&crate::domain::display_name(&reply.by)),
        terminal_text(&result.title)
    );
    stdout.push_str(&status(result.clone()).stdout);
    if let Some(reason) = reply.no_launch {
        stdout.push_str(&format!("no launch: {reason}\n"));
    }
    match (&reply.delivered, &reply.send) {
        (Some(line), _) => {
            stdout.push_str(&terminal_text(line));
            stdout.push('\n');
        }
        (None, Some(outcome)) => {
            stdout.push_str(&terminal_text(&outcome.line()));
            stdout.push('\n');
        }
        (None, None) => {}
    }
    CliOutput {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}

pub fn status(result: StatusResult) -> CliOutput {
    CliOutput {
        stdout: format!(
            "status {} {} {}\n",
            result.number,
            status_name(result.status),
            terminal_text(&result.title)
        ),
        stderr: String::new(),
        code: 0,
    }
}

/// A start that dispatched: the status line, then where the agent runs.
pub fn status_dispatched(result: StatusResult, dispatched: DispatchResult) -> CliOutput {
    let mut output = status(result);
    output.stdout.push_str(&format!(
        "dispatched T{} to @{} in {}\n",
        dispatched.number,
        terminal_text(&dispatched.assignee),
        terminal_text(&dispatched.record.worktree)
    ));
    if let Some(warning) = dispatched.warning {
        output.stderr = format!("tsk status: warning: {}\n", terminal_text(&warning));
    }
    output
}

/// The line that makes a typed person visible, so a mistyped profile is caught:
/// `assigned T12 to @dana (not an agent profile)`. Empty for an agent, you, or no assignee.
fn person_line(task: TaskName, assignee: Option<&crate::domain::Assignee>) -> String {
    match assignee {
        Some(assignee) if assignee.is_person() && assignee.name != crate::domain::OWNER => {
            format!(
                "assigned {task} to @{} (not an agent profile)\n",
                terminal_text(&assignee.name)
            )
        }
        _ => String::new(),
    }
}

/// `tsk edit T12 T205`: one row per task.
pub fn edited_many(results: Vec<EditResult>) -> CliOutput {
    joined(results.into_iter().map(edited))
}

pub fn edited(result: EditResult) -> CliOutput {
    CliOutput {
        stdout: format!(
            "edited {} {}\n{}",
            result.number,
            terminal_text(&result.title),
            person_line(result.number, result.assignee.as_ref())
        ),
        stderr: String::new(),
        code: 0,
    }
}

/// A watch's end: one JSON object, or one line per task (`timeout` alone on a timeout).
pub fn watch_event(event: &crate::cli::watch::WatchEvent, output: &ListOutput) -> CliOutput {
    use crate::cli::watch::WatchEvent;
    let (name, changes) = match event {
        WatchEvent::Changed(changes) => ("changed", changes.as_slice()),
        WatchEvent::Matched(changes) => ("matched", changes.as_slice()),
        WatchEvent::Timeout => ("timeout", &[][..]),
    };
    let stdout = if output.format == ListFormat::Json {
        let tasks: Vec<serde_json::Value> = changes
            .iter()
            .map(|change| {
                let mut value = change.row.clone();
                if output.compact {
                    compact_row(&mut value);
                }
                if let Some(fields) = &output.fields {
                    keep_fields(&mut value, fields);
                }
                if let Some(object) = value.as_object_mut() {
                    object.insert("change".into(), change.kind.name().into());
                }
                value
            })
            .collect();
        let value = if matches!(event, WatchEvent::Timeout) {
            serde_json::json!({ "event": name })
        } else {
            serde_json::json!({ "event": name, "tasks": tasks })
        };
        format!("{value}\n")
    } else if changes.is_empty() {
        format!("{name}\n")
    } else {
        changes
            .iter()
            .map(|change| {
                format!(
                    "{} {} {} {}\n",
                    change.kind.name(),
                    change.number,
                    status_name(change.status),
                    terminal_text(&change.title)
                )
            })
            .collect()
    };
    CliOutput {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}

pub fn trash_restored(result: TrashRestoreResult) -> CliOutput {
    CliOutput {
        stdout: match result.renumbered_from {
            None => format!(
                "restored {} {}\n",
                result.identifier,
                terminal_text(&result.title)
            ),
            Some(was) => format!(
                "restored {} {} (was T{was}: another task holds that number)\n",
                result.identifier,
                terminal_text(&result.title)
            ),
        },
        stderr: String::new(),
        code: 0,
    }
}

pub fn project_titled(result: ProjectTitleResult) -> CliOutput {
    let folder = crate::scope::project_basename(&result.path);
    let stdout = match &result.title {
        Some(title) => format!(
            "titled project {} ({})\n",
            terminal_text(title),
            terminal_text(&result.path)
        ),
        None => format!(
            "cleared title of project {} ({})\n",
            terminal_text(folder),
            terminal_text(&result.path)
        ),
    };
    CliOutput {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}

pub fn project_archived(result: ProjectResult, verb: &str) -> CliOutput {
    let past = if verb == "archive" {
        "archived"
    } else {
        "unarchived"
    };
    CliOutput {
        stdout: format!("{past} project {}\n", terminal_text(&result.name)),
        stderr: String::new(),
        code: 0,
    }
}

/// Lines of several outputs, one after the other.
pub(super) fn joined(outputs: impl IntoIterator<Item = CliOutput>) -> CliOutput {
    let mut joined = CliOutput {
        stdout: String::new(),
        stderr: String::new(),
        code: 0,
    };
    for output in outputs {
        joined.stdout.push_str(&output.stdout);
        joined.stderr.push_str(&output.stderr);
    }
    joined
}

/// `tsk archive T12 T205`: one row per task.
pub fn archived_many(results: Vec<ArchiveResult>, verb: &str) -> CliOutput {
    joined(results.into_iter().map(|result| archived(result, verb)))
}

pub fn archived(result: ArchiveResult, verb: &str) -> CliOutput {
    // The row reads in the past tense: `archived T7 title` / `unarchived T7 title`.
    let past = if verb == "archive" {
        "archived"
    } else {
        "unarchived"
    };
    CliOutput {
        stdout: format!(
            "{past} {} {}\n",
            result.number,
            terminal_text(&result.title)
        ),
        stderr: String::new(),
        code: 0,
    }
}
