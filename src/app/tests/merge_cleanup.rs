use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

use crate::agents::MergeMethod;
use crate::app::orchestrator::handle_board_intent_with_host;
use crate::dispatch::pr::{MergeJob, PrState};
use crate::dispatch::{
    BranchDeletion, CleanupInspection, CreatedWorktree, DispatchHost, HostKind, MergeRow, PrLookup,
    PullRequest,
};
use crate::domain::{Dispatch, DomainState, HumanStatus, ProvenanceOrigin, TaskScope};
use crate::save_recovery::SaveRecovery;
use crate::store::TaskStore;
use crate::ui::board::{apply_intent, BoardModel};
use crate::ui::input::BoardIntent;

const PROJECT: &str = "/repos/merge";

/// A fake `gh` per branch: the PR each `pr view` finds, the merges `pr merge` ran, and the
/// branches whose merge GitHub refuses. A merged PR reads MERGED afterwards.
#[derive(Default)]
struct MergeHost {
    prs: HashMap<String, PullRequest>,
    refuse: HashMap<String, String>,
    dirty: HashSet<String>,
    /// Branches whose worktree is already gone.
    gone: HashSet<String>,
    /// Branches whose worktree cannot be inspected.
    uninspectable: HashSet<String>,
    merges: Vec<(String, MergeMethod, String)>,
    deleted_at_tip: Vec<String>,
    removed: Vec<String>,
    /// Workspaces closed by id, a gone worktree's.
    closed: Vec<String>,
    /// A slow `gh`: `m` hands the merges over and the test lands them by hand.
    hold: bool,
    /// No `gh` on PATH.
    no_gh: bool,
    /// `gh pr merge` exits 0 but only queues: the PR stays open.
    queue: bool,
    /// The merge leaves the remote branch.
    remote_left: bool,
    /// GitHub deletes the branch on merge, a moment late: the first this many checks
    /// still find it.
    remote_gone_after: Option<usize>,
    remote_checks: usize,
    held: Option<(MergeJob, Vec<MergeRow>, MergeMethod)>,
}

fn tip(branch: &str) -> String {
    format!("tip-of-{branch}")
}

impl DispatchHost for MergeHost {
    fn is_git_repo(&mut self, _: &Path) -> Result<bool, String> {
        Ok(true)
    }
    fn create_worktree(
        &mut self,
        _: &Path,
        _: &str,
        _: Option<&str>,
        _: &str,
    ) -> Result<CreatedWorktree, String> {
        Err("not used".into())
    }
    /// The run after `m` fetches: the base moved on GitHub. Ancestry still reads unmerged,
    /// as after a squash.
    fn inspect_cleanup(
        &mut self,
        project: &Path,
        record: &Dispatch,
        host_kind: HostKind,
    ) -> Result<CleanupInspection, String> {
        self.inspect_cleanup_cached(project, record, host_kind)
    }
    fn inspect_cleanup_cached(
        &mut self,
        _: &Path,
        record: &Dispatch,
        _: HostKind,
    ) -> Result<CleanupInspection, String> {
        if self.uninspectable.contains(&record.branch) {
            return Err("git status failed".into());
        }
        Ok(CleanupInspection {
            unreachable_remote: None,
            worktree_exists: !self.gone.contains(&record.branch),
            dirty: self.dirty.contains(&record.branch),
            dirty_files: Vec::new(),
            checked_out_elsewhere: false,
            branch_merged: false,
            workspace_exists: true,
            target_matches: true,
            warning: None,
            base_available: true,
        })
    }
    fn remove_host_worktree(&mut self, workspace_id: &str) -> Result<(), String> {
        self.removed.push(workspace_id.to_string());
        Ok(())
    }
    fn close_workspace(
        &mut self,
        workspace_id: &str,
    ) -> Result<crate::dispatch::WorkspaceClosed, String> {
        self.closed.push(workspace_id.to_string());
        Ok(crate::dispatch::WorkspaceClosed::whole())
    }
    fn pull_request(&mut self, _: &Path, branch: &str) -> PrLookup {
        if self.no_gh {
            return Err(crate::dispatch::PrLookupError::Missing);
        }
        Ok(self.prs.get(branch).cloned())
    }
    fn branch_tip(&mut self, _: &Path, branch: &str) -> Result<Option<String>, String> {
        Ok(Some(tip(branch)))
    }
    fn merge_pull_request(
        &mut self,
        _: &Path,
        branch: &str,
        method: MergeMethod,
        head: &str,
    ) -> Result<(), String> {
        self.merges.push((branch.into(), method, head.into()));
        if let Some(reason) = self.refuse.get(branch) {
            return Err(reason.clone());
        }
        if !self.queue {
            if let Some(pr) = self.prs.get_mut(branch) {
                pr.state = PrState::Merged;
            }
        }
        Ok(())
    }
    fn remote_branch_exists(&mut self, _: &Path, _: &str, _: &str) -> Result<bool, String> {
        self.remote_checks += 1;
        Ok(match self.remote_gone_after {
            Some(checks) => self.remote_checks <= checks,
            None => self.remote_left,
        })
    }
    fn delete_branch_at_tip(
        &mut self,
        _: &Path,
        _: &str,
        tip: &str,
    ) -> Result<BranchDeletion, String> {
        self.deleted_at_tip.push(tip.into());
        Ok(BranchDeletion::Removed)
    }
    fn begin_merges(&mut self, job: MergeJob, rows: Vec<MergeRow>, method: MergeMethod) {
        if self.hold {
            self.held = Some((job, rows, method));
        } else {
            crate::dispatch::pr::run_merge_job(&job, &rows, method, self);
        }
    }
    fn root_pane(&mut self, _: &str) -> Result<String, crate::dispatch::RootPaneError> {
        Err("not used".into())
    }
    fn run_in_pane(&mut self, _: &str, _: &str) -> Result<(), String> {
        Err("not used".into())
    }
    fn launcher_path(&self, workspace_id: &str) -> Result<PathBuf, String> {
        crate::dispatch::test_launcher_path(workspace_id)
    }
    fn write_launcher(&mut self, workspace_id: &str, _: &str) -> Result<PathBuf, String> {
        self.launcher_path(workspace_id)
    }
}

