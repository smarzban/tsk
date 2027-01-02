#![cfg(unix)]
#[path = "support/pty.rs"]
mod pty;

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use tsk_tui::agents::{AgentProfiles, STARTER_CONFIG};
use tsk_tui::announcements;
use tsk_tui::app::{
    load_board, load_board_for_quick_capture, load_board_model, load_snapshot, seed_quick_capture,
};
use tsk_tui::context::{build_snapshot, RawHostContext, CONTEXT_JSON_ENV};
use tsk_tui::delivery;
use tsk_tui::domain::{DomainState, HumanStatus, ProvenanceOrigin, Task, TaskScope};
use tsk_tui::guides::CATALOG;
use tsk_tui::store::TaskStore;
use tsk_tui::ui::board::{apply_intent, IntentOutcome};
use tsk_tui::ui::input::BoardIntent;
use tsk_tui::ui::queue::{GroupBy, NavTab, SortBy};
use tsk_tui::update::suppress_background_fetch;

static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn env_lock() -> MutexGuard<'static, ()> {
    ENV_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

struct StateDirEnv {
    previous: Option<std::ffi::OsString>,
    dir: PathBuf,
}

impl StateDirEnv {
    fn set(label: &str) -> Self {
        let dir = pty::scratch_root(label).join("state");
        let previous = std::env::var_os("TSK_STATE_DIR");
        std::env::set_var("TSK_STATE_DIR", &dir);
        Self { previous, dir }
    }
}

impl Drop for StateDirEnv {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(value) => std::env::set_var("TSK_STATE_DIR", value),
            None => std::env::remove_var("TSK_STATE_DIR"),
        }
        let _ = fs::remove_dir_all(self.dir.parent().unwrap_or(&self.dir));
    }
}

struct ContextEnv(Option<std::ffi::OsString>);

impl ContextEnv {
    fn set(cwd: &std::path::Path) -> Self {
        let previous = std::env::var_os(CONTEXT_JSON_ENV);
        let context = serde_json::json!({"focused_pane_cwd": cwd}).to_string();
        std::env::set_var(CONTEXT_JSON_ENV, context);
        Self(previous)
    }
}

impl Drop for ContextEnv {
    fn drop(&mut self) {
        match self.0.take() {
            Some(value) => std::env::set_var(CONTEXT_JSON_ENV, value),
            None => std::env::remove_var(CONTEXT_JSON_ENV),
        }
    }
}

fn notices(state: &DomainState) -> Vec<&Task> {
    state
        .tasks()
        .iter()
        .filter(|task| task.is_notice())
        .map(|task| &**task)
        .collect()
}

fn catalog_ids() -> BTreeSet<String> {
    CATALOG
        .iter()
        .map(|guide| guide.catalog_id.to_string())
        .collect()
}

#[test]
fn full_board_open_seeds_a_parseable_commented_agent_profile_file() {
    let _lock = env_lock();
    suppress_background_fetch();
    let env = StateDirEnv::set("agents-file");

    let _ = load_board_model().expect("full board open");

    assert_eq!(
        fs::read_to_string(env.dir.join("config.toml")).expect("seeded config.toml"),
        STARTER_CONFIG
    );
    assert!(
        AgentProfiles::load(&env.dir)
            .expect("seeded file parses")
            .is_empty(),
        "all starter profiles are commented out"
    );
}

#[test]
fn full_board_open_never_overwrites_an_existing_agent_profile_file() {
    let _lock = env_lock();
    suppress_background_fetch();
    for (label, content) in [
        ("agents-existing-empty", ""),
        ("agents-existing-content", "owner content\n"),
    ] {
        let env = StateDirEnv::set(label);
        fs::create_dir_all(&env.dir).expect("state dir");
        fs::write(env.dir.join("config.toml"), content).expect("existing config.toml");

        let _ = load_board_model().expect("full board open");

        assert_eq!(
            fs::read_to_string(env.dir.join("config.toml")).expect("existing config.toml"),
            content
        );
    }
}

