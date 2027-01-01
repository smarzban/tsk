//! Real process-backed [`DispatchHost`] delegating to cohesive child modules.

pub(super) mod git;
pub(super) mod herdr;
mod jobs;
pub(super) mod platform;
mod terminal;

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::agents::{AgentPlacement, DispatchSettings, MergeMethod, WorktreeSource};
use crate::domain::Dispatch;
use crate::worker_hub::WorkerWaker;

use uuid::Uuid;

use super::{
    batch::{CloseJob, GitChecks, InspectionBatch, LaunchBatch, ReplyBatch, RepoProbeCache},
    check::EligibleDispatch,
    claim::{self, ClaimError, LaunchClaim, LaunchNote, ListedWorktree, StoredTask, WorktreeBy},
    cleanup::{
        BranchDeletion, CleanupInspection, CleanupJob, CleanupPlanRow, MergeCheck, RemovalBlock,
        RemovalState,
    },
    exec::ExecutionRouter,
    focus::{FocusError, FocusJob, FocusRequest, PaneFocus},
    herdr_pane::{self, HerdrHere},
    launcher::{launcher_file_name, launcher_stem},
    pr,
    reply::ReplyJob,
    review::{ReviewLaunchJob, ReviewLaunchRequest, ReviewPane},
    rex, CreatedWorktree, DispatchHost, FoundAgent, HostKind, HostPlatform, MergeRow,
    OpenSessionError, PaneAgent, PaneAnchor, PrLookup, PrProbe, PromptError, PullRequest,
    RenameError, Reuse, RootPaneError, WorkspaceClosed,
};

/// How long dispatch waits for Herdr to detect the launched agent before leaving it unnamed.
/// Generous: an agent's first start can take many seconds (on Windows above all, or behind a
/// first-run prompt). Neither the board nor `tsk dispatch` waits on it: the board names from
/// a thread, the CLI from a detached helper process.
pub(in crate::dispatch) const AGENT_DETECTION_TIMEOUT: Duration = Duration::from_secs(30);
pub(in crate::dispatch) const AGENT_DETECTION_POLL: Duration = Duration::from_millis(250);
#[cfg(debug_assertions)]
pub(in crate::dispatch) const AGENT_DETECTION_TIMEOUT_ENV: &str =
    "TSK_TEST_AGENT_DETECTION_TIMEOUT_MS";

#[cfg(debug_assertions)]
fn agent_detection_timeout_from_raw(raw: Option<&std::ffi::OsStr>) -> Duration {
    raw.and_then(|value| value.to_str())
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|&ms| ms > 0)
        .map_or(AGENT_DETECTION_TIMEOUT, Duration::from_millis)
}

/// Effective agent-detection timeout. Release builds always return [`AGENT_DETECTION_TIMEOUT`].
/// Debug builds honor `TSK_TEST_AGENT_DETECTION_TIMEOUT_MS` (positive integer milliseconds) so
/// subprocess tests can exercise the real kill path without sleeping 30 seconds.
pub(in crate::dispatch) fn agent_detection_timeout() -> Duration {
    #[cfg(debug_assertions)]
    {
        agent_detection_timeout_from_raw(std::env::var_os(AGENT_DETECTION_TIMEOUT_ENV).as_deref())
    }
    #[cfg(not(debug_assertions))]
    {
        AGENT_DETECTION_TIMEOUT
    }
}
/// How long cleanup waits before its one retry of a removal refused by files in use.
const REMOVAL_RETRY_DELAY: Duration = Duration::from_secs(2);
/// How long `git worktree remove` may take. It deletes ignored build output too (`target`,
/// `node_modules`), file by file, so the bound is minutes, more on Windows where each delete
/// costs more; stopping it partway is what this avoids, and [`RemovalState`] reports honestly
/// when it happens anyway.
pub const REMOVAL_TIMEOUT: Duration =
    Duration::from_secs(if cfg!(windows) { 15 * 60 } else { 10 * 60 });

