use std::fs;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::app::runtime::{revalidate_board_at, revalidate_board_from_store, StoreWatch};
use crate::domain::{DomainState, ProvenanceOrigin, TaskScope};
use crate::save_recovery::SaveRecovery;
use crate::store::TaskStore;
use crate::ui::board::{apply_intent, BoardInputMode, BoardModel};
use crate::ui::input::BoardIntent;

const THIS_REPO: &str = "/repos/app";

fn temp_store_dir(label: &str) -> std::path::PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("tsk-idle-revalidate-{label}-{nanos}-{seq}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn project_scope() -> TaskScope {
    TaskScope::Project {
        path: THIS_REPO.to_string(),
    }
}

/// The board's own merge-save does not come back as a disk change on the next idle tick:
/// the merge under that save's lock already gave `domain` everything the document holds.
/// Another state's save is still read, even through the board's own store handle.
#[test]
fn idle_tick_skips_the_boards_own_merge_save_but_reads_another_states() {
    let dir = temp_store_dir("own-save");
    let store = TaskStore::new(&dir);
    store.save(&DomainState::new()).unwrap();
    let mut domain = store.load().unwrap();
    let mut model = BoardModel::from_domain(&domain, Some(std::path::PathBuf::from(THIS_REPO)));
    let mut watch = StoreWatch::seeded(&store);
    let save_recovery = SaveRecovery::<DomainState>::new();

    let own = domain
        .create(
            "Saved by this board",
            None,
            project_scope(),
            ProvenanceOrigin::Manual,
            None,
        )
        .unwrap();
    store.reload_merge_save(&mut domain).unwrap();
    let merged =
        revalidate_board_from_store(&store, &mut domain, &mut model, &mut watch, &save_recovery);
    assert!(
        !merged,
        "the board's own save is not a disk change to merge"
    );
    assert!(
        model.visible_ids().contains(&own),
        "the view still shows the saved task"
    );
    let quiet =
        revalidate_board_from_store(&store, &mut domain, &mut model, &mut watch, &save_recovery);
    assert!(!quiet, "the watch caught up with the board's own save");

    let mut other = store.load().unwrap();
    let foreign = other
        .create(
            "Another state",
            None,
            project_scope(),
            ProvenanceOrigin::Manual,
            None,
        )
        .unwrap();
    store.reload_merge_save(&mut other).unwrap();
    let merged =
        revalidate_board_from_store(&store, &mut domain, &mut model, &mut watch, &save_recovery);
    assert!(
        merged,
        "another state's save is a change this board has not seen"
    );
    assert!(domain.get(foreign).is_some());
}

