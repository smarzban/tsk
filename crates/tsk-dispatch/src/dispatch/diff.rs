//! Open the configured diff tool (`[diff] command`) on a dispatched task's worktree.
//!
//! The board opens it in a pane beside itself, and `tsk diff` runs it in the terminal it was
//! given in. Neither touches the store or the task's status.

use std::path::PathBuf;
use std::process::{Command, ExitStatus};
use std::sync::{Arc, Mutex};

use crate::agents::{find_unix_program, DiffSettings, RenderContext, RenderedLaunch};
use crate::domain::{AgentHost, Dispatch, Task};

use super::{
    launcher::{launcher_command, own_launcher, powershell_launch_line, sh_launch_line},
    naming::{agent_name, rendered_artifacts, rendered_steps},
    reply::sits_where_dispatched,
    rex, DispatchHost, HostKind, HostPlatform, PaneAgent,
};

/// Why a joined device's board opens no diff.
pub const DIFF_ELSEWHERE: &str = "a diff opens only on the board's own machine";

/// Why no diff tool opened. Nothing changed on the task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffError {
    UnknownTask,
    SoftDeleted,
    /// `[diff]` has no command.
    NotConfigured,
    /// `config.toml` or its `[diff]` table cannot be used.
    Config(String),
    NotDispatched,
    Cleaned,
    OtherMachine,
    WorktreeMissing(String),
    /// The command names `{base_commit}`, and the record is from before tsk kept it.
    NoBaseCommit,
    /// The command names `{base}`, and the record has none.
    NoBase,
    ProgramNotFound(String),
    /// The board is in neither Herdr nor Rex.
    NoHost,
    Host(String),
    /// `tsk diff`: the tool ran and did not end well.
    ToolFailed(String),
    Store(String),
}

impl DiffError {
    /// The stable code `tsk diff` refuses with.
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownTask => "unknown-task",
            Self::SoftDeleted => "soft-deleted-task",
            Self::NotConfigured => "no-diff-command",
            Self::Config(_) => "diff-config",
            Self::NotDispatched => "not-dispatched",
            Self::Cleaned => "already-cleaned",
            Self::OtherMachine => "other-machine",
            Self::WorktreeMissing(_) => "worktree-missing",
            Self::NoBaseCommit => "no-base-commit",
            Self::NoBase => "no-base",
            Self::ProgramNotFound(_) => "program-not-found",
            Self::NoHost => "no-host",
            Self::Host(_) => "host-failed",
            Self::ToolFailed(_) => "diff-failed",
            Self::Store(_) => "store-error",
        }
    }

    /// The line for the task called `task`, such as `T12`.
    pub fn message(&self, task: &str) -> String {
        match self {
            Self::UnknownTask => format!("{task} is not on the board"),
            Self::SoftDeleted => format!("{task} is deleted"),
            Self::NotConfigured => {
                "no diff tool is set: add [diff] command to config.toml".to_string()
            }
            Self::NotDispatched => format!("{task} has no dispatch, so no worktree to diff"),
            Self::Cleaned => format!("{task}'s worktree was cleaned up"),
            Self::OtherMachine => format!("{task}'s worktree is on another machine"),
            Self::WorktreeMissing(path) => format!("{task}'s worktree {path} is missing"),
            Self::NoBaseCommit => format!("{task}'s dispatch has no start commit on record"),
            Self::NoBase => format!("{task}'s dispatch has no base branch on record"),
            Self::ProgramNotFound(program) => format!("diff tool {program} was not found"),
            Self::NoHost => {
                format!("opening a diff works inside Herdr or Rex: run tsk diff {task}")
            }
            Self::Config(reason)
            | Self::Host(reason)
            | Self::ToolFailed(reason)
            | Self::Store(reason) => reason.clone(),
        }
    }
}

/// What a diff is opened from, handed to [`DispatchHost::begin_diff`].
#[derive(Debug, Clone)]
pub struct DiffRequest {
    pub number: u64,
    pub task: Task,
    pub settings: DiffSettings,
    pub host_kind: HostKind,
}

