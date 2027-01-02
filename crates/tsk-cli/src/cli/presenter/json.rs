//! JSON receipt serializers for mutating CLI commands.

use super::human::{released_warning_lines, status_name};
use super::list_json::{drop_empty, ArtifactJson};
use crate::cli::archive::ArchiveResult;
use crate::cli::artifacts::{AddOutcome, ArtifactsDone, ArtifactsResult};
use crate::cli::checks::ChecksResult;
use crate::cli::edit::EditResult;
use crate::cli::status::StatusResult;
use crate::cli::steps::StepsResult;
use crate::cli::CliOutput;
use crate::dispatch::DispatchResult;
use crate::domain::{HumanStatus, TaskName};
use crate::text::terminal_text;

/// The steps a created or matched task holds, as `tsk list T12 --json` names them.
fn added_steps(shape: &crate::cli::add::AddedShape) -> Vec<serde_json::Value> {
    shape
        .steps
        .iter()
        .map(|(short_id, text, done)| {
            serde_json::json!({ "short_id": short_id, "text": text, "done": done })
        })
        .collect()
}

/// One add outcome as a JSON line, with `project_title` only when the project has one, and
/// `status`, `env`, `after`, and `steps` only when the task has them, so a plain add
/// keeps its receipt byte for byte.
pub(super) fn added_json(
    mut value: serde_json::Value,
    project_title: Option<String>,
    shape: &crate::cli::add::AddedShape,
) -> String {
    if let Some(object) = value.as_object_mut() {
        if let Some(title) = project_title {
            object.insert("project_title".into(), serde_json::json!(title));
        }
        if shape.status != HumanStatus::Open {
            object.insert(
                "status".into(),
                serde_json::json!(status_name(shape.status)),
            );
        }
        if let Some(env) = &shape.env {
            object.insert("env".into(), serde_json::json!(env));
        }
        if !shape.after.is_empty() {
            object.insert("after".into(), task_names(&shape.after));
        }
        if !shape.steps.is_empty() {
            object.insert("steps".into(), serde_json::json!(added_steps(shape)));
        }
    }
    format!("{value}\n")
}

/// `value`, which says something of the task `name`, with that name in it.
pub(crate) fn named(name: TaskName, mut value: serde_json::Value) -> serde_json::Value {
    let name = serde_json::to_value(name).expect("a name is serializable");
    if let (Some(value), serde_json::Value::Object(name)) = (value.as_object_mut(), name) {
        value.extend(name);
    }
    value
}

/// Tasks in a list of a receipt: numbers, and the handles of those that have none.
fn task_names(names: &[TaskName]) -> serde_json::Value {
    let names = names.iter().map(|name| match name {
        TaskName::Number(number) => serde_json::json!(number),
        TaskName::Local(handle) => serde_json::json!(handle.to_string()),
    });
    names.collect()
}

/// A write's `--json` receipt as one line; `compact` leaves out null and empty fields.
pub(crate) fn receipt(mut value: serde_json::Value, compact: bool) -> String {
    if compact {
        drop_empty(&mut value);
    }
    format!("{value}\n")
}

/// `--compact` on a command whose `--json` output already exists: every JSON line of stdout
/// loses its null and empty fields. Other lines pass through.
pub fn compact_stdout(mut output: CliOutput) -> CliOutput {
    output.stdout = output
        .stdout
        .lines()
        .map(
            |line| match serde_json::from_str::<serde_json::Value>(line) {
                Ok(value) => receipt(value, true),
                Err(_) => format!("{line}\n"),
            },
        )
        .collect();
    output
}