/// The real host: git and Herdr processes. Launchers and removal marks go under
/// `state_dir`. There is no default: every host names the store it writes beside, so a test
/// cannot reach the real one.
#[derive(Debug, Clone)]
pub struct SystemDispatchHost {
    state_dir: PathBuf,
    /// The GitHub CLI: `gh` from PATH (`gh.exe` on Windows).
    gh: PathBuf,
    /// The terminal host the worktree, workspace, and agent calls go to. Herdr unless
    /// [`Self::on`] says otherwise, so a test host never reaches a live Rex.
    kind: HostKind,
    /// Rex worktrees this host created whose tab has not opened yet, by provisional
    /// workspace id: `(project, worktree)`, so a failed launch can take the worktree back.
    rex_pending: std::collections::HashMap<String, (PathBuf, PathBuf)>,
    /// The Herdr CLI: `herdr` from PATH. Tests point it at a stub.
    herdr: PathBuf,
    /// The Rex CLI: `rex` from PATH. Tests point it at a stub.
    rex: PathBuf,
    /// Where in Rex tsk runs (`REX_BLOCK`, `REX_SESSION`): a dispatch opens its tab in that
    /// session.
    rex_here: rex::RexHere,
    /// Where in Herdr tsk runs: diffs and split agents open beside that pane.
    herdr_here: HerdrHere,
    /// Pull requests a merge just saw merged, by project and branch, until the cleanup after
    /// it looks them up once ([`DispatchHost::note_merged`]). Shared with the clones that run
    /// merges and cleanups off the event loop.
    merged: MergedPrs,
    /// Each repository's `deleteBranchOnMerge`, once gh answered it.
    delete_on_merge: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<PathBuf, bool>>>,
    /// Set for the length of one batch dispatch or bulk cleanup: what it learned of each
    /// repository once.
    probes: Option<RepoProbeCache>,
    /// Set for the length of one batch dispatch: the Rex block or Herdr pane that its last split opened.
    /// The next one opens beside that, so the pane tsk runs in is halved once.
    last_split: Option<std::sync::Arc<std::sync::Mutex<Option<String>>>>,
    /// Tells the board that work this host runs off its event loop landed.
    waker: WorkerWaker,
    /// The way to the machines that joined this board.
    router: ExecutionRouter,
    /// Works for a joined machine's board: the tasks are not in this machine's store, and tsk
    /// runs in no terminal.
    serving: bool,
    /// Pinned `[dispatch]` result for the current launch or preview, avoiding mid-launch
    /// `config.toml` reloads across worktree resolution, creation, and prompt rendering.
    pinned_dispatch: Option<Result<DispatchSettings, String>>,
}

/// [`SystemDispatchHost::merged`].
type MergedPrs =
    std::sync::Arc<std::sync::Mutex<std::collections::HashMap<(PathBuf, String), PullRequest>>>;

