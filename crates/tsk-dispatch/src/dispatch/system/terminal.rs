//! Real workspace, session, pane, and agent methods on [`SystemDispatchHost`].

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::agents::AgentPlacement;
use crate::domain::{AgentHost, Dispatch, DomainState, HERDR_PENDING_PREFIX};
use crate::store::{StoreError, TaskStore};

use super::super::{
    focus::{FocusError, PaneFocus},
    herdr_pane::{self, Neighbour, Shared, Wanted},
    host::{self, worktree_path},
    naming::task_of_branch,
    review::ReviewPane,
    rex, CreatedWorktree, FoundAgent, HostKind, OpenSessionError, PaneAgent, PaneAnchor,
    PromptError, RenameError, Reuse, RootPaneError, WorkspaceClosed,
};
use super::git::system_remove_git_worktree;
use super::herdr::{
    created_worktree_from_value, herdr_agent_pane, herdr_agent_pane_labelled, herdr_close_pane,
    herdr_focus_agent, herdr_json, herdr_label_pane_with, herdr_missing_builder_pane,
    herdr_only_side_panes, herdr_pane_agent, herdr_pane_anchor, herdr_pane_is_shell,
    herdr_pane_list, herdr_review_pane_entry, herdr_review_pane_state, prompt_outcome,
    rename_outcome, HERDR_CALL_TIMEOUT, HERDR_LABEL_TIMEOUT, HERDR_WORKTREE_TIMEOUT,
};
use super::SystemDispatchHost;

impl SystemDispatchHost {
    pub(super) fn create_worktree_impl(
        &mut self,
        project: &Path,
        branch: &str,
        base: Option<&str>,
        label: &str,
    ) -> Result<CreatedWorktree, String> {
        let root = self.effective_worktree_root(project)?;
        if self.rex() {
            let created = git_checkout(&root, project, branch, base)?;
            self.rex_pending.insert(
                created.workspace_id.clone(),
                (project.to_path_buf(), created.path.clone()),
            );
            return Ok(created);
        }
        let mut command = Command::new(&self.herdr);
        command
            .args(["worktree", "create", "--cwd"])
            .arg(project)
            .args(["--branch", branch]);
        if let Some(path) = worktree_path(&root, project, branch) {
            command.arg("--path").arg(path);
        }
        if let Some(base) = base {
            command.args(["--base", base]);
        }
        let output = crate::process::output(
            command.args(["--label", label]),
            "herdr",
            HERDR_WORKTREE_TIMEOUT,
        )?;
        created_worktree_from_value(herdr_json(output)?)
    }

    pub(super) fn create_checkout_impl(
        &mut self,
        project: &Path,
        branch: &str,
        base: Option<&str>,
    ) -> Result<CreatedWorktree, String> {
        let root = self.effective_worktree_root(project)?;
        let created = git_checkout(&root, project, branch, base)?;
        Ok(CreatedWorktree {
            workspace_id: herdr_pane::pending_id(&created.path),
            ..created
        })
    }

    pub(super) fn open_worktree_impl(
        &mut self,
        project: &Path,
        worktree: &Path,
        label: &str,
    ) -> Result<CreatedWorktree, String> {
        if self.rex() {
            // The kept worktree gets a new tab when the launch runs. It is not this host's
            // to take back: a failed launch only closes the session.
            return Ok(CreatedWorktree {
                path: worktree.to_path_buf(),
                branch: String::new(),
                workspace_id: rex::pending_id(worktree),
                root_pane_id: String::new(),
            });
        }
        let output = crate::process::output(
            Command::new(&self.herdr)
                .args(["worktree", "open", "--cwd"])
                .arg(project)
                .arg("--path")
                .arg(worktree)
                .args(["--label", label, "--no-focus"]),
            "herdr",
            HERDR_WORKTREE_TIMEOUT,
        )?;
        created_worktree_from_value(herdr_json(output)?)
    }

    pub(super) fn effective_worktree_root(&self, project: &Path) -> Result<PathBuf, String> {
        self.effective_worktree_root_with_source(project)
            .map(|(root, _)| root)
    }