/// `tsk steps --json`: the action, the step after it, and the task's step counts.
pub fn steps_json(result: &crate::cli::steps::StepsDone, compact: bool) -> CliOutput {
    if let StepsResult::Checked { steps, done } = &result.action {
        let steps: Vec<serde_json::Value> = steps
            .iter()
            .map(|(short_id, text)| {
                serde_json::json!({ "short_id": short_id, "text": text, "done": done })
            })
            .collect();
        return CliOutput {
            stdout: receipt(
                named(
                    result.number,
                    serde_json::json!({
                        "action": if *done { "check" } else { "uncheck" },
                        "steps": steps,
                        "steps_done": result.steps_done,
                        "steps_total": result.steps_total,
                    }),
                ),
                compact,
            ),
            stderr: String::new(),
            code: 0,
        };
    }
    let (action, short_id, text) = match &result.action {
        StepsResult::Added { short_id, text } => ("add", short_id, text),
        StepsResult::Toggled { short_id, text, .. } => ("toggle", short_id, text),
        StepsResult::Renamed { short_id, text } => ("rename", short_id, text),
        StepsResult::Moved { short_id, text, .. } => ("move", short_id, text),
        StepsResult::Removed { short_id, text } => ("remove", short_id, text),
        StepsResult::Checked { .. } => unreachable!("check receipts return above"),
    };
    let mut step = serde_json::json!({ "short_id": short_id, "text": text });
    if let Some(done) = result.done {
        step["done"] = done.into();
    }
    if let StepsResult::Moved {
        position, count, ..
    } = &result.action
    {
        step["position"] = (*position).into();
        step["of"] = (*count).into();
    }
    CliOutput {
        stdout: receipt(
            named(
                result.number,
                serde_json::json!({
                    "action": action,
                    "step": step,
                    "steps_done": result.steps_done,
                    "steps_total": result.steps_total,
                }),
            ),
            compact,
        ),
        stderr: String::new(),
        code: 0,
    }
}

/// `tsk checks --json`: the check that changed and every check of the round after it.
pub fn checks_json(result: &ChecksResult, compact: bool) -> CliOutput {
    let checks: Vec<serde_json::Value> = result
        .checks
        .iter()
        .enumerate()
        .map(|(index, (text, state))| {
            serde_json::json!({ "index": index + 1, "text": text, "state": state.name() })
        })
        .collect();
    CliOutput {
        stdout: receipt(
            named(
                result.number,
                serde_json::json!({
                    "check": result.position,
                    "state": result.state.name(),
                    "checks": checks,
                }),
            ),
            compact,
        ),
        stderr: String::new(),
        code: 0,
    }
}

/// `tsk checks T12 set 1=passed 2=failed --json`: each check set and every check after it.
pub fn checks_many_json(result: &ChecksResult, compact: bool) -> CliOutput {
    let set: Vec<serde_json::Value> = result
        .set
        .iter()
        .map(|(position, _, state)| serde_json::json!({ "check": position, "state": state.name() }))
        .collect();
    let checks: Vec<serde_json::Value> = result
        .checks
        .iter()
        .enumerate()
        .map(|(index, (text, state))| {
            serde_json::json!({ "index": index + 1, "text": text, "state": state.name() })
        })
        .collect();
    CliOutput {
        stdout: receipt(
            named(
                result.number,
                serde_json::json!({ "set": set, "checks": checks }),
            ),
            compact,
        ),
        stderr: String::new(),
        code: 0,
    }
}

/// `tsk artifacts --json`: every artifact with its position, or the change, the artifact it
/// was about, and how many the task has after it.
pub fn artifacts_json(done: &ArtifactsDone, compact: bool) -> CliOutput {
    let indexed = |position: usize, artifact: &crate::domain::Artifact| {
        let mut value =
            serde_json::to_value(ArtifactJson::from(artifact)).expect("artifact is serializable");
        value["index"] = position.into();
        value
    };
    let value = match &done.result {
        ArtifactsResult::Listed(artifacts) => named(
            done.number,
            serde_json::json!({
                "artifacts": artifacts
                    .iter()
                    .enumerate()
                    .map(|(index, artifact)| indexed(index + 1, artifact))
                    .collect::<Vec<_>>(),
            }),
        ),
        ArtifactsResult::Added {
            position,
            artifact,
            outcome,
        } => named(
            done.number,
            serde_json::json!({
                "action": "add",
                "changed": *outcome != AddOutcome::Unchanged,
                "artifact": indexed(*position, artifact),
                "artifacts_total": done.total,
            }),
        ),
        ArtifactsResult::Removed { position, artifact } => named(
            done.number,
            serde_json::json!({
                "action": "remove",
                "changed": true,
                "artifact": indexed(*position, artifact),
                "artifacts_total": done.total,
            }),
        ),
    };
    CliOutput {
        stdout: receipt(value, compact),
        stderr: String::new(),
        code: 0,
    }
}

