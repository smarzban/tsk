//! Herdr CLI JSON parsing, timeouts, and pane/agent outcome decoding.

use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::Duration;

use serde_json::Value;

use super::super::{
    CreatedWorktree, PaneAgent, PaneAnchor, PromptError, RenameError, RootPaneError,
};

pub(in crate::dispatch) fn herdr_error_code(stderr: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(stderr).ok()?;
    value
        .pointer("/error/code")
        .and_then(Value::as_str)
        .map(str::to_string)
}

pub(in crate::dispatch) fn herdr_checkout_path(entry: &Value) -> Option<&str> {
    ["path", "checkout_path", "source_checkout_path"]
        .into_iter()
        .find_map(|field| entry.get(field).and_then(Value::as_str))
}

pub(in crate::dispatch) fn created_worktree_from_value(
    value: Value,
) -> Result<CreatedWorktree, String> {
    let result = value
        .get("result")
        .ok_or_else(|| "herdr returned no result".to_string())?;
    let string = |pointer: &str| {
        result
            .pointer(pointer)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("herdr response is missing {pointer}"))
    };
    Ok(CreatedWorktree {
        path: PathBuf::from(without_trailing_separator(&string("/worktree/path")?)),
        branch: string("/worktree/branch")?,
        workspace_id: string("/workspace/workspace_id")?,
        root_pane_id: string("/root_pane/pane_id")?,
    })
}

/// Herdr on Windows reports checkout paths with a trailing `\\`; the record and `{worktree}`
/// carry the path without it. A bare root keeps its separator.
pub(in crate::dispatch) fn without_trailing_separator(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() || trimmed.ends_with(':') {
        path.to_string()
    } else {
        trimmed.to_string()
    }
}

pub(super) fn command_failure(name: &str, output: &Output) -> String {
    let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if detail.is_empty() {
        format!("{name} exited with {}", output.status)
    } else {
        detail
    }
}

/// `herdr pane list --workspace <id>`. Only Herdr's own `workspace_not_found` is
/// [`RootPaneError::WorkspaceGone`].
pub(super) fn herdr_pane_list(workspace_id: &str) -> Result<Value, RootPaneError> {
    let output = crate::process::output(
        Command::new("herdr").args(["pane", "list", "--workspace", workspace_id]),
        "herdr",
        HERDR_CALL_TIMEOUT,
    )?;
    if !output.status.success()
        && herdr_error_code(&output.stderr).as_deref() == Some("workspace_not_found")
    {
        return Err(RootPaneError::WorkspaceGone(format!(
            "herdr workspace {workspace_id} not found"
        )));
    }
    Ok(herdr_json(output)?)
}

/// The pane a `herdr pane list` answer gives the agent `agent`: the pane labelled with its
/// name, else the workspace's root pane (a dispatch from before tsk labelled panes).
pub(in crate::dispatch) fn herdr_agent_pane(list: &Value, agent: Option<&str>) -> Option<String> {
    herdr_agent_pane_labelled(list, agent).map(|(pane, _)| pane)
}

/// [`herdr_agent_pane`], with the label the list gives that pane (`None` for none or empty).
pub(in crate::dispatch) fn herdr_agent_pane_labelled(
    list: &Value,
    agent: Option<&str>,
) -> Option<(String, Option<String>)> {
    let panes = list.pointer("/result/panes")?.as_array()?;
    fn label(pane: &Value) -> Option<&str> {
        pane.get("label").and_then(Value::as_str)
    }
    let found = agent
        .and_then(|agent| panes.iter().find(|pane| label(pane) == Some(agent)))
        .or_else(|| panes.first())?;
    let pane = found.get("pane_id")?.as_str()?.to_string();
    let label = label(found)
        .filter(|label| !label.is_empty())
        .map(str::to_string);
    Some((pane, label))
}

/// How long a pane label waits on Herdr before giving up: it is best effort.
pub(in crate::dispatch) const HERDR_LABEL_TIMEOUT: Duration = Duration::from_secs(5);

/// How long any other Herdr query or pane command may take. A server that cannot answer in
/// this long fails the call instead of freezing tsk.
pub(crate) const HERDR_CALL_TIMEOUT: Duration = Duration::from_secs(15);