    pub(super) fn effective_worktree_root_with_source(
        &self,
        project: &Path,
    ) -> Result<(PathBuf, crate::agents::WorktreeSource), String> {
        match &self.pinned_dispatch {
            Some(Ok(settings)) => {
                host::worktree_root_with_settings(&self.state_dir, project, settings)
            }
            Some(Err(error)) => Err(error.clone()),
            None => host::worktree_root_with_source(&self.state_dir, project),
        }
    }

    pub(super) fn worktree_root_impl(&self, project: &Path) -> Result<Option<PathBuf>, String> {
        self.effective_worktree_root(project).map(Some)
    }

    pub(super) fn worktree_root_with_source_impl(
        &self,
        project: &Path,
    ) -> Result<Option<(PathBuf, crate::agents::WorktreeSource)>, String> {
        self.effective_worktree_root_with_source(project).map(Some)
    }

    pub(super) fn launches_as_command_impl(&self) -> bool {
        self.rex()
    }

    pub(super) fn placement_impl(&self, wanted: AgentPlacement) -> AgentPlacement {
        let beside = match self.kind {
            _ if self.serving => false,
            HostKind::Rex => self.rex_here.pane().is_some(),
            // Herdr has no minimized pane.
            HostKind::Herdr => wanted == AgentPlacement::Split && self.herdr_here.place().is_some(),
            HostKind::Standalone => false,
        };
        match beside {
            true => wanted,
            false => AgentPlacement::Tab,
        }
    }

    pub(super) fn open_agent_split_impl(
        &mut self,
        agent: &str,
        worktree: &Path,
    ) -> Result<(String, String), String> {
        let mut last = self.lock_last_split();
        let beside = last.as_deref().and_then(Option::as_deref);
        let opened = herdr_pane::open(&self.herdr, &self.herdr_here, beside, agent, worktree)?;
        if let Some(last) = last.as_deref_mut() {
            *last = Some(opened.1.clone());
        }
        Ok(opened)
    }