impl MergeHost {
    fn open_pr(&mut self, branch: &str, base: &str) {
        self.prs.insert(
            branch.into(),
            PullRequest {
                number: 7,
                url: "https://github.com/o/r/pull/7".into(),
                state: PrState::Open,
                head_oid: tip(branch),
                base: base.into(),
            },
        );
    }
}

struct Board {
    dir: PathBuf,
    store: TaskStore,
    domain: DomainState,
    model: BoardModel,
    ids: Vec<uuid::Uuid>,
}

impl Drop for Board {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Started tasks, each dispatched on `tsk/<title>` from `origin/main` unless titled
/// `plain`; `[merge] method = "squash"`. With more than one task, all are marked.
fn board(label: &str, titles: &[&str]) -> Board {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "tsk-merge-cleanup-{label}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("state dir");
    std::fs::write(dir.join("config.toml"), "[merge]\nmethod = \"squash\"\n").expect("config");
    let store = TaskStore::new(&dir);
    let mut domain = DomainState::new();
    let mut ids = Vec::new();
    for title in titles {
        let id = domain
            .create(
                title,
                None,
                TaskScope::Project {
                    path: PROJECT.into(),
                },
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        domain.set_status(id, HumanStatus::Started).expect("start");
        if *title != "plain" {
            domain
                .record_dispatch(
                    id,
                    Dispatch {
                        argv: vec!["agent".into()],
                        worktree: format!("/tmp/tsk-merge-{title}"),
                        branch: format!("tsk/{title}"),
                        base: Some("origin/main".into()),
                        base_commit: None,
                        base_remote: Some("origin".into()),
                        base_ref: Some("refs/remotes/origin/main".into()),
                        host: crate::domain::AgentHost::Herdr,
                        session: format!("w-{title}"),
                        at: SystemTime::now(),
                        cleaned: false,
                        env: None,
                        operation_id: None,
                    },
                )
                .expect("dispatch");
        }
        ids.push(id);
    }
    store.reload_merge_save(&mut domain).expect("save");
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(PROJECT)));
    let select = |domain: &mut DomainState, model: &mut BoardModel, id| {
        let index = model
            .visible_ids()
            .iter()
            .position(|visible| *visible == id)
            .expect("visible");
        apply_intent(domain, model, BoardIntent::SelectIndex(index), None).expect("select");
    };
    if ids.len() > 1 {
        apply_intent(&mut domain, &mut model, BoardIntent::ToggleMarkMode, None)
            .expect("mark mode");
        for &id in &ids {
            select(&mut domain, &mut model, id);
            apply_intent(&mut domain, &mut model, BoardIntent::MarkToggle, None).expect("mark");
        }
    } else {
        select(&mut domain, &mut model, ids[0]);
    }
    Board {
        dir,
        store,
        domain,
        model,
        ids,
    }
}

fn press(board: &mut Board, intent: BoardIntent, host: &mut MergeHost) -> bool {
    let mut recovery = SaveRecovery::new();
    let quit = handle_board_intent_with_host(
        &board.store,
        &mut board.domain,
        &mut board.model,
        intent,
        &mut recovery,
        false,
        HostKind::Herdr,
        host,
        &mut |_| {},
    )
    .expect("intent");
    assert!(!recovery.is_pending());
    quit
}

/// One board-loop step, as the real loop takes it: land the merges, advance the cleanup.
fn tick(board: &mut Board, host: &mut MergeHost) {
    let mut recovery = SaveRecovery::new();
    super::board_background_step(
        &board.store,
        &mut board.domain,
        &mut board.model,
        &mut recovery,
        HostKind::Herdr,
        host,
        &mut |_| {},
    )
    .expect("loop step");
    assert!(!recovery.is_pending());
}

fn key(board: &Board, code: crossterm::event::KeyCode, ctrl: bool) -> Option<BoardIntent> {
    use crossterm::event::{KeyEvent, KeyModifiers};
    let modifiers = if ctrl {
        KeyModifiers::CONTROL
    } else {
        KeyModifiers::NONE
    };
    super::board_keyboard_intent(
        &board.model,
        board.model.input_mode(),
        KeyEvent::new(code, modifiers),
    )
}

fn status(board: &Board, index: usize) -> HumanStatus {
    board.domain.get(board.ids[index]).unwrap().status
}

fn on_disk(board: &Board, index: usize) -> HumanStatus {
    board
        .store
        .load()
        .unwrap()
        .get(board.ids[index])
        .unwrap()
        .status
}

