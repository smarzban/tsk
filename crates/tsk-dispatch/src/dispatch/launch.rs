//! Launch execution, commit, rollback (`undo_launch` / `take_back`), and bulk launch job.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use uuid::Uuid;

use crate::agents::{AgentPlacement, AgentProfiles, RenderContext};
use crate::domain::{AgentHost, Dispatch, DomainState, EnvId};

#[cfg(any(test, feature = "test-support"))]
use super::batch::thread_probe;
use super::{
    caps,
    check::{check_with_host, EligibleDispatch, LaunchOn},
    claim::{
        check_stored, claim_job, leftover, LaunchClaim, LaunchNote, LaunchStage, Leftover,
        WorktreeBy,
    },
    cleanup::{
        join_warnings, remove_windows_worktree, BranchDeletion, CleanupError, CleanupInspection,
        CleanupPreview,
    },
    exec::{reconcile, ClaimedLaunch, EnvironmentExecutor, LaunchQuery, Reconciled},
    herdr_pane,
    host::worktree_path,
    launcher::{launcher_key, own_launcher, powershell_launch_line, sh_launch_line},
    naming::{
        agent_name, approved_brief, free_branch, rendered_artifacts, rendered_steps,
        workspace_label, DispatchNames,
    },
    rex, AgentNaming, CreatedWorktree, DispatchError, DispatchHost, DispatchResult, HostKind,
    HostPlatform, OpenSessionError, Reuse, RootPaneError, LONG_PATHS_OFF,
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
    let launch = launched.clone();
    let number = eligible.number;
    commit_launch(state, eligible, launched)
        .map_err(|error| unrecorded(host, number, &launch, error))
}

/// The next step after a restore refused a launch's record: the launch was taken back.
const RESTORED_LAUNCH_UNDONE: &str = "run it again";
/// The next step after a restore refused a launch's record: an agent or its leftovers remain.
pub(super) const RESTORED_LAUNCH_KEPT: &str = "check or stop it before running again";

/// A launch its task cannot hold (gone, or dispatched elsewhere): take it back, so no second
/// agent runs, and say whether that worked. Nothing could pick up what stayed, so the task is
/// free again either way.
pub fn unrecorded(
    host: &mut impl DispatchHost,
    number: u64,
    launch: &Launched,
    error: DispatchError,
) -> DispatchError {
    let (note, _, _) = take_back(host, number, &launch.record, &launch.undo);
    launch.claim.clear();
    error.noting(&note)
}

/// [`unrecorded`] for a failed record save. A save a restore refused also names the next step:
/// run it again once the launch is undone, otherwise check or stop what stayed first. What stayed
/// keeps the launch's note, so the next dispatch picks it up ([`leave_for_next`]).
pub fn unrecorded_save(
    host: &mut impl DispatchHost,
    number: u64,
    launch: &Launched,
    error: &crate::store::StoreError,
) -> DispatchError {
    let (note, undone, left) = take_back(host, number, &launch.record, &launch.undo);
    // Without the note, the next launch asks the host whether the agent's workspace is there.
    let _ = leave_for_next(&launch.claim, &launch.undo, left.as_ref(), true);
    let note = match (error, undone) {
        (crate::store::StoreError::Restored, true) => format!("{note}: {RESTORED_LAUNCH_UNDONE}"),
        (crate::store::StoreError::Restored, false) => format!("{note}: {RESTORED_LAUNCH_KEPT}"),
        _ => note,
    };
    DispatchError::Store(error.to_string()).noting(&note)
}

/// Undo a launch whose record did not land: what to say about it, whether it was undone, and
/// what it had to leave.
fn take_back(
    host: &mut impl DispatchHost,
    number: u64,
    record: &Dispatch,
    undo: &LaunchUndo,
) -> (String, bool, Option<LeftBehind>) {
    let left = undo_launch(host, number, record, undo);
    let (note, undone) = match &left {
        // Typed into the recorded workspace's pane: the agent runs there.
        None if undo.created == Created::Nothing => ("the agent may still run".into(), false),
        None if undo.resumed => (
            format!("launch undone, {}", kept_worktree(&record.worktree)),
            true,
        ),
        None => ("launch undone".into(), true),
        Some(left) if left.workspace_open => (
            format!("left behind: {}; the agent may still run", left.what),
            false,
        ),
        Some(left) => (format!("left behind: {}", left.what), false),
    };
    (note, undone, left)
}

/// Said when a launch was undone but the interrupted launch's worktree it had used stays.
fn kept_worktree(worktree: &str) -> String {
    format!("worktree {worktree} kept from an interrupted launch; dispatch again to use it")
}