impl DiffRequest {
    /// Refuse what the task and the settings alone rule out: no disk, no host.
    pub fn new(
        task: &Task,
        settings: DiffSettings,
        host_kind: HostKind,
    ) -> Result<Self, DiffError> {
        if task.soft_deleted {
            return Err(DiffError::SoftDeleted);
        }
        let record = task.dispatch.as_ref().ok_or(DiffError::NotDispatched)?;
        if record.cleaned {
            return Err(DiffError::Cleaned);
        }
        if record.env.is_some() {
            return Err(DiffError::OtherMachine);
        }
        if settings.command.is_empty() {
            return Err(DiffError::NotConfigured);
        }
        if settings.uses_base_commit() && record.base_commit.is_none() {
            return Err(DiffError::NoBaseCommit);
        }
        if settings.uses_base() && record.base.is_none() {
            return Err(DiffError::NoBase);
        }
        Ok(Self {
            number: task.number.ok_or(DiffError::NotDispatched)?,
            task: task.clone(),
            settings,
            host_kind,
        })
    }

    fn record(&self) -> &Dispatch {
        self.task.dispatch.as_ref().expect("checked in new")
    }
}

/// A command ready to run in the task's worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedDiff {
    pub argv: Vec<String>,
    pub worktree: PathBuf,
    /// The command asked for the agent's pane and no agent runs: the tool was not told of one.
    pub agent_gone: bool,
}

/// The diff tool that opened beside the board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedDiff {
    /// As [`PreparedDiff::agent_gone`].
    pub agent_gone: bool,
}

/// Handle for a diff opening off the board's event loop.
#[derive(Debug, Clone, Default)]
pub struct DiffJob(Arc<Mutex<Option<Result<OpenedDiff, DiffError>>>>);

impl DiffJob {
    pub fn finish(&self, result: Result<OpenedDiff, DiffError>) {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
    }

    pub fn take(&self) -> Option<Result<OpenedDiff, DiffError>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }
}

/// The argv for `request`, with its program found and its agent looked up. The host is asked
/// only when the command names `{agent_pane}`.
pub fn prepare_diff(
    request: &DiffRequest,
    host: &mut impl DispatchHost,
) -> Result<PreparedDiff, DiffError> {
    let record = request.record();
    let worktree = PathBuf::from(&record.worktree);
    if !worktree.is_dir() {
        return Err(DiffError::WorktreeMissing(record.worktree.clone()));
    }
    let program = &request.settings.command[0];
    let program = match host.platform() {
        HostPlatform::Unix => {
            find_unix_program(program, std::env::var_os("PATH").as_deref(), &worktree)
                .ok_or_else(|| DiffError::ProgramNotFound(program.clone()))?
                .to_string_lossy()
                .into_owned()
        }
        // The launcher resolves it, and says so in the pane when it cannot.
        HostPlatform::Windows => program.clone(),
    };
    let wants_agent = request.settings.uses_agent_pane();
    let agent_pane = wants_agent.then(|| agent_pane(request, host)).flatten();
    let steps = rendered_steps(&request.task);
    let artifacts = rendered_artifacts(&request.task);
    let base = record
        .base
        .as_deref()
        .map(|base| crate::git_base::short_name_for_remote(base, record.base_remote.as_deref()))
        .unwrap_or_default();
    let mut argv = request.settings.render(
        &RenderContext {
            number: request.number,
            title: &request.task.title,
            notes: request.task.notes.as_deref().unwrap_or_default(),
            steps: &steps,
            artifacts: &artifacts,
            worktree: &record.worktree,
            branch: &record.branch,
            base: &base,
        },
        record.base_commit.as_deref().unwrap_or_default(),
        agent_pane.as_deref(),
    );
    argv[0] = program;
    Ok(PreparedDiff {
        argv,
        worktree,
        agent_gone: wants_agent && agent_pane.is_none(),
    })
}