pub(super) fn screen(model: &BoardModel) -> String {
    use ratatui_core::backend::TestBackend;
    use ratatui_core::terminal::Terminal;
    let mut terminal = Terminal::new(TestBackend::new(110, 30)).expect("terminal");
    terminal
        .draw(|frame| {
            crate::ui::board::draw_board(frame, model);
        })
        .expect("draw");
    let buffer = terminal.backend().buffer().clone();
    (0..30)
        .map(|y| {
            (0..110)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn m_shows_only_for_a_clean_task_with_an_open_pr_into_its_recorded_base() {
    for (label, pr_base, dirty, offered, line) in [
        ("no pr", None, false, false, Some("no pull request")),
        ("open", Some("main"), false, true, Some("PR #7 open")),
        (
            "other base",
            Some("dev"),
            false,
            false,
            Some("PR #7 targets dev, not main"),
        ),
        (
            "dirty",
            Some("main"),
            true,
            false,
            Some("PR #7 open · commit or discard changes to merge"),
        ),
    ] {
        let mut board = board("offer", &["task"]);
        let mut host = MergeHost::default();
        if let Some(base) = pr_base {
            host.open_pr("tsk/task", base);
        }
        if dirty {
            host.dirty.insert("tsk/task".into());
        }
        press(&mut board, BoardIntent::Complete, &mut host);
        let prompt = board.model.cleanup_prompt().expect("card");
        assert_eq!(prompt.can_merge_any(), offered, "{label}");
        assert_eq!(prompt.rows[0].pr_line().as_deref(), line, "{label}");
        let painted = screen(&board.model);
        assert_eq!(
            painted.contains("m  squash-merge PR #7 to main"),
            offered,
            "{label}: {painted}"
        );
    }
    // Without gh the card reads exactly as before: no PR line, no `m`.
    let mut board = board("no-gh", &["task"]);
    let mut host = MergeHost {
        no_gh: true,
        ..MergeHost::default()
    };
    press(&mut board, BoardIntent::Complete, &mut host);
    let prompt = board.model.cleanup_prompt().expect("card");
    assert!(!prompt.can_merge_any());
    assert_eq!(prompt.rows[0].pr_line(), None);
}

#[test]
fn m_merges_with_the_configured_method_then_completes_and_cleans_like_y() {
    let mut board = board("merge", &["task"]);
    let mut host = MergeHost::default();
    host.open_pr("tsk/task", "main");
    press(&mut board, BoardIntent::Complete, &mut host);
    press(&mut board, BoardIntent::MergeCleanup, &mut host);
    assert_eq!(
        host.merges,
        [("tsk/task".to_string(), MergeMethod::Squash, tip("tsk/task"))]
    );
    assert_eq!(
        status(&board, 0),
        HumanStatus::Started,
        "nothing before it lands"
    );
    tick(&mut board, &mut host);
    assert_eq!(
        on_disk(&board, 0),
        HumanStatus::Done,
        "done saved after the merge"
    );
    tick(&mut board, &mut host);
    assert_eq!(host.removed, ["w-task"], "the worktree went as on y");
    assert_eq!(
        host.deleted_at_tip,
        [tip("tsk/task")],
        "the squash-merged branch went at its exact tip"
    );
    assert!(
        board
            .domain
            .get(board.ids[0])
            .unwrap()
            .dispatch
            .as_ref()
            .unwrap()
            .cleaned
    );
    let message = board.model.message().unwrap_or_default().to_string();
    assert!(message.contains("merged PR #7 (squash)"), "{message}");
}

#[test]
fn a_refused_merge_changes_nothing_and_the_card_says_why() {
    let mut board = board("refused", &["task"]);
    let mut host = MergeHost::default();
    host.open_pr("tsk/task", "main");
    host.refuse.insert(
        "tsk/task".into(),
        "Pull request is not mergeable: the base branch policy prohibits the merge.".into(),
    );
    press(&mut board, BoardIntent::Complete, &mut host);
    press(&mut board, BoardIntent::MergeCleanup, &mut host);
    tick(&mut board, &mut host);
    assert_eq!(on_disk(&board, 0), HumanStatus::Started);
    assert!(host.removed.is_empty() && host.deleted_at_tip.is_empty());
    let prompt = board.model.cleanup_prompt().expect("the card stays");
    assert!(board.model.cleanup_run().is_none());
    assert!(prompt.options().is_empty(), "the card only closes now");
    let painted = screen(&board.model);
    assert!(
        painted.contains("Merge failed: Pull request is not mergeable"),
        "{painted}"
    );
    assert!(painted.contains("nothing changed"), "{painted}");
    assert!(painted.contains("esc close"), "{painted}");
    press(&mut board, BoardIntent::ConfirmCleanup, &mut host);
    assert!(host.removed.is_empty(), "y is gone with the options");
    press(&mut board, BoardIntent::CancelCleanup, &mut host);
    assert!(board.model.cleanup_prompt().is_none());
    assert_eq!(status(&board, 0), HumanStatus::Started);
}

#[test]
fn the_card_waits_for_gh_and_takes_no_choice_meanwhile() {
    let mut board = board("hold", &["task"]);
    let mut host = MergeHost {
        hold: true,
        ..MergeHost::default()
    };
    host.open_pr("tsk/task", "main");
    press(&mut board, BoardIntent::Complete, &mut host);
    press(&mut board, BoardIntent::MergeCleanup, &mut host);
    for intent in [
        BoardIntent::CancelCleanup,
        BoardIntent::ConfirmCleanup,
        BoardIntent::KeepCleanup,
        BoardIntent::MergeCleanup,
    ] {
        press(&mut board, intent, &mut host);
        assert!(board.model.cleanup_prompt().is_some_and(|p| p.merging()));
        assert_eq!(status(&board, 0), HumanStatus::Started);
    }
    tick(&mut board, &mut host);
    assert_eq!(status(&board, 0), HumanStatus::Started, "still merging");
    assert!(screen(&board.model).contains("Merging PR #7 with gh…"));
    let (job, rows, method) = host.held.take().expect("held merges");
    crate::dispatch::pr::run_merge_job(&job, &rows, method, &mut host);
    tick(&mut board, &mut host);
    assert_eq!(on_disk(&board, 0), HumanStatus::Done);
}

#[test]
fn quit_while_merging_waits_for_the_merge_its_done_and_its_cleanup() {
    use crossterm::event::KeyCode;
    for quit_key in ['q', 'c'] {
        let mut board = board("quit", &["task"]);
        let mut host = MergeHost {
            hold: true,
            ..MergeHost::default()
        };
        host.open_pr("tsk/task", "main");
        press(&mut board, BoardIntent::Complete, &mut host);
        assert_eq!(
            key(&board, KeyCode::Char('m'), false),
            Some(BoardIntent::MergeCleanup)
        );
        press(&mut board, BoardIntent::MergeCleanup, &mut host);
        // Ctrl+Q quits from the card; Ctrl+C is inert on it (no mapping escapes the card).
        let intent = key(&board, KeyCode::Char(quit_key), true);
        let expected = (quit_key == 'q').then_some(BoardIntent::Quit);
        assert_eq!(intent, expected, "ctrl+{quit_key}");
        if let Some(intent) = intent {
            assert!(
                !press(&mut board, intent, &mut host),
                "ctrl+{quit_key} waits"
            );
        } else {
            assert!(
                !press(&mut board, BoardIntent::Quit, &mut host),
                "quit waits"
            );
        }
        assert!(board.model.quitting_after_cleanup());
        assert!(!board.model.quit_after_cleanup_due());
        assert!(
            board.model.cleanup_prompt().is_some_and(|p| p.merging()),
            "the card the merge lands on stays"
        );
        tick(&mut board, &mut host);
        assert!(!board.model.quit_after_cleanup_due(), "gh has not answered");
        let (job, rows, method) = host.held.take().expect("held merges");
        crate::dispatch::pr::run_merge_job(&job, &rows, method, &mut host);
        tick(&mut board, &mut host);
        assert_eq!(
            on_disk(&board, 0),
            HumanStatus::Done,
            "done saved before exit"
        );
        tick(&mut board, &mut host);
        assert_eq!(host.removed, ["w-task"], "cleanup ran before exit");
        assert!(board.model.quit_after_cleanup_due());
    }
}

#[test]
fn quit_waits_for_a_merge_running_in_the_project_preview() {
    let mut board = board("quit-preview", &["task"]);
    let mut host = MergeHost {
        hold: true,
        ..MergeHost::default()
    };
    host.open_pr("tsk/task", "main");
    apply_intent(
        &mut board.domain,
        &mut board.model,
        BoardIntent::SelectNavTab(crate::ui::queue::NavTab::Projects),
        None,
    )
    .expect("projects overview");
    for _ in 0..2 {
        apply_intent(
            &mut board.domain,
            &mut board.model,
            BoardIntent::StageRight,
            None,
        )
        .expect("stage right");
    }
    assert!(board.model.project_right_seat_focused());
    let id = board.ids[0];
    super::offer_cleanup_prompt_with_host(
        &mut board.domain,
        board.model.input_target_mut(),
        id,
        HostKind::Herdr,
        &mut host,
    )
    .expect("offer");
    let mut recovery = SaveRecovery::new();
    handle_board_intent_with_host(
        &board.store,
        &mut board.domain,
        board.model.input_target_mut(),
        BoardIntent::MergeCleanup,
        &mut recovery,
        false,
        HostKind::Herdr,
        &mut host,
        &mut |_| {},
    )
    .expect("m");
    assert!(
        board.model.merge_running(),
        "the outer board sees the preview's merge"
    );
    assert!(!press(&mut board, BoardIntent::Quit, &mut host));
    assert!(!board.model.quit_after_cleanup_due());
    let (job, rows, method) = host.held.take().expect("held merges");
    crate::dispatch::pr::run_merge_job(&job, &rows, method, &mut host);
    tick(&mut board, &mut host);
    tick(&mut board, &mut host);
    assert_eq!(on_disk(&board, 0), HumanStatus::Done);
    assert!(board.model.quit_after_cleanup_due());
}

#[test]
fn a_merge_gh_only_queued_leaves_the_task_and_says_so() {
    let mut board = board("queued", &["task"]);
    let mut host = MergeHost {
        queue: true,
        ..MergeHost::default()
    };
    host.open_pr("tsk/task", "main");
    press(&mut board, BoardIntent::Complete, &mut host);
    press(&mut board, BoardIntent::MergeCleanup, &mut host);
    tick(&mut board, &mut host);
    assert_eq!(on_disk(&board, 0), HumanStatus::Started);
    assert!(host.removed.is_empty());
    let painted = screen(&board.model);
    assert!(
        painted.contains("PR #7 is queued, not merged yet · nothing changed"),
        "{painted}"
    );
}

#[test]
fn a_pr_merged_into_another_branch_reads_so_and_keeps_the_branch() {
    let mut board = board("elsewhere", &["task"]);
    let mut host = MergeHost::default();
    host.open_pr("tsk/task", "dev");
    host.prs.get_mut("tsk/task").unwrap().state = PrState::Merged;
    press(&mut board, BoardIntent::Complete, &mut host);
    let row = &board.model.cleanup_prompt().unwrap().rows[0];
    assert_eq!(
        row.pr_line().as_deref(),
        Some("PR #7 merged into dev, not main")
    );
    assert!(!row.pr_merged_at_tip());
    assert!(!row.branch_deletable());
    let painted = screen(&board.model);
    assert!(!painted.contains("Pull request merged"), "{painted}");
}

#[test]
fn bulk_m_never_merges_a_branch_checked_out_in_another_worktree() {
    let mut board = board("bulk-elsewhere", &["one", "two"]);
    let mut host = MergeHost::default();
    host.open_pr("tsk/one", "main");
    host.open_pr("tsk/two", "main");
    press(&mut board, BoardIntent::Complete, &mut host);
    let prompt = board.model.cleanup_prompt_mut().unwrap();
    prompt
        .rows
        .iter_mut()
        .find(|row| row.branch == "tsk/two")
        .unwrap()
        .checked_out_elsewhere = true;
    let merge = prompt
        .options()
        .into_iter()
        .find(|option| option.choice == crate::ui::board::CleanupChoice::Merge)
        .expect("m for the other PR");
    assert!(
        merge
            .text
            .contains("mark T2 done, remove its worktree and agent pane, keep its branch"),
        "{}",
        merge.text
    );
    assert!(
        !merge.text.contains("(not merged)"),
        "nothing says it is unmerged: {}",
        merge.text
    );
    press(&mut board, BoardIntent::MergeCleanup, &mut host);
    let attempted = host
        .merges
        .iter()
        .map(|(branch, _, _)| branch.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        attempted,
        ["tsk/one"],
        "the card said the other's branch is kept"
    );
    tick(&mut board, &mut host);
    tick(&mut board, &mut host);
    assert_eq!(on_disk(&board, 1), HumanStatus::Done, "tidied as y would");
    assert_eq!(host.removed.len(), 2);
    assert!(
        !host.deleted_at_tip.contains(&tip("tsk/two")),
        "{:?}",
        host.deleted_at_tip
    );
}

#[test]
fn bulk_m_that_merges_nothing_keeps_the_marks_and_says_why_on_close() {
    let mut board = board("bulk-none", &["one", "dirty"]);
    let mut host = MergeHost::default();
    host.open_pr("tsk/one", "main");
    host.dirty.insert("tsk/dirty".into());
    host.refuse
        .insert("tsk/one".into(), "merge conflicts".into());
    press(&mut board, BoardIntent::Complete, &mut host);
    press(&mut board, BoardIntent::MergeCleanup, &mut host);
    tick(&mut board, &mut host);
    assert!(
        board.model.cleanup_prompt().unwrap().settled.is_some(),
        "nothing went on: the card only closes"
    );
    press(&mut board, BoardIntent::CancelCleanup, &mut host);
    assert!(board.model.cleanup_prompt().is_none());
    assert_eq!(board.model.marked_count(), 2, "the marks stay for a retry");
    let message = board.model.message().unwrap_or_default().to_string();
    assert!(
        message.starts_with("nothing merged · marks kept")
            && message.contains("merge failed: merge conflicts")
            && message.contains("uncommitted changes"),
        "{message}"
    );
    for index in 0..2 {
        assert_eq!(on_disk(&board, index), HumanStatus::Started);
    }
}

#[test]
fn bulk_m_whose_only_merge_fails_still_tidies_the_rest() {
    // No merge lands and no row was already merged: the rest still go on.
    let mut board = board("bulk-fail-only", &["one", "nopr", "plain"]);
    let mut host = MergeHost::default();
    host.open_pr("tsk/one", "main");
    host.refuse
        .insert("tsk/one".into(), "merge conflicts".into());
    press(&mut board, BoardIntent::Complete, &mut host);
    press(&mut board, BoardIntent::MergeCleanup, &mut host);
    tick(&mut board, &mut host);
    tick(&mut board, &mut host);
    assert!(
        board
            .model
            .cleanup_prompt()
            .is_none_or(|prompt| prompt.settled.is_none()),
        "something went on: the card did not settle"
    );
    assert_eq!(
        [0, 1, 2].map(|index| on_disk(&board, index)),
        [HumanStatus::Started, HumanStatus::Done, HumanStatus::Done],
        "the refused merge stays, the rest go ahead"
    );
    assert_eq!(host.removed, ["w-nopr"]);
    assert!(
        host.deleted_at_tip.is_empty(),
        "the unmerged branch is kept"
    );
    assert!(matches!(
        board.domain.last_undo(),
        Some(crate::domain::UndoEntry::Batch { entries }) if entries.len() == 2
    ));
    assert!(
        screen(&board.model).contains("merge failed: merge conflicts · unchanged"),
        "{}",
        screen(&board.model)
    );
}

#[test]
fn bulk_m_merges_past_a_failure_completes_the_rest_as_one_batch_and_names_the_failure() {
    let mut board = board("bulk", &["one", "two", "nopr", "plain"]);
    let mut host = MergeHost {
        remote_left: true,
        ..MergeHost::default()
    };
    host.open_pr("tsk/one", "main");
    host.open_pr("tsk/two", "main");
    press(&mut board, BoardIntent::Complete, &mut host);
    // The job merges in card order: make the first candidate the one GitHub refuses.
    let order = board
        .model
        .cleanup_prompt()
        .unwrap()
        .rows
        .iter()
        .filter(|row| row.mergeable())
        .map(|row| row.branch.clone())
        .collect::<Vec<_>>();
    assert_eq!(order.len(), 2);
    host.refuse
        .insert(order[0].clone(), "merge conflicts".into());
    assert!(screen(&board.model).contains("m  squash-merge PR #"));
    press(&mut board, BoardIntent::MergeCleanup, &mut host);
    let attempted = host
        .merges
        .iter()
        .map(|(branch, _, _)| branch.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        attempted, order,
        "the failure first, then the next one still merges"
    );
    tick(&mut board, &mut host);
    let index = |branch: &str| {
        board
            .ids
            .iter()
            .position(|id| {
                board
                    .domain
                    .get(*id)
                    .unwrap()
                    .dispatch
                    .as_ref()
                    .map(|d| d.branch.as_str())
                    == Some(branch)
            })
            .unwrap()
    };
    let (refused, merged) = (index(&order[0]), index(&order[1]));
    assert_eq!(on_disk(&board, merged), HumanStatus::Done);
    assert_eq!(
        on_disk(&board, refused),
        HumanStatus::Started,
        "the refused one stays"
    );
    assert_eq!(on_disk(&board, 2), HumanStatus::Done, "no PR: tidied as y");
    assert_eq!(on_disk(&board, 3), HumanStatus::Done, "no dispatch: done");
    assert!(matches!(
        board.domain.last_undo(),
        Some(crate::domain::UndoEntry::Batch { entries }) if entries.len() == 3
    ));
    tick(&mut board, &mut host);
    assert_eq!(host.removed.len(), 2);
    let painted = screen(&board.model);
    for line in ["merge failed: merge conflicts · unchanged", "T4  done"] {
        assert!(
            painted.contains(line),
            "the finished card says {line}: {painted}"
        );
    }
    press(&mut board, BoardIntent::CancelCleanup, &mut host);
    assert_eq!(
        board.model.message(),
        Some("merged 1 · done 3 · cleaned 2 · branch kept T3 (not merged) · 1 remote branch kept · unchanged 1")
    );
}

#[test]
fn an_invalid_merge_setting_merges_nothing_and_says_why_on_the_card() {
    let mut board = board("config", &["task"]);
    std::fs::write(board.dir.join("config.toml"), "[merge]\nmethod = \"ff\"\n").unwrap();
    let mut host = MergeHost::default();
    host.open_pr("tsk/task", "main");
    press(&mut board, BoardIntent::Complete, &mut host);
    press(&mut board, BoardIntent::MergeCleanup, &mut host);
    assert!(host.merges.is_empty());
    let painted = screen(&board.model);
    assert!(
        painted.contains("can't merge: config.toml: [merge] method"),
        "{painted}"
    );
}

/// Age the open card past its early-Enter guard.
fn settle_card(board: &mut Board) {
    let prompt = board.model.cleanup_prompt_mut().expect("card");
    prompt.selector.opened_at -= crate::ui::board::CARD_ENTER_GUARD;
}

#[test]
fn enter_runs_the_selected_option_but_not_right_after_the_card_opens() {
    let mut board = board("enter", &["task"]);
    let mut host = MergeHost::default();
    host.open_pr("tsk/task", "main");
    press(&mut board, BoardIntent::Complete, &mut host);
    assert_eq!(
        key(&board, crossterm::event::KeyCode::Enter, false),
        Some(BoardIntent::CleanupRunSelected)
    );
    // The tail of a double tap on the key that opened the card.
    press(&mut board, BoardIntent::CleanupRunSelected, &mut host);
    assert!(host.merges.is_empty(), "too soon: nothing runs");
    assert!(board.model.cleanup_prompt().is_some());
    settle_card(&mut board);
    // The cursor starts on the bold `m`; move it to `n` and back to `y`.
    press(&mut board, BoardIntent::CleanupSelectDown, &mut host);
    press(&mut board, BoardIntent::CleanupSelectDown, &mut host);
    press(&mut board, BoardIntent::CleanupSelectUp, &mut host);
    press(&mut board, BoardIntent::CleanupRunSelected, &mut host);
    assert!(host.merges.is_empty(), "y never merges");
    assert_eq!(on_disk(&board, 0), HumanStatus::Done);
    tick(&mut board, &mut host);
    assert_eq!(host.removed, ["w-task"], "y removed the worktree");
    assert!(
        host.deleted_at_tip.is_empty(),
        "and kept the open PR's branch"
    );
}

#[test]
fn enter_on_an_option_paged_out_of_sight_shows_it_and_a_second_enter_runs_it() {
    let titles = (1..=30).map(|n| format!("t{n}")).collect::<Vec<_>>();
    let titles = titles.iter().map(String::as_str).collect::<Vec<_>>();
    let mut board = board("enter-hidden", &titles);
    let mut host = MergeHost::default();
    for title in &titles {
        host.open_pr(&format!("tsk/{title}"), "main");
    }
    press(&mut board, BoardIntent::Complete, &mut host);
    settle_card(&mut board);
    assert!(
        screen(&board.model).contains("▸ m"),
        "opens on the ▸ option"
    );
    for _ in 0..40 {
        press(&mut board, BoardIntent::CleanupScrollUp, &mut host);
    }
    assert!(!screen(&board.model).contains("▸ m"), "paged out of sight");
    press(&mut board, BoardIntent::CleanupRunSelected, &mut host);
    assert!(host.merges.is_empty(), "an unseen option never runs");
    assert!(
        screen(&board.model).contains("▸ m"),
        "Enter scrolled it back into view"
    );
    press(&mut board, BoardIntent::CleanupRunSelected, &mut host);
    assert_eq!(host.merges.len(), 30, "the second Enter runs what it shows");
}

#[test]
fn enter_on_the_likely_option_merges() {
    let mut board = board("enter-merge", &["task"]);
    let mut host = MergeHost::default();
    host.open_pr("tsk/task", "main");
    press(&mut board, BoardIntent::Complete, &mut host);
    settle_card(&mut board);
    press(&mut board, BoardIntent::CleanupRunSelected, &mut host);
    assert_eq!(host.merges.len(), 1, "the cursor started on m");
}

#[test]
fn a_double_click_runs_its_option_and_one_across_two_lines_runs_neither() {
    let mut board = board("click", &["task"]);
    let mut host = MergeHost::default();
    host.open_pr("tsk/task", "main");
    press(&mut board, BoardIntent::Complete, &mut host);
    // `m` then `y`: two lines, each click only selects.
    press(&mut board, BoardIntent::CleanupClickOption(0), &mut host);
    press(&mut board, BoardIntent::CleanupClickOption(1), &mut host);
    assert!(host.merges.is_empty());
    assert_eq!(status(&board, 0), HumanStatus::Started);
    assert_eq!(
        board.model.cleanup_prompt().unwrap().selector.selected,
        Some(crate::ui::board::CleanupChoice::Clean)
    );
    // A press elsewhere disarms the pending double click.
    board.model.cancel_project_header_double_click();
    press(&mut board, BoardIntent::CleanupClickOption(1), &mut host);
    assert_eq!(status(&board, 0), HumanStatus::Started);
    press(&mut board, BoardIntent::CleanupClickOption(1), &mut host);
    assert_eq!(
        on_disk(&board, 0),
        HumanStatus::Done,
        "the double click ran y"
    );
    assert!(host.merges.is_empty());
}

#[test]
fn a_choice_the_card_does_not_offer_does_nothing() {
    let mut board = board("unoffered", &["task"]);
    let mut host = MergeHost::default();
    host.prs.insert(
        "tsk/task".into(),
        PullRequest {
            number: 9,
            url: String::new(),
            state: PrState::Merged,
            head_oid: tip("tsk/task"),
            base: "main".into(),
        },
    );
    press(&mut board, BoardIntent::Complete, &mut host);
    // Already merged: no `m` on the card, so the key does nothing.
    press(&mut board, BoardIntent::MergeCleanup, &mut host);
    assert!(host.merges.is_empty());
    assert!(board.model.cleanup_prompt().is_some());
}

/// T: `open` (open PR), `merged` (merged at its tip), `nopr` (not merged), `dirty`
/// (uncommitted, with an open PR).
fn four_kinds(label: &str, host: &mut MergeHost) -> Board {
    let board = board(label, &["open", "merged", "nopr", "dirty"]);
    host.open_pr("tsk/open", "main");
    host.open_pr("tsk/dirty", "main");
    host.prs.insert(
        "tsk/merged".into(),
        PullRequest {
            number: 8,
            url: String::new(),
            state: PrState::Merged,
            head_oid: tip("tsk/merged"),
            base: "main".into(),
        },
    );
    host.dirty.insert("tsk/dirty".into());
    board
}

#[test]
fn bulk_m_merges_open_prs_tidies_the_rest_and_leaves_uncommitted_work_unchanged() {
    let mut host = MergeHost {
        remote_gone_after: Some(0),
        ..MergeHost::default()
    };
    let mut board = four_kinds("bulk-kinds", &mut host);
    press(&mut board, BoardIntent::Complete, &mut host);
    press(&mut board, BoardIntent::MergeCleanup, &mut host);
    assert_eq!(
        host.merges
            .iter()
            .map(|(branch, ..)| branch.as_str())
            .collect::<Vec<_>>(),
        ["tsk/open"],
        "only the clean open PR merges"
    );
    tick(&mut board, &mut host);
    tick(&mut board, &mut host);
    assert_eq!(
        [0, 1, 2, 3].map(|index| on_disk(&board, index)),
        [
            HumanStatus::Done,
            HumanStatus::Done,
            HumanStatus::Done,
            HumanStatus::Started,
        ],
        "m never touches uncommitted work"
    );
    let mut removed = host.removed.clone();
    removed.sort();
    assert_eq!(
        removed,
        ["w-merged", "w-nopr", "w-open"],
        "all three tidied"
    );
    let mut deleted = host.deleted_at_tip.clone();
    deleted.sort();
    assert_eq!(
        deleted,
        [tip("tsk/merged"), tip("tsk/open")],
        "both merged branches deleted at their tips, the unmerged one kept"
    );
    let painted = screen(&board.model);
    for line in [
        "T1  merged PR #7 (squash) · done · cleaned · remote",
        "branch deleted by GitHub",
        "done · cleaned",
        "unchanged · uncommitted changes",
    ] {
        assert!(painted.contains(line), "{line}:\n{painted}");
    }
    press(&mut board, BoardIntent::CancelCleanup, &mut host);
    assert_eq!(
        board.model.message(),
        Some("merged 1 · done 3 · cleaned 3 · branch kept T3 (not merged) · unchanged 1")
    );
    assert!(matches!(
        board.domain.last_undo(),
        Some(crate::domain::UndoEntry::Batch { entries }) if entries.len() == 3
    ));
}

#[test]
fn bulk_m_acts_on_every_kind_of_task_in_the_mix() {
    // `four_kinds`, then a closed PR, no dispatch, a worktree already gone, and one that
    // cannot be inspected.
    let mut host = MergeHost::default();
    drop(four_kinds("bulk-mix-hosts", &mut host));
    let mut board = board(
        "bulk-mix",
        &[
            "open", "merged", "nopr", "dirty", "closed", "plain", "gone", "broken",
        ],
    );
    host.prs.insert(
        "tsk/closed".into(),
        PullRequest {
            number: 9,
            url: String::new(),
            state: PrState::Closed,
            head_oid: tip("tsk/closed"),
            base: "main".into(),
        },
    );
    host.gone.insert("tsk/gone".into());
    host.uninspectable.insert("tsk/broken".into());
    press(&mut board, BoardIntent::Complete, &mut host);
    let prompt = board.model.cleanup_prompt().unwrap();
    // The card lists rows in board order, which tasks created in the same instant may
    // break either way.
    let unmerged = prompt
        .rows
        .iter()
        .filter(|row| [3, 5].contains(&row.number))
        .map(|row| format!("T{}", row.number))
        .collect::<Vec<_>>()
        .join(" and ");
    let merge = prompt
        .options()
        .into_iter()
        .find(|option| option.choice == crate::ui::board::CleanupChoice::Merge)
        .expect("m");
    assert_eq!(
        merge.text,
        format!(
            "squash-merge PR #7 (T1) · mark T1 and T2 done, remove their worktrees, \
             branches and agent panes · mark {unmerged} done, remove their worktrees and \
             agent panes, keep their branches (not merged) · mark T6 and T7 done · close \
             T7's agent pane · T4 and T8 unchanged"
        )
    );
    press(&mut board, BoardIntent::MergeCleanup, &mut host);
    tick(&mut board, &mut host);
    tick(&mut board, &mut host);
    assert_eq!(
        [0, 1, 2, 3, 4, 5, 6, 7].map(|index| on_disk(&board, index)),
        [
            HumanStatus::Done,
            HumanStatus::Done,
            HumanStatus::Done,
            HumanStatus::Started,
            HumanStatus::Done,
            HumanStatus::Done,
            HumanStatus::Done,
            HumanStatus::Started,
        ],
        "only uncommitted work and the uninspectable task stay"
    );
    let mut removed = host.removed.clone();
    removed.sort();
    assert_eq!(removed, ["w-closed", "w-merged", "w-nopr", "w-open"]);
    assert_eq!(
        host.closed,
        ["w-gone"],
        "`m` closes the gone worktree's pane as `y` does"
    );
    let mut deleted = host.deleted_at_tip.clone();
    deleted.sort();
    assert_eq!(deleted, [tip("tsk/merged"), tip("tsk/open")]);
    let gone = board.domain.get(board.ids[6]).unwrap().dispatch.clone();
    assert!(gone.is_some_and(|record| record.cleaned), "gone converged");
    assert!(matches!(
        board.domain.last_undo(),
        Some(crate::domain::UndoEntry::Batch { entries }) if entries.len() == 6
    ));
    let painted = screen(&board.model);
    for line in [
        "T6  done",
        "T7  done · worktree already gone · workspace closed",
        "unchanged · uncommitted changes",
        "unchanged · can't inspect",
    ] {
        assert!(painted.contains(line), "{line}:\n{painted}");
    }
}

#[test]
fn a_failed_merge_never_stops_an_already_merged_row_from_tidying() {
    let mut host = MergeHost::default();
    let mut board = four_kinds("bulk-fail", &mut host);
    host.refuse
        .insert("tsk/open".into(), "merge conflicts".into());
    press(&mut board, BoardIntent::Complete, &mut host);
    press(&mut board, BoardIntent::MergeCleanup, &mut host);
    tick(&mut board, &mut host);
    tick(&mut board, &mut host);
    assert_eq!(
        on_disk(&board, 0),
        HumanStatus::Started,
        "refused: unchanged"
    );
    assert_eq!(
        on_disk(&board, 1),
        HumanStatus::Done,
        "merged: tidied anyway"
    );
    assert_eq!(on_disk(&board, 2), HumanStatus::Done, "not merged: tidied");
    let mut removed = host.removed.clone();
    removed.sort();
    assert_eq!(removed, ["w-merged", "w-nopr"]);
    let painted = screen(&board.model);
    assert!(
        painted.contains("merge failed: merge conflicts · unchanged"),
        "{painted}"
    );
}

#[test]
fn the_remote_branch_is_reported_as_it_really_is_after_the_merge() {
    // GitHub deletes the branch on merge a moment late: the first look still finds it.
    for (host, note) in [
        (
            MergeHost {
                remote_gone_after: Some(2),
                ..MergeHost::default()
            },
            "remote branch deleted by GitHub",
        ),
        (
            MergeHost {
                remote_left: true,
                ..MergeHost::default()
            },
            "remote branch kept",
        ),
    ] {
        let mut host = host;
        let mut board = board("remote", &["task"]);
        host.open_pr("tsk/task", "main");
        press(&mut board, BoardIntent::Complete, &mut host);
        press(&mut board, BoardIntent::MergeCleanup, &mut host);
        tick(&mut board, &mut host);
        tick(&mut board, &mut host);
        // A clean finish closes the card onto the status row.
        assert_eq!(
            board.model.message(),
            Some(format!("done T1 · merged PR #7 (squash) · cleaned · {note}").as_str())
        );
    }
}