impl SystemDispatchHost {
    pub fn in_state_dir(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            gh: PathBuf::from("gh"),
            kind: HostKind::Herdr,
            rex_pending: std::collections::HashMap::new(),
            herdr: PathBuf::from("herdr"),
            rex: PathBuf::from("rex"),
            rex_here: rex::RexHere::default(),
            herdr_here: HerdrHere::default(),
            merged: MergedPrs::default(),
            delete_on_merge: std::sync::Arc::default(),
            probes: None,
            last_split: None,
            waker: WorkerWaker::none(),
            router: ExecutionRouter::default(),
            serving: false,
            pinned_dispatch: None,
        }
    }

    /// Reach the machines that joined this board through `router`.
    pub fn routing(mut self, router: ExecutionRouter) -> Self {
        self.router = router;
        self
    }

    /// Work for the board of a joined machine.
    pub fn serving(mut self) -> Self {
        self.serving = true;
        self
    }

    /// A clone for a thread of its own, which may wait for a machine to answer.
    fn for_worker(&self) -> Self {
        Self {
            router: self.router.clone().waiting(),
            ..self.clone()
        }
    }

    /// Wake the board through `waker` whenever work this host runs off its event loop lands.
    pub fn waking(mut self, waker: WorkerWaker) -> Self {
        self.waker = waker;
        self
    }

    /// A clone for one batch, sharing a fresh [`RepoProbeCache`].
    fn for_batch(&self) -> Self {
        Self {
            probes: Some(RepoProbeCache::default()),
            last_split: Some(std::sync::Arc::default()),
            ..self.for_worker()
        }
    }

    /// The host of this process: the one [`HostKind::detect`] names, opening Rex dispatch tabs
    /// in the session tsk runs in.
    pub fn detected(state_dir: impl Into<PathBuf>) -> Self {
        Self::in_state_dir(state_dir)
            .on(HostKind::detect())
            .in_rex(HostKind::rex_here())
            .in_herdr(HostKind::herdr_here())
    }

    /// Open Rex dispatch tabs in the session `here` names. Tests name the stub's.
    pub fn in_rex(mut self, here: rex::RexHere) -> Self {
        self.rex_here = here;
        self
    }

    /// Open diffs and split agents beside this Herdr pane.
    pub fn in_herdr(mut self, here: HerdrHere) -> Self {
        self.herdr_here = here;
        self
    }

    /// Open Rex dispatch tabs in `session`, as `REX_SESSION` names it. Tests name the stub's.
    pub fn in_rex_session(self, session: Option<String>) -> Self {
        self.in_rex(rex::RexHere {
            block: None,
            session,
        })
    }

    /// Talk to `kind`'s host: [`HostKind::Rex`] sends worktree, session, and agent calls to
    /// git and Rex; anything else keeps Herdr's.
    pub fn on(mut self, kind: HostKind) -> Self {
        self.kind = kind;
        self
    }

    /// Run this `herdr` instead of the one on PATH: tests point it at a stub.
    pub fn with_herdr(mut self, program: impl Into<PathBuf>) -> Self {
        self.herdr = program.into();
        self
    }

    /// Run this `rex` instead of the one on PATH: tests point it at a stub.
    pub fn with_rex(mut self, program: impl Into<PathBuf>) -> Self {
        self.rex = program.into();
        self
    }

    /// The command of `kind`'s host.
    fn cli_of(&self, kind: HostKind) -> &Path {
        match kind {
            HostKind::Rex => &self.rex,
            HostKind::Herdr | HostKind::Standalone => &self.herdr,
        }
    }

    fn rex(&self) -> bool {
        self.kind == HostKind::Rex
    }

    /// Run this `gh` instead of the one on PATH: tests point it at a stub.
    pub fn with_gh(mut self, program: impl Into<PathBuf>) -> Self {
        self.gh = program.into();
        self
    }

    /// The mark of a git worktree removal under way, beside the store.
    fn removal_mark(&self, workspace_id: &str) -> Result<PathBuf, String> {
        let launcher = self.launcher_file(workspace_id)?;
        let directory = launcher
            .parent()
            .and_then(Path::parent)
            .expect("launcher sits in the state dir");
        let name = format!("{}.removing", launcher_stem(workspace_id));
        Ok(directory.join("cleanups").join(name))
    }

    fn launcher_file(&self, workspace_id: &str) -> Result<PathBuf, String> {
        let path = self
            .state_dir
            .join("launchers")
            .join(launcher_file_name(workspace_id, HostPlatform::native()));
        // The pane resolves a relative path against the worktree, not where tsk wrote it.
        std::path::absolute(&path)
            .map_err(|error| format!("could not resolve {}: {error}", path.display()))
    }
}

impl DispatchHost for SystemDispatchHost {
    fn router(&self) -> ExecutionRouter {
        self.router.clone()
    }

    fn operation_over(&mut self, operation: Uuid) -> Result<Option<Option<Dispatch>>, String> {
        claim::operation_over(&self.state_dir, operation)
    }

    fn end_operation(
        &mut self,
        operation: Uuid,
        launched: Option<&Dispatch>,
    ) -> Result<(), String> {
        claim::end_operation(&self.state_dir, operation, launched)
    }

    fn adopt_launch(&mut self, workspace_id: &str, project: &Path, worktree: &Path) {
        self.adopt_launch_impl(workspace_id, project, worktree)
    }

    fn is_git_repo(&mut self, project: &Path) -> Result<bool, String> {
        self.is_git_repo_impl(project)
    }

    fn has_remote(&mut self, project: &Path) -> bool {
        self.has_remote_impl(project)
    }

    fn claim_launch(
        &mut self,
        task: Uuid,
    ) -> Result<(LaunchClaim, Option<LaunchNote>), ClaimError> {
        LaunchClaim::take(&self.state_dir, task)
    }

