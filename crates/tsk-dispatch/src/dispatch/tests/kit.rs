//! Shared test host (`FakeHost`), profile fixtures, and temp git helpers.

use std::fs;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(unix)]
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use uuid::Uuid;

use crate::agents::{AgentPlacement, AgentProfiles, MergeMethod};
#[cfg(unix)]
use crate::domain::AgentHost;
use crate::domain::{Dispatch, DomainState, ProvenanceOrigin, TaskScope};
#[cfg(unix)]
use crate::git_fixture::Fixture;

#[cfg(unix)]
use super::super::host::herdr_worktree_directory;
use super::super::launcher::launcher_file_name;
use super::super::*;

pub(super) static SEQ: AtomicU64 = AtomicU64::new(0);

/// A process exit status carrying `code`, built the way each platform encodes it.
pub(super) fn exit_code(code: u8) -> std::process::ExitStatus {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(i32::from(code) << 8)
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(u32::from(code))
    }
}

#[derive(Default)]
pub(super) struct FakeHost {
    pub(super) git: bool,
    pub(super) no_remote: bool,
    pub(super) has_remote_checks: usize,
    pub(super) taken: Vec<String>,
    pub(super) fail_taken: Option<String>,
    /// What `dispatch_settings` returns; defaults to empty settings.
    pub(super) dispatch_settings: Option<Result<crate::agents::DispatchSettings, String>>,
    /// What `worktree_root` refuses with: a bad `[dispatch]` or `[project]` `worktrees`.
    pub(super) fail_root: Option<String>,
    pub(super) created_labels: Vec<String>,
    pub(super) fail_create: Option<String>,
    pub(super) fail_run: Option<String>,
    pub(super) pane_agent: Option<bool>,
    pub(super) agent_checks: usize,
    pub(super) creates: usize,
    pub(super) roots: usize,
    pub(super) runs: Vec<(String, String)>,
    pub(super) created_bases: Vec<Option<String>>,
    pub(super) inspected_bases: Vec<Option<String>>,
    pub(super) cleanup: Option<CleanupInspection>,
    pub(super) removed_herdr: usize,
    pub(super) removed_git: usize,
    pub(super) deleted_branches: usize,
    pub(super) windows: bool,
    pub(super) launchers: Vec<(String, String)>,
    pub(super) removed_launchers: Vec<String>,
    pub(super) long_paths: Option<bool>,
    /// Errors the next Herdr or git worktree removals return, oldest first.
    pub(super) herdr_remove_errors: Vec<String>,
    pub(super) git_remove_errors: Vec<String>,
    pub(super) retry_waits: usize,
    /// What the next Windows removal checks find, oldest first; then nothing.
    pub(super) blockers: Vec<Option<RemovalBlock>>,
    pub(super) blocker_checks: usize,
    pub(super) closed: usize,
    /// Every workspace closed by id, in order.
    pub(super) closed_ids: Vec<String>,
    /// Every task-scoped workspace close `(workspace_id, number)`, in order.
    pub(super) closed_task_ids: Vec<(String, u64)>,
    /// What a workspace close returns instead of closing.
    pub(super) close_error: Option<String>,
    /// The state dir launchers go under; `C:\Users\Some One\tsk` when unset.
    pub(super) state_dir: Option<String>,
    /// What a failed Windows removal left; `Intact` when unset.
    pub(super) left_behind: Option<RemovalState>,
    /// What an unsettled removal from an earlier run left, if one is marked.
    pub(super) interrupted: Option<RemovalState>,
    pub(super) marks: Vec<(String, bool)>,
    /// Work the agent wrote while its workspace closed.
    pub(super) dirty_after_close: bool,
    /// The repository has no `origin/HEAD`.
    pub(super) no_default_base: bool,
    /// What fake `gh pr view` answers; `None` is no `gh` at all.
    pub(super) pr: Option<PrLookup>,
    pub(super) pr_lookups: usize,
    /// The local branch tip.
    pub(super) tip: Option<String>,
    pub(super) deleted_at_tip: Vec<String>,
    /// Every fake `gh pr merge`: branch, method, head.
    pub(super) merges: Vec<(String, MergeMethod, String)>,
    pub(super) merge_error: Option<String>,
    /// `gh pr merge` succeeds but only queues: the PR stays open.
    pub(super) merge_queues: bool,
    /// The commit the base resolves to; unknown when unset.
    pub(super) base_commit: Option<String>,
    /// Herdr says the recorded workspace is gone, so a relaunch reopens one.
    pub(super) workspace_gone: bool,
    /// What a Windows profile's program resolves to when only batch files match.
    pub(super) batch_only: Option<PathBuf>,
    /// The worktree holds uncommitted work from the start.
    pub(super) dirty: bool,
    /// Why a delete at a tip keeps the branch instead.
    pub(super) branch_kept: Option<BranchRetentionReason>,
    /// A whole-store restore of this document lands in this store as a pane command runs.
    pub(super) restore_on_run: Option<(PathBuf, Vec<u8>)>,
    /// What another process does as each pane command runs, given its number from 1.
    pub(super) on_run: Option<Box<dyn FnMut(usize)>>,
    /// The state directory launches are claimed in and stored dispatches read from; without
    /// one nothing is claimed.
    pub(super) claims: Option<PathBuf>,
    /// The worktree git lists for an interrupted launch.
    pub(super) listed: Option<ListedWorktree>,
    /// Every worktree looked for: its path, and its branch when that was asked too.
    pub(super) looked_for: Vec<(PathBuf, Option<String>)>,
    /// From when on the disk is full for launch notes: the `claim`, or the `run`.
    pub(super) notes_fail_from: Option<&'static str>,
    /// The claim whose notes fail later.
    pub(super) claimed: Option<LaunchClaim>,
    /// Runs as a launcher is written.
    pub(super) on_launcher: Option<Box<dyn FnMut()>>,
    /// The launcher of the interrupted launch never ran. Removing it works, unless it is `stuck`.
    pub(super) launcher_unused: bool,
    pub(super) launcher_stuck: bool,
    /// Runs before a launcher is removed.
    pub(super) on_remove_launcher: Option<Box<dyn FnMut()>>,
    /// When the last listing of the agent's tabs, a slow one, was over.
    pub(super) tabs_listed: Option<SystemTime>,
    /// The tabs Rex says carry the agent's name.
    pub(super) named_tabs: Vec<String>,
    /// What Rex answers when asked for an interrupted launch's tab; the noted one when unset.
    pub(super) launched_tab: Option<Result<Option<String>, String>>,
    /// Every worktree a workspace was opened on.
    pub(super) opened: Vec<PathBuf>,
    /// Runs as a worktree is created, and as an agent's session is opened.
    pub(super) on_create: Option<Box<dyn FnMut()>>,
    pub(super) on_session: Option<Box<dyn FnMut()>>,
    /// Runs as the host is asked whether a pane has an agent.
    pub(super) on_agent_check: Option<Box<dyn FnMut()>>,
    /// Launch as a session's command, as Rex does: what opening the session returns.
    pub(super) command_session: Option<Result<(String, String), String>>,
    /// That answer's failure leaves open whether a tab opened.
    pub(super) session_uncertain: bool,
    /// What `reusable_pane` returns for a relaunch; falls back to `agent_pane` when `None`.
    pub(super) reuse: Option<Result<Reuse, RootPaneError>>,
    /// Every session opened: label, worktree, command.
    pub(super) sessions: Vec<(String, PathBuf, Vec<String>)>,
    /// Every replaced agent pane: pane, label, worktree, command.
    pub(super) replaced: Vec<(String, String, PathBuf, Vec<String>)>,
    /// Every added agent pane: anchor, label, worktree, command.
    pub(super) added: Vec<(String, String, PathBuf, Vec<String>)>,
    /// Every pane labelled before a relaunch typed into it: pane, label.
    pub(super) labels: Vec<(String, String)>,
    /// Workspace closes and git worktree removals, in the order they ran.
    pub(super) events: Vec<&'static str>,
    /// What fake gh says of the repository's `deleteBranchOnMerge`; unknown when unset.
    pub(super) delete_on_merge: Option<bool>,
    /// Remote-branch checks after a merge, and the waits between them.
    pub(super) remote_checks: usize,
    pub(super) pauses: usize,
}