/// The live pane of the agent that was dispatched, as its host's own commands name it. Never
/// another agent's: one under any other name counts as none.
fn agent_pane(request: &DiffRequest, host: &mut impl DispatchHost) -> Option<String> {
    let record = request.record();
    let assignee = request.task.dispatched_agent();
    // Only the host it runs in can be asked.
    if assignee.is_empty() || request.host_kind.agent_host() != Some(record.host) {
        return None;
    }
    let expected = agent_name(request.number, assignee);
    let found = host.find_agent(&record.session, Some(&expected)).ok()?;
    let herdr = record.host == AgentHost::Herdr;
    let is_it = match &found.agent {
        PaneAgent::Present { name: Some(name) } => *name == expected,
        // A Herdr restart clears an agent's name.
        PaneAgent::Present { name: None } if herdr => {
            sits_where_dispatched(record, &found.pane, &expected, host).unwrap_or(false)
        }
        PaneAgent::Present { name: None } | PaneAgent::Absent => false,
    };
    is_it.then(|| match record.host {
        AgentHost::Rex => rex::block_id(&found.pane).to_string(),
        AgentHost::Herdr => found.pane,
    })
}

/// Open the tool in a pane beside the one tsk runs in.
pub fn open_diff_with_host(
    request: &DiffRequest,
    host: &mut impl DispatchHost,
) -> Result<OpenedDiff, DiffError> {
    if !request.host_kind.is_hosted() {
        return Err(DiffError::NoHost);
    }
    let prepared = prepare_diff(request, host)?;
    let key = own_launcher(&request.record().session);
    let label = format!("diff-t{}", request.number);
    if let Err(error) = open_pane(&prepared, &key, &label, host) {
        host.remove_launcher(&key);
        return Err(error);
    }
    Ok(OpenedDiff {
        agent_gone: prepared.agent_gone,
    })
}

/// Whether `label` is one of a diff pane: `diff-t<digits>`.
pub(super) fn is_diff_label(label: &str) -> bool {
    label.strip_prefix("diff-t").is_some_and(|number| {
        !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
    })
}

/// Whether `label` is one of a pane tsk opened beside an agent, which is never the agent's own.
pub(super) fn is_side_pane_label(label: &str) -> bool {
    is_diff_label(label) || super::review::is_review_label(label)
}

/// A script that runs the tool, on disk.
struct Viewer {
    /// What a pane's shell is told to run.
    line: String,
    command: Vec<String>,
    /// Where its shell starts. On Windows it would keep the worktree from being removed, so the
    /// script goes there by itself.
    start: PathBuf,
}

fn write_viewer(
    prepared: &PreparedDiff,
    key: &str,
    closes: bool,
    host: &mut impl DispatchHost,
) -> Result<Viewer, DiffError> {
    let refused = |error: super::DispatchError| DiffError::Host(error.to_string());
    let rendered = RenderedLaunch {
        argv: prepared.argv.clone(),
        env: Default::default(),
    };
    let worktree = &prepared.worktree;
    let launcher = host.launcher_path(key).map_err(DiffError::Host)?;
    // The line is checked before anything is written or opened.
    let (script, line, powershell, start) = match host.platform() {
        HostPlatform::Unix => {
            let line = sh_launch_line(&launcher).map_err(refused)?;
            let path = launcher.to_string_lossy();
            let script = match closes {
                true => rendered.shell_viewer_script(&path),
                false => rendered.shell_script(&path),
            };
            (script, line, None, worktree.clone())
        }
        HostPlatform::Windows => {
            let program = &prepared.argv[0];
            if let Some(batch) = host.batch_only_program(program, &rendered.env) {
                let refusal = crate::agents::batch_only_refusal(program, &batch);
                return Err(DiffError::Config(refusal));
            }
            let powershell = host.powershell_path().map_err(DiffError::Host)?;
            let line = powershell_launch_line(&powershell, &launcher).map_err(refused)?;
            let script = rendered.powershell_viewer_script(worktree, closes);
            let start = worktree.parent().unwrap_or(worktree).to_path_buf();
            (script, line, Some(powershell), start)
        }
    };
    host.write_launcher(key, &script).map_err(DiffError::Host)?;
    Ok(Viewer {
        line,
        command: launcher_command(powershell.as_deref(), &launcher),
        start,
    })
}