    fn stored_task(&mut self, task: Uuid) -> Result<StoredTask, String> {
        use crate::store::{StoreError, TaskStore};
        // A store here is from before the machine was linked, and holds none of the board's.
        if self.serving {
            return Ok(StoredTask::NoStore);
        }
        match TaskStore::new(&self.state_dir).load() {
            Ok(state) if !state.was_saved() => Ok(StoredTask::NoStore),
            Ok(state) => Ok(match state.get(task) {
                Some(task) => StoredTask::Held(Box::new(task.clone())),
                None => StoredTask::Gone,
            }),
            Err(StoreError::Missing { .. }) => Ok(StoredTask::NoStore),
            Err(error) => Err(error.to_string()),
        }
    }

    fn find_worktree(
        &mut self,
        project: &Path,
        by: WorktreeBy<'_>,
    ) -> Result<Option<ListedWorktree>, String> {
        git::find_listed_worktree(project, by)
    }

    fn confirm_dispatch(&mut self, project: &Path, record: &Dispatch) -> Result<(), String> {
        self.confirm_dispatch_impl(project, record)
    }

    fn launched_session(&mut self, note: &LaunchNote) -> Result<Option<String>, String> {
        self.launched_session_impl(note)
    }

    fn tabs_named(&mut self, agent: &str) -> Result<Vec<String>, String> {
        self.tabs_named_impl(agent)
    }

    fn resolve_base_choice(
        &mut self,
        project: &Path,
        explicit: Option<&str>,
    ) -> Result<crate::git_base::ResolvedBase, String> {
        self.resolve_base_choice_impl(project, explicit)
    }

    fn resolve_base_cached(
        &mut self,
        project: &Path,
        explicit: Option<&str>,
    ) -> Result<crate::git_base::ResolvedBase, String> {
        self.resolve_base_cached_impl(project, explicit)
    }

    fn create_worktree(
        &mut self,
        project: &Path,
        branch: &str,
        base: Option<&str>,
        label: &str,
    ) -> Result<CreatedWorktree, String> {
        self.create_worktree_impl(project, branch, base, label)
    }

    fn open_worktree(
        &mut self,
        project: &Path,
        worktree: &Path,
        label: &str,
    ) -> Result<CreatedWorktree, String> {
        self.open_worktree_impl(project, worktree, label)
    }

    fn branch_taken(&mut self, project: &Path, branch: &str) -> Result<bool, String> {
        self.branch_taken_impl(project, branch)
    }

    fn dispatch_settings(&self) -> Result<DispatchSettings, String> {
        match &self.pinned_dispatch {
            Some(settings) => settings.clone(),
            None => DispatchSettings::load(&self.state_dir).map_err(|error| error.to_string()),
        }
    }

    fn pin_dispatch_settings(&mut self, settings: Option<Result<DispatchSettings, String>>) {
        self.pinned_dispatch = settings;
    }

    fn worktree_root(&self, project: &Path) -> Result<Option<PathBuf>, String> {
        self.worktree_root_impl(project)
    }

    fn worktree_root_with_source(
        &self,
        project: &Path,
    ) -> Result<Option<(PathBuf, WorktreeSource)>, String> {
        self.worktree_root_with_source_impl(project)
    }

    fn launches_as_command(&self) -> bool {
        self.launches_as_command_impl()
    }

    fn placement(&self, wanted: AgentPlacement) -> AgentPlacement {
        self.placement_impl(wanted)
    }

    fn create_checkout(
        &mut self,
        project: &Path,
        branch: &str,
        base: Option<&str>,
    ) -> Result<CreatedWorktree, String> {
        self.create_checkout_impl(project, branch, base)
    }

    fn open_agent_beside(
        &mut self,
        anchor: &str,
        agent: &str,
        worktree: &Path,
    ) -> Result<(String, String), String> {
        herdr_pane::open_beside(&self.herdr, anchor, agent, worktree).map(herdr_pane::recorded_as)
    }

    fn open_agent_split(
        &mut self,
        agent: &str,
        worktree: &Path,
    ) -> Result<(String, String), String> {
        self.open_agent_split_impl(agent, worktree)
    }

    fn open_agent_session(
        &mut self,
        placement: AgentPlacement,
        near: Option<&str>,
        label: &str,
        worktree: &Path,
        command: &[String],
    ) -> Result<(String, String, Option<String>), OpenSessionError> {
        self.open_agent_session_impl(placement, near, label, worktree, command)
    }