impl DispatchHost for FakeHost {
    fn claim_launch(
        &mut self,
        task: Uuid,
    ) -> Result<(LaunchClaim, Option<LaunchNote>), ClaimError> {
        match &self.claims {
            Some(dir) => {
                LaunchClaim::take(dir, task).inspect(|(claim, _)| match self.notes_fail_from {
                    Some("claim") => claim.fail_notes(),
                    Some(_) => self.claimed = Some(claim.clone()),
                    None => {}
                })
            }
            None => Ok((LaunchClaim::default(), None)),
        }
    }

    fn has_remote(&mut self, _: &Path) -> bool {
        self.has_remote_checks += 1;
        !self.no_remote
    }

    fn stored_task(&mut self, task: Uuid) -> Result<StoredTask, String> {
        match &self.claims {
            Some(dir) => SystemDispatchHost::in_state_dir(dir).stored_task(task),
            None => Ok(StoredTask::NoStore),
        }
    }

    fn find_worktree(
        &mut self,
        _: &Path,
        by: WorktreeBy<'_>,
    ) -> Result<Option<ListedWorktree>, String> {
        self.looked_for
            .push((by.path.to_path_buf(), by.branch.map(str::to_string)));
        Ok(self.listed.clone())
    }

    fn launched_session(&mut self, note: &LaunchNote) -> Result<Option<String>, String> {
        self.launched_tab
            .clone()
            .unwrap_or_else(|| Ok(Some(note.record.session.clone())))
    }

