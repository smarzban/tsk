//! Launch execution, commit, rollback (`undo_launch` / `take_back`), and bulk launch job.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use uuid::Uuid;

use crate::agents::{AgentProfiles, RenderContext};
use crate::domain::{AgentHost, Dispatch, DomainState};

#[cfg(any(test, feature = "test-support"))]
use super::batch::thread_probe;
use super::{
    caps,
    check::{check_with_host, EligibleDispatch},
    cleanup::{
        remove_windows_worktree, BranchDeletion, CleanupError, CleanupInspection, CleanupPreview,
    },
    launcher::{powershell_launch_line, sh_launch_line},
    naming::{
        agent_name, free_branch, rendered_artifacts, rendered_steps, workspace_label, DispatchNames,
    },
    AgentNaming, DispatchError, DispatchHost, DispatchResult, HostKind, HostPlatform,
    OpenSessionError, Reuse, RootPaneError, LONG_PATHS_OFF,
};

/// Launch the cursor task. Domain state changes only after every host command succeeds.
pub fn run_with_host(
    state: &mut DomainState,
    id: Uuid,
    profiles: &AgentProfiles,
    again: bool,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<DispatchResult, DispatchError> {
    run_with_host_base(state, id, profiles, again, host_kind, None, host)
}

/// One-off base overrides do not edit the task's saved preference or an existing dispatch.
#[allow(clippy::too_many_arguments)]
pub fn run_with_host_base(
    state: &mut DomainState,
    id: Uuid,
    profiles: &AgentProfiles,
    again: bool,
    host_kind: HostKind,
    base_override: Option<&str>,
    host: &mut impl DispatchHost,
) -> Result<DispatchResult, DispatchError> {
    let eligible = check_with_host(state, id, profiles, again, host_kind, host)?;
    let launched = launch_with_host(&eligible, base_override, host)?;
    let (record, undo) = (launched.record.clone(), launched.undo.clone());
    commit_launch(state, eligible, launched)
        .map_err(|error| unrecorded(host, &record, &undo, error))
}

/// The next step after a restore refused a launch's record: the launch was taken back.
const RESTORED_LAUNCH_UNDONE: &str = "run it again";
/// The next step after a restore refused a launch's record: an agent or its leftovers remain.
pub(super) const RESTORED_LAUNCH_KEPT: &str = "check or stop it before running again";

/// A launch whose record did not land: take it back, so a retry never starts a second agent
/// beside it, and say whether that worked.
pub fn unrecorded(
    host: &mut impl DispatchHost,
    record: &Dispatch,
    undo: &LaunchUndo,
    error: DispatchError,
) -> DispatchError {
    error.noting(&take_back(host, record, undo).0)
}

/// [`unrecorded`] for a failed record save. A save a restore refused also names the next step:
/// run it again once the launch is undone, otherwise check or stop what stayed first.
pub fn unrecorded_save(
    host: &mut impl DispatchHost,
    record: &Dispatch,
    undo: &LaunchUndo,
    error: &crate::store::StoreError,
) -> DispatchError {
    let (note, undone) = take_back(host, record, undo);
    let note = match (error, undone) {
        (crate::store::StoreError::Restored, true) => format!("{note}: {RESTORED_LAUNCH_UNDONE}"),
        (crate::store::StoreError::Restored, false) => format!("{note}: {RESTORED_LAUNCH_KEPT}"),
        _ => note,
    };
    DispatchError::Store(error.to_string()).noting(&note)
}

/// Undo a launch whose record did not land: what to say about it, and whether it was undone.
fn take_back(host: &mut impl DispatchHost, record: &Dispatch, undo: &LaunchUndo) -> (String, bool) {
    match undo_launch(host, record, undo) {
        // Typed into the recorded workspace's pane: the agent runs there.
        None if undo.created == Created::Nothing => ("the agent may still run".into(), false),
        None => ("launch undone".into(), true),
        Some(left) if left.workspace_open => (
            format!("left behind: {}; the agent may still run", left.what),
            false,
        ),
        Some(left) => (format!("left behind: {}", left.what), false),
    }
}

/// What one launch produced before it is recorded on the task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launched {
    pub record: Dispatch,
    pub naming: Option<AgentNaming>,
    pub warning: Option<String>,
    pub undo: LaunchUndo,
}

