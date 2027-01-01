//! Platform enum, seam value/error types, and the [`DispatchHost`] trait.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::agents::{AgentPlacement, DispatchSettings, MergeMethod, WorktreeSource};
use crate::domain::Dispatch;

use uuid::Uuid;

use super::{
    batch::{check_git_projects, CloseJob, GitChecks, InspectionBatch, LaunchBatch, ReplyBatch},
    check::EligibleDispatch,
    claim::{ClaimError, LaunchClaim, LaunchNote, ListedWorktree, StoredTask, WorktreeBy},
    cleanup::{
        close_orphaned_workspace, inspect_planned, run_cleanup_job, BranchDeletion,
        CleanupInspection, CleanupJob, CleanupPlanRow, MergeCheck, RemovalBlock, RemovalState,
    },
    exec::ExecutionRouter,
    focus::{focus_agent_with_host, FocusError, FocusJob, FocusRequest, PaneFocus},
    launch::launch_bulk_job,
    launcher::unwritten_launcher,
    pr,
    reply::{run_reply_job, ReplyJob},
    review::{launch_reviewer_with_host, ReviewLaunchJob, ReviewLaunchRequest, ReviewPane},
    HostKind, MergeRow, PrLookup, PrLookupError, PrProbe, PullRequest, WorkspaceClosed,
};

/// Which shell a host launches agents through and whose filesystem rules cleanup meets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostPlatform {
    /// A per-dispatch `sh` launcher script, run with `/bin/sh` and started in the login shell.
    Unix,
    /// A per-dispatch Windows PowerShell launcher script, run with `powershell -File`.
    Windows,
}

impl HostPlatform {
    pub fn native() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Unix
        }
    }
}

/// Why a workspace's root pane could not be found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RootPaneError {
    /// Herdr answered that the workspace does not exist (`workspace_not_found`).
    WorkspaceGone(String),
    /// Anything else: Herdr could not run, exited non-zero, or answered something unreadable.
    /// This says nothing about whether the workspace or its agent is still there.
    Failed(String),
}

impl std::fmt::Display for RootPaneError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WorkspaceGone(reason) | Self::Failed(reason) => write!(formatter, "{reason}"),
        }
    }
}

impl From<String> for RootPaneError {
    fn from(reason: String) -> Self {
        Self::Failed(reason)
    }
}

/// Why [`DispatchHost::open_agent_session`] has no tab or pane to hand back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenSessionError {
    /// None opened, or the one that opened was closed again.
    Failed(String),
    /// The host took the request but its answer names none: one may be open, running the
    /// agent in the worktree, so the checkout stays.
    Uncertain(String),
}

impl From<String> for OpenSessionError {
    fn from(reason: String) -> Self {
        Self::Failed(reason)
    }
}

impl From<&str> for RootPaneError {
    fn from(reason: &str) -> Self {
        Self::Failed(reason.to_string())
    }
}

/// Where a relaunch runs the agent in an open session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reuse {
    /// Type the launch line into this pane: it holds a bare shell in the worktree.
    Type(String),
    /// The agent in this pane exited and nothing runs there: open a new agent block beside it
    /// in the same session, then close this one ([`DispatchHost::replace_agent_pane`]).
    Replace(String),
    /// The agent's pane was closed and nothing else in the session could be the agent: open a
    /// new agent block beside this pane, closing nothing ([`DispatchHost::add_agent_pane`]).
    Add(String),
}

/// What Herdr reports in a pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaneAgent {
    Absent,
    /// An agent, under its live Herdr name (`None` when unnamed).
    Present {
        name: Option<String>,
    },
}

/// A dispatched agent's pane, found by [`DispatchHost::find_agent`], with what the host
/// reports in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundAgent {
    pub pane: String,
    /// The pane's label, when the lookup that found the pane read one; `None` when it read
    /// none or did not read labels.
    pub label: Option<String>,
    pub agent: PaneAgent,
}

/// Why a prompt did not reach an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptError {
    /// The agent waits on a permission prompt or question (`agent_blocked`); nothing was sent.
    AgentBlocked,
    /// The pane no longer holds the named agent; nothing was sent.
    NotInPane,
    /// Anything else: Herdr could not run, the agent was not found, or Herdr failed.
    Failed(String),
}

/// What a pane carries that outlives its agent's name: the label tsk gave it and its working
/// directory. Herdr keeps a pane's label across a server restart, while an agent's name is
/// cleared even when Herdr resumes the agent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PaneAnchor {
    pub label: Option<String>,
    pub cwd: Option<String>,
}