    fn launcher_unused(&self, _: &str) -> bool {
        self.launcher_unused
    }

    fn tabs_named(&mut self, _: &str) -> Result<Vec<String>, String> {
        // Until the clock has moved, however coarse it is: a time taken before is an earlier one.
        let started = SystemTime::now();
        while SystemTime::now() == started {
            std::thread::yield_now();
        }
        self.tabs_listed = Some(SystemTime::now());
        Ok(self.named_tabs.clone())
    }

    fn launches_as_command(&self) -> bool {
        self.command_session.is_some()
    }

    fn label_pane(&mut self, pane: &str, label: &str) -> Result<(), String> {
        self.labels.push((pane.into(), label.into()));
        Ok(())
    }

    fn open_agent_session(
        &mut self,
        _: AgentPlacement,
        _near: Option<&str>,
        label: &str,
        worktree: &Path,
        command: &[String],
    ) -> Result<(String, String, Option<String>), OpenSessionError> {
        self.sessions
            .push((label.into(), worktree.to_path_buf(), command.to_vec()));
        if let Some(on_session) = &mut self.on_session {
            on_session();
        }
        self.command_session
            .clone()
            .expect("a command-session host")
            .map(|(session, pane)| (session, pane, None))
            .map_err(match self.session_uncertain {
                true => OpenSessionError::Uncertain,
                false => OpenSessionError::Failed,
            })
    }

    fn reusable_pane(
        &mut self,
        workspace_id: &str,
        agent: &str,
        _worktree: &Path,
    ) -> Result<Reuse, RootPaneError> {
        match &self.reuse {
            Some(result) => result.clone(),
            None => self.agent_pane(workspace_id, agent).map(Reuse::Type),
        }
    }

    fn replace_agent_pane(
        &mut self,
        pane_id: &str,
        label: &str,
        worktree: &Path,
        command: &[String],
    ) -> Result<(String, Option<String>), String> {
        if let Some(on_session) = &mut self.on_session {
            on_session();
        }
        self.replaced.push((
            pane_id.into(),
            label.into(),
            worktree.to_path_buf(),
            command.to_vec(),
        ));
        Ok(("session:s1/block:c1".into(), None))
    }