/// `--merge --json` after the merge, when the done save or the cleanup then failed: what
/// merged, whether the task is done, and the error (`stage` is `done` or `cleanup`).
pub fn merge_partial_json(
    merged: &crate::cli::clean::Merged,
    done: bool,
    stage: &str,
    code: &str,
    stderr: &str,
) -> String {
    let message = stderr
        .trim_end()
        .split_once(&format!("{code}: "))
        .map_or(stderr.trim_end(), |(_, message)| message);
    let value = serde_json::json!({
        "number": merged.number,
        "status": if done { Some("done") } else { None },
        "merge": merge_json(merged),
        "error": {"stage": stage, "code": code, "message": message},
    });
    format!("{value}\n")
}

pub(super) fn merge_json(merged: &crate::cli::clean::Merged) -> serde_json::Value {
    let outcome = &merged.outcome;
    serde_json::json!({
        "pr": outcome.pr.number,
        "url": outcome.pr.url,
        "method": outcome.method.name(),
        "remote_branch": match outcome.remote_branch_left {
            Some(true) => Some("kept"),
            Some(false) => Some("deleted"),
            None => None,
        },
    })
}

/// Where a dispatched agent runs, as a receipt's `dispatch` object.
pub(crate) fn dispatch_receipt(result: &DispatchResult) -> serde_json::Value {
    serde_json::json!({
        "assignee": result.assignee,
        "host": result.record.host,
        "session": result.record.session,
        "worktree": result.record.worktree,
        "branch": result.record.branch,
        "base": result.record.base,
    })
}

/// `tsk dispatch --json`: the task, its status after the launch, and where its agent runs.
pub fn dispatched_json(result: DispatchResult, compact: bool) -> CliOutput {
    let mut value = dispatch_receipt(&result);
    value["number"] = result.number.into();
    value["status"] = status_name(result.status).into();
    CliOutput {
        stdout: receipt(value, compact),
        stderr: result
            .warning
            .map(|warning| format!("tsk dispatch: warning: {}\n", terminal_text(&warning)))
            .unwrap_or_default(),
        code: 0,
    }
}

/// `tsk reply --json`: the task, the record replied on, and with `--send` how delivery went.
pub fn replied_json(
    result: &crate::cli::reply::ReplyResult,
    outcome: Option<&crate::cli::reply::SendOutcome>,
    compact: bool,
) -> CliOutput {
    let mut value = named(
        result.number,
        serde_json::json!({
            "kind": if result.review { "review" } else { "block" },
            "by": result.by,
        }),
    );
    if let Some(outcome) = outcome {
        value["sent"] = matches!(outcome, crate::cli::reply::SendOutcome::Sent { .. }).into();
        value["send_note"] = outcome.line().into();
    }
    CliOutput {
        stdout: receipt(value, compact),
        stderr: String::new(),
        code: 0,
    }
}

/// What else a status change did, for its `--json` receipt.
#[derive(Default)]
pub struct StatusExtras {
    /// Tasks this done released to start.
    pub released: Vec<u64>,
    pub dispatch: Option<serde_json::Value>,
    /// Why an assigned start launched nothing.
    pub no_launch: Option<String>,
    /// How delivering the record's replies to the running agent went.
    pub delivered: Option<String>,
    /// `--clean`: the cleanup's own receipt, or `null` when nothing was left to clean.
    pub clean: Option<serde_json::Value>,
}

/// `tsk status --json`: the task's status before and after, and what else the change did.
pub fn status_json(result: &StatusResult, extras: StatusExtras, compact: bool) -> CliOutput {
    CliOutput {
        stdout: receipt(status_value(result, extras), compact),
        stderr: String::new(),
        code: 0,
    }
}

