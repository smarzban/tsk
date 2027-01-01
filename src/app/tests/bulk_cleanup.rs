use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Instant, SystemTime};

use crate::app::cleanup::{
    finish_queued_cleanup_with_host, offer_bulk_cleanup_prompt_with_host, BulkCleanupOffer,
};
use crate::app::orchestrator::handle_board_intent_with_host;
use crate::dispatch::{
    run_cleanup_job, run_cleanup_row, CleanupError, CleanupInspection, CleanupJob, CleanupPlanRow,
    CreatedWorktree, DispatchHost, HostKind, MergeCheck, MergeVerdict, WorkspaceCleanup,
    WorkspaceClosed,
};
use crate::domain::{Dispatch, DomainState, HumanStatus, ProvenanceOrigin, TaskScope, UndoEntry};
use crate::save_recovery::SaveRecovery;
use crate::store::TaskStore;
use crate::ui::board::{apply_intent, BoardInputMode, BoardModel, CleanupRowState};
use crate::ui::input::BoardIntent;
use crate::ui::mouse::BoardPopup;

const PROJECT: &str = "/repos/bulk";

/// Per-worktree fake: which are dirty or gone, one merged check per worktree, and a log of
/// what was removed. The fetching inspection is never allowed on the board's thread.
#[derive(Default)]
struct BulkHost {
    /// What every close leaves open beside the workspace.
    left_open: Option<String>,
    /// Every workspace turns out to be closed already.
    panes_gone: bool,
    dirty: HashSet<String>,
    missing: HashSet<String>,
    cached_merged: bool,
    checks: HashMap<String, MergeCheck>,
    removed: Vec<String>,
    deleted: Vec<String>,
    /// Workspaces whose removal fails.
    fail: HashSet<String>,
    /// A slow host: `y` hands the plan over and the test lands each row by hand.
    hold: bool,
    held: Option<(CleanupJob, Vec<CleanupPlanRow>)>,
    /// Workspaces already closed when cleanup looks.
    gone_workspaces: HashSet<String>,
    /// Workspaces closed by id, in order.
    closed: Vec<String>,
    /// What a workspace close returns instead of closing.
    close_error: Option<String>,
    /// A slow host: card inspections wait until the test lands them.
    hold_inspections: bool,
    /// A slow host: workspaces are closed when the test says so.
    hold_closes: bool,
    held_closes: Vec<(Vec<(Dispatch, u64)>, crate::dispatch::CloseJob)>,
    held_inspections: Vec<(Vec<CleanupPlanRow>, crate::dispatch::InspectionBatch)>,
    /// How often a host was asked what is open.
    inspections: usize,
}