    fn add_agent_pane(
        &mut self,
        anchor: &str,
        label: &str,
        worktree: &Path,
        command: &[String],
    ) -> Result<String, String> {
        if let Some(on_session) = &mut self.on_session {
            on_session();
        }
        self.added.push((
            anchor.into(),
            label.into(),
            worktree.to_path_buf(),
            command.to_vec(),
        ));
        Ok("session:s1/block:c2".into())
    }

    fn is_git_repo(&mut self, _: &Path) -> Result<bool, String> {
        Ok(self.git)
    }

    fn resolve_base(&mut self, _: &Path) -> Result<String, String> {
        if self.no_default_base {
            return Err("repo has no origin default branch".into());
        }
        Ok("main".into())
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
            commit: self.base_commit.clone(),
            remote: None,
            warning: None,
        })
    }

    fn open_worktree(
        &mut self,
        _: &Path,
        worktree: &Path,
        _: &str,
    ) -> Result<CreatedWorktree, String> {
        self.opened.push(worktree.to_path_buf());
        Ok(CreatedWorktree {
            path: worktree.to_path_buf(),
            branch: String::new(),
            workspace_id: "w10".into(),
            root_pane_id: "w10:p1".into(),
        })
    }

    fn batch_only_program(
        &self,
        _: &str,
        _: &std::collections::BTreeMap<String, String>,
    ) -> Option<PathBuf> {
        self.batch_only.clone()
    }

    fn dispatch_settings(&self) -> Result<crate::agents::DispatchSettings, String> {
        self.dispatch_settings
            .clone()
            .unwrap_or_else(|| Ok(crate::agents::DispatchSettings::default()))
    }

    fn worktree_root(&self, _: &Path) -> Result<Option<PathBuf>, String> {
        match &self.fail_root {
            Some(error) => Err(error.clone()),
            None => Ok(Some(PathBuf::from("/worktrees"))),
        }
    }

    fn branch_taken(&mut self, _: &Path, branch: &str) -> Result<bool, String> {
        if let Some(error) = self.fail_taken.clone() {
            return Err(error);
        }
        Ok(self.taken.iter().any(|taken| taken == branch))
    }

    fn create_worktree(
        &mut self,
        _: &Path,
        branch: &str,
        base: Option<&str>,
        label: &str,
    ) -> Result<CreatedWorktree, String> {
        self.creates += 1;
        if let Some(on_create) = &mut self.on_create {
            on_create();
        }
        self.created_bases.push(base.map(str::to_string));
        self.created_labels.push(label.into());
        if let Some(error) = self.fail_create.clone() {
            return Err(error);
        }
        Ok(CreatedWorktree {
            path: "/tmp/worktree".into(),
            branch: branch.into(),
            workspace_id: "w9".into(),
            root_pane_id: "w9:p1".into(),
        })
    }

    fn inspect_cleanup(
        &mut self,
        _: &Path,
        dispatch: &Dispatch,
        _: HostKind,
    ) -> Result<CleanupInspection, String> {
        self.inspected_bases.push(dispatch.base.clone());
        self.cleanup
            .clone()
            .ok_or_else(|| "cleanup inspection not configured".into())
    }

    fn remove_host_worktree(&mut self, _: &str) -> Result<(), String> {
        self.removed_herdr += 1;
        match self.herdr_remove_errors.is_empty() {
            true => Ok(()),
            false => Err(self.herdr_remove_errors.remove(0)),
        }
    }

    fn remove_git_worktree(&mut self, _: &Path, _: &Path) -> Result<(), String> {
        self.events.push("git-remove");
        self.removed_git += 1;
        match self.git_remove_errors.is_empty() {
            true => Ok(()),
            false => Err(self.git_remove_errors.remove(0)),
        }
    }

    fn platform(&self) -> HostPlatform {
        if self.windows {
            HostPlatform::Windows
        } else {
            HostPlatform::Unix
        }
    }

    fn launcher_path(&self, workspace_id: &str) -> Result<PathBuf, String> {
        let name = launcher_file_name(workspace_id, self.platform());
        if !self.windows {
            let state = self.state_dir.as_deref().unwrap_or("/home/some one/tsk");
            return Ok(PathBuf::from(format!("{state}/launchers/{name}")));
        }
        let state = self
            .state_dir
            .as_deref()
            .unwrap_or(r"C:\Users\Some One\tsk");
        Ok(PathBuf::from(format!(r"{state}\launchers\{name}")))
    }

    fn write_launcher(&mut self, workspace_id: &str, script: &str) -> Result<PathBuf, String> {
        if let Some(on_launcher) = &mut self.on_launcher {
            on_launcher();
        }
        self.launchers.push((workspace_id.into(), script.into()));
        self.launcher_path(workspace_id)
    }

    fn removal_state(&mut self, _: &Path, _: &Path) -> Result<RemovalState, String> {
        Ok(self.left_behind.unwrap_or(RemovalState::Intact))
    }

    fn mark_removal(&mut self, workspace_id: &str, started: bool) {
        self.marks.push((workspace_id.into(), started));
    }

    fn worktree_dirty(&mut self, _: &Path) -> Result<bool, String> {
        Ok(self.dirty || (self.closed > 0 && self.dirty_after_close))
    }

    fn interrupted_removal(
        &mut self,
        _: &Path,
        _: &Path,
        _: &str,
    ) -> Result<Option<RemovalState>, String> {
        Ok(self.interrupted)
    }

    fn remove_launcher(&mut self, workspace_id: &str) {
        if let Some(on_remove) = &mut self.on_remove_launcher {
            on_remove();
        }
        self.removed_launchers.push(workspace_id.into());
        self.launcher_unused &= self.launcher_stuck;
    }

    fn long_paths_enabled(&mut self, _: &Path) -> Result<bool, String> {
        self.long_paths.ok_or_else(|| "git config failed".into())
    }

    fn wait_before_retry(&mut self) {
        self.retry_waits += 1;
    }

    fn close_task_workspace(
        &mut self,
        record: &Dispatch,
        number: u64,
    ) -> Result<WorkspaceClosed, String> {
        self.closed_task_ids.push((record.session.clone(), number));
        self.close_workspace(&record.session)?;
        Ok(WorkspaceClosed::whole())
    }

    fn close_workspace(
        &mut self,
        workspace_id: &str,
    ) -> Result<crate::dispatch::WorkspaceClosed, String> {
        if let Some(error) = self.close_error.clone() {
            return Err(error);
        }
        self.events.push("close");
        self.closed += 1;
        self.closed_ids.push(workspace_id.into());
        Ok(crate::dispatch::WorkspaceClosed::whole())
    }

    fn removal_blocker(&mut self, _: &Path, _: &Path) -> Result<Option<RemovalBlock>, String> {
        self.blocker_checks += 1;
        Ok(match self.blockers.is_empty() {
            true => None,
            false => self.blockers.remove(0),
        })
    }

    fn delete_branch(&mut self, _: &Path, _: &str) -> Result<(), String> {
        self.deleted_branches += 1;
        Ok(())
    }

    fn pull_request(&mut self, _: &Path, _: &str) -> PrLookup {
        self.pr_lookups += 1;
        self.pr.clone().unwrap_or(Err(PrLookupError::Missing))
    }

    fn branch_tip(&mut self, _: &Path, _: &str) -> Result<Option<String>, String> {
        Ok(self.tip.clone())
    }

    fn delete_branch_at_tip(
        &mut self,
        _: &Path,
        _: &str,
        tip: &str,
    ) -> Result<BranchDeletion, String> {
        self.deleted_at_tip.push(tip.into());
        Ok(self
            .branch_kept
            .map_or(BranchDeletion::Removed, BranchDeletion::Kept))
    }

    fn merge_pull_request(
        &mut self,
        _: &Path,
        branch: &str,
        method: MergeMethod,
        head: &str,
    ) -> Result<(), String> {
        self.merges.push((branch.into(), method, head.into()));
        if let Some(error) = self.merge_error.clone() {
            return Err(error);
        }
        if !self.merge_queues {
            if let Some(Ok(Some(pr))) = self.pr.as_mut() {
                pr.state = pr::PrState::Merged;
            }
        }
        Ok(())
    }

    fn remote_branch_exists(&mut self, _: &Path, _: &str, _: &str) -> Result<bool, String> {
        self.remote_checks += 1;
        Ok(true)
    }

    fn pause(&mut self, _: Duration) {
        self.pauses += 1;
    }

    fn delete_branch_on_merge(&mut self, _: &Path) -> Option<bool> {
        self.delete_on_merge
    }

    fn root_pane(&mut self, id: &str) -> Result<String, crate::dispatch::RootPaneError> {
        self.roots += 1;
        if self.workspace_gone {
            return Err(RootPaneError::WorkspaceGone(format!("{id} not found")));
        }
        Ok("w9:p1".into())
    }

    fn run_in_pane(&mut self, pane: &str, command: &str) -> Result<(), String> {
        self.runs.push((pane.into(), command.into()));
        if let Some(claim) = self.claimed.take() {
            claim.fail_notes();
        }
        if let Some(on_run) = &mut self.on_run {
            on_run(self.runs.len());
        }
        if let Some((dir, document)) = self.restore_on_run.take() {
            crate::store::TaskStore::new(dir)
                .restore_document(&document, SystemTime::now())
                .expect("restore");
        }
        if let Some(error) = self.fail_run.clone() {
            Err(error)
        } else {
            Ok(())
        }
    }

    fn pane_has_agent(&mut self, _: &str) -> Result<bool, String> {
        self.agent_checks += 1;
        if let Some(on_check) = &mut self.on_agent_check {
            on_check();
        }
        self.pane_agent.ok_or_else(|| "herdr unreachable".into())
    }
}

