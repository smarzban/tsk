mod after_picker;
mod assign_picker;
mod bulk_dispatch;
mod environments;
mod focus;
mod launch_cursor;
mod replies;
mod review;
mod start_reply;

use crate::dispatch::HostKind;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui_core::layout::Rect;

use crate::agents::AgentProfiles;
use crate::app::dispatch_flow::bulk::{check_marked_dispatches, land_bulk_dispatch_with_host};
use crate::app::dispatch_flow::start::START_TARGET_CHANGED;
use crate::app::orchestrator::{board_dispatch_host, handle_board_intent_with_host};
use crate::app::persistence::{apply_board_intent_with_save_recovery, BoardSaveContext};
use crate::app::routing::board_keyboard_intent;
use crate::app::runtime::{board_background_step, board_frame};
use crate::dispatch::{self, CreatedWorktree, DispatchHost};
use crate::domain::DomainState;
use crate::domain::{HumanStatus, ProvenanceOrigin, TaskScope, UndoEntry};
use crate::save_recovery::SaveRecovery;
use crate::store::TaskStore;
use crate::ui::board::IntentOutcome;
use crate::ui::board::{apply_intent, board_intent_may_persist};
use crate::ui::board::{board_hit_map, BoardInputMode, BoardModel, ListPickerKind};
use crate::ui::input::map_key;
use crate::ui::input::BoardIntent;
use crate::ui::mouse::{left_click, map_board_mouse};
use crate::ui::render::QueueHitTarget;

pub(super) static SEQ: AtomicUsize = AtomicUsize::new(0);

pub(super) const PROJECT: &str = "/repos/app";

pub(super) struct Temp {
    pub(super) dir: PathBuf,
    pub(super) store: TaskStore,
}