#[test]
fn full_board_open_seeds_the_guides_once_beside_existing_tasks() {
    let _lock = env_lock();
    suppress_background_fetch();
    let env = StateDirEnv::set("board-open");
    let store = TaskStore::new(&env.dir);
    let mut seeded = DomainState::new();
    seeded
        .create(
            "existing work",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("task");
    store.save(&seeded).expect("save");
    // An existing desk gets the five starter tasks, plus one What's new row only when the
    // bundled catalog has something to announce.
    let bundled = announcements::catalog().expect("bundled catalog");
    let newest = bundled.last().map(|entry| entry.id).unwrap_or(0);
    let whats_new = usize::from(!bundled.is_empty());

    let _ = load_board_model().expect("first open");
    let state = store.load().expect("load");
    assert_eq!(
        notices(&state).len(),
        CATALOG.len() + whats_new,
        "five starter tasks plus What's new for an existing desk when the catalog has entries"
    );
    assert_eq!(
        notices(&state)
            .iter()
            .filter(|task| task.title == announcements::TITLE)
            .count(),
        whats_new
    );
    assert_eq!(
        state
            .tasks()
            .iter()
            .filter(|task| !task.is_notice())
            .map(|task| (task.title.as_str(), task.number))
            .collect::<Vec<_>>(),
        vec![("existing work", Some(1))]
    );
    let record = delivery::load(&env.dir);
    assert_eq!(record.guides, catalog_ids());
    assert_eq!(record.announcement_watermark, newest);

    let _ = load_board_model().expect("second open");
    assert_eq!(
        notices(&store.load().expect("reload")).len(),
        CATALOG.len() + whats_new
    );
}

#[test]
fn a_fresh_full_board_open_records_the_bundled_announcements_without_seeding_them() {
    let _lock = env_lock();
    suppress_background_fetch();
    let env = StateDirEnv::set("announcements");
    let bundled = announcements::catalog().expect("bundled catalog");
    let newest = bundled.last().map(|entry| entry.id).unwrap_or(0);

    let _ = load_board_model().expect("first open");
    let state = TaskStore::new(&env.dir).load().expect("load");
    assert_eq!(notices(&state).len(), CATALOG.len(), "starter tasks only");
    assert!(notices(&state)
        .iter()
        .all(|task| task.title != announcements::TITLE));
    let record = delivery::load(&env.dir);
    assert_eq!(record.announcement_watermark, newest);
    assert_eq!(record.guides, catalog_ids());
}

#[test]
fn non_git_full_board_open_keeps_the_directory_in_slot_two_and_captures_on_desk() {
    let _lock = env_lock();
    suppress_background_fetch();
    let env = StateDirEnv::set("non-git-board");
    let outside = env.dir.parent().unwrap().join("outside");
    fs::create_dir_all(&outside).expect("outside directory");
    let _context = ContextEnv::set(&outside);

    let (_store, mut state, mut model) = load_board().expect("full board open");
    assert_eq!(model.nav_tab(), NavTab::Desk);
    assert_eq!(model.selected_project(), Some(outside.as_path()));

    let snapshot = build_snapshot(
        &RawHostContext {
            focused_pane_cwd: Some(outside.to_string_lossy().into_owned()),
            ..RawHostContext::default()
        },
        PathBuf::new(),
    );
    assert_eq!(
        apply_intent(
            &mut state,
            &mut model,
            BoardIntent::OpenCapture,
            Some(&snapshot),
        )
        .expect("open quick add"),
        IntentOutcome::None
    );
    apply_intent(
        &mut state,
        &mut model,
        BoardIntent::QuickAddInsertText("desk capture".into()),
        None,
    )
    .expect("type title");
    assert_eq!(
        apply_intent(&mut state, &mut model, BoardIntent::QuickAddSave, None)
            .expect("save quick add"),
        IntentOutcome::Persist
    );
    assert_eq!(
        state
            .tasks()
            .iter()
            .find(|task| task.title == "desk capture")
            .expect("saved task")
            .scope,
        TaskScope::Global
    );
}

#[test]
fn quick_capture_open_seeds_nothing() {
    let _lock = env_lock();
    suppress_background_fetch();
    let env = StateDirEnv::set("capture-open");
    let (store, state, _model) = load_board_for_quick_capture().expect("capture open");
    assert!(notices(&state).is_empty());
    assert!(notices(&store.load().expect("load")).is_empty());
    assert!(!env.dir.join(delivery::DELIVERY_FILE).exists());
    assert!(
        !env.dir.join("config.toml").exists(),
        "quick capture does not seed agent profiles"
    );
}

fn drop_delivery_record(state_dir: &std::path::Path) {
    fs::remove_file(state_dir.join(delivery::DELIVERY_FILE)).unwrap();
}

fn seed_pty_task(root: &std::path::Path, cwd: &std::path::Path, title: &str) {
    let store = TaskStore::new(root.join("state"));
    let mut state = DomainState::new();
    state
        .create(
            title,
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("seed PTY desk task");
    let project_id = state
        .create(
            "T64 project tab task",
            None,
            TaskScope::Project {
                path: cwd.to_string_lossy().into_owned(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("seed PTY project task");
    state
        .set_status(project_id, HumanStatus::Ready)
        .expect("put PTY project task on deck");
    store.save(&state).expect("save PTY task");
}

#[test]
fn t64_real_board_ctrl_q_exits_from_a_stored_task_page() {
    let root = pty::scratch_root("t64-task-page-quit");
    let cwd = root.join("project");
    fs::create_dir_all(&cwd).expect("project directory");
    seed_pty_task(&root, &cwd, "T64 stored page target");

    let mut session = pty::Session::spawn(root, &cwd, &[], &[], 24, 78);
    session.output_until("target");
    session.send(b"k");
    std::thread::sleep(Duration::from_millis(100));
    session.send(b"\r");
    session.output_until("target");
    session.send(b"\x11");
    assert!(session.wait_exit(Duration::from_secs(30)).success());
}

#[test]
fn t64_real_board_editor_ctrl_q_stays_live_then_task_page_ctrl_q_exits() {
    let root = pty::scratch_root("t64-editor-quit");
    let cwd = root.join("project");
    fs::create_dir_all(&cwd).expect("project directory");
    seed_pty_task(&root, &cwd, "T64 editor target");

    let mut session = pty::Session::spawn(root, &cwd, &[], &[], 24, 78);
    session.output_until("target");
    session.send(b"k");
    std::thread::sleep(Duration::from_millis(100));
    session.send(b"\r");
    std::thread::sleep(Duration::from_millis(100));
    session.send(b"\x05");
    session.output_until("editing…");
    session.send(b"\x11");
    session.send(b"ZXQMARK");
    session.output_until("\x1b[1mK");
    // The unambiguous Esc: a bare one read together with the next byte is alt+ctrl+q.
    session.send(b"\x1b[27u");
    std::thread::sleep(Duration::from_millis(100));
    session.send(b"\x11");
    assert!(session.wait_exit(Duration::from_secs(30)).success());
}

/// A PTY board spawned while a sibling test holds a Herdr context in this process's env
/// opens on its own seeded tasks, not on the sibling's project.
#[test]
fn a_pty_board_ignores_a_sibling_tests_host_context() {
    let root = pty::scratch_root("t64-context-leak");
    let cwd = root.join("project");
    fs::create_dir_all(&cwd).expect("project directory");
    seed_pty_task(&root, &cwd, "T64 leak target");
    let decoy = root.join("decoy-sibling");
    fs::create_dir_all(decoy.join(".git")).expect("decoy repo");

    let lock = env_lock();
    let context = ContextEnv::set(&decoy);
    let mut session = pty::Session::spawn(root, &cwd, &[], &[], 24, 78);
    drop(context);
    drop(lock);
    let painted = session.output_until("target");
    assert!(!painted.contains("decoy-sibling"), "{painted}");
    session.send(b"\x11");
    assert!(session.wait_exit(Duration::from_secs(30)).success());
}

#[test]
fn completing_a_guide_on_the_real_board_records_its_dismissal() {
    let root = pty::scratch_root("dismiss");
    let outside = root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let state_dir = root.join("state");
    let mut session = pty::Session::spawn(root, &outside, &[], &[], 24, 78);
    // Painted words are split by cursor moves, so wait on the last starter task's `N` prefix.
    let painted = session.output_until("N5");
    for prefix in ["N1", "N2", "N3", "N4"] {
        assert!(painted.contains(prefix), "{prefix} painted: {painted}");
    }
    let store = TaskStore::new(&state_dir);
    assert_eq!(delivery::load(&state_dir).guides, catalog_ids());
    drop_delivery_record(&state_dir);

    session.send(b"\x04");
    session.send(b"\x11");
    assert!(session.wait_exit(Duration::from_secs(30)).success());

    let state = store.load().unwrap();
    let done: Vec<&Task> = notices(&state)
        .into_iter()
        .filter(|task| task.status == HumanStatus::Done)
        .collect();
    assert_eq!(done.len(), 1, "ctrl+d completed the selected guide");
    assert_eq!(
        notices(&state).len(),
        CATALOG.len(),
        "the other starter tasks stay"
    );
    let dismissed = done[0].notice.as_ref().unwrap().catalog_id.clone();
    assert_eq!(
        delivery::load(&state_dir).guides,
        [dismissed].into_iter().collect::<BTreeSet<_>>()
    );
}

/// The real board, opened after an upgrade from the release before the newest entry, then again.
#[test]
fn an_upgraded_real_board_shows_whats_new_once_with_only_the_unseen_entries() {
    let entries = announcements::catalog().expect("bundled catalog");
    let [.., seen, newest] = entries else {
        panic!("two bundled entries");
    };
    let root = pty::scratch_root("whats-new");
    let outside = root.join("outside");
    fs::create_dir_all(&outside).expect("outside directory");
    let state_dir = root.join("state");
    let store = TaskStore::new(&state_dir);
    store.save(&DomainState::new()).expect("write store");
    // As that release wrote them, and not as they are called here: another name for one of them
    // would bring a starter task back that was dismissed long ago.
    // As v0.15 wrote them: upgrading delivers both the new multi-env guide (N1, ready) and
    // What's new (N2, review), and the board opens with the cursor on What's new under NEEDS YOU.
    let shipped = [
        "guide.welcome",
        "guide.tasks",
        "guide.cli-agents",
        "guide.wrap-up",
    ];
    let record = delivery::DeliveryDocument {
        guides: shipped.map(str::to_string).into(),
        announcement_watermark: seen.id,
    };
    delivery::save(&state_dir, &record).expect("write record");

    let mut session = pty::Session::spawn(root, &outside, &[], &[], 60, 100);
    session.output_until("N2");
    session.read_until_shown(&["NEEDS YOU", "N2", announcements::TITLE]);
    session.send(b"\r");
    session.read_until_shown(&[&newest.title]);
    session.send(b"\x11");
    assert!(session.wait_exit(Duration::from_secs(30)).success());

    let state = store.load().expect("load");
    let rows = notices(&state);
    assert_eq!(rows.len(), 2, "multi-env guide plus What's new");
    let env_guide = rows
        .iter()
        .find(|task| {
            task.notice
                .as_ref()
                .is_some_and(|n| n.catalog_id == "guide.environments")
        })
        .expect("guide.environments");
    assert_eq!(env_guide.status, HumanStatus::Ready);
    let whats_new = rows
        .iter()
        .find(|task| task.title == announcements::TITLE)
        .expect("What's new");
    assert_eq!(whats_new.status, HumanStatus::Review);
    let notes = whats_new.notes.as_deref().expect("notes");
    assert!(notes.contains(&newest.title), "{notes}");
    assert!(!notes.contains(&seen.title), "seen before: {notes}");

    let _lock = env_lock();
    suppress_background_fetch();
    let previous = std::env::var_os("TSK_STATE_DIR");
    let env = StateDirEnv {
        previous,
        dir: state_dir,
    };
    std::env::set_var("TSK_STATE_DIR", &env.dir);
    let _ = load_board_model().expect("second open");
    assert_eq!(notices(&store.load().expect("reload")).len(), 2);
}

#[test]
fn an_upgrade_with_every_guide_already_delivered_seeds_only_whats_new_once() {
    let _lock = env_lock();
    suppress_background_fetch();
    let entries = announcements::catalog().expect("bundled catalog");
    let [.., seen, newest] = entries else {
        panic!("two bundled entries");
    };
    let env = StateDirEnv::set("upgrade-whats-new-only");
    let store = TaskStore::new(&env.dir);
    store.save(&DomainState::new()).expect("write store");
    let record = delivery::DeliveryDocument {
        guides: catalog_ids(),
        announcement_watermark: seen.id,
    };
    delivery::save(&env.dir, &record).expect("write record");

    let _ = load_board_model().expect("first open");
    let state = store.load().expect("load");
    let rows = notices(&state);
    assert_eq!(rows.len(), 1, "What's new only");
    assert_eq!(rows[0].title, announcements::TITLE);
    assert_eq!(rows[0].status, HumanStatus::Review);
    let notes = rows[0].notes.as_deref().expect("notes");
    assert!(notes.contains(&newest.title), "{notes}");
    assert!(!notes.contains(&seen.title), "seen before: {notes}");
    assert_eq!(delivery::load(&env.dir).announcement_watermark, newest.id);

    let _ = load_board_model().expect("second open");
    assert_eq!(notices(&store.load().expect("reload")).len(), 1);
}

/// Launched from `work/alpha` while the store knows the same repository as the
/// symlink `links/beta`, the board opens on the stored project, lists it once, and both
/// the board's quick add and the capture popup default to the stored spelling.
#[test]
fn board_and_capture_from_an_aliased_launch_repo_use_the_stored_project() {
    let _lock = env_lock();
    suppress_background_fetch();
    let env = StateDirEnv::set("alias-board");
    let root = env.dir.parent().unwrap().to_path_buf();
    let real = root.join("work").join("alpha");
    fs::create_dir_all(real.join(".git")).expect("git marker");
    fs::create_dir_all(root.join("links")).expect("links directory");
    let alias = root.join("links").join("beta");
    std::os::unix::fs::symlink(&real, &alias).expect("alias");
    let stored = TaskScope::Project {
        path: alias.to_string_lossy().into_owned(),
    };
    let mut seed = DomainState::new();
    seed.create(
        "seeded",
        None,
        stored.clone(),
        ProvenanceOrigin::Manual,
        None,
    )
    .expect("seed task");
    TaskStore::new(&env.dir).save(&seed).expect("save seed");
    let _context = ContextEnv::set(&real);

    let (_store, mut state, mut model) = load_board().expect("full board open");
    assert_eq!(model.selected_project(), Some(alias.as_path()));
    assert_eq!(
        model
            .project_options()
            .iter()
            .filter(|option| matches!(option, tsk_tui::ui::board::ProjectScopeOption::Project(_)))
            .count(),
        1
    );
    // From the desk tab, quick add takes the launch default rather than the open project.
    apply_intent(
        &mut state,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Desk),
        None,
    )
    .expect("desk tab");
    let snapshot = load_snapshot(&state);
    apply_intent(
        &mut state,
        &mut model,
        BoardIntent::OpenCapture,
        Some(&snapshot),
    )
    .expect("open quick add");
    apply_intent(
        &mut state,
        &mut model,
        BoardIntent::QuickAddInsertText("board capture".into()),
        None,
    )
    .expect("type title");
    assert_eq!(
        apply_intent(&mut state, &mut model, BoardIntent::QuickAddSave, None)
            .expect("save quick add"),
        IntentOutcome::Persist
    );
    let saved = state
        .tasks()
        .iter()
        .find(|task| task.title == "board capture")
        .expect("saved task");
    assert_eq!(saved.scope, stored);

    let (_store, mut state, mut model) = load_board_for_quick_capture().expect("capture open");
    let snapshot = load_snapshot(&state);
    seed_quick_capture(&mut state, &mut model, &snapshot);
    assert_eq!(model.form_scope(), Some(&stored));
}

/// A state dir holding `config` and two started desk tasks: `zeta work` changed status
/// last, so it leads the ungrouped recent order; `alpha work` leads a title sort.
fn board_config_state(label: &str, config: &str) -> (StateDirEnv, ContextEnv, [uuid::Uuid; 2]) {
    let env = StateDirEnv::set(label);
    fs::create_dir_all(&env.dir).expect("state dir");
    fs::write(env.dir.join("config.toml"), config).expect("config.toml");
    let outside = env.dir.parent().unwrap().join("outside");
    fs::create_dir_all(&outside).expect("outside directory");
    let context = ContextEnv::set(&outside);
    let mut seeded = DomainState::new();
    let mut ids = Vec::new();
    for title in ["alpha work", "zeta work"] {
        let id = seeded
            .create(
                title,
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("task");
        seeded.set_status(id, HumanStatus::Started).expect("start");
        std::thread::sleep(Duration::from_millis(5));
        ids.push(id);
    }
    TaskStore::new(&env.dir).save(&seeded).expect("save");
    (env, context, [ids[0], ids[1]])
}

#[test]
fn board_config_seeds_the_layouts_and_opens_with_the_cursor_on_the_arranged_top_row() {
    let _lock = env_lock();
    suppress_background_fetch();
    let (_env, _context, [alpha, zeta]) = board_config_state(
        "board-config",
        "[board]\ngroup = \"assignee\"\nsort = \"title\"\nproject_group = \"thread\"\n",
    );
    let (_store, _state, model) = load_board_for_quick_capture().expect("open");
    assert_eq!(model.nav_tab(), NavTab::Desk);
    assert_eq!(model.layout().group, GroupBy::Assignee);
    assert_eq!(model.layout().sort, SortBy::Title);
    assert_eq!(model.message(), None);
    let _ = zeta;
    assert_eq!(
        model.selected_id(),
        Some(alpha),
        "the cursor opens on the sorted group's first row, not the recent order's"
    );
}

#[test]
fn a_bad_board_config_opens_at_the_default_layout_and_says_why_on_the_status_row() {
    let _lock = env_lock();
    suppress_background_fetch();
    let (_env, _context, _) =
        board_config_state("board-config-bad", "[board]\ngroup = \"status\"\n");
    let (_store, _state, model) = load_board_for_quick_capture().expect("open");
    assert_eq!(model.layout().group, GroupBy::None);
    let message = model.message().expect("status row message");
    assert!(
        message.starts_with("config.toml: [board] group \"status\""),
        "{message}"
    );
}

#[test]
fn a_profile_error_keeps_the_status_row_over_a_board_error() {
    let _lock = env_lock();
    suppress_background_fetch();
    let (env, _context, _) = board_config_state(
        "board-config-profile",
        "[agent.x]\nprompt = 1\n\n[board]\ngroup = \"status\"\n",
    );
    let (_store, _state, model) = load_board_for_quick_capture().expect("open");
    let message = model.message().expect("status row message");
    assert!(message.contains("agent \"x\""), "{message}");
    assert!(!message.contains("[board]"), "{message}");

    // A broken profile never blocks a valid [board].
    fs::write(
        env.dir.join("config.toml"),
        "[agent.x]\nprompt = 1\n\n[board]\ngroup = \"assignee\"\n",
    )
    .expect("config.toml");
    let (_store, _state, model) = load_board_for_quick_capture().expect("open");
    assert_eq!(model.layout().group, GroupBy::Assignee);
}
