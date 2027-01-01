//! Rex calls behind the dispatch host (T411 spike).
//!
//! One Rex tab (window) per dispatched task, in the session tsk was run from. tsk creates the
//! worktree with `git worktree add` under the dispatch worktree root (`host::worktree_root`,
//! shared with Herdr), then `session.new_window` opens the tab with one block whose command is
//! the launcher, so no task text and no `env` value ever passes through a shell Rex typed into.
//! The tab and the block are both labelled with the agent name (`t<n>-<profile>`); the record
//! keeps `<session>/<window>`. A record from before tabs keeps a bare session id: the whole
//! session is the agent's, as it was then, and only such a record ever closes a session.
//!
//! A tab moved to another session (`rex window move --to`) keeps its window and block ids, so
//! every lookup of a recorded tab goes through [`locate_window`]: the recorded session first,
//! then a server-wide lookup by window id. The record itself keeps the session it was opened
//! in. Only a readable answer that no session holds the tab reads as gone.
//!
//! Liveness reads the agent's block in the tab, matched by label pattern, never by tab label.
//! A missing session, tab, or block is gone. Otherwise the agent's own report
//! (`program_status`, OSC 7501) decides, cross-checked against the foreground process, because
//! a report outlives the process that sent it; with no current report the foreground process
//! alone decides. A shell in the foreground is gone: after a Rex server restart every terminal
//! comes back as a fresh shell with the agent gone.
//!
//! The agent's block stays open after its program exits (`exit.on_completion: false`), so an
//! agent that fails at once leaves its error on screen; with no process left it reads as gone.
//! A relaunch types the launch line into a block that holds a bare shell in the worktree (the
//! server-restart case). An exited agent's block is replaced by a new one in the same tab, so
//! the user's other blocks there are never touched. A closed agent block gets a new one in the
//! same tab when every block left there holds a bare shell or an exited program; any other
//! program there may be the agent under another label, so nothing launches. A closed tab gets
//! a new one in its session, and a closed session a new tab in the session tsk runs in.

use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use serde_json::{json, Value};

use super::{
    CreatedWorktree, FocusError, FoundAgent, OpenSessionError, PaneAgent, PaneFocus, PromptError,
    Reuse, ReviewPane, ReviewPaneState, RootPaneError,
};

/// Rex's exit status for a target that does not exist (`session target … not found`).
const REX_NOT_FOUND: i32 = 3;

/// Prefix of the provisional workspace id a Rex worktree carries until its tab exists.
pub(super) const PENDING_PREFIX: &str = "rex-pending:";

/// The provisional id of the worktree at `worktree`: the launch writes its launcher under it
/// before the tab exists, and cleanup finds that launcher again by it.
pub(super) fn pending_id(worktree: &Path) -> String {
    format!("{PENDING_PREFIX}{}", worktree.display())
}

/// Whether `id` has the shape of a Rex session id. The dispatch record's host decides which
/// host owns a dispatch; this only keeps text that is not a session id (which Rex could
/// resolve as a session label) out of a Rex target argument.
/// Whether `id` is a full Rex session id with something after `session:`, and no `/`.
fn is_full_session_id(id: &str) -> bool {
    id.strip_prefix("session:")
        .is_some_and(|rest| !rest.is_empty() && !rest.contains('/'))
}

fn is_session_id(id: &str) -> bool {
    id.starts_with("session:") || id.starts_with(PENDING_PREFIX)
}

/// What Rex reports about the agent in a dispatched block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RexAgent {
    /// The block, or its program, is gone, or only a shell is left in it.
    Gone,
    /// The agent's own report: `idle`, `working`, `done`, `blocked`, or `error`, with what a
    /// blocked agent waits for (`permission`, `question`, `auth`) when it said.
    Reported { state: String, kind: Option<String> },
    /// No current report, but a program other than a shell runs in the foreground.
    Running { process: String },
}