impl DispatchHost for BulkHost {
    fn begin_cleanup_inspections(
        &mut self,
        plans: Vec<CleanupPlanRow>,
        host_kind: HostKind,
    ) -> crate::dispatch::InspectionBatch {
        let batch = crate::dispatch::InspectionBatch::new(plans.len());
        if self.hold_inspections {
            self.held_inspections.push((plans, batch.clone()));
        } else {
            for (index, plan) in plans.iter().enumerate() {
                batch.land(
                    index,
                    crate::dispatch::inspect_planned(plan, host_kind, self),
                );
            }
        }
        batch
    }
    fn begin_workspace_closes(
        &mut self,
        workspaces: Vec<(Dispatch, u64)>,
    ) -> crate::dispatch::CloseJob {
        let job = crate::dispatch::CloseJob::default();
        match self.hold_closes {
            true => self.held_closes.push((workspaces, job.clone())),
            false => self.close_all(&workspaces, &job),
        }
        job
    }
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
    fn inspect_cleanup(
        &mut self,
        _: &Path,
        _: &Dispatch,
        _: HostKind,
    ) -> Result<CleanupInspection, String> {
        panic!("the board must not fetch on its own thread")
    }
    fn inspect_cleanup_cached(
        &mut self,
        _: &Path,
        record: &Dispatch,
        host_kind: HostKind,
    ) -> Result<CleanupInspection, String> {
        self.inspections += usize::from(host_kind.is_hosted());
        Ok(CleanupInspection {
            unreachable_remote: None,
            worktree_exists: !self.missing.contains(&record.worktree),
            dirty: self.dirty.contains(&record.worktree),
            dirty_files: Vec::new(),
            checked_out_elsewhere: false,
            branch_merged: self.cached_merged,
            workspace_exists: !self.gone_workspaces.contains(&record.session),
            target_matches: true,
            warning: None,
            base_available: true,
        })
    }
    fn begin_merge_check(&mut self, _: &Path, record: &Dispatch) -> Option<MergeCheck> {
        Some(
            self.checks
                .entry(record.worktree.clone())
                .or_default()
                .clone(),
        )
    }
    fn remove_host_worktree(&mut self, workspace_id: &str) -> Result<(), String> {
        if self.fail.contains(workspace_id) {
            return Err(format!("herdr could not remove {workspace_id}"));
        }
        self.removed.push(workspace_id.to_string());
        Ok(())
    }
    fn close_task_workspace(
        &mut self,
        record: &Dispatch,
        _: u64,
    ) -> Result<WorkspaceClosed, String> {
        if !self.panes_gone {
            self.close_workspace(&record.session)?;
        }
        Ok(WorkspaceClosed {
            closed: !self.panes_gone,
            left: self.left_open.clone(),
        })
    }
    fn close_workspace(
        &mut self,
        workspace_id: &str,
    ) -> Result<crate::dispatch::WorkspaceClosed, String> {
        if let Some(error) = self.close_error.clone() {
            return Err(error);
        }
        self.closed.push(workspace_id.to_string());
        Ok(crate::dispatch::WorkspaceClosed::whole())
    }
    fn delete_branch(&mut self, _: &Path, branch: &str) -> Result<(), String> {
        self.deleted.push(branch.to_string());
        Ok(())
    }
    fn begin_cleanup(&mut self, job: CleanupJob, plan: Vec<CleanupPlanRow>, host_kind: HostKind) {
        if self.hold {
            self.held = Some((job, plan));
        } else {
            run_cleanup_job(&job, &plan, host_kind, self);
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

impl BulkHost {
    fn close_all(&mut self, workspaces: &[(Dispatch, u64)], job: &crate::dispatch::CloseJob) {
        let close = |(record, number): &(Dispatch, u64)| {
            crate::dispatch::close_orphaned_workspace(self, record, *number)
        };
        job.finish(workspaces.iter().map(close).collect());
    }

    /// The machines of every held close answer.
    fn land_closes(&mut self) {
        for (workspaces, job) in std::mem::take(&mut self.held_closes) {
            self.close_all(&workspaces, &job);
        }
    }

    /// Every held card inspection lands.
    fn land_inspections(&mut self) {
        for (plans, batch) in std::mem::take(&mut self.held_inspections) {
            for (index, plan) in plans.iter().enumerate() {
                let result = crate::dispatch::inspect_planned(plan, HostKind::Herdr, self);
                batch.land(index, result);
            }
        }
    }

    /// The worker picks up row `index` without finishing it.
    fn start(&self, index: usize) {
        self.held.as_ref().expect("held job").0.start(index);
    }

    /// The worker finishes row `index`; the job settles once every row is done.
    fn release(&mut self, index: usize) {
        let (job, plan) = self.held.clone().expect("held job");
        run_cleanup_row(&job, index, &plan[index], HostKind::Herdr, self);
        let (slots, _) = job.snapshot().expect("job idle");
        if slots
            .iter()
            .all(|slot| matches!(slot, crate::dispatch::CleanupSlot::Done(_)))
        {
            job.settle();
        }
    }

    fn land_all(&mut self, merged: bool) {
        for check in self.checks.values() {
            check.complete(MergeVerdict {
                unreachable_remote: None,
                branch_merged: merged,
                base_available: true,
                warning: None,
                confirmed: true,
            });
        }
        self.cached_merged = merged;
    }
}

struct Board {
    dir: PathBuf,
    store: TaskStore,
    domain: DomainState,
    model: BoardModel,
    /// clean (dispatched), dirty (dispatched), plain (no dispatch)
    ids: [uuid::Uuid; 3],
}

impl Drop for Board {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn dispatched(label: &str) -> Dispatch {
    Dispatch {
        argv: vec!["agent".into()],
        worktree: format!("/tmp/tsk-bulk-{label}"),
        branch: format!("tsk/{label}"),
        base: Some("origin/main".into()),
        base_commit: None,
        base_remote: Some("origin".into()),
        base_ref: Some("refs/remotes/origin/main".into()),
        host: crate::domain::AgentHost::Herdr,
        session: format!("w-{label}"),
        at: SystemTime::now(),
        cleaned: false,
        env: None,
        operation_id: None,
    }
}

/// A marked set of three: a clean dispatch, a dirty dispatch, and an undispatched task.
fn marked_board(label: &str) -> Board {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "tsk-bulk-cleanup-{label}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("state dir");
    let store = TaskStore::new(&dir);
    let mut domain = DomainState::new();
    let mut create = |title: &str| {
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
        id
    };
    let ids = [create("clean"), create("dirty"), create("plain")];
    domain
        .record_dispatch(ids[0], dispatched("clean"))
        .expect("dispatch");
    domain
        .record_dispatch(ids[1], dispatched("dirty"))
        .expect("dispatch");
    store.reload_merge_save(&mut domain).expect("save");
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(PROJECT)));
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleMarkMode, None).expect("mark mode");
    for id in ids {
        let index = model
            .visible_ids()
            .iter()
            .position(|visible| *visible == id)
            .expect("visible");
        apply_intent(
            &mut domain,
            &mut model,
            BoardIntent::SelectIndex(index),
            None,
        )
        .expect("select");
        apply_intent(&mut domain, &mut model, BoardIntent::MarkToggle, None).expect("mark");
    }
    assert!(model.bulk_verb_active());
    Board {
        dir,
        store,
        domain,
        model,
        ids,
    }
}

fn host() -> BulkHost {
    BulkHost {
        dirty: HashSet::from(["/tmp/tsk-bulk-dirty".to_string()]),
        ..BulkHost::default()
    }
}

fn press(board: &mut Board, intent: BoardIntent, host: &mut BulkHost) {
    let mut recovery = SaveRecovery::new();
    handle_board_intent_with_host(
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
}

fn tick(board: &mut Board, host: &mut BulkHost) {
    let mut recovery = SaveRecovery::new();
    finish_queued_cleanup_with_host(
        &board.store,
        &mut board.domain,
        &mut board.model,
        &mut recovery,
        HostKind::Herdr,
        host,
    )
    .expect("loop step");
}

fn statuses(board: &Board) -> Vec<HumanStatus> {
    board
        .ids
        .iter()
        .map(|id| board.domain.get(*id).unwrap().status)
        .collect()
}

fn cleaned(board: &Board, index: usize) -> bool {
    board
        .domain
        .get(board.ids[index])
        .unwrap()
        .dispatch
        .as_ref()
        .unwrap()
        .cleaned
}

#[test]
fn bulk_done_on_a_set_with_live_dispatches_opens_one_card_and_keeps_marks() {
    let mut board = marked_board("open");
    let mut host = host();
    press(&mut board, BoardIntent::Complete, &mut host);
    let prompt = board.model.cleanup_prompt().expect("bulk card");
    assert_eq!(prompt.rows.len(), 2, "one row per live dispatch");
    assert!(prompt.checking(), "each verdict starts as checking");
    let bulk = prompt.bulk.as_ref().expect("bulk");
    assert_eq!(bulk.targets.len(), 3);
    assert_eq!(bulk.plain.len(), 1);
    assert_eq!(board.model.input_mode(), BoardInputMode::CleanupConfirm);
    assert_eq!(
        board.model.marked_ids().len(),
        3,
        "marks survive while the card is up"
    );
    assert!(statuses(&board)
        .iter()
        .all(|status| *status == HumanStatus::Started));
    assert!(host.removed.is_empty());
}

#[test]
fn esc_on_the_bulk_card_changes_nothing_and_keeps_the_marked_set() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut board = marked_board("esc");
    let mut host = host();
    press(&mut board, BoardIntent::Complete, &mut host);
    let key = |code| {
        super::board_keyboard_intent(
            &board.model,
            board.model.input_mode(),
            KeyEvent::new(code, KeyModifiers::NONE),
        )
    };
    // The card owns Esc and `M`: mark mode must not clear the set out from under it.
    assert_eq!(key(KeyCode::Esc), Some(BoardIntent::CancelCleanup));
    assert_eq!(key(KeyCode::Char('M')), None);
    press(&mut board, BoardIntent::CancelCleanup, &mut host);
    assert!(board.model.cleanup_prompt().is_none());
    assert_eq!(board.model.popup(), BoardPopup::None);
    assert!(statuses(&board)
        .iter()
        .all(|status| *status == HumanStatus::Started));
    assert!(host.removed.is_empty() && host.deleted.is_empty());
    assert_eq!(board.model.marked_ids().len(), 3);
    assert!(board.model.bulk_verb_active());
    let disk = board.store.load().expect("load");
    assert!(disk
        .tasks()
        .iter()
        .all(|task| task.status == HumanStatus::Started));
}

#[test]
fn y_cleans_every_clean_worktree_leaves_dirty_ones_unchanged_and_completes_the_rest_as_one_undo() {
    let mut board = marked_board("yes");
    let mut host = host();
    press(&mut board, BoardIntent::Complete, &mut host);
    host.land_all(true);
    tick(&mut board, &mut host);
    assert!(!board.model.cleanup_prompt().unwrap().checking());
    press(&mut board, BoardIntent::ConfirmCleanup, &mut host);
    // The dirty row stays unchanged, so the finished card stays on its rows until Esc.
    assert!(board.model.cleanup_run().is_some_and(|run| run.finished()));
    press(&mut board, BoardIntent::CancelCleanup, &mut host);
    assert!(board.model.cleanup_prompt().is_none());
    assert_eq!(
        statuses(&board),
        [HumanStatus::Done, HumanStatus::Started, HumanStatus::Done],
        "uncommitted work is not even marked done"
    );
    assert_eq!(host.removed, vec!["w-clean".to_string()]);
    assert_eq!(host.deleted, vec!["tsk/clean".to_string()]);
    assert!(cleaned(&board, 0));
    assert!(!cleaned(&board, 1), "a dirty worktree is never cleaned");
    assert!(board.model.marked_ids().is_empty());
    let message = board.model.message().unwrap_or_default().to_string();
    assert_eq!(message, "done 2 · cleaned 1 · unchanged 1");

    let disk = board
        .store
        .load()
        .expect("completion and cleaned markers persisted");
    assert_eq!(disk.get(board.ids[1]).unwrap().status, HumanStatus::Started);
    assert!(matches!(
        disk.last_undo(),
        Some(UndoEntry::Batch { entries }) if entries.len() == 2
    ));
    press(&mut board, BoardIntent::Undo, &mut host);
    assert_eq!(
        statuses(&board),
        [HumanStatus::Started; 3],
        "one undo puts every task it completed back to started"
    );
    assert!(
        cleaned(&board, 0),
        "undo reverses only completion, not cleanup"
    );
}

#[test]
fn n_completes_the_whole_set_and_keeps_every_worktree() {
    let mut board = marked_board("no");
    let mut host = host();
    press(&mut board, BoardIntent::Complete, &mut host);
    press(&mut board, BoardIntent::KeepCleanup, &mut host);
    assert!(statuses(&board)
        .iter()
        .all(|status| *status == HumanStatus::Done));
    assert!(host.removed.is_empty() && host.deleted.is_empty());
    assert!(!cleaned(&board, 0) && !cleaned(&board, 1));
    assert!(board.model.marked_ids().is_empty());
    assert_eq!(board.model.message(), Some("done 3 · worktrees kept"));
    assert!(
        board.model.message_is_sticky(),
        "kept worktrees are something kept: the outcome stays"
    );
    let disk = board.store.load().expect("load");
    assert!(matches!(
        disk.last_undo(),
        Some(UndoEntry::Batch { entries }) if entries.len() == 3
    ));
}

#[test]
fn a_bulk_row_whose_check_failed_keeps_its_branch_on_y() {
    let mut board = marked_board("failed-check");
    let mut host = host();
    press(&mut board, BoardIntent::Complete, &mut host);
    for check in host.checks.values() {
        check.complete(MergeVerdict {
            unreachable_remote: None,
            branch_merged: false,
            base_available: false,
            warning: Some("ancestry check timed out".into()),
            confirmed: false,
        });
    }
    tick(&mut board, &mut host);
    assert!(!board.model.cleanup_prompt().unwrap().checking());
    host.cached_merged = true;
    press(&mut board, BoardIntent::ConfirmCleanup, &mut host);
    assert_eq!(
        statuses(&board),
        [HumanStatus::Done, HumanStatus::Started, HumanStatus::Done]
    );
    assert_eq!(host.removed, vec!["w-clean".to_string()]);
    assert!(
        host.deleted.is_empty(),
        "a failed check never confirms a merge"
    );
}

#[test]
fn a_bulk_row_whose_check_was_offline_keeps_its_branch_on_y() {
    let mut board = marked_board("offline-check");
    let mut host = host();
    host.cached_merged = true;
    press(&mut board, BoardIntent::Complete, &mut host);
    for check in host.checks.values() {
        check.complete(MergeVerdict {
            unreachable_remote: Some("origin".into()),
            branch_merged: true,
            base_available: true,
            warning: Some("fetch failed: offline; merged status not confirmed".into()),
            confirmed: true,
        });
    }
    tick(&mut board, &mut host);
    assert!(!board.model.cleanup_prompt().unwrap().checking());
    press(&mut board, BoardIntent::ConfirmCleanup, &mut host);
    assert_eq!(
        statuses(&board),
        [HumanStatus::Done, HumanStatus::Started, HumanStatus::Done]
    );
    assert_eq!(host.removed, vec!["w-clean".to_string()]);
    assert!(
        host.deleted.is_empty(),
        "an unreachable remote never confirms a merge"
    );
}

#[test]
fn a_queued_bulk_y_waits_for_every_check_and_keeps_unconfirmed_branches_at_its_bound() {
    let mut board = marked_board("queued");
    let mut host = host();
    host.cached_merged = true;
    press(&mut board, BoardIntent::Complete, &mut host);
    let pressed = Instant::now();
    press(&mut board, BoardIntent::ConfirmCleanup, &mut host);
    // No check ever lands here: a `y` that waited for them would block until their bound.
    // Half that bound still catches it, with seconds to spare for a loaded runner's save.
    assert!(pressed.elapsed() < crate::dispatch::MERGE_CHECK_TIMEOUT / 2);
    // The set is done at once (but for the dirty row); only the worker waits for checks.
    assert_eq!(
        disk_statuses(&board),
        [HumanStatus::Done, HumanStatus::Started, HumanStatus::Done]
    );
    tick(&mut board, &mut host);
    assert!(
        !board.model.cleanup_run().unwrap().started,
        "no verdict yet"
    );
    board.model.cleanup_run_mut().unwrap().start_deadline = Instant::now();
    tick(&mut board, &mut host);
    assert_eq!(host.removed, vec!["w-clean".to_string()]);
    assert!(
        host.deleted.is_empty(),
        "cached refs say merged, but no check confirmed it"
    );
}

#[test]
fn a_set_whose_only_dispatches_lost_their_worktrees_converges_without_a_card() {
    let mut board = marked_board("missing");
    let mut host = host();
    host.missing = HashSet::from([
        "/tmp/tsk-bulk-clean".to_string(),
        "/tmp/tsk-bulk-dirty".to_string(),
    ]);
    press(&mut board, BoardIntent::Complete, &mut host);
    assert!(board.model.cleanup_prompt().is_none());
    assert!(statuses(&board)
        .iter()
        .all(|status| *status == HumanStatus::Done));
    assert!(cleaned(&board, 0) && cleaned(&board, 1));
    let disk = board.store.load().expect("load");
    assert!(matches!(
        disk.last_undo(),
        Some(UndoEntry::Batch { entries }) if entries.len() == 3
    ));
    // In target order, which tasks created in the same instant may break either way.
    let mut closed = host.closed.clone();
    closed.sort();
    assert_eq!(
        closed,
        ["w-clean", "w-dirty"],
        "each gone worktree's own workspace closes"
    );
    assert_eq!(
        board.model.message(),
        Some("done 3 · 2 worktrees already gone · 2 workspaces closed")
    );
}

/// The single cursor task: unmarked, selected on the board.
fn cursor_on_clean(board: &mut Board) {
    board.model.clear_marks();
    let index = board
        .model
        .visible_ids()
        .iter()
        .position(|visible| *visible == board.ids[0])
        .expect("visible");
    apply_intent(
        &mut board.domain,
        &mut board.model,
        BoardIntent::SelectIndex(index),
        None,
    )
    .expect("select");
}

/// T234: `ctrl+d` on a task whose worktree was deleted by hand closes the Herdr workspace
/// the dispatch opened, once the completion is saved; only that workspace, by its id.
#[test]
fn done_on_a_task_whose_worktree_is_gone_closes_its_workspace() {
    let mut board = marked_board("gone-single");
    cursor_on_clean(&mut board);
    let mut host = host();
    host.missing = HashSet::from(["/tmp/tsk-bulk-clean".to_string()]);
    press(&mut board, BoardIntent::Complete, &mut host);
    assert!(board.model.cleanup_prompt().is_none());
    assert_eq!(host.closed, vec!["w-clean".to_string()]);
    assert!(host.removed.is_empty() && host.deleted.is_empty());
    assert_eq!(
        board.model.message(),
        Some("done T1 · worktree already gone · workspace closed · branch kept")
    );
    let disk = board.store.load().expect("load");
    let task = disk.get(board.ids[0]).unwrap();
    assert_eq!(task.status, HumanStatus::Done);
    assert!(task.dispatch.as_ref().unwrap().cleaned);
}

/// Approving a review whose worktree was deleted by hand reads the store before it records that:
/// one it cannot read leaves the task as it was, here as on disk.
#[test]
fn approving_with_an_unreadable_store_changes_nothing() {
    let mut board = marked_board("gone-unreadable");
    cursor_on_clean(&mut board);
    let id = board.ids[0];
    let before = board.domain.get(id).expect("task").clone();
    let mut host = host();
    host.missing = HashSet::from(["/tmp/tsk-bulk-clean".to_string()]);
    std::fs::write(board.store.state_file(), "{").expect("break the store");
    crate::app::dispatch_flow::start::finish_approval(
        &board.store,
        &mut board.domain,
        &mut board.model,
        &mut SaveRecovery::new(),
        id,
        false,
        HostKind::Herdr,
        &mut host,
        &mut |_| {},
    )
    .expect("the board stays open");
    assert_eq!(board.domain.get(id), Some(&before));
    assert!(host.closed.is_empty(), "its workspace stays");
    assert_eq!(
        board.model.message(),
        Some("can't read the task store: broken JSON at line 1 · nothing changed")
    );
}

/// A workspace already closed is never closed again, and one Herdr refuses to close
/// stays open with the reason on the status row: the task is done either way.
#[test]
fn done_on_a_task_whose_worktree_is_gone_reports_a_workspace_it_could_not_close() {
    let mut board = marked_board("gone-closed");
    cursor_on_clean(&mut board);
    let mut closed = host();
    closed.missing = HashSet::from(["/tmp/tsk-bulk-clean".to_string()]);
    closed.gone_workspaces = HashSet::from(["w-clean".to_string()]);
    press(&mut board, BoardIntent::Complete, &mut closed);
    assert!(closed.closed.is_empty());
    assert_eq!(
        board.model.message(),
        Some("done T1 · worktree already gone · branch kept")
    );

    let mut board = marked_board("gone-refused");
    cursor_on_clean(&mut board);
    let mut refusing = host();
    refusing.missing = HashSet::from(["/tmp/tsk-bulk-clean".to_string()]);
    refusing.close_error = Some("herdr is not running".into());
    press(&mut board, BoardIntent::Complete, &mut refusing);
    assert_eq!(
        board.model.message(),
        Some(
            "done T1 · worktree already gone · branch kept · could not close workspace \
             w-clean: herdr is not running"
        )
    );
    let disk = board.store.load().expect("load");
    assert_eq!(disk.get(board.ids[0]).unwrap().status, HumanStatus::Done);
}

/// On a marked set's card, `y` closes the workspace of a row whose worktree was already
/// gone; `n` keeps everything the dispatches left, that workspace included.
/// A worktree deleted after the card opened is found gone by the worker: its row says
/// whether the workspace closed, and a close Herdr refused is never silent.
#[test]
fn a_card_row_whose_worktree_went_after_the_card_opened_reports_its_workspace() {
    for (close_error, outcome, summary) in [
        (
            None,
            "done · worktree already gone · workspace closed · branch kept",
            "1 workspace closed",
        ),
        (
            Some("herdr is not running"),
            "done · worktree already gone · could not close workspace w-clean: herdr is not \
             running · branch kept",
            // Named past the summary's width, so counted.
            "workspace kept 1",
        ),
    ] {
        let mut board = marked_board("gone-later");
        let mut host = host();
        press(&mut board, BoardIntent::Complete, &mut host);
        host.land_all(true);
        tick(&mut board, &mut host);
        // Deleted by hand while the card was open.
        host.missing = HashSet::from(["/tmp/tsk-bulk-clean".to_string()]);
        host.close_error = close_error.map(str::to_string);
        press(&mut board, BoardIntent::ConfirmCleanup, &mut host);
        tick(&mut board, &mut host);
        let run = board.model.cleanup_run().expect("run");
        assert!(run.finished());
        let row = run
            .rows
            .iter()
            .find(|row| row.task_id == board.ids[0])
            .expect("T1 row");
        assert_eq!(run.row_outcome(row).as_deref(), Some(outcome));
        let (text, clean) = run.summary();
        assert!(text.contains(summary), "{text}");
        assert!(!clean, "a kept branch (and pane) never expires on its own");
        assert_eq!(
            host.closed,
            if close_error.is_none() {
                vec!["w-clean".to_string()]
            } else {
                Vec::new()
            }
        );
    }
}

#[test]
fn a_marked_set_card_closes_a_gone_worktrees_workspace_only_on_y() {
    for (intent, closed) in [
        (BoardIntent::ConfirmCleanup, vec!["w-clean".to_string()]),
        (BoardIntent::KeepCleanup, Vec::new()),
    ] {
        let mut board = marked_board("gone-card");
        // T2 is clean here, so the card offers `y`.
        let mut host = BulkHost {
            missing: HashSet::from(["/tmp/tsk-bulk-clean".to_string()]),
            ..BulkHost::default()
        };
        press(&mut board, BoardIntent::Complete, &mut host);
        host.land_all(true);
        tick(&mut board, &mut host);
        let options = board
            .model
            .cleanup_prompt()
            .expect("T2 is still live")
            .options()
            .into_iter()
            .map(|option| option.text)
            .collect::<Vec<_>>();
        assert_eq!(
            options
                .iter()
                .filter(|text| text.contains("close T1's agent pane"))
                .count(),
            1,
            "`y` says it closes T1's pane, `n` keeps it: {options:?}"
        );
        // The run stays on the card while T2's removal is held.
        host.hold = true;
        press(&mut board, intent.clone(), &mut host);
        assert_eq!(host.closed, closed, "{intent:?}");
        assert!(cleaned(&board, 0), "{intent:?}");
        if intent == BoardIntent::ConfirmCleanup {
            let run = board.model.cleanup_run().expect("run");
            assert_eq!(
                run.workspaces,
                vec![("T1".to_string(), (WorkspaceCleanup::Removed, None))]
            );
            assert!(
                run.summary()
                    .0
                    .contains("1 already gone · 1 workspace closed"),
                "{}",
                run.summary().0
            );
        }
    }
}

#[test]
fn a_missing_worktree_relaunched_while_the_card_is_open_is_not_marked_cleaned() {
    let mut board = marked_board("relaunched");
    let mut host = host();
    host.missing = HashSet::from(["/tmp/tsk-bulk-clean".to_string()]);
    press(&mut board, BoardIntent::Complete, &mut host);
    let bulk = board.model.cleanup_prompt().unwrap().bulk.clone().unwrap();
    assert_eq!(bulk.missing.len(), 1, "T1 opens as already gone");

    // Another board relaunches T1 before this card is answered: a fresh worktree and a
    // fresh, live dispatch record land on disk.
    let mut other = board.store.load().expect("load");
    let mut relaunched = dispatched("clean");
    relaunched.at = SystemTime::now() + std::time::Duration::from_secs(1);
    other
        .record_dispatch(board.ids[0], relaunched.clone())
        .expect("relaunch");
    board
        .store
        .reload_merge_save(&mut other)
        .expect("save relaunch");
    host.missing.clear();

    press(&mut board, BoardIntent::KeepCleanup, &mut host);
    let record = board
        .domain
        .get(board.ids[0])
        .unwrap()
        .dispatch
        .clone()
        .unwrap();
    assert_eq!(record, relaunched, "the relaunched dispatch stays live");
    assert!(!record.cleaned);
    let disk = board.store.load().expect("load");
    assert!(
        !disk
            .get(board.ids[0])
            .unwrap()
            .dispatch
            .as_ref()
            .unwrap()
            .cleaned
    );
}

#[test]
fn a_bulk_row_relaunched_while_the_card_is_open_is_skipped_not_cleaned() {
    let mut board = marked_board("row-relaunched");
    let mut host = host();
    host.cached_merged = true;
    press(&mut board, BoardIntent::Complete, &mut host);
    host.land_all(true);
    tick(&mut board, &mut host);

    let mut other = board.store.load().expect("load");
    other
        .record_dispatch_cleaned(board.ids[0], crate::domain::CleanupOutcome::Removed)
        .expect("cleaned");
    board
        .store
        .reload_merge_save(&mut other)
        .expect("save cleaned");
    let mut other = board.store.load().expect("load");
    let mut relaunched = dispatched("clean");
    relaunched.session = "w-clean-2".into();
    relaunched.at = SystemTime::now() + std::time::Duration::from_secs(1);
    other
        .record_dispatch(board.ids[0], relaunched.clone())
        .expect("relaunch");
    board.store.reload_merge_save(&mut other).expect("save");

    press(&mut board, BoardIntent::ConfirmCleanup, &mut host);
    assert!(
        host.removed.is_empty() && host.deleted.is_empty(),
        "{:?}",
        host.removed
    );
    let record = board
        .domain
        .get(board.ids[0])
        .unwrap()
        .dispatch
        .clone()
        .unwrap();
    assert_eq!(record, relaunched);
    press(&mut board, BoardIntent::CancelCleanup, &mut host);
    let message = board.model.message().unwrap_or_default().to_string();
    assert!(message.contains("T1 (dispatch changed)"), "{message}");
}

#[test]
fn bulk_done_without_a_live_dispatch_keeps_the_plain_batch() {
    let mut board = marked_board("plain");
    for index in [0, 1] {
        board
            .domain
            .record_dispatch_cleaned(board.ids[index], crate::domain::CleanupOutcome::Removed)
            .expect("cleaned");
    }
    board
        .store
        .reload_merge_save(&mut board.domain)
        .expect("save");
    board.model.sync_from_domain(&board.domain);
    let mut host = host();
    assert_eq!(
        offer_bulk_cleanup_prompt_with_host(
            &mut board.domain,
            &mut board.model,
            HostKind::Herdr,
            &mut host
        )
        .expect("offer"),
        BulkCleanupOffer::None
    );
    press(&mut board, BoardIntent::Complete, &mut host);
    assert!(board.model.cleanup_prompt().is_none());
    assert!(statuses(&board)
        .iter()
        .all(|status| *status == HumanStatus::Done));
}

fn slow_board(label: &str) -> (Board, BulkHost) {
    let mut board = marked_board(label);
    let mut host = BulkHost {
        hold: true,
        ..BulkHost::default()
    };
    press(&mut board, BoardIntent::Complete, &mut host);
    host.land_all(true);
    tick(&mut board, &mut host);
    (board, host)
}

fn disk_statuses(board: &Board) -> Vec<HumanStatus> {
    let disk = board.store.load().expect("load");
    board
        .ids
        .iter()
        .map(|id| disk.get(*id).unwrap().status)
        .collect()
}

/// The card's row state for `board.ids[index]`.
fn row_state(board: &Board, index: usize) -> CleanupRowState {
    board
        .model
        .cleanup_run()
        .expect("run")
        .rows
        .iter()
        .find(|row| row.task_id == board.ids[index])
        .expect("row")
        .state
        .clone()
}

/// The job slot the worker handles `board.ids[index]` in.
fn slot(board: &Board, index: usize) -> usize {
    board
        .model
        .cleanup_run()
        .expect("run")
        .rows
        .iter()
        .find(|row| row.task_id == board.ids[index])
        .and_then(|row| row.slot)
        .expect("worker row")
}

#[test]
fn y_returns_before_any_removal_and_rows_land_through_the_loop() {
    let (mut board, mut host) = slow_board("slow");
    press(&mut board, BoardIntent::ConfirmCleanup, &mut host);
    // The board is interactive again with nothing removed: completion is durable first.
    assert!(host.removed.is_empty());
    assert!(disk_statuses(&board)
        .iter()
        .all(|status| *status == HumanStatus::Done));
    assert!(board.model.cleanup_card_open(), "the card stays to report");
    assert_eq!(row_state(&board, 0), CleanupRowState::Queued);
    assert_eq!(row_state(&board, 1), CleanupRowState::Queued);
    let (first, second) = (slot(&board, 0), slot(&board, 1));
    // Idle frames never wait on the worker.
    tick(&mut board, &mut host);
    tick(&mut board, &mut host);
    host.start(first);
    tick(&mut board, &mut host);
    assert_eq!(row_state(&board, 0), CleanupRowState::Removing);
    host.release(first);
    tick(&mut board, &mut host);
    assert_eq!(row_state(&board, 0), CleanupRowState::cleaned(None));
    assert!(cleaned(&board, 0));
    let disk = board.store.load().expect("load");
    assert!(
        disk.get(board.ids[0])
            .unwrap()
            .dispatch
            .as_ref()
            .unwrap()
            .cleaned,
        "each landed row saves its cleaned marker"
    );
    assert!(!cleaned(&board, 1));
    // Esc hides the card; cleanup continues and the status row reports it.
    press(&mut board, BoardIntent::CancelCleanup, &mut host);
    assert!(!board.model.cleanup_card_open());
    assert!(board.model.cleanup_run().is_some());
    tick(&mut board, &mut host);
    assert_eq!(board.model.message(), Some("cleaning 2 of 2…"));
    host.release(second);
    tick(&mut board, &mut host);
    assert!(board.model.cleanup_run().is_none());
    assert!(cleaned(&board, 1));
    assert_eq!(board.model.message(), Some("done 3 · cleaned 2"));
    assert_eq!(host.removed.len(), 2);
    // Cleaned markers landed after completion, and one undo still puts the set back to
    // the status each left.
    press(&mut board, BoardIntent::Undo, &mut host);
    assert!(statuses(&board)
        .iter()
        .all(|status| *status == HumanStatus::Started));
    assert!(cleaned(&board, 0) && cleaned(&board, 1));
}

/// The cleanup card as painted, one string per screen row.
fn rendered_card(board: &Board) -> String {
    let (width, height) = (120u16, 30u16);
    let mut terminal = ratatui_core::terminal::Terminal::new(
        ratatui_core::backend::TestBackend::new(width, height),
    )
    .expect("terminal");
    terminal
        .draw(|frame| {
            crate::ui::board::draw_board(frame, &board.model);
        })
        .expect("draw card");
    let buffer = terminal.backend().buffer().clone();
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer.cell((x, y)).expect("cell").symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_row_the_worker_kept_says_kept_once_on_the_card() {
    // These refusals carry `kept:` in their CLI wording; the card writes its own lead.
    for (error, reason) in [
        (
            CleanupError::FilesInUse,
            "done · cleanup refused: files in use",
        ),
        (
            CleanupError::PathTooLong,
            "done · cleanup refused: path too long",
        ),
        (
            CleanupError::RemovalTimedOut,
            "done · cleanup refused: removal timed out",
        ),
    ] {
        let (mut board, mut host) = slow_board("kept-once");
        press(&mut board, BoardIntent::ConfirmCleanup, &mut host);
        let (first, second) = (slot(&board, 0), slot(&board, 1));
        let job = host.held.as_ref().expect("held job").0.clone();
        job.finish(first, Err(error));
        host.release(second);
        tick(&mut board, &mut host);
        assert!(board.model.cleanup_card_open(), "a kept row is not missed");
        let card = rendered_card(&board);
        assert!(card.contains(&format!("T1  {reason}")), "{card}");
        assert!(!card.contains("refused: kept"), "{card}");
    }
}

#[test]
fn a_failed_row_never_stops_the_others_and_the_card_shows_why() {
    let mut board = marked_board("fail");
    let mut host = BulkHost {
        fail: HashSet::from(["w-clean".to_string()]),
        ..BulkHost::default()
    };
    press(&mut board, BoardIntent::Complete, &mut host);
    host.land_all(true);
    tick(&mut board, &mut host);
    press(&mut board, BoardIntent::ConfirmCleanup, &mut host);
    assert_eq!(host.removed, vec!["w-dirty".to_string()]);
    assert!(!cleaned(&board, 0) && cleaned(&board, 1));
    let state = row_state(&board, 0);
    assert!(
        matches!(&state, CleanupRowState::Kept { short, full }
            if short == "removal failed" && full.contains("could not remove w-clean")),
        "{state:?}"
    );
    assert!(board.model.cleanup_card_open(), "a kept row is not missed");
    press(&mut board, BoardIntent::CancelCleanup, &mut host);
    assert_eq!(
        board.model.message(),
        Some("done 3 · cleaned 1 · kept T1 (removal failed)")
    );
    // Sticky: still there after the ephemeral window would have passed.
    assert!(board.model.message_is_sticky());
}

#[test]
fn quit_mid_cleanup_waits_for_the_git_and_herdr_steps() {
    let (mut board, mut host) = slow_board("quit");
    press(&mut board, BoardIntent::ConfirmCleanup, &mut host);
    let mut recovery = SaveRecovery::new();
    let quit = handle_board_intent_with_host(
        &board.store,
        &mut board.domain,
        &mut board.model,
        BoardIntent::Quit,
        &mut recovery,
        false,
        HostKind::Herdr,
        &mut host,
        &mut |_| {},
    )
    .expect("quit");
    assert!(!quit, "the board stays up while cleanup finishes");
    assert!(board.model.quitting_after_cleanup());
    assert!(!board.model.cleanup_card_open());
    assert_eq!(board.model.message(), Some("finishing cleanup…"));
    assert!(!board.model.quit_after_cleanup_due());
    let (first, second) = (slot(&board, 0), slot(&board, 1));
    host.release(first);
    tick(&mut board, &mut host);
    assert!(!board.model.quit_after_cleanup_due());
    assert_eq!(board.model.message(), Some("finishing cleanup…"));
    host.release(second);
    tick(&mut board, &mut host);
    assert!(board.model.quit_after_cleanup_due());
    let disk = board.store.load().expect("load");
    assert!(board.ids[..2].iter().all(|id| disk
        .get(*id)
        .unwrap()
        .dispatch
        .as_ref()
        .unwrap()
        .cleaned));
}

#[test]
fn ctrl_d_on_another_dispatch_while_cleanup_runs_is_refused() {
    let (mut board, mut host) = slow_board("busy");
    press(&mut board, BoardIntent::ConfirmCleanup, &mut host);
    press(&mut board, BoardIntent::CancelCleanup, &mut host);
    let id = board
        .domain
        .create(
            "another",
            None,
            TaskScope::Project {
                path: PROJECT.into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    board
        .domain
        .record_dispatch(id, dispatched("another"))
        .expect("dispatch");
    board.model.sync_from_domain(&board.domain);
    assert_eq!(
        super::offer_cleanup_prompt_with_host(
            &mut board.domain,
            &mut board.model,
            id,
            HostKind::Herdr,
            &mut host
        )
        .expect("offer"),
        super::CleanupOffer::Busy
    );
    assert_ne!(board.domain.get(id).unwrap().status, HumanStatus::Done);
}

#[test]
fn a_row_relaunched_after_y_is_skipped_right_before_its_host_work() {
    let (mut board, mut host) = slow_board("rebound");
    press(&mut board, BoardIntent::ConfirmCleanup, &mut host);
    let (clean, dirty) = (slot(&board, 0), slot(&board, 1));
    // Another process relaunches T1 after `y`, before the worker reaches it.
    let mut other = board.store.load().expect("load");
    let mut relaunched = dispatched("clean");
    relaunched.session = "w-clean-2".into();
    relaunched.at = SystemTime::now() + std::time::Duration::from_secs(1);
    other
        .record_dispatch(board.ids[0], relaunched.clone())
        .expect("relaunch");
    board.store.reload_merge_save(&mut other).expect("save");
    // This board relaunches T2 itself; its own domain has the new record.
    let mut again = dispatched("dirty");
    again.at = SystemTime::now() + std::time::Duration::from_secs(1);
    board
        .domain
        .record_dispatch(board.ids[1], again.clone())
        .expect("relaunch here");
    tick(&mut board, &mut host);
    host.release(clean);
    host.release(dirty);
    tick(&mut board, &mut host);
    assert!(
        host.removed.is_empty(),
        "neither relaunch loses its worktree: {:?}",
        host.removed
    );
    assert!(board
        .model
        .cleanup_run()
        .is_some_and(|run| run.rows.iter().all(
            |row| matches!(&row.state, CleanupRowState::Kept { short, .. }
            if short == "dispatch changed")
        )));
    assert!(!cleaned(&board, 1));
}

#[test]
fn hidden_progress_owns_its_status_slot_and_ends_with_the_run() {
    let (mut board, mut host) = slow_board("status");
    press(&mut board, BoardIntent::ConfirmCleanup, &mut host);
    press(&mut board, BoardIntent::CancelCleanup, &mut host);
    tick(&mut board, &mut host);
    assert_eq!(board.model.message(), Some("cleaning 1 of 2…"));
    // Another action's feedback covers it, then gives the slot back.
    board.model.set_message("marked");
    assert_eq!(board.model.message(), Some("marked"));
    board.model.clear_message();
    assert_eq!(board.model.message(), Some("cleaning 1 of 2…"));
    tick(&mut board, &mut host);
    assert_eq!(board.model.message(), Some("cleaning 1 of 2…"));
    let (first, second) = (slot(&board, 0), slot(&board, 1));
    host.release(first);
    host.release(second);
    tick(&mut board, &mut host);
    assert_eq!(board.model.message(), Some("done 3 · cleaned 2"));
    assert!(!board.model.message_is_sticky());
    // When the clean summary goes, the finished run's progress does not come back.
    board.model.clear_message();
    assert_eq!(board.model.message(), None);
}

#[test]
fn ctrl_d_in_the_project_preview_respects_a_cleanup_running_on_the_outer_board() {
    let (mut board, mut host) = slow_board("outer-busy");
    press(&mut board, BoardIntent::ConfirmCleanup, &mut host);
    press(&mut board, BoardIntent::CancelCleanup, &mut host);
    let id = board
        .domain
        .create(
            "another",
            None,
            TaskScope::Project {
                path: PROJECT.into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    board
        .domain
        .record_dispatch(id, dispatched("another"))
        .expect("dispatch");
    board.model.sync_from_domain(&board.domain);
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
    assert_eq!(
        super::offer_cleanup_prompt_with_host(
            &mut board.domain,
            board.model.input_target_mut(),
            id,
            HostKind::Herdr,
            &mut host
        )
        .expect("offer"),
        super::CleanupOffer::Busy
    );
}

fn plain_task(board: &mut Board, title: &str) -> uuid::Uuid {
    let id = board
        .domain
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
    board.model.sync_from_domain(&board.domain);
    id
}

/// Move the cursor to `id` (a second select on the cursor row would open its page).
fn select(board: &mut Board, id: uuid::Uuid) {
    if board.model.selected_id() == Some(id) {
        return;
    }
    let index = board
        .model
        .visible_ids()
        .iter()
        .position(|visible| *visible == id)
        .expect("visible");
    apply_intent(
        &mut board.domain,
        &mut board.model,
        BoardIntent::SelectIndex(index),
        None,
    )
    .expect("select");
}

#[test]
fn ctrl_d_is_refused_for_any_target_while_cleanup_runs() {
    let (mut board, mut host) = slow_board("busy-any");
    press(&mut board, BoardIntent::ConfirmCleanup, &mut host);
    press(&mut board, BoardIntent::CancelCleanup, &mut host);
    // A task with no dispatch at all.
    let plain = plain_task(&mut board, "plain one");
    select(&mut board, plain);
    press(&mut board, BoardIntent::Complete, &mut host);
    assert_eq!(board.model.message(), Some(super::CLEANUP_BUSY));
    assert_ne!(board.domain.get(plain).unwrap().status, HumanStatus::Done);
    // A marked set of ordinary tasks.
    let other = plain_task(&mut board, "plain two");
    if !board.model.mark_mode_active() {
        apply_intent(
            &mut board.domain,
            &mut board.model,
            BoardIntent::ToggleMarkMode,
            None,
        )
        .expect("mark mode");
    }
    for id in [plain, other] {
        select(&mut board, id);
        apply_intent(
            &mut board.domain,
            &mut board.model,
            BoardIntent::MarkToggle,
            None,
        )
        .expect("mark");
    }
    assert!(board.model.bulk_verb_active());
    press(&mut board, BoardIntent::Complete, &mut host);
    assert_eq!(board.model.message(), Some(super::CLEANUP_BUSY));
    let disk = board.store.load().expect("load");
    assert!([plain, other].iter().all(|id| disk
        .get(*id)
        .is_none_or(|task| task.status != HumanStatus::Done)));
    assert!(
        board.model.bulk_verb_active(),
        "the marks wait with the refusal"
    );
}

#[test]
fn a_finished_cleanup_clears_its_busy_refusal_with_the_summary() {
    let (mut board, mut host) = slow_board("busy-cleared");
    press(&mut board, BoardIntent::ConfirmCleanup, &mut host);
    press(&mut board, BoardIntent::CancelCleanup, &mut host);
    press(&mut board, BoardIntent::Complete, &mut host);
    assert_eq!(board.model.message(), Some(super::CLEANUP_BUSY));
    let (first, second) = (slot(&board, 0), slot(&board, 1));
    host.release(first);
    host.release(second);
    tick(&mut board, &mut host);
    assert_eq!(board.model.message(), Some("done 3 · cleaned 2"));
    board.model.clear_message();
    assert_eq!(
        board.model.message(),
        None,
        "the obsolete refusal does not come back"
    );
}

fn background(board: &mut Board, host: &mut BulkHost) {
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

#[test]
fn a_marked_set_opens_its_card_once_every_worktree_check_lands() {
    let mut board = marked_board("held-checks");
    let mut host = BulkHost {
        hold_inspections: true,
        ..host()
    };
    press(&mut board, BoardIntent::Complete, &mut host);
    assert!(board.model.cleanup_prompt().is_none());
    assert_eq!(board.model.message(), Some("checking 2 worktrees…"));
    assert!(board.model.bulk_verb_active(), "the set stays marked");
    assert_eq!(statuses(&board), vec![HumanStatus::Started; 3]);
    background(&mut board, &mut host);
    assert!(board.model.cleanup_prompt().is_none());
    host.land_inspections();
    background(&mut board, &mut host);
    let card = board.model.cleanup_prompt().expect("the card opens");
    assert_eq!(card.rows.len(), 2);
    assert_eq!(board.model.marked_ids().len(), 3, "the set stays marked");
    assert_eq!(board.model.message(), None);
    assert_eq!(statuses(&board), vec![HumanStatus::Started; 3]);
}

#[test]
fn a_marked_set_changed_while_its_worktrees_are_checked_opens_nothing() {
    let mut board = marked_board("held-remark");
    let mut host = BulkHost {
        hold_inspections: true,
        ..host()
    };
    press(&mut board, BoardIntent::Complete, &mut host);
    apply_intent(
        &mut board.domain,
        &mut board.model,
        BoardIntent::MarkToggle,
        None,
    )
    .expect("unmark");
    host.land_inspections();
    background(&mut board, &mut host);
    assert!(board.model.cleanup_prompt().is_none());
    assert_eq!(
        board.model.message(),
        Some("cleanup check dropped · ctrl+d again")
    );
    assert_eq!(statuses(&board), vec![HumanStatus::Started; 3]);
}

/// The workspace may be on a machine that takes minutes to answer. The task is done at once, the board
/// goes on, and only leaving it waits. The line is said again once it is known what became of it.
#[test]
fn a_workspace_that_is_slow_to_close_never_holds_up_the_board() {
    let gone = || HashSet::from(["/tmp/tsk-bulk-clean".to_string()]);
    let approve = |board: &mut Board, host: &mut BulkHost| {
        crate::app::dispatch_flow::start::finish_approval(
            &board.store,
            &mut board.domain,
            &mut board.model,
            &mut SaveRecovery::new(),
            board.ids[0],
            false,
            HostKind::Herdr,
            host,
            &mut |_| {},
        )
        .expect("approved");
    };
    let complete = |board: &mut Board, host: &mut BulkHost| {
        press(board, BoardIntent::Complete, host);
    };
    type Does<'a> = &'a dyn Fn(&mut Board, &mut BulkHost);
    let ways: [(&str, bool, Does, &str, &str); 3] = [
        (
            "done",
            true,
            &complete,
            "done T1 · worktree already gone · branch kept",
            "done T1 · worktree already gone · workspace closed · branch kept",
        ),
        (
            "approved",
            true,
            &approve,
            "done T1 · worktree already gone · branch kept",
            "done T1 · worktree already gone · workspace closed · branch kept",
        ),
        (
            "a marked set",
            false,
            &complete,
            "done 3 · 2 worktrees already gone",
            "done 3 · 2 worktrees already gone · 2 workspaces closed",
        ),
    ];
    for (what, single, does, before, after) in ways {
        let mut board = marked_board("slow-close");
        let mut host = host();
        host.missing = gone();
        if single {
            cursor_on_clean(&mut board);
        } else {
            host.missing.insert("/tmp/tsk-bulk-dirty".into());
        }
        host.hold_closes = true;
        does(&mut board, &mut host);
        assert!(host.closed.is_empty(), "{what}: not on the board's thread");
        assert_eq!(board.model.message(), Some(before), "{what}");
        let disk = board.store.load().expect("load");
        let first = disk.get(board.ids[0]).expect("task");
        assert_eq!(first.status, HumanStatus::Done, "{what}");
        background(&mut board, &mut host);
        assert_eq!(board.model.message(), Some(before), "{what}");
        press(&mut board, BoardIntent::Quit, &mut host);
        assert_eq!(
            board.model.message(),
            Some("a workspace is still being closed · quit when it finishes"),
            "{what}"
        );
        host.land_closes();
        background(&mut board, &mut host);
        assert_eq!(board.model.message(), Some(after), "{what}");
        assert!(!board.model.workspace_closes_running(), "{what}");
    }
}

/// The same for a card, whose run is over only then.
#[test]
fn a_card_waits_for_the_workspaces_of_its_gone_worktrees() {
    let mut board = marked_board("slow-card");
    let mut host = BulkHost {
        missing: HashSet::from(["/tmp/tsk-bulk-clean".to_string()]),
        hold_closes: true,
        ..BulkHost::default()
    };
    press(&mut board, BoardIntent::Complete, &mut host);
    host.land_all(true);
    tick(&mut board, &mut host);
    press(&mut board, BoardIntent::ConfirmCleanup, &mut host);
    tick(&mut board, &mut host);
    assert!(host.closed.is_empty(), "not on the board's thread");
    assert_eq!(host.removed, ["w-dirty"], "the other row goes on");
    let run = board.model.cleanup_run().expect("run");
    assert!(!run.finished() && run.workspaces.is_empty());
    drop(run);
    host.close_error = Some("nobody answers".into());
    host.land_closes();
    tick(&mut board, &mut host);
    let run = board.model.cleanup_run().expect("run");
    assert!(run.finished());
    let why = "could not close workspace w-clean: nobody answers".to_string();
    assert_eq!(
        run.workspaces,
        vec![("T1".to_string(), (WorkspaceCleanup::Kept, Some(why)))]
    );
}

/// A close that leaves a reviewer open has closed the workspace all the same, and one that finds
/// nothing to close kept nothing open.
#[test]
fn a_card_says_that_a_workspace_closed_beside_what_stayed_open() {
    for (panes_gone, says, counts) in [
        (false, "gone · workspace closed ·", "1 workspace closed"),
        (true, "gone · left r1 open", "1 already gone"),
    ] {
        let mut board = marked_board("left-open");
        let mut host = BulkHost {
            missing: HashSet::from(["/tmp/tsk-bulk-clean".to_string()]),
            left_open: Some("left r1 open".into()),
            panes_gone,
            ..BulkHost::default()
        };
        press(&mut board, BoardIntent::Complete, &mut host);
        host.land_all(true);
        tick(&mut board, &mut host);
        press(&mut board, BoardIntent::ConfirmCleanup, &mut host);
        tick(&mut board, &mut host);
        let (summary, clean) = board.model.cleanup_run().expect("run").summary();
        assert!(!clean, "what stayed open is to be seen");
        assert!(summary.ends_with(counts), "{summary}");
        assert!(!summary.contains("workspace kept"), "{summary}");
        let frame = super::merge_cleanup::screen(&board.model);
        assert!(frame.contains(says), "{frame}");
    }
}

/// The tab of an agent in a pane stays open, so the card must not offer to close a tab.
#[test]
fn a_card_calls_a_shared_tabs_pane_a_pane() {
    for (session, says) in [
        ("session:s/window:w", "agent tab"),
        ("session:s/block:b", "agent pane"),
    ] {
        let mut board = marked_board("rex-noun");
        for (id, label) in [(board.ids[0], "clean"), (board.ids[1], "dirty")] {
            let record = Dispatch {
                host: crate::domain::AgentHost::Rex,
                session: session.into(),
                ..dispatched(label)
            };
            board.domain.record_dispatch(id, record).expect("dispatch");
        }
        let mut host = BulkHost {
            missing: HashSet::from(["/tmp/tsk-bulk-clean".to_string()]),
            ..BulkHost::default()
        };
        let (domain, model) = (&mut board.domain, &mut board.model);
        let offer = offer_bulk_cleanup_prompt_with_host(domain, model, HostKind::Rex, &mut host);
        assert_eq!(offer.expect("offer"), BulkCleanupOffer::Prompted);
        host.land_all(true);
        model.poll_cleanup_check();
        let options = model.cleanup_prompt().expect("card").options();
        let texts: Vec<_> = options.into_iter().map(|option| option.text).collect();
        assert!(
            texts
                .iter()
                .any(|text| text.contains(&format!("close T1's {says}"))),
            "{texts:?}"
        );
    }
}

/// A look at a recorded Rex pane that is gone asks every session, so the card's `y` leaves it to the
/// close, which runs off the event loop.
#[test]
fn a_card_closes_a_rex_pane_of_a_gone_worktree_without_another_look() {
    let mut board = marked_board("rex-pane");
    let rex = |label: &str, session: &str| Dispatch {
        host: crate::domain::AgentHost::Rex,
        session: session.into(),
        ..dispatched(label)
    };
    for (id, record) in [
        (board.ids[0], rex("clean", "session:s/block:b")),
        (board.ids[1], rex("dirty", "session:s/window:w")),
    ] {
        board.domain.record_dispatch(id, record).expect("dispatch");
    }
    let mut host = BulkHost {
        missing: HashSet::from(["/tmp/tsk-bulk-clean".to_string()]),
        ..host()
    };
    let (domain, model) = (&mut board.domain, &mut board.model);
    let offer = offer_bulk_cleanup_prompt_with_host(domain, model, HostKind::Rex, &mut host);
    assert_eq!(offer.expect("offer"), BulkCleanupOffer::Prompted);
    let looked = host.inspections;
    let confirmed = crate::app::cleanup::confirm_cleanup_with_host(
        domain,
        model,
        true,
        HostKind::Rex,
        &mut host,
    )
    .expect("confirm")
    .expect("confirmed");
    assert_eq!(host.inspections, looked);
    let [(identifier, record, 1)] = confirmed.workspaces.as_slice() else {
        panic!("{:?}", confirmed.workspaces);
    };
    assert_eq!(
        (identifier.as_str(), record.session.as_str()),
        ("T1", "session:s/block:b")
    );
    assert!(
        domain
            .get(board.ids[0])
            .unwrap()
            .dispatch
            .as_ref()
            .unwrap()
            .cleaned
    );
}