fn open_pane(
    prepared: &PreparedDiff,
    key: &str,
    label: &str,
    host: &mut impl DispatchHost,
) -> Result<(), DiffError> {
    // A pane that runs a command closes with it. Any other keeps its shell.
    let closes = host.launches_as_command();
    let viewer = write_viewer(prepared, key, closes, host)?;
    let command = closes.then_some(viewer.command.as_slice());
    let pane = host
        .open_pane_here(label, &viewer.start, command)
        .map_err(DiffError::Host)?;
    if !closes {
        if let Err(error) = host.run_in_pane(&pane, &viewer.line) {
            let _ = host.close_review_pane(&pane);
            return Err(DiffError::Host(error));
        }
    }
    Ok(())
}

/// Run the tool in this terminal and wait for it.
pub fn run_diff_here(
    request: &DiffRequest,
    prepared: &PreparedDiff,
    host: &mut impl DispatchHost,
) -> Result<(), DiffError> {
    let name = &prepared.argv[0];
    let key = own_launcher(&request.record().session);
    let mut command = match host.platform() {
        HostPlatform::Unix => {
            let mut command = Command::new(name);
            command
                .args(&prepared.argv[1..])
                .current_dir(&prepared.worktree);
            command
        }
        // PowerShell finds a `.ps1` as well, and a path from the worktree.
        HostPlatform::Windows => {
            let viewer = write_viewer(prepared, &key, false, host)?;
            let mut command = Command::new(&viewer.command[0]);
            command
                .args(&viewer.command[1..])
                .current_dir(&viewer.start);
            command
        }
    };
    crate::process::forget_git_repository(&mut command);
    let ended = wait_for(&mut command);
    if ended.is_err() {
        host.remove_launcher(&key);
    }
    match ended {
        Ok(status) if status.success() || pager_was_quit(status) => Ok(()),
        Ok(status) => Err(DiffError::ToolFailed(format!("{name} ended: {status}"))),
        Err(error) => Err(DiffError::ToolFailed(format!(
            "could not run {name}: {error}"
        ))),
    }
}

/// Whether the tool ended because its reader did: `git diff` does when its pager is quit early.
fn pager_was_quit(status: ExitStatus) -> bool {
    #[cfg(unix)]
    let by_signal = std::os::unix::process::ExitStatusExt::signal(&status) == Some(libc::SIGPIPE);
    #[cfg(not(unix))]
    let by_signal = false;
    by_signal || status.code() == Some(141)
}

/// Run `command` to its end. `ctrl+c` and `ctrl+\` are the tool's: a pager stops a search with
/// one, and must not be left alone with the terminal by a tsk that died of it.
#[cfg(unix)]
fn wait_for(command: &mut Command) -> std::io::Result<ExitStatus> {
    use std::os::unix::process::CommandExt;
    const KEYS: [libc::c_int; 2] = [libc::SIGINT, libc::SIGQUIT];
    // SAFETY: `signal` with these constants changes only what this process does on the two.
    let before = KEYS.map(|key| unsafe { libc::signal(key, libc::SIG_IGN) });
    let restore = move || {
        for (key, action) in KEYS.into_iter().zip(before) {
            // SAFETY: `action` is what `signal` answered for `key`.
            unsafe { libc::signal(key, action) };
        }
    };
    // SAFETY: `signal` may be called between fork and exec, and nothing else is.
    unsafe {
        command.pre_exec(move || {
            restore();
            Ok(())
        });
    }
    let ended = command.status();
    restore();
    ended
}

#[cfg(not(unix))]
fn wait_for(command: &mut Command) -> std::io::Result<ExitStatus> {
    command.status()
}
