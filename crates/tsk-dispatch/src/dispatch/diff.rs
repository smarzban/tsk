//! Open the configured diff tool (`[diff] command`) on a dispatched task's worktree.
//!
//! The board opens it in a pane beside itself, and `tsk diff` runs it in the terminal it was
//! given in. Neither touches the store or the task's status.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use crate::agents::{find_unix_program, DiffSettings, RenderContext, RenderedLaunch};
use crate::domain::{Dispatch, Task};

use super::{
    launcher::{own_launcher, powershell_launch_line, sh_launch_line},
    naming::{agent_name, rendered_artifacts, rendered_steps},
    rex,
    route::owned_elsewhere,
    DispatchHost, HostKind, HostPlatform, PaneAgent,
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
            Self::NoBaseCommit => format!(
                "{task}'s dispatch has no start commit on record: use {{base}} in [diff] command"
            ),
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

impl PreparedDiff {
    /// What to say about an agent that could not be named, if anything.
    pub fn warning(&self, number: u64) -> Option<String> {
        self.agent_gone.then(|| {
            format!("T{number}'s agent is not running: the diff tool may pick another one")
        })
    }
}

/// The diff tool that opened beside the board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedDiff {
    pub pane_id: String,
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
    if assignee.is_empty()
        || !request.host_kind.is_hosted()
        || owned_elsewhere(record, request.host_kind)
    {
        return None;
    }
    let expected = agent_name(request.number, assignee);
    let found = host.find_agent(&record.session, Some(&expected)).ok()?;
    let is_it = match &found.agent {
        PaneAgent::Present { name: Some(name) } => *name == expected,
        // A Herdr restart clears an agent's name and keeps its pane's label.
        PaneAgent::Present { name: None } => found.label.as_deref() == Some(expected.as_str()),
        PaneAgent::Absent => false,
    };
    is_it.then(|| match request.host_kind {
        HostKind::Rex => rex::block_id(&found.pane).to_string(),
        HostKind::Herdr | HostKind::Standalone => found.pane,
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
    let opened = open_pane(&prepared, &key, &label, host);
    if opened.is_err() {
        host.remove_launcher(&key);
    }
    Ok(OpenedDiff {
        pane_id: opened?,
        agent_gone: prepared.agent_gone,
    })
}

fn open_pane(
    prepared: &PreparedDiff,
    key: &str,
    label: &str,
    host: &mut impl DispatchHost,
) -> Result<String, DiffError> {
    let refused = |error: super::DispatchError| DiffError::Host(error.to_string());
    let rendered = RenderedLaunch {
        argv: prepared.argv.clone(),
        env: Default::default(),
    };
    let launcher = host.launcher_path(key).map_err(DiffError::Host)?;
    // The line is checked before anything is written or opened.
    let (script, line, command) = match host.platform() {
        HostPlatform::Unix => {
            let path = launcher.to_string_lossy().into_owned();
            let line = sh_launch_line(&launcher).map_err(refused)?;
            let script = rendered.shell_script(&path);
            (script, line, vec!["/bin/sh".to_string(), path])
        }
        HostPlatform::Windows => {
            if let Some(batch) = host.batch_only_program(&prepared.argv[0], &rendered.env) {
                return Err(DiffError::Config(crate::agents::batch_only_refusal(
                    &prepared.argv[0],
                    &batch,
                )));
            }
            let powershell = host.powershell_path().map_err(DiffError::Host)?;
            let line = powershell_launch_line(&powershell, &launcher).map_err(refused)?;
            let command = [
                &powershell.to_string_lossy(),
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                &launcher.to_string_lossy(),
            ]
            .map(str::to_string)
            .to_vec();
            (rendered.powershell_script(), line, command)
        }
    };
    host.write_launcher(key, &script).map_err(DiffError::Host)?;
    if host.launches_as_command() {
        return host
            .open_pane_here(label, &prepared.worktree, Some(&command))
            .map_err(DiffError::Host);
    }
    let pane = host
        .open_pane_here(label, &prepared.worktree, None)
        .map_err(DiffError::Host)?;
    if let Err(error) = host.run_in_pane(&pane, &line) {
        let _ = host.close_review_pane(&pane);
        return Err(DiffError::Host(error));
    }
    Ok(pane)
}

/// Run the tool in this terminal and wait for it.
pub fn run_diff_here(prepared: &PreparedDiff) -> Result<(), DiffError> {
    let mut command = Command::new(&prepared.argv[0]);
    command
        .args(&prepared.argv[1..])
        .current_dir(&prepared.worktree);
    crate::process::forget_git_repository(&mut command);
    let program = Path::new(&prepared.argv[0]).display();
    match command.status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(DiffError::ToolFailed(format!("{program} ended: {status}"))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(DiffError::ProgramNotFound(program.to_string()))
        }
        Err(error) => Err(DiffError::ToolFailed(format!(
            "could not run {program}: {error}"
        ))),
    }
}