impl Temp {
    pub(super) fn new(label: &str, profiles: &[&str]) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tsk-quick-assign-{label}-{nanos}-{seq}"));
        std::fs::create_dir_all(&dir).expect("state dir");
        let content = profiles
            .iter()
            .map(|name| format!("[agent.{name}]\ncommand = [\"true\"]\n"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(dir.join("config.toml"), content).expect("write profiles");
        let store = TaskStore::new(&dir);
        Temp { dir, store }
    }

    pub(super) fn profiles(&self) -> AgentProfiles {
        AgentProfiles::load(&self.dir).expect("load profiles")
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Saved project tasks (so each carries a number), and a board with the profiles loaded.
pub(super) fn board(temp: &Temp, titles: &[&str]) -> (DomainState, BoardModel, Vec<uuid::Uuid>) {
    let mut domain = DomainState::new();
    let ids = titles
        .iter()
        .map(|title| {
            domain
                .create(
                    title,
                    None,
                    TaskScope::Project {
                        path: PROJECT.into(),
                    },
                    ProvenanceOrigin::Manual,
                    None,
                )
                .expect("create task")
        })
        .collect();
    temp.store
        .reload_merge_save(&mut domain)
        .expect("save tasks");
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(PROJECT)));
    model.set_selected_project(Some(PathBuf::from(PROJECT)));
    model.set_agent_profiles(&temp.profiles());
    (domain, model, ids)
}

pub(super) fn select(domain: &mut DomainState, model: &mut BoardModel, id: uuid::Uuid) {
    let index = model
        .visible_ids()
        .iter()
        .position(|visible| *visible == id)
        .expect("task visible");
    apply_intent(domain, model, BoardIntent::SelectIndex(index), None).expect("select");
}

pub(super) fn key(model: &BoardModel, code: KeyCode, modifiers: KeyModifiers) -> BoardIntent {
    map_key(model.input_mode(), KeyEvent::new(code, modifiers)).expect("mapped key")
}

/// Records what the store held when the launch began, proving the assignment was durable
/// before any host work.
pub(super) struct FakeHost {
    /// Every pane that got the focus.
    pub(super) focused: Vec<String>,
    /// Hold every focus back for the test to finish.
    pub(super) held_focus: Option<Vec<(dispatch::FocusJob, dispatch::FocusRequest)>>,
    pub(super) store: TaskStore,
    pub(super) assignee_on_disk_at_launch: Rc<RefCell<Vec<Option<String>>>>,
    pub(super) launched: usize,
    pub(super) fail_launch: Option<String>,
    /// Fail only the launch whose branch contains this text.
    pub(super) fail_branch: Option<String>,
    /// Every command typed into a pane: one per launch, a relaunch included.
    pub(super) ran: usize,
    /// Herdr's answer to "is an agent in this pane": `None` cannot say.
    pub(super) agent: Option<bool>,
    /// Herdr no longer has the recorded workspace.
    pub(super) workspace_gone: bool,
    /// Herdr cannot answer the root-pane query at all.
    pub(super) root_failed: bool,
    /// The last reply of each task as saved when a launch began.
    pub(super) replies_on_disk_at_launch: Vec<String>,
    /// Workspaces opened on a kept worktree (a relaunch after the workspace closed).
    pub(super) reopened: usize,
    /// Every prompt submitted to an agent: (pane, text).
    pub(super) prompts: Vec<(String, String)>,
    /// How Herdr answers a prompt: `None` accepts it.
    pub(super) prompt_error: Option<crate::dispatch::PromptError>,
    /// Live agent names by pane; a pane missing here holds an unnamed agent.
    pub(super) names: std::collections::HashMap<String, String>,
    /// Names the next agent lookups report, ahead of `names` (a pane changing hands).
    pub(super) next_names: std::collections::VecDeque<Option<String>>,
    /// Tear the store file when a root pane is next asked for.
    pub(super) tear_store_at_query: bool,
    /// Every workspace whose root pane was asked for, and every pane asked about.
    pub(super) root_queries: Vec<String>,
    pub(super) agent_queries: Vec<String>,
    /// Answer cleanup inspections with a clean, merged worktree.
    pub(super) cleanup: bool,
    /// The task's durable status and last reply on disk when each prompt was submitted.
    pub(super) disk_at_prompt: Vec<(HumanStatus, Option<String>)>,
    /// The store as saved when each worktree was created.
    pub(super) disk_at_launch: Vec<DomainState>,
    /// Fail the next save of this store handle once a launch begins.
    pub(super) fail_save_at_launch: Option<TaskStore>,
    /// Pane labels and cwds by pane, as Herdr keeps them across a server restart.
    pub(super) anchors: std::collections::HashMap<String, crate::dispatch::PaneAnchor>,
    /// Every rename: (pane, name).
    pub(super) renames: Vec<(String, String)>,
    /// A slow host: card inspections wait until the test lands them.
    pub(super) held_inspections: Option<
        Vec<(
            Vec<dispatch::CleanupPlanRow>,
            crate::dispatch::InspectionBatch,
        )>,
    >,
    /// When set, only the first of several replies is sent at once. The others wait here.
    pub(super) held_replies: Option<Vec<(dispatch::ReplyBatch, dispatch::ReplyJob)>>,
}

impl FakeHost {
    /// Every held card inspection lands.
    pub(super) fn land_inspections(&mut self) {
        let held = self
            .held_inspections
            .replace(Vec::new())
            .unwrap_or_default();
        for (plans, batch) in held {
            for (index, plan) in plans.iter().enumerate() {
                let result = crate::dispatch::inspect_planned(plan, HostKind::Herdr, self);
                batch.land(index, result);
            }
        }
    }
}

impl DispatchHost for FakeHost {
    fn focus_pane(&mut self, pane: &str) -> Result<dispatch::PaneFocus, String> {
        self.focused.push(pane.into());
        Ok(dispatch::PaneFocus::Shown)
    }

    fn begin_focus(&mut self, request: dispatch::FocusRequest) -> dispatch::FocusJob {
        let job = dispatch::FocusJob::default();
        match &mut self.held_focus {
            Some(held) => held.push((job.clone(), request)),
            None => job.finish(dispatch::focus_agent_with_host(&request, self)),
        }
        job
    }

    fn begin_replies(&mut self, jobs: Vec<dispatch::ReplyJob>) -> dispatch::ReplyBatch {
        let batch = dispatch::ReplyBatch::new(jobs.len());
        for (index, job) in jobs.into_iter().enumerate() {
            match &mut self.held_replies {
                Some(held) if index > 0 => held.push((batch.clone(), job)),
                _ => batch.land(dispatch::run_reply_job(&job, self)),
            }
        }
        batch
    }