/// Settle the claim of a launch that ends without a record, once it was undone and `left` is
/// what stayed. The next launch or cleanup of the task picks up what no record names: an agent
/// that `may_run` in a workspace that is still open, or else a worktree. With neither, the task
/// is free. Fails when the note cannot be written.
pub(super) fn leave_for_next(
    claim: &LaunchClaim,
    undo: &LaunchUndo,
    left: Option<&LeftBehind>,
    may_run: bool,
) -> Result<(), String> {
    let open = undo.created == Created::Nothing || left.is_some_and(|left| left.workspace_open);
    if open && may_run {
        claim.leave(LaunchStage::Launching)
    } else if undo.resumed || left.is_some_and(|left| left.worktree) {
        claim.leave(LaunchStage::Created)
    } else {
        claim.clear();
        Ok(())
    }
}

/// What one launch produced before it is recorded on the task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launched {
    pub record: Dispatch,
    pub naming: Option<AgentNaming>,
    pub warning: Option<String>,
    pub undo: LaunchUndo,
    /// Holds the task until the record is saved: clear it then, or once the launch is undone.
    pub claim: LaunchClaim,
}

/// What a launch created that was not there before it, so a failure after it can take that
/// back ([`undo_launch`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchUndo {
    pub(super) project: PathBuf,
    pub(super) created: Created,
    /// The launch went into an interrupted launch's worktree, which no record names: undoing it
    /// leaves that worktree.
    pub(super) resumed: bool,
}

impl LaunchUndo {
    /// The launch made nothing that could be taken back.
    pub(super) fn nothing(project: &Path) -> Self {
        Self {
            project: project.to_path_buf(),
            created: Created::Nothing,
            resumed: false,
        }
    }