/// What a launch created that was not there before it, so a failure after it can take that
/// back ([`undo_launch`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchUndo {
    project: PathBuf,
    created: Created,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Created {
    /// A relaunch typed into the recorded workspace's pane.
    Nothing,
    /// A relaunch opened a workspace on the recorded worktree.
    Workspace,
    /// A worktree and its workspace. `branch_from` is the commit a branch made for this
    /// launch started at; a branch an earlier dispatch recorded stays.
    Worktree { branch_from: Option<String> },
}

/// What an undone launch had to leave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leftover {
    /// What stayed and why, for the error to name.
    pub what: String,
    /// The launch's workspace stayed open, so its agent may still run.
    pub workspace_open: bool,
}

/// Take back what a launch created after it failed, or after its record could not be saved:
/// the workspace, the worktree unless it holds changes, and a branch made for the launch
/// while its tip is still where it started. A worktree that stays still loses its workspace,
/// which stops the agent: with no record, a retry would start a second one beside it.
/// Returns what stayed, or `None` when nothing did.
pub fn undo_launch(
    host: &mut impl DispatchHost,
    record: &Dispatch,
    undo: &LaunchUndo,
) -> Option<Leftover> {
    let workspace = &record.session;
    let noun = AgentHost::noun_of(workspace);
    let worktree = Path::new(&record.worktree);
    let branch_from = match &undo.created {
        Created::Nothing => return None,
        Created::Workspace => {
            return host.close_workspace(workspace).err().map(|error| Leftover {
                what: format!("{noun} {workspace} ({error})"),
                workspace_open: true,
            });
        }
        Created::Worktree { branch_from } => branch_from,
    };
    let both = |reason: String| Leftover {
        what: format!(
            "worktree {} and {noun} {workspace} ({reason})",
            record.worktree
        ),
        workspace_open: true,
    };
    let checkout = |reason: String| Leftover {
        what: format!(
            "worktree {} ({reason}); {noun} {workspace} closed",
            record.worktree
        ),
        workspace_open: false,
    };
    let removed = if host.platform() == HostPlatform::Windows {
        // Closing first ends the agent, so nothing holds the checkout git removes.
        host.close_workspace(workspace)
            .map_err(both)
            .and_then(|()| {
                let preview = CleanupPreview {
                    number: 0,
                    title: String::new(),
                    project: undo.project.clone(),
                    record: record.clone(),
                    inspection: CleanupInspection::default(),
                };
                remove_windows_worktree(host, &preview, false)
                    .map(|()| host.mark_removal(workspace, false))
                    .map_err(|error| checkout(error.reason()))
            })
    } else {
        match host.worktree_dirty(worktree) {
            Ok(false) => host.remove_host_worktree(workspace),
            Ok(true) => Err(CleanupError::DirtyWorktree.reason()),
            Err(error) => Err(error),
        }
        .map_err(|reason| match host.close_workspace(workspace) {
            Ok(()) => checkout(reason),
            Err(error) => both(format!("{reason}; {error}")),
        })
    };
    if let Err(left) = removed {
        return Some(left);
    }
    let tip = branch_from.as_deref()?;
    let branch = |reason: String| Leftover {
        what: format!("branch {} ({reason})", record.branch),
        workspace_open: false,
    };
    match host.delete_branch_at_tip(&undo.project, &record.branch, tip) {
        Ok(BranchDeletion::Removed) => None,
        Ok(BranchDeletion::Kept(reason)) => Some(branch(reason.short().to_string())),
        // Already gone is what was wanted.
        Err(_) if host.branch_tip(&undo.project, &record.branch) == Ok(None) => None,
        Err(error) => Some(branch(error)),
    }
}