    fn claim_launch(
        &mut self,
        task: uuid::Uuid,
    ) -> Result<(dispatch::LaunchClaim, Option<dispatch::LaunchNote>), dispatch::ClaimError> {
        dispatch::LaunchClaim::take(self.store.path(), task)
    }
    fn stored_task(&mut self, task: uuid::Uuid) -> Result<dispatch::StoredTask, String> {
        board_dispatch_host(&self.store).stored_task(task)
    }
    /// An interrupted launch's worktree is still there.
    fn find_worktree(
        &mut self,
        _: &Path,
        by: dispatch::WorktreeBy<'_>,
    ) -> Result<Option<dispatch::ListedWorktree>, String> {
        Ok((self.ran > 0).then(|| dispatch::ListedWorktree {
            path: by.path.to_path_buf(),
            locked: false,
            head: None,
        }))
    }
    fn begin_cleanup_inspections(
        &mut self,
        plans: Vec<dispatch::CleanupPlanRow>,
        host_kind: HostKind,
    ) -> crate::dispatch::InspectionBatch {
        let batch = crate::dispatch::InspectionBatch::new(plans.len());
        match self.held_inspections.as_mut() {
            Some(held) => held.push((plans, batch.clone())),
            None => {
                for (index, plan) in plans.iter().enumerate() {
                    batch.land(
                        index,
                        crate::dispatch::inspect_planned(plan, host_kind, self),
                    );
                }
            }
        }
        batch
    }
    fn inspect_cleanup_cached(
        &mut self,
        _: &Path,
        _: &crate::domain::Dispatch,
        _: HostKind,
    ) -> Result<crate::dispatch::CleanupInspection, String> {
        if !self.cleanup {
            return Err("cleanup inspection is not supported".into());
        }
        Ok(crate::dispatch::CleanupInspection {
            unreachable_remote: None,
            worktree_exists: true,
            dirty: false,
            dirty_files: Vec::new(),
            checked_out_elsewhere: false,
            branch_merged: true,
            workspace_exists: true,
            target_matches: true,
            warning: None,
            base_available: true,
        })
    }
    fn is_git_repo(&mut self, _: &Path) -> Result<bool, String> {
        Ok(true)
    }

    fn dispatch_settings(&self) -> Result<crate::agents::DispatchSettings, String> {
        crate::agents::DispatchSettings::load(self.store.path()).map_err(|error| error.to_string())
    }

    fn resolve_base(&mut self, _: &Path) -> Result<String, String> {
        Ok("main".into())
    }

    fn create_worktree(
        &mut self,
        _: &Path,
        branch: &str,
        _: Option<&str>,
        _: &str,
    ) -> Result<CreatedWorktree, String> {
        let disk = self.store.load().expect("load during launch");
        self.disk_at_launch.push(disk.clone());
        if let Some(store) = self.fail_save_at_launch.take() {
            store.fail_next_save();
        }
        self.replies_on_disk_at_launch
            .extend(disk.tasks().iter().filter_map(|task| {
                let block = task.block.as_ref().or(task.past_blocks.last())?;
                block.replies.last().map(|reply| reply.text.clone())
            }));
        self.assignee_on_disk_at_launch.borrow_mut().extend(
            disk.tasks()
                .iter()
                .filter(|task| !task.is_notice())
                .map(|task| task.assignee.clone()),
        );
        self.launched += 1;
        if let Some(error) = self.fail_launch.clone() {
            return Err(error);
        }
        if self
            .fail_branch
            .as_deref()
            .is_some_and(|text| branch.contains(text))
        {
            return Err(format!("herdr refused {branch}"));
        }
        Ok(CreatedWorktree {
            path: "/tmp/tsk-quick-assign-worktree".into(),
            branch: branch.into(),
            workspace_id: "w1".into(),
            root_pane_id: "w1:p1".into(),
        })
    }

    fn root_pane(&mut self, workspace: &str) -> Result<String, crate::dispatch::RootPaneError> {
        self.root_queries.push(workspace.into());
        if std::mem::take(&mut self.tear_store_at_query) {
            std::fs::write(self.store.path().join("tsk.json"), "{").expect("tear the store");
        }
        if self.workspace_gone {
            return Err(crate::dispatch::RootPaneError::WorkspaceGone(
                "workspace not found".into(),
            ));
        }
        if self.root_failed {
            return Err("could not run herdr".into());
        }
        Ok(format!("{workspace}:p1"))
    }

    fn run_in_pane(&mut self, _: &str, _: &str) -> Result<(), String> {
        self.ran += 1;
        Ok(())
    }

    fn pane_has_agent(&mut self, _: &str) -> Result<bool, String> {
        self.agent.ok_or_else(|| "herdr did not answer".to_string())
    }

    fn pane_agent(&mut self, pane: &str) -> Result<crate::dispatch::PaneAgent, String> {
        self.agent_queries.push(pane.into());
        match self.agent {
            None => Err("herdr did not answer".into()),
            Some(false) => Ok(crate::dispatch::PaneAgent::Absent),
            Some(true) => Ok(crate::dispatch::PaneAgent::Present {
                name: self
                    .next_names
                    .pop_front()
                    .unwrap_or_else(|| self.names.get(pane).cloned()),
            }),
        }
    }