    /// The pane that the last split of the batch opened. Hold it until the next one is open, which goes
    /// beside that.
    fn lock_last_split(&self) -> Option<std::sync::MutexGuard<'_, Option<String>>> {
        let last = self.last_split.as_ref()?;
        Some(last.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))
    }

    pub(super) fn shares_workspace_impl(
        &self,
        record: &Dispatch,
        number: u64,
    ) -> Result<bool, String> {
        if self.rex() {
            return Ok(rex::names_pane(&record.session));
        }
        if herdr_pane::names_pane(&record.session) {
            return Ok(true);
        }
        self.has_other_tasks_impl(record, number)
    }

    pub(super) fn has_other_tasks_impl(
        &self,
        record: &Dispatch,
        number: u64,
    ) -> Result<bool, String> {
        if self.rex() || record.host != AgentHost::Herdr {
            return Ok(false);
        }
        let workspace = herdr_pane::workspace_of(&record.session);
        let shared = self.shared(workspace, number, Path::new(&record.worktree))?;
        herdr_pane::has_neighbours(&self.herdr, workspace, &shared)
    }

    /// Task `number` on `worktree` in `workspace`, and the agents of other tasks that the board has on
    /// record as panes there. Read as the store is now: a cleanup before this one may have ended some.
    fn shared<'a>(
        &self,
        workspace: &str,
        number: u64,
        worktree: &'a Path,
    ) -> Result<Shared<'a>, String> {
        let board = match self.serving {
            true => DomainState::default(),
            false => match TaskStore::new(&self.state_dir).load() {
                Ok(board) => board,
                Err(StoreError::Missing { .. }) => DomainState::default(),
                Err(error) => return Err(error.to_string()),
            },
        };
        let others = board
            .tasks()
            .iter()
            .filter(|task| task.number != Some(number));
        let there = others.filter_map(|task| {
            let record = task.dispatch.as_ref().filter(|record| {
                !record.cleaned && record.env.is_none() && record.host == AgentHost::Herdr
            })?;
            let (space, pane) = herdr_pane::recorded(&record.session)?;
            (space == workspace).then(|| Neighbour {
                task: task
                    .number
                    .map_or("another task".into(), |number| format!("T{number}")),
                pane: pane.to_string(),
                worktree: PathBuf::from(&record.worktree),
            })
        });
        Ok(Shared {
            number,
            worktree,
            neighbours: there.collect(),
        })
    }

    pub(super) fn open_agent_session_impl(
        &mut self,
        placement: AgentPlacement,
        near: Option<&str>,
        label: &str,
        worktree: &Path,
        command: &[String],
    ) -> Result<(String, String, Option<String>), OpenSessionError> {
        if !self.rex() {
            return Err(OpenSessionError::Failed(
                "this host cannot open an agent session".into(),
            ));
        }
        let here = match self.serving {
            true => rex::RexHere {
                block: None,
                session: rex::any_session(&self.rex)?,
            },
            false => self.rex_here.clone(),
        };
        let mut last = match placement {
            AgentPlacement::Split => self.lock_last_split(),
            AgentPlacement::Tab | AgentPlacement::Minimized => None,
        };
        let beside = last.as_deref().cloned().flatten();
        let opened = rex::open_agent(
            &self.rex,
            placement,
            near,
            &here,
            beside.as_deref(),
            label,
            worktree,
            command,
        )?;
        if let Some(last) = last.as_deref_mut() {
            *last = Some(rex::block_id(&opened.1).to_string());
        }
        drop(last);
        // Re-key the worktree to the session: a record save that fails after this undoes the
        // launch by the session id, and must still find the worktree to take back.
        let pending = self
            .rex_pending
            .iter()
            .find(|(_, (_, pending))| pending.as_path() == worktree)
            .map(|(key, _)| key.clone());
        if let Some(entry) = pending.and_then(|key| self.rex_pending.remove(&key)) {
            self.rex_pending.insert(opened.0.clone(), entry);
        }
        Ok(opened)
    }

    /// Only Rex needs to know what to take back ([`Self::remove_host_worktree_impl`]).
    pub(super) fn adopt_launch_impl(
        &mut self,
        workspace_id: &str,
        project: &Path,
        worktree: &Path,
    ) {
        if self.rex() {
            let launched = (project.to_path_buf(), worktree.to_path_buf());
            self.rex_pending.insert(workspace_id.to_string(), launched);
        }
    }

    pub(super) fn launched_session_impl(
        &mut self,
        note: &super::super::LaunchNote,
    ) -> Result<Option<String>, String> {
        if self.rex() {
            return self.launched_in_rex(note);
        }
        // The launch learned its workspace. It may have been closed since, its agent with it.
        let session = &note.record.session;
        if session.is_empty() || session.starts_with(HERDR_PENDING_PREFIX) {
            let worktree = Path::new(&note.record.worktree);
            return herdr_pane::find_unrecorded(
                &self.herdr,
                &self.herdr_here,
                &note.agent,
                worktree,
            );
        }
        if herdr_pane::names_pane(session) {
            let wanted = Wanted {
                agent: Some(&note.agent),
                worktree: Some(Path::new(&note.record.worktree)),
                ..Wanted::default()
            };
            return match herdr_pane::find(&self.herdr, session, wanted) {
                Ok((pane, _)) => Ok(Some(herdr_pane::record_id(session, &pane))),
                Err(RootPaneError::WorkspaceGone(_)) => Ok(None),
                Err(RootPaneError::Failed(reason)) => Err(reason),
            };
        }
        match herdr_pane_list(&self.herdr, session) {
            Ok(_) => Ok(Some(session.clone())),
            Err(RootPaneError::WorkspaceGone(_)) => Ok(None),
            Err(RootPaneError::Failed(reason)) => Err(reason),
        }
    }

    fn launched_in_rex(&self, note: &super::super::LaunchNote) -> Result<Option<String>, String> {
        let session = &note.record.session;
        let worktree = Path::new(&note.record.worktree);
        let before = note.tabs_before.as_deref().unwrap_or_default();
        let opened =
            |one_pane| rex::opened_place(&self.rex, &note.agent, worktree, before, one_pane);
        if session.starts_with(rex::PENDING_PREFIX) {
            return opened(note.shares_tab);
        }
        match rex::agent_block(&self.rex, session, Some(&note.agent), Some(worktree)) {
            Ok(pane) => Ok(Some(rex::record_id(session, &pane))),
            // A relaunch closes the recorded pane once the agent's new one is open.
            Err(RootPaneError::WorkspaceGone(_)) if rex::names_pane(session) => opened(true),
            Err(RootPaneError::WorkspaceGone(_)) => Ok(None),
            Err(RootPaneError::Failed(reason)) => Err(reason),
        }
    }

    pub(super) fn tabs_named_impl(&mut self, agent: &str) -> Result<Vec<String>, String> {
        match self.rex() {
            true => rex::labelled_places(&self.rex, agent),
            false => Ok(Vec::new()),
        }
    }

    pub(super) fn remove_host_worktree_impl(&mut self, workspace_id: &str) -> Result<(), String> {
        if self.rex() {
            // Only a launch this host started and could not record is taken back here; cleanup
            // of a recorded Rex dispatch removes the worktree with git
            // ([`clean_planned_with_host`]). Either has closed the agent's tab or pane by then
            // ([`Self::close_task_workspace_impl`]).
            let (project, worktree) = self
                .rex_pending
                .get(workspace_id)
                .cloned()
                .ok_or_else(|| format!("{workspace_id} is not a launch this host took back"))?;
            system_remove_git_worktree(&project, &worktree, None)?;
            self.rex_pending.remove(workspace_id);
            return Ok(());
        }
        let output = crate::process::output(
            Command::new(&self.herdr).args(["worktree", "remove", "--workspace", workspace_id]),
            "herdr",
            HERDR_WORKTREE_TIMEOUT,
        )?;
        herdr_json(output).map(|_| ())
    }

    pub(super) fn root_pane_impl(&mut self, workspace_id: &str) -> Result<String, RootPaneError> {
        if self.rex() {
            return rex::agent_block(&self.rex, workspace_id, None, None);
        }
        self.herdr_agent(workspace_id, Wanted::default())
    }

    pub(super) fn reusable_pane_impl(
        &mut self,
        workspace_id: &str,
        agent: &str,
        worktree: &Path,
    ) -> Result<Reuse, RootPaneError> {
        if self.rex() {
            return rex::reusable_pane(&self.rex, workspace_id, Some(agent), worktree);
        }
        if herdr_pane::names_pane(workspace_id) {
            let wanted = Wanted {
                agent: Some(agent),
                worktree: Some(worktree),
                ..Wanted::default()
            };
            return self.herdr_agent(workspace_id, wanted).map(Reuse::Type);
        }
        let mut list = herdr_pane_list(&self.herdr, workspace_id)?;
        let number = rex::agent_task(agent).and_then(|number| number.parse().ok());
        let number = number.ok_or("the agent's name has no task number")?;
        let shared = self.shared(workspace_id, number, worktree)?;
        let neighbour = herdr_pane::drop_neighbours(&mut list, &shared);
        match (herdr_agent_pane(&list, Some(agent)), neighbour) {
            (Some(pane), _) => Ok(Reuse::Type(pane)),
            (None, Some(neighbour)) => Ok(Reuse::Add(neighbour)),
            (None, None) => Err(herdr_missing_builder_pane(&list, workspace_id, Some(agent))),
        }
    }

    pub(super) fn replace_agent_pane_impl(
        &mut self,
        pane_id: &str,
        label: &str,
        worktree: &Path,
        command: &[String],
    ) -> Result<(String, Option<String>), String> {
        if !self.rex() {
            return Err("this host cannot replace an agent pane".into());
        }
        rex::replace_block(&self.rex, pane_id, label, worktree, command)
    }

    pub(super) fn add_agent_pane_impl(
        &mut self,
        anchor: &str,
        label: &str,
        worktree: &Path,
        command: &[String],
    ) -> Result<String, String> {
        if !self.rex() {
            return herdr_pane::open_beside(&self.herdr, anchor, label, worktree)
                .map(|(_, pane)| pane);
        }
        rex::add_block(&self.rex, anchor, label, worktree, command)
    }

    pub(super) fn agent_pane_impl(
        &mut self,
        workspace_id: &str,
        agent: &str,
    ) -> Result<String, RootPaneError> {
        if self.rex() {
            return rex::agent_block(&self.rex, workspace_id, Some(agent), None);
        }
        let wanted = Wanted {
            agent: Some(agent),
            ..Wanted::default()
        };
        self.herdr_agent(workspace_id, wanted)
    }

    /// The pane of the agent `wanted` in Herdr: one that shares its workspace, or the one a workspace
    /// of its own is for.
    fn herdr_agent(&self, session: &str, wanted: Wanted<'_>) -> Result<String, RootPaneError> {
        if herdr_pane::names_pane(session) {
            return herdr_pane::find(&self.herdr, session, wanted).map(|(pane, _)| pane);
        }
        let list = herdr_pane_list(&self.herdr, session)?;
        herdr_agent_pane(&list, wanted.agent)
            .ok_or_else(|| herdr_missing_builder_pane(&list, session, wanted.agent))
    }

    pub(super) fn find_agent_impl(
        &mut self,
        record: &Dispatch,
        agent: Option<&str>,
    ) -> Result<FoundAgent, RootPaneError> {
        let workspace_id = &record.session;
        if self.rex() {
            let worktree = Path::new(&record.worktree);
            return rex::find_agent(&self.rex, workspace_id, agent, worktree);
        }
        if herdr_pane::names_pane(workspace_id) {
            let wanted = Wanted {
                agent,
                number: task_of_branch(&record.branch),
                worktree: Some(Path::new(&record.worktree)),
            };
            let (pane, label) = herdr_pane::find(&self.herdr, workspace_id, wanted)?;
            let agent = self.pane_agent_impl(&pane).map_err(RootPaneError::Failed)?;
            return Ok(FoundAgent { pane, label, agent });
        }
        // The pane list that finds the pane carries its label: no `pane get` for it later.
        let mut list = herdr_pane_list(&self.herdr, workspace_id)?;
        let mut found = herdr_agent_pane_labelled(&list, agent);
        let mut neighbour = None;
        // A pane by its place alone may be another task's that lost its name. The store tells.
        let is_named = |label: &Option<String>| label.as_deref().is_some_and(rex::is_agent_label);
        let number = agent
            .and_then(rex::agent_task)
            .and_then(|task| task.parse().ok());
        if let (Some(number), Some(_)) =
            (number, found.as_ref().filter(|(_, label)| !is_named(label)))
        {
            let shared = self.shared(workspace_id, number, Path::new(&record.worktree))?;
            neighbour = herdr_pane::drop_neighbours(&mut list, &shared);
            found = herdr_agent_pane_labelled(&list, agent);
        }
        let Some((pane, label)) = found else {
            if neighbour.is_some() || herdr_only_side_panes(&list, agent) {
                return Ok(FoundAgent {
                    pane: String::new(),
                    label: None,
                    agent: PaneAgent::Absent,
                });
            }
            return Err(herdr_missing_builder_pane(&list, workspace_id, agent));
        };
        let agent = self.pane_agent_impl(&pane).map_err(RootPaneError::Failed)?;
        Ok(FoundAgent { pane, label, agent })
    }

    pub(super) fn agent_to_focus_impl(
        &mut self,
        record: &Dispatch,
        agent: &str,
    ) -> Result<FoundAgent, FocusError> {
        if self.rex() {
            return rex::agent_to_focus(
                &self.rex,
                &record.session,
                agent,
                Path::new(&record.worktree),
            );
        }
        Ok(self.find_agent_impl(record, Some(agent))?)
    }

    pub(super) fn focus_pane_impl(&mut self, pane_id: &str) -> Result<PaneFocus, String> {
        if self.rex() {
            return rex::focus_block(&self.rex, &self.rex_here, pane_id);
        }
        herdr_focus_agent(&self.herdr, pane_id)?;
        Ok(PaneFocus::Shown)
    }

    pub(super) fn label_pane_impl(&mut self, pane_id: &str, label: &str) -> Result<(), String> {
        if self.rex() {
            return rex::label_block(&self.rex, pane_id, label);
        }
        herdr_label_pane_with(&self.herdr, pane_id, label, HERDR_LABEL_TIMEOUT)
    }

    pub(super) fn labelled_review_pane_impl(
        &mut self,
        record: &Dispatch,
        label: &str,
    ) -> Result<Option<ReviewPane>, RootPaneError> {
        let workspace_id = &record.session;
        if self.rex() {
            let worktree = Path::new(&record.worktree);
            return rex::review_block(&self.rex, workspace_id, label, worktree);
        }
        let mut list = herdr_pane_list(&self.herdr, herdr_pane::workspace_of(workspace_id))?;
        if herdr_pane::names_pane(workspace_id) {
            herdr_pane::keep_panes_in(&mut list, Path::new(&record.worktree));
        }
        let Some((pane_id, has_agent, cwd)) = herdr_review_pane_entry(&list, label) else {
            return Ok(None);
        };
        let shell_confirmed =
            !has_agent && !cfg!(windows) && herdr_pane_is_shell(&self.herdr, &pane_id);
        let state = herdr_review_pane_state(has_agent, shell_confirmed, cwd, cfg!(windows));
        Ok(Some(ReviewPane { pane_id, state }))
    }

    pub(super) fn open_review_pane_beside_impl(
        &mut self,
        workspace_id: &str,
        builder_agent: Option<&str>,
        label: &str,
        cwd: &Path,
        command: Option<&[String]>,
    ) -> Result<String, RootPaneError> {
        if self.rex() {
            let command = command.ok_or_else(|| {
                RootPaneError::Failed("rex reviewer launch requires a command".into())
            })?;
            return rex::open_review_block(
                &self.rex,
                workspace_id,
                builder_agent,
                label,
                cwd,
                command,
            );
        }
        let anchor = if herdr_pane::names_pane(workspace_id) {
            let wanted = Wanted {
                agent: builder_agent,
                worktree: Some(cwd),
                ..Wanted::default()
            };
            herdr_pane::find(&self.herdr, workspace_id, wanted)?.0
        } else {
            let list = herdr_pane_list(&self.herdr, workspace_id)?;
            herdr_agent_pane(&list, builder_agent).ok_or_else(|| {
                RootPaneError::WorkspaceGone(format!(
                    "herdr workspace {workspace_id} has no builder pane"
                ))
            })?
        };
        Ok(herdr_pane::open_beside(&self.herdr, &anchor, label, cwd)?.1)
    }

    pub(super) fn close_review_pane_impl(&mut self, pane_id: &str) -> Result<(), String> {
        if self.rex() {
            return rex::close_block(&self.rex, pane_id);
        }
        herdr_close_pane(&self.herdr, pane_id)
    }

    pub(super) fn pane_anchor_impl(&mut self, pane_id: &str) -> Result<PaneAnchor, String> {
        if self.rex() {
            return Ok(PaneAnchor::default());
        }
        herdr_pane_anchor(&self.herdr, pane_id)
    }

    pub(super) fn rename_agent_impl(
        &mut self,
        pane_id: &str,
        name: &str,
    ) -> Result<(), RenameError> {
        if self.rex() {
            return Err(RenameError::Refused(
                "a Rex agent is named by its block label".into(),
            ));
        }
        let output = crate::process::output(
            Command::new(&self.herdr).args(["agent", "rename", pane_id, name]),
            "herdr",
            HERDR_CALL_TIMEOUT,
        )
        .map_err(RenameError::Failed)?;
        rename_outcome(output.status.success(), &output.stderr)
    }

    pub(super) fn run_in_pane_impl(&mut self, pane_id: &str, command: &str) -> Result<(), String> {
        if self.rex() {
            // Only a relaunch types here, into the bare shell a Rex server restart left.
            return rex::type_line(&self.rex, pane_id, command);
        }
        let output = crate::process::output(
            Command::new(&self.herdr)
                .args(["pane", "run", pane_id])
                .arg(command),
            "herdr",
            HERDR_CALL_TIMEOUT,
        )?;
        herdr_json(output).map(|_| ())
    }

    pub(super) fn pane_has_agent_impl(&mut self, pane_id: &str) -> Result<bool, String> {
        self.pane_agent_impl(pane_id)
            .map(|agent| matches!(agent, PaneAgent::Present { .. }))
    }

    pub(super) fn pane_agent_impl(&mut self, pane_id: &str) -> Result<PaneAgent, String> {
        if self.rex() {
            return rex::pane_agent(&self.rex, pane_id);
        }
        herdr_pane_agent(&self.herdr, pane_id)
    }

    pub(super) fn prompt_named_impl(
        &mut self,
        pane_id: &str,
        name: &str,
        text: &str,
    ) -> Result<(), PromptError> {
        if self.rex() {
            return rex::prompt(&self.rex, pane_id, name, text);
        }
        self.prompt_agent_impl(pane_id, text)
    }

    pub(super) fn prompt_if_named_impl(
        &mut self,
        pane: &str,
        name: &str,
        text: &str,
    ) -> Option<Result<(), PromptError>> {
        // Rex reads the block's label with its status right before the send anyway: that one
        // read is the check. Herdr's prompt does not check the name, so it keeps two steps.
        self.rex()
            .then(|| rex::prompt_if_named(&self.rex, pane, name, text))
    }

    pub(super) fn prompt_agent_impl(
        &mut self,
        pane_id: &str,
        text: &str,
    ) -> Result<(), PromptError> {
        if self.rex() {
            return Err(PromptError::Failed(
                "a Rex agent is prompted by name only".into(),
            ));
        }
        let output = crate::process::output(
            Command::new(&self.herdr)
                .args(["agent", "prompt", pane_id])
                .arg(text),
            "herdr",
            HERDR_CALL_TIMEOUT,
        )
        .map_err(PromptError::Failed)?;
        prompt_outcome(output.status.success(), &output.stderr)
    }

    pub(super) fn close_task_workspace_impl(
        &mut self,
        record: &Dispatch,
        number: u64,
        closing: rex::Closing,
    ) -> Result<WorkspaceClosed, String> {
        let task = (number, Path::new(&record.worktree));
        if self.rex() {
            return rex::close_workspace(&self.rex, &self.rex_here, &record.session, task, closing);
        }
        if herdr_pane::names_pane(&record.session) {
            return herdr_pane::close(&self.herdr, &record.session, task, closing);
        }
        let shared = match closing {
            rex::Closing::Dispatch => self.shared(&record.session, number, task.1)?,
            // Nobody is on record in a workspace that was just made, and taking the launch back has to
            // work while the store cannot be read.
            rex::Closing::Launch => Shared {
                number,
                worktree: task.1,
                neighbours: Vec::new(),
            },
        };
        match herdr_pane::close_beside(
            &self.herdr,
            &self.herdr_here,
            &record.session,
            &shared,
            closing,
        )? {
            Some(closed) => Ok(closed),
            None => self.close_workspace_impl(&record.session),
        }
    }

    pub(super) fn close_left_reviewers_impl(
        &mut self,
        record: &Dispatch,
        number: u64,
    ) -> Result<Option<String>, String> {
        if !self.rex() {
            let task = (number, Path::new(&record.worktree));
            return herdr_pane::close_reviewers(&self.herdr, &record.session, task).map(|()| None);
        }
        match rex::names_pane(&record.session) {
            true => rex::close_reviewers(&self.rex, number, Path::new(&record.worktree))
                .map(|closed| closed.left),
            false => Ok(None),
        }
    }

    pub(super) fn close_workspace_impl(
        &mut self,
        workspace_id: &str,
    ) -> Result<WorkspaceClosed, String> {
        let output = crate::process::output(
            Command::new(&self.herdr).args(["workspace", "close", workspace_id]),
            "herdr",
            HERDR_CALL_TIMEOUT,
        )?;
        herdr_json(output).map(|_| WorkspaceClosed::whole())
    }
}

/// Make the worktree for `branch` with git, where dispatch puts one.
fn git_checkout(
    root: &Path,
    project: &Path,
    branch: &str,
    base: Option<&str>,
) -> Result<CreatedWorktree, String> {
    let path = worktree_path(root, project, branch)
        .ok_or_else(|| format!("{} has no repository name", project.display()))?;
    rex::create_worktree(project, &path, branch, base)
}
