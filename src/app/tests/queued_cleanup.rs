use crate::dispatch::HostKind;
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Instant, SystemTime};

use crate::app::cleanup::{
    finish_queued_cleanup_with_host, offer_cleanup_prompt_with_host, CleanupOffer,
};
use crate::app::orchestrator::handle_board_intent_with_host;
use crate::dispatch::{CleanupInspection, CreatedWorktree, DispatchHost, MergeCheck, MergeVerdict};
use crate::domain::{Dispatch, DomainState, HumanStatus, ProvenanceOrigin, TaskScope};
use crate::save_recovery::SaveRecovery;
use crate::store::TaskStore;
use crate::ui::board::{apply_intent, BoardModel, CleanupRowState};
use crate::ui::input::BoardIntent;
use crate::ui::queue::NavTab;

/// The board's cleanup path must never take the fetching inspection: that is the network
/// wait the event loop may not block on.
struct CheckHost {
    check: MergeCheck,
    cached_merged: bool,
    /// Whether a fetch counts as fresh; the snapshot may flip it (a fetch landing mid-read).
    fresh: Rc<Cell<bool>>,
    fetch_lands_during_snapshot: bool,
    removed: usize,
    deleted: usize,
}

impl CheckHost {
    fn new(cached_merged: bool) -> Self {
        Self {
            check: MergeCheck::default(),
            cached_merged,
            fresh: Rc::default(),
            fetch_lands_during_snapshot: false,
            removed: 0,
            deleted: 0,
        }
    }
}