    fn inspect_cleanup(
        &mut self,
        project: &Path,
        dispatch: &Dispatch,
        host_kind: HostKind,
    ) -> Result<CleanupInspection, String> {
        self.inspect_cleanup_impl(project, dispatch, host_kind)
    }

    fn inspect_cleanup_cached(
        &mut self,
        project: &Path,
        dispatch: &Dispatch,
        host_kind: HostKind,
    ) -> Result<CleanupInspection, String> {
        self.inspect_cleanup_cached_impl(project, dispatch, host_kind)
    }

    fn begin_merge_check(&mut self, project: &Path, dispatch: &Dispatch) -> Option<MergeCheck> {
        self.begin_merge_check_impl(project, dispatch)
    }

    fn remove_host_worktree(&mut self, workspace_id: &str) -> Result<(), String> {
        self.remove_host_worktree_impl(workspace_id)
    }

    fn remove_git_worktree(&mut self, project: &Path, worktree: &Path) -> Result<(), String> {
        self.remove_git_worktree_impl(project, worktree)
    }

    fn delete_merged_branch(
        &mut self,
        project: &Path,
        branch: &str,
        base_ref: &str,
    ) -> Result<BranchDeletion, String> {
        self.delete_merged_branch_impl(project, branch, base_ref)
    }

    fn pull_request(&mut self, project: &Path, branch: &str) -> PrLookup {
        self.pull_request_impl(project, branch)
    }

    fn note_merged(&mut self, project: &Path, branch: &str, pr: &PullRequest) {
        self.note_merged_impl(project, branch, pr)
    }

    fn merge_noted(&self, project: &Path, branch: &str) -> bool {
        self.merge_noted_impl(project, branch)
    }

    fn delete_branch_on_merge(&mut self, project: &Path) -> Option<bool> {
        self.delete_branch_on_merge_impl(project)
    }

    fn merge_pull_request(
        &mut self,
        project: &Path,
        branch: &str,
        method: MergeMethod,
        head: &str,
    ) -> Result<(), String> {
        self.merge_pull_request_impl(project, branch, method, head)
    }

    fn branch_tip(&mut self, project: &Path, branch: &str) -> Result<Option<String>, String> {
        self.branch_tip_impl(project, branch)
    }

    fn delete_branch_at_tip(
        &mut self,
        project: &Path,
        branch: &str,
        tip: &str,
    ) -> Result<BranchDeletion, String> {
        self.delete_branch_at_tip_impl(project, branch, tip)
    }

    fn remote_branch_exists(
        &mut self,
        project: &Path,
        remote: &str,
        branch: &str,
    ) -> Result<bool, String> {
        self.remote_branch_exists_impl(project, remote, branch)
    }

    fn pause(&mut self, duration: Duration) {
        self.pause_impl(duration)
    }

    fn begin_pr_probe(&mut self, project: &Path, record: &Dispatch) -> PrProbe {
        self.begin_pr_probe_impl(project, record)
    }

    fn begin_merges(&mut self, job: pr::MergeJob, rows: Vec<MergeRow>, method: MergeMethod) {
        self.begin_merges_impl(job, rows, method)
    }

    fn begin_cleanup(&mut self, job: CleanupJob, plan: Vec<CleanupPlanRow>, host_kind: HostKind) {
        self.begin_cleanup_impl(job, plan, host_kind)
    }

    fn root_pane(&mut self, workspace_id: &str) -> Result<String, RootPaneError> {
        self.root_pane_impl(workspace_id)
    }

    fn reusable_pane(
        &mut self,
        workspace_id: &str,
        agent: &str,
        worktree: &Path,
    ) -> Result<Reuse, RootPaneError> {
        self.reusable_pane_impl(workspace_id, agent, worktree)
    }

    fn replace_agent_pane(
        &mut self,
        pane_id: &str,
        label: &str,
        worktree: &Path,
        command: &[String],
    ) -> Result<(String, Option<String>), String> {
        self.replace_agent_pane_impl(pane_id, label, worktree, command)
    }

    fn add_agent_pane(
        &mut self,
        anchor: &str,
        label: &str,
        worktree: &Path,
        command: &[String],
    ) -> Result<String, String> {
        self.add_agent_pane_impl(anchor, label, worktree, command)
    }