/// Create or reuse the worktree and launch the agent in its pane. Touches no task state, so
/// it can run on another thread; [`commit_launch`] records the result.
pub fn launch_with_host(
    eligible: &EligibleDispatch,
    base_override: Option<&str>,
    host: &mut impl DispatchHost,
) -> Result<Launched, DispatchError> {
    let EligibleDispatch {
        number,
        assignee,
        task,
        profile,
        project,
        settings,
        ..
    } = eligible;
    let number = *number;
    let project = project.as_path();
    let platform = host.platform();
    // Validate and load `[dispatch]` (and per-project `worktrees`) before any side effects.
    let dispatch_settings = host
        .dispatch_settings()
        .map_err(DispatchError::AgentConfig)?;
    // Checked before anything is created; an unanswered check stays quiet rather than nag.
    let long_paths_off =
        platform == HostPlatform::Windows && host.long_paths_enabled(project) == Ok(false);
    // The launch line must be safe to type before any worktree or workspace exists.
    let powershell = if platform == HostPlatform::Windows {
        let powershell = host
            .powershell_path()
            .map_err(DispatchError::UnsupportedPlatform)?;
        let launcher = host.launcher_path("check").map_err(DispatchError::Host)?;
        powershell_launch_line(&powershell, &launcher)?;
        // The launcher would refuse in the pane, after the dispatch is recorded. A program
        // name built from a template is left to it.
        if let Some(program) = profile.command.first().filter(|name| !name.contains('{')) {
            if let Some(batch) = host.batch_only_program(program, &profile.env) {
                return Err(DispatchError::AgentConfig(
                    crate::agents::batch_only_refusal(program, &batch),
                ));
            }
        }
        Some(powershell)
    } else {
        let launcher = host.launcher_path("check").map_err(DispatchError::Host)?;
        sh_launch_line(&launcher)?;
        if let Some(refusal) = crate::agents::unix_env_refusal(&profile.env) {
            return Err(DispatchError::AgentConfig(refusal));
        }
        None
    };
    let mut warning = None;
    let mut pane_use = PaneUse::Type;
    let (
        worktree,
        branch,
        base,
        base_ref,
        base_commit,
        base_remote,
        mut workspace_id,
        mut pane_id,
        made,
    ) = if let Some(existing) = task.dispatch.as_ref().filter(|_| eligible.again) {
        if existing.cleaned {
            let label = workspace_label(number, &task.title);
            // The recreated checkout goes under today's root; the record takes its path.
            host.worktree_root(project)
                .map_err(DispatchError::AgentConfig)?;
            // Herdr's create command deliberately handles both cases: it creates a missing
            // branch from the recorded base, or checks out an existing retained branch.
            let recreated = host
                .create_worktree(
                    project,
                    &existing.branch,
                    existing.base_commit.as_deref().or(existing.base.as_deref()),
                    &label,
                )
                .map_err(DispatchError::Host)?;
            (
                recreated.path.to_string_lossy().into_owned(),
                recreated.branch,
                existing.base.clone(),
                existing.base_ref.clone(),
                existing.base_commit.clone(),
                existing.base_remote.clone(),
                recreated.workspace_id,
                recreated.root_pane_id,
                // A missing branch comes back from the recorded base; either way it is
                // the recorded one and stays.
                Created::Worktree { branch_from: None },
            )
        } else if let Some(reuse) = match host.reusable_pane(
            &existing.session,
            &agent_name(number, assignee),
            Path::new(&existing.worktree),
        ) {
            Ok(reuse) => Some(reuse),
            // Only a workspace Herdr says is gone is reopened; any other failure may leave
            // the agent running there, so nothing launches.
            Err(RootPaneError::WorkspaceGone(_)) => None,
            Err(RootPaneError::Failed(reason)) => return Err(DispatchError::Host(reason)),
        } {
            let pane = match reuse {
                Reuse::Type(pane) => pane,
                Reuse::Replace(pane) => {
                    pane_use = PaneUse::Replace;
                    pane
                }
                Reuse::Add(anchor) => {
                    pane_use = PaneUse::Add;
                    anchor
                }
            };
            (
                existing.worktree.clone(),
                existing.branch.clone(),
                existing.base.clone(),
                existing.base_ref.clone(),
                existing.base_commit.clone(),
                existing.base_remote.clone(),
                existing.session.clone(),
                pane,
                Created::Nothing,
            )
        } else {
            // The workspace was closed but the worktree is kept: open a new workspace on it.
            let label = workspace_label(number, &task.title);
            let reopened = host
                .open_worktree(project, Path::new(&existing.worktree), &label)
                .map_err(DispatchError::Host)?;
            (
                reopened.path.to_string_lossy().into_owned(),
                existing.branch.clone(),
                existing.base.clone(),
                existing.base_ref.clone(),
                existing.base_commit.clone(),
                existing.base_remote.clone(),
                reopened.workspace_id,
                reopened.root_pane_id,
                Created::Workspace,
            )
        }
    } else {
        let names = DispatchNames::new(number, &task.title);
        let label = names.label.clone();
        let explicit = base_override.or(task.base.as_deref());
        let choice = host
            .resolve_base_choice(project, explicit)
            .map_err(|reason| {
                if explicit.is_some() {
                    DispatchError::UnknownBase(reason)
                } else {
                    DispatchError::NoDefaultBase(reason)
                }
            })?;
        let base = choice.reference;
        warning = choice.warning;
        host.worktree_root(project)
            .map_err(DispatchError::AgentConfig)?;
        let requested_branch = free_branch(host, project, &names, number)?;
        let created = host
            .create_worktree(
                project,
                &requested_branch,
                Some(choice.commit.as_deref().unwrap_or(&base)),
                &label,
            )
            .map_err(DispatchError::Host)?;
        // `free_branch` found no branch of this name, so Herdr made it at the base.
        let made = Created::Worktree {
            branch_from: choice.commit.clone(),
        };
        (
            created.path.to_string_lossy().into_owned(),
            created.branch,
            Some(base),
            Some(choice.full_ref),
            choice.commit,
            choice.remote,
            created.workspace_id,
            created.root_pane_id,
            made,
        )
    };

    // A relaunch reuses the pane; never rename an agent that is still running there, it may be
    // the previous launch under another assignee. An unanswered check counts as occupied.
    // A host that launches as a session's command labels the agent there instead.
    let name_launch = !host.launches_as_command()
        && (task.dispatch.is_none() || host.pane_has_agent(&pane_id) == Ok(false));
    let steps = rendered_steps(task);
    let artifacts = rendered_artifacts(task);
    let short_base = base
        .as_deref()
        .map(|base| crate::git_base::short_name_for_remote(base, base_remote.as_deref()))
        .unwrap_or_default();
    let rendered = profile.render(
        &RenderContext {
            number,
            title: &task.title,
            notes: task.notes.as_deref().unwrap_or_default(),
            steps: &steps,
            artifacts: &artifacts,
            worktree: &worktree,
            branch: &branch,
            base: &short_base,
        },
        settings.as_ref(),
        Some(&dispatch_settings),
    );
    let launch = run_launch(
        host,
        platform,
        powershell.as_deref(),
        (
            &workspace_id,
            &pane_id,
            if made == Created::Nothing {
                pane_use
            } else {
                PaneUse::New
            },
        ),
        &rendered,
        (&agent_name(number, assignee), Path::new(&worktree)),
        // A relaunch's new tab goes back to the recorded tab's session while it is open.
        task.dispatch
            .as_ref()
            .filter(|_| eligible.again)
            .map(|record| record.session.as_str()),
    );
    if let Ok(Some((session, block, note))) = &launch {
        // Rex opens the tab with the launch: it replaces the provisional id. A replaced or
        // added agent block keeps its tab, so the record's id does not change.
        workspace_id = session.clone();
        pane_id = block.clone();
        if let Some(note) = note {
            warning = Some(match warning.take() {
                Some(earlier) => format!("{earlier}; {note}"),
                None => note.clone(),
            });
        }
    }
    let record = Dispatch {
        argv: rendered.argv,
        worktree,
        branch,
        base,
        base_ref,
        base_commit,
        base_remote,
        host: eligible.host,
        session: workspace_id,
        at: SystemTime::now(),
        cleaned: false,
    };
    let undo = LaunchUndo {
        project: project.to_path_buf(),
        created: made,
    };
    if let Err(LaunchFailure {
        error,
        tab_uncertain,
    }) = launch
    {
        if tab_uncertain {
            return Err(error.noting(&format!(
                "worktree {} and branch {} kept",
                record.worktree, record.branch
            )));
        }
        // Nothing records this launch: take back what it created, or `tsk clean` never could.
        return Err(match undo_launch(host, &record, &undo) {
            None => error,
            Some(left) => error.noting(&format!("left behind: {}", left.what)),
        });
    }
    if long_paths_off {
        warning = Some(match warning {
            Some(earlier) => format!("{earlier}; {LONG_PATHS_OFF}"),
            None => LONG_PATHS_OFF.to_string(),
        });
    }

    Ok(Launched {
        record,
        naming: name_launch.then(|| AgentNaming {
            pane_id,
            name: agent_name(number, assignee),
        }),
        warning,
        undo,
    })
}