    fn pane_anchor(&mut self, pane: &str) -> Result<crate::dispatch::PaneAnchor, String> {
        Ok(self.anchors.get(pane).cloned().unwrap_or_default())
    }

    fn rename_agent(&mut self, pane: &str, name: &str) -> Result<(), crate::dispatch::RenameError> {
        self.renames.push((pane.into(), name.into()));
        self.names.insert(pane.into(), name.into());
        Ok(())
    }

    fn prompt_agent(&mut self, pane: &str, text: &str) -> Result<(), crate::dispatch::PromptError> {
        // What an agent acting on this prompt would read from the board right now.
        let number: Option<u64> = text
            .strip_prefix("[tsk T")
            .and_then(|rest| rest.split(' ').next())
            .and_then(|digits| digits.trim_end_matches(']').parse().ok());
        let disk = self.store.load().expect("load at prompt");
        if let Some(task) = disk.tasks().iter().find(|task| task.number == number) {
            let block = task.block.as_ref().or(task.past_blocks.last());
            self.disk_at_prompt.push((
                task.status,
                block.and_then(|block| block.replies.last().map(|reply| reply.text.clone())),
            ));
        }
        self.prompts.push((pane.into(), text.into()));
        self.prompt_error.clone().map_or(Ok(()), Err)
    }