/// Why naming the agent in a pane failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenameError {
    /// The host refused: another agent holds the name, or the pane holds no agent.
    Refused(String),
    /// The host could not answer.
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedWorktree {
    pub path: PathBuf,
    pub branch: String,
    pub workspace_id: String,
    pub root_pane_id: String,
}

/// Process seam for git and Herdr. Tests implement this without spawning either binary.
pub trait DispatchHost {
    /// The way to the machines that joined this board. The operations on a task or a dispatch
    /// that is on one of them go there instead of to this host. The default knows none.
    fn router(&self) -> ExecutionRouter {
        ExecutionRouter::default()
    }
    fn is_git_repo(&mut self, project: &Path) -> Result<bool, String>;
    /// Claim `task` for one launch, with the note an interrupted one left. A host with no
    /// store beside it (a test's) claims nothing.
    fn claim_launch(
        &mut self,
        _task: Uuid,
    ) -> Result<(LaunchClaim, Option<LaunchNote>), ClaimError> {
        Ok((LaunchClaim::default(), None))
    }
    /// Whether the launch request `_operation` of a board on another machine is over, with the
    /// record of what it launched.
    fn operation_over(&mut self, _operation: Uuid) -> Result<Option<Option<Dispatch>>, String> {
        Ok(None)
    }
    /// Remember that it is over, so it never launches again however late it is repeated.
    fn end_operation(
        &mut self,
        _operation: Uuid,
        _launched: Option<&Dispatch>,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Take `worktree` of `project`, open in `workspace_id`, for one this host launched in, so it
    /// may take it back: the process that did is gone.
    fn adopt_launch(&mut self, _workspace_id: &str, _project: &Path, _worktree: &Path) {}
    /// `task` as the store holds it now.
    fn stored_task(&mut self, _task: Uuid) -> Result<StoredTask, String> {
        Ok(StoredTask::NoStore)
    }
    /// The worktree of `project` that git lists for `by`, if its directory is there.
    fn find_worktree(
        &mut self,
        _project: &Path,
        _by: WorktreeBy<'_>,
    ) -> Result<Option<ListedWorktree>, String> {
        Ok(None)
    }
    /// Refuse the dispatch `record` when its worktree is not one that git lists for `project`, or
    /// its workspace is open on another checkout.
    fn confirm_dispatch(&mut self, _project: &Path, _record: &Dispatch) -> Result<(), String> {
        Err("checking a recorded dispatch is not supported".into())
    }
    /// The workspace an interrupted launch sent its agent to, `None` when it never opened one or
    /// that one is closed. For a launch that stopped before that, the pane it opened to send it to.
    /// Only a host that launches as a command learns the id after the launch: it looks for a tab
    /// with the agent's name that was not there before ([`Self::tabs_named`]).
    fn launched_session(&mut self, note: &LaunchNote) -> Result<Option<String>, String> {
        Ok(Some(note.record.session.clone()))
    }
    /// The open tabs that carry `agent`'s name, and their panes of that name, on a host that
    /// launches as a command. Another board's task can have the same number and profile.
    fn tabs_named(&mut self, _agent: &str) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    /// Whether `project` has a Git remote. The trait default says yes so test hosts that do
    /// not simulate remotes behave like repositories with one; [`super::SystemDispatchHost`]
    /// says no when Git cannot answer.
    fn has_remote(&mut self, _project: &Path) -> bool {
        true
    }
    fn resolve_base(&mut self, _project: &Path) -> Result<String, String> {
        Err("dispatch base resolution is not supported".into())
    }
    fn resolve_base_choice(
        &mut self,
        project: &Path,
        explicit: Option<&str>,
    ) -> Result<crate::git_base::ResolvedBase, String> {
        let reference = match explicit {
            Some(base) => base.to_string(),
            None => self.resolve_base(project)?,
        };
        Ok(crate::git_base::ResolvedBase {
            full_ref: format!("refs/heads/{reference}"),
            reference,
            commit: None,
            remote: None,
            warning: None,
        })
    }
    /// [`Self::resolve_base_choice`] from refs already fetched, for a preview: no network.
    fn resolve_base_cached(
        &mut self,
        project: &Path,
        explicit: Option<&str>,
    ) -> Result<crate::git_base::ResolvedBase, String> {
        self.resolve_base_choice(project, explicit)
    }
    /// Whether a first dispatch must not take `branch`: a local or remote-tracking branch of that
    /// name, or a registered worktree in the directory dispatch would derive from it, exists.
    fn branch_taken(&mut self, _project: &Path, _branch: &str) -> Result<bool, String> {
        Ok(false)
    }
    /// `[dispatch]` settings and per-project `worktrees` overrides from `config.toml`.
    /// Test hosts default to empty settings; an error is a `config.toml` fault.
    fn dispatch_settings(&self) -> Result<DispatchSettings, String> {
        Ok(DispatchSettings::default())
    }
    /// Pin a `DispatchSettings` result for worktree resolution and creation during one launch
    /// or preview, so `dispatch_settings`, `worktree_root`, `branch_taken`, and `create_worktree`
    /// stay on the same `config.toml` read as prompt rendering (including when `[dispatch]` had
    /// a parse error). Pass `None` to clear.
    fn pin_dispatch_settings(&mut self, _settings: Option<Result<DispatchSettings, String>>) {}
    /// The root a new worktree of `project` checks out under, as `<root>/<repo>/<directory>`:
    /// what `--show-prompt` predicts from. `None` when the host cannot tell; an error is a
    /// `config.toml` fault, checked before anything is created.
    fn worktree_root(&self, _project: &Path) -> Result<Option<PathBuf>, String> {
        Ok(None)
    }
    /// Like [`Self::worktree_root`], also reporting which setting supplied it.
    fn worktree_root_with_source(
        &self,
        project: &Path,
    ) -> Result<Option<(PathBuf, WorktreeSource)>, String> {
        self.worktree_root(project)
            .map(|root| root.map(|path| (path, WorktreeSource::Default)))
    }
    fn create_worktree(
        &mut self,
        project: &Path,
        branch: &str,
        base: Option<&str>,
        label: &str,
    ) -> Result<CreatedWorktree, String>;
    /// Open a Herdr workspace on an existing worktree: a relaunch whose workspace was closed.
    fn open_worktree(
        &mut self,
        _project: &Path,
        _worktree: &Path,
        _label: &str,
    ) -> Result<CreatedWorktree, String> {
        Err("reopening a worktree is not supported".into())
    }
    fn inspect_cleanup(
        &mut self,
        _project: &Path,
        _dispatch: &Dispatch,
        _host_kind: HostKind,
    ) -> Result<CleanupInspection, String> {
        Err("cleanup inspection is not supported".into())
    }
    /// Same inspection from the refs already on disk: the board's cleanup card opens on this
    /// without waiting for the network.
    fn inspect_cleanup_cached(
        &mut self,
        project: &Path,
        dispatch: &Dispatch,
        host_kind: HostKind,
    ) -> Result<CleanupInspection, String> {
        self.inspect_cleanup(project, dispatch, host_kind)
    }
    /// Start the recorded base's fetch and ancestry recheck off the event loop. `None` means
    /// the cached verdict is already current (no remote, or fetched inside the fetch window).
    fn begin_merge_check(&mut self, _project: &Path, _dispatch: &Dispatch) -> Option<MergeCheck> {
        None
    }
    fn remove_host_worktree(&mut self, _workspace_id: &str) -> Result<(), String> {
        Err("host worktree removal is not supported".into())
    }
    fn remove_git_worktree(&mut self, _project: &Path, _worktree: &Path) -> Result<(), String> {
        Err("git worktree removal is not supported".into())
    }
    fn delete_branch(&mut self, _project: &Path, _branch: &str) -> Result<(), String> {
        Err("git branch removal is not supported".into())
    }
    /// Recheck the latest tip after worktree removal, then delete only that exact tip.
    fn delete_merged_branch(
        &mut self,
        project: &Path,
        branch: &str,
        _base_ref: &str,
    ) -> Result<BranchDeletion, String> {
        self.delete_branch(project, branch)?;
        Ok(BranchDeletion::Removed)
    }
    /// The PR whose head is `branch`, through `gh pr view` in `project`. The default has no
    /// `gh`, so every caller behaves as before pull requests were known.
    fn pull_request(&mut self, _project: &Path, _branch: &str) -> PrLookup {
        Err(PrLookupError::Missing)
    }
    /// `gh pr merge <branch> --<method> --match-head-commit <head>`; gh's reason on failure.
    fn merge_pull_request(
        &mut self,
        _project: &Path,
        _branch: &str,
        _method: MergeMethod,
        _head: &str,
    ) -> Result<(), String> {
        Err(PrLookupError::Missing.message())
    }
    /// The local branch's tip commit; `None` when the branch is gone.
    fn branch_tip(&mut self, _project: &Path, _branch: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    /// Delete `branch` only while its tip is still `tip`, without an ancestry check: GitHub
    /// confirmed this exact tip merged. Never one checked out in another worktree.
    fn delete_branch_at_tip(
        &mut self,
        project: &Path,
        branch: &str,
        _tip: &str,
    ) -> Result<BranchDeletion, String> {
        self.delete_branch(project, branch)?;
        Ok(BranchDeletion::Removed)
    }
    /// Whether `branch` is still on `remote`, after a merge.
    fn remote_branch_exists(
        &mut self,
        _project: &Path,
        _remote: &str,
        _branch: &str,
    ) -> Result<bool, String> {
        Err("remote branch check is not supported".into())
    }
    /// Wait between remote-branch checks after a merge. Only the real host sleeps.
    fn pause(&mut self, _duration: Duration) {}
    /// Whether GitHub deletes a merged pull request's branch in `project`'s repository
    /// (`deleteBranchOnMerge`): `None` when the host cannot say.
    fn delete_branch_on_merge(&mut self, _project: &Path) -> Option<bool> {
        None
    }
    /// Keep `pr`, which GitHub just showed merged, for the next [`Self::pull_request`] of
    /// `branch` in `project`: the cleanup after a merge then needs neither a fetch nor gh.
    fn note_merged(&mut self, _project: &Path, _branch: &str, _pr: &PullRequest) {}
    /// Whether a merged pull request of `branch` waits for its cleanup ([`Self::note_merged`]).
    fn merge_noted(&self, _project: &Path, _branch: &str) -> bool {
        false
    }
    /// Start a cleanup card's PR lookup off the event loop. This default runs inline.
    fn begin_pr_probe(&mut self, project: &Path, record: &Dispatch) -> PrProbe
    where
        Self: Sized,
    {
        let probe = PrProbe::default();
        probe.complete(pr::probe(self, project, record));
        probe
    }
    /// Run a board `m`'s merges off the event loop, filling `job`. This default runs inline.
    fn begin_merges(&mut self, job: pr::MergeJob, rows: Vec<MergeRow>, method: MergeMethod)
    where
        Self: Sized,
    {
        pr::run_merge_job(&job, &rows, method, self);
    }
    /// Run a board cleanup's host work off the event loop, filling `job`: the board polls it
    /// and applies each row's outcome as it lands. This default runs inline.
    fn begin_cleanup(&mut self, job: CleanupJob, plan: Vec<CleanupPlanRow>, host_kind: HostKind)
    where
        Self: Sized,
    {
        run_cleanup_job(&job, &plan, host_kind, self);
    }
    /// The workspace's root pane. Only Herdr's own `workspace_not_found` is
    /// [`RootPaneError::WorkspaceGone`].
    fn root_pane(&mut self, workspace_id: &str) -> Result<String, RootPaneError>;
    /// Where a relaunch runs the agent in the recorded workspace on `worktree`: the pane it
    /// types into, or (a host that [`Self::launches_as_command`]) the exited agent's pane to
    /// [`Self::replace_agent_pane`]. Such a host types only into a bare shell there. A host
    /// that types answers [`Self::agent_pane`], the pane the start route checked.
    fn reusable_pane(
        &mut self,
        workspace_id: &str,
        agent: &str,
        _worktree: &Path,
    ) -> Result<Reuse, RootPaneError> {
        self.agent_pane(workspace_id, agent).map(Reuse::Type)
    }
    /// Open a new pane running `command` in `worktree`, labelled `label`, in the session of the
    /// exited agent's `pane_id`, then close that pane: `(new pane id, why the old pane stayed
    /// open)`. Nothing is closed when the new pane does not open.
    fn replace_agent_pane(
        &mut self,
        _pane_id: &str,
        _label: &str,
        _worktree: &Path,
        _command: &[String],
    ) -> Result<(String, Option<String>), String> {
        Err("this host cannot replace an agent pane".into())
    }
    /// Open a new pane running `command` in `worktree`, labelled `label`, beside `anchor` in its
    /// session, after the agent's own pane was closed: the new pane id. Nothing is closed. A host
    /// that types the launch line opens a shell there, whatever `command` is.
    fn add_agent_pane(
        &mut self,
        _anchor: &str,
        _label: &str,
        _worktree: &Path,
        _command: &[String],
    ) -> Result<String, String> {
        Err("this host cannot add an agent pane".into())
    }
    /// The pane of the agent named `agent` (`t<n>-<assignee>`) in the recorded workspace. Hosts
    /// with one agent pane per workspace answer [`Self::root_pane`]; Rex matches the block by
    /// its label, never another task's; Herdr takes the pane labelled `agent`, else the root
    /// pane.
    fn agent_pane(&mut self, workspace_id: &str, _agent: &str) -> Result<String, RootPaneError> {
        self.root_pane(workspace_id)
    }
    /// The pane of the agent `agent` names in the workspace of `record` ([`Self::agent_pane`], or
    /// [`Self::root_pane`] without a name) and what runs there ([`Self::pane_agent`]). A host
    /// reuses the listing that found the pane where it can; a failed agent read is
    /// [`RootPaneError::Failed`].
    fn find_agent(
        &mut self,
        record: &Dispatch,
        agent: Option<&str>,
    ) -> Result<FoundAgent, RootPaneError> {
        let workspace_id = &record.session;
        let pane = match agent {
            Some(agent) => self.agent_pane(workspace_id, agent)?,
            None => self.root_pane(workspace_id)?,
        };
        let agent = self.pane_agent(&pane).map_err(RootPaneError::Failed)?;
        Ok(FoundAgent {
            pane,
            label: None,
            agent,
        })
    }
    /// Label the agent's pane `label`. Rex labels the block before a relaunch types into it
    /// (the label liveness and replies match); Herdr labels the pane once the agent there
    /// carries that name, so the label outlives a server restart that clears the name.
    fn label_pane(&mut self, _pane_id: &str, _label: &str) -> Result<(), String> {
        Ok(())
    }
    /// Look up an existing reviewer pane or block labelled `label` for the dispatch `record`, and
    /// report whether it is busy, at a bare shell (with its cwd if known), or exited.
    fn labelled_review_pane(
        &mut self,
        _record: &Dispatch,
        _label: &str,
    ) -> Result<Option<ReviewPane>, RootPaneError> {
        Err(RootPaneError::Failed(
            "this host cannot look up reviewer panes".into(),
        ))
    }
    /// Open a reviewer pane or block labelled `label` beside `builder_agent`'s pane (or a
    /// fallback pane in `workspace_id`), in `cwd`, running `command` directly when the host
    /// launches as a command (Rex). Returns the new pane id.
    fn open_review_pane_beside(
        &mut self,
        _workspace_id: &str,
        _builder_agent: Option<&str>,
        _label: &str,
        _cwd: &Path,
        _command: Option<&[String]>,
    ) -> Result<String, RootPaneError> {
        Err(RootPaneError::Failed(
            "this host cannot open a reviewer pane".into(),
        ))
    }
    /// Close only the pane or block `pane_id`, a reviewer's or one that a failed launch added.
    fn close_review_pane(&mut self, _pane_id: &str) -> Result<(), String> {
        Err("this host cannot close a reviewer pane".into())
    }
    /// The label and working directory of `pane_id`. Hosts that keep neither answer an empty
    /// anchor, which never lets [`deliver_reply`] rename an unnamed agent.
    fn pane_anchor(&mut self, _pane_id: &str) -> Result<PaneAnchor, String> {
        Ok(PaneAnchor::default())
    }
    /// One attempt to name the agent in `pane_id` `name` (`herdr agent rename`), never retried.
    fn rename_agent(&mut self, _pane_id: &str, _name: &str) -> Result<(), RenameError> {
        Err(RenameError::Refused(
            "this host cannot rename an agent".into(),
        ))
    }
    fn run_in_pane(&mut self, pane_id: &str, command: &str) -> Result<(), String>;
    /// Whether this host starts the agent as a new tab's command (Rex) rather than typing
    /// a launch line into the pane its worktree workspace opened with (Herdr). Such a host
    /// labels the agent at launch, so there is nothing to name afterwards.
    fn launches_as_command(&self) -> bool {
        false
    }
    /// Where an agent opens whose settings say `wanted`: in a tab, unless this host runs in a pane
    /// that it can open another one beside.
    fn placement(&self, _wanted: AgentPlacement) -> AgentPlacement {
        AgentPlacement::Tab
    }
    /// Make a worktree with git alone, for an agent that opens in a pane of a workspace it shares.
    /// Its workspace id is provisional until [`Self::open_agent_split`].
    fn create_checkout(
        &mut self,
        _project: &Path,
        _branch: &str,
        _base: Option<&str>,
    ) -> Result<CreatedWorktree, String> {
        Err("this host cannot open an agent in a split".into())
    }
    /// Open a shell in `worktree` beside the pane tsk runs in, named for `agent`, for the launch line:
    /// `(workspace id, pane id)`. Only a host whose [`Self::placement`] answers a split, and that does
    /// not [launch as a command](Self::launches_as_command), has one.
    fn open_agent_split(
        &mut self,
        _agent: &str,
        _worktree: &Path,
    ) -> Result<(String, String), String> {
        Err("this host cannot open an agent in a split".into())
    }
    /// [`Self::open_agent_split`] beside the pane `anchor`, in whatever workspace that is.
    fn open_agent_beside(
        &mut self,
        _anchor: &str,
        _agent: &str,
        _worktree: &Path,
    ) -> Result<(String, String), String> {
        Err("this host cannot open an agent in a split".into())
    }
    /// Open the tab or pane that runs `command` in `worktree`, labelled `label`: `(workspace id,
    /// pane id, note)`, with a note on what did not go as asked. `placement` is what
    /// [`Self::placement`] gave. `near` is the workspace a relaunch replaces, whose session a tab
    /// goes back to while it is open. Only a host that [`Self::launches_as_command`] has one.
    fn open_agent_session(
        &mut self,
        _placement: AgentPlacement,
        _near: Option<&str>,
        _label: &str,
        _worktree: &Path,
        _command: &[String],
    ) -> Result<(String, String, Option<String>), OpenSessionError> {
        Err(OpenSessionError::Failed(
            "this host cannot open an agent session".into(),
        ))
    }
    /// The platform whose launch line and cleanup rules apply. Test hosts default to Unix.
    fn platform(&self) -> HostPlatform {
        HostPlatform::Unix
    }
    /// Store a launcher script for the dispatch in `workspace_id` and return its path.
    /// It lives under the state dir, never inside the worktree, so it is never committed.
    /// Where the launcher for the dispatch in `workspace_id` goes: absolute, so the pane finds
    /// it from the worktree.
    fn launcher_path(&self, workspace_id: &str) -> Result<PathBuf, String> {
        unwritten_launcher(workspace_id)
    }
    /// The batch file a Windows profile's `program` resolves to when the launcher would find
    /// nothing else to run ([`crate::agents::batch_only_program`]), with the profile's `env`
    /// applied as the launcher applies it. `None` when it finds something it may run.
    fn batch_only_program(
        &self,
        _program: &str,
        _env: &std::collections::BTreeMap<String, String>,
    ) -> Option<PathBuf> {
        None
    }
    /// The trusted Windows PowerShell that runs launchers, never one found from the worktree.
    fn powershell_path(&self) -> Result<PathBuf, String> {
        Ok(PathBuf::from(
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
        ))
    }
    fn write_launcher(&mut self, workspace_id: &str, _script: &str) -> Result<PathBuf, String> {
        unwritten_launcher(workspace_id)
    }
    /// Whether a fresh launcher file for `workspace_id` still sits on disk waiting to execute.
    fn launcher_pending(&self, _workspace_id: &str) -> bool {
        false
    }
    /// Whether the launcher for `workspace_id` is there, however old: one that ran is gone.
    fn launcher_unused(&self, _workspace_id: &str) -> bool {
        false
    }
    /// Delete a launcher the agent never ran (a launched one deletes itself). Best effort.
    fn remove_launcher(&mut self, _workspace_id: &str) {}
    /// Whether Git may create paths longer than Windows' MAX_PATH in `project`'s checkouts.
    fn long_paths_enabled(&mut self, _project: &Path) -> Result<bool, String> {
        Ok(true)
    }
    /// The pause before cleanup checks a worktree again that files still in use blocked: a
    /// closed workspace's agent may take a moment to exit.
    fn wait_before_retry(&mut self) {}
    /// Whether the workspace of task `number`'s dispatch, `record`, holds more than the task: its agent
    /// opened as one pane of it, or another task's did since. It then stays open, so the host cannot
    /// remove the worktree with it.
    fn shares_workspace(&mut self, _record: &Dispatch, _number: u64) -> Result<bool, String> {
        Ok(false)
    }
    /// Whether the Herdr workspace that task `number`'s dispatch, `record`, was in holds a pane of another
    /// task now. Unlike [`Self::shares_workspace`] it looks there for an agent that had one pane, too.
    fn has_other_tasks(&mut self, _record: &Dispatch, _number: u64) -> Result<bool, String> {
        Ok(false)
    }
    /// Close the workspace of task `number`'s dispatch, `record`. Rex needs the task to
    /// tell its agent from other work in a session a dispatch from before tabs opened.
    fn close_task_workspace(
        &mut self,
        record: &Dispatch,
        _number: u64,
    ) -> Result<WorkspaceClosed, String> {
        self.close_workspace(&record.session)
    }
    /// Close the reviewers of task `number` that outlived the pane its `record` names, before a
    /// relaunch records another one that does not lead to them. Says which may be one and stay open.
    fn close_left_reviewers(
        &mut self,
        _record: &Dispatch,
        _number: u64,
    ) -> Result<Option<String>, String> {
        Ok(None)
    }
    /// Close what the launch of task `number` opened, to take the launch back. In Rex another task's
    /// agent may have opened in the same tab since: that one stays. Fails when the launch's own may
    /// still be open.
    fn close_launched(&mut self, record: &Dispatch, _number: u64) -> Result<(), String> {
        self.close_workspace(&record.session).map(|_| ())
    }
    /// Close a Herdr workspace without touching its checkout (Windows cleanup closes before it
    /// checks and removes).
    fn close_workspace(&mut self, _workspace_id: &str) -> Result<WorkspaceClosed, String> {
        Err("workspace close is not supported by this host".into())
    }
    /// Record that git's removal of the worktree in `workspace_id` is under way (`true`)
    /// or settled (`false`). The mark outlives tsk.
    fn mark_removal(&mut self, _workspace_id: &str, _started: bool) {}
    /// What a marked removal that never settled left behind, or `None` when none is marked or
    /// the worktree holds changes other than the removal's deletions.
    fn interrupted_removal(
        &mut self,
        _project: &Path,
        _worktree: &Path,
        _workspace_id: &str,
    ) -> Result<Option<RemovalState>, String> {
        Ok(None)
    }
    /// Whether the worktree holds uncommitted work, untracked files included.
    fn worktree_dirty(&mut self, _worktree: &Path) -> Result<bool, String> {
        Ok(false)
    }
    /// Remove the worktree with git, marking the removal as started for the next run.
    fn remove_marked_worktree(
        &mut self,
        project: &Path,
        worktree: &Path,
        workspace_id: &str,
    ) -> Result<(), String> {
        self.mark_removal(workspace_id, true);
        self.remove_git_worktree(project, worktree)
    }
    /// What a failed removal left behind.
    fn removal_state(&mut self, _project: &Path, _worktree: &Path) -> Result<RemovalState, String> {
        Ok(RemovalState::Intact)
    }
    /// Why removing `worktree` now would fail partway on Windows, if it would.
    fn removal_blocker(
        &mut self,
        _project: &Path,
        _worktree: &Path,
    ) -> Result<Option<RemovalBlock>, String> {
        Ok(None)
    }
    /// Whether Herdr currently detects an agent in `pane_id`.
    fn pane_has_agent(&mut self, _pane_id: &str) -> Result<bool, String> {
        Err("agent detection is not supported".into())
    }
    /// The agent Herdr detects in `pane_id`, with its live name. Hosts that only answer
    /// [`Self::pane_has_agent`] report an unnamed agent, which never receives a reply.
    fn pane_agent(&mut self, pane_id: &str) -> Result<PaneAgent, String> {
        self.pane_has_agent(pane_id).map(|present| {
            if present {
                PaneAgent::Present { name: None }
            } else {
                PaneAgent::Absent
            }
        })
    }
    /// Submit `text` to the agent in `pane_id` (`herdr agent prompt`), as one message. Herdr
    /// queues it behind a working turn; it refuses an agent waiting on a prompt.
    /// [`Self::prompt_agent`] for the agent named `name`, which a host that reads the name
    /// together with the agent's state checks once more right before it sends.
    fn prompt_named(&mut self, pane_id: &str, _name: &str, text: &str) -> Result<(), PromptError> {
        self.prompt_agent(pane_id, text)
    }
    fn prompt_agent(&mut self, _pane_id: &str, _text: &str) -> Result<(), PromptError> {
        Err(PromptError::Failed(
            "agent prompts are not supported".into(),
        ))
    }
    /// Read the agent in `pane` once more and submit `text` only while it is `name`, in one
    /// check: a gone agent or another name is [`PromptError::NotInPane`]. `None` when the host
    /// checks and sends in two steps ([`Self::pane_agent`], then [`Self::prompt_named`]), which
    /// [`deliver_reply`] then runs. Never used for a Herdr dispatch, which may need its agent
    /// named again between the check and the send.
    fn prompt_if_named(
        &mut self,
        _pane: &str,
        _name: &str,
        _text: &str,
    ) -> Option<Result<(), PromptError>> {
        None
    }
    /// Launch each task in order, off the event loop where the host can. Outcomes land on the
    /// returned batch one by one; nothing is recorded on any task here. The default runs every
    /// launch before returning (test hosts); the system host runs them on its own thread.
    fn begin_launches(&mut self, jobs: Vec<EligibleDispatch>) -> LaunchBatch
    where
        Self: Sized,
    {
        let batch = LaunchBatch::new(jobs.len());
        for job in jobs {
            let outcome = launch_bulk_job(&job, self);
            batch.land(job, outcome);
        }
        batch
    }
    /// Check which `projects` are git repositories, off the event loop where the host can. The
    /// default answers before returning (test hosts).
    fn begin_git_checks(&mut self, projects: Vec<PathBuf>) -> GitChecks
    where
        Self: Sized,
    {
        let checks = GitChecks::default();
        checks.finish(check_git_projects(projects, self));
        checks
    }
    /// Inspect each planned dispatch for a cleanup card, off the event loop where the host can.
    /// The default inspects every one before returning (test hosts).
    fn begin_cleanup_inspections(
        &mut self,
        plans: Vec<CleanupPlanRow>,
        host_kind: HostKind,
    ) -> InspectionBatch
    where
        Self: Sized,
    {
        let batch = InspectionBatch::new(plans.len());
        for (index, plan) in plans.iter().enumerate() {
            batch.land(index, inspect_planned(plan, host_kind, self));
        }
        batch
    }
    /// Close the workspace of each dispatch whose worktree is gone, off the event loop where the
    /// host can: one on another machine takes as long as that machine. The default closes them
    /// before returning (test hosts).
    fn begin_workspace_closes(&mut self, workspaces: Vec<(Dispatch, u64)>) -> CloseJob
    where
        Self: Sized,
    {
        let job = CloseJob::default();
        let close = |(record, number)| close_orphaned_workspace(self, &record, number);
        job.finish(workspaces.into_iter().map(close).collect());
        job
    }
    /// Send each reply or closing message to its running agent, off the event loop where the
    /// host can. Each lands by itself, so an agent on a machine that is slow to answer holds up
    /// no other. The default sends every one before returning (test hosts).
    fn begin_replies(&mut self, jobs: Vec<ReplyJob>) -> ReplyBatch
    where
        Self: Sized,
    {
        let batch = ReplyBatch::new(jobs.len());
        for job in &jobs {
            batch.land(run_reply_job(job, self));
        }
        batch
    }
    /// [`Self::find_agent`] for going to the agent of `record`, where a pane that may be it under
    /// another label is no failure of the host.
    fn agent_to_focus(&mut self, record: &Dispatch, agent: &str) -> Result<FoundAgent, FocusError> {
        Ok(self.find_agent(record, Some(agent))?)
    }
    /// Give `pane` the focus and bring it into view.
    fn focus_pane(&mut self, _pane: &str) -> Result<PaneFocus, String> {
        Err("this host focuses no pane".into())
    }
    /// Go to a task's agent off the event loop where the host can. The default lands it before
    /// returning (test hosts).
    fn begin_focus(&mut self, request: FocusRequest) -> FocusJob
    where
        Self: Sized,
    {
        let job = FocusJob::default();
        job.finish(focus_agent_with_host(&request, self));
        job
    }
    /// Launch a reviewer off the event loop where the host can. The default runs inline before
    /// returning so inline test hosts land synchronously.
    fn begin_review_launch(&mut self, request: ReviewLaunchRequest) -> ReviewLaunchJob
    where
        Self: Sized,
    {
        let job = ReviewLaunchJob::default();
        let project_archived = super::review::request_project_archived(&request);
        job.finish(launch_reviewer_with_host(
            &request.task,
            &request.profiles,
            request.project.as_deref(),
            project_archived,
            request.host_kind,
            self,
        ));
        job
    }
}