    /// The machine `env` launched, and takes back what it made for `query`.
    pub(super) fn there(env: EnvId, query: LaunchQuery) -> Self {
        Self {
            project: PathBuf::new(),
            created: Created::There { env, query },
            resumed: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Created {
    /// A relaunch typed into the recorded workspace's pane.
    Nothing,
    /// A relaunch opened a workspace on the recorded worktree.
    Workspace,
    /// A worktree and its workspace. `branch_from` is the commit a branch made for this
    /// launch started at; a branch an earlier dispatch recorded stays.
    Worktree { branch_from: Option<String> },
    /// Whatever the machine `env` made for a request.
    There { env: EnvId, query: LaunchQuery },
}

/// What an undone launch had to leave.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftBehind {
    /// What stayed and why, for the error to name.
    pub what: String,
    /// The worktree this launch made stayed.
    pub worktree: bool,
    /// The launch's workspace stayed open, so its agent may still run.
    pub workspace_open: bool,
}

/// Take back what a launch of task `number` created after it failed, or after its record could not be saved:
/// the workspace, the worktree unless it holds changes, and a branch made for the launch
/// while its tip is still where it started. A worktree that stays still loses its workspace,
/// which stops the agent: with no record, a retry would start a second one beside it.
/// Returns what stayed, or `None` when nothing did.
pub fn undo_launch(
    host: &mut impl DispatchHost,
    number: u64,
    record: &Dispatch,
    undo: &LaunchUndo,
) -> Option<LeftBehind> {
    let Created::There { env, query } = &undo.created else {
        return undo_here(host, number, record, undo);
    };
    let undone = host.router().remote(env).undo_launch(query);
    undone.unwrap_or_else(|error| {
        Some(LeftBehind {
            what: format!("the launch in {} ({error})", record.worktree),
            worktree: true,
            workspace_open: true,
        })
    })
}

/// [`undo_launch`] for what this machine made.
pub(super) fn undo_here(
    host: &mut impl DispatchHost,
    number: u64,
    record: &Dispatch,
    undo: &LaunchUndo,
) -> Option<LeftBehind> {
    let workspace = &record.session;
    let noun = AgentHost::noun_of(workspace);
    let worktree = Path::new(&record.worktree);
    let branch_from = match &undo.created {
        // What another machine made is not this one's to touch.
        Created::Nothing | Created::There { .. } => return None,
        Created::Workspace => {
            let closed = host.close_launched(record, number);
            return closed.err().map(|error| LeftBehind {
                what: format!("{noun} {workspace} ({error})"),
                worktree: false,
                workspace_open: true,
            });
        }
        Created::Worktree { branch_from } => branch_from,
    };
    let both = |reason: String| LeftBehind {
        what: format!(
            "worktree {} and {noun} {workspace} ({reason})",
            record.worktree
        ),
        worktree: true,
        workspace_open: true,
    };
    let checkout = |reason: String| LeftBehind {
        what: format!(
            "worktree {} ({reason}); {noun} {workspace} closed",
            record.worktree
        ),
        worktree: true,
        workspace_open: false,
    };
    let windows = host.platform() == HostPlatform::Windows;
    // Closing first ends the agent, so nothing holds the checkout git removes, or writes there. Herdr
    // removes the worktree by its open workspace.
    let split = herdr_pane::names_pane(workspace);
    let closes_first = windows || split || host.launches_as_command();
    if closes_first {
        if let Err(error) = host.close_launched(record, number) {
            return Some(both(error));
        }
    }
    let removed = if windows {
        let preview = CleanupPreview {
            number: 0,
            title: String::new(),
            project: undo.project.clone(),
            record: record.clone(),
            inspection: CleanupInspection::default(),
        };
        remove_windows_worktree(host, &preview)
            .map(|()| host.mark_removal(workspace, false))
            .map_err(|error| checkout(error.reason()))
    } else {
        match host.worktree_dirty(worktree) {
            Ok(false) if split => host.remove_git_worktree(&undo.project, worktree),
            Ok(false) => host.remove_host_worktree(workspace),
            Ok(true) => Err(CleanupError::DirtyWorktree.reason()),
            Err(error) => Err(error),
        }
        .map_err(|reason| {
            if closes_first {
                return checkout(reason);
            }
            match host.close_launched(record, number) {
                Ok(()) => checkout(reason),
                Err(error) => both(format!("{reason}; {error}")),
            }
        })
    };
    match removed {
        Ok(()) => delete_made_branch(host, record, undo, branch_from.as_deref()),
        Err(left) => Some(left),
    }
}

/// Delete the branch a launch made at `tip`, while it is still there. What stayed, if it did.
fn delete_made_branch(
    host: &mut impl DispatchHost,
    record: &Dispatch,
    undo: &LaunchUndo,
    tip: Option<&str>,
) -> Option<LeftBehind> {
    let tip = tip?;
    let branch = |reason: String| LeftBehind {
        what: format!("branch {} ({reason})", record.branch),
        worktree: false,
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

/// Said when an interrupted launch may have started the agent: nothing launches beside it.
pub(super) const ADOPTED: &str =
    "an interrupted launch had started the agent: recorded it, launched \
                       nothing new; relaunch it if it is gone";

/// Create or reuse the worktree and launch the agent in its pane. Touches no task state, so
/// it can run on another thread; [`super::record_launch`] records the result.
///
/// The task is claimed before anything is created, and stays claimed until the caller saved the
/// record ([`Launched::claim`]). A launch interrupted earlier is picked up instead of repeated:
/// its worktree is used, and an agent it may have started is recorded, not doubled.
pub fn launch_with_host(
    eligible: &EligibleDispatch,
    base_override: Option<&str>,
    host: &mut impl DispatchHost,
) -> Result<Launched, DispatchError> {
    let (claim, interrupted) = claim_job(eligible, host)?;
    let interrupted = match reconcile(eligible, &claim, interrupted, host)? {
        Reconciled::Launched(launched) => return Ok(*launched),
        Reconciled::Launch(interrupted) => interrupted.map(|note| *note),
    };
    let router = host.router();
    let (kind, terminal) = match &eligible.on {
        LaunchOn::Here(host) => (HostKind::of(*host), None),
        LaunchOn::There { env, here, .. } => {
            let terminal = router.remote(env).ready(&eligible.project)?;
            // Reaching that machine may have taken half a minute.
            check_stored(eligible, host)?;
            (*here, Some(terminal))
        }
    };
    router.on(eligible.env(), host, kind).launch(ClaimedLaunch {
        eligible,
        base: base_override,
        claim,
        interrupted,
        terminal,
    })
}

/// [`launch_with_host`] on this machine, for a task claimed already.
pub(super) fn launch_here(
    launch: ClaimedLaunch<'_>,
    host: &mut impl DispatchHost,
) -> Result<Launched, DispatchError> {
    if !matches!(launch.eligible.on, LaunchOn::Here(_)) {
        return Err(DispatchError::Host(
            "the task runs on another machine".into(),
        ));
    }
    // Validate and load `[dispatch]` (and per-project `worktrees`) before any side effects,
    // preferring the coherent snapshot captured alongside `settings` when present. Pin that
    // snapshot on `host` for the whole launch so worktree resolution and creation stay on the
    // same `config.toml` revision as prompt rendering.
    let dispatch_settings = match &launch.eligible.dispatch_settings {
        Some(Ok(dispatch_settings)) => dispatch_settings.clone(),
        Some(Err(reason)) => return Err(DispatchError::AgentConfig(reason.clone())),
        None => host
            .dispatch_settings()
            .map_err(DispatchError::AgentConfig)?,
    };
    host.pin_dispatch_settings(Some(Ok(dispatch_settings.clone())));
    let result = launch_here_with_settings(launch, dispatch_settings, host);
    host.pin_dispatch_settings(None);
    result
}

fn launch_here_with_settings(
    launch: ClaimedLaunch<'_>,
    dispatch_settings: crate::agents::DispatchSettings,
    host: &mut impl DispatchHost,
) -> Result<Launched, DispatchError> {
    let ClaimedLaunch {
        eligible,
        base: base_override,
        claim,
        interrupted,
        ..
    } = launch;
    let LaunchOn::Here(agent_host) = eligible.on else {
        return Err(DispatchError::Host(
            "the task runs on another machine".into(),
        ));
    };
    // On the record, so the machine that asked finds this launch by its request.
    let (env, operation_id) = match &eligible.asked {
        Some(asked) => (Some(asked.env.clone()), Some(asked.operation_id)),
        None => (None, None),
    };
    let relaunched = eligible.relaunches();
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
    let agent = agent_name(number, assignee);
    let mut warning = None;
    let mut resumed = None;
    // The task moved to another project since: what is left there is not this one's to use.
    let (interrupted, elsewhere) = match interrupted {
        Some(note) if note.project != project => (None, Some(note)),
        interrupted => (interrupted, None),
    };
    if let Some(note) = elsewhere {
        warning = note.left_elsewhere(host);
    }
    if let Some(note) = interrupted {
        // Sent again, not asked again: whatever it started is its own.
        let same_request = operation_id.is_some() && note.record.operation_id == operation_id;
        if note.record.host != agent_host {
            return Err(DispatchError::OtherHost(note.record.host));
        }
        match leftover(&claim, &note, &workspace_label(number, &task.title), host)? {
            Leftover::Agent(record) if !eligible.again || same_request => {
                return Ok(Launched {
                    record: Dispatch {
                        env,
                        operation_id,
                        ..record
                    },
                    naming: note.naming,
                    warning: Some(ADOPTED.into()),
                    undo: LaunchUndo {
                        project: note.project,
                        created: Created::Nothing,
                        resumed: true,
                    },
                    claim,
                });
            }
            Leftover::Agent(record) => resumed = Some(record),
            Leftover::Worktree(record) => {
                warning = Some(format!(
                    "an earlier launch was interrupted: continued in its worktree {}",
                    record.worktree
                ));
                resumed = Some(record);
            }
            Leftover::Nothing => {
                // A branch it got as far as making holds nothing; without it the name is free.
                if let (LaunchStage::Creating, None, Some(tip)) =
                    (note.stage, &note.replaces, &note.record.base_commit)
                {
                    let _ = host.delete_branch_at_tip(&note.project, &note.record.branch, tip);
                }
            }
        }
    }
    if let (Some(left), Some(approved)) = (&resumed, approved_commit(eligible)) {
        let by = WorktreeBy {
            path: Path::new(&left.worktree),
            branch: None,
        };
        let there = host
            .find_worktree(project, by)
            .map_err(DispatchError::Host)?;
        let there = there.and_then(|worktree| worktree.head);
        if left.base_commit.as_ref() != Some(approved) || there.as_ref() != Some(approved) {
            return Err(base_moved(format!(
                "an interrupted launch left {} at another commit than the owner approved; remove \
                 it with tsk clean and approve the launch again",
                left.worktree
            )));
        }
    }
    let placement = host.placement(dispatch_settings.placement_in(profile, settings.as_ref()));
    // The agent opens in a pane that waits for the launch line, in no workspace of its own.
    let splits = placement == AgentPlacement::Split && !host.launches_as_command();
    // Whatever is open by now is not the launch's, also where Herdr answers with it.
    let open_before = match agent_host == AgentHost::Herdr && !splits {
        true => Some(host.open_panes().map_err(DispatchError::Host)?),
        false => None,
    };
    // What a note says of this launch: complete but for what the step it names still makes.
    let creating = |root: Option<PathBuf>, branch: &str, base: LaunchBase| LaunchNote {
        stage: LaunchStage::Creating,
        project: project.to_path_buf(),
        replaces: task.dispatch.clone(),
        record: Dispatch {
            argv: Vec::new(),
            // Where the host is told to put it.
            worktree: root
                .and_then(|root| worktree_path(&root, project, branch))
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default(),
            branch: branch.to_string(),
            base: base.0,
            base_ref: base.1,
            base_commit: base.2,
            base_remote: base.3,
            host: agent_host,
            session: String::new(),
            at: SystemTime::now(),
            cleaned: false,
            env: env.clone(),
            operation_id,
        },
        agent: agent.clone(),
        launcher: String::new(),
        naming: None,
        tabs_before: open_before.clone(),
        shares_tab: PaneUse::New(placement).shares_tab(),
        undo: None,
    };
    let mut pane_use = PaneUse::Type;
    // The pane to open beside, in a workspace that the launch did not make.
    let mut beside = None;
    let (worktree, branch, base, base_ref, base_commit, base_remote, workspace_id, pane_id, made) =
        if let Some(existing) = resumed.as_ref().or(relaunched) {
            if existing.cleaned {
                let label = workspace_label(number, &task.title);
                // The recreated checkout goes under today's root; the record takes its path.
                let root = host
                    .worktree_root(project)
                    .map_err(DispatchError::AgentConfig)?;
                let note = creating(
                    root,
                    &existing.branch,
                    (
                        existing.base.clone(),
                        existing.base_ref.clone(),
                        existing.base_commit.clone(),
                        existing.base_remote.clone(),
                    ),
                );
                // The user may have checked the kept branch out there themselves. Git refuses a
                // second checkout, and theirs must not pass for one this launch made.
                let theirs = host
                    .find_worktree(project, note.worktree())
                    .map_err(DispatchError::Host)?;
                if let Some(theirs) = theirs {
                    return Err(DispatchError::Host(format!(
                        "{} is checked out in {} already, not by a dispatch; remove that worktree \
                         to relaunch",
                        existing.branch,
                        theirs.path.display()
                    )));
                }
                claim.note(&note).map_err(DispatchError::Host)?;
                // Herdr's create command deliberately handles both cases: it creates a missing
                // branch from the recorded base, or checks out an existing retained branch.
                let from = existing.base_commit.as_deref().or(existing.base.as_deref());
                let place = (existing.branch.as_str(), from);
                let recreated = make_checkout(host, project, splits, place, &label)
                    .map_err(|reason| create_failed(host, &claim, &note, reason))?;
                beside = not_ours(open_before.as_deref(), &recreated);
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
            } else if let Some(reuse) =
                match host.reusable_pane(&existing.session, &agent, Path::new(&existing.worktree)) {
                    Ok(reuse) => Some(reuse),
                    // Only a workspace Herdr says is gone is reopened; any other failure may leave
                    // the agent running there, so nothing launches.
                    Err(RootPaneError::WorkspaceGone(_)) => None,
                    Err(RootPaneError::Failed(reason)) => return Err(DispatchError::Host(reason)),
                }
            {
                let mut session = existing.session.clone();
                let pane = match reuse {
                    Reuse::Type(pane) => {
                        session = match agent_host {
                            AgentHost::Rex => rex::record_id(&session, &pane),
                            AgentHost::Herdr => herdr_pane::record_id(&session, &pane),
                        };
                        pane
                    }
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
                    session,
                    pane,
                    Created::Nothing,
                )
            } else {
                // The workspace was closed but the worktree is kept: open a new workspace on it.
                let left = host
                    .close_left_reviewers(existing, number)
                    .map_err(DispatchError::Host)?;
                warning = join_warnings(warning, left);
                let label = workspace_label(number, &task.title);
                let folder = Path::new(&existing.worktree);
                let reopened = open_place(host, splits, project, folder, &label)
                    .map_err(DispatchError::Host)?;
                beside = not_ours(open_before.as_deref(), &reopened);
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
            let approved = approved_commit(eligible);
            if approved.is_some() && approved != choice.commit.as_ref() {
                return Err(base_moved(format!(
                    "{} moved on since the owner approved the launch; it has to be approved again",
                    choice.reference
                )));
            }
            let base = choice.reference;
            warning = join_warnings(warning, choice.warning);
            let root = host
                .worktree_root(project)
                .map_err(DispatchError::AgentConfig)?;
            let requested_branch = free_branch(host, project, &names, number)?;
            let note = creating(
                root,
                &requested_branch,
                (
                    Some(base.clone()),
                    Some(choice.full_ref.clone()),
                    choice.commit.clone(),
                    choice.remote.clone(),
                ),
            );
            claim.note(&note).map_err(DispatchError::Host)?;
            // `free_branch` found no branch of this name, so it is made at the base.
            let place = (
                requested_branch.as_str(),
                Some(choice.commit.as_deref().unwrap_or(&base)),
            );
            let created = make_checkout(host, project, splits, place, &label)
                .map_err(|reason| create_failed(host, &claim, &note, reason))?;
            beside = not_ours(open_before.as_deref(), &created);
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

    let steps = rendered_steps(task);
    let artifacts = rendered_artifacts(task);
    let short_base = base
        .as_deref()
        .map(|base| crate::git_base::short_name_for_remote(base, base_remote.as_deref()))
        .unwrap_or_default();
    let remote = if profile.needs_remote_probe(settings.as_ref(), Some(&dispatch_settings))
        && host.has_remote(project)
    {
        crate::agents::RepositoryRemote::Present
    } else {
        crate::agents::RepositoryRemote::Absent
    };
    let mut rendered = profile.render(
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
        remote,
    );
    if let (Some(asked), Some(prompt)) = (&eligible.asked, rendered.argv.last_mut()) {
        prompt.push_str("\n\n");
        prompt.push_str(&approved_brief(number, &asked.brief));
    }
    // Before the launch's time is taken: listing every tab may be slow, and an interrupted launch
    // is given its time from then on.
    let tabs_before = match made {
        // A new pane there is one to find again when the record names only the old one.
        Created::Nothing if pane_use == PaneUse::Type || !rex::names_pane(&workspace_id) => None,
        // Only an interrupted launch needs the answer: without one this launch goes on.
        _ => host.tabs_named(&agent).ok(),
    };
    let session = match beside {
        Some(_) => herdr_pane::pending_id(Path::new(&worktree)),
        None => workspace_id,
    };
    let mut record = Dispatch {
        argv: rendered.argv.clone(),
        worktree,
        branch,
        base,
        base_ref,
        base_commit,
        base_remote,
        host: agent_host,
        session,
        at: SystemTime::now(),
        cleaned: false,
        env,
        operation_id,
    };
    let undo = LaunchUndo {
        project: project.to_path_buf(),
        resumed: resumed.is_some() && !matches!(made, Created::Worktree { .. }),
        created: made,
    };
    let mut pane_id = pane_id;
    let folder = Path::new(&record.worktree);
    // A host that launches as a command opens such a pane with the launch.
    let adds = pane_use == PaneUse::Add && !host.launches_as_command();
    let opened = if let Some(anchor) = &beside {
        Some(host.open_agent_beside(anchor, &agent, folder))
    } else if splits && undo.created != Created::Nothing {
        Some(host.open_agent_split(&agent, folder))
    } else if adds && undo.created == Created::Nothing {
        let added = host.add_agent_pane(&pane_id, &agent, folder, &[]);
        Some(added.map(|pane| (record.session.clone(), pane)))
    } else {
        None
    };
    if let Some(opened) = opened {
        match opened {
            Ok((session, pane)) => {
                // Whoever picks this up goes on in a split's pane instead of opening another one.
                let _ = claim.note_session(LaunchStage::Created, &session);
                record.session = session;
                pane_id = pane;
            }
            Err(reason) => {
                let left = undo_launch(host, number, &record, &undo);
                let _ = leave_for_next(&claim, &undo, left.as_ref(), false);
                let error = DispatchError::Host(reason);
                return Err(noting_left(error, left.as_ref(), &undo, &record));
            }
        }
    }
    // A relaunch reuses the pane; never rename an agent that is still running there, it may be
    // the previous launch under another assignee. An unanswered check counts as occupied.
    // A host that launches as a session's command labels the agent there instead.
    let name_launch = !host.launches_as_command()
        && (relaunched.is_none() || host.pane_has_agent(&pane_id) == Ok(false));
    // A pane that is handed two lines runs them in turn; two tabs run side by side.
    let launcher = match host.launches_as_command() {
        true => own_launcher(&launcher_key(&record)),
        false => launcher_key(&record),
    };
    if undo.created != Created::Nothing {
        pane_use = PaneUse::New(placement);
    }
    let mut note = LaunchNote {
        stage: LaunchStage::Launching,
        project: project.to_path_buf(),
        replaces: task.dispatch.clone(),
        record: record.clone(),
        agent: agent.clone(),
        launcher: launcher.clone(),
        naming: name_launch.then(|| AgentNaming {
            pane_id: pane_id.clone(),
            name: agent.clone(),
        }),
        tabs_before,
        shares_tab: pane_use.shares_tab(),
        undo: Some(undo.clone()),
    };
    let launch = run_launch(
        host,
        platform,
        powershell.as_deref(),
        &launcher,
        (&record.session, &pane_id, pane_use),
        &rendered,
        (&agent, Path::new(&record.worktree)),
        // A relaunch's new tab goes back to the recorded tab's session while it is open.
        relaunched.map(|record| record.session.as_str()),
        &|| {
            claim.note(&note)?;
            let asked = eligible.asked.as_ref();
            asked.map_or(Ok(()), |asked| asked.starting.note(&note.record))
        },
    );
    match launch {
        // Rex opens the tab or pane with the launch: it replaces the provisional id. A replaced or
        // added agent block keeps its tab, so only the id of a recorded pane changes.
        Ok(Some((session, _, tidied))) => {
            record.session = session;
            warning = join_warnings(warning, tidied);
            note.record = record.clone();
            // Without it the tab is still found by its label.
            let _ = claim.note(&note);
        }
        Ok(None) => {}
        // The next launch looks for that tab.
        Err(LaunchFailure {
            error,
            started: Started::TabUnknown,
        }) => {
            // The note of the launch line says the same, only with less time to look.
            let _ = claim.leave(LaunchStage::Launching);
            return Err(error.noting(&format!(
                "worktree {} and branch {} kept",
                record.worktree, record.branch
            )));
        }
        Err(LaunchFailure { error, started }) => {
            // Nothing records this launch: take back what it created, or `tsk clean` never could.
            let left = undo_launch(host, number, &record, &undo);
            let may_run = started == Started::Unknown;
            if adds && !may_run {
                let _ = host.close_review_pane(&pane_id);
            }
            let open = undo.created == Created::Nothing
                || left.as_ref().is_some_and(|left| left.workspace_open);
            let noted = leave_for_next(&claim, &undo, left.as_ref(), may_run);
            // It stays for a pane that might still run it, and while the note says it was sent:
            // without its launcher that reads as an agent that started.
            if noted.is_ok() && !(may_run && open) {
                host.remove_launcher(&launcher);
            }
            return Err(noting_left(error, left.as_ref(), &undo, &record));
        }
    }
    if long_paths_off {
        warning = join_warnings(warning, Some(LONG_PATHS_OFF.to_string()));
    }

    Ok(Launched {
        record,
        naming: note.naming,
        warning,
        undo,
        claim,
    })
}

/// `error`, with what the launch that failed with it had to leave.
fn noting_left(
    error: DispatchError,
    left: Option<&LeftBehind>,
    undo: &LaunchUndo,
    record: &Dispatch,
) -> DispatchError {
    let error = match left {
        None => error,
        Some(left) => error.noting(&format!("left behind: {}", left.what)),
    };
    match undo.resumed {
        false => error,
        true => error.noting(&kept_worktree(&record.worktree)),
    }
}

/// The root pane that the host answered with for a launch, when it was open before. Herdr opens a
/// checkout in the workspace that is open on its path already, whoever works there by now. The id of a
/// workspace or a pane says nothing by itself, as Herdr gives those of closed ones to new ones.
pub(super) fn not_ours(open_before: Option<&[String]>, opened: &CreatedWorktree) -> Option<String> {
    let root = &opened.root_pane_id;
    open_before?.contains(root).then(|| root.clone())
}

/// Check out the worktree a launch works in. One whose agent `splits` gets no workspace.
fn make_checkout(
    host: &mut impl DispatchHost,
    project: &Path,
    splits: bool,
    (branch, from): (&str, Option<&str>),
    label: &str,
) -> Result<CreatedWorktree, String> {
    match splits {
        true => host.create_checkout(project, branch, from),
        false => host.create_worktree(project, branch, from, label),
    }
}

/// Open a workspace on the checkout `folder`, unless its agent `splits`: that pane opens later.
fn open_place(
    host: &mut impl DispatchHost,
    splits: bool,
    project: &Path,
    folder: &Path,
    label: &str,
) -> Result<CreatedWorktree, String> {
    match splits {
        true => Ok(CreatedWorktree {
            path: folder.to_path_buf(),
            branch: String::new(),
            workspace_id: herdr_pane::pending_id(folder),
            root_pane_id: String::new(),
        }),
        false => host.open_worktree(project, folder, label),
    }
}

/// A note's base: its name, full ref, commit, and remote, as [`Dispatch`] keeps them.
type LaunchBase = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// A worktree create that failed. When git lists none for its branch, nothing is left to pick
/// up. A create that timed out may still finish, so its note stays.
/// The commit that the owner approved the launch at.
fn approved_commit(eligible: &EligibleDispatch) -> Option<&String> {
    eligible.asked.as_ref()?.base_commit.as_ref()
}

fn base_moved(message: String) -> DispatchError {
    DispatchError::Elsewhere {
        code: "base-moved",
        message,
    }
}

fn create_failed(
    host: &mut impl DispatchHost,
    claim: &LaunchClaim,
    note: &LaunchNote,
    reason: String,
) -> DispatchError {
    if timed_out(&reason) || host.find_worktree(&note.project, note.worktree()) != Ok(None) {
        // The note of the create says the same, only with less time to look.
        let _ = claim.leave(LaunchStage::Creating);
    } else {
        claim.clear();
    }
    DispatchError::Host(reason)
}

/// Whether `reason` is a host command tsk stopped waiting for ([`crate::process::output`]).
pub(super) fn timed_out(reason: &str) -> bool {
    reason.ends_with(" timed out")
}

/// Type the launch line into the pane: a fixed line that runs a launcher script, deleted again
/// when the pane never ran it. No task text and no `env` value is ever typed.
///
/// A host that [`DispatchHost::launches_as_command`] instead opens a tab or pane, labelled with
/// `session.0` in worktree `session.1`, whose command runs the launcher: its `(workspace id,
/// pane id)` comes back. Its relaunch into a recorded pane (`reuse`, a bare shell a server
/// restart left) labels the pane `session.0` and types the fixed line, as Herdr's does.
/// How a launch uses the pane it was handed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaneUse {
    /// A new worktree or workspace: a host that launches as a command opens a tab or pane.
    New(AgentPlacement),
    /// A relaunch types into the pane, a shell left in the worktree.
    Type,
    /// A relaunch replaces the pane, whose agent exited, with a new one in its tab.
    Replace,
    /// A relaunch opens a new agent pane beside this one in its tab, the agent's own pane
    /// having been closed.
    Add,
}

impl PaneUse {
    /// Whether the launch opens a new place that is one pane of a tab it shares.
    fn shares_tab(self) -> bool {
        matches!(self, Self::New(placement) if placement != AgentPlacement::Tab)
    }
}

/// Launch the agent: `Some((session, pane, note))` when a host that launches as a command
/// opened its pane, with a note on anything the launch could not tidy.
///
/// `sending` runs once the launcher is written, right before the host is told to run it. From
/// then on a launcher that is gone has run ([`DispatchHost::launcher_unused`]), so a failure
/// leaves it to the caller, who notes the failure first.
#[allow(clippy::too_many_arguments)]
fn run_launch(
    host: &mut (impl caps::TerminalHost + caps::PlatformRuntime),
    platform: HostPlatform,
    powershell: Option<&Path>,
    launcher: &str,
    (workspace_id, pane_id, pane_use): (&str, &str, PaneUse),
    rendered: &crate::agents::RenderedLaunch,
    session: (&str, &Path),
    near: Option<&str>,
    sending: &dyn Fn() -> Result<(), String>,
) -> Result<Option<(String, String, Option<String>)>, LaunchFailure> {
    if host.launches_as_command() && pane_use == PaneUse::Type {
        host.label_pane(pane_id, session.0)
            .map_err(DispatchError::Host)?;
    } else if host.launches_as_command() {
        let command = match platform {
            HostPlatform::Unix => {
                let launcher = host
                    .write_launcher(
                        launcher,
                        &rendered.shell_script(
                            &host
                                .launcher_path(launcher)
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
                    .write_launcher(launcher, &rendered.powershell_script())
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
        sending()?;
        let opened = match pane_use {
            PaneUse::Type => Err(LaunchFailure::from(
                "a launch into the recorded pane opens no other one".to_string(),
            )),
            PaneUse::Replace => host
                .replace_agent_pane(pane_id, session.0, session.1, &command)
                .map(|(pane, note)| (rex::record_id(workspace_id, &pane), pane, note))
                .map_err(LaunchFailure::from),
            PaneUse::Add => host
                .add_agent_pane(pane_id, session.0, session.1, &command)
                .map(|pane| (rex::record_id(workspace_id, &pane), pane, None))
                .map_err(LaunchFailure::from),
            PaneUse::New(placement) => host
                .open_agent_session(placement, near, session.0, session.1, &command)
                .map_err(|error| match error {
                    OpenSessionError::Failed(reason) => LaunchFailure::from(reason),
                    OpenSessionError::Uncertain(reason) => LaunchFailure {
                        error: DispatchError::Host(reason),
                        started: Started::TabUnknown,
                    },
                }),
        };
        return opened.map(Some);
    }
    let line = match platform {
        HostPlatform::Unix => {
            let path = host.launcher_path(launcher).map_err(DispatchError::Host)?;
            let line = sh_launch_line(&path)?;
            host.write_launcher(launcher, &rendered.shell_script(&path.to_string_lossy()))
                .map_err(DispatchError::Host)?;
            line
        }
        HostPlatform::Windows => {
            let path = host
                .write_launcher(launcher, &rendered.powershell_script())
                .map_err(DispatchError::Host)?;
            let powershell = powershell.expect("checked before launch");
            powershell_launch_line(powershell, &path)?
        }
    };
    sending()
        .and_then(|()| host.run_in_pane(pane_id, &line))
        .map(|()| None)
        .map_err(|error| {
            let started = match timed_out(&error) {
                true => Started::Unknown,
                false => Started::No,
            };
            LaunchFailure {
                error: DispatchError::Host(error),
                started,
            }
        })
}

/// Why [`run_launch`] cannot say it launched the agent.
#[derive(Debug)]
struct LaunchFailure {
    error: DispatchError,
    started: Started,
}

/// Whether the agent of a launch that failed started all the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Started {
    No,
    /// The pane did not answer in time, and may run the launch line yet. Closing its workspace
    /// settles it.
    Unknown,
    /// The host may have opened the agent's tab, or may open it yet, but named none to close:
    /// the launch's worktree and branch stay, never removed under a running agent.
    TabUnknown,
}

impl From<DispatchError> for LaunchFailure {
    fn from(error: DispatchError) -> Self {
        Self {
            error,
            started: Started::No,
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
    // Another machine checks its own repository.
    if job.env().is_none() && host.is_git_repo(&job.project) != Ok(true) {
        return Err(DispatchError::NeedsGitProject);
    }
    launch_with_host(job, None, host)
}

/// Record a launch on its task: the dispatch record and `started`, in one domain change. This is
/// for a state nobody else writes; a saved board records through [`super::record_launch`].
pub fn commit_launch(
    state: &mut DomainState,
    eligible: EligibleDispatch,
    launched: Launched,
) -> Result<DispatchResult, DispatchError> {
    let id = eligible.id;
    state
        .record_dispatch(id, launched.record.clone())
        .map_err(|error| DispatchError::Store(error.to_string()))?;
    let mut result = launch_result(eligible, launched);
    result.status = state.get(id).map_or(result.status, |task| task.status);
    result.claim.recorded();
    Ok(result)
}

/// What a launch produced, recorded on its task or not.
pub(super) fn launch_result(eligible: EligibleDispatch, launched: Launched) -> DispatchResult {
    DispatchResult {
        warning: launched.warning,
        number: eligible.number,
        naming: launched.naming,
        assignee: eligible.assignee,
        title: eligible.task.title,
        record: launched.record,
        undo: launched.undo,
        status: eligible.task.status,
        kept: None,
        claim: launched.claim,
    }
}