/// `git worktree add -b <branch> <path> <base>`, or `git worktree add <path> <branch>` when
/// the branch already exists (a relaunch after cleanup kept it), as Herdr's create does. The
/// workspace id is provisional until the tab opens; the root pane is unknown until then.
pub fn create_worktree(
    project: &Path,
    path: &Path,
    branch: &str,
    base: Option<&str>,
) -> Result<CreatedWorktree, String> {
    if path.symlink_metadata().is_ok() {
        return Err(format!("{} already exists", path.display()));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let existing = crate::git_base::git_process_output_timeout(
        project,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
        REX_CALL_TIMEOUT,
    )?;
    let mut command = crate::process::git_command(project);
    command.args(["worktree", "add"]);
    if existing.status.success() {
        command.arg(path).arg(branch);
    } else {
        command.args(["-b", branch]).arg(path);
        if let Some(base) = base {
            command.arg(base);
        }
    }
    let output = crate::process::output(&mut command, "git", super::HERDR_WORKTREE_TIMEOUT)?;
    if !output.status.success() {
        return Err(format!(
            "git worktree add failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(CreatedWorktree {
        path: path.to_path_buf(),
        branch: branch.to_string(),
        workspace_id: pending_id(path),
        root_pane_id: String::new(),
    })
}

/// The `session.new_window` request: a tab in `session`, labelled `label`, holding one
/// terminal block labelled `label` that runs `command` directly in `cwd` (`shell: none`; the
/// launcher re-runs itself in the login shell). It does not take focus from the pane tsk runs
/// in. The block stays open after the command exits, so what an agent printed as it failed
/// stays readable until the tab is closed.
///
/// `path` goes in front of the block's PATH. Rex starts a block from the server's own minimal
/// environment, and a login shell reads only the profile, so a program the user put on PATH in
/// an interactive startup file (`~/.zshrc`) would not be found. The PATH tsk itself runs with
/// stands in for the pane shell a Herdr launch inherits.
pub fn window_request(
    session: &str,
    label: &str,
    cwd: &Path,
    command: &[String],
    path: &[String],
) -> Value {
    json!({
        "session_id": session,
        "window_label": label,
        "focus": false,
        "layout": agent_layout(label, cwd, command, path),
    })
}

/// The layout node of the agent's block, for a new tab or a block replacing an exited one:
/// `command` runs directly in `cwd` (see [`window_request`]).
fn agent_layout(label: &str, cwd: &Path, command: &[String], path: &[String]) -> Value {
    json!({"block": {
        "flavor": "com.superlogical.terminal.shell",
        "label": label,
        "options": {
            "shell": "none",
            "cwd": cwd.to_string_lossy(),
            "command": command,
            "path_prepend": path,
            "exit": {"on_completion": false},
        },
    }})
}

/// The `session.new_split` request that opens the agent's block beside `anchor`, without
/// taking focus from whatever the user is doing in that session.
pub fn replacement_request(
    session: &str,
    anchor: &str,
    label: &str,
    cwd: &Path,
    command: &[String],
    path: &[String],
) -> Value {
    json!({
        "session_id": session,
        "anchor_id": anchor,
        "direction": "horizontal",
        "side": "after",
        "focus": false,
        "layout": agent_layout(label, cwd, command, path),
    })
}

/// Label a dead agent block carries while its replacement opens: not an agent label, so two
/// blocks never both read as the task's agent.
const EXITED_LABEL: &str = "exited agent";

/// Replace the exited agent's block in `pane` (`<session>/<block>`) with a new block beside it,
/// in the same tab, running `command` in `cwd`, labelled `label`: the tab and every other
/// block stay. Returns the new pane id, and a note when the dead block could not be
/// closed (the new agent runs either way).
///
/// The dead block gives up the agent label first, so a later lookup can only find the new
/// block. If Rex fails to open the new block, the label goes back and nothing is closed. If
/// Rex succeeds but its answer names no block, a new agent may run: the dead block keeps its
/// non-agent label, nothing is closed, and the launch fails.
pub fn replace_block(
    program: &Path,
    pane: &str,
    label: &str,
    cwd: &Path,
    command: &[String],
) -> Result<(String, Option<String>), String> {
    let (session, block) = split_pane(pane)?;
    if !is_session_id(session) || session.starts_with(PENDING_PREFIX) {
        return Err(format!("{session} is not a Rex session"));
    }
    let old_label = rex_json(rex(program, &["block", "ls", "-s", session, "--json"])?)?
        .get("blocks")
        .and_then(Value::as_array)
        .and_then(|blocks| {
            blocks
                .iter()
                .find(|entry| entry.get("block_id").and_then(Value::as_str) == Some(block))
                .and_then(label_of)
                .map(str::to_string)
        })
        .ok_or_else(|| format!("rex block {pane} not found"))?;
    label_block(program, pane, EXITED_LABEL)?;
    let new_block = match open_beside(program, session, block, label, cwd, command) {
        Ok(block) => block,
        // Rex did not open the block: the dead block takes its label back, nothing closes.
        Err(Split::Refused(error)) => {
            let restored = label_block(program, pane, &old_label)
                .err()
                .map(|restore| format!("; could not label {pane} {old_label} again: {restore}"))
                .unwrap_or_default();
            return Err(format!("{error}{restored}"));
        }
        // Rex answered success, so a new agent block may run under the agent label even though
        // the answer does not say which: the dead block keeps its non-agent label, nothing
        // closes.
        Err(Split::Unreadable(error)) => return Err(error),
    };
    let close = json!({"session_id": session, "block_id": block}).to_string();
    let note = rex(program, &["api", "call", "block.close", &close])
        .and_then(rex_json)
        .err()
        .map(|error| format!("the exited agent's block {pane} stays open ({error})"));
    Ok((pane_id(session, &new_block), note))
}

/// Why [`open_beside`] has no new block to hand back.
enum Split {
    /// Rex did not open a block.
    Refused(String),
    /// Rex answered success without naming the block: one may run under the agent label.
    Unreadable(String),
}

/// Open the agent's block labelled `label` beside `anchor` in `session`, running `command` in
/// `cwd`: the new block id.
fn open_beside(
    program: &Path,
    session: &str,
    anchor: &str,
    label: &str,
    cwd: &Path,
    command: &[String],
) -> Result<String, Split> {
    let request =
        replacement_request(session, anchor, label, cwd, command, &inherited_path()).to_string();
    let output = match rex(program, &["api", "call", "session.new_split", &request]) {
        Ok(output) if output.status.success() => output,
        failed => {
            return Err(Split::Refused(
                failed.and_then(rex_json).err().unwrap_or_default(),
            ))
        }
    };
    rex_json(output)
        .ok()
        .and_then(|value| {
            value
                .pointer("/block_ids/0")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .ok_or_else(|| {
            Split::Unreadable(format!(
                "rex session.new_split gave no readable block in {session}; a new {label} block \
                 may have opened there, so check the session before relaunching"
            ))
        })
}

/// Open the agent's block labelled `label` in the session of `anchor` (`<session>/<block>`),
/// running `command` in `cwd`, after the agent's own block was closed: the new pane id. The
/// session and every block in it stay; nothing is relabelled or closed.
pub fn add_block(
    program: &Path,
    anchor: &str,
    label: &str,
    cwd: &Path,
    command: &[String],
) -> Result<String, String> {
    let (session, block) = split_pane(anchor)?;
    if !is_session_id(session) || session.starts_with(PENDING_PREFIX) {
        return Err(format!("{session} is not a Rex session"));
    }
    match open_beside(program, session, block, label, cwd, command) {
        Ok(new_block) => Ok(pane_id(session, &new_block)),
        Err(Split::Refused(error) | Split::Unreadable(error)) => Err(error),
    }
}

/// Close only `pane` (`<session>/<block>`), leaving its tab and other blocks untouched.
pub fn close_block(program: &Path, pane: &str) -> Result<(), String> {
    let (session, block) = split_pane(pane)?;
    if !is_session_id(session) || session.starts_with(PENDING_PREFIX) {
        return Err(format!("{session} is not a Rex session"));
    }
    let request = json!({"session_id": session, "block_id": block}).to_string();
    rex_json(rex(program, &["api", "call", "block.close", &request])?).map(drop)
}

/// Look up a reviewer block labelled exactly `label` in the recorded workspace `workspace_id`,
/// reporting whether it is busy, at a bare shell (with its cwd if known), or exited.
pub fn review_block(
    program: &Path,
    workspace_id: &str,
    label: &str,
) -> Result<Option<ReviewPane>, RootPaneError> {
    review_block_once(program, workspace_id, label, false)
}

/// [`review_block`]. A reviewer block found and then gone before its program is read may have
/// moved with its tab: look up the workspace again, once, and read it where it is.
fn review_block_once(
    program: &Path,
    workspace_id: &str,
    label: &str,
    again: bool,
) -> Result<Option<ReviewPane>, RootPaneError> {
    if workspace_id.starts_with(PENDING_PREFIX) {
        return Err(RootPaneError::WorkspaceGone(format!(
            "rex tab for {workspace_id} never opened"
        )));
    }
    let at = workspace(workspace_id)?;
    let (session, blocks) = workspace_blocks(program, at)
        .map_err(RootPaneError::Failed)?
        .ok_or_else(|| RootPaneError::WorkspaceGone(format!("rex {} not found", described(at))))?;
    let Some(entry) = blocks.iter().find(|block| label_of(block) == Some(label)) else {
        return Ok(None);
    };
    let Some(block_id) = entry.get("block_id").and_then(Value::as_str) else {
        return Err(RootPaneError::Failed(format!(
            "rex block ls gave no id for {label}"
        )));
    };
    let pane = pane_id(&session, block_id);
    let state = match pane_process(program, &pane)
        .and_then(|process| leftover_program(&process).map_err(RootPaneError::Failed))
    {
        Err(RootPaneError::WorkspaceGone(reason)) => {
            if !workspace_exists(program, workspace_id).map_err(RootPaneError::Failed)? {
                return Err(RootPaneError::WorkspaceGone(reason));
            }
            if again {
                return Err(RootPaneError::Failed(format!(
                    "rex {} {workspace_id} moved while tsk read it; try again",
                    noun(workspace_id)
                )));
            }
            return review_block_once(program, workspace_id, label, true);
        }
        Err(error) => return Err(error),
        Ok(program) => rex_review_pane_state(program, cfg!(windows)),
    };
    Ok(Some(ReviewPane {
        pane_id: pane,
        state,
    }))
}

/// Classify a Rex reviewer block's process report. On Windows, `leftover_program` cannot tell
/// a running `powershell.exe -File <launcher.ps1>` (after `Remove-Item $PSCommandPath`) from a
/// bare PowerShell prompt, so a `Shell` report stays [`ReviewPaneState::Unconfirmed`].
pub(in crate::dispatch) fn rex_review_pane_state(
    program: BlockProgram,
    windows: bool,
) -> ReviewPaneState {
    match program {
        BlockProgram::Busy { .. } => ReviewPaneState::Busy,
        BlockProgram::Exited => ReviewPaneState::Exited,
        BlockProgram::Shell { .. } if windows => ReviewPaneState::Unconfirmed,
        BlockProgram::Shell { cwd } => ReviewPaneState::Shell {
            cwd: cwd.map(std::path::PathBuf::from),
        },
    }
}

/// Open a reviewer block labelled `label` running `command` in `cwd`, beside the builder's
/// block (else the first block in that tab). Returns `WorkspaceGone` when the tab is closed
/// or empty.
pub fn open_review_block(
    program: &Path,
    workspace_id: &str,
    builder_agent: Option<&str>,
    label: &str,
    cwd: &Path,
    command: &[String],
) -> Result<String, RootPaneError> {
    if workspace_id.starts_with(PENDING_PREFIX) {
        return Err(RootPaneError::WorkspaceGone(format!(
            "rex tab for {workspace_id} never opened"
        )));
    }
    let at = workspace(workspace_id)?;
    let (session, blocks) = workspace_blocks(program, at)
        .map_err(RootPaneError::Failed)?
        .ok_or_else(|| RootPaneError::WorkspaceGone(format!("rex {} not found", described(at))))?;
    let anchor_entry = builder_agent
        .and_then(|agent| blocks.iter().find(|block| label_of(block) == Some(agent)))
        .or_else(|| {
            blocks
                .iter()
                .find(|block| label_of(block).is_some_and(is_agent_label))
        })
        .or_else(|| blocks.first())
        .ok_or_else(|| {
            RootPaneError::WorkspaceGone(format!(
                "rex {} {workspace_id} has no blocks",
                noun(workspace_id)
            ))
        })?;
    let anchor_block = anchor_entry
        .get("block_id")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            RootPaneError::Failed(format!("rex block ls gave no id in {workspace_id}"))
        })?;
    let anchor = pane_id(&session, anchor_block);
    add_block(program, &anchor, label, cwd, command).map_err(RootPaneError::Failed)
}

/// The PATH entries of this process, for [`window_request`].
pub fn inherited_path() -> Vec<String> {
    std::env::var_os("PATH")
        .map(|path| {
            std::env::split_paths(&path)
                .filter(|entry| !entry.as_os_str().is_empty())
                .map(|entry| entry.to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// Focus `pane` (`<session>/<block>`, as just found), which makes its tab the active one of its
/// session. When that is not the session tsk runs in, the Rex app that shows tsk is asked to show
/// it. Whatever the app does, the pane has the focus.
pub fn focus_block(program: &Path, here: &RexHere, pane: &str) -> Result<PaneFocus, String> {
    let (session, block) = split_pane(pane)?;
    if !is_full_session_id(session) {
        return Err(format!("{session} is not a Rex session"));
    }
    let request = json!({"session_id": session, "block_id": block}).to_string();
    rex_json(rex(
        program,
        &["api", "call", "session.focus_block", &request],
    )?)?;
    let Ok(here) = here_session(program, here) else {
        return Ok(PaneFocus::Unknown);
    };
    if here == session || select_session(program, &here, session, block) {
        return Ok(PaneFocus::Shown);
    }
    Ok(PaneFocus::OtherSession)
}

/// Ask the Rex app that holds the session `here` to show `session`, at the tab of `block`. False
/// when it did not, or when no single app is known to hold `here`.
fn select_session(program: &Path, here: &str, session: &str, block: &str) -> bool {
    let Some(client) = app_client(program, here) else {
        return false;
    };
    let blocks = session_blocks(program, session).ok().flatten();
    let window = blocks.iter().flatten().find_map(|entry| {
        let is_it = entry.get("block_id").and_then(Value::as_str) == Some(block);
        is_it.then(|| entry.get("window_id")?.as_str())?
    });
    let window = window.map(|window| format!("window_id={window}"));
    let session = format!("session_id={session}");
    let mut args = vec!["do", "session.select", session.as_str()];
    args.extend(window.as_deref());
    args.extend(["-C", client.as_str()]);
    rex(program, &args).is_ok_and(|output| output.status.success())
}

/// The one Rex app that holds `session` and has not lost its connection: Rex asks to take a
/// missing or unknown state as connected. It refuses an action without a client as soon as it
/// lists several, a stale one included.
fn app_client(program: &Path, session: &str) -> Option<String> {
    let listed = rex_json(rex(program, &["client", "ls", "--json"]).ok()?).ok()?;
    let mut apps = listed.get("clients")?.as_array()?.iter().filter(|client| {
        client.pointer("/info/kind").and_then(Value::as_str) == Some("app")
            && client.get("connection_state").and_then(Value::as_str) != Some("lost")
            && client
                .get("session_ids")
                .and_then(Value::as_array)
                .is_some_and(|held| held.iter().any(|id| id.as_str() == Some(session)))
    });
    let app = apps.next()?;
    if apps.next().is_some() {
        return None;
    }
    app.get("client_id")?.as_str().map(str::to_string)
}

/// The pane id tsk hands around for a Rex block: Rex addresses a block only within its
/// session, so both ride along as `<session>/<block>` (Rex ids hold no `/`).
pub fn pane_id(session: &str, block: &str) -> String {
    format!("{session}/{block}")
}

fn split_pane(pane: &str) -> Result<(&str, &str), String> {
    pane.split_once('/')
        .ok_or_else(|| format!("{pane} is not a Rex pane id"))
}

/// Open the task's tab in `session` with the agent's block: `(tab id, pane id)`.
///
/// When Rex names the tab but no block, the tab is closed again (wherever it moved), or the
/// agent runs in a worktree the failed launch is about to remove. A tab that will not close is
/// [`OpenSessionError::Uncertain`], so the worktree stays for whatever runs in it. When Rex answers success but names no tab,
/// or does not answer in time, nothing can be closed: the outcome is
/// [`OpenSessionError::Uncertain`], and the worktree stays for the agent that may run there.
pub fn open_tab(
    program: &Path,
    session: &str,
    label: &str,
    cwd: &Path,
    command: &[String],
) -> Result<(String, String), OpenSessionError> {
    open_tab_within(program, session, label, cwd, command, REX_CALL_TIMEOUT)
}

/// [`open_tab`], waiting `timeout` for Rex's answer.
pub(super) fn open_tab_within(
    program: &Path,
    session: &str,
    label: &str,
    cwd: &Path,
    command: &[String],
    timeout: Duration,
) -> Result<(String, String), OpenSessionError> {
    if !session.starts_with("session:") || session.contains('/') {
        return Err(format!("{session} is not a Rex session").into());
    }
    let request = window_request(session, label, cwd, command, &inherited_path()).to_string();
    let args = ["api", "call", "session.new_window", &request];
    let output = crate::process::output(Command::new(program).args(args), "rex", timeout);
    // Rex has the request, and may open the tab after tsk stopped waiting for it.
    let output = output.map_err(|error| match super::launch::timed_out(&error) {
        true => OpenSessionError::Uncertain(format!(
            "{error}; a {label} tab may still open in {session}, so check the session before \
             dispatching again"
        )),
        false => OpenSessionError::Failed(error),
    })?;
    if !output.status.success() {
        return Err(rex_failure(&output).into());
    }
    let window = rex_json(output).ok().and_then(|value| {
        let window = value.get("window_id").and_then(Value::as_str)?.to_string();
        Some((window, value))
    });
    let Some((window, value)) = window else {
        return Err(OpenSessionError::Uncertain(format!(
            "rex session.new_window gave no readable tab in {session}; a {label} tab may have \
             opened there, so check the session before dispatching again"
        )));
    };
    let window = window.as_str();
    let tab = tab_id(session, window);
    let Some(block) = value.pointer("/block_ids/0").and_then(Value::as_str) else {
        return Err(match close_tab(program, session, window) {
            Ok(()) => OpenSessionError::Failed(format!(
                "rex session.new_window returned no block for {tab}"
            )),
            Err(error) => OpenSessionError::Uncertain(format!(
                "rex session.new_window returned no block for {tab}, and it could not be closed \
                 ({error}); the worktree stays for anything running there"
            )),
        });
    };
    Ok((tab, pane_id(session, block)))
}

/// Where in Rex tsk runs: the terminal block (`REX_BLOCK`, which Rex 1.0.1 sets) and the
/// session (`REX_SESSION`, which Rex 1.0.1 does not set). Both may be set; the block decides, since
/// a tab moved to another session keeps its blocks but not a `REX_SESSION` read before.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RexHere {
    pub block: Option<String>,
    pub session: Option<String>,
}

/// The session a new tab opens in, for a relaunch after the recorded tab `near` closed: its
/// recorded session while that is still open, else the session tsk runs in
/// ([`here_session`]). A recorded tab still open anywhere with a block in it refuses: its agent
/// may run there, so no second tab opens on the same worktree. One with no block left opens
/// the new tab beside it. A record from before tabs owned its whole session, so its relaunch
/// opens where tsk runs.
pub fn tab_session(program: &Path, near: Option<&str>, here: &RexHere) -> Result<String, String> {
    let recorded = near
        .and_then(|near| workspace(near).ok())
        .filter(|at| at.window.is_some());
    if let Some(at) = recorded {
        if let Some((open, blocks)) = workspace_blocks(program, at)? {
            if blocks.is_empty() {
                return Ok(open);
            }
            return Err(format!(
                "rex {} is still open in {open}; tsk opens no second tab on its worktree",
                described(at)
            ));
        }
        if session_windows(program, at.session)?.is_some() {
            return Ok(at.session.to_string());
        }
    }
    here_session(program, here)
}

/// The session tsk runs in: the one holding `REX_BLOCK` now, else `REX_SESSION`. A block Rex
/// no longer has refuses rather than falling back to `REX_SESSION`, which may be stale.
pub fn here_session(program: &Path, here: &RexHere) -> Result<String, String> {
    let set = |value: &Option<String>| {
        value
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .map(str::to_string)
    };
    if let Some(block) = set(&here.block) {
        return block_session(program, &block)?.ok_or_else(|| {
            format!(
                "the Rex block tsk runs in ({block}) is no longer open: run tsk in an open Rex \
                 pane"
            )
        });
    }
    set(&here.session).ok_or_else(|| {
        "no Rex session to open the tab in: open one, or run tsk in a Rex pane".to_string()
    })
}

/// The recorded id of the tab `window` in `session`: `<session>/<window>`.
pub fn tab_id(session: &str, window: &str) -> String {
    format!("{session}/{window}")
}

/// A recorded Rex workspace: the agent's tab, or (a record from before tabs) a whole session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Workspace<'a> {
    pub session: &'a str,
    /// `None` for a record from before tabs: the whole session is the agent's.
    pub window: Option<&'a str>,
}

/// Parse a recorded workspace id, `<session>/<window>` or a bare `<session>`. Anything else
/// (text Rex could resolve as a label, a pane id) is refused.
pub fn workspace(id: &str) -> Result<Workspace<'_>, String> {
    let refused = || format!("{id} is not a Rex session or tab");
    if !id.starts_with("session:") {
        return Err(refused());
    }
    match id.split_once('/') {
        None => Ok(Workspace {
            session: id,
            window: None,
        }),
        Some((session, window)) if window.starts_with("window:") && !window.contains('/') => {
            Ok(Workspace {
                session,
                window: Some(window),
            })
        }
        Some(_) => Err(refused()),
    }
}

/// The ids of `session`'s windows, `None` when the session is gone. An answer that does not
/// list them is an error, never an empty list: a tab read as gone gets a second agent.
fn session_windows(program: &Path, session: &str) -> Result<Option<Vec<String>>, String> {
    let output = rex(program, &["window", "ls", "-s", session, "--json"])?;
    if not_found(&output) {
        return Ok(None);
    }
    let unreadable = || format!("rex window ls gave no readable windows for {session}");
    rex_json(output)?
        .get("windows")
        .and_then(Value::as_array)
        .ok_or_else(unreadable)?
        .iter()
        .map(|window| {
            window
                .get("window_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(unreadable)
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

/// The session that holds the recorded tab `window` now: `session`, where it was opened, while
/// it is still there, else wherever Rex finds it ([`window_session`]). `None` only when a
/// readable answer says no session holds it.
pub fn locate_window(
    program: &Path,
    session: &str,
    window: &str,
) -> Result<Option<String>, String> {
    if session_windows(program, session)?
        .is_some_and(|windows| windows.iter().any(|id| id == window))
    {
        return Ok(Some(session.to_string()));
    }
    window_session(program, window)
}

/// The session holding `window` anywhere on the server, `None` when Rex answers that none
/// does. Any other answer is an error, never `None`: a tab read as gone gets a second agent,
/// or its worktree removed under a running agent.
fn window_session(program: &Path, window: &str) -> Result<Option<String>, String> {
    let Some(target) = resolve(program, "window", window)? else {
        return Ok(None);
    };
    let unreadable = || format!("rex target.resolve gave no readable session for {window}");
    if target.get("window_id").and_then(Value::as_str) != Some(window) {
        return Err(unreadable());
    }
    target
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|session| is_full_session_id(session))
        .map(|session| Some(session.to_string()))
        .ok_or_else(unreadable)
}

/// The session holding the terminal block `block`, `None` when Rex answers it is not open.
fn block_session(program: &Path, block: &str) -> Result<Option<String>, String> {
    let Some(target) = resolve(program, "block", block)? else {
        return Ok(None);
    };
    let unreadable = || format!("rex target.resolve gave no readable session for {block}");
    if target.get("block_id").and_then(Value::as_str) != Some(block) {
        return Err(unreadable());
    }
    target
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|session| is_full_session_id(session))
        .map(|session| Some(session.to_string()))
        .ok_or_else(unreadable)
}

/// Ask Rex for the one `kind` (`window` or `block`) with the full id `id`, in every session:
/// its target, or `None` when Rex answers there is none. The call carries no caller context
/// and runs without `REX_BLOCK` and `REX_SESSION`, so it never narrows to the session tsk runs
/// in. A Rex without `target.resolve` is asked session by session.
fn resolve(program: &Path, kind: &str, id: &str) -> Result<Option<Value>, String> {
    let request = json!({"kinds": [kind], "queries": [id]}).to_string();
    let output = rex_unscoped(program, &["api", "call", "target.resolve", &request])?;
    if method_missing(&output) {
        return resolve_by_listing(program, kind, id);
    }
    let unreadable = || format!("rex target.resolve gave no single answer for {id}");
    let value = rex_json(output)?;
    let result = match value.get("results").and_then(Value::as_array) {
        Some(results) if results.len() == 1 => &results[0],
        _ => return Err(unreadable()),
    };
    // Rex echoes each query: an answer about anything else says nothing about `id`.
    if result.get("query").and_then(Value::as_str) != Some(id) {
        return Err(unreadable());
    }
    match result.get("status").and_then(Value::as_str) {
        Some("not_found") => Ok(None),
        Some("resolved") => result
            .get("target")
            .filter(|target| target.get("kind").and_then(Value::as_str) == Some(kind))
            .cloned()
            .map(Some)
            .ok_or_else(unreadable),
        // `ambiguous`, or a status this tsk does not know: never read as none.
        _ => Err(unreadable()),
    }
}

/// The session a tab opens in for a tsk that runs in none: the first Rex lists, `None` when none
/// is open.
pub fn any_session(program: &Path) -> Result<Option<String>, String> {
    session_ids(program).map(|sessions| sessions.into_iter().next())
}

/// Every open session's id.
fn session_ids(program: &Path) -> Result<Vec<String>, String> {
    let unreadable = || "rex session ls gave no readable sessions".to_string();
    rex_json(rex(program, &["session", "ls", "--json"])?)?
        .get("sessions")
        .and_then(Value::as_array)
        .ok_or_else(unreadable)?
        .iter()
        .map(|session| {
            session
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(unreadable)
        })
        .collect()
}

/// [`resolve`] on a Rex without `target.resolve`: every session's windows (or blocks) are
/// listed. A session that closes meanwhile is skipped.
fn resolve_by_listing(program: &Path, kind: &str, id: &str) -> Result<Option<Value>, String> {
    let mut found = Vec::new();
    for session in session_ids(program)? {
        let held = if kind == "window" {
            session_windows(program, &session)?
                .is_some_and(|windows| windows.iter().any(|window| window == id))
        } else {
            session_blocks(program, &session)?.is_some_and(|blocks| {
                blocks
                    .iter()
                    .any(|block| block.get("block_id").and_then(Value::as_str) == Some(id))
            })
        };
        if held {
            found.push(json!({"kind": kind, "session_id": session, format!("{kind}_id"): id}));
        }
    }
    match found.len() {
        0 => Ok(None),
        1 => Ok(found.pop()),
        _ => Err(format!("rex lists {id} in more than one session")),
    }
}

/// The blocks of the recorded workspace, with the session that holds them now: the tab's own
/// (wherever it moved), or a legacy record's whole session. `None` when the session or the tab
/// is gone. A tab that moves while its blocks are read is looked up again, once.
fn workspace_blocks(program: &Path, at: Workspace) -> Result<Option<(String, Vec<Value>)>, String> {
    let Some(window) = at.window else {
        return Ok(
            session_blocks(program, at.session)?.map(|blocks| (at.session.to_string(), blocks))
        );
    };
    for _ in 0..2 {
        let Some(session) = locate_window(program, at.session, window)? else {
            return Ok(None);
        };
        let Some(blocks) = session_blocks(program, &session)? else {
            continue;
        };
        // A block that names no tab may be the agent's: dropping it reads the tab as empty.
        if blocks
            .iter()
            .any(|block| block.get("window_id").and_then(Value::as_str).is_none())
        {
            return Err(format!(
                "rex block ls gave no readable tab for a block in {session}"
            ));
        }
        let ours: Vec<Value> = blocks
            .into_iter()
            .filter(|block| block.get("window_id").and_then(Value::as_str) == Some(window))
            .collect();
        // No block in the tab: it may have moved between the two reads.
        if !ours.is_empty()
            || session_windows(program, &session)?
                .is_some_and(|windows| windows.iter().any(|id| id == window))
        {
            return Ok(Some((session, ours)));
        }
    }
    Err(format!(
        "rex tab {} moved while tsk read it; try again",
        tab_id(at.session, window)
    ))
}

/// The session's blocks, `None` when the session is gone. An answer that does not list them,
/// or lists one without its id, is an error, never an empty session: a session read as empty
/// gets a second agent.
fn session_blocks(program: &Path, session: &str) -> Result<Option<Vec<Value>>, String> {
    let output = rex(program, &["block", "ls", "-s", session, "--json"])?;
    if not_found(&output) {
        return Ok(None);
    }
    let unreadable = || format!("rex block ls gave no readable blocks for {session}");
    let blocks = rex_json(output)?
        .get("blocks")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(unreadable)?;
    if blocks
        .iter()
        .any(|block| block.get("block_id").and_then(Value::as_str).is_none())
    {
        return Err(unreadable());
    }
    Ok(Some(blocks))
}

fn label_of(block: &Value) -> Option<&str> {
    block.get("label").and_then(Value::as_str)
}

/// The dispatched agent's pane in the recorded tab (or legacy session) `workspace_id`. With `agent` (`t<n>-<assignee>`), the block
/// labelled exactly that, else one labelled for the same task under an earlier assignee
/// (`t<n>-…`, a reassigned task); without it, any `t<n>-<profile>` block. Another task's
/// block is never this task's agent.
///
/// The agent is gone, [`RootPaneError::WorkspaceGone`], when the session or tab is gone or
/// never opened, or when it is open with no such block and nothing in it could be the agent:
/// every block holds a bare shell or an exited program, or there is no block at all. A block running
/// anything else may be the agent under another label: [`RootPaneError::Failed`], naming it, so
/// nothing launches beside an agent that may still run there.
pub fn agent_block(
    program: &Path,
    workspace_id: &str,
    agent: Option<&str>,
) -> Result<String, RootPaneError> {
    if let Some(pane) = find_agent_block(program, workspace_id, agent)? {
        return Ok(pane);
    }
    Err(no_agent_block(program, workspace_id, agent)?)
}

/// The tabs holding a block labelled `label`, in any session.
pub fn labelled_tabs(program: &Path, label: &str) -> Result<Vec<String>, String> {
    let mut tabs: Vec<String> = Vec::new();
    for (tab, _) in labelled_blocks(program, label)? {
        if !tabs.contains(&tab) {
            tabs.push(tab);
        }
    }
    Ok(tabs)
}

/// The blocks labelled `label`, in any session, each as its tab and its pane.
fn labelled_blocks(program: &Path, label: &str) -> Result<Vec<(String, String)>, String> {
    let mut found = Vec::new();
    for session in session_ids(program)? {
        // A session that closes meanwhile is skipped.
        for block in session_blocks(program, &session)?.unwrap_or_default() {
            if label_of(&block) != Some(label) {
                continue;
            }
            let window = block.get("window_id").and_then(Value::as_str);
            let window = window.ok_or_else(|| {
                format!("rex block ls gave no readable tab for {label} in {session}")
            })?;
            let block = block
                .get("block_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            found.push((tab_id(&session, window), pane_id(&session, block)));
        }
    }
    Ok(found)
}

/// The tab a launch opened for `label` without learning its id: the one whose agent runs in the
/// launch's `worktree`. `None` when no agent of that name runs in a tab that was not there
/// `before`. Another board's task can have the same one, so when Rex shows no program of it in
/// the worktree, or shows several, it is nobody's to choose.
pub fn opened_tab(
    program: &Path,
    label: &str,
    worktree: &Path,
    before: &[String],
) -> Result<Option<String>, String> {
    // A tab keeps its window id when it moves to another session.
    let window = |tab: &str| tab.rsplit('/').next().map(str::to_string);
    let (mut ours, mut unknown): (Vec<String>, Vec<String>) = Default::default();
    for (tab, pane) in labelled_blocks(program, label)? {
        if before.iter().any(|old| window(old) == window(&tab)) {
            continue;
        }
        let process = match pane_process(program, &pane) {
            Ok(process) => process,
            Err(RootPaneError::WorkspaceGone(_)) => continue,
            Err(RootPaneError::Failed(reason)) => return Err(reason),
        };
        if foreground(&process)?.is_none() {
            continue;
        }
        let tabs = match runs_in(&process, worktree) {
            true => &mut ours,
            false => &mut unknown,
        };
        if !tabs.contains(&tab) {
            tabs.push(tab);
        }
    }
    match (ours.len(), unknown.is_empty()) {
        (1, _) => Ok(ours.pop()),
        (0, true) => Ok(None),
        _ => {
            ours.append(&mut unknown);
            Err(format!(
                "tsk cannot tell whether the interrupted launch opened the rex tab labelled \
                 {label} ({}); close it if it did, and try again once it is closed",
                ours.join(", ")
            ))
        }
    }
}

/// Whether a program of a `process` result runs in `worktree`, as far as Rex says where.
fn runs_in(process: &Value, worktree: &Path) -> bool {
    let ancestors = process.get("ancestors").and_then(Value::as_array);
    ["foreground", "child"]
        .iter()
        .filter_map(|entry| process.get(entry))
        .chain(ancestors.into_iter().flatten())
        .filter_map(|entry| entry.get("cwd")?.as_str())
        .any(|cwd| super::reply::path_within(Path::new(cwd), worktree))
}

/// [`agent_block`], then [`pane_agent`] on the block it found, reading the block's label and
/// session from the listing that found it instead of listing the session's blocks again.
pub fn find_agent(
    program: &Path,
    workspace_id: &str,
    agent: Option<&str>,
) -> Result<FoundAgent, RootPaneError> {
    let Some(found) = find_agent_entry(program, workspace_id, agent)? else {
        return Err(no_agent_block(program, workspace_id, agent)?);
    };
    read_entry(program, found)
}

fn read_entry(program: &Path, found: AgentEntry) -> Result<FoundAgent, RootPaneError> {
    let (read, label) = block_agent(program, &found.session, &found.block, found.label)
        .map_err(RootPaneError::Failed)?;
    Ok(FoundAgent {
        pane: pane_id(&found.session, &found.block),
        label: label.clone(),
        agent: seam_agent(read, label),
    })
}

/// [`find_agent`] for going to its pane: a block that may be the agent under another label is
/// [`FocusError::Unconfirmed`], since [`find_agent`] tells how to relaunch.
pub fn agent_to_focus(
    program: &Path,
    workspace_id: &str,
    agent: &str,
) -> Result<FoundAgent, FocusError> {
    if let Some(found) = find_agent_entry(program, workspace_id, Some(agent))? {
        return Ok(read_entry(program, found)?);
    }
    let at = workspace(workspace_id).map_err(FocusError::Host)?;
    match without_agent(program, at)? {
        Leftover::Empty | Leftover::Idle { .. } => Err(FocusError::AgentGone),
        Leftover::Busy { block, process } => Err(FocusError::Unconfirmed(format!(
            "pane {block} runs {process}"
        ))),
    }
}

/// Why [`agent_block`] found no agent block in an open `workspace_id`: its agent is gone
/// ([`RootPaneError::WorkspaceGone`]), or another block may be it under another label.
fn no_agent_block(
    program: &Path,
    workspace_id: &str,
    agent: Option<&str>,
) -> Result<RootPaneError, RootPaneError> {
    match without_agent(program, workspace(workspace_id)?)? {
        Leftover::Empty | Leftover::Idle { .. } => Ok(RootPaneError::WorkspaceGone(format!(
            "rex {} {workspace_id} has no {} block and nothing else runs there",
            noun(workspace_id),
            agent.unwrap_or("agent")
        ))),
        Leftover::Busy { block, process } => Ok(busy_block(workspace_id, agent, &block, &process)),
    }
}

/// What a recorded workspace id names: `tab`, or `session` for a record from before tabs.
fn noun(workspace_id: &str) -> &'static str {
    if workspace_id.contains('/') {
        "tab"
    } else {
        "session"
    }
}

/// What an open tab (or legacy session) holds once its agent block is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Leftover {
    /// No block at all.
    Empty,
    /// Every block holds a bare shell or an exited program; `anchor` is the first one's pane.
    Idle { anchor: String },
    /// `block` (its label, else its id) runs `process`, which may be the agent renamed.
    Busy { block: String, process: String },
}

/// Ask every block of the tab (or legacy session) `at` what it runs, for one with no agent
/// block. A block that closes meanwhile is skipped; a tab that closes meanwhile is gone. A
/// block Rex cannot answer for refuses: it may be the agent.
fn without_agent(program: &Path, at: Workspace) -> Result<Leftover, RootPaneError> {
    let (session, blocks) = workspace_blocks(program, at)
        .map_err(RootPaneError::Failed)?
        .ok_or_else(|| RootPaneError::WorkspaceGone(format!("rex {} not found", described(at))))?;
    let session = session.as_str();
    let mut anchor = None;
    for entry in &blocks {
        let Some(block) = entry.get("block_id").and_then(Value::as_str) else {
            continue;
        };
        let pane = pane_id(session, block);
        if label_of(entry).is_some_and(super::review::is_review_label) {
            anchor.get_or_insert(pane);
            continue;
        }
        match pane_process(program, &pane)
            .and_then(|process| leftover_program(&process).map_err(RootPaneError::Failed))
        {
            Ok(BlockProgram::Shell { .. } | BlockProgram::Exited) => {
                anchor.get_or_insert(pane);
            }
            Ok(BlockProgram::Busy { process }) => {
                return Ok(Leftover::Busy {
                    block: label_of(entry)
                        .filter(|label| !label.is_empty())
                        .unwrap_or(block)
                        .to_string(),
                    process,
                })
            }
            Err(RootPaneError::WorkspaceGone(_)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(anchor.map_or(Leftover::Empty, |anchor| Leftover::Idle { anchor }))
}

/// `rex tab <id>`, or `rex session <id>` for a record from before tabs.
fn described(at: Workspace) -> String {
    match at.window {
        Some(window) => format!("tab {}", tab_id(at.session, window)),
        None => format!("session {}", at.session),
    }
}

/// Why nothing launches in `workspace_id`: its agent block is gone, but `block` runs `process`.
fn busy_block(
    workspace_id: &str,
    agent: Option<&str>,
    block: &str,
    process: &str,
) -> RootPaneError {
    let whose = agent.map_or_else(|| "an agent".to_string(), |agent| format!("{agent}'s"));
    RootPaneError::Failed(format!(
        "rex {} {workspace_id} has no block labelled as {whose}, and its block {block} runs \
         {process}, which may be the agent under another label; quit it or close that block to \
         relaunch",
        noun(workspace_id)
    ))
}

/// [`agent_block`], with `None` for an open session that has no such block.
fn find_agent_block(
    program: &Path,
    workspace_id: &str,
    agent: Option<&str>,
) -> Result<Option<String>, RootPaneError> {
    Ok(find_agent_entry(program, workspace_id, agent)?
        .map(|found| pane_id(&found.session, &found.block)))
}

/// An agent block as the listing that found it gives it.
struct AgentEntry {
    /// The session holding the block now.
    session: String,
    block: String,
    label: Option<String>,
}

/// [`find_agent_block`], with the block's session and label.
fn find_agent_entry(
    program: &Path,
    workspace_id: &str,
    agent: Option<&str>,
) -> Result<Option<AgentEntry>, RootPaneError> {
    if workspace_id.starts_with(PENDING_PREFIX) {
        return Err(RootPaneError::WorkspaceGone(format!(
            "rex tab for {workspace_id} never opened"
        )));
    }
    // Not a session or tab id: a lookup by that text could match a Rex label.
    let at = workspace(workspace_id)?;
    let (session, blocks) = workspace_blocks(program, at)
        .map_err(RootPaneError::Failed)?
        .ok_or_else(|| RootPaneError::WorkspaceGone(format!("rex {} not found", described(at))))?;
    let labelled = |wanted: &dyn Fn(&str) -> bool| {
        let entry = blocks
            .iter()
            .find(|block| label_of(block).is_some_and(wanted))?;
        Some(AgentEntry {
            session: session.clone(),
            block: entry.get("block_id").and_then(Value::as_str)?.to_string(),
            label: label_of(entry).map(str::to_string),
        })
    };
    let found = match agent {
        Some(agent) => {
            let task = agent.split_once('-').map(|(task, _)| format!("{task}-"));
            labelled(&|label| label == agent).or_else(|| {
                labelled(&|label| {
                    is_agent_label(label)
                        && task.as_deref().is_some_and(|task| label.starts_with(task))
                })
            })
        }
        None => labelled(&is_agent_label),
    };
    Ok(found)
}

/// `t<digits>-<profile>`: the label [`super::agent_name`] gives.
pub fn is_agent_label(label: &str) -> bool {
    label
        .strip_prefix('t')
        .and_then(|rest| rest.split_once('-'))
        .is_some_and(|(number, profile)| {
            !number.is_empty()
                && number.bytes().all(|byte| byte.is_ascii_digit())
                && !profile.is_empty()
        })
}

/// Ask Rex about the agent in `pane` (`<session>/<block>`), with the block's label.
pub fn agent(program: &Path, pane: &str) -> Result<(RexAgent, Option<String>), String> {
    let (session, block) = split_pane(pane)?;
    if !is_session_id(session) {
        return Err(format!("{session} is not a Rex session"));
    }
    let Some(blocks) = session_blocks(program, session)? else {
        return Ok((RexAgent::Gone, None));
    };
    let Some(found) = blocks
        .iter()
        .find(|entry| entry.get("block_id").and_then(Value::as_str) == Some(block))
    else {
        return Ok((RexAgent::Gone, None));
    };
    block_agent(program, session, block, label_of(found).map(str::to_string))
}

/// [`agent`] for `block`, which a listing of `session` just showed labelled `label`.
fn block_agent(
    program: &Path,
    session: &str,
    block: &str,
    label: Option<String>,
) -> Result<(RexAgent, Option<String>), String> {
    if !is_session_id(session) {
        return Err(format!("{session} is not a Rex session"));
    }
    let status = rex(
        program,
        &[
            "block",
            "call",
            "-s",
            session,
            "-b",
            block,
            "program_status",
        ],
    )?;
    if not_found(&status) {
        return Ok((RexAgent::Gone, label));
    }
    let status = rex_json(status)?;
    let process = rex(
        program,
        &["block", "call", "-s", session, "-b", block, "process"],
    )?;
    if not_found(&process) {
        return Ok((RexAgent::Gone, label));
    }
    Ok((classify(&status, &rex_json(process)?)?, label))
}

/// [`agent`] as the dispatch seam reads it, named by the block's label.
pub fn pane_agent(program: &Path, pane: &str) -> Result<PaneAgent, String> {
    let (read, label) = agent(program, pane)?;
    Ok(seam_agent(read, label))
}

/// What the dispatch seam reads from an agent and its block's label.
fn seam_agent(read: RexAgent, label: Option<String>) -> PaneAgent {
    match read {
        RexAgent::Gone => PaneAgent::Absent,
        RexAgent::Reported { .. } | RexAgent::Running { .. } => PaneAgent::Present { name: label },
    }
}

/// The liveness rule, from `program_status` and `process` results. A `process` result that
/// names neither a program nor a last exit is an error: an agent read as gone gets a second one.
pub fn classify(status: &Value, process: &Value) -> Result<RexAgent, String> {
    let Some(foreground) = foreground(process)? else {
        return Ok(RexAgent::Gone);
    };
    let pid = foreground.get("pid").and_then(Value::as_i64);
    let name = foreground
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // A report counts only while the process that sent it is still the foreground one: the
    // system reuses pids, so the name is compared too.
    let current = status
        .get("records")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|record| {
            record.pointer("/owner/pid").and_then(Value::as_i64) == pid
                && record
                    .pointer("/owner/name")
                    .and_then(Value::as_str)
                    .is_some_and(|owner| same_process_name(owner, name))
        })
        // The root record (no id) is the program's own; a child record is one of its tasks.
        .min_by_key(|record| record.get("id").is_some());
    if let Some(record) = current {
        let state = record
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("idle")
            .to_string();
        let kind = record
            .get("kind")
            .and_then(Value::as_str)
            .map(str::to_string);
        return Ok(RexAgent::Reported { state, kind });
    }
    Ok(if is_shell(name) {
        match shell_owner(process, foreground) {
            Some(owner) => RexAgent::Running { process: owner },
            None => RexAgent::Gone,
        }
    } else {
        RexAgent::Running {
            process: name.to_string(),
        }
    })
}

fn entry_name(entry: &Value) -> String {
    entry
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Outermost first: Rex lists the foreground's ancestors inside the block, else its child.
fn chain_before_foreground<'a>(process: &'a Value, foreground: &Value) -> Vec<&'a Value> {
    let pid = |entry: &Value| entry.get("pid").and_then(Value::as_i64);
    let mut chain: Vec<&Value> = process
        .get("ancestors")
        .and_then(Value::as_array)
        .map(|ancestors| ancestors.iter().collect())
        .unwrap_or_default();
    if chain.is_empty() {
        if let Some(child) = process
            .get("child")
            .filter(|child| !child.is_null() && pid(child) != pid(foreground))
        {
            chain.push(child);
        }
    }
    chain
}

/// The outermost non-`login`, non-shell ancestor of a foreground shell, when an agent or
/// other program spawned that subshell.
fn shell_owner(process: &Value, foreground: &Value) -> Option<String> {
    chain_before_foreground(process, foreground)
        .into_iter()
        .find(|entry| entry_name(entry) != "login" && !is_shell(&entry_name(entry)))
        .map(entry_name)
}

/// The program a `process` result names in the foreground (else the block's own child), or
/// `None` when nothing runs and Rex reports the program's last exit. A result with neither
/// (`{}`, `null`) is an error: read as exited, it would launch a second agent beside one
/// that may still run.
fn foreground(process: &Value) -> Result<Option<&Value>, String> {
    let running = process
        .get("foreground")
        .filter(|value| !value.is_null())
        .or_else(|| process.get("child").filter(|value| !value.is_null()));
    if running.is_some() {
        return Ok(running);
    }
    if process.get("last_exit").is_some_and(|exit| !exit.is_null()) {
        return Ok(None);
    }
    Err("rex process gave no readable program or exit for the block".to_string())
}

fn same_process_name(reported: &str, foreground: &str) -> bool {
    if reported == foreground {
        return true;
    }
    reported.to_ascii_lowercase().ends_with(".exe") && reported.eq_ignore_ascii_case(foreground)
}

fn shell_basename(name: &str) -> String {
    let name = name.trim_start_matches('-');
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let name = name.to_ascii_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_string()
}

fn is_windows_shell(name: &str) -> bool {
    matches!(shell_basename(name).as_str(), "powershell" | "pwsh" | "cmd")
}

/// Whether the foreground program is a bare shell. `login` is not: Rex starts a block's
/// command under `/usr/bin/login`, which stays the foreground process group leader while the
/// agent runs as its child, so `login` in the foreground means the launch is still running.
pub(in crate::dispatch) fn is_shell(name: &str) -> bool {
    matches!(
        shell_basename(name).as_str(),
        "sh" | "bash"
            | "zsh"
            | "fish"
            | "nu"
            | "dash"
            | "ksh"
            | "tcsh"
            | "csh"
            | "powershell"
            | "pwsh"
            | "cmd"
    )
}

/// What a dispatched block holds right now, for a relaunch or a typed line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockProgram {
    /// A bare shell in the foreground, in `cwd` when Rex knows it.
    Shell { cwd: Option<String> },
    /// The block's program exited and nothing runs in it.
    Exited,
    /// Some other program runs in the foreground: the agent, or something it started.
    Busy { process: String },
}

/// The program in a `process` result; an error when it names neither a program nor a last
/// exit ([`foreground`]).
pub fn block_program(process: &Value) -> Result<BlockProgram, String> {
    let Some(foreground) = foreground(process)? else {
        return Ok(BlockProgram::Exited);
    };
    let name = foreground
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    Ok(if is_shell(name) {
        match shell_owner(process, foreground) {
            Some(owner) => BlockProgram::Busy { process: owner },
            None => BlockProgram::Shell {
                cwd: foreground
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            },
        }
    } else {
        BlockProgram::Busy {
            process: name.to_string(),
        }
    })
}

/// What runs in `pane` (`<session>/<block>`). A missing session or block is
/// [`RootPaneError::WorkspaceGone`].
pub fn pane_program(program: &Path, pane: &str) -> Result<BlockProgram, RootPaneError> {
    block_program(&pane_process(program, pane)?).map_err(RootPaneError::Failed)
}

/// The `process` result for `pane`. A missing session or block is
/// [`RootPaneError::WorkspaceGone`].
fn pane_process(program: &Path, pane: &str) -> Result<Value, RootPaneError> {
    let (session, block) = split_pane(pane)?;
    if !is_session_id(session) {
        return Err(RootPaneError::Failed(format!(
            "{session} is not a Rex session"
        )));
    }
    let process = rex(
        program,
        &["block", "call", "-s", session, "-b", block, "process"],
    )?;
    if not_found(&process) {
        return Err(RootPaneError::WorkspaceGone(format!(
            "rex block {pane} not found"
        )));
    }
    Ok(rex_json(process)?)
}

/// [`block_program`] for a block that is not labelled as the agent. On Unix, a shell in the
/// foreground counts as bare only when everything between the block and it is Rex's `login`
/// wrapper or another shell, and the outermost shell is the login shell `login` started
/// (`argv0` with a leading `-`; a shell Rex reports no `argv0` for is not known to be bare).
/// Windows shells never use a leading `-` in `argv0`, so any non-empty `argv0` counts when no
/// non-shell ancestor sits in `chain`. A shell an agent spawned has the agent among its
/// ancestors, and a Unix launcher's own shell before it starts the agent is not a login shell:
/// both are named instead.
pub fn leftover_program(process: &Value) -> Result<BlockProgram, String> {
    leftover_program_on(process, cfg!(windows))
}

fn leftover_program_on(process: &Value, windows: bool) -> Result<BlockProgram, String> {
    let program = block_program(process)?;
    let Some(foreground) = process.get("foreground").filter(|value| !value.is_null()) else {
        return Ok(program);
    };
    if !matches!(program, BlockProgram::Shell { .. }) {
        return Ok(program);
    }
    let chain = chain_before_foreground(process, foreground);
    let outer = chain
        .iter()
        .copied()
        .chain(std::iter::once(foreground))
        .find(|entry| is_shell(&entry_name(entry)))
        .unwrap_or(foreground);
    // No `argv0` says nothing about how the shell started: it may be the launcher's.
    // On Windows, shells (`powershell.exe`, `pwsh.exe`, `cmd.exe`) and `.exe` shells never
    // prefix `argv0` with `-`; on Unix, even `pwsh` keeps the strict leading-`-` rule.
    let outer_name = entry_name(outer);
    let argv0 = outer.get("argv0").and_then(Value::as_str);
    let bare = if windows
        && (is_windows_shell(&outer_name) || outer_name.to_ascii_lowercase().ends_with(".exe"))
    {
        argv0.is_some_and(|argv0| !argv0.trim().is_empty())
    } else {
        argv0.is_some_and(|argv0| argv0.starts_with('-'))
    };
    if !bare {
        return Ok(BlockProgram::Busy {
            process: outer_name,
        });
    }
    Ok(program)
}

fn same_worktree_dir(cwd: &str, worktree: &Path) -> bool {
    same_worktree_dir_on(cwd, worktree, cfg!(windows))
}

fn same_worktree_dir_on(cwd: &str, worktree: &Path, windows: bool) -> bool {
    super::review::same_worktree_dir_on(Path::new(cwd), worktree, windows)
}

/// Where a relaunch runs the agent in the recorded tab (or legacy session) `workspace_id`: its
/// agent block when it holds a bare shell in `worktree` (the agent is gone, as after a Rex
/// server restart), or a new block beside it when its program exited. With the agent block
/// closed, a new block opens in the tab when every other block there holds a bare shell or an
/// exited program; a tab with no block left, or a closed one, is gone. The tab and the user's
/// other blocks stay. Anything still running in the agent
/// block, a shell elsewhere, or any other block running something refuses: nothing launches
/// on a guess.
pub fn reusable_pane(
    program: &Path,
    workspace_id: &str,
    agent: Option<&str>,
    worktree: &Path,
) -> Result<Reuse, RootPaneError> {
    reusable_pane_once(program, workspace_id, agent, worktree, false)
}

/// [`reusable_pane`]. An agent block found and then gone before its program is read may have
/// moved with its tab: the tab is looked up again, once, and read again where it is. A tab that
/// keeps moving refuses; only a tab no session holds is gone.
fn reusable_pane_once(
    program: &Path,
    workspace_id: &str,
    agent: Option<&str>,
    worktree: &Path,
    again: bool,
) -> Result<Reuse, RootPaneError> {
    let Some(pane) = find_agent_block(program, workspace_id, agent)? else {
        return match without_agent(program, workspace(workspace_id)?)? {
            Leftover::Empty => Err(RootPaneError::WorkspaceGone(format!(
                "rex {} {workspace_id} has no blocks",
                noun(workspace_id)
            ))),
            Leftover::Idle { anchor } => Ok(Reuse::Add(anchor)),
            Leftover::Busy { block, process } => {
                Err(busy_block(workspace_id, agent, &block, &process))
            }
        };
    };
    let program_now = match pane_program(program, &pane) {
        Err(RootPaneError::WorkspaceGone(reason)) => {
            if !workspace_exists(program, workspace_id).map_err(RootPaneError::Failed)? {
                return Err(RootPaneError::WorkspaceGone(reason));
            }
            if again {
                return Err(RootPaneError::Failed(format!(
                    "rex {} {workspace_id} moved while tsk read it; try again",
                    noun(workspace_id)
                )));
            }
            return reusable_pane_once(program, workspace_id, agent, worktree, true);
        }
        other => other?,
    };
    match program_now {
        BlockProgram::Shell { cwd } => {
            let here = cwd
                .as_deref()
                .is_some_and(|cwd| same_worktree_dir(cwd, worktree));
            if here {
                Ok(Reuse::Type(pane))
            } else {
                Err(RootPaneError::Failed(format!(
                    "the shell in rex {} {workspace_id} is not in the worktree {}; close the \
                     {} to relaunch",
                    noun(workspace_id),
                    worktree.display(),
                    noun(workspace_id)
                )))
            }
        }
        BlockProgram::Exited => Ok(Reuse::Replace(pane)),
        // The foreground process is Rex's `login` wrapper while the agent runs: name the agent.
        BlockProgram::Busy { .. } => Err(RootPaneError::Failed(format!(
            "{} still runs in rex {} {workspace_id}",
            agent.unwrap_or("the agent"),
            noun(workspace_id)
        ))),
    }
}

/// Give the block in `pane` the label `label`.
pub fn label_block(program: &Path, pane: &str, label: &str) -> Result<(), String> {
    let (session, block) = split_pane(pane)?;
    let request = json!({"session_id": session, "block_id": block, "label": label}).to_string();
    rex_json(rex(
        program,
        &["api", "call", "session.set_block_label", &request],
    )?)
    .map(|_| ())
}

/// Type `line` and Enter into the bare shell in `pane`, checked again just before: a line typed
/// into anything else could reach a running program.
pub fn type_line(program: &Path, pane: &str, line: &str) -> Result<(), String> {
    match pane_program(program, pane).map_err(|error| error.to_string())? {
        BlockProgram::Shell { .. } => {}
        BlockProgram::Exited => return Err(format!("the shell in {pane} exited")),
        BlockProgram::Busy { process } => {
            return Err(format!("{process} runs in {pane}; nothing typed"))
        }
    }
    let (session, block) = split_pane(pane)?;
    let data = json!({"data": format!("{line}\r")}).to_string();
    rex_json(rex(
        program,
        &["block", "call", "-s", session, "-b", block, "write", &data],
    )?)
    .map(|_| ())
}

/// Submit `text` to the agent in `pane` as one message: a paste, then Enter. Only the block
/// still labelled `name` receives it, read in the same check as its status, right before the
/// send; and only an agent whose current report is not `blocked`. One with no report (at a
/// first-run dialog, or a program that never reports) is not typed into, since Enter could
/// answer a prompt nobody saw.
pub fn prompt(program: &Path, pane: &str, name: &str, text: &str) -> Result<(), PromptError> {
    let (found, label) = agent(program, pane).map_err(PromptError::Failed)?;
    if !matches!(found, RexAgent::Gone) && label.as_deref() != Some(name) {
        return Err(PromptError::NotInPane);
    }
    send_prompt(program, pane, found, text)
}

/// [`prompt`] as the one check before a reply's send: a gone agent is not in its pane, the
/// answer the separate liveness read before the send would give.
pub fn prompt_if_named(
    program: &Path,
    pane: &str,
    name: &str,
    text: &str,
) -> Result<(), PromptError> {
    let (found, label) = agent(program, pane).map_err(PromptError::Failed)?;
    if matches!(found, RexAgent::Gone) || label.as_deref() != Some(name) {
        return Err(PromptError::NotInPane);
    }
    send_prompt(program, pane, found, text)
}

/// Paste `text` and Enter into `pane`, whose agent [`agent`] just read as `found`, unless it
/// is gone, waits on a prompt, or has never reported.
fn send_prompt(program: &Path, pane: &str, found: RexAgent, text: &str) -> Result<(), PromptError> {
    match found {
        RexAgent::Gone => return Err(PromptError::Failed(format!("the agent in {pane} is gone"))),
        RexAgent::Reported { state, .. } if state == "blocked" => {
            return Err(PromptError::AgentBlocked)
        }
        RexAgent::Reported { .. } => {}
        RexAgent::Running { process } => {
            return Err(PromptError::Failed(format!(
                "{process} has not reported its status, so tsk cannot tell it is ready for input"
            )))
        }
    }
    let (session, block) = split_pane(pane).map_err(PromptError::Failed)?;
    let paste = json!({
        "session_id": session,
        "block_id": block,
        "event": {"type": "paste", "payload": {"text": text}},
    })
    .to_string();
    rex_json(rex(program, &["api", "call", "block.event", &paste]).map_err(PromptError::Failed)?)
        .map_err(PromptError::Failed)?;
    let enter = rex(program, &["send-key", "-s", session, "-b", block, "enter"])
        .map_err(PromptError::Failed)?;
    if enter.status.success() {
        Ok(())
    } else {
        Err(PromptError::Failed(rex_failure(&enter)))
    }
}

/// Whether the recorded tab (or legacy session) is still open. One that never opened is not.
pub fn workspace_exists(program: &Path, workspace_id: &str) -> Result<bool, String> {
    if workspace_id.starts_with(PENDING_PREFIX) {
        return Ok(false);
    }
    let at = workspace(workspace_id)?;
    match at.window {
        Some(window) => Ok(locate_window(program, at.session, window)?.is_some()),
        None => Ok(session_blocks(program, at.session)?.is_some()),
    }
}

/// Close the recorded workspace: the agent's tab, never the session around it. A record from
/// before tabs needs its task to tell its agent from other work ([`close_task_workspace`]), so
/// here it is refused. One already gone is closed.
pub fn close_workspace(program: &Path, workspace_id: &str) -> Result<(), String> {
    if workspace_id.starts_with(PENDING_PREFIX) {
        return Ok(());
    }
    let at = workspace(workspace_id)?;
    match at.window {
        Some(window) => close_tab(program, at.session, window),
        None => Err(format!(
            "rex session {} is a dispatch from before tabs; close it yourself if its work is done",
            at.session
        )),
    }
}

/// [`close_workspace`] for task `number`'s dispatch. A session a dispatch from before tabs
/// opened closes only while it is plainly that task's alone.
pub fn close_task_workspace(program: &Path, workspace_id: &str, number: u64) -> Result<(), String> {
    if workspace_id.starts_with(PENDING_PREFIX) {
        return Ok(());
    }
    let at = workspace(workspace_id)?;
    match at.window {
        Some(window) => close_tab(program, at.session, window),
        None => close_legacy_session(program, at.session, number),
    }
}

/// Close the session a dispatch from before tabs opened for task `number`, only when it holds
/// one tab, a block of that task's agent (`t<n>-…`), and no block labelled for another task.
/// Newer dispatches or the user may have opened other work there since, and closing the
/// session ends all of it, so anything else is refused for the user to close. Cleanup finishes
/// once the session is gone.
fn close_legacy_session(program: &Path, session: &str, number: u64) -> Result<(), String> {
    let Some(windows) = session_windows(program, session)? else {
        return Ok(());
    };
    let Some(blocks) = session_blocks(program, session)? else {
        return Ok(());
    };
    let ours = format!("t{number}-");
    let agents = blocks
        .iter()
        .filter_map(label_of)
        .filter(|label| is_agent_label(label));
    let (own, other) = agents.fold((0, 0), |(own, other), label| {
        if label.starts_with(&ours) {
            (own + 1, other)
        } else {
            (own, other + 1)
        }
    });
    if windows.len() == 1 && own > 0 && other == 0 {
        return kill_session(program, session);
    }
    let holds = if own == 0 {
        format!("no block of T{number}'s agent")
    } else {
        "other work beside it".to_string()
    };
    Err(format!(
        "rex session {session} (T{number}'s, from before tabs) holds {holds}; close the session \
         yourself if its work is done"
    ))
}

/// Close the recorded tab `window`, opened in `session`, wherever it is now. One that no
/// session holds is closed. A close that finds the tab gone looks it up again before believing
/// it: a tab moved meanwhile would otherwise keep its agent running in a worktree cleanup is
/// about to remove.
fn close_tab(program: &Path, session: &str, window: &str) -> Result<(), String> {
    let Some(mut now) = locate_window(program, session, window)? else {
        return Ok(());
    };
    for _ in 0..2 {
        if close_window_in(program, &now, window)? {
            return Ok(());
        }
        match window_session(program, window)? {
            None => return Ok(()),
            Some(moved) => now = moved,
        }
    }
    Err(format!(
        "rex tab {} kept moving while tsk closed it; close it yourself",
        tab_id(session, window)
    ))
}

/// Close the tab `window` in `session`: `false` when Rex finds no such tab there.
fn close_window_in(program: &Path, session: &str, window: &str) -> Result<bool, String> {
    let request = json!({"session_id": session, "window_id": window}).to_string();
    let output = rex(program, &["api", "call", "session.close_window", &request])?;
    if output.status.success() {
        Ok(true)
    } else if not_found(&output) {
        Ok(false)
    } else {
        Err(rex_failure(&output))
    }
}

/// Close a whole session a dispatch from before tabs opened. A session already gone is
/// closed. A tab id is refused: a tab lives in a session that is not tsk's to close.
fn kill_session(program: &Path, session: &str) -> Result<(), String> {
    if !session.starts_with("session:") || session.contains('/') {
        return Err(format!("{session} is not a Rex session tsk opened"));
    }
    let output = rex(program, &["session", "kill", session])?;
    if output.status.success() || not_found(&output) {
        Ok(())
    } else {
        Err(rex_failure(&output))
    }
}

/// How long one Rex CLI call may take before it fails instead of freezing tsk.
const REX_CALL_TIMEOUT: Duration = Duration::from_secs(15);

fn rex(program: &Path, args: &[&str]) -> Result<Output, String> {
    crate::process::output(Command::new(program).args(args), "rex", REX_CALL_TIMEOUT)
}

/// [`rex`] without `REX_BLOCK` and `REX_SESSION`, for a lookup that must not narrow to the
/// session tsk runs in.
fn rex_unscoped(program: &Path, args: &[&str]) -> Result<Output, String> {
    crate::process::output(
        Command::new(program)
            .args(args)
            .env_remove("REX_BLOCK")
            .env_remove("REX_SESSION"),
        "rex",
        REX_CALL_TIMEOUT,
    )
}

/// Whether Rex refused an API method it does not have (an older server).
fn method_missing(output: &Output) -> bool {
    !output.status.success() && String::from_utf8_lossy(&output.stderr).contains("method_not_found")
}

fn not_found(output: &Output) -> bool {
    output.status.code() == Some(REX_NOT_FOUND)
        && String::from_utf8_lossy(&output.stderr).contains("not found")
}

fn rex_failure(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = stderr.trim().trim_start_matches("Error: ");
    if detail.is_empty() {
        format!("rex failed with {}", output.status)
    } else {
        format!("rex: {detail}")
    }
}

fn rex_json(output: Output) -> Result<Value, String> {
    if !output.status.success() {
        return Err(rex_failure(&output));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("rex returned invalid JSON: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(name: &str, pid: i64) -> Value {
        json!({
            "last_exit": null,
            "child": {"pid": 10, "name": "zsh"},
            "foreground": {"pid": pid, "name": name},
        })
    }

    fn record(state: &str, pid: i64, name: &str) -> Value {
        json!({"state": state, "app": "claude-code", "owner": {"pid": pid, "name": name}})
    }

    #[test]
    fn host_kind_prefers_herdr_then_rex() {
        use super::super::HostKind;
        assert_eq!(
            HostKind::from_env(Some("1"), None, Some("session:a")),
            HostKind::Herdr
        );
        assert_eq!(
            HostKind::from_env(Some("1"), Some("block:a"), None),
            HostKind::Herdr
        );
        assert_eq!(
            HostKind::from_env(None, None, Some("session:a")),
            HostKind::Rex
        );
        assert_eq!(
            HostKind::from_env(Some("0"), None, Some("session:a")),
            HostKind::Rex
        );
        // Rex 1.0.1 sets only REX_BLOCK in its terminals.
        assert_eq!(
            HostKind::from_env(None, Some("block:a"), None),
            HostKind::Rex
        );
        assert_eq!(
            HostKind::from_env(None, Some("block:a"), Some("session:a")),
            HostKind::Rex
        );
        assert_eq!(
            HostKind::from_env(None, Some(" "), Some(" ")),
            HostKind::Standalone
        );
        assert_eq!(HostKind::from_env(None, None, None), HostKind::Standalone);
        assert!(HostKind::Rex.is_hosted());
    }

    #[test]
    fn a_current_report_decides() {
        let status = json!({"records": [{
            "state": "blocked", "kind": "permission",
            "owner": {"pid": 42, "name": "2.1.318"},
        }]});
        assert_eq!(
            classify(&status, &process("2.1.318", 42)).expect("readable"),
            RexAgent::Reported {
                state: "blocked".into(),
                kind: Some("permission".into())
            }
        );
    }

    #[test]
    fn a_report_from_a_gone_process_does_not_count() {
        let status = json!({"records": [record("working", 42, "2.1.318")]});
        // The agent exited back to a shell (or Rex restarted the terminal).
        assert_eq!(
            classify(&status, &process("zsh", 77)).expect("readable"),
            RexAgent::Gone
        );
        // A reused pid under another name is not the reporter.
        assert_eq!(
            classify(&status, &process("vim", 42)).expect("readable"),
            RexAgent::Running {
                process: "vim".into()
            }
        );
    }

    #[test]
    fn no_report_falls_back_to_the_foreground_process() {
        let none = json!({"records": []});
        assert_eq!(
            classify(&none, &process("codex", 5)).expect("readable"),
            RexAgent::Running {
                process: "codex".into()
            }
        );
        assert_eq!(
            classify(&none, &process("-zsh", 5)).expect("readable"),
            RexAgent::Gone
        );
        // Seen live: an agent at its trust dialog reports nothing, under Rex's `login`.
        assert_eq!(
            classify(&none, &process("login", 5)).expect("readable"),
            RexAgent::Running {
                process: "login".into()
            }
        );
        assert_eq!(
            classify(
                &none,
                &json!({"last_exit": {"code": 0}, "child": null, "foreground": null})
            )
            .expect("readable"),
            RexAgent::Gone
        );
    }

    #[test]
    fn the_root_record_wins_over_a_child_task() {
        let status = json!({"records": [
            {"id": "build", "state": "working", "owner": {"pid": 1, "name": "pi"}},
            {"state": "idle", "owner": {"pid": 1, "name": "pi"}},
        ]});
        assert_eq!(
            classify(&status, &process("pi", 1)).expect("readable"),
            RexAgent::Reported {
                state: "idle".into(),
                kind: None
            }
        );
    }

    #[test]
    fn only_session_shaped_ids_are_rex_records() {
        assert!(is_session_id("session:01a1"));
        assert!(is_session_id("rex-pending:/w/t12"));
        assert!(!is_session_id("w9"));
        assert!(!is_session_id("t12-claude"));
        assert!(matches!(
            agent_block(Path::new("rex"), "w9", None),
            Err(RootPaneError::Failed(_))
        ));
        assert!(kill_session(Path::new("rex"), "w9").is_err());
        assert!(close_workspace(Path::new("rex"), "w9").is_err());
    }

    #[test]
    fn a_tab_id_never_reaches_a_session_kill() {
        // The stub would answer any call; a tab id must be refused before Rex runs at all.
        let missing = Path::new("/nonexistent/rex");
        let error = kill_session(missing, "session:01a1/window:01b2").expect_err("refused");
        assert!(error.contains("not a Rex session tsk opened"), "{error}");
        assert_eq!(
            workspace("session:01a1/window:01b2"),
            Ok(Workspace {
                session: "session:01a1",
                window: Some("window:01b2"),
            })
        );
        assert_eq!(
            workspace("session:01a1"),
            Ok(Workspace {
                session: "session:01a1",
                window: None,
            })
        );
        for refused in [
            "session:01a1/block:01b2",
            "session:a/window:b/c",
            "t12-claude",
            "w9",
        ] {
            assert!(workspace(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn a_shell_over_another_program_is_not_a_bare_shell() {
        let login = json!({"pid": 3, "name": "login"});
        let bare = json!({"pid": 9, "name": "zsh", "argv0": "-zsh", "cwd": "/w"});
        // A bare shell as Rex reports it: `login` started a login shell.
        assert!(matches!(
            leftover_program(&json!({"child": login, "ancestors": [login], "foreground": bare}))
                .expect("readable"),
            BlockProgram::Shell { .. }
        ));
        // The block's own program is that shell, or Rex says nothing more.
        assert!(matches!(
            leftover_program(&json!({"child": bare, "foreground": bare})).expect("readable"),
            BlockProgram::Shell { .. }
        ));
        assert!(matches!(
            leftover_program(&json!({"child": null, "foreground": bare})).expect("readable"),
            BlockProgram::Shell { .. }
        ));
        // A user's nested shell is still bare.
        let nested = json!({"pid": 10, "name": "bash", "argv0": "bash"});
        assert!(matches!(
            leftover_program(&json!({
                "child": login, "ancestors": [login, bare], "foreground": nested,
            }))
            .expect("readable"),
            BlockProgram::Shell { .. }
        ));
        // A shell an agent spawned: the agent is named.
        let claude = json!({"pid": 4, "name": "claude"});
        let spawned = json!({"pid": 11, "name": "zsh", "argv0": "zsh"});
        assert_eq!(
            leftover_program(&json!({
                "child": login, "ancestors": [login, claude], "foreground": spawned,
            }))
            .expect("readable"),
            BlockProgram::Busy {
                process: "claude".into()
            }
        );
        assert_eq!(
            leftover_program(&json!({"child": claude, "foreground": spawned})).expect("readable"),
            BlockProgram::Busy {
                process: "claude".into()
            }
        );
        // Rex reports no argv0: how the shell started is unknown, so it is not bare.
        let unknown = json!({"pid": 12, "name": "zsh"});
        assert_eq!(
            leftover_program(&json!({"child": login, "ancestors": [login], "foreground": unknown}))
                .expect("readable"),
            BlockProgram::Busy {
                process: "zsh".into()
            }
        );
        // The launcher's login shell before it starts the agent: not a login-started shell.
        let launcher = json!({"pid": 12, "name": "zsh", "argv0": "/bin/zsh"});
        assert_eq!(
            leftover_program(
                &json!({"child": login, "ancestors": [login], "foreground": launcher})
            )
            .expect("readable"),
            BlockProgram::Busy {
                process: "zsh".into()
            }
        );
    }

    #[test]
    fn agent_labels_are_task_and_profile() {
        assert!(is_agent_label("t12-claude"));
        assert!(is_agent_label("t1234-review-strict"));
        assert!(!is_agent_label("shell"));
        assert!(!is_agent_label("t-claude"));
        assert!(!is_agent_label("t12-"));
        assert!(!is_agent_label("tx2-claude"));
    }

    #[test]
    fn the_tab_runs_the_launcher_directly_under_the_agent_label_without_taking_focus() {
        let request = window_request(
            "session:here",
            "t12-claude",
            Path::new("/w/t12"),
            &["/bin/sh".into(), "/state/launchers/dispatch-x.sh".into()],
            &["/home/u/.local/bin".into()],
        );
        assert_eq!(request["session_id"], "session:here");
        assert_eq!(request["window_label"], "t12-claude");
        assert_eq!(request["focus"], false);
        let block = &request["layout"]["block"];
        assert_eq!(block["label"], "t12-claude");
        assert_eq!(block["options"]["shell"], "none");
        assert_eq!(block["options"]["cwd"], "/w/t12");
        assert_eq!(
            block["options"]["command"],
            json!(["/bin/sh", "/state/launchers/dispatch-x.sh"])
        );
        assert_eq!(
            block["options"]["path_prepend"],
            json!(["/home/u/.local/bin"])
        );
        // An agent that fails at once leaves its error on screen.
        assert_eq!(block["options"]["exit"], json!({"on_completion": false}));
    }

    #[test]
    fn a_block_holds_a_shell_an_exited_program_or_something_busy() {
        assert_eq!(
            block_program(&json!({"foreground": {"pid": 1, "name": "-zsh", "cwd": "/w/t12"}}))
                .expect("readable"),
            BlockProgram::Shell {
                cwd: Some("/w/t12".into())
            }
        );
        assert_eq!(
            block_program(&json!({"last_exit": {"code": 1}, "child": null, "foreground": null}))
                .expect("readable"),
            BlockProgram::Exited
        );
        // A killed program: Rex names no program, only its last exit.
        assert_eq!(
            block_program(&json!({"last_exit": {"exit_code": -1, "error": "signal: terminated"}}))
                .expect("readable"),
            BlockProgram::Exited
        );
        // Neither a program nor an exit says nothing: never read as exited, or as gone.
        for unreadable in [
            json!({}),
            Value::Null,
            json!({"foreground": null, "child": null}),
        ] {
            assert!(block_program(&unreadable).is_err(), "{unreadable}");
            assert!(leftover_program(&unreadable).is_err(), "{unreadable}");
            assert!(classify(&json!({}), &unreadable).is_err(), "{unreadable}");
        }
        assert_eq!(
            block_program(&process("login", 5)).expect("readable"),
            BlockProgram::Busy {
                process: "login".into()
            }
        );
    }

    #[test]
    fn windows_shells_and_processes_classify_correctly() {
        for shell in [
            "powershell.exe",
            "POWERSHELL.EXE",
            "powershell",
            "pwsh.exe",
            "pwsh",
            "cmd.exe",
            "cmd",
            r"C:\WINDOWS\System32\WindowsPowerShell\v1.0\powershell.exe",
            r"C:\Program Files\PowerShell\7\pwsh.exe",
            "bash.exe",
            "-zsh",
            "/bin/sh",
        ] {
            assert!(is_shell(shell), "{shell}");
        }
        for app in ["claude.exe", "codex.exe", "login", "node.exe"] {
            assert!(!is_shell(app), "{app}");
        }

        // Empirical State 1: bare Windows PowerShell block.
        let bare_ps = json!({
            "foreground": {
                "pid": 4000,
                "name": "powershell.exe",
                "argv0": r"C:\WINDOWS\System32\WindowsPowerShell\v1.0\powershell.exe",
                "cwd": r"C:\Users\DevBoxWin",
            }
        });
        let empty = json!({"records": []});
        assert_eq!(
            classify(&empty, &bare_ps).expect("readable"),
            RexAgent::Gone
        );
        assert_eq!(
            block_program(&bare_ps).expect("readable"),
            BlockProgram::Shell {
                cwd: Some(r"C:\Users\DevBoxWin".into())
            }
        );
        assert_eq!(
            leftover_program_on(&bare_ps, true).expect("readable"),
            BlockProgram::Shell {
                cwd: Some(r"C:\Users\DevBoxWin".into())
            }
        );

        // Bare pwsh.exe and cmd.exe blocks without leading `-` in argv0 on Windows.
        for (name, argv0) in [
            ("pwsh.exe", r"C:\Program Files\PowerShell\7\pwsh.exe"),
            ("cmd.exe", r"C:\WINDOWS\system32\cmd.exe"),
        ] {
            let proc = json!({"foreground": {"pid": 100, "name": name, "argv0": argv0}});
            assert_eq!(
                leftover_program_on(&proc, true).expect("readable"),
                BlockProgram::Shell { cwd: None },
                "{name}"
            );
        }

        // On Unix, even `pwsh` keeps the strict leading-`-` login-shell rule.
        let unix_pwsh =
            json!({"foreground": {"pid": 101, "name": "pwsh", "argv0": "/usr/local/bin/pwsh"}});
        assert_eq!(
            leftover_program_on(&unix_pwsh, false).expect("readable"),
            BlockProgram::Busy {
                process: "pwsh".into()
            }
        );

        // Missing or blank argv0 on a Windows shell is never assumed bare.
        for argv0 in [Value::Null, json!(""), json!("   ")] {
            let proc =
                json!({"foreground": {"pid": 100, "name": "powershell.exe", "argv0": argv0}});
            assert_eq!(
                leftover_program_on(&proc, true).expect("readable"),
                BlockProgram::Busy {
                    process: "powershell.exe".into()
                }
            );
        }

        // Empirical State 2: claude.exe running via PowerShell launcher.
        let ps = json!({"pid": 440, "name": "powershell.exe"});
        let claude = json!({"pid": 5112, "name": "claude.exe", "cwd": r"C:\Users\DevBoxWin\wt"});
        let running_claude = json!({
            "child": ps,
            "ancestors": [ps],
            "foreground": claude,
        });
        let blocked = json!({
            "records": [{
                "state": "blocked",
                "kind": "permission",
                "app": "claude-code",
                "owner": {"pid": 5112, "name": "claude.exe"},
            }]
        });
        assert_eq!(
            classify(&blocked, &running_claude).expect("readable"),
            RexAgent::Reported {
                state: "blocked".into(),
                kind: Some("permission".into()),
            }
        );
        assert_eq!(
            block_program(&running_claude).expect("readable"),
            BlockProgram::Busy {
                process: "claude.exe".into()
            }
        );

        // Windows `.exe` owner matching ignores case; Unix names stay exact.
        let upper_owner = json!({
            "records": [{
                "state": "idle",
                "owner": {"pid": 5112, "name": "Claude.exe"},
            }]
        });
        assert_eq!(
            classify(&upper_owner, &running_claude).expect("readable"),
            RexAgent::Reported {
                state: "idle".into(),
                kind: None,
            }
        );
        let unix_case = json!({"records": [{"state": "idle", "owner": {"pid": 5, "name": "Foo"}}]});
        assert_eq!(
            classify(&unix_case, &process("foo", 5)).expect("readable"),
            RexAgent::Running {
                process: "foo".into()
            }
        );

        // A subshell spawned by an agent stays running/busy across classify, block_program, and leftover_program.
        let spawned_ps = json!({
            "child": ps,
            "ancestors": [ps, claude],
            "foreground": {"pid": 6000, "name": "powershell.exe", "argv0": "powershell.exe"},
        });
        assert_eq!(
            classify(&blocked, &spawned_ps).expect("readable"),
            RexAgent::Running {
                process: "claude.exe".into()
            }
        );
        assert_eq!(
            block_program(&spawned_ps).expect("readable"),
            BlockProgram::Busy {
                process: "claude.exe".into()
            }
        );
        assert_eq!(
            leftover_program_on(&spawned_ps, true).expect("readable"),
            BlockProgram::Busy {
                process: "claude.exe".into()
            }
        );

        let unix_login = json!({"pid": 10, "name": "login"});
        let unix_claude = json!({"pid": 11, "name": "claude"});
        let spawned_bash = json!({
            "child": unix_login,
            "ancestors": [unix_login, unix_claude],
            "foreground": {"pid": 12, "name": "bash", "argv0": "bash"},
        });
        assert_eq!(
            classify(&empty, &spawned_bash).expect("readable"),
            RexAgent::Running {
                process: "claude".into()
            }
        );
        assert_eq!(
            block_program(&spawned_bash).expect("readable"),
            BlockProgram::Busy {
                process: "claude".into()
            }
        );

        // Empirical State 3: exited shell=none block.
        let exited = json!({"last_exit": {"exit_code": 0}, "home": r"C:\Users\DevBoxWin"});
        assert_eq!(classify(&empty, &exited).expect("readable"), RexAgent::Gone);
        assert_eq!(
            block_program(&exited).expect("readable"),
            BlockProgram::Exited
        );
        assert_eq!(
            leftover_program(&exited).expect("readable"),
            BlockProgram::Exited
        );
    }

    #[test]
    fn windows_worktree_cwd_matching_normalizes_separators_prefix_and_case() {
        assert!(same_worktree_dir_on(
            r"\\?\C:\Users\DevBoxWin\.tsk\worktrees\app\tsk-t1",
            Path::new("C:/Users/DevBoxWin/.tsk/worktrees/app/tsk-t1"),
            true
        ));
        assert!(same_worktree_dir_on(
            r"c:\users\devboxwin\.TSK\worktrees\app\tsk-t1\",
            Path::new(r"C:\Users\DevBoxWin\.tsk\worktrees\app\tsk-t1"),
            true
        ));
        assert!(!same_worktree_dir_on(
            r"C:\Users\DevBoxWin\.tsk\worktrees\app\tsk-t2",
            Path::new(r"C:\Users\DevBoxWin\.tsk\worktrees\app\tsk-t1"),
            true
        ));
        assert!(!same_worktree_dir_on(
            r"\\?\C:\Users\DevBoxWin\.tsk\worktrees\app\tsk-t1",
            Path::new("C:/Users/DevBoxWin/.tsk/worktrees/app/tsk-t1"),
            false
        ));
    }
}