    fn open_worktree(
        &mut self,
        _: &Path,
        worktree: &Path,
        _: &str,
    ) -> Result<CreatedWorktree, String> {
        self.reopened += 1;
        Ok(CreatedWorktree {
            path: worktree.to_path_buf(),
            branch: "ignored".into(),
            workspace_id: "w2".into(),
            root_pane_id: "w2:p1".into(),
        })
    }
    fn launcher_path(&self, workspace_id: &str) -> Result<PathBuf, String> {
        crate::dispatch::test_launcher_path(workspace_id)
    }
    fn write_launcher(&mut self, workspace_id: &str, _: &str) -> Result<PathBuf, String> {
        self.launcher_path(workspace_id)
    }
}

pub(super) fn fake_host(temp: &Temp) -> FakeHost {
    FakeHost {
        focused: Vec::new(),
        held_focus: None,
        store: TaskStore::new(&temp.dir),
        assignee_on_disk_at_launch: Rc::default(),
        launched: 0,
        fail_launch: None,
        fail_branch: None,
        ran: 0,
        agent: None,
        workspace_gone: false,
        root_failed: false,
        replies_on_disk_at_launch: Vec::new(),
        reopened: 0,
        prompts: Vec::new(),
        prompt_error: None,
        names: Default::default(),
        next_names: Default::default(),
        tear_store_at_query: false,
        root_queries: Vec::new(),
        agent_queries: Vec::new(),
        disk_at_prompt: Vec::new(),
        disk_at_launch: Vec::new(),
        fail_save_at_launch: None,
        cleanup: false,
        anchors: Default::default(),
        renames: Vec::new(),
        held_inspections: None,
        held_replies: None,
    }
}

/// The dispatched agent of task `id` runs, under its dispatch name, in workspace `w0`'s
/// root pane (the one `dispatched_before` records).
pub(super) fn agent_running(domain: &DomainState, host: &mut FakeHost, id: uuid::Uuid) -> String {
    let number = domain.get(id).and_then(|task| task.number).expect("number");
    host.agent = Some(true);
    host.names.insert(
        "w0:p1".into(),
        crate::dispatch::agent_name(number, "builder"),
    );
    format!("[tsk T{number} unblocked]")
}

pub(super) fn handle(
    temp: &Temp,
    domain: &mut DomainState,
    model: &mut BoardModel,
    intent: BoardIntent,
    host: &mut FakeHost,
) {
    handle_on(HostKind::Herdr, temp, domain, model, intent, host);
}

pub(super) fn handle_on(
    host_kind: HostKind,
    temp: &Temp,
    domain: &mut DomainState,
    model: &mut BoardModel,
    intent: BoardIntent,
    host: &mut FakeHost,
) {
    let mut recovery = SaveRecovery::new();
    handle_board_intent_with_host(
        &temp.store,
        domain,
        model,
        intent,
        &mut recovery,
        false,
        host_kind,
        host,
        &mut |_| {},
    )
    .expect("board intent");
    assert!(
        !recovery.is_pending(),
        "no save failure expected: {:?}",
        model.message()
    );
}

/// A saved earlier launch on `id`, with the task left at `status`.
/// Nothing of a recorded or undone launch is left for the next one to pick up.
pub(super) fn assert_no_launch_noted(temp: &Temp) {
    let notes: Vec<_> = std::fs::read_dir(temp.store.path().join("launching"))
        .expect("launches were claimed")
        .map(|entry| entry.expect("entry").file_name())
        .filter(|name| name != "gate.lock")
        .collect();
    assert!(notes.is_empty(), "{notes:?}");
}

pub(super) fn dispatched_before(
    temp: &Temp,
    domain: &mut DomainState,
    model: &mut BoardModel,
    id: uuid::Uuid,
    status: HumanStatus,
) {
    dispatched_in(temp, domain, model, id, status, "w0");
}

/// [`dispatched_before`] into Herdr workspace `workspace`, so several dispatched tasks
/// each have their own root pane (`<workspace>:p1`).
pub(super) fn dispatched_in(
    temp: &Temp,
    domain: &mut DomainState,
    model: &mut BoardModel,
    id: uuid::Uuid,
    status: HumanStatus,
    workspace: &str,
) {
    domain
        .assign(id, Some("builder".into()))
        .expect("assign builder");
    temp.store.reload_merge_save(domain).expect("save");
    domain
        .record_dispatch(
            id,
            crate::domain::Dispatch {
                argv: vec!["true".into()],
                worktree: "/tmp/tsk-start-earlier".into(),
                branch: "tsk/earlier".into(),
                base: Some("main".into()),
                base_ref: None,
                base_commit: None,
                base_remote: None,
                host: crate::domain::AgentHost::Herdr,
                session: workspace.into(),
                at: std::time::SystemTime::now(),
                cleaned: false,
                env: None,
                operation_id: None,
            },
        )
        .expect("record earlier launch");
    temp.store.reload_merge_save(domain).expect("save");
    domain.set_status(id, status).expect("status");
    temp.store.reload_merge_save(domain).expect("save");
    model.sync_from_domain(domain);
}

/// Your `entries` on `id`'s open record, one save each, then one more you deleted.
pub(super) fn saved_entries(
    temp: &Temp,
    domain: &mut DomainState,
    model: &mut BoardModel,
    id: uuid::Uuid,
    entries: &[&str],
) {
    for entry in entries {
        domain
            .reply(id, entry, crate::domain::OWNER)
            .expect("entry");
        temp.store.reload_merge_save(domain).expect("save");
    }
    let dropped = domain
        .reply(id, "scratch that", crate::domain::OWNER)
        .expect("entry");
    temp.store.reload_merge_save(domain).expect("save");
    domain.delete_reply(id, dropped).expect("delete");
    temp.store.reload_merge_save(domain).expect("save");
    model.sync_from_domain(domain);
}

/// Put `id` in review with one failed check, `no flicker`.
pub(super) fn in_review_with_a_failed_check(
    temp: &Temp,
    domain: &mut DomainState,
    model: &mut BoardModel,
    id: uuid::Uuid,
) {
    domain
        .review(
            id,
            crate::domain::ReviewDraft::from_input(
                Some("built it"),
                &["no flicker".to_string()],
                None,
                Default::default(),
            )
            .expect("draft"),
            "builder",
        )
        .expect("review");
    temp.store.reload_merge_save(domain).expect("save");
    domain
        .set_check(id, 0, crate::domain::CheckState::Failed)
        .expect("fail");
    temp.store.reload_merge_save(domain).expect("save");
    model.sync_from_domain(domain);
}

/// The dispatched agent of task `id` runs, under its dispatch name, in `workspace`'s root
/// pane.
pub(super) fn agent_running_in(
    domain: &DomainState,
    host: &mut FakeHost,
    id: uuid::Uuid,
    workspace: &str,
) {
    let number = domain.get(id).and_then(|task| task.number).expect("number");
    host.agent = Some(true);
    host.names.insert(
        format!("{workspace}:p1"),
        crate::dispatch::agent_name(number, "builder"),
    );
}

pub(super) fn ctrl_s(model: &BoardModel) -> BoardIntent {
    let intent = key(model, KeyCode::Char('s'), KeyModifiers::CONTROL);
    assert_eq!(intent, BoardIntent::PrimaryVerb);
    intent
}

/// Block `id` on you, save, open its page, and type `reply` in the reply box.
pub(super) fn reply_on_blocked(
    temp: &Temp,
    domain: &mut DomainState,
    model: &mut BoardModel,
    id: uuid::Uuid,
    reply: &str,
) {
    domain
        .block(
            id,
            crate::domain::BlockDraft::from_input(Some("which db?"), None, &[], Default::default())
                .expect("draft"),
            "builder",
        )
        .expect("block");
    temp.store.reload_merge_save(domain).expect("save");
    model.sync_from_domain(domain);
    select(domain, model, id);
    apply_intent(domain, model, BoardIntent::OpenTaskPage, None).expect("page");
    apply_intent(domain, model, BoardIntent::BeginReply, None).expect("reply box");
    apply_intent(
        domain,
        model,
        BoardIntent::EditInsertText(reply.into()),
        None,
    )
    .expect("type");
    assert_eq!(model.input_mode(), BoardInputMode::EditReply);
}

/// Block `id` on you with a why and needs, save, and select its board row.
pub(super) fn blocked_row(
    temp: &Temp,
    domain: &mut DomainState,
    model: &mut BoardModel,
    id: uuid::Uuid,
) {
    domain
        .block(
            id,
            crate::domain::BlockDraft::from_input(
                Some("which db?"),
                Some("a decision"),
                &[],
                Default::default(),
            )
            .expect("draft"),
            "builder",
        )
        .expect("block");
    temp.store.reload_merge_save(domain).expect("save");
    model.sync_from_domain(domain);
    select(domain, model, id);
}

pub(super) fn board_screen(
    model: &BoardModel,
    width: u16,
    height: u16,
) -> (String, Option<(u16, u16)>) {
    use ratatui_core::backend::TestBackend;
    use ratatui_core::terminal::Terminal;
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    terminal
        .draw(|frame| {
            crate::ui::board::draw_board(frame, model);
        })
        .expect("draw");
    let buffer = terminal.backend().buffer().clone();
    let text = (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    let cursor = terminal
        .get_cursor_position()
        .ok()
        .map(|position| (position.x, position.y));
    (text, cursor)
}

pub(super) fn last_reply(domain: &DomainState, id: uuid::Uuid) -> Option<String> {
    let task = domain.get(id)?;
    let block = task.block.as_ref().or(task.past_blocks.last())?;
    block.replies.last().map(|reply| reply.text.clone())
}

/// Put `id` up for review by `builder` with `checks`, save, select its row and open its page.
pub(super) fn review_page(
    temp: &Temp,
    domain: &mut DomainState,
    model: &mut BoardModel,
    id: uuid::Uuid,
    checks: &[&str],
) {
    let checks: Vec<String> = checks.iter().map(|check| check.to_string()).collect();
    domain
        .review(
            id,
            crate::domain::ReviewDraft::from_input(
                Some("built the card"),
                &checks,
                Some("docs"),
                Default::default(),
            )
            .expect("draft"),
            "builder",
        )
        .expect("review");
    temp.store.reload_merge_save(domain).expect("save");
    model.sync_from_domain(domain);
    select(domain, model, id);
    apply_intent(domain, model, BoardIntent::OpenTaskPage, None).expect("page");
}

/// One key on the task page, resolved at the keyboard boundary and applied like the loop.
pub(super) fn page_key(
    temp: &Temp,
    domain: &mut DomainState,
    model: &mut BoardModel,
    host: &mut FakeHost,
    code: KeyCode,
    modifiers: KeyModifiers,
) -> BoardIntent {
    let intent = board_keyboard_intent(model, model.input_mode(), KeyEvent::new(code, modifiers))
        .expect("mapped key");
    handle(temp, domain, model, intent.clone(), host);
    intent
}

pub(super) fn checks_of(domain: &DomainState, id: uuid::Uuid) -> Vec<crate::domain::CheckState> {
    domain
        .get(id)
        .and_then(|task| task.block.as_ref())
        .map(|block| block.checks.iter().map(|check| check.state).collect())
        .unwrap_or_default()
}

/// The agent-visible `tsk list <n> --json` row of task `id`.
pub(super) fn agent_json(temp: &Temp, domain: &DomainState, id: uuid::Uuid) -> serde_json::Value {
    let number = domain.get(id).and_then(|task| task.number).expect("number");
    let output = crate::cli::run_with(
        [
            "tsk".to_string(),
            "list".into(),
            number.to_string(),
            "--json".into(),
            "--state-dir".into(),
            temp.dir.to_string_lossy().into_owned(),
        ],
        std::io::Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(output.code, 0, "{}", output.stderr);
    serde_json::from_str::<serde_json::Value>(&output.stdout).expect("json")[0].clone()
}

/// What a launched agent is told and can read after a send-back that launched it: the
/// prompt points at `past_reviews`, whose last entry holds this feedback and the failed
/// checks, and `past_blocks` holds no review round.
pub(super) fn assert_send_back_visible(
    temp: &Temp,
    domain: &DomainState,
    id: uuid::Uuid,
    feedback: Option<&str>,
) {
    let saved = temp.store.load().expect("reload");
    let task = saved.get(id).expect("task");
    assert_eq!(task.status, HumanStatus::Started);
    let prompt = task
        .dispatch
        .as_ref()
        .and_then(|record| record.argv.last())
        .expect("launch prompt");
    assert!(prompt.contains("`last_closed`"), "{prompt}");
    let json = agent_json(temp, domain, id);
    assert!(json.get("past_blocks").is_none(), "{json}");
    let round = json["past_reviews"]
        .as_array()
        .and_then(|rounds| rounds.last())
        .cloned()
        .expect("closed round");
    assert_eq!(round["resolution"], "sent_back");
    assert_eq!(
        round["checks"],
        serde_json::json!([
            {"text": "tests pass", "state": "open"},
            {"text": "no flicker", "state": "failed"}
        ])
    );
    match feedback {
        Some(text) => assert_eq!(round["feedback"][0]["text"], text),
        None => assert_eq!(round["feedback"], serde_json::json!([])),
    }
}

/// Review `id` with two checks, fail the second, save, and open the empty feedback box.
pub(super) fn failed_check_feedback_box(
    temp: &Temp,
    domain: &mut DomainState,
    model: &mut BoardModel,
    id: uuid::Uuid,
) {
    review_page(temp, domain, model, id, &["tests pass", "no flicker"]);
    domain
        .set_check(id, 1, crate::domain::CheckState::Failed)
        .expect("fail");
    temp.store.reload_merge_save(domain).expect("save");
    model.sync_from_domain(domain);
    apply_intent(domain, model, BoardIntent::BeginReply, None).expect("r");
}

/// Another writer's change on disk, saved through a fresh copy of the store.
pub(super) fn elsewhere(temp: &Temp, change: impl FnOnce(&mut DomainState)) {
    let mut other = temp.store.load().expect("load");
    change(&mut other);
    temp.store
        .reload_merge_save(&mut other)
        .expect("save elsewhere");
}

pub(super) fn assigned_board(
    temp: &Temp,
    titles: &[&str],
) -> (DomainState, BoardModel, Vec<uuid::Uuid>) {
    let (mut domain, mut model, ids) = board(temp, titles);
    for id in &ids {
        domain.assign(*id, Some("builder".into())).expect("assign");
    }
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    (domain, model, ids)
}

#[cfg(unix)]
pub(super) fn recovering_step(
    temp: &Temp,
    domain: &mut DomainState,
    model: &mut BoardModel,
    recovery: &mut SaveRecovery<DomainState>,
    host: &mut FakeHost,
    intent: BoardIntent,
) {
    handle_board_intent_with_host(
        &temp.store,
        domain,
        model,
        intent,
        recovery,
        false,
        HostKind::Herdr,
        host,
        &mut |_| {},
    )
    .expect("intent");
}

/// Run `intent` with the state dir read-only, so its save fails into recovery.
#[cfg(unix)]
pub(super) fn failing_step(
    temp: &Temp,
    domain: &mut DomainState,
    model: &mut BoardModel,
    recovery: &mut SaveRecovery<DomainState>,
    host: &mut FakeHost,
    intent: BoardIntent,
) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&temp.dir, std::fs::Permissions::from_mode(0o555))
        .expect("lock the state dir");
    recovering_step(temp, domain, model, recovery, host, intent);
    std::fs::set_permissions(&temp.dir, std::fs::Permissions::from_mode(0o700)).expect("unlock");
    assert!(recovery.is_pending(), "the save failed into recovery");
}

/// Type `text` into the open list picker, key by key.
pub(super) fn type_query(domain: &mut DomainState, model: &mut BoardModel, text: &str) {
    for character in text.chars() {
        let intent = key(model, KeyCode::Char(character), KeyModifiers::NONE);
        apply_intent(domain, model, intent, None).expect("type");
    }
}

pub(super) fn picker_labels(model: &BoardModel) -> Vec<String> {
    model
        .visible_list_picker_options()
        .into_iter()
        .map(|(_, option)| option.label)
        .collect()
}

pub(super) fn frame_text(model: &BoardModel, area: Rect) -> String {
    let mut terminal = ratatui_core::terminal::Terminal::new(
        ratatui_core::backend::TestBackend::new(area.width, area.height),
    )
    .expect("terminal");
    terminal
        .draw(|frame| {
            crate::ui::board::draw_board(frame, model);
        })
        .expect("draw");
    let buffer = terminal.backend().buffer().clone();
    (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buffer.cell((x, y)).expect("cell").symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One intent through the real save boundary; `ok` decides whether the write lands.
pub(super) fn save(
    domain: &mut DomainState,
    model: &mut BoardModel,
    recovery: &mut SaveRecovery<DomainState>,
    intent: BoardIntent,
    ok: bool,
) -> IntentOutcome {
    let baseline = domain.clone();
    apply_board_intent_with_save_recovery(
        domain,
        model,
        recovery,
        BoardSaveContext {
            baseline,
            intent,
            snapshot: None,
        },
        |_| {
            if ok {
                Ok(())
            } else {
                Err("injected save failure".into())
            }
        },
    )
    .expect("board save")
}

/// Open the task page, assign through `@` (first profile) at the save boundary, then edit
/// the title and save the whole session with Shift+Enter.
pub(super) fn assign_on_page_then_edit_title(
    assign_saves: bool,
) -> (DomainState, uuid::Uuid, Temp) {
    let temp = Temp::new("page-edit", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["page task"]);
    select(&mut domain, &mut model, ids[0]);
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("page");
    let mut recovery = SaveRecovery::new();
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::OpenAssigneePicker,
        None,
    )
    .expect("open picker");
    save(
        &mut domain,
        &mut model,
        &mut recovery,
        BoardIntent::ConfirmListPicker,
        assign_saves,
    );
    if !assign_saves {
        assert!(recovery.is_pending());
        save(
            &mut domain,
            &mut model,
            &mut recovery,
            BoardIntent::CancelSave,
            true,
        );
        assert_eq!(domain.get(ids[0]).expect("task").assignee, None);
    }
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
    apply_intent(&mut domain, &mut model, BoardIntent::BeginEditTitle, None).expect("edit title");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::EditInsertText(" edited".into()),
        None,
    )
    .expect("type");
    save(
        &mut domain,
        &mut model,
        &mut recovery,
        BoardIntent::ConfirmEditNext,
        true,
    );
    assert!(!recovery.is_pending());
    assert_eq!(
        domain.get(ids[0]).expect("task").title,
        "page task edited",
        "the title edit saved"
    );
    (domain, ids[0], temp)
}

// ---- after: task dependencies (T207) ----

pub(super) fn number_of(domain: &DomainState, id: uuid::Uuid) -> u64 {
    domain.get(id).and_then(|task| task.number).expect("number")
}

pub(super) fn status_of(domain: &DomainState, id: uuid::Uuid) -> HumanStatus {
    domain.get(id).expect("task").status
}

/// `second` runs after `first`, saved, and is set to `status`.
pub(super) fn link(
    temp: &Temp,
    domain: &mut DomainState,
    model: &mut BoardModel,
    waiting: uuid::Uuid,
    after: &[uuid::Uuid],
    status: HumanStatus,
) {
    let numbers: Vec<u64> = after.iter().map(|id| number_of(domain, *id)).collect();
    domain.set_after(waiting, &numbers).expect("after");
    temp.store.reload_merge_save(domain).expect("save");
    if status != HumanStatus::Open {
        domain.set_status(waiting, status).expect("status");
        temp.store.reload_merge_save(domain).expect("save");
    }
    model.sync_from_domain(domain);
}

/// Paste `text` into the open picker's query (a pasted space types, never pins).
pub(super) fn paste_query(
    temp: &Temp,
    domain: &mut DomainState,
    model: &mut BoardModel,
    text: &str,
) {
    let mut host = fake_host(temp);
    handle(
        temp,
        domain,
        model,
        BoardIntent::ListPickerQueryInsertText(text.to_string()),
        &mut host,
    );
}

/// What a key does on the open board, with the model in reach (the task picker's own keys).
pub(super) fn picker_key(
    model: &BoardModel,
    code: KeyCode,
    modifiers: KeyModifiers,
) -> BoardIntent {
    board_keyboard_intent(model, model.input_mode(), KeyEvent::new(code, modifiers))
        .expect("mapped key")
}

/// The footer hits of each `before` number on the open page, as (number, click point).
pub(super) fn before_clicks(model: &BoardModel) -> Vec<(u64, (u16, u16))> {
    crate::ui::board::board_hit_map(ratatui_core::layout::Rect::new(0, 0, 100, 30), model)
        .regions
        .iter()
        .filter_map(|hit| match hit.target {
            QueueHitTarget::FooterBefore(number) => Some((number, (hit.area.x, hit.area.y))),
            _ => None,
        })
        .collect()
}
