//! Herdr CLI JSON parsing, timeouts, and pane/agent outcome decoding.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use serde_json::Value;

use super::super::{
    rex, CreatedWorktree, PaneAgent, PaneAnchor, PromptError, RenameError, RootPaneError,
};

/// Herdr's code for a workspace that is not there.
pub(in crate::dispatch) const WORKSPACE_NOT_FOUND: &str = "workspace_not_found";

/// Herdr's code for a pane without an agent.
pub(in crate::dispatch) const AGENT_NOT_FOUND: &str = "agent_not_found";

/// Herdr's code for a pane that is not there, as of 0.9.0.
const PANE_NOT_FOUND: &str = "pane_not_found";

pub(in crate::dispatch) fn herdr_error_code(stderr: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(stderr).ok()?;
    value
        .pointer("/error/code")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Whether Herdr refused a call with the error `code`.
pub(in crate::dispatch) fn herdr_refused_with(output: &Output, code: &str) -> bool {
    !output.status.success() && herdr_error_code(&output.stderr).as_deref() == Some(code)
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
pub(in crate::dispatch) fn herdr_pane_list(
    program: &Path,
    workspace_id: &str,
) -> Result<Value, RootPaneError> {
    let output = crate::process::output(
        Command::new(program).args(["pane", "list", "--workspace", workspace_id]),
        "herdr",
        HERDR_CALL_TIMEOUT,
    )?;
    if herdr_refused_with(&output, WORKSPACE_NOT_FOUND) {
        return Err(RootPaneError::WorkspaceGone(format!(
            "herdr workspace {workspace_id} not found"
        )));
    }
    Ok(herdr_json(output)?)
}

/// `herdr pane list`, of every workspace.
pub(in crate::dispatch) fn herdr_all_panes(program: &Path) -> Result<Value, String> {
    herdr_json(crate::process::output(
        Command::new(program).args(["pane", "list"]),
        "herdr",
        HERDR_CALL_TIMEOUT,
    )?)
}

/// The pane a `herdr pane list` answer gives the agent `agent`: the pane labelled with its
/// name, or with the prefix `t<n>-` of it, else the workspace's root pane (a dispatch from before tsk
/// labelled panes).
pub(in crate::dispatch) fn herdr_agent_pane(list: &Value, agent: Option<&str>) -> Option<String> {
    herdr_agent_pane_labelled(list, agent).map(|(pane, _)| pane)
}

/// [`herdr_agent_pane`], with the label the list gives that pane (`None` for none or empty).
/// The fallback skips reviewer panes (`review-t<n>-<profile>`) so a closed
/// builder pane never makes `start_route` or `dispatch again` take one for the builder. It skips the
/// panes of another task's agent too, which may have opened there as a split.
pub(in crate::dispatch) fn herdr_agent_pane_labelled(
    list: &Value,
    agent: Option<&str>,
) -> Option<(String, Option<String>)> {
    let panes = list.pointer("/result/panes")?.as_array()?;
    fn label(pane: &Value) -> Option<&str> {
        pane.get("label").and_then(Value::as_str)
    }
    let found = agent
        .and_then(|agent| {
            let is_named = |label: &str| match agent.ends_with('-') {
                true => label.starts_with(agent),
                false => label == agent,
            };
            panes.iter().find(|pane| label(pane).is_some_and(is_named))
        })
        .or_else(|| {
            panes
                .iter()
                .find(|pane| !label(pane).is_some_and(|label| is_not_builder(label, agent)))
        })?;
    let pane = found.get("pane_id")?.as_str()?.to_string();
    let label = label(found)
        .filter(|label| !label.is_empty())
        .map(str::to_string);
    Some((pane, label))
}

/// Whether a pane labelled `label` is a reviewer's, or that of the agent of another task
/// than the one `agent` is named for.
fn is_not_builder(label: &str, agent: Option<&str>) -> bool {
    let task = agent
        .and_then(rex::split_agent_name)
        .map(|(number, _)| number);
    super::super::review::is_review_label(label)
        || (task.is_some() && rex::agent_task(label).is_some_and(|other| Some(other) != task))
}

/// Find the pane in a `herdr pane list` answer labelled exactly `label`, returning
/// `(pane_id, has_agent, cwd)`.
pub(in crate::dispatch) fn herdr_review_pane_entry(
    list: &Value,
    label: &str,
) -> Option<(String, bool, Option<PathBuf>)> {
    let panes = list.pointer("/result/panes")?.as_array()?;
    let found = panes
        .iter()
        .find(|pane| pane.get("label").and_then(Value::as_str) == Some(label))?;
    let pane_id = found.get("pane_id")?.as_str()?.to_string();
    let has_agent = found
        .get("agent")
        .and_then(Value::as_str)
        .is_some_and(|agent| !agent.is_empty());
    let non_empty = |field: &str| {
        found
            .get(field)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
    };
    let cwd = non_empty("foreground_cwd")
        .or_else(|| non_empty("cwd"))
        .map(PathBuf::from);
    Some((pane_id, has_agent, cwd))
}

/// Whether a `herdr pane list` answer contains at least one pane and every pane is labelled as
/// a reviewer pane (`review-t<n>-...`), or as another task's agent than `agent`.
pub(in crate::dispatch) fn herdr_only_side_panes(list: &Value, agent: Option<&str>) -> bool {
    list.pointer("/result/panes")
        .and_then(Value::as_array)
        .is_some_and(|panes| {
            !panes.is_empty()
                && panes.iter().all(|pane| {
                    pane.get("label")
                        .and_then(Value::as_str)
                        .is_some_and(|label| is_not_builder(label, agent))
                })
        })
}

/// Error when [`herdr_agent_pane_labelled`] finds no builder pane: calls out a workspace left
/// holding only reviewer panes so the maintainer knows to close them before relaunching.
pub(in crate::dispatch) fn herdr_missing_builder_pane(
    list: &Value,
    workspace_id: &str,
    agent: Option<&str>,
) -> RootPaneError {
    if herdr_only_side_panes(list, None) {
        RootPaneError::Failed(format!(
            "herdr workspace {workspace_id} has only a reviewer pane left; close it to relaunch"
        ))
    } else if herdr_only_side_panes(list, agent) {
        RootPaneError::Failed(format!(
            "herdr workspace {workspace_id} has only panes of other tasks left"
        ))
    } else {
        RootPaneError::Failed(format!("herdr workspace {workspace_id} has no root pane"))
    }
}

/// Classify a labelled Herdr reviewer pane. On Windows ConPTY, `pane process-info` lacks POSIX
/// process groups and reports `foreground_process_group_id == shell_pid` even with a child
/// running, so an agentless pane stays [`ReviewPaneState::Unconfirmed`] rather than risking
/// typing into a live process.
pub(in crate::dispatch) fn herdr_review_pane_state(
    has_agent: bool,
    shell_confirmed: bool,
    cwd: Option<PathBuf>,
    windows: bool,
) -> super::super::review::ReviewPaneState {
    use super::super::review::ReviewPaneState;
    if has_agent {
        ReviewPaneState::Busy
    } else if windows {
        ReviewPaneState::Unconfirmed
    } else if shell_confirmed {
        ReviewPaneState::Shell { cwd }
    } else {
        ReviewPaneState::Busy
    }
}

/// Whether a `herdr pane process-info` answer positively confirms a bare shell is in the
/// foreground on Unix/POSIX (`foreground_process_group_id == shell_pid`, both present, and
/// `foreground_processes` is a non-empty array whose every entry names a shell).
///
/// Unix/POSIX only: Windows ConPTY lacks POSIX process groups and reports equality even while
/// an unrecognized child runs. Missing/empty `foreground_processes`, unreadable fields, or any
/// non-shell foreground process (such as `exec vim` keeping `shell_pid`) return `false` so
/// callers treat the pane conservatively as busy.
pub(in crate::dispatch) fn herdr_process_info_is_shell(value: &Value) -> bool {
    let Some(info) = value.pointer("/result/process_info") else {
        return false;
    };
    let fg = info
        .get("foreground_process_group_id")
        .and_then(Value::as_u64);
    let shell = info.get("shell_pid").and_then(Value::as_u64);
    if !matches!((fg, shell), (Some(fg), Some(shell)) if fg == shell) {
        return false;
    }
    let Some(processes) = info.get("foreground_processes").and_then(Value::as_array) else {
        return false;
    };
    !processes.is_empty()
        && processes.iter().all(|proc_entry| {
            proc_entry
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(super::super::rex::is_shell)
        })
}

/// Split `anchor` to the right with a shell in `cwd`, and focus the new pane if asked: its workspace
/// and its id. The workspace is the one `anchor` is in now, whatever its id says.
pub(in crate::dispatch) fn herdr_split_right(
    program: &Path,
    anchor: &str,
    cwd: &Path,
    focus: bool,
) -> Result<(String, String), String> {
    let output = crate::process::output(
        Command::new(program)
            .args(["pane", "split", anchor, "--direction", "right", "--cwd"])
            .arg(cwd)
            .arg(if focus { "--focus" } else { "--no-focus" }),
        "herdr",
        HERDR_CALL_TIMEOUT,
    )?;
    let answer = herdr_json(output)?;
    let pane = herdr_split_pane_id(&answer)
        .ok_or_else(|| "herdr pane split response is missing pane_id".to_string())?;
    let workspace = answer
        .pointer("/result/pane/workspace_id")
        .and_then(Value::as_str);
    Ok((workspace.unwrap_or_default().to_string(), pane))
}

/// Extract the new pane's id from a `herdr pane split` answer (`result.pane.pane_id`).
pub(in crate::dispatch) fn herdr_split_pane_id(value: &Value) -> Option<String> {
    value
        .pointer("/result/pane/pane_id")
        .and_then(Value::as_str)
        .filter(|pane_id| !pane_id.is_empty())
        .map(str::to_string)
}

/// `herdr pane process-info --pane <pane_id>`: returns `true` only when Herdr positively
/// confirms the pane holds a bare shell.
pub(super) fn herdr_pane_is_shell(program: &Path, pane_id: &str) -> bool {
    let Ok(output) = crate::process::output(
        Command::new(program).args(["pane", "process-info", "--pane", pane_id]),
        "herdr",
        HERDR_CALL_TIMEOUT,
    ) else {
        return false;
    };
    herdr_json(output).is_ok_and(|value| herdr_process_info_is_shell(&value))
}

/// `herdr agent get <pane_id>`: what runs in the pane.
pub(in crate::dispatch) fn herdr_pane_agent(
    program: &Path,
    pane_id: &str,
) -> Result<PaneAgent, String> {
    let output = crate::process::output(
        Command::new(program).args(["agent", "get", pane_id]),
        "herdr",
        HERDR_CALL_TIMEOUT,
    )?;
    pane_agent_outcome(output.status.success(), &output.stdout, &output.stderr)
}

/// `herdr pane get <pane_id>`, as Herdr answers it.
fn herdr_pane_get_output(program: &Path, pane_id: &str) -> Result<Output, String> {
    crate::process::output(
        Command::new(program).args(["pane", "get", pane_id]),
        "herdr",
        HERDR_CALL_TIMEOUT,
    )
}

/// The label and working directory of the pane `pane_id`.
pub(super) fn herdr_pane_anchor(program: &Path, pane_id: &str) -> Result<PaneAnchor, String> {
    let output = herdr_pane_get_output(program, pane_id)?;
    herdr_json(output).map(|value| pane_anchor_of(&value))
}

/// The pane `pane_id`, wherever it is. Only Herdr's own [`PANE_NOT_FOUND`] is `None`: after any other
/// failure the pane may still be open.
pub(in crate::dispatch) fn herdr_pane_get(
    program: &Path,
    pane_id: &str,
) -> Result<Option<Value>, String> {
    let output = herdr_pane_get_output(program, pane_id)?;
    if herdr_refused_with(&output, PANE_NOT_FOUND) {
        return Ok(None);
    }
    let pane = herdr_json(output)?.pointer("/result/pane").cloned();
    let pane = pane.filter(Value::is_object);
    pane.map(Some).ok_or("herdr described no pane".into())
}

/// `herdr pane close <pane_id>`.
pub(in crate::dispatch) fn herdr_close_pane(program: &Path, pane_id: &str) -> Result<(), String> {
    let output = crate::process::output(
        Command::new(program).args(["pane", "close", pane_id]),
        "herdr",
        HERDR_CALL_TIMEOUT,
    )?;
    herdr_json(output).map(drop)
}

/// How long a pane label waits on Herdr before giving up: it is best effort.
pub(in crate::dispatch) const HERDR_LABEL_TIMEOUT: Duration = Duration::from_secs(5);

/// How long any other Herdr query or pane command may take. A server that cannot answer in
/// this long fails the call instead of freezing tsk.
pub const HERDR_CALL_TIMEOUT: Duration = Duration::from_secs(15);

/// Herdr's worktree create, open and remove run Git checkouts and deletes underneath. The
/// bound is generous: a kill mid-checkout leaves half a worktree behind.
pub(crate) const HERDR_WORKTREE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// `herdr pane rename <pane> <label>`, bounded by `left`.
pub(in crate::dispatch) fn herdr_label_pane(
    pane_id: &str,
    label: &str,
    left: Duration,
) -> Result<(), String> {
    herdr_label_pane_with(Path::new("herdr"), pane_id, label, left)
}

/// `herdr pane rename <pane> <label>` using `program`, bounded by `left`.
pub(in crate::dispatch) fn herdr_label_pane_with(
    program: &Path,
    pane_id: &str,
    label: &str,
    left: Duration,
) -> Result<(), String> {
    let mut rename = Command::new(program);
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

/// Bring `pane`, which holds an agent, into view. `agent focus` moves Herdr's own focus and not the
/// clients attached to it, as of 0.9.0: `tab focus` is the call that takes them along, also to
/// another workspace.
pub(super) fn herdr_focus_agent(program: &Path, pane: &str) -> Result<(), String> {
    let call = |args: &[&str]| {
        let mut command = Command::new(program);
        command.args(args);
        herdr_json(crate::process::output(
            &mut command,
            "herdr",
            HERDR_CALL_TIMEOUT,
        )?)
    };
    let found = call(&["pane", "get", pane])?;
    let tab = found
        .pointer("/result/pane/tab_id")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("herdr gave no tab for pane {pane}"))?;
    call(&["tab", "focus", tab])?;
    call(&["agent", "focus", pane]).map(|_| ())
}

/// Classify `herdr agent rename`: a name another agent holds (`agent_name_taken`) or no agent
/// in the pane (`agent_not_found`) is a refusal; anything else is a Herdr failure.
pub(in crate::dispatch) fn rename_outcome(success: bool, stderr: &[u8]) -> Result<(), RenameError> {
    if success {
        return Ok(());
    }
    match herdr_error_code(stderr).as_deref() {
        Some("agent_name_taken" | AGENT_NOT_FOUND) => {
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
        if herdr_error_code(stderr).as_deref() == Some(AGENT_NOT_FOUND) {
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