/// Herdr's worktree create, open and remove run Git checkouts and deletes underneath. The
/// bound is generous: a kill mid-checkout leaves half a worktree behind.
pub(crate) const HERDR_WORKTREE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// `herdr pane rename <pane> <label>`, bounded by `left`.
pub(in crate::dispatch) fn herdr_label_pane(
    pane_id: &str,
    label: &str,
    left: Duration,
) -> Result<(), String> {
    let mut rename = Command::new("herdr");
    rename.args(["pane", "rename", pane_id, label]);
    let output = crate::git_base::bounded_process_output(rename, "herdr", left)?;
    herdr_json(output).map(drop)
}

/// The label and working directory a `herdr pane get` answer reports. An empty label is none.
pub(in crate::dispatch) fn pane_anchor_of(value: &Value) -> PaneAnchor {
    let field = |name: &str| {
        value
            .pointer(&format!("/result/pane/{name}"))
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    };
    PaneAnchor {
        label: field("label"),
        cwd: field("cwd"),
    }
}

/// Classify `herdr agent rename`: a name another agent holds (`agent_name_taken`) or no agent
/// in the pane (`agent_not_found`) is a refusal; anything else is a Herdr failure.
pub(in crate::dispatch) fn rename_outcome(success: bool, stderr: &[u8]) -> Result<(), RenameError> {
    if success {
        return Ok(());
    }
    match herdr_error_code(stderr).as_deref() {
        Some("agent_name_taken" | "agent_not_found") => {
            Err(RenameError::Refused(herdr_failure(stderr)))
        }
        _ => Err(RenameError::Failed(herdr_failure(stderr))),
    }
}

/// Classify `herdr agent get <pane>`: `agent_not_found` is no agent, a success names it.
pub(in crate::dispatch) fn pane_agent_outcome(
    success: bool,
    stdout: &[u8],
    stderr: &[u8],
) -> Result<PaneAgent, String> {
    if !success {
        if herdr_error_code(stderr).as_deref() == Some("agent_not_found") {
            return Ok(PaneAgent::Absent);
        }
        return Err(herdr_failure(stderr));
    }
    let value: Value = serde_json::from_slice(stdout)
        .map_err(|error| format!("herdr returned invalid JSON: {error}"))?;
    let name = value
        .pointer("/result/agent/name")
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(PaneAgent::Present { name })
}

/// Classify `herdr agent prompt`: `agent_blocked` means the agent waits on a prompt and
/// nothing was sent; any other failure is a Herdr failure.
pub(in crate::dispatch) fn prompt_outcome(success: bool, stderr: &[u8]) -> Result<(), PromptError> {
    if success {
        return Ok(());
    }
    if herdr_error_code(stderr).as_deref() == Some("agent_blocked") {
        return Err(PromptError::AgentBlocked);
    }
    Err(PromptError::Failed(herdr_failure(stderr)))
}

pub(in crate::dispatch) fn herdr_failure(stderr: &[u8]) -> String {
    let detail = herdr_error_detail(stderr)
        .unwrap_or_else(|| String::from_utf8_lossy(stderr).trim().to_string());
    if detail.is_empty() {
        "herdr failed".to_string()
    } else {
        detail
    }
}

pub(in crate::dispatch) fn herdr_json(output: Output) -> Result<Value, String> {
    if !output.status.success() {
        let detail = herdr_error_detail(&output.stderr)
            .unwrap_or_else(|| String::from_utf8_lossy(&output.stderr).trim().to_string());
        return Err(if detail.is_empty() {
            format!("herdr exited with {}", output.status)
        } else {
            detail
        });
    }
    if output.stdout.iter().all(u8::is_ascii_whitespace) {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("herdr returned invalid JSON: {error}"))
}

/// Herdr prints failures as a JSON error envelope (`{"error":{"code","message"}}`).
/// Surface its message instead of the raw document so status lines stay readable;
/// plain-text or unparseable stderr passes through verbatim.
fn herdr_error_detail(stderr: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(stderr).ok()?;
    let error = value.get("error")?;
    if let Some(message) = error
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|message| !message.is_empty())
    {
        return Some(format!("herdr: {message}"));
    }
    error
        .get("code")
        .and_then(Value::as_str)
        .map(|code| format!("herdr: {code}"))
}
