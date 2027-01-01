//! Real workspace, session, pane, and agent methods on [`SystemDispatchHost`].

use std::path::{Path, PathBuf};
use std::process::Command;

use super::super::{
    host::{self, worktree_path},
    review::ReviewPane,
    rex, CreatedWorktree, FoundAgent, OpenSessionError, PaneAgent, PaneAnchor, PromptError,
    RenameError, Reuse, RootPaneError,
};
use super::git::system_remove_git_worktree;
use super::herdr::{
    created_worktree_from_value, herdr_agent_pane, herdr_agent_pane_labelled, herdr_close_pane,
    herdr_json, herdr_label_pane_with, herdr_missing_builder_pane, herdr_only_review_panes,
    herdr_pane_is_shell, herdr_pane_list, herdr_review_pane_entry, herdr_review_pane_state,
    herdr_split_pane_id, herdr_string, pane_agent_outcome, pane_anchor_of, prompt_outcome,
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
            let path = worktree_path(&root, project, branch)
                .ok_or_else(|| format!("{} has no repository name", project.display()))?;
            let created = rex::create_worktree(project, &path, branch, base)?;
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
        if super::in_place::is_project_folder(project, worktree) {
            let output = crate::process::output(
                Command::new(&self.herdr)
                    .args(["workspace", "create", "--cwd"])
                    .arg(worktree)
                    .args(["--label", label, "--no-focus"]),
                "herdr",
                HERDR_CALL_TIMEOUT,
            )?;
            let created = herdr_json(output)?;
            return Ok(CreatedWorktree {
                path: worktree.to_path_buf(),
                branch: String::new(),
                workspace_id: herdr_string(&created, "/result/workspace/workspace_id")?,
                root_pane_id: herdr_string(&created, "/result/root_pane/pane_id")?,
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

    pub(super) fn open_agent_session_impl(
        &mut self,
        near: Option<&str>,
        label: &str,
        worktree: &Path,
        command: &[String],
    ) -> Result<(String, String), OpenSessionError> {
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
        let session = rex::tab_session(&self.rex, near, &here)?;
        let opened = rex::open_tab(&self.rex, &session, label, worktree, command)?;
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
        if self.rex() && note.record.session.starts_with(rex::PENDING_PREFIX) {
            return rex::opened_tab(
                &self.rex,
                &note.agent,
                Path::new(&note.record.worktree),
                note.tabs_before.as_deref().unwrap_or_default(),
            );
        }
        // The launch learned its workspace. It may have been closed since, its agent with it.
        let session = &note.record.session;
        let open = match self.rex() {
            true => rex::agent_block(&self.rex, session, Some(&note.agent)).map(drop),
            false => herdr_pane_list(&self.herdr, session).map(drop),
        };
        match open {
            Ok(()) => Ok(Some(session.clone())),
            Err(RootPaneError::WorkspaceGone(_)) => Ok(None),
            Err(RootPaneError::Failed(reason)) => Err(reason),
        }
    }

    pub(super) fn tabs_named_impl(&mut self, agent: &str) -> Result<Vec<String>, String> {
        match self.rex() {
            true => rex::labelled_tabs(&self.rex, agent),
            false => Ok(Vec::new()),
        }
    }

    pub(super) fn remove_host_worktree_impl(&mut self, workspace_id: &str) -> Result<(), String> {
        if self.rex() {
            // Only a launch this host started and could not record is taken back here; cleanup
            // of a recorded Rex dispatch closes its tab and removes the worktree with git
            // ([`clean_planned_with_host`]). The session closes first, so no agent is left
            // running in the removed checkout.
            let (project, worktree) = self
                .rex_pending
                .get(workspace_id)
                .cloned()
                .ok_or_else(|| format!("{workspace_id} is not a launch this host took back"))?;
            rex::close_workspace(&self.rex, workspace_id)?;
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
            return rex::agent_block(&self.rex, workspace_id, None);
        }
        let list = herdr_pane_list(&self.herdr, workspace_id)?;
        herdr_agent_pane(&list, None).ok_or_else(|| herdr_missing_builder_pane(&list, workspace_id))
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
        self.agent_pane_impl(workspace_id, agent).map(Reuse::Type)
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
            return Err("this host cannot add an agent pane".into());
        }
        rex::add_block(&self.rex, anchor, label, worktree, command)
    }

    pub(super) fn agent_pane_impl(
        &mut self,
        workspace_id: &str,
        agent: &str,
    ) -> Result<String, RootPaneError> {
        if self.rex() {
            return rex::agent_block(&self.rex, workspace_id, Some(agent));
        }
        let list = herdr_pane_list(&self.herdr, workspace_id)?;
        herdr_agent_pane(&list, Some(agent))
            .ok_or_else(|| herdr_missing_builder_pane(&list, workspace_id))
    }

    pub(super) fn find_agent_impl(
        &mut self,
        workspace_id: &str,
        agent: Option<&str>,
    ) -> Result<FoundAgent, RootPaneError> {
        if self.rex() {
            return rex::find_agent(&self.rex, workspace_id, agent);
        }
        // The pane list that finds the pane carries its label: no `pane get` for it later.
        let list = herdr_pane_list(&self.herdr, workspace_id)?;
        let Some((pane, label)) = herdr_agent_pane_labelled(&list, agent) else {
            if herdr_only_review_panes(&list) {
                return Ok(FoundAgent {
                    pane: String::new(),
                    label: None,
                    agent: PaneAgent::Absent,
                });
            }
            return Err(herdr_missing_builder_pane(&list, workspace_id));
        };
        let agent = self.pane_agent_impl(&pane).map_err(RootPaneError::Failed)?;
        Ok(FoundAgent { pane, label, agent })
    }

    pub(super) fn label_pane_impl(&mut self, pane_id: &str, label: &str) -> Result<(), String> {
        if self.rex() {
            return rex::label_block(&self.rex, pane_id, label);
        }
        herdr_label_pane_with(&self.herdr, pane_id, label, HERDR_LABEL_TIMEOUT)
    }

    pub(super) fn labelled_review_pane_impl(
        &mut self,
        workspace_id: &str,
        label: &str,
    ) -> Result<Option<ReviewPane>, RootPaneError> {
        if self.rex() {
            return rex::review_block(&self.rex, workspace_id, label);
        }
        let list = herdr_pane_list(&self.herdr, workspace_id)?;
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
        let list = herdr_pane_list(&self.herdr, workspace_id)?;
        let (anchor, _) = herdr_agent_pane_labelled(&list, builder_agent).ok_or_else(|| {
            RootPaneError::WorkspaceGone(format!(
                "herdr workspace {workspace_id} has no builder pane"
            ))
        })?;
        let output = crate::process::output(
            Command::new(&self.herdr)
                .args(["pane", "split", &anchor, "--direction", "right", "--cwd"])
                .arg(cwd)
                .arg("--no-focus"),
            "herdr",
            HERDR_CALL_TIMEOUT,
        )
        .map_err(RootPaneError::Failed)?;
        let value = herdr_json(output).map_err(RootPaneError::Failed)?;
        let pane_id = herdr_split_pane_id(&value).ok_or_else(|| {
            RootPaneError::Failed("herdr pane split response is missing pane_id".into())
        })?;
        if let Err(error) = herdr_label_pane_with(&self.herdr, &pane_id, label, HERDR_LABEL_TIMEOUT)
        {
            let _ = herdr_close_pane(&self.herdr, &pane_id);
            return Err(RootPaneError::Failed(error));
        }
        Ok(pane_id)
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
        let output = crate::process::output(
            Command::new(&self.herdr).args(["pane", "get", pane_id]),
            "herdr",
            HERDR_CALL_TIMEOUT,
        )?;
        herdr_json(output).map(|value| pane_anchor_of(&value))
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
        let output = crate::process::output(
            Command::new(&self.herdr).args(["agent", "get", pane_id]),
            "herdr",
            HERDR_CALL_TIMEOUT,
        )?;
        pane_agent_outcome(output.status.success(), &output.stdout, &output.stderr)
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
        workspace_id: &str,
        number: u64,
    ) -> Result<(), String> {
        if self.rex() {
            return rex::close_task_workspace(&self.rex, workspace_id, number);
        }
        self.close_workspace_impl(workspace_id)
    }

    pub(super) fn close_workspace_impl(&mut self, workspace_id: &str) -> Result<(), String> {
        if self.rex() {
            return rex::close_workspace(&self.rex, workspace_id);
        }
        let output = crate::process::output(
            Command::new(&self.herdr).args(["workspace", "close", workspace_id]),
            "herdr",
            HERDR_CALL_TIMEOUT,
        )?;
        herdr_json(output).map(|_| ())
    }
}