/// `tsk status T12 T205 <status> --json`: one receipt per task, each with what its own done
/// released and how its own delivery went.
pub fn status_many_json(many: crate::cli::status::ManyStatus, compact: bool) -> CliOutput {
    let values = many
        .results
        .iter()
        .map(|result| {
            status_value(
                result,
                StatusExtras {
                    released: many
                        .released
                        .iter()
                        .filter(|released| result.number == released.after)
                        .map(|released| released.number)
                        .collect(),
                    no_launch: many
                        .no_launch
                        .iter()
                        .find(|(number, _)| *number == result.number)
                        .map(|(_, reason)| reason.to_string()),
                    delivered: many
                        .delivered
                        .iter()
                        .find(|(number, _)| *number == result.number)
                        .map(|(_, line)| line.clone()),
                    ..Default::default()
                },
            )
        })
        .collect();
    let mut output = receipts(values, compact);
    output.stderr = released_warning_lines(&many.released);
    output
}

pub(super) fn status_value(result: &StatusResult, extras: StatusExtras) -> serde_json::Value {
    let mut value = named(
        result.number,
        serde_json::json!({
            "status": status_name(result.status),
            "previous": status_name(result.previous),
        }),
    );
    if !extras.released.is_empty() {
        value["released"] = extras.released.into();
    }
    if let Some(dispatch) = extras.dispatch {
        value["dispatch"] = dispatch;
    }
    if let Some(reason) = extras.no_launch {
        value["no_launch"] = reason.into();
    }
    if let Some(line) = extras.delivered {
        value["delivered"] = line.into();
    }
    if let Some(clean) = extras.clean {
        value["clean"] = clean;
    }
    value
}

/// `tsk edit --json`: the fields the command set, the title and status, and each set field's
/// value after the edit. Notes are named, not repeated.
pub fn edited_json(result: &EditResult, updated: &[&str], compact: bool) -> CliOutput {
    CliOutput {
        stdout: receipt(edited_value(result, updated), compact),
        stderr: String::new(),
        code: 0,
    }
}

/// `tsk edit T12 T205 --json`: one receipt per task.
pub fn edited_many_json(results: &[EditResult], updated: &[&str], compact: bool) -> CliOutput {
    receipts(
        results
            .iter()
            .map(|result| edited_value(result, updated))
            .collect(),
        compact,
    )
}

fn edited_value(result: &EditResult, updated: &[&str]) -> serde_json::Value {
    let after = &result.after;
    let mut value = named(
        result.number,
        serde_json::json!({
            "updated": updated,
            "title": result.title,
            "status": after.status.map(status_name),
        }),
    );
    for field in updated {
        let field_value = match *field {
            "assignee" => serde_json::json!(after.assignee),
            "thread" => serde_json::json!(after.thread),
            "base" => serde_json::json!(after.base),
            "checkout" => serde_json::json!(after.checkout),
            "env" => serde_json::json!(after.env),
            "due" => serde_json::json!(after.due),
            "after" => task_names(&after.after),
            "on" => serde_json::json!(after.on),
            _ => continue,
        };
        value[*field] = field_value;
    }
    value
}

/// `tsk archive --json` / `tsk unarchive --json`.
pub fn archived_json(result: &ArchiveResult, compact: bool) -> CliOutput {
    CliOutput {
        stdout: receipt(
            named(
                result.number,
                serde_json::json!({ "archived": result.archived }),
            ),
            compact,
        ),
        stderr: String::new(),
        code: 0,
    }
}

/// Several tasks' receipts as one JSON array, in the order given.
pub(super) fn receipts(values: Vec<serde_json::Value>, compact: bool) -> CliOutput {
    CliOutput {
        stdout: receipt(serde_json::Value::Array(values), compact),
        stderr: String::new(),
        code: 0,
    }
}

/// `tsk archive T12 T205 --json`: one receipt per task.
pub fn archived_many_json(results: &[ArchiveResult], compact: bool) -> CliOutput {
    receipts(
        results
            .iter()
            .map(|result| {
                named(
                    result.number,
                    serde_json::json!({ "archived": result.archived }),
                )
            })
            .collect(),
        compact,
    )
}