/// an open, idle board picks up a task a *separate* store writer (the standalone
/// quick-capture popup, per the manifest) saved to the same `tsk.json`, with no
/// persisting intent run on this board at all.
#[test]
fn idle_tick_revalidates_task_written_by_a_separate_store_writer() {
    let dir = temp_store_dir("quick-capture");
    let store = TaskStore::new(&dir);
    store.save(&DomainState::new()).unwrap();

    let mut domain = store.load().unwrap();
    let mut model = BoardModel::from_domain(&domain, Some(std::path::PathBuf::from(THIS_REPO)));
    let mut watch = StoreWatch::seeded(&store);
    let save_recovery = SaveRecovery::<DomainState>::new();

    // A separate writer (its own TaskStore handle, standing in for the quick-capture
    // popup process) saves a new task to the same on-disk document.
    let writer_store = TaskStore::new(&dir);
    let mut writer_domain = writer_store.load().unwrap();
    let captured_id = writer_domain
        .create(
            "Quick capture from another pane",
            None,
            project_scope(),
            ProvenanceOrigin::Capture,
            None,
        )
        .unwrap();
    writer_store.save(&writer_domain).unwrap();

    assert!(
        !model.visible_ids().contains(&captured_id),
        "not visible before the idle tick revalidates"
    );

    let merged =
        revalidate_board_from_store(&store, &mut domain, &mut model, &mut watch, &save_recovery);

    assert!(merged, "idle tick must detect the changed store signature");
    assert!(
        domain.get(captured_id).is_some(),
        "domain must merge the separate writer's task"
    );
    assert!(
        model.visible_ids().contains(&captured_id),
        "model must sync so the quick-capture task renders without a persisting intent"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// A replace whose document has the same byte length, with the mtime forced back to the
/// previous save's tick, must still be detected: the signature carries the inode.
#[cfg(unix)]
#[test]
fn idle_tick_sees_a_replace_that_keeps_mtime_and_length() {
    let dir = temp_store_dir("same-mtime");
    let store = TaskStore::new(&dir);
    let mut domain = DomainState::new();
    let id = domain
        .create(
            "seed",
            None,
            project_scope(),
            ProvenanceOrigin::Manual,
            None,
        )
        .unwrap();
    store.save(&domain).unwrap();

    let mut model = BoardModel::from_domain(&domain, Some(std::path::PathBuf::from(THIS_REPO)));
    let mut watch = StoreWatch::seeded(&store);
    let save_recovery = SaveRecovery::<DomainState>::new();
    let first = store.state_signature().expect("signature after seed save");

    // A separate writer saves a byte-identical document (a rename replace with no
    // content change) and forces the replaced file's mtime back to the seed tick.
    let writer_store = TaskStore::new(&dir);
    let writer_domain = writer_store.load().unwrap();
    writer_store.save(&writer_domain).unwrap();
    let file = std::fs::File::options()
        .write(true)
        .open(store.state_file())
        .unwrap();
    file.set_modified(first.modified).unwrap();
    drop(file);
    let second = store.state_signature().expect("signature after rewrite");
    assert_eq!(first.len, second.len, "same-length documents");
    assert_eq!(first.modified, second.modified, "mtime forced equal");

    let merged =
        revalidate_board_from_store(&store, &mut domain, &mut model, &mut watch, &save_recovery);
    assert!(
        merged,
        "an equal-mtime equal-length replace must still read as changed"
    );
    assert!(
        domain.get(id).is_some(),
        "the merged domain still holds the task"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// The cheap path stays cheap: a second idle tick over an unchanged store must not merge
/// or sync again.
#[test]
fn idle_tick_skips_revalidation_when_store_is_unchanged() {
    let dir = temp_store_dir("unchanged");
    let store = TaskStore::new(&dir);
    store.save(&DomainState::new()).unwrap();

    let mut domain = store.load().unwrap();
    let mut model = BoardModel::from_domain(&domain, None);
    let mut watch = StoreWatch::seeded(&store);
    let save_recovery = SaveRecovery::<DomainState>::new();

    let first =
        revalidate_board_from_store(&store, &mut domain, &mut model, &mut watch, &save_recovery);
    assert!(
        !first,
        "a watch seeded from the just-loaded snapshot must see no change"
    );

    let second =
        revalidate_board_from_store(&store, &mut domain, &mut model, &mut watch, &save_recovery);
    assert!(
        !second,
        "repeated idle ticks over unchanged disk stay no-ops"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// / save recovery: a failed save owns the displayed working state, so the idle tick
/// must not reload disk out from under it even though the store changed.
#[test]
fn idle_tick_skips_revalidation_while_save_recovery_is_pending() {
    let dir = temp_store_dir("save-recovery");
    let store = TaskStore::new(&dir);
    store.save(&DomainState::new()).unwrap();

    let mut domain = store.load().unwrap();
    let mut model = BoardModel::from_domain(&domain, None);
    let mut watch = StoreWatch::seeded(&store);

    let writer_store = TaskStore::new(&dir);
    let mut writer_domain = writer_store.load().unwrap();
    let captured_id = writer_domain
        .create(
            "Quick capture during save recovery",
            None,
            project_scope(),
            ProvenanceOrigin::Capture,
            None,
        )
        .unwrap();
    writer_store.save(&writer_domain).unwrap();

    let mut recovery = SaveRecovery::<DomainState>::new();
    recovery.fail(DomainState::new(), DomainState::new(), "save failed");

    let merged =
        revalidate_board_from_store(&store, &mut domain, &mut model, &mut watch, &recovery);

    assert!(
        !merged,
        "must not reload disk while a failed save owns the working state"
    );
    assert!(domain.get(captured_id).is_none());
    assert!(!model.visible_ids().contains(&captured_id));

    let _ = fs::remove_dir_all(&dir);
}

/// a failed `store.load()` must not burn the changed signature it never got to use --
/// otherwise a single transient read failure leaves the board stale until some *later*
/// write happens to produce yet another distinct signature, which is the exact failure
/// this watch exists to survive. Corrupts `tsk.json` in place (a stand-in for any
/// transient read failure) so `store.load()` errors while the on-disk signature has
/// already changed, then proves the watch still reports that same signature as changed on
/// the next poll (it was never recorded), and that a later, valid write is picked up.
#[test]
fn idle_tick_retries_after_a_failed_load_instead_of_recording_the_burned_signature() {
    let dir = temp_store_dir("failed-load");
    let store = TaskStore::new(&dir);
    store.save(&DomainState::new()).unwrap();

    let mut domain = store.load().unwrap();
    let mut model = BoardModel::from_domain(&domain, Some(std::path::PathBuf::from(THIS_REPO)));
    let mut watch = StoreWatch::seeded(&store);
    let save_recovery = SaveRecovery::<DomainState>::new();

    // Corrupt the document in place: the signature changes (different length), but
    // `store.load()` fails to parse it -- standing in for any transient read failure on
    // an already-changed document.
    let state_file = store.state_file();
    fs::write(&state_file, b"not valid json").unwrap();

    let merged =
        revalidate_board_from_store(&store, &mut domain, &mut model, &mut watch, &save_recovery);
    assert!(
        !merged,
        "a load that fails to parse must not report a merge"
    );

    // The failed load must not have recorded the corrupt signature: the watch still
    // reports the document as changed relative to what it saw at `seeded()`, so the very
    // next tick keeps trying instead of treating the failed read as caught up.
    assert!(
        watch.poll(&store).is_some(),
        "a failed load must not burn the signature it never merged"
    );

    // Repair the document with a valid write; the watch (never having recorded the
    // corrupt signature) must still pick it up.
    let mut repaired = DomainState::new();
    let captured_id = repaired
        .create(
            "Recovered after a transient load failure",
            None,
            project_scope(),
            ProvenanceOrigin::Capture,
            None,
        )
        .unwrap();
    store.save(&repaired).unwrap();

    let merged =
        revalidate_board_from_store(&store, &mut domain, &mut model, &mut watch, &save_recovery);
    assert!(merged, "the repaired document must merge on the next tick");
    assert!(domain.get(captured_id).is_some());
    assert!(model.visible_ids().contains(&captured_id));

    let _ = fs::remove_dir_all(&dir);
}

/// A document that cannot be read is not parsed on every tick: it is tried twice, then every
/// five seconds. Another document, or a key that read the store, is caught up with at once.
#[test]
fn an_unreadable_document_is_tried_again_every_five_seconds() {
    let dir = temp_store_dir("backoff");
    let store = TaskStore::new(&dir);
    store.save(&DomainState::new()).unwrap();
    let mut domain = store.load().unwrap();
    let mut model = BoardModel::from_domain(&domain, None);
    let mut watch = StoreWatch::seeded(&store);
    let recovery = SaveRecovery::<DomainState>::new();
    let good = fs::read(store.state_file()).unwrap();
    let start = Instant::now();
    let mut tick = |model: &mut BoardModel, watch: &mut StoreWatch, ms: u64| {
        let before = crate::store::document_reads();
        let now = start + Duration::from_millis(ms);
        let merged = revalidate_board_at(&store, &mut domain, model, watch, &recovery, now);
        (merged, crate::store::document_reads() - before)
    };

    fs::write(store.state_file(), b"not valid json").unwrap();
    assert_eq!(tick(&mut model, &mut watch, 0), (false, 1));
    assert_eq!(model.message(), None, "one failure may be a writer's");
    assert_eq!(tick(&mut model, &mut watch, 250), (false, 1));
    let line = "can't read the task store: broken JSON at line 1 · nothing changed";
    assert_eq!(model.message(), Some(line));
    for ms in (500..5_250).step_by(250) {
        assert_eq!(tick(&mut model, &mut watch, ms), (false, 0), "{ms} ms");
    }
    assert_eq!(tick(&mut model, &mut watch, 5_250), (false, 1));
    assert_eq!(tick(&mut model, &mut watch, 5_500), (false, 0));

    // Another broken document is another reason to look, and starts over.
    fs::write(store.state_file(), b"not valid json either").unwrap();
    assert_eq!(tick(&mut model, &mut watch, 5_750), (false, 1));
    assert_eq!(tick(&mut model, &mut watch, 6_000), (false, 1));
    assert_eq!(tick(&mut model, &mut watch, 6_250), (false, 0));
    model.set_message("something else");
    assert_eq!(model.message(), Some("something else"));
    model.clear_message();
    assert_eq!(
        model.message(),
        Some(line),
        "it stays until a read succeeds"
    );

    // A key read the store since: nothing holds the next tick back.
    let mut read_by_a_key = watch;
    model.set_store_trouble(None);
    assert_eq!(tick(&mut model, &mut read_by_a_key, 6_500), (false, 1));

    fs::write(store.state_file(), &good).unwrap();
    assert_eq!(tick(&mut model, &mut watch, 6_750), (true, 1));
    assert_eq!(model.message(), None);
    assert_eq!(tick(&mut model, &mut watch, 7_000), (false, 0));
    let _ = fs::remove_dir_all(&dir);
}

/// Taking a file's read permission away changes neither its size nor its time, so the watch
/// alone never notices it coming back. The line on the status row makes the tick look.
#[cfg(unix)]
#[test]
fn a_file_made_readable_again_clears_the_line_though_it_did_not_change() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_store_dir("chmod");
    let store = TaskStore::new(&dir);
    store.save(&DomainState::new()).unwrap();
    let mut domain = store.load().unwrap();
    let mut model = BoardModel::from_domain(&domain, None);
    let mut watch = StoreWatch::seeded(&store);
    let recovery = SaveRecovery::<DomainState>::new();
    let chmod =
        |mode| fs::set_permissions(store.state_file(), fs::Permissions::from_mode(mode)).unwrap();
    let start = Instant::now();
    let mut tick = |model: &mut BoardModel, ms: u64| {
        let now = start + Duration::from_millis(ms);
        revalidate_board_at(&store, &mut domain, model, &mut watch, &recovery, now);
        model.message().is_some()
    };

    chmod(0o000);
    let refused = crate::app::runtime::load_baseline(&store, &DomainState::new(), &mut model);
    assert!(refused.is_none());
    assert!(tick(&mut model, 0) && tick(&mut model, 250));
    chmod(0o600);
    assert!(tick(&mut model, 500), "not before the next try");
    assert!(!tick(&mut model, 5_250));
    let _ = fs::remove_dir_all(&dir);
}

/// Work that lands on the project preview, such as a cleanup check, reads the store for that
/// board alone. The tick picks its warning up, and drops it on both boards once the store reads.
#[test]
fn the_tick_clears_a_warning_only_the_project_preview_holds() {
    let dir = temp_store_dir("preview-warning");
    let store = TaskStore::new(&dir);
    let mut domain = DomainState::new();
    domain
        .create(
            "Alpha",
            None,
            project_scope(),
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("task");
    store.save(&domain).expect("save");
    let mut domain = store.load().expect("load");
    let mut model = BoardModel::from_domain(&domain, None);
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(crate::ui::queue::NavTab::Projects),
        None,
    )
    .expect("projects");
    assert!(model.open_project_preview());

    let good = fs::read(store.state_file()).expect("read");
    fs::write(store.state_file(), "{").expect("tear the store");
    let seat = model.preview_seat_mut().expect("preview");
    assert!(crate::app::runtime::load_baseline(&store, &domain, seat).is_none());
    assert!(seat.store_trouble().is_some());
    fs::write(store.state_file(), good).expect("mend");
    let mut watch = StoreWatch::seeded(&store);

    let recovery = SaveRecovery::<DomainState>::new();
    revalidate_board_from_store(&store, &mut domain, &mut model, &mut watch, &recovery);
    assert_eq!(model.store_trouble(), None);
    let seat = model.preview_seat_mut().expect("preview");
    assert_eq!(seat.store_trouble(), None);
    let _ = fs::remove_dir_all(&dir);
}

/// M-3(i) /: an open **title** edit must not be redirected by the idle merge this
/// call site drives -- the doc above claims it (`sync_from_domain` reanchors selection by
/// id and never touches the edit binding), and `tests/edit_target_binding.rs` already
/// pins the identical merge+reanchor pair through attention polling (removed), but nothing drove
/// it through `revalidate_board_from_store` itself. Pin it here so this call site's own
/// risk is bound to a test, not only to the property it borrows.
#[test]
fn idle_tick_does_not_redirect_an_open_title_edit_and_still_merges_a_separate_writer() {
    let dir = temp_store_dir("open-title-edit");
    let store = TaskStore::new(&dir);

    let mut domain = DomainState::new();
    let alpha = domain
        .create(
            "Alpha",
            None,
            project_scope(),
            ProvenanceOrigin::Manual,
            None,
        )
        .unwrap();
    store.save(&domain).unwrap();

    let mut model = BoardModel::from_domain(&domain, Some(std::path::PathBuf::from(THIS_REPO)));
    let mut watch = StoreWatch::seeded(&store);
    let save_recovery = SaveRecovery::<DomainState>::new();

    apply_intent(&mut domain, &mut model, BoardIntent::BeginEditTitle, None)
        .expect("begin title edit");
    assert_eq!(model.input_mode(), BoardInputMode::EditTitle);
    assert_eq!(model.edit_target(), Some(alpha));

    // A separate writer saves a new task while the edit sits open, the same shape as the
    // idle loop's real poll.
    let writer_store = TaskStore::new(&dir);
    let mut writer_domain = writer_store.load().unwrap();
    let captured_id = writer_domain
        .create(
            "Quick capture while a title edit is open",
            None,
            project_scope(),
            ProvenanceOrigin::Capture,
            None,
        )
        .unwrap();
    writer_store.save(&writer_domain).unwrap();

    let merged =
        revalidate_board_from_store(&store, &mut domain, &mut model, &mut watch, &save_recovery);
    assert!(
        merged,
        "the idle tick must still merge the separate writer's task"
    );

    assert_eq!(
        model.input_mode(),
        BoardInputMode::EditTitle,
        "AC-24: an open edit session must not be redirected by an idle merge"
    );
    assert_eq!(
        model.edit_target(),
        Some(alpha),
        "the edit must stay bound to the same task the merge ran under"
    );
    assert_eq!(
        model.edit_buffer(),
        "Alpha",
        "the open draft must survive the merge untouched"
    );
    assert!(domain.get(captured_id).is_some());
    assert!(
        model.visible_ids().contains(&captured_id),
        "the merged task still becomes visible around the open edit"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// M-3(i) /: an open **capture draft** must not be redirected by the idle merge
/// either -- capture is not a task edit at all (there is no `edit_target` to reanchor),
/// so the only risk is `sync_from_domain` clobbering the draft's own fields or knocking the
/// board out of `Capture` mode; this pins that it does neither.
#[test]
fn idle_tick_does_not_redirect_an_open_capture_draft_and_still_merges_a_separate_writer() {
    let dir = temp_store_dir("open-capture-draft");
    let store = TaskStore::new(&dir);
    store.save(&DomainState::new()).unwrap();

    let mut domain = store.load().unwrap();
    let mut model = BoardModel::from_domain(&domain, Some(std::path::PathBuf::from(THIS_REPO)));
    let mut watch = StoreWatch::seeded(&store);
    let save_recovery = SaveRecovery::<DomainState>::new();

    apply_intent(&mut domain, &mut model, BoardIntent::OpenCapture, None).expect("open quick add");
    assert_eq!(model.input_mode(), BoardInputMode::QuickAdd);
    for character in "Draft in progress".chars() {
        apply_intent(
            &mut domain,
            &mut model,
            BoardIntent::QuickAddInsert(character),
            None,
        )
        .expect("type into the capture draft");
    }
    assert_eq!(model.quick_add_title_value(), "Draft in progress");

    let writer_store = TaskStore::new(&dir);
    let mut writer_domain = writer_store.load().unwrap();
    let captured_id = writer_domain
        .create(
            "Quick capture while a draft is open",
            None,
            project_scope(),
            ProvenanceOrigin::Capture,
            None,
        )
        .unwrap();
    writer_store.save(&writer_domain).unwrap();

    let merged =
        revalidate_board_from_store(&store, &mut domain, &mut model, &mut watch, &save_recovery);
    assert!(
        merged,
        "the idle tick must still merge the separate writer's task"
    );

    assert_eq!(
        model.input_mode(),
        BoardInputMode::QuickAdd,
        "AC-24: an open quick-add draft must not be redirected by an idle merge"
    );
    assert_eq!(
        model.quick_add_title_value(),
        "Draft in progress",
        "the open draft must survive the merge untouched"
    );
    assert!(domain.get(captured_id).is_some());
    assert!(
        model.visible_ids().contains(&captured_id),
        "the merged task still becomes visible around the open draft"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// M-3(ii): drives [`super::board_idle_tick`] itself -- the one function `run_board`'s
/// loop calls to decide whether a tick was idle, with no separate call in the loop for a
/// later edit to drop without a test noticing. The prior version of this test called
/// `board_frame` and `revalidate_board_from_store` as two separate steps in the test body,
/// which could not tell a `run_board` that had stopped wiring them together apart from one
/// that still did (deleting the merge call from the loop kept it green). Driving
/// `board_idle_tick` instead pins the actual call `run_board` makes: the merge below is
/// not something this test additionally triggers, it is a postcondition of the single call
/// under test reporting `FramePoll::Idle` at all.
#[test]
fn board_idle_tick_reports_idle_and_merges_a_separate_writers_task_in_one_call() {
    use super::{board_idle_tick, FramePoll};

    let dir = temp_store_dir("real-idle-path");
    let store = TaskStore::new(&dir);
    store.save(&DomainState::new()).unwrap();

    let mut domain = store.load().unwrap();
    let mut model = BoardModel::from_domain(&domain, Some(std::path::PathBuf::from(THIS_REPO)));
    let mut watch = StoreWatch::seeded(&store);
    let save_recovery = SaveRecovery::<DomainState>::new();

    let writer_store = TaskStore::new(&dir);
    let mut writer_domain = writer_store.load().unwrap();
    let captured_id = writer_domain
        .create(
            "Quick capture, real idle path",
            None,
            project_scope(),
            ProvenanceOrigin::Capture,
            None,
        )
        .unwrap();
    writer_store.save(&writer_domain).unwrap();

    let paint = |_model: &BoardModel| -> std::io::Result<()> { Ok(()) };
    // Never sees an event, matching the real Idle branch.
    let wait = |_duration: std::time::Duration| -> std::io::Result<bool> { Ok(false) };
    let poll = board_idle_tick(
        &mut model,
        paint,
        wait,
        &store,
        &mut domain,
        &mut watch,
        &save_recovery,
        false,
    )
    .unwrap();
    assert_eq!(poll, FramePoll::Idle);

    assert!(
        domain.get(captured_id).is_some(),
        "reporting Idle must already have merged the separate writer's task, with no \
         further call needed"
    );
    assert!(model.visible_ids().contains(&captured_id));

    let _ = fs::remove_dir_all(&dir);
}