/// The launch behind a dispatch result, as its caller holds it until the record is saved.
pub(super) fn launch_of(result: &DispatchResult) -> Launched {
    Launched {
        record: result.record.clone(),
        naming: result.naming.clone(),
        warning: result.warning.clone(),
        undo: result.undo.clone(),
        claim: result.claim.clone(),
    }
}

pub(in crate::dispatch) fn profiles() -> (PathBuf, AgentProfiles) {
    let path = std::env::temp_dir().join(format!(
        "tsk-dispatch-profiles-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&path).expect("mkdir");
    fs::write(
        path.join("config.toml"),
        "[agent.implementer]\ncommand = [\"runner\", \"{worktree}\", \"{branch}\", \"{prompt}\"]\n",
    )
    .expect("agents");
    let loaded = AgentProfiles::load(&path).expect("profiles");
    (path, loaded)
}

pub(super) fn task() -> (DomainState, Uuid) {
    let mut state = DomainState::new();
    let id = state
        .create_assigned(
            "Ship Dispatch!!!",
            Some("notes".into()),
            TaskScope::Project {
                path: "/repos/app".into(),
            },
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("task");
    state.assign_numbers_for_persistence();
    (state, id)
}

pub(super) fn windows_host() -> FakeHost {
    FakeHost {
        git: true,
        windows: true,
        long_paths: Some(true),
        ..FakeHost::default()
    }
}

/// Decode every `TskText '…'` value of a launcher, in order.
pub(super) fn launcher_values(script: &str) -> Vec<String> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    script
        .split("(TskText '")
        .skip(1)
        .map(|rest| {
            let encoded = &rest[..rest.find('\'').expect("closing quote")];
            String::from_utf8(STANDARD.decode(encoded).expect("base64")).expect("utf-8")
        })
        .collect()
}

/// The pane types one fixed line; task text and `env` values reach the agent only through
/// the launcher file, and never the stored record (tsk.json, `tsk list --json`, backups).
pub(super) fn layered_profiles() -> AgentProfiles {
    profiles_from(
        "[project.\"/repos/app/\"]\nreview_on = \"coordinator\"\n\
         prompt_append = \"Project rule for T{number}.\"\n\
         [agent.implementer]\ncommand = [\"runner\"]\nprompt_append = \"Profile rule.\"\n",
    )
}

/// The profiles a `config.toml` with this text gives.
pub(super) fn profiles_from(config: &str) -> AgentProfiles {
    let path = std::env::temp_dir().join(format!(
        "tsk-dispatch-layered-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&path).expect("mkdir");
    fs::write(path.join("config.toml"), config).expect("config");
    let profiles = AgentProfiles::load(&path).expect("profiles");
    fs::remove_dir_all(path).expect("cleanup");
    profiles
}

pub(super) fn clean_inspection() -> CleanupInspection {
    CleanupInspection {
        unreachable_remote: None,
        warning: None,
        base_available: true,
        worktree_exists: true,
        dirty: false,
        dirty_files: Vec::new(),
        checked_out_elsewhere: false,
        branch_merged: true,
        workspace_exists: true,
        target_matches: true,
    }
}

/// Git for Windows' text when another process holds a file it deletes (seen live).
pub(super) const IN_USE: &str =
    "error: failed to delete 'C:/Users/DevBoxWin/.herdr/worktrees/app/tsk-t1-x': \
    Invalid argument";

pub(super) const POWERSHELL: &str = r"C:\WINDOWS\System32\WindowsPowerShell\v1.0\powershell.exe";

/// `git` in `dir`, which must succeed; its trimmed stdout.
#[cfg(unix)]
pub(super) fn git_ok(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.email=t@t", "-c", "user.name=t"])
        .args(args)
        .output()
        .expect("git");
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// `repo`, a repository on `main` with one empty commit, to write into a test's own root.
#[cfg(unix)]
pub(super) fn one_commit_repo() -> &'static Fixture {
    static BUILT: OnceLock<Fixture> = OnceLock::new();
    BUILT.get_or_init(|| {
        Fixture::build(|root, git| {
            let project = root.join("repo");
            fs::create_dir_all(&project).expect("project");
            git.run(&project, &["init", "-q", "-b", "main"]);
            git.run(&project, &["commit", "-q", "--allow-empty", "-m", "init"]);
        })
    })
}

/// A repository with `count` dispatch worktrees made by hand, each on a branch at `main`,
/// and their tasks.
#[cfg(unix)]
pub(super) fn hand_dispatched(
    root: &Path,
    name: &str,
    count: usize,
    state: &mut DomainState,
) -> Vec<Uuid> {
    let project = root.join(name);
    fs::create_dir_all(&project).expect("project");
    git_ok(&project, &["init", "-q", "-b", "main"]);
    git_ok(&project, &["commit", "-q", "--allow-empty", "-m", "init"]);
    (0..count)
        .map(|index| {
            let id = state
                .create_assigned(
                    format!("Batch {index}"),
                    None,
                    TaskScope::Project {
                        path: project.to_string_lossy().into_owned(),
                    },
                    ProvenanceOrigin::Manual,
                    None,
                    Some("implementer".into()),
                )
                .expect("task");
            let branch = format!("tsk/{name}-{index}");
            let worktree = root
                .join("worktrees")
                .join(name)
                .join(herdr_worktree_directory(&branch));
            git_ok(
                &project,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    &branch,
                    &worktree.to_string_lossy(),
                ],
            );
            state
                .record_dispatch(
                    id,
                    Dispatch {
                        argv: vec!["runner".into()],
                        worktree: worktree.to_string_lossy().into_owned(),
                        branch,
                        base: Some("main".into()),
                        base_ref: Some("refs/heads/main".into()),
                        base_commit: None,
                        base_remote: None,
                        host: AgentHost::Herdr,
                        session: format!("w-{name}-{index}"),
                        at: SystemTime::now(),
                        cleaned: false,
                        env: None,
                        operation_id: None,
                    },
                )
                .expect("record");
            id
        })
        .collect()
}