/// Type the launch line into the pane: a fixed line that runs a launcher script, deleted again
/// when the pane never ran it. No task text and no `env` value is ever typed.
///
/// A host that [`DispatchHost::launches_as_command`] instead opens a tab, labelled with
/// `session.0` in worktree `session.1`, whose command runs the launcher: its `(workspace id,
/// pane id)` comes back. Its relaunch into a recorded pane (`reuse`, a bare shell a server
/// restart left) labels the pane `session.0` and types the fixed line, as Herdr's does.
/// How a launch uses the pane it was handed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaneUse {
    /// A new worktree or workspace: a host that launches as a command opens a tab.
    New,
    /// A relaunch types into the pane, a shell left in the worktree.
    Type,
    /// A relaunch replaces the pane, whose agent exited, with a new one in its tab.
    Replace,
    /// A relaunch opens a new agent pane beside this one in its tab, the agent's own pane
    /// having been closed.
    Add,
}

/// Launch the agent: `Some((session, pane, note))` when a host that launches as a command
/// opened its pane, with a note on anything the launch could not tidy.
fn run_launch(
    host: &mut (impl caps::TerminalHost + caps::PlatformRuntime),
    platform: HostPlatform,
    powershell: Option<&Path>,
    (workspace_id, pane_id, pane_use): (&str, &str, PaneUse),
    rendered: &crate::agents::RenderedLaunch,
    session: (&str, &Path),
    near: Option<&str>,
) -> Result<Option<(String, String, Option<String>)>, LaunchFailure> {
    if host.launches_as_command() && pane_use == PaneUse::Type {
        host.label_pane(pane_id, session.0)
            .map_err(DispatchError::Host)?;
    } else if host.launches_as_command() {
        let command = match platform {
            HostPlatform::Unix => {
                let launcher = host
                    .write_launcher(
                        workspace_id,
                        &rendered.shell_script(
                            &host
                                .launcher_path(workspace_id)
                                .map_err(DispatchError::Host)?
                                .to_string_lossy(),
                        ),
                    )
                    .map_err(DispatchError::Host)?;
                vec![
                    "/bin/sh".to_string(),
                    launcher.to_string_lossy().into_owned(),
                ]
            }
            HostPlatform::Windows => {
                let launcher = host
                    .write_launcher(workspace_id, &rendered.powershell_script())
                    .map_err(DispatchError::Host)?;
                let powershell = powershell.expect("checked before launch");
                vec![
                    powershell.to_string_lossy().into_owned(),
                    "-NoProfile".to_string(),
                    "-ExecutionPolicy".to_string(),
                    "Bypass".to_string(),
                    "-File".to_string(),
                    launcher.to_string_lossy().into_owned(),
                ]
            }
        };
        let opened = if pane_use == PaneUse::Replace {
            host.replace_agent_pane(pane_id, session.0, session.1, &command)
                .map(|(pane, note)| (workspace_id.to_string(), pane, note))
                .map_err(LaunchFailure::from)
        } else if pane_use == PaneUse::Add {
            host.add_agent_pane(pane_id, session.0, session.1, &command)
                .map(|pane| (workspace_id.to_string(), pane, None))
                .map_err(LaunchFailure::from)
        } else {
            host.open_agent_session(near, session.0, session.1, &command)
                .map(|(session, pane)| (session, pane, None))
                .map_err(|error| match error {
                    OpenSessionError::Failed(reason) => LaunchFailure::from(reason),
                    OpenSessionError::Uncertain(reason) => LaunchFailure {
                        error: DispatchError::Host(reason),
                        tab_uncertain: true,
                    },
                })
        };
        return opened.map(Some).inspect_err(|_| {
            host.remove_launcher(workspace_id);
        });
    }
    let line = match platform {
        HostPlatform::Unix => {
            let launcher = host
                .launcher_path(workspace_id)
                .map_err(DispatchError::Host)?;
            let line = sh_launch_line(&launcher)?;
            host.write_launcher(
                workspace_id,
                &rendered.shell_script(&launcher.to_string_lossy()),
            )
            .map_err(DispatchError::Host)?;
            line
        }
        HostPlatform::Windows => {
            let launcher = host
                .write_launcher(workspace_id, &rendered.powershell_script())
                .map_err(DispatchError::Host)?;
            let powershell = powershell.expect("checked before launch");
            powershell_launch_line(powershell, &launcher).inspect_err(|_| {
                host.remove_launcher(workspace_id);
            })?
        }
    };
    host.run_in_pane(pane_id, &line)
        .map(|()| None)
        .map_err(|error| {
            host.remove_launcher(workspace_id);
            LaunchFailure::from(error)
        })
}