impl DispatchHost for CheckHost {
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
        _: &Dispatch,
        _: HostKind,
    ) -> Result<CleanupInspection, String> {
        if self.fetch_lands_during_snapshot {
            self.fresh.set(true);
        }
        Ok(CleanupInspection {
            unreachable_remote: None,
            worktree_exists: true,
            dirty: false,
            dirty_files: Vec::new(),
            checked_out_elsewhere: false,
            branch_merged: self.cached_merged,
            workspace_exists: true,
            target_matches: true,
            warning: None,
            base_available: true,
        })
    }
    fn begin_merge_check(&mut self, _: &Path, _: &Dispatch) -> Option<MergeCheck> {
        (!self.fresh.get()).then(|| self.check.clone())
    }
    fn remove_host_worktree(&mut self, _: &str) -> Result<(), String> {
        self.removed += 1;
        Ok(())
    }
    fn delete_branch(&mut self, _: &Path, _: &str) -> Result<(), String> {
        self.deleted += 1;
        Ok(())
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

const PROJECT: &str = "/repos/queued";

fn setup(label: &str) -> (std::path::PathBuf, TaskStore, DomainState, uuid::Uuid) {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "tsk-queued-cleanup-{label}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("state dir");
    let store = TaskStore::new(&dir);
    let mut domain = DomainState::new();
    let id = domain
        .create(
            "queued",
            None,
            TaskScope::Project {
                path: PROJECT.into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    domain.set_status(id, HumanStatus::Started).expect("start");
    domain
        .record_dispatch(
            id,
            Dispatch {
                argv: vec!["agent".into()],
                worktree: "/tmp/tsk-queued".into(),
                branch: "tsk/t1-queued".into(),
                base: Some("origin/main".into()),
                base_commit: None,
                base_remote: Some("origin".into()),
                base_ref: Some("refs/remotes/origin/main".into()),
                host: crate::domain::AgentHost::Herdr,
                session: "w1".into(),
                at: SystemTime::now(),
                cleaned: false,
                env: None,
                operation_id: None,
            },
        )
        .expect("dispatch");
    store.reload_merge_save(&mut domain).expect("save");
    (dir, store, domain, id)
}

fn press(
    store: &TaskStore,
    domain: &mut DomainState,
    model: &mut BoardModel,
    intent: BoardIntent,
    host: &mut CheckHost,
) {
    let mut recovery = SaveRecovery::new();
    handle_board_intent_with_host(
        store,
        domain,
        model,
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

/// One iteration of the board loop's cleanup step; nothing else confirms.
fn tick(store: &TaskStore, domain: &mut DomainState, model: &mut BoardModel, host: &mut CheckHost) {
    let mut recovery = SaveRecovery::new();
    finish_queued_cleanup_with_host(store, domain, model, &mut recovery, HostKind::Herdr, host)
        .expect("loop step");
    assert!(!recovery.is_pending());
}

fn verdict(merged: bool) -> MergeVerdict {
    MergeVerdict {
        unreachable_remote: None,
        branch_merged: merged,
        base_available: true,
        warning: None,
        confirmed: true,
    }
}

#[test]
fn y_during_the_merged_check_saves_completion_at_once_and_cleans_when_the_verdict_lands() {
    let (dir, store, mut domain, id) = setup("lands");
    let mut model = BoardModel::from_domain(&domain, None);
    let mut host = CheckHost::new(false);
    assert_eq!(
        offer_cleanup_prompt_with_host(&mut domain, &mut model, id, HostKind::Herdr, &mut host)
            .expect("offer"),
        CleanupOffer::Prompted
    );
    let pressed = Instant::now();
    press(
        &store,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmCleanup,
        &mut host,
    );
    assert!(pressed.elapsed() < std::time::Duration::from_millis(500));
    // Completion never waits on the network: it is durable before the check lands.
    assert_eq!(domain.get(id).unwrap().status, HumanStatus::Done);
    let disk = store.load().expect("load");
    assert_eq!(disk.get(id).unwrap().status, HumanStatus::Done);
    assert_eq!(
        model.cleanup_run().unwrap().rows[0].state,
        CleanupRowState::Checking
    );
    // A second y on the confirmed card changes nothing.
    press(
        &store,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmCleanup,
        &mut host,
    );
    tick(&store, &mut domain, &mut model, &mut host);
    assert!(!model.cleanup_run().unwrap().started, "no verdict yet");
    assert_eq!(host.removed, 0);

    host.check.complete(verdict(true));
    host.cached_merged = true; // the refs the check fetched
    tick(&store, &mut domain, &mut model, &mut host);
    assert!(model.cleanup_prompt().is_none());
    assert!(model.cleanup_run().is_none());
    assert_eq!((host.removed, host.deleted), (1, 1));
    assert_eq!(model.message(), Some("done T1 · cleaned"));
    std::fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn a_check_that_never_lands_starts_the_cleanup_at_its_bound_keeping_the_branch() {
    let (dir, store, mut domain, id) = setup("bound");
    let mut model = BoardModel::from_domain(&domain, None);
    let mut host = CheckHost::new(true);
    offer_cleanup_prompt_with_host(&mut domain, &mut model, id, HostKind::Herdr, &mut host)
        .expect("offer");
    press(
        &store,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmCleanup,
        &mut host,
    );
    tick(&store, &mut domain, &mut model, &mut host);
    assert_eq!(host.removed, 0);
    model.cleanup_run_mut().unwrap().start_deadline = Instant::now();
    tick(&store, &mut domain, &mut model, &mut host);
    assert_eq!(domain.get(id).unwrap().status, HumanStatus::Done);
    assert_eq!(host.removed, 1, "the clean worktree is still removed");
    assert_eq!(
        host.deleted, 0,
        "cached ancestry says merged, but no check confirmed it"
    );
    // A kept branch is not missed: the card stays on its outcome until Esc.
    assert!(model.cleanup_run().is_some_and(|run| run.finished()));
    press(
        &store,
        &mut domain,
        &mut model,
        BoardIntent::CancelCleanup,
        &mut host,
    );
    assert!(model
        .message()
        .is_some_and(|message| message.contains("branch kept (merge unconfirmed)")));
    std::fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn esc_after_y_hides_the_card_keeps_the_completion_and_cleans_when_the_verdict_lands() {
    let (dir, store, mut domain, id) = setup("cancel");
    let mut model = BoardModel::from_domain(&domain, None);
    let mut host = CheckHost::new(true);
    offer_cleanup_prompt_with_host(&mut domain, &mut model, id, HostKind::Herdr, &mut host)
        .expect("offer");
    press(
        &store,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmCleanup,
        &mut host,
    );
    press(
        &store,
        &mut domain,
        &mut model,
        BoardIntent::CancelCleanup,
        &mut host,
    );
    assert!(model.cleanup_prompt().is_none());
    assert_eq!(domain.get(id).unwrap().status, HumanStatus::Done);
    tick(&store, &mut domain, &mut model, &mut host);
    assert_eq!(model.message(), Some("cleanup waits for merge checks…"));
    host.check.complete(verdict(true));
    tick(&store, &mut domain, &mut model, &mut host);
    assert_eq!((host.removed, host.deleted), (1, 1));
    assert!(domain.get(id).unwrap().dispatch.as_ref().unwrap().cleaned);
    assert_eq!(model.message(), Some("done T1 · cleaned"));
    std::fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn y_in_the_focused_project_preview_is_finished_by_the_outer_loop() {
    let (dir, store, mut domain, id) = setup("preview");
    let mut model = BoardModel::from_domain(&domain, None);
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Projects),
        None,
    )
    .expect("projects overview");
    for _ in 0..2 {
        apply_intent(&mut domain, &mut model, BoardIntent::StageRight, None).expect("stage right");
    }
    assert!(model.project_right_seat_focused());
    let mut host = CheckHost::new(false);
    assert_eq!(
        offer_cleanup_prompt_with_host(
            &mut domain,
            model.input_target_mut(),
            id,
            HostKind::Herdr,
            &mut host
        )
        .expect("offer"),
        CleanupOffer::Prompted
    );
    press(
        &store,
        &mut domain,
        model.input_target_mut(),
        BoardIntent::ConfirmCleanup,
        &mut host,
    );
    assert!(
        model.cleanup_prompt().is_none(),
        "the card lives in the preview"
    );
    assert_eq!(domain.get(id).unwrap().status, HumanStatus::Done);
    tick(&store, &mut domain, &mut model, &mut host);
    assert!(model.input_target_mut().cleanup_card_open());

    host.check.complete(verdict(true));
    host.cached_merged = true;
    tick(&store, &mut domain, &mut model, &mut host);
    assert!(model.input_target_mut().cleanup_prompt().is_none());
    assert_eq!((host.removed, host.deleted), (1, 1));
    std::fs::remove_dir_all(dir).expect("cleanup");
}

fn focus_project_preview(domain: &mut DomainState, model: &mut BoardModel) {
    apply_intent(
        domain,
        model,
        BoardIntent::SelectNavTab(NavTab::Projects),
        None,
    )
    .expect("projects overview");
    for _ in 0..2 {
        apply_intent(domain, model, BoardIntent::StageRight, None).expect("stage right");
    }
    assert!(model.project_right_seat_focused());
}

#[test]
fn a_cleanup_confirmed_in_the_project_preview_outlives_dropping_and_rebinding_it() {
    let (dir, store, mut domain, id) = setup("preview-drop");
    let mut model = BoardModel::from_domain(&domain, None);
    focus_project_preview(&mut domain, &mut model);
    let mut host = CheckHost::new(false);
    offer_cleanup_prompt_with_host(
        &mut domain,
        model.input_target_mut(),
        id,
        HostKind::Herdr,
        &mut host,
    )
    .expect("offer");
    press(
        &store,
        &mut domain,
        model.input_target_mut(),
        BoardIntent::ConfirmCleanup,
        &mut host,
    );
    press(
        &store,
        &mut domain,
        model.input_target_mut(),
        BoardIntent::CancelCleanup,
        &mut host,
    );
    // Leave the overview (the preview is dropped), then come back (a new preview binds).
    model.drop_project_preview();
    assert!(model.right_seat().is_none());
    assert!(
        model.cleanup_running(),
        "the run is not the preview's to lose"
    );
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Desk),
        None,
    )
    .expect("tasks");
    focus_project_preview(&mut domain, &mut model);
    assert!(model.input_target_mut().cleanup_running());
    tick(&store, &mut domain, &mut model, &mut host);
    assert_eq!(model.message(), Some("cleanup waits for merge checks…"));

    host.check.complete(verdict(true));
    host.cached_merged = true;
    tick(&store, &mut domain, &mut model, &mut host);
    assert_eq!((host.removed, host.deleted), (1, 1));
    let disk = store.load().expect("load");
    assert!(
        disk.get(id).unwrap().dispatch.as_ref().unwrap().cleaned,
        "the cleaned marker still lands"
    );
    assert!(!model.cleanup_running());
    assert_eq!(model.message(), Some("done T1 · cleaned"));
    std::fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn quit_waits_for_a_cleanup_whose_preview_was_dropped() {
    let (dir, store, mut domain, id) = setup("preview-quit");
    let mut model = BoardModel::from_domain(&domain, None);
    focus_project_preview(&mut domain, &mut model);
    let mut host = CheckHost::new(false);
    offer_cleanup_prompt_with_host(
        &mut domain,
        model.input_target_mut(),
        id,
        HostKind::Herdr,
        &mut host,
    )
    .expect("offer");
    press(
        &store,
        &mut domain,
        model.input_target_mut(),
        BoardIntent::ConfirmCleanup,
        &mut host,
    );
    model.drop_project_preview();
    let mut recovery = SaveRecovery::new();
    let quit = handle_board_intent_with_host(
        &store,
        &mut domain,
        &mut model,
        BoardIntent::Quit,
        &mut recovery,
        false,
        HostKind::Herdr,
        &mut host,
        &mut |_| {},
    )
    .expect("quit");
    assert!(!quit);
    assert!(!model.quit_after_cleanup_due());
    std::fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn a_cleanup_whose_preview_card_parks_reports_and_releases_on_the_visible_board() {
    let (dir, store, mut domain, id) = setup("parked-kept");
    let mut model = BoardModel::from_domain(&domain, None);
    focus_project_preview(&mut domain, &mut model);
    // Cached refs say merged, but the check never lands: the branch will be kept.
    let mut host = CheckHost::new(true);
    offer_cleanup_prompt_with_host(
        &mut domain,
        model.input_target_mut(),
        id,
        HostKind::Herdr,
        &mut host,
    )
    .expect("offer");
    press(
        &store,
        &mut domain,
        model.input_target_mut(),
        BoardIntent::ConfirmCleanup,
        &mut host,
    );
    // The frame narrows: the preview and its card park, unpainted and unreachable.
    super::sync_frame_presentation(ratatui_core::layout::Rect::new(0, 0, 60, 24), &model);
    assert!(!model.project_right_seat_focused());
    tick(&store, &mut domain, &mut model, &mut host);
    assert_eq!(
        model.message(),
        Some("cleanup waits for merge checks…"),
        "progress shows on the visible board"
    );
    model.cleanup_run_mut().unwrap().start_deadline = Instant::now();
    tick(&store, &mut domain, &mut model, &mut host);
    assert_eq!(host.removed, 1);
    assert!(
        !model.cleanup_running(),
        "a finished run never stays busy behind a parked card"
    );
    assert!(model
        .message()
        .is_some_and(|message| message.contains("branch kept (merge unconfirmed)")));
    assert!(model
        .preview_seat_mut()
        .is_some_and(|seat| seat.cleanup_prompt().is_none()));
    std::fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn a_busy_refusal_on_the_outer_board_clears_when_the_preview_closes_the_finished_card() {
    let (dir, store, mut domain, id) = setup("outer-refusal");
    let mut model = BoardModel::from_domain(&domain, None);
    focus_project_preview(&mut domain, &mut model);
    // Cached refs say merged, but the check never lands: the branch is kept, so the
    // finished card stays open until Esc.
    let mut host = CheckHost::new(true);
    offer_cleanup_prompt_with_host(
        &mut domain,
        model.input_target_mut(),
        id,
        HostKind::Herdr,
        &mut host,
    )
    .expect("offer");
    press(
        &store,
        &mut domain,
        model.input_target_mut(),
        BoardIntent::ConfirmCleanup,
        &mut host,
    );
    let narrow = ratatui_core::layout::Rect::new(0, 0, 60, 24);
    let wide = ratatui_core::layout::Rect::new(0, 0, 160, 40);
    super::sync_frame_presentation(narrow, &model);
    assert!(!model.project_right_seat_focused());
    press(
        &store,
        &mut domain,
        &mut model,
        BoardIntent::Complete,
        &mut host,
    );
    assert_eq!(model.message(), Some(super::CLEANUP_BUSY));

    super::sync_frame_presentation(wide, &model);
    assert!(model.project_right_seat_focused());
    model.cleanup_run_mut().unwrap().start_deadline = Instant::now();
    tick(&store, &mut domain, &mut model, &mut host);
    assert!(model.cleanup_run().is_some_and(|run| run.finished()));
    assert!(model.input_target_mut().cleanup_card_open());
    press(
        &store,
        &mut domain,
        model.input_target_mut(),
        BoardIntent::CancelCleanup,
        &mut host,
    );
    tick(&store, &mut domain, &mut model, &mut host);

    super::sync_frame_presentation(narrow, &model);
    assert_ne!(
        model.message(),
        Some(super::CLEANUP_BUSY),
        "the outer board's refusal does not outlive the run"
    );
    std::fs::remove_dir_all(dir).expect("cleanup");
}

/// A preview task-page edit whose save fails, then the frame narrows so the preview parks.
/// Returns the persistent recovery, with the visible board showing it.
#[cfg(unix)]
fn parked_preview_with_a_failed_task_edit(
    dir: &Path,
    store: &TaskStore,
    domain: &mut DomainState,
    model: &mut BoardModel,
) -> SaveRecovery<DomainState> {
    use std::os::unix::fs::PermissionsExt;
    apply_intent(
        domain,
        model,
        BoardIntent::SelectNavTab(NavTab::Projects),
        None,
    )
    .expect("projects overview");
    for _ in 0..2 {
        apply_intent(domain, model, BoardIntent::StageRight, None).expect("stage right");
    }
    assert!(model.project_right_seat_focused());
    let seat = model.input_target_mut();
    apply_intent(domain, seat, BoardIntent::OpenTaskPage, None).expect("task page");
    apply_intent(domain, seat, BoardIntent::BeginEditTitle, None).expect("edit title");
    apply_intent(
        domain,
        seat,
        BoardIntent::EditInsertText(" edited".into()),
        None,
    )
    .expect("type");
    let mut recovery = SaveRecovery::new();
    let mut host = CheckHost::new(false);
    let permissions = std::fs::Permissions::from_mode;
    std::fs::set_permissions(dir, permissions(0o555)).expect("read-only state dir");
    let saved = handle_board_intent_with_host(
        store,
        domain,
        model.input_target_mut(),
        BoardIntent::ConfirmEdit,
        &mut recovery,
        false,
        HostKind::Herdr,
        &mut host,
        &mut |_| {},
    );
    std::fs::set_permissions(dir, permissions(0o755)).expect("writable again");
    saved.expect("confirm");
    assert!(recovery.is_pending(), "the preview's save failed");
    let seat = model.right_seat().expect("seat");
    assert!(seat.owns_save_recovery() && seat.task_edit_save_held());

    super::sync_frame_presentation(ratatui_core::layout::Rect::new(0, 0, 60, 24), model);
    assert!(!model.project_right_seat_focused());
    finish_queued_cleanup_with_host(
        store,
        domain,
        model,
        &mut recovery,
        HostKind::Herdr,
        &mut host,
    )
    .expect("loop step");
    assert_eq!(
        model.input_mode(),
        crate::ui::board::BoardInputMode::SaveRecovery
    );
    recovery
}

/// Answer from the visible board through the event loop's own dispatch boundary.
#[cfg(unix)]
fn answer_recovery(
    store: &TaskStore,
    domain: &mut DomainState,
    model: &mut BoardModel,
    recovery: &mut SaveRecovery<DomainState>,
    intent: BoardIntent,
) {
    super::dispatch_board_intent(
        store,
        domain,
        model,
        super::BoardDispatchRoute {
            area: ratatui_core::layout::Rect::new(0, 0, 60, 24),
            target: super::BoardIntentTarget::Focused,
        },
        intent,
        recovery,
        false,
    )
    .expect("answer");
    let mut host = CheckHost::new(false);
    finish_queued_cleanup_with_host(store, domain, model, recovery, HostKind::Herdr, &mut host)
        .expect("loop step");
}

#[cfg(unix)]
#[test]
fn cancel_on_the_visible_board_unwinds_a_parked_previews_failed_task_edit() {
    let (dir, store, mut domain, id) = setup("parked-cancel");
    let mut model = BoardModel::from_domain(&domain, None);
    let mut recovery =
        parked_preview_with_a_failed_task_edit(&dir, &store, &mut domain, &mut model);
    answer_recovery(
        &store,
        &mut domain,
        &mut model,
        &mut recovery,
        BoardIntent::CancelSave,
    );
    assert!(!recovery.is_pending());
    assert_eq!(model.input_mode(), crate::ui::board::BoardInputMode::Normal);
    assert_eq!(model.message(), Some("save cancelled"));
    let seat = model.right_seat().expect("seat");
    assert!(!seat.task_edit_save_held(), "the hold is released");
    assert!(!seat.owns_save_recovery() && !seat.shows_save_recovery_proxy());
    assert_eq!(
        seat.task_form_title(),
        Some("queued"),
        "the cancelled draft is gone"
    );
    assert_eq!(store.load().unwrap().get(id).unwrap().title, "queued");
    std::fs::remove_dir_all(dir).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn retry_on_the_visible_board_lands_and_releases_a_parked_previews_failed_task_edit() {
    let (dir, store, mut domain, id) = setup("parked-retry");
    let mut model = BoardModel::from_domain(&domain, None);
    let mut recovery =
        parked_preview_with_a_failed_task_edit(&dir, &store, &mut domain, &mut model);
    answer_recovery(
        &store,
        &mut domain,
        &mut model,
        &mut recovery,
        BoardIntent::RetrySave,
    );
    assert!(!recovery.is_pending());
    assert_eq!(model.input_mode(), crate::ui::board::BoardInputMode::Normal);
    assert_eq!(
        store.load().unwrap().get(id).unwrap().title,
        "queued edited"
    );
    let seat = model.right_seat().expect("seat");
    assert!(!seat.task_edit_save_held(), "the hold is released");
    assert!(!seat.owns_save_recovery() && !seat.shows_save_recovery_proxy());
    assert_eq!(seat.task_form_title(), Some("queued edited"));
    std::fs::remove_dir_all(dir).expect("cleanup");
}

/// The outer board's save failed while the pane was narrow, then the pane widened so the
/// focused preview shows a proxy of the banner. Answer from that preview's palette.
fn palette_answer_reaches_the_outer_owner(answer: BoardIntent, expected: &str) {
    let (dir, store, mut domain, _id) = setup("palette-recovery");
    let mut model = BoardModel::from_domain(&domain, None);
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Projects),
        None,
    )
    .expect("projects overview");
    for _ in 0..2 {
        apply_intent(&mut domain, &mut model, BoardIntent::StageRight, None).expect("stage right");
    }
    let narrow = ratatui_core::layout::Rect::new(0, 0, 60, 24);
    let wide = ratatui_core::layout::Rect::new(0, 0, 160, 40);
    super::sync_frame_presentation(narrow, &model);
    assert!(!model.project_right_seat_focused());
    let mut recovery = SaveRecovery::new();
    recovery.fail(domain.clone(), domain.clone(), "disk full");
    model.begin_save_recovery("disk full");
    assert!(model.owns_save_recovery());

    super::sync_frame_presentation(wide, &model);
    assert!(model.project_right_seat_focused());
    let mut host = CheckHost::new(false);
    finish_queued_cleanup_with_host(
        &store,
        &mut domain,
        &mut model,
        &mut recovery,
        HostKind::Herdr,
        &mut host,
    )
    .expect("loop step");
    assert!(model.right_seat().unwrap().shows_save_recovery_proxy());

    let seat = model.input_target_mut();
    apply_intent(&mut domain, seat, BoardIntent::OpenCommandPalette, None).expect("palette");
    let index = seat
        .visible_commands()
        .iter()
        .position(|command| command.intent == answer)
        .expect("recovery command offered");
    let intent = if answer == BoardIntent::RetrySave {
        for _ in 0..index {
            apply_intent(&mut domain, seat, BoardIntent::CommandNext, None).expect("move");
        }
        BoardIntent::ConfirmCommand
    } else {
        BoardIntent::SelectCommand(index)
    };
    super::dispatch_board_intent(
        &store,
        &mut domain,
        &mut model,
        super::BoardDispatchRoute {
            area: wide,
            target: super::BoardIntentTarget::Focused,
        },
        intent,
        &mut recovery,
        false,
    )
    .expect("answer");
    assert!(!recovery.is_pending());
    assert!(
        !model.owns_save_recovery(),
        "the outer owner is resolved, not left for a stale-banner sweep"
    );
    assert_eq!(model.message(), Some(expected));
    assert!(!model.right_seat().unwrap().shows_save_recovery_proxy());
    std::fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn palette_retry_on_a_focused_proxy_resolves_the_outer_owner() {
    palette_answer_reaches_the_outer_owner(BoardIntent::RetrySave, "saved");
}

#[test]
fn palette_cancel_on_a_focused_proxy_resolves_the_outer_owner() {
    palette_answer_reaches_the_outer_owner(BoardIntent::CancelSave, "save cancelled");
}

#[test]
fn a_check_that_failed_keeps_the_branch_even_when_cached_refs_later_read_merged() {
    let (dir, store, mut domain, id) = setup("failed-check");
    let mut model = BoardModel::from_domain(&domain, None);
    let mut host = CheckHost::new(false);
    offer_cleanup_prompt_with_host(&mut domain, &mut model, id, HostKind::Herdr, &mut host)
        .expect("offer");
    // The ancestry query timed out: the check lands, but it confirmed nothing.
    host.check.complete(MergeVerdict {
        unreachable_remote: None,
        branch_merged: false,
        base_available: false,
        warning: Some("ancestry check timed out".into()),
        confirmed: false,
    });
    tick(&store, &mut domain, &mut model, &mut host);
    assert!(!model.cleanup_prompt().unwrap().checking());
    // The transient failure clears: the refs on disk now read as merged.
    host.cached_merged = true;
    press(
        &store,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmCleanup,
        &mut host,
    );
    assert_eq!(domain.get(id).unwrap().status, HumanStatus::Done);
    assert_eq!((host.removed, host.deleted), (1, 0), "branch kept");
    std::fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn an_offline_check_keeps_the_branch_although_cached_refs_read_merged() {
    let (dir, store, mut domain, id) = setup("offline-check");
    let mut model = BoardModel::from_domain(&domain, None);
    let mut host = CheckHost::new(true);
    offer_cleanup_prompt_with_host(&mut domain, &mut model, id, HostKind::Herdr, &mut host)
        .expect("offer");
    // The fetch failed: the refs on disk read as merged, but the remote may have been
    // force-pushed since.
    host.check.complete(MergeVerdict {
        unreachable_remote: Some("origin".into()),
        branch_merged: true,
        base_available: true,
        warning: Some("fetch failed: offline; merged status not confirmed".into()),
        confirmed: true,
    });
    tick(&store, &mut domain, &mut model, &mut host);
    let row = &model.cleanup_prompt().unwrap().rows[0];
    assert!(!row.checking() && !row.branch_deletable());
    assert_eq!(row.cleanup_refs(), crate::dispatch::CleanupRefs::Offline);
    press(
        &store,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmCleanup,
        &mut host,
    );
    assert_eq!(domain.get(id).unwrap().status, HumanStatus::Done);
    assert_eq!((host.removed, host.deleted), (1, 0), "branch kept");
    press(
        &store,
        &mut domain,
        &mut model,
        BoardIntent::CancelCleanup,
        &mut host,
    );
    assert!(model
        .message()
        .is_some_and(|message| message.contains("branch kept (offline)")));
    std::fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn y_on_a_card_whose_dispatch_was_relaunched_meanwhile_leaves_the_new_one_alone() {
    let (dir, store, mut domain, id) = setup("relaunched");
    let mut model = BoardModel::from_domain(&domain, None);
    let mut host = CheckHost::new(true);
    offer_cleanup_prompt_with_host(&mut domain, &mut model, id, HostKind::Herdr, &mut host)
        .expect("offer");
    host.check.complete(verdict(true));
    tick(&store, &mut domain, &mut model, &mut host);

    // The CLI cleans and relaunches the task while the card is open.
    let mut other = store.load().expect("load");
    other
        .record_dispatch_cleaned(id, crate::domain::CleanupOutcome::Removed)
        .expect("cleaned");
    store.reload_merge_save(&mut other).expect("save cleaned");
    let mut other = store.load().expect("load");
    let mut relaunched = other.get(id).unwrap().dispatch.clone().unwrap();
    relaunched.cleaned = false;
    relaunched.session = "w2".into();
    relaunched.at = SystemTime::now() + std::time::Duration::from_secs(1);
    other
        .record_dispatch(id, relaunched.clone())
        .expect("relaunch");
    store.reload_merge_save(&mut other).expect("save");

    press(
        &store,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmCleanup,
        &mut host,
    );
    assert_eq!(
        (host.removed, host.deleted),
        (0, 0),
        "the new launch is untouched"
    );
    assert_eq!(domain.get(id).unwrap().dispatch.as_ref(), Some(&relaunched));
    press(
        &store,
        &mut domain,
        &mut model,
        BoardIntent::CancelCleanup,
        &mut host,
    );
    assert!(model
        .message()
        .is_some_and(|message| message.contains("kept (dispatch changed)")));
    std::fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn a_queued_y_in_a_preview_parked_by_a_narrowing_frame_still_finishes_on_time() {
    let (dir, store, mut domain, id) = setup("parked");
    let mut model = BoardModel::from_domain(&domain, None);
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Projects),
        None,
    )
    .expect("projects overview");
    for _ in 0..2 {
        apply_intent(&mut domain, &mut model, BoardIntent::StageRight, None).expect("stage right");
    }
    assert!(model.project_right_seat_focused());
    let mut host = CheckHost::new(false);
    offer_cleanup_prompt_with_host(
        &mut domain,
        model.input_target_mut(),
        id,
        HostKind::Herdr,
        &mut host,
    )
    .expect("offer");
    press(
        &store,
        &mut domain,
        model.input_target_mut(),
        BoardIntent::ConfirmCleanup,
        &mut host,
    );
    // The terminal narrows before the check lands: the preview parks and input returns
    // to the outer index, but the queued `y` still belongs to the preview's card.
    super::sync_frame_presentation(ratatui_core::layout::Rect::new(0, 0, 60, 24), &model);
    assert!(!model.project_right_seat_focused());
    host.check.complete(verdict(true));
    host.cached_merged = true;
    tick(&store, &mut domain, &mut model, &mut host);
    assert_eq!(domain.get(id).unwrap().status, HumanStatus::Done);
    assert_eq!((host.removed, host.deleted), (1, 1));
    assert!(model
        .preview_seat_mut()
        .is_none_or(|seat| seat.cleanup_prompt().is_none()));
    assert!(
        model
            .message()
            .is_some_and(|message| message.starts_with("done T")),
        "the outcome shows on the visible board: {:?}",
        model.message()
    );
    std::fs::remove_dir_all(dir).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn a_parked_preview_whose_queued_cleanup_fails_to_save_shows_recovery_on_the_visible_board() {
    use crate::ui::board::BoardInputMode;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::os::unix::fs::PermissionsExt;
    let (dir, store, mut domain, id) = setup("parked-save");
    let mut model = BoardModel::from_domain(&domain, None);
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Projects),
        None,
    )
    .expect("projects overview");
    for _ in 0..2 {
        apply_intent(&mut domain, &mut model, BoardIntent::StageRight, None).expect("stage right");
    }
    let mut host = CheckHost::new(false);
    offer_cleanup_prompt_with_host(
        &mut domain,
        model.input_target_mut(),
        id,
        HostKind::Herdr,
        &mut host,
    )
    .expect("offer");
    press(
        &store,
        &mut domain,
        model.input_target_mut(),
        BoardIntent::ConfirmCleanup,
        &mut host,
    );
    super::sync_frame_presentation(ratatui_core::layout::Rect::new(0, 0, 60, 24), &model);
    assert!(!model.project_right_seat_focused());

    // The save under the parked preview fails.
    let permissions = |mode| std::fs::Permissions::from_mode(mode);
    std::fs::set_permissions(&dir, permissions(0o555)).expect("read-only state dir");
    host.check.complete(verdict(true));
    host.cached_merged = true;
    let mut recovery = SaveRecovery::new();
    let finished = finish_queued_cleanup_with_host(
        &store,
        &mut domain,
        &mut model,
        &mut recovery,
        HostKind::Herdr,
        &mut host,
    );
    std::fs::set_permissions(&dir, permissions(0o755)).expect("writable again");
    finished.expect("loop step");
    assert!(recovery.is_pending(), "the save failed");
    assert_eq!(model.input_mode(), BoardInputMode::SaveRecovery);
    assert!(model
        .message()
        .is_some_and(|message| message.contains("save failed")));
    assert_eq!(
        super::board_keyboard_intent(
            &model,
            model.input_mode(),
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE)
        ),
        Some(BoardIntent::RetrySave)
    );

    handle_board_intent_with_host(
        &store,
        &mut domain,
        &mut model,
        BoardIntent::RetrySave,
        &mut recovery,
        false,
        HostKind::Herdr,
        &mut host,
        &mut |_| {},
    )
    .expect("retry");
    assert!(!recovery.is_pending());
    finish_queued_cleanup_with_host(
        &store,
        &mut domain,
        &mut model,
        &mut recovery,
        HostKind::Herdr,
        &mut host,
    )
    .expect("loop step");
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    assert!(model
        .right_seat()
        .is_some_and(|seat| seat.popup() != crate::ui::mouse::BoardPopup::SaveRecovery));
    let disk = store.load().expect("load");
    assert_eq!(disk.get(id).unwrap().status, HumanStatus::Done);
    std::fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn a_fetch_landing_during_the_card_snapshot_still_leaves_a_check_to_refresh_it() {
    let (dir, _store, mut domain, id) = setup("interleave");
    let mut model = BoardModel::from_domain(&domain, None);
    let mut host = CheckHost::new(false);
    host.fetch_lands_during_snapshot = true;
    offer_cleanup_prompt_with_host(&mut domain, &mut model, id, HostKind::Herdr, &mut host)
        .expect("offer");
    assert!(
        model.cleanup_prompt().unwrap().checking(),
        "pre-fetch ancestry is never shown as a final verdict"
    );
    std::fs::remove_dir_all(dir).expect("cleanup");
}

/// A host whose card inspections run on their own thread, as the real host's do, and wait
/// for the test to release them. Inspecting on the board thread panics.
#[derive(Clone)]
struct OffThreadHost {
    board: std::thread::ThreadId,
    release: std::sync::Arc<std::sync::Mutex<std::sync::mpsc::Receiver<()>>>,
    workers: std::sync::Arc<std::sync::Mutex<Vec<std::thread::JoinHandle<()>>>>,
}

impl OffThreadHost {
    fn new() -> (Self, std::sync::mpsc::Sender<()>) {
        let (release, wait) = std::sync::mpsc::channel();
        let host = Self {
            board: std::thread::current().id(),
            release: std::sync::Arc::new(std::sync::Mutex::new(wait)),
            workers: std::sync::Arc::default(),
        };
        (host, release)
    }

    /// Let the inspections finish and wait until they landed.
    fn land(&self, release: &std::sync::mpsc::Sender<()>) {
        release.send(()).expect("release");
        for worker in self.workers.lock().unwrap().drain(..) {
            worker.join().expect("inspection thread");
        }
    }
}

impl DispatchHost for OffThreadHost {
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
        panic!("the board must not fetch")
    }
    fn inspect_cleanup_cached(
        &mut self,
        _: &Path,
        _: &Dispatch,
        _: HostKind,
    ) -> Result<CleanupInspection, String> {
        assert_ne!(
            std::thread::current().id(),
            self.board,
            "a card inspection never runs on the board thread"
        );
        let released = self
            .release
            .lock()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(10));
        assert!(released.is_ok(), "the test releases every inspection");
        Ok(CleanupInspection {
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
    fn root_pane(&mut self, _: &str) -> Result<String, crate::dispatch::RootPaneError> {
        Err("not used".into())
    }
    fn run_in_pane(&mut self, _: &str, _: &str) -> Result<(), String> {
        Err("not used".into())
    }
    fn begin_cleanup_inspections(
        &mut self,
        plans: Vec<crate::dispatch::CleanupPlanRow>,
        host_kind: HostKind,
    ) -> crate::dispatch::InspectionBatch {
        let batch = crate::dispatch::InspectionBatch::new(plans.len());
        let (landing, mut host) = (batch.clone(), self.clone());
        let worker = std::thread::spawn(move || {
            for (index, plan) in plans.iter().enumerate() {
                landing.land(
                    index,
                    crate::dispatch::inspect_planned(plan, host_kind, &mut host),
                );
            }
        });
        self.workers.lock().unwrap().push(worker);
        batch
    }
    fn launcher_path(&self, workspace_id: &str) -> Result<PathBuf, String> {
        crate::dispatch::test_launcher_path(workspace_id)
    }
    fn write_launcher(&mut self, workspace_id: &str, _: &str) -> Result<PathBuf, String> {
        self.launcher_path(workspace_id)
    }
}

fn step(
    store: &TaskStore,
    domain: &mut DomainState,
    model: &mut BoardModel,
    host: &mut OffThreadHost,
) {
    let mut recovery = SaveRecovery::new();
    super::board_background_step(
        store,
        domain,
        model,
        &mut recovery,
        HostKind::Herdr,
        host,
        &mut |_| {},
    )
    .expect("loop step");
    assert!(!recovery.is_pending());
}

fn press_off_thread(
    store: &TaskStore,
    domain: &mut DomainState,
    model: &mut BoardModel,
    intent: BoardIntent,
    host: &mut OffThreadHost,
) {
    let mut recovery = SaveRecovery::new();
    handle_board_intent_with_host(
        store,
        domain,
        model,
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

#[test]
fn ctrl_d_checks_the_worktree_off_the_board_thread_and_opens_the_card_when_it_lands() {
    let (dir, store, mut domain, id) = setup("off-thread");
    let mut model = BoardModel::from_domain(&domain, None);
    assert_eq!(model.selected_id(), Some(id));
    let (mut host, release) = OffThreadHost::new();
    // The inspection is held, so `ctrl+d` returning proves the board never waited on it.
    press_off_thread(
        &store,
        &mut domain,
        &mut model,
        BoardIntent::Complete,
        &mut host,
    );
    assert!(model.cleanup_prompt().is_none());
    assert_eq!(model.message(), Some("checking T1's worktree…"));
    assert_eq!(domain.get(id).unwrap().status, HumanStatus::Started);
    // The board keeps painting and handling keys while the check runs.
    step(&store, &mut domain, &mut model, &mut host);
    assert!(model.cleanup_prompt().is_none());
    host.land(&release);
    step(&store, &mut domain, &mut model, &mut host);
    let card = model
        .cleanup_prompt()
        .expect("the card opens once the check lands");
    assert_eq!(card.rows[0].task_id, id);
    assert_eq!(
        model.message(),
        None,
        "the checking line goes with the card"
    );
    assert_eq!(
        store.load().unwrap().get(id).unwrap().status,
        HumanStatus::Started
    );
    std::fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn esc_before_the_check_lands_drops_its_result_and_opens_nothing() {
    let (dir, store, mut domain, id) = setup("esc-check");
    let mut model = BoardModel::from_domain(&domain, None);
    let (mut host, release) = OffThreadHost::new();
    press_off_thread(
        &store,
        &mut domain,
        &mut model,
        BoardIntent::Complete,
        &mut host,
    );
    press_off_thread(
        &store,
        &mut domain,
        &mut model,
        BoardIntent::CloseLayer,
        &mut host,
    );
    assert_eq!(model.message(), Some("cleanup check cancelled"));
    host.land(&release);
    step(&store, &mut domain, &mut model, &mut host);
    assert!(
        model.cleanup_prompt().is_none(),
        "a cancelled check opens no card"
    );
    assert_eq!(model.message(), Some("cleanup check cancelled"));
    assert_eq!(domain.get(id).unwrap().status, HumanStatus::Started);
    assert_eq!(
        store.load().unwrap().get(id).unwrap().status,
        HumanStatus::Started
    );
    std::fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn a_check_that_lands_after_the_cursor_moved_opens_nothing() {
    let (dir, store, mut domain, id) = setup("moved-check");
    let other = domain
        .create(
            "other",
            None,
            TaskScope::Project {
                path: PROJECT.into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    domain
        .set_status(other, HumanStatus::Started)
        .expect("start");
    store.reload_merge_save(&mut domain).expect("save");
    let mut model = BoardModel::from_domain(&domain, None);
    let mut moves = 0;
    while model.selected_id() != Some(id) && moves < 4 {
        apply_intent(&mut domain, &mut model, BoardIntent::SelectNext, None).expect("move");
        moves += 1;
    }
    assert_eq!(model.selected_id(), Some(id));
    let (mut host, release) = OffThreadHost::new();
    press_off_thread(
        &store,
        &mut domain,
        &mut model,
        BoardIntent::Complete,
        &mut host,
    );
    for intent in [BoardIntent::SelectNext, BoardIntent::SelectPrev] {
        if model.selected_id() == Some(id) {
            apply_intent(&mut domain, &mut model, intent, None).expect("move");
        }
    }
    assert_eq!(model.selected_id(), Some(other));
    host.land(&release);
    step(&store, &mut domain, &mut model, &mut host);
    assert!(model.cleanup_prompt().is_none());
    assert_eq!(
        model.message(),
        Some("cleanup check dropped · ctrl+d again")
    );
    assert_eq!(domain.get(id).unwrap().status, HumanStatus::Started);
    std::fs::remove_dir_all(dir).expect("cleanup");
}
