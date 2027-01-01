//! Rex calls behind the dispatch host (T411 spike).
//!
//! One Rex tab (window) per dispatched task, in the session tsk was run from, unless `placement` in
//! `config.toml` asks for a pane in the tab tsk runs in ([`open_pane`]). tsk creates the
//! worktree with `git worktree add` under the dispatch worktree root (`host::worktree_root`,
//! shared with Herdr), then `session.new_window` opens the tab with one block whose command is
//! the launcher, so no task text and no `env` value ever passes through a shell Rex typed into.
//! The tab and the block are both labelled with the agent name (`t<n>-<profile>`); the record
//! keeps `<session>/<window>`. A record from before tabs keeps a bare session id: the whole
//! session is the agent's, as it was then, and only such a record ever closes a session.
//!
//! A record may also name one pane, `<session>/<block>`, in a tab the agent shares with others.
//! Then only that pane is the agent's, or one labelled for the same task beside it once it lost
//! that label. Nothing else in the tab is asked, and cleanup closes that pane and the task's
//! reviewer panes, never the tab. A new pane for the agent is a new record ([`record_id`]).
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

use crate::agents::AgentPlacement;
use crate::domain::AgentHost;

use super::{
    CreatedWorktree, FocusError, FoundAgent, OpenSessionError, PaneAgent, PaneFocus, PromptError,
    Reuse, ReviewPane, ReviewPaneState, RootPaneError, WorkspaceClosed,
};

/// Rex's exit status for a target that does not exist (`session target … not found`).
const REX_NOT_FOUND: i32 = 3;

/// Rex's exit status when its server did not answer within its own `--timeout`, which is shorter than
/// [`REX_CALL_TIMEOUT`].
const REX_TIMED_OUT: i32 = 4;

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