    fn agent_pane(&mut self, workspace_id: &str, agent: &str) -> Result<String, RootPaneError> {
        self.agent_pane_impl(workspace_id, agent)
    }

    fn find_agent(
        &mut self,
        record: &Dispatch,
        agent: Option<&str>,
    ) -> Result<FoundAgent, RootPaneError> {
        self.find_agent_impl(record, agent)
    }

    fn label_pane(&mut self, pane_id: &str, label: &str) -> Result<(), String> {
        self.label_pane_impl(pane_id, label)
    }

    fn labelled_review_pane(
        &mut self,
        record: &Dispatch,
        label: &str,
    ) -> Result<Option<ReviewPane>, RootPaneError> {
        self.labelled_review_pane_impl(record, label)
    }

    fn open_review_pane_beside(
        &mut self,
        workspace_id: &str,
        builder_agent: Option<&str>,
        label: &str,
        cwd: &Path,
        command: Option<&[String]>,
    ) -> Result<String, RootPaneError> {
        self.open_review_pane_beside_impl(workspace_id, builder_agent, label, cwd, command)
    }

    fn close_review_pane(&mut self, pane_id: &str) -> Result<(), String> {
        self.close_review_pane_impl(pane_id)
    }

    fn pane_anchor(&mut self, pane_id: &str) -> Result<PaneAnchor, String> {
        self.pane_anchor_impl(pane_id)
    }

    fn rename_agent(&mut self, pane_id: &str, name: &str) -> Result<(), RenameError> {
        self.rename_agent_impl(pane_id, name)
    }

    fn run_in_pane(&mut self, pane_id: &str, command: &str) -> Result<(), String> {
        self.run_in_pane_impl(pane_id, command)
    }

    fn pane_has_agent(&mut self, pane_id: &str) -> Result<bool, String> {
        self.pane_has_agent_impl(pane_id)
    }

    fn pane_agent(&mut self, pane_id: &str) -> Result<PaneAgent, String> {
        self.pane_agent_impl(pane_id)
    }

    fn prompt_named(&mut self, pane_id: &str, name: &str, text: &str) -> Result<(), PromptError> {
        self.prompt_named_impl(pane_id, name, text)
    }

    fn prompt_if_named(
        &mut self,
        pane: &str,
        name: &str,
        text: &str,
    ) -> Option<Result<(), PromptError>> {
        self.prompt_if_named_impl(pane, name, text)
    }

    fn prompt_agent(&mut self, pane_id: &str, text: &str) -> Result<(), PromptError> {
        self.prompt_agent_impl(pane_id, text)
    }

    fn platform(&self) -> HostPlatform {
        self.platform_impl()
    }

    fn launcher_path(&self, workspace_id: &str) -> Result<PathBuf, String> {
        self.launcher_path_impl(workspace_id)
    }

    fn batch_only_program(
        &self,
        program: &str,
        env: &std::collections::BTreeMap<String, String>,
    ) -> Option<PathBuf> {
        self.batch_only_program_impl(program, env)
    }

    fn powershell_path(&self) -> Result<PathBuf, String> {
        self.powershell_path_impl()
    }

    fn write_launcher(&mut self, workspace_id: &str, script: &str) -> Result<PathBuf, String> {
        self.write_launcher_impl(workspace_id, script)
    }

    fn launcher_unused(&self, workspace_id: &str) -> bool {
        self.launcher_path_impl(workspace_id)
            .is_ok_and(|launcher| launcher.exists())
    }

    fn launcher_pending(&self, workspace_id: &str) -> bool {
        self.launcher_pending_impl(workspace_id)
    }

    fn remove_launcher(&mut self, workspace_id: &str) {
        self.remove_launcher_impl(workspace_id)
    }

    fn long_paths_enabled(&mut self, project: &Path) -> Result<bool, String> {
        self.long_paths_enabled_impl(project)
    }

    fn wait_before_retry(&mut self) {
        self.wait_before_retry_impl()
    }

    fn shares_workspace(&mut self, record: &Dispatch, number: u64) -> Result<bool, String> {
        self.shares_workspace_impl(record, number)
    }

    fn open_panes(&mut self) -> Result<Vec<String>, String> {
        match self.rex() {
            true => Ok(Vec::new()),
            false => herdr_pane::all_open(&self.herdr),
        }
    }