/// Why [`run_launch`] launched nothing.
#[derive(Debug)]
struct LaunchFailure {
    error: DispatchError,
    /// The host may have opened the agent's tab though its answer named none: the launch's
    /// worktree and branch stay, never removed under a running agent.
    tab_uncertain: bool,
}

impl From<DispatchError> for LaunchFailure {
    fn from(error: DispatchError) -> Self {
        Self {
            error,
            tab_uncertain: false,
        }
    }
}

impl From<String> for LaunchFailure {
    fn from(reason: String) -> Self {
        DispatchError::Host(reason).into()
    }
}

/// One bulk launch: confirm the repository first (the card checked it off the event loop, but
/// nothing on disk is frozen), then launch exactly as a single dispatch does.
pub fn launch_bulk_job(
    job: &EligibleDispatch,
    host: &mut impl DispatchHost,
) -> Result<Launched, DispatchError> {
    #[cfg(any(test, feature = "test-support"))]
    thread_probe::record(&job.project);
    if host.is_git_repo(&job.project) != Ok(true) {
        return Err(DispatchError::NeedsGitProject);
    }
    launch_with_host(job, None, host)
}

/// Record a launch on its task: the dispatch record and `started`, in one domain change.
pub fn commit_launch(
    state: &mut DomainState,
    eligible: EligibleDispatch,
    launched: Launched,
) -> Result<DispatchResult, DispatchError> {
    commit_launch_with_status(state, eligible, launched, true)
}

/// [`commit_launch`], starting the task only when `start` is set.
pub fn commit_launch_with_status(
    state: &mut DomainState,
    eligible: EligibleDispatch,
    launched: Launched,
    start: bool,
) -> Result<DispatchResult, DispatchError> {
    state
        .record_dispatch_with_status(eligible.id, launched.record.clone(), start)
        .map_err(|error| DispatchError::Store(error.to_string()))?;
    Ok(launch_result(eligible, launched))
}

/// What a launch produced, recorded on its task or not.
pub(super) fn launch_result(eligible: EligibleDispatch, launched: Launched) -> DispatchResult {
    DispatchResult {
        warning: launched.warning,
        number: eligible.number,
        title: eligible.task.title,
        naming: launched.naming,
        assignee: eligible.assignee,
        record: launched.record,
        undo: launched.undo,
    }
}