pub(super) fn is_session_id(id: &str) -> bool {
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
/// non-agent label, nothing is closed, and the launch fails. The same when Rex does not answer in
/// time.
pub fn replace_block(
    program: &Path,
    pane: &str,
    label: &str,
    cwd: &Path,
    command: &[String],
) -> Result<(String, Option<String>), String> {
    replace_block_within(program, pane, label, cwd, command, REX_CALL_TIMEOUT)
}

/// [`replace_block`], waiting `timeout` for the new block.
pub(super) fn replace_block_within(
    program: &Path,
    pane: &str,
    label: &str,
    cwd: &Path,
    command: &[String],
    timeout: Duration,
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
    let new_block = match open_beside(program, session, block, label, cwd, command, timeout) {
        Ok(block) => block,
        // Rex did not open the block: the dead block takes its label back, nothing closes.
        Err(OpenSessionError::Failed(error)) => {
            let restored = label_block(program, pane, &old_label)
                .err()
                .map(|restore| format!("; could not label {pane} {old_label} again: {restore}"))
                .unwrap_or_default();
            return Err(format!("{error}{restored}"));
        }
        // A new agent block may run under the agent label even though Rex did not say which: the
        // dead block keeps its non-agent label, nothing closes.
        Err(OpenSessionError::Uncertain(error)) => return Err(error),
    };
    let close = json!({"session_id": session, "block_id": block}).to_string();
    let note = rex(program, &["api", "call", "block.close", &close])
        .and_then(rex_json)
        .err()
        .map(|error| format!("the exited agent's block {pane} stays open ({error})"));
    Ok((pane_id(session, &new_block), note))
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
    timeout: Duration,
) -> Result<String, OpenSessionError> {
    let request = replacement_request(session, anchor, label, cwd, command, &inherited_path());
    let (method, place) = ("session.new_split", ("pane", "/block_ids/0"));
    open_place(program, method, &request, (session, label), place, timeout).map(|(block, _)| block)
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
    match open_beside(
        program,
        session,
        block,
        label,
        cwd,
        command,
        REX_CALL_TIMEOUT,
    ) {
        Ok(new_block) => Ok(pane_id(session, &new_block)),
        Err(OpenSessionError::Failed(error) | OpenSessionError::Uncertain(error)) => Err(error),
    }
}

/// Close only `pane` (`<session>/<block>`), leaving its tab and other blocks untouched.
pub fn close_block(program: &Path, pane: &str) -> Result<(), String> {
    let (session, block) = split_pane(pane)?;
    if !is_session_id(session) || session.starts_with(PENDING_PREFIX) {
        return Err(format!("{session} is not a Rex session"));
    }
    match close_block_in(program, session, block)? {
        true => Ok(()),
        false => Err(format!("rex block {pane} not found")),
    }
}

/// Focus `pane` (`<session>/<block>`), wherever it is now, which makes its tab the active one of its
/// session. A minimized one comes back first. When that is not the session tsk runs in, the Rex app
/// that shows tsk is asked to show it. Whatever the app does, the pane has the focus.
pub fn focus_block(program: &Path, here: &RexHere, pane: &str) -> Result<PaneFocus, String> {
    let (session, block) = split_pane(pane)?;
    if !is_full_session_id(session) {
        return Err(format!("{session} is not a Rex session"));
    }
    let (session, blocks) = pane_tab_blocks(program, session, block)?
        .ok_or_else(|| format!("rex block {pane} not found"))?;
    let session = session.as_str();
    let window = block_by_id(&blocks, block).and_then(window_of);
    if let Some(layer) = minimized_layer(program, session, block) {
        // The focus below says whether the pane was reached.
        let _ = set_layer(program, session, &layer, false);
    }
    let request = json!({"session_id": session, "block_id": block}).to_string();
    rex_json(rex(
        program,
        &["api", "call", "session.focus_block", &request],
    )?)?;
    let Ok(here) = here_session(program, here) else {
        return Ok(PaneFocus::Unknown);
    };
    if here == session || select_session(program, &here, session, window) {
        return Ok(PaneFocus::Shown);
    }
    Ok(PaneFocus::OtherSession)
}

/// Ask the Rex app that holds the session `here` to show `session`, at the tab `window`. False
/// when it did not, or when no single app is known to hold `here`.
fn select_session(program: &Path, here: &str, session: &str, window: Option<&str>) -> bool {
    let Some(client) = app_client(program, here) else {
        return false;
    };
    let window = window.map(|window| format!("window_id={window}"));
    let session = format!("session_id={session}");
    let mut args = vec!["do", "session.select", session.as_str()];
    args.extend(window.as_deref());
    args.extend(["-C", client.as_str()]);
    rex(program, &args).is_ok_and(|output| output.status.success())
}

/// The one Rex app that holds `session` and has not lost its connection: Rex asks to take a
/// missing or unknown state as connected. It refuses an action without a client as soon
/// as it lists several, a stale one included.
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

/// Look up a reviewer block labelled exactly `label` in the recorded workspace `workspace_id`,
/// reporting whether it is busy, at a bare shell (with its cwd if known), or exited.
///
/// One of that name that runs outside `worktree` is another board's: looked at beside a recorded pane,
/// and wherever several have the name.
pub fn review_block(
    program: &Path,
    workspace_id: &str,
    label: &str,
    worktree: &Path,
) -> Result<Option<ReviewPane>, RootPaneError> {
    review_block_once(program, workspace_id, label, worktree, false)
}

/// [`review_block`]. A reviewer block found and then gone before its program is read may have
/// moved with its tab: look up the workspace again, once, and read it where it is.
fn review_block_once(
    program: &Path,
    workspace_id: &str,
    label: &str,
    worktree: &Path,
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
    let mut named: Vec<_> = blocks
        .iter()
        .filter(|block| label_of(block) == Some(label))
        .collect();
    if matches!(at.place, Place::Pane(_)) || named.len() > 1 {
        named = likeliest(program, &session, named, worktree).map_err(RootPaneError::Failed)?;
    }
    let Some(entry) = named.first() else {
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
            return review_block_once(program, workspace_id, label, worktree, true);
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
    let anchor_entry = match at.place {
        // Beside the agent or where it was, never beside a neighbour.
        Place::Pane(recorded) => agent_among(
            program,
            (&session, &blocks),
            at,
            named(builder_agent),
            Some(cwd),
        )?
        .or_else(|| block_by_id(&blocks, recorded)),
        Place::Tab(_) | Place::Session => builder_agent
            .and_then(|agent| blocks.iter().find(|block| label_of(block) == Some(agent)))
            .or_else(|| {
                blocks
                    .iter()
                    .find(|block| label_of(block).is_some_and(is_agent_label))
            })
            .or_else(|| blocks.first()),
    }
    .ok_or_else(|| {
        RootPaneError::WorkspaceGone(format!(
            "rex {} {workspace_id} has no blocks",
            noun(workspace_id)
        ))
    })?;
    let anchor_block = id_of(anchor_entry).ok_or_else(|| {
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

/// The pane id tsk hands around for a Rex block: Rex addresses a block only within its
/// session, so both ride along as `<session>/<block>` (Rex ids hold no `/`).
pub fn pane_id(session: &str, block: &str) -> String {
    format!("{session}/{block}")
}

/// The block of `pane` (`<session>/<block>`), or the window of a tab, which Rex finds in any session
/// by its id alone.
pub fn block_id(pane: &str) -> &str {
    pane.rsplit_once('/').map_or(pane, |(_, block)| block)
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
    let request = window_request(session, label, cwd, command, &inherited_path());
    let place = ("tab", "/window_id");
    let (window, value) = open_place(
        program,
        "session.new_window",
        &request,
        (session, label),
        place,
        timeout,
    )?;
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

/// Send the `request` that opens the agent's tab or pane, labelled `label`, in `session`: its id, at
/// `pointer` in the answer, and the answer. It may be open without one: when Rex answers success
/// but names none, or does not answer in time.
fn open_place(
    program: &Path,
    method: &str,
    request: &Value,
    (session, label): (&str, &str),
    (noun, pointer): (&str, &str),
    timeout: Duration,
) -> Result<(String, Value), OpenSessionError> {
    let request = request.to_string();
    let args = ["api", "call", method, &request];
    let output = crate::process::output(Command::new(program).args(args), "rex", timeout);
    // Rex has the request, and may carry it out after tsk stopped waiting for it.
    let may_open = |error: String| {
        OpenSessionError::Uncertain(format!(
            "{error}; a {label} {noun} may still open in {session}, so check the session before \
             dispatching again"
        ))
    };
    let output = output.map_err(|error| match super::launch::timed_out(&error) {
        true => may_open(error),
        false => OpenSessionError::Failed(error),
    })?;
    if output.status.code() == Some(REX_TIMED_OUT) {
        return Err(may_open(rex_failure(&output)));
    }
    if !output.status.success() {
        return Err(rex_failure(&output).into());
    }
    let opened = rex_json(output).ok().and_then(|value| {
        let id = value.pointer(pointer)?.as_str()?.to_string();
        Some((id, value))
    });
    opened.ok_or_else(|| {
        OpenSessionError::Uncertain(format!(
            "rex {method} gave no readable {noun} in {session}; a {label} {noun} may have opened \
             there, so check the session before dispatching again"
        ))
    })
}

/// Where a minimized agent's floating pane comes up, as fractions of its tab.
const FLOATING_BOUNDS: [f64; 4] = [0.1, 0.1, 0.8, 0.8];

/// The `session.new_layer` request for the agent's block in a floating pane of the tab `window`.
pub fn layer_request(
    session: &str,
    window: &str,
    label: &str,
    cwd: &Path,
    command: &[String],
    path: &[String],
) -> Value {
    json!({
        "session_id": session,
        "window_id": window,
        "bounds": FLOATING_BOUNDS,
        "focus": false,
        "layout": agent_layout(label, cwd, command, path),
    })
}

/// Open the agent's block where `placement` says: `(tab or pane id, pane id, note)`. Refuses while the
/// agent in the place `near` that it replaces may still run ([`refuse_open`]). A split opens at
/// `beside` while that block is open, else at the one tsk runs in.
#[allow(clippy::too_many_arguments)]
pub fn open_agent(
    program: &Path,
    placement: AgentPlacement,
    near: Option<&str>,
    here: &RexHere,
    beside: Option<&str>,
    label: &str,
    cwd: &Path,
    command: &[String],
) -> Result<(String, String, Option<String>), OpenSessionError> {
    let minimized = match placement {
        AgentPlacement::Tab => {
            let session = tab_session(program, near, here, (label, cwd))?;
            let (tab, pane) = open_tab(program, &session, label, cwd, command)?;
            return Ok((tab, pane, None));
        }
        AgentPlacement::Split => false,
        AgentPlacement::Minimized => true,
    };
    refuse_open(program, near, here, (label, cwd))?;
    let beside = beside.and_then(|block| Some((block, open_block_place(program, block).ok()?)));
    let (anchor, place) = match beside {
        Some(found) => found,
        None => {
            let own = here.known_pane()?;
            (own, open_block_place(program, own)?)
        }
    };
    let (pane, note) = open_pane(program, minimized, (anchor, place), label, cwd, command)?;
    Ok((pane.clone(), pane, note))
}

/// Open the agent's block beside the block `anchor`, or `minimized` in its tab: its pane id, and a
/// note when it could not be minimized. The agent runs either way.
fn open_pane(
    program: &Path,
    minimized: bool,
    (anchor, (session, window)): (&str, (String, Option<String>)),
    label: &str,
    cwd: &Path,
    command: &[String],
) -> Result<(String, Option<String>), OpenSessionError> {
    let path = inherited_path();
    let (method, request) = if minimized {
        let window =
            window.ok_or_else(|| format!("rex gave no readable tab for {anchor} in {session}"))?;
        let request = layer_request(&session, &window, label, cwd, command, &path);
        ("session.new_layer", request)
    } else {
        let request = replacement_request(&session, anchor, label, cwd, command, &path);
        ("session.new_split", request)
    };
    let (block, answer) = open_place(
        program,
        method,
        &request,
        (&session, label),
        ("pane", "/block_ids/0"),
        REX_CALL_TIMEOUT,
    )?;
    let note = minimized
        .then(|| match answer.get("layer_id").and_then(Value::as_str) {
            Some(layer) => set_layer(program, &session, layer, true),
            None => Err("rex did not name its layer".into()),
        })
        .and_then(Result::err)
        .map(|error| format!("the agent's pane could not be minimized ({error})"));
    Ok((pane_id(&session, &block), note))
}

/// Minimize the floating pane `layer`, or bring it back with the focus.
fn set_layer(program: &Path, session: &str, layer: &str, minimized: bool) -> Result<(), String> {
    let state = if minimized { "minimized" } else { "normal" };
    let focus = !minimized;
    let request = json!({"session_id": session, "layer_id": layer, "state": state, "focus": focus});
    let call = [
        "api",
        "call",
        "session.set_layer_state",
        &request.to_string(),
    ];
    rex_json(rex(program, &call)?).map(|_| ())
}

/// The minimized floating pane that holds `block` in `session`, if it is in one.
fn minimized_layer(program: &Path, session: &str, block: &str) -> Option<String> {
    let windows = listed_windows(program, session).ok()??;
    let layers = windows
        .iter()
        .filter_map(|window| window.get("layers")?.as_array());
    let layer = layers.flatten().find(|layer| {
        let is = |key: &str, value: &str| layer.get(key).and_then(Value::as_str) == Some(value);
        is("kind", "floating")
            && is("state", "minimized")
            && layer
                .get("blocks")
                .and_then(Value::as_array)
                .is_some_and(|blocks| block_by_id(blocks, block).is_some())
    })?;
    layer.get("layer_id")?.as_str().map(str::to_string)
}

/// Where in Rex tsk runs: the terminal block (`REX_BLOCK`, which Rex 1.0.1 sets) and the
/// session (`REX_SESSION`, which Rex 1.0.1 does not set). Both may be set; the block decides, since
/// a tab moved to another session keeps its blocks but not a `REX_SESSION` read before.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RexHere {
    pub block: Option<String>,
    pub session: Option<String>,
}

impl RexHere {
    /// The block tsk runs in, when it knows one.
    pub fn pane(&self) -> Option<&str> {
        self.block
            .as_deref()
            .filter(|block| !block.trim().is_empty())
    }

    fn known_pane(&self) -> Result<&str, String> {
        self.pane().ok_or_else(|| {
            "tsk does not know which Rex pane it runs in: REX_BLOCK is not set".to_string()
        })
    }
}

/// The session a new tab opens in, for a relaunch after the recorded tab `near` closed: its
/// recorded session while that is still open, else the session tsk runs in
/// ([`here_session`]). One where the agent may still run refuses ([`refuse_open`]), so no second tab
/// opens on the same worktree. Any other that is still open gets the new tab beside it. A record from
/// before tabs owned its whole session, so its relaunch opens where tsk runs.
pub fn tab_session(
    program: &Path,
    near: Option<&str>,
    here: &RexHere,
    launch: (&str, &Path),
) -> Result<String, String> {
    if let Some(open) = refuse_open(program, near, here, launch)? {
        return Ok(open);
    }
    if let Some(at) = recorded_place(near) {
        if session_windows(program, at.session)?.is_some() {
            return Ok(at.session.to_string());
        }
    }
    here_session(program, here)
}

/// The recorded tab or pane `near`. A record from before tabs has none.
fn recorded_place(near: Option<&str>) -> Option<Workspace<'_>> {
    near.and_then(|near| workspace(near).ok())
        .filter(|at| at.place != Place::Session)
}

/// Refuse while the agent `label` may run in the recorded tab or pane `near`, wherever that is now. A
/// pane is the agent's while it is open. A tab may outlive its agent, for what else a cleanup left in
/// it: there only a pane labelled for the task, or a program in `worktree` that is no task's, is. The
/// session of a tab that is open without the agent.
pub fn refuse_open(
    program: &Path,
    near: Option<&str>,
    here: &RexHere,
    (label, worktree): (&str, &Path),
) -> Result<Option<String>, String> {
    let Some(at) = recorded_place(near) else {
        return Ok(None);
    };
    let Some((open, blocks)) = workspace_blocks(program, at)? else {
        return Ok(None);
    };
    let ours = agent_task(label);
    let agent = |block: &Value| {
        let task = label_of(block).and_then(agent_task);
        task.is_some() && task == ours
    };
    if matches!(at.place, Place::Pane(_)) || blocks.iter().any(agent) {
        return Err(format!(
            "rex {} is still open in {open}; tsk opens no second agent on its worktree",
            described(at)
        ));
    }
    refuse_unlabelled_agent(program, (&open, &blocks), here, worktree)?;
    Ok(Some(open))
}

/// The session tsk runs in: the one holding `REX_BLOCK` now, else `REX_SESSION`. A block Rex
/// no longer has refuses rather than falling back to `REX_SESSION`, which may be stale.
pub fn here_session(program: &Path, here: &RexHere) -> Result<String, String> {
    if let Some(block) = here.pane() {
        return open_block_place(program, block).map(|(session, _)| session);
    }
    here.session
        .clone()
        .filter(|session| !session.trim().is_empty())
        .ok_or_else(|| {
            "no Rex session to open the tab in: open one, or run tsk in a Rex pane".to_string()
        })
}

/// [`block_place`] of the block tsk runs in, which has to be open.
fn open_block_place(program: &Path, block: &str) -> Result<(String, Option<String>), String> {
    block_place(program, block)?.ok_or_else(|| {
        format!(
            "the Rex block tsk runs in ({block}) is no longer open: run tsk in an open Rex pane"
        )
    })
}

/// The recorded id of the tab `window` in `session`: `<session>/<window>`.
pub fn tab_id(session: &str, window: &str) -> String {
    format!("{session}/{window}")
}

/// A recorded Rex workspace, opened in `session`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Workspace<'a> {
    pub session: &'a str,
    pub place: Place<'a>,
}

/// How much of its session a recorded workspace is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place<'a> {
    /// A record from before tabs: the whole session is the agent's.
    Session,
    /// The agent's own tab, by window id.
    Tab(&'a str),
    /// One pane, by block id, in a tab that also holds what is not the agent's.
    Pane(&'a str),
}

/// Whether the recorded `workspace_id` is one pane.
pub fn names_pane(workspace_id: &str) -> bool {
    workspace(workspace_id).is_ok_and(|at| matches!(at.place, Place::Pane(_)))
}

/// What a dispatch recorded as `workspace_id` is recorded as once its agent runs in `pane`: a
/// tab stays, and a record of one pane names the new one.
pub fn record_id(workspace_id: &str, pane: &str) -> String {
    match names_pane(workspace_id) {
        true => pane.to_string(),
        false => workspace_id.to_string(),
    }
}

/// Parse a recorded workspace id: `<session>/<window>`, `<session>/<block>`, or a bare
/// `<session>`. Anything else (text Rex could resolve as a label) is refused.
pub fn workspace(id: &str) -> Result<Workspace<'_>, String> {
    let refused = || format!("{id} is not a Rex session, tab, or pane");
    if !id.starts_with("session:") {
        return Err(refused());
    }
    let (session, place) = match id.split_once('/') {
        None => (id, Place::Session),
        Some((_, inner)) if inner.contains('/') => return Err(refused()),
        Some((session, inner)) if inner.starts_with("window:") => (session, Place::Tab(inner)),
        Some((session, inner)) if inner.starts_with("block:") => (session, Place::Pane(inner)),
        Some(_) => return Err(refused()),
    };
    Ok(Workspace { session, place })
}

/// The ids of `session`'s windows, `None` when the session is gone.
fn session_windows(program: &Path, session: &str) -> Result<Option<Vec<String>>, String> {
    let ids = |windows: Vec<Value>| {
        let ids = windows.iter().filter_map(window_of);
        ids.map(str::to_string).collect()
    };
    Ok(listed_windows(program, session)?.map(ids))
}

/// `session`'s windows, `None` when the session is gone. An answer that does not list them, or lists
/// one without its id, is an error, never an empty list: a tab read as gone gets a second agent.
fn listed_windows(program: &Path, session: &str) -> Result<Option<Vec<Value>>, String> {
    let output = rex(program, &["window", "ls", "-s", session, "--json"])?;
    if not_found(&output) {
        return Ok(None);
    }
    rex_json(output)?
        .get("windows")
        .and_then(Value::as_array)
        .filter(|windows| windows.iter().all(|window| window_of(window).is_some()))
        .cloned()
        .map(Some)
        .ok_or_else(|| format!("rex window ls gave no readable windows for {session}"))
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
    Ok(block_place(program, block)?.map(|(session, _)| session))
}

/// [`block_session`], with the tab the block is in when Rex says so.
fn block_place(program: &Path, block: &str) -> Result<Option<(String, Option<String>)>, String> {
    let Some(target) = resolve(program, "block", block)? else {
        return Ok(None);
    };
    let unreadable = || format!("rex target.resolve gave no readable session for {block}");
    if target.get("block_id").and_then(Value::as_str) != Some(block) {
        return Err(unreadable());
    }
    let session = target
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|session| is_full_session_id(session))
        .ok_or_else(unreadable)?;
    Ok(Some((
        session.to_string(),
        window_of(&target).map(str::to_string),
    )))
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
        let mut window = None;
        let held = if kind == "window" {
            session_windows(program, &session)?
                .is_some_and(|windows| windows.iter().any(|window| window == id))
        } else {
            let blocks = session_blocks(program, &session)?.unwrap_or_default();
            let block = block_by_id(&blocks, id);
            window = block.and_then(window_of).map(str::to_string);
            block.is_some()
        };
        if held {
            let mut target = json!({"kind": kind, "session_id": session, format!("{kind}_id"): id});
            if let Some(window) = window {
                target["window_id"] = json!(window);
            }
            found.push(target);
        }
    }
    match found.len() {
        0 => Ok(None),
        1 => Ok(found.pop()),
        _ => Err(format!("rex lists {id} in more than one session")),
    }
}

/// The blocks of the recorded workspace, with the session that holds them now: the tab's own
/// (wherever it moved), all of the tab a recorded pane is in now, or a legacy record's whole
/// session. `None` when the session, the tab, or the pane is gone. A tab that moves while its
/// blocks are read is looked up again, once.
fn workspace_blocks(program: &Path, at: Workspace) -> Result<Option<(String, Vec<Value>)>, String> {
    let window = match at.place {
        Place::Tab(window) => window,
        Place::Pane(block) => return pane_tab_blocks(program, at.session, block),
        Place::Session => {
            return Ok(
                session_blocks(program, at.session)?.map(|blocks| (at.session.to_string(), blocks))
            )
        }
    };
    for _ in 0..2 {
        let Some(session) = locate_window(program, at.session, window)? else {
            return Ok(None);
        };
        let Some(blocks) = session_blocks(program, &session)? else {
            continue;
        };
        let ours = blocks_in_tab(blocks, &session, window)?;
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

/// The blocks of the tab the recorded pane `block` is in now, and the session that holds it:
/// `session`, where it was opened, while it is still there, else wherever Rex finds it. `None`
/// only when a readable answer says no session holds the pane.
fn pane_tab_blocks(
    program: &Path,
    session: &str,
    block: &str,
) -> Result<Option<(String, Vec<Value>)>, String> {
    let mut now = session.to_string();
    for _ in 0..3 {
        let blocks = session_blocks(program, &now)?.unwrap_or_default();
        if let Some(entry) = block_by_id(&blocks, block) {
            let window = window_of(entry)
                .map(str::to_string)
                .ok_or_else(|| format!("rex block ls gave no readable tab for {block} in {now}"))?;
            let blocks = blocks_in_tab(blocks, &now, &window)?;
            return Ok(Some((now, blocks)));
        }
        match block_session(program, block)? {
            None => return Ok(None),
            Some(found) => now = found,
        }
    }
    Err(format!(
        "rex pane {} moved while tsk read it; try again",
        pane_id(session, block)
    ))
}

/// The ones of `session`'s `blocks` that are in the tab `window`. One that names no tab may be
/// the agent's: dropping it would read the agent as gone.
fn blocks_in_tab(blocks: Vec<Value>, session: &str, window: &str) -> Result<Vec<Value>, String> {
    if blocks.iter().any(|block| window_of(block).is_none()) {
        return Err(format!(
            "rex block ls gave no readable tab for a block in {session}"
        ));
    }
    Ok(blocks
        .into_iter()
        .filter(|block| window_of(block) == Some(window))
        .collect())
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

fn block_by_id<'a>(blocks: &'a [Value], id: &str) -> Option<&'a Value> {
    blocks.iter().find(|block| id_of(block) == Some(id))
}

fn id_of(block: &Value) -> Option<&str> {
    block.get("block_id").and_then(Value::as_str)
}

fn window_of(block: &Value) -> Option<&str> {
    block.get("window_id").and_then(Value::as_str)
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
///
/// Beside a recorded pane, another one is only the agent when it runs in `worktree`.
pub fn agent_block(
    program: &Path,
    workspace_id: &str,
    agent: Option<&str>,
    worktree: Option<&Path>,
) -> Result<String, RootPaneError> {
    if let Some(pane) = find_agent_block(program, workspace_id, agent, worktree)? {
        return Ok(pane);
    }
    Err(no_agent_block(program, workspace_id, agent)?)
}

/// The panes labelled `label` and the tabs that hold them, in any session.
pub fn labelled_places(program: &Path, label: &str) -> Result<Vec<String>, String> {
    let mut places: Vec<String> = Vec::new();
    for (tab, pane, _) in labelled_blocks(program, |found| found == label)? {
        for place in [tab, pane] {
            if !places.contains(&place) {
                places.push(place);
            }
        }
    }
    Ok(places)
}

/// The blocks whose label is `wanted`, in any session, each as its tab, its pane, and its label.
fn labelled_blocks(
    program: &Path,
    wanted: impl Fn(&str) -> bool,
) -> Result<Vec<(String, String, String)>, String> {
    let mut found = Vec::new();
    for session in session_ids(program)? {
        // A session that closes meanwhile is skipped.
        for block in session_blocks(program, &session)?.unwrap_or_default() {
            let Some(label) = label_of(&block).filter(|label| wanted(label)) else {
                continue;
            };
            let window = window_of(&block).ok_or_else(|| {
                format!("rex block ls gave no readable tab for {label} in {session}")
            })?;
            let block = id_of(&block).unwrap_or_default();
            let (tab, pane) = (tab_id(&session, window), pane_id(&session, block));
            found.push((tab, pane, label.to_string()));
        }
    }
    Ok(found)
}

/// What a launch opened for `label` without learning its id: the tab whose agent runs in the
/// launch's `worktree`, or that `one_pane` of a tab the launch shares. `None` when no agent of that
/// name runs in a place that was not there `before`. Another board's task can have the same one, so
/// when Rex shows no program of it in the worktree, or shows several, it is nobody's to choose.
pub fn opened_place(
    program: &Path,
    label: &str,
    worktree: &Path,
    before: &[String],
    one_pane: bool,
) -> Result<Option<String>, String> {
    // Tabs and panes keep their own id when they move to another session.
    let (mut ours, mut unknown): (Vec<String>, Vec<String>) = Default::default();
    for (tab, pane, _) in labelled_blocks(program, |found| found == label)? {
        let place = match one_pane {
            true => pane.clone(),
            false => tab,
        };
        if before.iter().any(|old| block_id(old) == block_id(&place)) {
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
        let here = runs_in(&process, worktree)
            || (one_pane
                && runs_where_in(program, &pane, &process, worktree)? == RunsWhere::Inside);
        let places = match here {
            true => &mut ours,
            false => &mut unknown,
        };
        if !places.contains(&place) {
            places.push(place);
        }
    }
    match (ours.len(), unknown.is_empty()) {
        (1, _) => Ok(ours.pop()),
        (0, true) => Ok(None),
        _ => {
            ours.append(&mut unknown);
            Err(format!(
                "tsk cannot tell whether the interrupted launch opened the rex {} labelled \
                 {label} ({}); close it if it did, and try again once it is closed",
                if one_pane { "pane" } else { "tab" },
                ours.join(", ")
            ))
        }
    }
}

/// Whether a program of a `process` result runs in `worktree`, as far as Rex says where.
fn runs_in(process: &Value, worktree: &Path) -> bool {
    process_dirs(process).any(|cwd| super::reply::path_within(Path::new(cwd), worktree))
}

/// The directories of the programs in a `process` result, as far as Rex says.
fn process_dirs(process: &Value) -> impl Iterator<Item = &str> {
    let ancestors = process.get("ancestors").and_then(Value::as_array);
    ["foreground", "child"]
        .iter()
        .filter_map(|entry| process.get(entry))
        .chain(ancestors.into_iter().flatten())
        .filter_map(|entry| entry.get("cwd")?.as_str())
}

/// [`agent_block`], then [`pane_agent`] on the block it found, reading the block's label and
/// session from the listing that found it instead of listing the session's blocks again.
pub fn find_agent(
    program: &Path,
    workspace_id: &str,
    agent: Option<&str>,
    worktree: &Path,
) -> Result<FoundAgent, RootPaneError> {
    match find_agent_entry(program, workspace_id, agent, Some(worktree))? {
        Some(entry) => read_entry(program, entry),
        None => Err(no_agent_block(program, workspace_id, agent)?),
    }
}

/// The agent in the block `entry`.
fn read_entry(program: &Path, entry: AgentEntry) -> Result<FoundAgent, RootPaneError> {
    let (read, label) = block_agent(program, &entry.session, &entry.block, entry.label)
        .map_err(RootPaneError::Failed)?;
    Ok(FoundAgent {
        pane: pane_id(&entry.session, &entry.block),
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
    worktree: &Path,
) -> Result<FoundAgent, FocusError> {
    if let Some(entry) = find_agent_entry(program, workspace_id, Some(agent), Some(worktree))? {
        return Ok(read_entry(program, entry)?);
    }
    let at = workspace(workspace_id).map_err(FocusError::Host)?;
    match without_agent(program, at, Some(agent))? {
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
    match without_agent(program, workspace(workspace_id)?, agent)? {
        Leftover::Empty | Leftover::Idle { .. } => Ok(RootPaneError::WorkspaceGone(format!(
            "rex {} {workspace_id} has no {} block and nothing else runs there",
            noun(workspace_id),
            agent.unwrap_or("agent")
        ))),
        Leftover::Busy { block, process } => Ok(busy_block(workspace_id, agent, &block, &process)),
    }
}

/// What a recorded workspace id names: `tab`, `pane`, or `session` for a record from before tabs.
fn noun(workspace_id: &str) -> &'static str {
    AgentHost::noun_of(workspace_id)
}

/// What an open tab (or legacy session) holds once its agent block is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Leftover {
    /// No block at all.
    Empty,
    /// Every block holds a bare shell, an exited program, or another task's agent; `anchor` is the
    /// pane of the first one, another task's only when there is nothing else.
    Idle { anchor: String },
    /// `block` (its label, else its id) runs `process`, which may be the agent renamed.
    Busy { block: String, process: String },
}

/// Ask every block of the tab (or legacy session) `at` what it runs, for one with no agent
/// block. Of a recorded pane only that one is asked: its neighbours are not the agent's, and neither
/// is a block labelled for another task than `agent`'s in its tab. A block that closes meanwhile is
/// skipped; a tab that closes meanwhile is gone. A block Rex cannot answer for refuses: it may be the
/// agent.
fn without_agent(
    program: &Path,
    at: Workspace,
    agent: Option<&str>,
) -> Result<Leftover, RootPaneError> {
    let (session, blocks) = workspace_blocks(program, at)
        .map_err(RootPaneError::Failed)?
        .ok_or_else(|| RootPaneError::WorkspaceGone(format!("rex {} not found", described(at))))?;
    let session = session.as_str();
    let ours = agent.and_then(labelled_task);
    let (mut anchor, mut neighbour) = (None, None);
    for entry in &blocks {
        let Some(block) = id_of(entry) else {
            continue;
        };
        if matches!(at.place, Place::Pane(recorded) if recorded != block) {
            continue;
        }
        let pane = pane_id(session, block);
        if label_of(entry).is_some_and(super::review::is_review_label) {
            anchor.get_or_insert(pane);
            continue;
        }
        let named = label_of(entry).and_then(labelled_task);
        if !matches!(at.place, Place::Pane(_)) && ours.is_some() && named.is_some() && named != ours
        {
            neighbour.get_or_insert(pane);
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
    Ok(anchor
        .or(neighbour)
        .map_or(Leftover::Empty, |anchor| Leftover::Idle { anchor }))
}

/// `tab <id>`, `pane <id>`, or `session <id>` for a record from before tabs.
fn described(at: Workspace) -> String {
    match at.place {
        Place::Tab(window) => format!("tab {}", tab_id(at.session, window)),
        Place::Pane(block) => format!("pane {}", pane_id(at.session, block)),
        Place::Session => format!("session {}", at.session),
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
    worktree: Option<&Path>,
) -> Result<Option<String>, RootPaneError> {
    Ok(find_agent_entry(program, workspace_id, agent, worktree)?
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
    worktree: Option<&Path>,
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
    let entry = agent_among(program, (&session, &blocks), at, named(agent), worktree)?;
    Ok(entry.and_then(|entry| {
        Some(AgentEntry {
            block: id_of(entry)?.to_string(),
            label: label_of(entry).map(str::to_string),
            session,
        })
    }))
}

/// The task number in the agent name `agent`, and that name, for [`agent_among`]. A name that is none
/// stands for itself, so it finds nobody and never anyone.
fn named(agent: Option<&str>) -> (Option<&str>, Option<&str>) {
    (agent.map(|agent| agent_task(agent).unwrap_or(agent)), agent)
}

/// The block of the agent of `task` among the `blocks` of the workspace `at`, now in `session`: of
/// several the one labelled exactly `agent`. Without a task it is any agent's. A recorded pane is
/// it while it is labelled for the task. Once it is not, only a pane that names the task and runs in
/// its `worktree` can be: another board has a task of the same number, and without `task` and
/// `worktree` a neighbour may be anyone's. One that may run there fails, naming it.
fn agent_among<'a>(
    program: &Path,
    (session, blocks): (&str, &'a [Value]),
    at: Workspace,
    (task, agent): (Option<&str>, Option<&str>),
    worktree: Option<&Path>,
) -> Result<Option<&'a Value>, RootPaneError> {
    let of_task =
        |label: &str| agent_task(label).is_some_and(|found| task.is_none_or(|task| task == found));
    let Place::Pane(recorded) = at.place else {
        let mut found: Vec<_> = blocks
            .iter()
            .filter(|block| label_of(block).is_some_and(of_task))
            .collect();
        found.sort_by_key(|block| label_of(block) != agent);
        // The only one is the agent, wherever it works by now. Of several, another board may have
        // opened one for its own task of the same number.
        if let (Some(_), Some(worktree), 2..) = (task, worktree, found.len()) {
            found = likeliest(program, session, found, worktree).map_err(RootPaneError::Failed)?;
        }
        return Ok(found.into_iter().next());
    };
    let own = block_by_id(blocks, recorded).filter(|block| label_of(block).is_some_and(of_task));
    let (None, Some(_), Some(worktree)) = (own, task, worktree) else {
        return Ok(own);
    };
    let mut others: Vec<_> = blocks
        .iter()
        .filter(|block| label_of(block).is_some_and(of_task))
        .collect();
    others.sort_by_key(|block| label_of(block) != agent);
    for block in others {
        let pane = pane_id(session, id_of(block).unwrap_or_default());
        let label = label_of(block).unwrap_or_default();
        if runs_here(program, &pane, label, worktree).map_err(RootPaneError::Failed)? {
            return Ok(Some(block));
        }
    }
    Ok(None)
}

/// Those of `panes` in `session` that may be of the task with this `worktree`, the likeliest first:
/// one that runs in it, one that Rex cannot place, one that runs nothing. Another board may have a
/// task of the same number, and its panes run elsewhere.
fn likeliest<'a>(
    program: &Path,
    session: &str,
    panes: Vec<&'a Value>,
    worktree: &Path,
) -> Result<Vec<&'a Value>, String> {
    let mut found = Vec::new();
    for block in panes {
        let pane = pane_id(session, id_of(block).unwrap_or_default());
        let rank = match runs_where(program, &pane, worktree)? {
            RunsWhere::Inside => 0,
            RunsWhere::Unknown => 1,
            RunsWhere::Nothing => 2,
            RunsWhere::Elsewhere => continue,
        };
        found.push((rank, block));
    }
    found.sort_by_key(|(rank, _)| *rank);
    Ok(found.into_iter().map(|(_, block)| block).collect())
}

/// Where the program of a pane runs, seen from a dispatch's worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunsWhere {
    Inside,
    Elsewhere,
    /// It runs, and Rex does not say where.
    Unknown,
    /// Nothing runs in the pane, or it closed.
    Nothing,
}

/// Where what `pane` holds runs, seen from `worktree`.
fn runs_where(program: &Path, pane: &str, worktree: &Path) -> Result<RunsWhere, String> {
    match pane_process(program, pane) {
        Ok(process) => runs_where_in(program, pane, &process, worktree),
        Err(RootPaneError::WorkspaceGone(_)) => Ok(RunsWhere::Nothing),
        Err(RootPaneError::Failed(reason)) => Err(reason),
    }
}

/// [`runs_where`] for a `process` result of `pane`. Rex reads no directory from the root-owned
/// `login` it starts a command under on macOS: then the agent's own resume record tells.
fn runs_where_in(
    program: &Path,
    pane: &str,
    process: &Value,
    worktree: &Path,
) -> Result<RunsWhere, String> {
    if foreground(process)?.is_none() {
        return Ok(RunsWhere::Nothing);
    }
    let mut dirs: Vec<String> = process_dirs(process).map(str::to_string).collect();
    if dirs.is_empty() {
        dirs = resume_dirs(program, pane)?;
    }
    Ok(
        match dirs.iter().any(|dir| is_in(Path::new(dir), worktree)) {
            true => RunsWhere::Inside,
            false if dirs.is_empty() => RunsWhere::Unknown,
            false => RunsWhere::Elsewhere,
        },
    )
}

/// Whether the program of `pane`, labelled `label` for a task, runs in that task's `worktree`. One
/// that may refuses, naming the pane.
fn runs_here(program: &Path, pane: &str, label: &str, worktree: &Path) -> Result<bool, String> {
    match runs_where(program, pane, worktree)? {
        RunsWhere::Inside => Ok(true),
        RunsWhere::Elsewhere | RunsWhere::Nothing => Ok(false),
        RunsWhere::Unknown => Err(may_run_here(pane, label, worktree)),
    }
}

fn may_run_here(pane: &str, label: &str, worktree: &Path) -> String {
    format!(
        "tsk cannot tell whether {label} in rex pane {pane} runs in {}; close that pane if it does, \
         and try again once it is closed",
        worktree.display()
    )
}

/// The directories an agent in `pane` reported to resume in. A Rex that cannot say has none.
fn resume_dirs(program: &Path, pane: &str) -> Result<Vec<String>, String> {
    let (session, block) = split_pane(pane)?;
    let method = "program_resume_records";
    let output = rex(
        program,
        &["block", "call", "-s", session, "-b", block, method],
    )?;
    let records = rex_json(output).unwrap_or_default();
    let records = records.get("records").and_then(Value::as_array);
    Ok(records
        .into_iter()
        .flatten()
        .filter_map(|record| record.get("cwd")?.as_str())
        .map(str::to_string)
        .collect())
}

/// Whether `dir` is in `worktree`, which may be deleted by now.
pub(super) fn is_in(dir: &Path, worktree: &Path) -> bool {
    if worktree.exists() {
        return super::reply::path_within(dir, worktree);
    }
    let resolved = super::system::git::canonical_cleanup_path(worktree);
    dir.starts_with(worktree) || resolved.is_ok_and(|worktree| dir.starts_with(worktree))
}

/// The number of the task whose agent or reviewer a pane labelled `label` is for.
pub(super) fn labelled_task(label: &str) -> Option<&str> {
    agent_task(label).or_else(|| super::review::reviewed_task(label))
}

/// The number in `t<digits>-<profile>`, the label [`super::agent_name`] gives.
pub(super) fn agent_task(label: &str) -> Option<&str> {
    let (number, profile) = split_agent_name(label)?;
    (!profile.is_empty()).then_some(number)
}

/// The number and the profile in `t<digits>-<profile>`, or in the prefix `t<digits>-` of it.
pub(super) fn split_agent_name(name: &str) -> Option<(&str, &str)> {
    let (number, profile) = name.strip_prefix('t')?.split_once('-')?;
    let digits = !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit());
    digits.then_some((number, profile))
}

/// Whether `label` is one that [`super::agent_name`] gives.
pub fn is_agent_label(label: &str) -> bool {
    agent_task(label).is_some()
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
    let Some(pane) = find_agent_block(program, workspace_id, agent, Some(worktree))? else {
        return match without_agent(program, workspace(workspace_id)?, agent)? {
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

/// Whether the recorded tab, pane, or legacy session is still open. One that never opened is not.
pub fn workspace_exists(program: &Path, workspace_id: &str) -> Result<bool, String> {
    if workspace_id.starts_with(PENDING_PREFIX) {
        return Ok(false);
    }
    let at = workspace(workspace_id)?;
    match at.place {
        Place::Tab(window) => Ok(locate_window(program, at.session, window)?.is_some()),
        Place::Pane(_) | Place::Session => Ok(workspace_blocks(program, at)?.is_some()),
    }
}

/// Whether a dispatch still has something open: its workspace, or reviewers of task `number` in its
/// `worktree` that outlived the recorded pane they were opened beside.
pub fn dispatch_open(
    program: &Path,
    workspace_id: &str,
    number: Option<u64>,
    worktree: &Path,
) -> Result<bool, String> {
    if workspace_exists(program, workspace_id)? {
        return Ok(true);
    }
    match number.filter(|_| names_pane(workspace_id)) {
        Some(number) => {
            let reviewers = reviewer_panes(program, number, worktree)?;
            Ok(!reviewers.ours.is_empty() || !reviewers.unsure.is_empty())
        }
        None => Ok(false),
    }
}

/// The panes labelled for reviewers of a task, in any session.
#[derive(Default)]
struct ReviewerPanes {
    /// Their reviewer runs in the task's worktree.
    ours: Vec<String>,
    /// Rex does not say where their reviewer runs: each as its label and pane.
    unsure: Vec<String>,
}

fn reviewer_panes(program: &Path, number: u64, worktree: &Path) -> Result<ReviewerPanes, String> {
    let mut found = ReviewerPanes::default();
    let of_task = |label: &str| super::review::is_review_of(label, number);
    for (_, pane, label) in labelled_blocks(program, of_task)? {
        match runs_where(program, &pane, worktree)? {
            RunsWhere::Inside => found.ours.push(pane),
            RunsWhere::Unknown => found.unsure.push(format!("{label} in rex pane {pane}")),
            RunsWhere::Elsewhere | RunsWhere::Nothing => {}
        }
    }
    Ok(found)
}

/// Close every pane where a reviewer of task `number` runs in `worktree`, in any session: the tab
/// they were opened in may be shared, and the pane they were opened beside may be gone. One that
/// may run there stays open and is named: a reviewer blocks nothing.
pub fn close_reviewers(
    program: &Path,
    number: u64,
    worktree: &Path,
) -> Result<WorkspaceClosed, String> {
    let mut done = WorkspaceClosed::default();
    for _ in 0..3 {
        let mut moved = false;
        let reviewers = reviewer_panes(program, number, worktree)?;
        for pane in reviewers.ours {
            let (session, block) = split_pane(&pane)?;
            let closed = close_block_in(program, session, block)?;
            done.closed |= closed;
            moved |= !closed;
        }
        if !moved {
            done.left = (!reviewers.unsure.is_empty()).then(|| {
                format!(
                    "left {} open: tsk cannot tell whether it runs in {}",
                    reviewers.unsure.join(", "),
                    worktree.display()
                )
            });
            return Ok(done);
        }
    }
    Err(format!(
        "T{number}'s reviewer panes kept moving while tsk closed them; close them yourself"
    ))
}

/// Close the recorded workspace of task `number`, whose agent works in `worktree`: the agent's tab
/// ([`close_agent_tab`]) or pane, never the session around it. A session a dispatch from before tabs
/// opened closes only while it is plainly that task's alone. One already gone is closed.
pub fn close_workspace(
    program: &Path,
    here: &RexHere,
    workspace_id: &str,
    task: (u64, &Path),
    closing: Closing,
) -> Result<WorkspaceClosed, String> {
    if workspace_id.starts_with(PENDING_PREFIX) {
        return Ok(WorkspaceClosed::whole());
    }
    let at = workspace(workspace_id)?;
    match (at.place, closing) {
        (Place::Tab(window), _) => close_agent_tab(program, at, window, task, here, closing),
        (Place::Pane(block), _) => close_agent_pane(program, at, block, task, closing),
        (Place::Session, Closing::Dispatch) => {
            close_legacy_session(program, at.session, task.0).map(|()| WorkspaceClosed::whole())
        }
        (Place::Session, Closing::Launch) => Err(format!(
            "rex session {} is a dispatch from before tabs; close it yourself if its work is done",
            at.session
        )),
    }
}

/// Why an agent's tab or pane closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Closing {
    /// Its dispatch is cleaned up, the task's reviewers with it.
    Dispatch,
    /// Its launch is taken back, and only what that opened closes: reviewers stay.
    Launch,
}

/// Close the recorded tab `window` of task `number`, wherever it is now. An agent that runs tsk in its
/// own tab may have opened another task's agent there, and the board may run there: while the tab
/// holds a pane labelled for another task, or the one tsk runs in, only the task's own panes close, and
/// what is left is named.
fn close_agent_tab(
    program: &Path,
    at: Workspace,
    window: &str,
    (number, worktree): (u64, &Path),
    here: &RexHere,
    closing: Closing,
) -> Result<WorkspaceClosed, String> {
    let mut done = WorkspaceClosed::default();
    let ours = number.to_string();
    for _ in 0..3 {
        let Some((session, blocks)) = workspace_blocks(program, at)? else {
            return Ok(WorkspaceClosed::whole());
        };
        let theirs = theirs(program, (&session, &blocks), number, worktree)?;
        let others = neighbours(&blocks, &ours, &theirs, here);
        if others.is_empty() {
            close_tab(program, &session, window)?;
            return Ok(WorkspaceClosed::whole());
        }
        let tab = tab_id(&session, window);
        let found = (session.as_str(), blocks.as_slice());
        if closing == Closing::Dispatch {
            let reviewers = close_reviewers(program, number, worktree)?;
            done.closed |= reviewers.closed;
            done.left = reviewers.left;
            done.closed |= close_exited_reviewers(program, found, None, number, worktree)?;
        }
        let own = own_agent_panes(program, found, (&ours, &theirs), here, worktree)?;
        // The agent was just started there, so not finding it is unsure.
        if own.is_empty() && closing == Closing::Launch {
            return Err(format!(
                "rex tab {tab} holds {}, and tsk cannot tell which pane this launch opened; close \
                 that pane yourself",
                others.join(", ")
            ));
        }
        let mut moved = false;
        for block in own {
            let closed = close_block_in(program, &session, block)?;
            done.closed |= closed;
            moved |= !closed;
        }
        if !moved {
            let stays = format!("rex tab {tab} stays open: it holds {}", others.join(", "));
            done.left = super::cleanup::join_warnings(done.left, Some(stays));
            return Ok(done);
        }
    }
    Err(format!(
        "rex {} kept moving while tsk closed it; close it yourself",
        described(at)
    ))
}

/// The agents among the `blocks` of a tab that are another board's, for its own task `number`: of
/// several with that number, those that run outside the `worktree`. Refuses while Rex cannot say where
/// one runs.
fn theirs<'a>(
    program: &Path,
    (session, blocks): (&str, &'a [Value]),
    number: u64,
    worktree: &Path,
) -> Result<Vec<&'a str>, String> {
    let ours = number.to_string();
    let agents: Vec<(&str, &str)> = blocks
        .iter()
        .filter_map(|block| Some((id_of(block)?, label_of(block)?)))
        .filter(|(_, label)| agent_task(label) == Some(&ours))
        .collect();
    let mut theirs = Vec::new();
    if agents.len() < 2 {
        return Ok(theirs);
    }
    for (block, label) in agents {
        let pane = pane_id(session, block);
        match runs_where(program, &pane, worktree)? {
            RunsWhere::Elsewhere => theirs.push(block),
            RunsWhere::Unknown => return Err(may_run_here(&pane, label, worktree)),
            RunsWhere::Inside | RunsWhere::Nothing => {}
        }
    }
    Ok(theirs)
}

/// What the `blocks` of the tab of the task `ours` hold that is not the task's, by name: panes
/// labelled for another task, those that are `theirs` ([`theirs`]), and the one tsk runs in unless
/// that is labelled for this one.
fn neighbours<'a>(
    blocks: &'a [Value],
    ours: &str,
    theirs: &[&str],
    here: &RexHere,
) -> Vec<&'a str> {
    let is_theirs = |block: &Value| id_of(block).is_some_and(|id| theirs.contains(&id));
    let other = |block: &'a Value| match label_of(block).and_then(labelled_task) {
        Some(task) => label_of(block).filter(|_| task != ours || is_theirs(block)),
        None => is_here(block, here).then_some("the pane tsk runs in"),
    };
    blocks.iter().filter_map(other).collect()
}

/// Whether tsk runs in `block`.
fn is_here(block: &Value, here: &RexHere) -> bool {
    here.pane().is_some_and(|pane| id_of(block) == Some(pane))
}

/// The panes of the agent of the task `ours` among the `blocks` of its own tab, which it shares by
/// now. The only one labelled for the task, without `theirs` ([`theirs`]), is its agent's. Of several, the ones that run in its
/// `worktree` are. With none, a program there that is no task's may be the agent under another label,
/// and refuses.
fn own_agent_panes<'a>(
    program: &Path,
    (session, blocks): (&str, &'a [Value]),
    (ours, theirs): (&str, &[&str]),
    here: &RexHere,
    worktree: &Path,
) -> Result<Vec<&'a str>, String> {
    let labelled: Vec<(&str, &str)> = blocks
        .iter()
        .filter_map(|block| Some((id_of(block)?, label_of(block)?)))
        .filter(|(block, label)| agent_task(label) == Some(ours) && !theirs.contains(block))
        .collect();
    if let [(only, _)] = labelled.as_slice() {
        return Ok(vec![only]);
    }
    if labelled.is_empty() {
        refuse_unlabelled_agent(program, (session, blocks), here, worktree)?;
    }
    let mut own = Vec::new();
    for (block, label) in labelled {
        let pane = pane_id(session, block);
        match runs_where(program, &pane, worktree)? {
            RunsWhere::Inside | RunsWhere::Nothing => own.push(block),
            RunsWhere::Elsewhere => {}
            RunsWhere::Unknown => return Err(may_run_here(&pane, label, worktree)),
        }
    }
    Ok(own)
}

/// Refuse when one of `blocks` that is labelled for no task runs a program that is in `worktree`, or
/// may be. The one tsk itself runs in is no agent's.
fn refuse_unlabelled_agent(
    program: &Path,
    (session, blocks): (&str, &[Value]),
    here: &RexHere,
    worktree: &Path,
) -> Result<(), String> {
    for block in blocks {
        let label = label_of(block).unwrap_or_default();
        if labelled_task(label).is_some() || is_here(block, here) {
            continue;
        }
        let pane = pane_id(session, id_of(block).unwrap_or_default());
        let process = match pane_process(program, &pane) {
            Ok(process) => process,
            Err(RootPaneError::WorkspaceGone(_)) => continue,
            Err(RootPaneError::Failed(reason)) => return Err(reason),
        };
        if let BlockProgram::Busy { process: name } = leftover_program(&process)? {
            if runs_where_in(program, &pane, &process, worktree)? != RunsWhere::Elsewhere {
                return Err(format!(
                    "rex pane {pane} runs {name}, which may be the agent or another program in the \
                     task's worktree; quit it or close that pane, and try again"
                ));
            }
        }
    }
    Ok(())
}

/// Close the panes among `blocks` of reviewers of task `number` that have exited, but not `except`:
/// they run nowhere, so only the tab leads to them. Whether one was closed.
fn close_exited_reviewers(
    program: &Path,
    (session, blocks): (&str, &[Value]),
    except: Option<&str>,
    number: u64,
    worktree: &Path,
) -> Result<bool, String> {
    let mut any = false;
    let reviewers = blocks
        .iter()
        .filter(|block| {
            label_of(block).is_some_and(|label| super::review::is_review_of(label, number))
        })
        .filter_map(id_of)
        .filter(|id| Some(*id) != except);
    for id in reviewers {
        let pane = pane_id(session, id);
        if runs_where(program, &pane, worktree)? == RunsWhere::Nothing {
            any |= close_block_in(program, session, id)?;
        }
    }
    Ok(any)
}

/// Close the recorded pane `recorded` of task `number`, wherever it is now, with the task's reviewer
/// panes ([`close_reviewers`], and those in the tab whose reviewer has exited) and the pane its
/// agent runs in when that is another one in the tab. The tab and everything else in it stay. For a
/// launch taken back, only the recorded pane closes. One that is gone is closed.
///
/// The recorded pane goes last: only it leads to the agent's other one, for a close that has to be
/// repeated.
fn close_agent_pane(
    program: &Path,
    at: Workspace,
    recorded: &str,
    (number, worktree): (u64, &Path),
    closing: Closing,
) -> Result<WorkspaceClosed, String> {
    let mut done = match closing {
        Closing::Dispatch => close_reviewers(program, number, worktree)?,
        Closing::Launch => WorkspaceClosed::default(),
    };
    for _ in 0..3 {
        let Some((session, blocks)) = workspace_blocks(program, at)? else {
            return Ok(done);
        };
        if closing == Closing::Dispatch {
            let task = number.to_string();
            let found = (session.as_str(), blocks.as_slice());
            done.closed |=
                close_exited_reviewers(program, found, Some(recorded), number, worktree)?;
            let agent = agent_among(program, found, at, (Some(&task), None), Some(worktree))
                .map_err(|error| error.to_string())?;
            // One that is gone has closed by itself, or moved with the recorded pane.
            if let Some(block) = agent.and_then(id_of).filter(|block| *block != recorded) {
                done.closed |= close_block_in(program, &session, block)?;
            }
        }
        if close_block_in(program, &session, recorded)? {
            done.closed = true;
            return Ok(done);
        }
    }
    Err(format!(
        "rex {} kept moving while tsk closed it; close it yourself",
        described(at)
    ))
}

/// Close `block` in `session`: `false` when Rex finds no such block there. Rex closes a floating
/// layer with its last pane, a minimized one too.
fn close_block_in(program: &Path, session: &str, block: &str) -> Result<bool, String> {
    let request = json!({"session_id": session, "block_id": block}).to_string();
    closed(rex(program, &["api", "call", "block.close", &request])?)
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

/// Close the tab `window`, last seen in `session`, wherever it is now. One that no
/// session holds is closed. A close that finds the tab gone looks it up again before believing
/// it: a tab moved meanwhile would otherwise keep its agent running in a worktree cleanup is
/// about to remove.
fn close_tab(program: &Path, session: &str, window: &str) -> Result<(), String> {
    let mut now = session.to_string();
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
    closed(rex(
        program,
        &["api", "call", "session.close_window", &request],
    )?)
}

/// What a close answered: `false` when there was nothing to close.
fn closed(output: Output) -> Result<bool, String> {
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
            agent_block(Path::new("rex"), "w9", None, None),
            Err(RootPaneError::Failed(_))
        ));
        assert!(kill_session(Path::new("rex"), "w9").is_err());
        let here = RexHere::default();
        let task = (1, Path::new("/w"));
        let closed = close_workspace(Path::new("rex"), &here, "w9", task, Closing::Launch);
        assert!(closed.is_err());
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
                place: Place::Tab("window:01b2"),
            })
        );
        assert_eq!(
            workspace("session:01a1"),
            Ok(Workspace {
                session: "session:01a1",
                place: Place::Session,
            })
        );
        assert_eq!(
            workspace("session:01a1/block:01b2"),
            Ok(Workspace {
                session: "session:01a1",
                place: Place::Pane("block:01b2"),
            })
        );
        for refused in [
            "session:a/window:b/c",
            "session:a/block:b/c",
            "session:a/shell",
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