    fn close_task_workspace(
        &mut self,
        record: &Dispatch,
        number: u64,
    ) -> Result<WorkspaceClosed, String> {
        self.close_task_workspace_impl(record, number, rex::Closing::Dispatch)
    }

    fn close_left_reviewers(
        &mut self,
        record: &Dispatch,
        number: u64,
    ) -> Result<Option<String>, String> {
        self.close_left_reviewers_impl(record, number)
    }

    fn close_launched(&mut self, record: &Dispatch, number: u64) -> Result<(), String> {
        self.close_task_workspace_impl(record, number, rex::Closing::Launch)
            .map(|_| ())
    }

    fn mark_removal(&mut self, workspace_id: &str, started: bool) {
        self.mark_removal_impl(workspace_id, started)
    }

    fn interrupted_removal(
        &mut self,
        project: &Path,
        worktree: &Path,
        workspace_id: &str,
    ) -> Result<Option<RemovalState>, String> {
        self.interrupted_removal_impl(project, worktree, workspace_id)
    }

    fn removal_state(&mut self, project: &Path, worktree: &Path) -> Result<RemovalState, String> {
        self.removal_state_impl(project, worktree)
    }

    fn worktree_dirty(&mut self, worktree: &Path) -> Result<bool, String> {
        self.worktree_dirty_impl(worktree)
    }

    fn remove_marked_worktree(
        &mut self,
        project: &Path,
        worktree: &Path,
        workspace_id: &str,
    ) -> Result<(), String> {
        self.remove_marked_worktree_impl(project, worktree, workspace_id)
    }

    fn removal_blocker(
        &mut self,
        project: &Path,
        worktree: &Path,
    ) -> Result<Option<RemovalBlock>, String> {
        self.removal_blocker_impl(project, worktree)
    }

    fn begin_launches(&mut self, jobs: Vec<EligibleDispatch>) -> LaunchBatch {
        self.begin_launches_impl(jobs)
    }

    fn begin_git_checks(&mut self, projects: Vec<PathBuf>) -> GitChecks {
        self.begin_git_checks_impl(projects)
    }

    fn begin_cleanup_inspections(
        &mut self,
        plans: Vec<CleanupPlanRow>,
        host_kind: HostKind,
    ) -> InspectionBatch {
        self.begin_cleanup_inspections_impl(plans, host_kind)
    }

    fn begin_workspace_closes(&mut self, workspaces: Vec<(Dispatch, u64)>) -> CloseJob {
        self.begin_workspace_closes_impl(workspaces)
    }

    fn begin_replies(&mut self, jobs: Vec<ReplyJob>) -> ReplyBatch {
        self.begin_replies_impl(jobs)
    }

    fn agent_to_focus(&mut self, record: &Dispatch, agent: &str) -> Result<FoundAgent, FocusError> {
        self.agent_to_focus_impl(record, agent)
    }

    fn focus_pane(&mut self, pane: &str) -> Result<PaneFocus, String> {
        self.focus_pane_impl(pane)
    }

    fn begin_focus(&mut self, request: FocusRequest) -> FocusJob {
        self.begin_focus_impl(request)
    }

    fn begin_review_launch(&mut self, request: ReviewLaunchRequest) -> ReviewLaunchJob {
        self.begin_review_launch_impl(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_agent_detection_constants_match_contract() {
        assert_eq!(AGENT_DETECTION_TIMEOUT, Duration::from_secs(30));
        assert_eq!(AGENT_DETECTION_POLL, Duration::from_millis(250));
        assert_eq!(
            super::super::review::LAUNCHER_PENDING_WINDOW,
            Duration::from_secs(30)
        );
        #[cfg(debug_assertions)]
        {
            assert_eq!(
                agent_detection_timeout_from_raw(None),
                Duration::from_secs(30)
            );
            assert_eq!(
                agent_detection_timeout_from_raw(Some(std::ffi::OsStr::new("0"))),
                Duration::from_secs(30)
            );
            assert_eq!(
                agent_detection_timeout_from_raw(Some(std::ffi::OsStr::new("not-a-number"))),
                Duration::from_secs(30)
            );
            assert_eq!(
                agent_detection_timeout_from_raw(Some(std::ffi::OsStr::new("1500"))),
                Duration::from_millis(1500)
            );
        }
    }
}
