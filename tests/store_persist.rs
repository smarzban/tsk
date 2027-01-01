//! Task Store: load/save survives reload.
//! Uses temp dirs only; never writes real plugin state.

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Barrier};
use std::time::{SystemTime, UNIX_EPOCH};

use tsk_tui::domain::{
    CheckoutMode, DomainError, DomainState, EnvId, HumanStatus, ProvenanceOrigin, RepositoryOrigin,
    Step, TargetEnv, TaskEdit, TaskEventKind, TaskScope, STORE_FORMAT_VERSION,
};
use tsk_tui::store::TaskStore;
use uuid::Uuid;

fn temp_state_dir() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("tsk-store-persist-{nanos}-{seq}"));
    fs::create_dir_all(&dir).expect("create temp state dir");
    dir
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn platform_nanos(nanos: u32) -> u32 {
    #[cfg(windows)]
    {
        nanos / 100 * 100
    }
    #[cfg(not(windows))]
    nanos
}

fn platform_current_fixture() -> Vec<u8> {
    #[cfg(not(windows))]
    return include_bytes!("fixtures/current_store_v11.json").to_vec();
    #[cfg(windows)]
    {
        // Round-trip through the persisted type, not Value's sorted map. SystemTime applies
        // Windows' 100 ns precision while DomainState preserves the canonical field order.
        let state: DomainState =
            serde_json::from_str(include_str!("fixtures/current_store_v11.json"))
                .expect("v11 fixture");
        tsk_tui::store::document_bytes(&state).expect("encode platform fixture")
    }
}

fn current_store_fixture() -> serde_json::Value {
    serde_json::from_str(include_str!("fixtures/current_store_v1.json"))
        .expect("current store fixture is valid JSON")
}

fn assert_store_document_refused_without_rewrite(document: serde_json::Value) {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let bytes = serde_json::to_vec_pretty(&document).expect("encode test document");
    fs::write(dir.join("tsk.json"), &bytes).expect("install test document");

    TaskStore::new(&dir)
        .load()
        .expect_err("removed wire shape must be refused");
    assert_eq!(
        fs::read(dir.join("tsk.json")).expect("read refused document"),
        bytes,
        "a refused document must not be rewritten"
    );
}

#[test]
fn literal_current_v1_fixture_pins_the_complete_store_wire_shape() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    fs::write(
        dir.join("tsk.json"),
        include_bytes!("fixtures/current_store_v1.json"),
    )
    .expect("install current fixture");

    let mut state = TaskStore::new(&dir).load().expect("load current fixture");
    assert_eq!(
        state.format_version(),
        STORE_FORMAT_VERSION,
        "the v1 fixture loads migrated"
    );
    assert!(state.projects().is_empty());
    assert_eq!(state.next_task_number, 8);
    assert_eq!(state.next_notice_number, 1);
    let task = state.tasks().first().expect("fixture task");
    assert_eq!(task.id.to_string(), "11111111-1111-4111-8111-111111111111");
    assert_eq!(task.number, Some(7));
    assert_eq!(
        task.revision.to_string(),
        "22222222-2222-4222-8222-222222222222"
    );
    assert_eq!(task.title, "Pinned wire task");
    assert_eq!(task.notes.as_deref(), Some("Line one\nLine two"));
    assert_eq!(task.thread.as_deref(), Some("release-2026"));
    assert_eq!(task.status, HumanStatus::Done);
    assert!(!task.archived);
    assert_eq!(
        task.scope,
        TaskScope::Project {
            path: "/tmp/example-project".into()
        }
    );
    assert_eq!(task.provenance, ProvenanceOrigin::Selection);
    assert_eq!(
        task.history
            .iter()
            .map(|event| event.kind)
            .collect::<Vec<_>>(),
        vec![
            TaskEventKind::Created,
            TaskEventKind::StepAdded,
            TaskEventKind::Completed
        ]
    );
    assert_eq!(task.steps.len(), 1);
    assert_eq!(task.steps[0].text, "Pinned step");
    assert!(task.steps[0].done);
    assert!(!task.soft_deleted);
    assert_eq!(
        task.created_at
            .duration_since(UNIX_EPOCH)
            .expect("created after epoch"),
        std::time::Duration::new(1_700_000_000, platform_nanos(123_456_789))
    );
    assert_eq!(
        task.updated_at
            .duration_since(UNIX_EPOCH)
            .expect("updated after epoch"),
        std::time::Duration::new(1_700_000_100, platform_nanos(987_654_321))
    );

    state.undo().expect("fixture undo entry is current");
    assert_eq!(
        state
            .tasks()
            .first()
            .expect("fixture task after undo")
            .status,
        HumanStatus::Open
    );
}

#[test]
fn v1_document_loads_through_the_chain_and_first_save_leaves_tsk_json_v1_beside_the_live_file() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    fs::write(
        dir.join("tsk.json"),
        include_bytes!("fixtures/current_store_v1.json"),
    )
    .expect("install v1 fixture");
    let store = TaskStore::new(&dir);

    let state = store.load().expect("v1 document loads through the chain");
    assert_eq!(state.format_version(), STORE_FORMAT_VERSION);
    assert!(state.projects().is_empty(), "v1 has no archived projects");
    assert!(state.tasks().iter().all(|task| !task.archived));

    store.save(&state).expect("first save after migration");
    assert_eq!(
        fs::read(dir.join("tsk.json.v1")).expect("read version backup"),
        include_bytes!("fixtures/current_store_v1.json").as_slice(),
        "the pre-migration document is backed up byte-identically"
    );
    let live: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("tsk.json")).expect("read live"))
            .expect("json");
    assert_eq!(live["format_version"], STORE_FORMAT_VERSION);
    assert_eq!(live["projects"], serde_json::json!({}));
    assert_eq!(live["next_notice_number"], 1);
}

#[test]
fn v2_document_loads_with_notice_counter_one_and_first_save_leaves_tsk_json_v2_beside_the_live_file(
) {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    fs::write(
        dir.join("tsk.json"),
        include_bytes!("fixtures/current_store_v2.json"),
    )
    .expect("install v2 fixture");
    let store = TaskStore::new(&dir);

    let state = store.load().expect("v2 document loads through the chain");
    assert_eq!(state.format_version(), STORE_FORMAT_VERSION);
    assert_eq!(state.next_notice_number, 1);
    assert!(state.tasks().iter().all(|task| !task.is_notice()));
    assert_eq!(state.tasks()[0].board_identifier().as_deref(), Some("T7"));

    store.save(&state).expect("first save after migration");
    assert_eq!(
        fs::read(dir.join("tsk.json.v2")).expect("read version backup"),
        include_bytes!("fixtures/current_store_v2.json").as_slice(),
        "the pre-migration document is backed up byte-identically"
    );
    assert_eq!(
        fs::read(dir.join("tsk.json")).expect("read migrated live document"),
        platform_current_fixture().as_slice(),
        "a migrated v2 document saves as the canonical platform v6 wire"
    );
}

#[test]
fn v3_document_loads_ready_as_open_and_first_save_leaves_tsk_json_v3_beside_the_live_file() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let mut document: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/current_store_v3.json"))
            .expect("v3 fixture is valid JSON");
    document["tasks"][0]["status"] = serde_json::json!("ready");
    let seeded = serde_json::to_vec_pretty(&document).expect("encode v3 with ready");
    fs::write(dir.join("tsk.json"), &seeded).expect("install v3 ready document");
    let store = TaskStore::new(&dir);

    let state = store
        .load()
        .expect("v3 document with ready tasks loads through the chain");
    assert_eq!(state.format_version(), STORE_FORMAT_VERSION);
    let task = state.tasks().first().expect("fixture task");
    assert_eq!(task.status, HumanStatus::Open, "ready migrates to open");
    assert_eq!(
        task.history
            .iter()
            .map(|event| event.kind)
            .collect::<Vec<_>>(),
        vec![
            TaskEventKind::Created,
            TaskEventKind::StepAdded,
            TaskEventKind::Completed
        ],
        "migration must not append a history event"
    );

    store.save(&state).expect("first save after migration");
    assert_eq!(
        fs::read(dir.join("tsk.json.v3")).expect("read version backup"),
        seeded.as_slice(),
        "the pre-migration document is backed up byte-identically"
    );
    let live: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("tsk.json")).expect("read live"))
            .expect("json");
    assert_eq!(live["format_version"], STORE_FORMAT_VERSION);
    assert_eq!(live["tasks"][0]["status"], "open");
}

#[test]
fn v3_document_loads_through_the_chain_and_first_save_leaves_tsk_json_v3_beside_the_live_file() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    fs::write(
        dir.join("tsk.json"),
        include_bytes!("fixtures/current_store_v3.json"),
    )
    .expect("install v3 fixture");
    let store = TaskStore::new(&dir);

    let loaded = store.load().expect("load current v3 fixture");
    assert_eq!(loaded.format_version(), STORE_FORMAT_VERSION);
    assert!(loaded.projects().is_empty());
    assert_eq!(loaded.next_notice_number, 1);
    assert_eq!(
        loaded.tasks().first().expect("fixture task").status,
        HumanStatus::Done
    );

    store.save(&loaded).expect("save loaded state");
    assert_eq!(
        fs::read(dir.join("tsk.json.v3")).expect("read version backup"),
        include_bytes!("fixtures/current_store_v3.json").as_slice(),
        "the pre-migration document is backed up byte-identically"
    );
    assert_eq!(
        fs::read(dir.join("tsk.json")).expect("read migrated live document"),
        platform_current_fixture().as_slice(),
        "a migrated v3 document saves as the canonical platform v6 wire"
    );
}

#[test]
fn v4_document_migrates_to_v5_and_keeps_its_original_backup() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    fs::write(
        dir.join("tsk.json"),
        include_bytes!("fixtures/current_store_v4.json"),
    )
    .expect("install v4 fixture");
    let store = TaskStore::new(&dir);

    let loaded = store.load().expect("load v4 fixture");
    assert_eq!(loaded.format_version(), STORE_FORMAT_VERSION);
    assert!(loaded.projects().is_empty());
    assert_eq!(loaded.next_notice_number, 1);

    store.save(&loaded).expect("save migrated state");
    assert_eq!(
        fs::read(dir.join("tsk.json.v4")).expect("read version backup"),
        include_bytes!("fixtures/current_store_v4.json").as_slice(),
        "the v4 document is backed up byte-identically"
    );
    assert_eq!(
        fs::read(dir.join("tsk.json")).expect("read migrated live document"),
        platform_current_fixture().as_slice(),
        "a migrated v4 document saves as the canonical platform v6 wire"
    );
}

#[test]
fn literal_v5_fixture_migrates_to_canonical_current() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    fs::write(
        dir.join("tsk.json"),
        include_bytes!("fixtures/current_store_v5.json"),
    )
    .expect("install current v5 fixture");
    let store = TaskStore::new(&dir);

    let loaded = store.load().expect("load current v5 fixture");
    assert_eq!(loaded.format_version(), STORE_FORMAT_VERSION);
    assert!(loaded.projects().is_empty());
    assert_eq!(loaded.next_notice_number, 1);
    assert_eq!(loaded.tasks()[0].assignee, None);

    store.save(&loaded).expect("save loaded state");
    assert_eq!(
        fs::read(dir.join("tsk.json")).expect("read resaved live document"),
        platform_current_fixture().as_slice(),
        "a v5 state must serialize as the canonical current format"
    );
}

/// v11 is the current format: it opens with no migration, a board with one machine carries no
/// environment key and no generation, it writes no version copy, and it saves byte for byte.
#[test]
fn literal_v11_fixture_is_current_and_round_trips() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let current = platform_current_fixture();
    fs::write(dir.join("tsk.json"), &current).expect("install current fixture");
    let store = TaskStore::new(&dir);

    let loaded = store.load().expect("load current fixture");
    assert_eq!(loaded.format_version(), STORE_FORMAT_VERSION);
    assert!(loaded.tasks().iter().all(|task| task.due.is_none()));
    assert!(loaded.tasks().iter().all(|task| task.artifacts.is_empty()));
    assert!(loaded.environments().is_empty());
    assert!(loaded.tasks().iter().all(|task| task.env.is_none()));
    assert_eq!(loaded.board_generation(), None);
    store.save(&loaded).expect("save current state");
    assert!(
        !dir.join("tsk.json.v11").exists(),
        "a current document needs no version copy"
    );
    assert_eq!(
        fs::read(dir.join("tsk.json")).expect("read live document"),
        current,
        "a current state must serialize byte for byte"
    );
}

/// A v8 store migrates by its version alone, to the same state every time: loading writes
/// nothing, the first save keeps the original as `tsk.json.v8`, and tasks, undo and trash stay.
#[test]
fn literal_v8_store_migrates_deterministically_and_keeps_tasks_undo_and_trash() {
    let artifacts = include_str!("fixtures/artifacts_store_v8.json");
    for v8 in [include_str!("fixtures/current_store_v8.json"), artifacts] {
        let dir = temp_state_dir();
        let _guard = TempDirGuard(dir.clone());
        fs::write(dir.join("tsk.json"), v8).expect("install v8 fixture");
        // A line of trash from the same tsk: no migration ever touches it.
        let mut trashed: serde_json::Value = serde_json::from_str(artifacts).expect("json");
        let mut trashed = trashed["tasks"][0].take();
        trashed["id"] = "55555555-5555-4555-8555-555555555555".into();
        trashed["number"] = 90.into();
        trashed["soft_deleted"] = true.into();
        trashed["dispatch"] = serde_json::json!({
            "argv": ["claude"], "worktree": "/w/t90", "branch": "tsk/t90",
            "host": "herdr", "session": "w9", "at": [1_700_000_000, 0]
        });
        let line = serde_json::json!({ "deleted_at": [1_700_000_300, 0], "task": trashed });
        fs::write(dir.join("trash.jsonl"), format!("{line}\n")).expect("install trash");
        let store = TaskStore::new(&dir);

        let loaded = store.load().expect("load v8 fixture");
        assert_eq!(loaded.format_version(), STORE_FORMAT_VERSION);
        let again = store.load().expect("load again");
        assert_eq!(
            tsk_tui::store::document_bytes(&loaded).expect("encode"),
            tsk_tui::store::document_bytes(&again).expect("encode"),
            "two unsaved loads agree"
        );
        assert_eq!(fs::read_to_string(dir.join("tsk.json")).expect("live"), v8);
        assert!(!dir.join("tsk.json.v8").exists(), "a load writes no copy");

        store.save(&loaded).expect("save migrated state");
        assert_eq!(
            fs::read_to_string(dir.join("tsk.json.v8")).expect("v8 copy"),
            v8
        );
        let live: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join("tsk.json")).expect("live")).expect("json");
        let mut expected: serde_json::Value = serde_json::from_str(v8).expect("json");
        expected["format_version"] = STORE_FORMAT_VERSION.into();
        #[cfg(not(windows))]
        assert_eq!(live, expected, "only the version changes");
        #[cfg(windows)]
        for part in ["projects", "undo_stack", "next_task_number"] {
            assert_eq!(live[part], expected[part], "{part}");
        }

        let restored = store
            .restore_from_trash(tsk_tui::store::TrashTarget::Number(90))
            .expect("a v8 trash line restores");
        assert_eq!(restored.task.artifacts.len(), 2);
        let dispatch = restored.task.dispatch.expect("dispatch");
        assert_eq!((dispatch.env, dispatch.operation_id), (None, None));
    }
}

/// The literal v9 names of everything an environment adds. Renaming a field breaks this before
/// it breaks a user's store. A v9 store keeps all of it on its way to the current format: only a
/// checkout becomes a list of one.
#[test]
fn literal_v9_environments_migrate_field_for_field() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let literal = include_str!("fixtures/environments_store_v9.json");
    fs::write(dir.join("tsk.json"), literal).expect("install fixture");
    let store = TaskStore::new(&dir);
    let mut loaded = store.load().expect("load fixture");
    let env = EnvId::parse("devbox-664a1c4a").expect("id");
    assert_eq!(loaded.environments()[&env].applied_seq, 42);
    let task = &loaded.tasks()[0];
    assert_eq!(task.env.as_ref(), Some(&env));
    assert_eq!(task.artifacts[0].env.as_ref(), Some(&env));
    assert_eq!(
        loaded.checkout_for(&task.scope, Some(&env)),
        Some("/home/sam/example-project")
    );
    let dispatch = task.dispatch.as_ref().expect("dispatch");
    assert_eq!(dispatch.env.as_ref(), Some(&env));
    assert!(dispatch.operation_id.is_some());
    let id = task.id;

    store.save(&loaded).expect("save");
    let json = |text: &str| serde_json::from_str::<serde_json::Value>(text).expect("json");
    let mut expected = json(literal);
    expected["format_version"] = STORE_FORMAT_VERSION.into();
    for (project, path) in [
        ("/tmp/example-project", "/home/sam/example-project"),
        (
            "tsk-env://devbox-664a1c4a/home/sam/only-there",
            "/home/sam/only-there",
        ),
    ] {
        let checkout = &mut expected["projects"][project]["checkouts"]["devbox-664a1c4a"];
        assert_eq!(*checkout, path, "what v9 had");
        *checkout = serde_json::json!([{ "path": path }]);
    }
    assert_eq!(
        json(&fs::read_to_string(dir.join("tsk.json")).expect("live")),
        expected
    );
    // The entry is live, not just readable: a stale one would say so. Only the agent that is
    // still out there keeps it from being undone.
    let bytes = |state: &DomainState| tsk_tui::store::document_bytes(state).expect("encode");
    let before = bytes(&loaded);
    assert_eq!(loaded.undo(), Err(DomainError::ActiveDispatch(id)));
    assert_eq!(bytes(&loaded), before);
}

/// A dev v9 store migrates by its version alone, to the same state every time: loading writes
/// nothing, the first save keeps the original as `tsk.json.v9`, and the project keys, tasks, undo
/// and trash stay as they are.
#[test]
fn literal_v9_store_migrates_deterministically_and_keeps_keys_tasks_undo_and_trash() {
    let environments = include_str!("fixtures/environments_store_v9.json");
    let json = |text: &str| serde_json::from_str::<serde_json::Value>(text).expect("json");
    for v9 in [include_str!("fixtures/current_store_v9.json"), environments] {
        let dir = temp_state_dir();
        let _guard = TempDirGuard(dir.clone());
        fs::write(dir.join("tsk.json"), v9).expect("install v9 fixture");
        let mut trashed = json(environments)["tasks"][0].take();
        trashed["id"] = "55555555-5555-4555-8555-555555555555".into();
        trashed["number"] = 90.into();
        trashed["after"] = serde_json::json!([1]);
        trashed["soft_deleted"] = true.into();
        let line = serde_json::json!({ "deleted_at": [1_700_000_300, 0], "task": trashed });
        fs::write(dir.join("trash.jsonl"), format!("{line}\n")).expect("install trash");
        let store = TaskStore::new(&dir);

        let loaded = store.load().expect("load v9 fixture");
        assert_eq!(loaded.format_version(), STORE_FORMAT_VERSION);
        let bytes = |state: &DomainState| tsk_tui::store::document_bytes(state).expect("encode");
        assert_eq!(
            bytes(&loaded),
            bytes(&store.load().expect("load again")),
            "two unsaved loads agree"
        );
        assert_eq!(fs::read_to_string(dir.join("tsk.json")).expect("live"), v9);
        assert!(!dir.join("tsk.json.v9").exists(), "a load writes no copy");

        store.save(&loaded).expect("save migrated state");
        let copy = fs::read_to_string(dir.join("tsk.json.v9")).expect("v9 copy");
        assert_eq!(copy, v9);
        let live = json(&fs::read_to_string(dir.join("tsk.json")).expect("live"));
        let was = json(v9);
        assert_eq!(live["undo_stack"], was["undo_stack"]);
        assert_eq!(live["environments"], was["environments"]);
        let keys = |document: &serde_json::Value| -> Vec<String> {
            let projects = document["projects"].as_object().expect("projects");
            projects.keys().cloned().collect()
        };
        assert_eq!(keys(&live), keys(&was), "no project key moves");
        #[cfg(not(windows))]
        assert_eq!(live["tasks"], was["tasks"], "no task changes");
        assert_eq!(live["tasks"][0]["scope"], was["tasks"][0]["scope"]);
        assert_eq!(bytes(&store.load().expect("reload")), bytes(&loaded));

        let restored = store
            .restore_from_trash(tsk_tui::store::TrashTarget::Number(90))
            .expect("a v9 trash line restores");
        assert_eq!(restored.task.after, [1]);
        assert!(restored.task.after_ids.is_empty());
        let env = EnvId::parse("devbox-664a1c4a").expect("id");
        assert_eq!(restored.task.env, Some(env.clone()));
        assert_eq!(restored.task.dispatch.expect("dispatch").env, Some(env));
    }
}

/// The literal v10 names of everything a shared project and an offline prerequisite add. A v10
/// store migrates by its version alone, and the first save keeps the original as `tsk.json.v10`.
#[test]
fn literal_v10_projects_and_prerequisites_migrate_field_for_field() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let literal = include_str!("fixtures/projects_store_v10.json");
    fs::write(dir.join("tsk.json"), literal).expect("install fixture");
    let store = TaskStore::new(&dir);
    let mut loaded = store.load().expect("load fixture");
    assert_eq!(
        loaded.board_generation().expect("generation").to_string(),
        "77777777-7777-4777-8777-777777777777"
    );
    let env = EnvId::parse("devbox-664a1c4a").expect("id");
    let [shared, waiting] = loaded.tasks() else {
        panic!("two tasks");
    };
    assert_eq!(
        loaded.checkouts_for(&waiting.scope, Some(&env)),
        [
            "/home/sam/example-project",
            "/home/sam/.t3/worktrees/example"
        ]
    );
    assert_eq!(
        loaded.checkouts_for(&waiting.scope, None),
        ["/tmp/example-project", "/tmp/example-again"]
    );
    assert_eq!(loaded.checkout_for(&shared.scope, None), None);
    assert_eq!(loaded.waiting_on(waiting), [1]);
    assert_eq!(loaded.waiting_on_ids(waiting), waiting.after_ids);
    let (shared, waiting) = (shared.id, waiting.id);

    store.save(&loaded).expect("save");
    let json = |text: &str| serde_json::from_str::<serde_json::Value>(text).expect("json");
    let mut expected = json(literal);
    expected["format_version"] = STORE_FORMAT_VERSION.into();
    assert_eq!(
        json(&fs::read_to_string(dir.join("tsk.json")).expect("live")),
        expected
    );
    assert_eq!(
        fs::read_to_string(dir.join("tsk.json.v10")).expect("v10 copy"),
        literal
    );
    loaded.undo().expect("the undo entry is live");
    let task = loaded.get(waiting).expect("task");
    assert_eq!((task.after.len(), &task.after_ids[..]), (0, &[shared][..]));
}

/// The literal v11 names of everything that says where an agent works.
#[test]
fn literal_v11_checkouts_round_trip_field_for_field() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let literal = include_str!("fixtures/checkout_store_v11.json");
    fs::write(dir.join("tsk.json"), literal).expect("install fixture");
    let store = TaskStore::new(&dir);
    let mut loaded = store.load().expect("load fixture");
    let id = loaded.tasks()[0].id;
    assert_eq!(loaded.tasks()[0].checkout, Some(CheckoutMode::Branch));
    store.save(&loaded).expect("save");
    let json = |text: &str| serde_json::from_str::<serde_json::Value>(text).expect("json");
    assert_eq!(
        json(&fs::read_to_string(dir.join("tsk.json")).expect("live")),
        json(literal)
    );
    loaded.undo().expect("the undo entry is live");
    let checkout = loaded.get(id).expect("task").checkout;
    assert_eq!(checkout, Some(CheckoutMode::Worktree));

    let mut document = json(literal);
    document["tasks"][0]["checkout"] = "somewhere".into();
    assert_store_document_refused_without_rewrite(document);
}

/// An older tsk must not open a store and drop what it does not know, wherever that is.
#[test]
fn an_unknown_field_of_a_checkout_or_an_origin_is_refused() {
    let project = "/tmp/example-project";
    type Place = fn(&mut serde_json::Value) -> &mut serde_json::Value;
    let places: [Place; 3] = [
        |record| &mut record["checkouts"]["devbox-664a1c4a"][1],
        |record| &mut record["local_checkouts"][0],
        |record| &mut record["origin"],
    ];
    for place in places {
        let literal = include_str!("fixtures/projects_store_v10.json");
        let mut document: serde_json::Value = serde_json::from_str(literal).expect("json");
        let known = place(&mut document["projects"][project]);
        assert!(known.is_object(), "{known}");
        known["from_a_newer_tsk"] = true.into();
        assert_store_document_refused_without_rewrite(document);
    }
}

/// A project that is on two other machines and not on this one is one project with one key, and
/// two processes that each add a checkout at once both keep theirs.
#[test]
fn a_project_on_two_other_machines_is_one_with_every_checkout() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let (first, second) = (TaskStore::new(&dir), TaskStore::new(&dir));
    let id = |id: &str| EnvId::parse(id).expect("id");
    let (vps, laptop) = (id("vps-1"), id("laptop-1"));
    let origin = |url: &str| RepositoryOrigin::of_url(url).expect("origin");

    let mut ours = DomainState::new();
    for env in [&vps, &laptop] {
        ours.register_environment(env, env.as_str()).expect("env");
    }
    let key = ours.add_neutral_project("App").expect("project");
    let of_vps = origin("git@example.com:Sam/App.git");
    ours.set_project_origin(&key, of_vps, false)
        .expect("origin");
    first.save(&ours).expect("save");
    let mut ours = first.load().expect("load");
    let mut theirs = second.load().expect("load");
    let add = |state: &mut DomainState, env: &EnvId, path: &str| {
        // Another machine finds the project by what its own clone says.
        let there = origin("https://sam:s3cret@example.com/Sam/App");
        let found = state.projects_with_origin(&there);
        assert_eq!(found, [key.as_str()]);
        assert_eq!(state.add_checkout(&key, Some(env), path), Ok(true));
    };
    add(&mut ours, &vps, "/srv/app");
    add(&mut ours, &vps, "/home/sam/.t3/worktrees/app/wt");
    first.reload_merge_save(&mut ours).expect("first save");
    add(&mut theirs, &laptop, "/Users/sam/app");
    add(&mut theirs, &vps, "/srv/app-again");
    second.reload_merge_save(&mut theirs).expect("second save");

    let scope = TaskScope::Project { path: key.clone() };
    let mut state = first.load().expect("reload");
    assert_eq!(state.projects().len(), 1);
    assert_eq!(
        state.checkouts_for(&scope, Some(&vps)),
        [
            "/srv/app",
            "/home/sam/.t3/worktrees/app/wt",
            "/srv/app-again"
        ]
    );
    assert_eq!(
        state.checkouts_for(&scope, Some(&laptop)),
        ["/Users/sam/app"]
    );
    for (env, path) in [
        (&vps, "/srv/app-again/"),
        (&laptop, "/Users/sam/app"),
        (&vps, "/home/sam/.t3/worktrees/app/wt"),
    ] {
        assert_eq!(state.project_at(env, path).as_ref(), Some(&key), "{path}");
    }
    // It is on neither machine more than on the other, and never on this one.
    assert_eq!(state.checkout_for(&scope, None), None);
    let both = TargetEnv::Ambiguous(vec![laptop.clone(), vps.clone()]);
    assert_eq!(state.target_for(&scope, None), both);
    let task = state
        .create("t", None, scope, ProvenanceOrigin::Manual, None)
        .expect("task");
    first.reload_merge_save(&mut state).expect("save");
    let state = first.load().expect("reload");
    let task = state.get(task).expect("task");
    assert_eq!(state.resolve_target_env(task), both);
}

/// Two writers that each note a checkout on one machine both keep theirs, after the one that was
/// there: its tasks run where they did.
#[test]
fn checkouts_two_writers_add_are_both_kept_behind_the_first() {
    let project = "/tmp/example-project";
    let env = EnvId::parse("devbox-664a1c4a").expect("id");
    let new = EnvId::parse("laptop-1").expect("id");
    let was = "/home/sam/example-project";
    for (env, expected) in [
        (&new, &["/one", "/two"][..]),
        (&env, &[was, "/one", "/two"][..]),
    ] {
        let dir = temp_state_dir();
        let _guard = TempDirGuard(dir.clone());
        let literal = include_str!("fixtures/environments_store_v9.json");
        fs::write(dir.join("tsk.json"), literal).expect("install fixture");
        let store = TaskStore::new(&dir);
        let mut seed = store.load().expect("load");
        seed.register_environment(&new, "laptop").expect("env");
        store.reload_merge_save(&mut seed).expect("seed");
        let mut writers = ["/one", "/two"].map(|path| (store.load().expect("load"), path));
        for (writer, path) in &mut writers {
            let added = writer.add_checkout(project, Some(env), path);
            assert_eq!(added, Ok(true));
        }
        for (mut writer, _) in writers {
            store.reload_merge_save(&mut writer).expect("save");
        }
        let state = store.load().expect("reload");
        let scope = TaskScope::Project {
            path: project.into(),
        };
        assert_eq!(state.checkouts_for(&scope, Some(env)), expected, "{env}");
    }
}

/// A board gets a generation when something first asks, keeps it through every save, and gets
/// another one with a restore: what was queued for the board before is not for this one.
#[test]
fn a_board_keeps_its_generation_until_a_restore() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    fs::write(
        dir.join("tsk.json"),
        include_str!("fixtures/environments_store_v9.json"),
    )
    .expect("install fixture");
    let store = TaskStore::new(&dir);
    // Open since before there was one.
    let mut open = store.load().expect("load");
    let before = store.load().expect("load");
    assert_eq!(before.board_generation(), None);
    let first = store.ensure_board_generation().expect("generation");
    let signature = store.state_signature();
    assert_eq!(store.ensure_board_generation(), Ok(first));
    assert_eq!(store.state_signature(), signature, "asking writes nothing");

    open.hide_assignee("dana");
    store.reload_merge_save(&mut open).expect("save");
    assert_eq!(open.board_generation(), Some(first));
    let mut look = before;
    look.merge_tasks_from_disk(&store.load().expect("load"));
    assert_eq!(look.board_generation(), Some(first));

    let restore = |document: &[u8]| {
        store
            .restore_document(document, SystemTime::now())
            .expect("restore");
        store.load().expect("load")
    };
    let json = |bytes: &[u8]| serde_json::from_slice::<serde_json::Value>(bytes).expect("json");
    let document = fs::read(dir.join("tsk.json")).expect("live");
    let restored = restore(&document).board_generation().expect("generation");
    assert_ne!(restored, first, "the very same document is another history");
    let mut live = json(&fs::read(dir.join("tsk.json")).expect("live"));
    live["board_generation"] = first.to_string().into();
    assert_eq!(live, json(&document), "nothing else changes");
    assert_ne!(
        restore(&document).board_generation(),
        Some(restored),
        "each restore begins its own"
    );

    // A document from before the board had one leaves it without: no known one matches that.
    let old = include_bytes!("fixtures/current_store_v9.json");
    assert_eq!(restore(old).board_generation(), None);
    let next = store.ensure_board_generation().expect("generation");
    assert!(next != first && next != restored);
}

/// A task made after one the board had not numbered yet runs after its number once a save gives
/// it one.
#[test]
fn a_prerequisite_named_by_id_gets_its_number_with_the_save() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);
    let mut state = DomainState::new();
    let mut add = |title: &str| {
        let origin = ProvenanceOrigin::Manual;
        let created = state.create(title, None, TaskScope::Global, origin, None);
        created.expect("task")
    };
    let (first, waiting) = (add("first"), add("waiting"));
    let elsewhere = Uuid::new_v4();
    for prerequisite in [first, elsewhere] {
        assert_eq!(state.add_after_id(waiting, prerequisite), Ok(true));
    }
    store.reload_merge_save(&mut state).expect("save");
    for state in [&state, &store.load().expect("load")] {
        let task = state.get(waiting).expect("task");
        assert_eq!(task.after, [1]);
        assert_eq!(task.after_ids, [elsewhere], "not on the board yet");
    }
    // The next save of the same state finds the task as it left it.
    state.set_status(first, HumanStatus::Started).expect("set");
    store.reload_merge_save(&mut state).expect("save again");
    let live = store.load().expect("load");
    assert_eq!(live.get(waiting).expect("task").after, [1]);
}

/// The undo entry keeps which environment a task had, through a save and a reload.
#[test]
fn undo_after_a_reload_returns_a_task_to_its_earlier_environment() {
    let id = |id: &str| EnvId::parse(id).expect("id");
    let (before, after) = (id("env-a"), id("env-b"));
    for changed in [Some(after.clone()), None] {
        let dir = temp_state_dir();
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut state = DomainState::new();
        for env in [&before, &after] {
            state.register_environment(env, env.as_str()).expect("env");
        }
        let task = state
            .create(
                "Move me",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        state
            .set_task_env(task, Some(before.clone()))
            .expect("start on env-a");
        store.save(&state).expect("save");

        let mut state = store.load().expect("load");
        assert_eq!(state.set_task_env(task, changed.clone()), Ok(true));
        store
            .reload_merge_save(&mut state)
            .expect("save the change");

        let mut state = store.load().expect("reload");
        assert_eq!(state.get(task).expect("task").env, changed);
        state.undo().expect("undo");
        store.reload_merge_save(&mut state).expect("save the undo");
        for state in [&state, &store.load().expect("reload")] {
            let task = state.get(task).expect("task");
            assert_eq!(task.env.as_ref(), Some(&before));
            let event = task.history.last().expect("event");
            assert_eq!(event.kind, TaskEventKind::EnvSet);
            assert_eq!(
                event.detail.as_ref().expect("detail").env.as_ref(),
                Some(&before)
            );
        }
    }
}

/// Two processes that loaded the same document each register a machine and a checkout: the
/// second save keeps the first one's, and how far the board applied an environment's changes.
#[test]
fn concurrent_environment_and_checkout_registrations_all_survive() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    fs::write(
        dir.join("tsk.json"),
        include_str!("fixtures/environments_store_v9.json"),
    )
    .expect("install fixture");
    let (first, second) = (TaskStore::new(&dir), TaskStore::new(&dir));
    let mut ours = first.load().expect("load");
    let mut theirs = second.load().expect("load");
    let id = |id: &str| EnvId::parse(id).expect("id");
    let project = "/tmp/example-project";

    ours.register_environment(&id("linux"), "linux")
        .expect("env");
    ours.add_checkout(project, Some(&id("linux")), "/srv/example")
        .expect("checkout");
    first.reload_merge_save(&mut ours).expect("first save");

    theirs
        .register_environment(&id("winbox"), "winbox")
        .expect("env");
    theirs
        .register_environment(&id("devbox-664a1c4a"), "renamed")
        .expect("rename");
    theirs
        .add_checkout(project, Some(&id("winbox")), r"C:\work\example")
        .expect("checkout");
    theirs.set_project_title(project, "Example").expect("title");
    second.reload_merge_save(&mut theirs).expect("second save");

    // A board that only looks takes them all in, and its next save drops none.
    first.reload_merge_save(&mut ours).expect("third save");
    for state in [&ours, &theirs, &first.load().expect("reload")] {
        let names: Vec<_> = state
            .environments()
            .iter()
            .map(|(id, record)| (id.as_str(), record.name.as_str(), record.applied_seq))
            .collect();
        assert_eq!(
            names,
            [
                ("devbox-664a1c4a", "renamed", 42),
                ("linux", "linux", 0),
                ("winbox", "winbox", 0)
            ]
        );
        let record = &state.projects()[project];
        assert_eq!(record.checkouts.len(), 3, "{record:?}");
        assert_eq!(record.default_env, Some(id("devbox-664a1c4a")));
        assert_eq!(record.title.as_deref(), Some("Example"));
        assert!(
            state
                .projects()
                .contains_key("tsk-env://devbox-664a1c4a/home/sam/only-there"),
            "a project with a checkout and no task keeps its record"
        );
    }
}

/// A v7 store migrates by its version alone: loading writes nothing, the first save keeps the
/// original as `tsk.json.v7`, and artifacts attached after that survive a reload.
#[test]
fn literal_v7_fixture_migrates_to_canonical_current_and_takes_artifacts() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let v7 = include_bytes!("fixtures/current_store_v7.json").to_vec();
    fs::write(dir.join("tsk.json"), &v7).expect("install v7 fixture");
    let store = TaskStore::new(&dir);

    let mut loaded = store.load().expect("load v7 fixture");
    assert_eq!(loaded.format_version(), STORE_FORMAT_VERSION);
    assert_eq!(fs::read(dir.join("tsk.json")).expect("untouched"), v7);
    assert!(!dir.join("tsk.json.v7").exists(), "a load writes no copy");

    store.save(&loaded).expect("save migrated state");
    assert_eq!(fs::read(dir.join("tsk.json.v7")).expect("v7 copy"), v7);
    assert_eq!(
        fs::read(dir.join("tsk.json")).expect("read live document"),
        platform_current_fixture(),
        "a v7 state must serialize as the canonical current format"
    );

    let id = loaded.tasks()[0].id;
    loaded
        .add_artifact(id, "https://example.com/pull/42", Some("PR #42"), 0, "you")
        .expect("add a URL");
    loaded
        .add_artifact(id, "https://example.com/run/7", None, 0, "claude")
        .expect("add another");
    store.save(&loaded).expect("save artifacts");
    let live: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("tsk.json")).expect("live")).expect("json");
    let wire = &live["tasks"][0]["artifacts"];
    assert_eq!(wire[0]["target"], "https://example.com/pull/42");
    assert_eq!(wire[0]["label"], "PR #42");
    assert!(
        wire[0].get("round").is_none() && wire[1].get("label").is_none(),
        "round 0 and a missing label write no key: {wire}"
    );
    let mut reloaded = store.load().expect("reload");
    assert_eq!(reloaded.tasks()[0].artifacts, loaded.tasks()[0].artifacts);
    // The undo entry is on the wire too.
    reloaded.undo().expect("undo the last add");
    assert_eq!(reloaded.get(id).expect("task").artifacts.len(), 1);
}

/// The literal v8 names of everything an artifact adds: the record on the task, its events, and
/// both undo entries. Renaming a field breaks this before it breaks a user's store.
#[test]
fn literal_v8_artifacts_events_and_undo_round_trip_field_for_field() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let literal = include_str!("fixtures/artifacts_store_v8.json");
    for name in [
        r#""artifacts":[{"target":"https://example.com/pull/42","label":"PR #42","by":"you","round":1,"at":["#,
        r#""kind":"artifact_added""#,
        r#""kind":"artifact_labeled""#,
        r#""detail":{"artifact":"https://example.com/pull/42","label":"PR #42"}"#,
        r#"{"edit_record":{"id":"#,
        r#"{"artifacts":{"id":"#,
    ] {
        assert!(literal.contains(name), "the fixture carries {name}");
    }
    fs::write(dir.join("tsk.json"), literal).expect("install fixture");
    let store = TaskStore::new(&dir);
    let mut loaded = store.load().expect("load fixture");
    store.save(&loaded).expect("save");
    let json = |text: &str| serde_json::from_str::<serde_json::Value>(text).expect("json");
    let mut expected = json(literal);
    expected["format_version"] = STORE_FORMAT_VERSION.into();
    assert_eq!(
        json(&fs::read_to_string(dir.join("tsk.json")).expect("live")),
        expected
    );
    // The entry is live, not just readable.
    loaded
        .undo()
        .expect("undo the second summary and its artifact");
    let task = &loaded.tasks()[0];
    let record = task.block.as_ref().expect("round");
    assert_eq!(record.done.as_deref(), Some("First summary"));
    assert_eq!(task.artifacts.len(), 1);
}

/// A v7 store with an untitled archived project record migrates to the current format, and the
/// archived project stays archived and untitled.
#[test]
fn a_v7_untitled_archived_project_stays_archived_and_untitled() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let mut document: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/current_store_v7.json")).expect("v7");
    document["projects"] = serde_json::json!({ "/tmp/example-project": { "archived": true } });
    let v7 = serde_json::to_vec_pretty(&document).expect("encode v7");
    fs::write(dir.join("tsk.json"), &v7).expect("install v7 fixture");
    let store = TaskStore::new(&dir);

    let loaded = store.load().expect("load v7 fixture");
    assert_eq!(loaded.format_version(), STORE_FORMAT_VERSION);
    assert!(loaded.is_project_archived("/tmp/example-project"));
    assert_eq!(loaded.project_title("/tmp/example-project"), None);
    store.save(&loaded).expect("save migrated state");
    assert_eq!(fs::read(dir.join("tsk.json.v7")).expect("v7 copy"), v7);
    let live: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("tsk.json")).expect("live")).expect("json");
    assert_eq!(live["format_version"], STORE_FORMAT_VERSION);
    assert_eq!(
        live["projects"],
        serde_json::json!({ "/tmp/example-project": { "archived": true } }),
        "an untitled record writes no title key"
    );
}

/// A titled project, archived or not, round-trips through the store document, and the title
/// is the only new key a record carries.
#[test]
fn project_titles_round_trip_through_the_store() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);
    let mut state = DomainState::new();
    for path in ["/w/site-a/wp-content", "/w/site-b/wp-content"] {
        state
            .create(
                "seed",
                None,
                TaskScope::Project { path: path.into() },
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
    }
    state
        .set_project_title("/w/site-a/wp-content", "Site A")
        .expect("title A");
    state
        .set_project_title("/w/site-b/wp-content", "Site B")
        .expect("title B");
    state
        .archive_project("/w/site-b/wp-content")
        .expect("archive B");
    store.save(&state).expect("save");

    let live: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("tsk.json")).expect("live")).expect("json");
    assert_eq!(
        live["projects"],
        serde_json::json!({
            "/w/site-a/wp-content": { "archived": false, "title": "Site A" },
            "/w/site-b/wp-content": { "archived": true, "title": "Site B" },
        })
    );
    let loaded = store.load().expect("reload");
    assert_eq!(loaded.project_title("/w/site-a/wp-content"), Some("Site A"));
    assert_eq!(loaded.project_title("/w/site-b/wp-content"), Some("Site B"));
    assert!(loaded.is_project_archived("/w/site-b/wp-content"));
}

/// A v6 store with no dispatch migrates by its version alone and keeps its original as
/// `tsk.json.v6`.
#[test]
fn literal_v6_fixture_migrates_to_canonical_current() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let v6 = include_bytes!("fixtures/current_store_v6.json").to_vec();
    fs::write(dir.join("tsk.json"), &v6).expect("install v6 fixture");
    let store = TaskStore::new(&dir);

    let loaded = store.load().expect("load v6 fixture");
    assert_eq!(loaded.format_version(), STORE_FORMAT_VERSION);
    assert_eq!(loaded.tasks()[0].block, None);
    assert!(loaded.tasks()[0].past_blocks.is_empty());

    store.save(&loaded).expect("save migrated state");
    assert_eq!(fs::read(dir.join("tsk.json.v6")).expect("v6 copy"), v6);
    assert_eq!(
        fs::read(dir.join("tsk.json")).expect("read live document"),
        platform_current_fixture(),
        "a v6 state must serialize as the canonical current format"
    );
    let reloaded = store.load().expect("reload");
    assert_eq!(
        reloaded.tasks(),
        loaded.tasks(),
        "v6 round-trips losslessly"
    );
}

/// A dispatch dev build wrote the v6 layout as v7, the number a released format also used.
/// It migrates like any v7 store: the first save writes the current wire and keeps the
/// original as `tsk.json.v7`.
#[test]
fn literal_dev_v7_fixture_migrates_to_the_current_format() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let v7 = include_bytes!("fixtures/dev_store_v7.json");
    fs::write(dir.join("tsk.json"), v7).expect("install dev v7 fixture");
    let store = TaskStore::new(&dir);

    let loaded = store.load().expect("load dev v7 fixture");
    assert_eq!(loaded.format_version(), STORE_FORMAT_VERSION);
    store.save(&loaded).expect("save");
    assert_eq!(fs::read(dir.join("tsk.json.v7")).expect("v7 copy"), v7);
    assert_eq!(
        fs::read(dir.join("tsk.json")).expect("read live document"),
        platform_current_fixture().as_slice(),
        "a dev v7 state must serialize as the canonical current format"
    );
}

/// A v6 task with no `after` key runs after nothing: it migrates with an empty `after`, which
/// stays off the wire, and a link set after migration round-trips.
#[test]
fn v6_tasks_without_after_migrate_and_a_link_round_trips() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let v6 = include_bytes!("fixtures/v6_store_done_without_previous.json");
    fs::write(dir.join("tsk.json"), v6).expect("install v6 fixture");
    let store = TaskStore::new(&dir);

    let mut loaded = store.load().expect("load v6 fixture");
    assert_eq!(loaded.format_version(), STORE_FORMAT_VERSION);
    assert!(loaded.tasks().iter().all(|task| task.after.is_empty()));
    store.save(&loaded).expect("save migrated state");
    assert_eq!(
        fs::read(dir.join("tsk.json.v6")).expect("read version backup"),
        v6.as_slice(),
        "the v6 document is backed up byte-identically"
    );
    assert_eq!(
        fs::read(dir.join("tsk.json")).expect("read migrated live document"),
        platform_current_fixture().as_slice(),
        "a v6 state must serialize as canonical platform v6"
    );

    let prerequisite = loaded
        .create(
            "prerequisite",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    let waiting = loaded
        .create(
            "waiting",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    store.reload_merge_save(&mut loaded).expect("number them");
    let number = loaded
        .get(prerequisite)
        .and_then(|task| task.number)
        .expect("number");
    loaded.set_after(waiting, &[number]).expect("set after");
    store.reload_merge_save(&mut loaded).expect("save the link");
    let reloaded = store.load().expect("reload v6");
    assert_eq!(reloaded.get(waiting).expect("task").after, vec![number]);
}

/// A v6 event with kind and time only migrates without an author or detail, renders on the
/// paper trail without who or what, and a change after migration records both.
#[test]
fn v6_events_without_author_render_without_who_or_what_and_new_events_carry_both() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    fs::write(
        dir.join("tsk.json"),
        include_bytes!("fixtures/v6_store_done_without_previous.json"),
    )
    .expect("install v6 fixture");
    let store = TaskStore::new(&dir);

    let mut loaded = store.load().expect("load v6");
    let task = loaded.tasks()[0].clone();
    assert!(!task.history.is_empty());
    assert!(task
        .history
        .iter()
        .all(|event| event.by.is_none() && event.detail.is_none()));
    let trail = tsk_tui::activity::paper_trail(&task);
    assert!(trail.iter().all(|entry| entry.by.is_none()), "{trail:?}");
    assert_eq!(
        trail.last().map(|entry| entry.text.as_str()),
        Some("created")
    );

    let from = task.status;
    let to = if from == HumanStatus::Ready {
        HumanStatus::Open
    } else {
        HumanStatus::Ready
    };
    loaded.set_status(task.id, to).expect("status");
    store.save(&loaded).expect("save");
    let reloaded = store.load().expect("reload v6");
    let event = reloaded.tasks()[0].history.last().cloned().expect("event");
    assert_eq!(event.by.as_deref(), Some("you"));
    assert_eq!(
        event.detail,
        Some(tsk_tui::domain::EventDetail::status(from, to))
    );
}

/// A v6 task in review with no round loads as in review on you with nothing recorded, and its
/// first review round after migration is round 1.
#[test]
fn v6_review_task_without_a_round_migrates_and_reads_as_review() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let mut v6: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/v6_store_done_without_previous.json"))
            .expect("v6 json");
    v6["tasks"][0]["status"] = serde_json::json!("review");
    fs::write(
        dir.join("tsk.json"),
        serde_json::to_vec_pretty(&v6).expect("encode"),
    )
    .expect("install v6 review document");
    let store = TaskStore::new(&dir);

    let mut loaded = store.load().expect("load v6 review document");
    let id = loaded.tasks()[0].id;
    assert_eq!(loaded.tasks()[0].status, HumanStatus::Review);
    assert_eq!(loaded.tasks()[0].block, None);
    loaded
        .review(
            id,
            tsk_tui::domain::ReviewDraft::from_input(
                Some("built it"),
                &["tests pass".into()],
                None,
                tsk_tui::domain::BlockOn::You,
            )
            .expect("draft"),
            "claude",
        )
        .expect("review");
    store.save(&loaded).expect("save");
    let reloaded = store.load().expect("reload v6");
    let round = reloaded.tasks()[0].block.clone().expect("open round");
    assert!(round.is_review());
    assert_eq!(round.round, 1);
    assert_eq!(round.done.as_deref(), Some("built it"));
    assert_eq!(
        reloaded.tasks()[0].block,
        loaded.tasks()[0].block,
        "v6 round-trips the round losslessly"
    );
}

#[test]
fn v6_blocked_task_without_a_block_migrates_and_reads_as_blocked() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let mut document: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/current_store_v6.json")).expect("v6 json");
    document["tasks"][0]["status"] = serde_json::json!("blocked");
    fs::write(
        dir.join("tsk.json"),
        serde_json::to_vec_pretty(&document).expect("encode"),
    )
    .expect("install blocked v6");
    let loaded = TaskStore::new(&dir).load().expect("load blocked v6");
    assert_eq!(loaded.tasks()[0].status, HumanStatus::Blocked);
    assert_eq!(loaded.tasks()[0].block, None);
}

#[test]
fn v5_batch_undo_round_trips_and_still_reverts_the_whole_completion() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);
    let mut state = DomainState::new();
    let first = state
        .create(
            "first",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create first");
    let second = state
        .create(
            "second",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create second");
    state
        .complete_batch(&[first, second])
        .expect("complete batch");
    store.save(&state).expect("save batch undo");

    let live: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("tsk.json")).expect("read live"))
            .expect("json");
    assert_eq!(live["format_version"], STORE_FORMAT_VERSION);
    assert!(live["undo_stack"][0].get("batch").is_some());

    let mut loaded = store.load().expect("load batch undo");
    loaded.undo().expect("undo reloaded batch");
    assert!([first, second]
        .into_iter()
        .all(|id| loaded.get(id).expect("task").status == HumanStatus::Open));
}

#[test]
fn notice_round_trips_with_its_n_number_and_no_t_number() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);
    let notice = store
        .locked_transition(|state| {
            state
                .create_notice(
                    "welcome",
                    "Welcome",
                    Some("hello".into()),
                    HumanStatus::Ready,
                    TaskScope::Global,
                    vec![("first".into(), true)],
                )
                .map_err(|error| error.to_string())
        })
        .expect("persist notice");

    let document: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("tsk.json")).expect("read live"))
            .expect("json");
    assert_eq!(document["next_notice_number"], 2);
    assert_eq!(document["next_task_number"], 1);
    assert_eq!(
        document["tasks"][0]["notice"],
        serde_json::json!({ "catalog_id": "welcome", "number": 1 })
    );
    assert!(document["tasks"][0].get("number").is_none());

    let loaded = store.load().expect("reload");
    let task = loaded.get(notice).expect("notice survives the reload");
    assert_eq!(task.board_identifier().as_deref(), Some("N1"));
    assert_eq!(task.number, None);
    assert_eq!(task.steps[0].text, "first");
    assert!(task.steps[0].done, "a pre-checked step survives the reload");
}

#[test]
fn every_removed_wire_token_is_refused_at_the_store_boundary() {
    for status in ["todo", "doing"] {
        let mut document = current_store_fixture();
        document["tasks"][0]["status"] = serde_json::json!(status);
        assert_store_document_refused_without_rewrite(document);
    }

    for kind in [
        "checklist_item_added",
        "checklist_item_checked",
        "checklist_item_unchecked",
        "checklist_item_renamed",
        "checklist_item_removed",
        "parked",
        "agent_linked",
        "agent_unlinked",
    ] {
        let mut document = current_store_fixture();
        document["tasks"][0]["history"][0]["kind"] = serde_json::json!(kind);
        assert_store_document_refused_without_rewrite(document);
    }

    for field in ["checklist", "capsule", "agent_meta", "last_observed"] {
        let mut document = current_store_fixture();
        document["tasks"][0][field] = serde_json::Value::Null;
        assert_store_document_refused_without_rewrite(document);
    }

    let mut document = current_store_fixture();
    document["active_attempts"] = serde_json::json!([]);
    assert_store_document_refused_without_rewrite(document);
}

#[test]
fn thread_round_trips_through_save_and_load() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);
    let mut state = DomainState::new();
    let id = state
        .create(
            "Threaded task",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create task");
    state
        .edit(
            id,
            "Threaded task",
            None,
            TaskScope::Global,
            Some("release-2026".into()),
        )
        .expect("attach thread");

    store.save(&state).expect("save threaded task");
    let loaded = store.load().expect("reload threaded task");
    assert_eq!(
        loaded.get(id).and_then(|task| task.thread.as_deref()),
        Some("release-2026")
    );
}

#[test]
fn edit_with_thread_persists_through_one_locked_merge() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);
    let mut seed = DomainState::new();
    let id = seed
        .create(
            "Merge thread",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create task");
    store.save(&seed).expect("seed task");

    let mut local = store.load().expect("load local task");
    local
        .edit(
            id,
            "Merge thread",
            None,
            TaskScope::Global,
            Some("release-2026".into()),
        )
        .expect("edit thread");
    store
        .reload_merge_save(&mut local)
        .expect("one locked merge persists thread edit");

    assert_eq!(
        local.get(id).and_then(|task| task.thread.as_deref()),
        Some("release-2026")
    );
    assert_eq!(
        store
            .load()
            .expect("reload merged state")
            .get(id)
            .and_then(|task| task.thread.as_deref()),
        Some("release-2026")
    );
}

#[test]
fn conflicting_concurrent_thread_edits_reject_via_revision_guard() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);
    let mut seed = DomainState::new();
    let id = seed
        .create(
            "Conflicting threads",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create task");
    store.save(&seed).expect("seed task");

    let mut local = store.load().expect("load local writer");
    let mut concurrent = store.load().expect("load concurrent writer");
    local
        .edit(
            id,
            "Conflicting threads",
            None,
            TaskScope::Global,
            Some("local".into()),
        )
        .expect("stage local thread edit");
    concurrent
        .edit(
            id,
            "Conflicting threads",
            None,
            TaskScope::Global,
            Some("concurrent".into()),
        )
        .expect("stage concurrent thread edit");
    store.save(&concurrent).expect("save concurrent edit");

    let error = store
        .reload_merge_save(&mut local)
        .expect_err("divergent thread edits must conflict");
    assert!(error.to_string().contains("changed during save"));
    assert_eq!(
        store
            .load()
            .expect("reload durable concurrent edit")
            .get(id)
            .and_then(|task| task.thread.as_deref()),
        Some("concurrent")
    );
}

#[test]
fn steps_round_trip_preserves_identity_flags_and_order() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);

    let mut state = DomainState::new();
    let id = state
        .create(
            "Steps round trip",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create task");
    let first = state.add_step(id, "First").expect("add first");
    let second = state.add_step(id, "Second").expect("add second");
    let third = state.add_step(id, "Third").expect("add third");
    state.toggle_step(id, first).expect("toggle first done");
    state.toggle_step(id, third).expect("toggle third done");

    store.save(&state).expect("save steps state");

    let loaded = store.load().expect("reload steps state");
    let task = loaded.get(id).expect("task survives reload");
    assert_eq!(
        task.steps,
        vec![
            Step {
                id: first,
                text: "First".into(),
                done: true,
            },
            Step {
                id: second,
                text: "Second".into(),
                done: false,
            },
            Step {
                id: third,
                text: "Third".into(),
                done: true,
            },
        ],
        "identity, text, done flag, and order must round-trip unchanged"
    );
}

#[test]
fn save_then_load_preserves_task_id_title_status_and_events() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());

    let mut state = DomainState::new();
    let id = state
        .create(
            "Fix flake",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create task");

    {
        let store = TaskStore::new(&dir);
        store.save(&state).expect("save domain state");
    } // drop store

    let store = TaskStore::new(&dir);
    let loaded = store.load().expect("load after drop");
    let task = loaded.get(id).expect("task present after reload");
    assert_eq!(task.id, id);
    assert_eq!(task.title, "Fix flake");
    assert_eq!(task.status, HumanStatus::Open);
    assert!(
        task.history
            .iter()
            .any(|e| e.kind == TaskEventKind::Created),
        "Created event must survive reload"
    );
}

#[test]
fn two_writers_merge_save_do_not_lose_tasks() {
    // Simulate: store has task A; second writer with B-only local merge-saves; both remain.
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);

    let mut writer_a = DomainState::new();
    let id_a = writer_a
        .create(
            "Task A",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create A");
    store.save(&writer_a).expect("writer A save");

    let mut writer_b = DomainState::new();
    let id_b = writer_b
        .create(
            "Task B",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Capture,
            None,
        )
        .expect("create B");
    store
        .reload_merge_save(&mut writer_b)
        .expect("writer B merge-save");

    assert!(writer_b.get(id_a).is_some(), "A must survive merge");
    assert!(writer_b.get(id_b).is_some(), "B must survive merge");

    let loaded = store.load().expect("final load");
    assert_eq!(loaded.tasks().len(), 2);
    assert!(loaded.get(id_a).is_some());
    assert!(loaded.get(id_b).is_some());
}

#[test]
fn stale_undo_refuses_newer_task_revision_without_popping_newer_state() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);

    let mut stale_writer = DomainState::new();
    let id = stale_writer
        .create(
            "Concurrent task",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create task");
    stale_writer.complete(id).expect("complete task");
    store.save(&stale_writer).expect("save undoable action");
    // A successful durable save clears the transient merge intent on reload. The stale
    // writer now represents an unchanged board snapshot carrying its guarded Undo entry.
    stale_writer = store.load().expect("reload persisted undoable action");

    let mut newer_writer = store.load().expect("load concurrent writer");
    std::thread::sleep(std::time::Duration::from_millis(5));
    newer_writer
        .edit(
            id,
            "Changed concurrently",
            Some("newer notes".into()),
            TaskScope::Global,
            None,
        )
        .expect("newer semantic mutation");
    store.save(&newer_writer).expect("save newer task revision");

    store
        .reload_merge_save(&mut stale_writer)
        .expect("merge newer durable state");
    let newer_task = stale_writer.get(id).expect("merged task").clone();

    let error = stale_writer.undo().expect_err("stale undo must be refused");
    assert!(error.to_string().contains("changed since"));
    assert_eq!(stale_writer.get(id), Some(&newer_task));

    let repeated = stale_writer
        .undo()
        .expect_err("refused undo entry remains guarded");
    assert_eq!(repeated, error);
    assert_eq!(stale_writer.get(id), Some(&newer_task));
}

#[test]
fn reload_merge_save_keeps_numbers_and_counter_across_another_writer() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);
    let mut local = DomainState::new();
    let mine = local
        .create(
            "mine",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create mine");
    store.reload_merge_save(&mut local).expect("persist mine");
    let mine_number = local
        .get(mine)
        .and_then(|task| task.number)
        .expect("synced number");

    store
        .locked_transition(|state| {
            state
                .create(
                    "theirs",
                    None,
                    TaskScope::Global,
                    ProvenanceOrigin::Manual,
                    None,
                )
                .map_err(|error| error.to_string())
        })
        .expect("another writer persists");
    store
        .locked_transition(|state| {
            // Gaps are valid: a merge must retain a counter ahead of every assigned number.
            state.next_task_number = 10;
            Ok(())
        })
        .expect("advance counter");

    local
        .set_status(mine, HumanStatus::Started)
        .expect("change mine");
    store.reload_merge_save(&mut local).expect("persist status");
    assert_eq!(
        local.get(mine).and_then(|task| task.number),
        Some(mine_number)
    );
    let after_status = store.load().expect("load");
    assert_eq!(
        after_status.get(mine).and_then(|task| task.number),
        Some(mine_number)
    );
    assert_eq!(
        after_status.next_task_number, 10,
        "merge must retain the disk counter"
    );

    let later = local
        .create(
            "later",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create later");
    store.reload_merge_save(&mut local).expect("persist later");
    assert_eq!(local.get(later).and_then(|task| task.number), Some(10));
}

#[test]
fn overlapping_creates_under_lock_receive_distinct_numbers() {
    const WRITERS: usize = 8;
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);
    let barrier = Arc::new(Barrier::new(WRITERS));
    let ids = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..WRITERS)
            .map(|writer| {
                let store = store.clone();
                let barrier = Arc::clone(&barrier);
                scope.spawn(move || {
                    barrier.wait();
                    store.locked_transition(|state| {
                        state
                            .create(
                                format!("writer {writer}"),
                                None,
                                TaskScope::Global,
                                ProvenanceOrigin::Manual,
                                None,
                            )
                            .map_err(|error| error.to_string())
                    })
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("writer thread").expect("create"))
            .collect::<Vec<_>>()
    });
    let state = store.load().expect("load");
    let numbers: HashSet<u64> = ids
        .iter()
        .map(|&id| state.get(id).and_then(|task| task.number).expect("number"))
        .collect();
    assert_eq!(state.tasks().len(), WRITERS);
    assert_eq!(numbers.len(), WRITERS);
}

#[test]
fn archive_flag_survives_save_and_load() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);
    let mut state = DomainState::new();
    let kept = state
        .create(
            "Kept open",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create kept task");
    let filed = state
        .create(
            "Filed away",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create filed task");
    state.archive_task(filed).expect("archive one task");

    store.save(&state).expect("save archived state");
    let loaded = store.load().expect("reload archived state");
    let filed_task = loaded.get(filed).expect("archived task survives reload");
    assert!(filed_task.archived);
    assert_eq!(filed_task.status, HumanStatus::Open, "status is untouched");
    assert!(
        !loaded
            .get(kept)
            .expect("kept task survives reload")
            .archived
    );

    // An unarchived task serialises without an archived key.
    let document: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("tsk.json")).expect("read live"))
            .expect("json");
    let tasks = document["tasks"].as_array().expect("tasks array");
    assert_eq!(tasks.len(), 2);
    assert!(!tasks[0]
        .as_object()
        .expect("task object")
        .contains_key("archived"));
    assert_eq!(tasks[1]["archived"], serde_json::json!(true));
}

#[test]
fn reload_merge_save_keeps_a_sibling_writers_project_record_and_applies_the_local_intent() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);
    let mut seed = DomainState::new();
    for path in ["/repos/p", "/repos/q"] {
        seed.create(
            "seed",
            None,
            TaskScope::Project {
                path: path.to_string(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create seed task");
    }
    store.save(&seed).expect("seed two projects");

    // Writer A's snapshot is stale: taken before writer B archives Q on disk.
    let mut a = store.load().expect("stale writer A");
    let mut b = store.load().expect("writer B");
    b.archive_project("/repos/q").expect("B archives Q");
    store.save(&b).expect("B persists the Q record");

    // A archives P against its stale (empty) map, then merge-saves: the disk map
    // replaces A's, A's own intent is re-applied, and B's record survives.
    a.archive_project("/repos/p").expect("A archives P");
    store.reload_merge_save(&mut a).expect("A merge-save");
    let disk = store.load().expect("reload");
    assert_eq!(
        disk.archived_projects(),
        std::collections::BTreeSet::from(["/repos/p".to_string(), "/repos/q".to_string()]),
        "both records are on disk after the merge"
    );

    // A unarchives P through a locked merge: a plain union would resurrect it, the
    // recorded intent must win.
    a.unarchive_project("/repos/p").expect("A unarchives P");
    store
        .reload_merge_save(&mut a)
        .expect("A merge-save unarchive");
    let disk = store.load().expect("reload");
    assert_eq!(
        disk.archived_projects(),
        std::collections::BTreeSet::from(["/repos/q".to_string()]),
        "only Q remains on disk"
    );
}

#[test]
fn noncurrent_store_is_refused_without_rewriting_the_file() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let document = serde_json::json!({ "format_version": 19, "next_task_number": 2, "tasks": [], "undo_stack": [] });
    let bytes = serde_json::to_vec_pretty(&document).expect("json");
    fs::write(dir.join("tsk.json"), &bytes).expect("write noncurrent store");
    let error = TaskStore::new(&dir)
        .save(&DomainState::new())
        .expect_err("current writer refuses noncurrent store");
    assert!(error.to_string().contains("expected 11"));
    assert_eq!(fs::read(dir.join("tsk.json")).expect("read"), bytes);
}

#[test]
fn v1_migration_strips_defensive_archived_keys() {
    // A v1 binary never wrote an archived key; the chain removes one defensively so
    // "a v1 document has no archived tasks" holds literally after the load.
    let mut document: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/current_store_v1.json"))
            .expect("v1 fixture is valid JSON");
    assert_eq!(document["format_version"], 1);
    document["tasks"][0]["archived"] = serde_json::json!(true);

    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    fs::write(
        dir.join("tsk.json"),
        serde_json::to_vec_pretty(&document).expect("encode v1 with archived key"),
    )
    .expect("install document");

    let state = TaskStore::new(&dir)
        .load()
        .expect("load v1 through the chain");
    assert_eq!(state.format_version(), STORE_FORMAT_VERSION);
    let task = state.tasks().first().expect("fixture task");
    assert!(
        !task.archived,
        "migration must strip the defensive archived key"
    );
    assert_eq!(task.status, HumanStatus::Done, "status is untouched");
}

/// A v6 store with everything optional populated (assignee, base, a live dispatch record, an
/// open block with options and a reply, two review rounds, authored and detailed events, steps,
/// an archived project, a batch undo entry) migrates losslessly: the first save writes it back
/// unchanged but for the version and the dispatch host, and backs up the original
/// byte-identically.
#[test]
fn populated_v6_fixture_round_trips_losslessly() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let v6 = include_str!("fixtures/v6_populated_store_from_dev_v10.json");
    fs::write(dir.join("tsk.json"), v6).expect("install populated v6 fixture");
    let store = TaskStore::new(&dir);

    let loaded = store.load().expect("load populated v6 fixture");
    assert_eq!(loaded.format_version(), STORE_FORMAT_VERSION);
    let task = loaded
        .tasks()
        .iter()
        .find(|task| task.number == Some(1))
        .expect("T1");
    assert!(task.dispatch.is_some() && task.assignee.is_some() && task.base.is_some());
    store.save(&loaded).expect("save migrated state");
    assert_eq!(
        fs::read_to_string(dir.join("tsk.json.v6")).expect("read version backup"),
        v6,
        "the v6 document is backed up byte-identically"
    );
    let saved: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(dir.join("tsk.json")).expect("read migrated live document"),
    )
    .expect("json");
    let mut expected: serde_json::Value = serde_json::from_str(v6).expect("json");
    expected["format_version"] = STORE_FORMAT_VERSION.into();
    with_complete_previous_open(&mut expected);
    with_dispatch_host(&mut expected);
    assert_eq!(
        saved, expected,
        "nothing but the version and each done's undo status change"
    );
}

/// A pre-host dispatch record (v6, or a dispatch dev v7) gains `host: herdr`, and its `herdr_workspace_id` becomes
/// `session`.
fn with_dispatch_host(document: &mut serde_json::Value) {
    for task in document["tasks"].as_array_mut().expect("tasks") {
        if let Some(record) = task.get_mut("dispatch").and_then(|d| d.as_object_mut()) {
            let session = record.remove("herdr_workspace_id").expect("pre-v16 record");
            record.insert("host".into(), "herdr".into());
            record.insert("session".into(), session);
        }
    }
}

/// A pre-v13 done's undo entry gains the status it restores, `open`: where its undo always went.
fn with_complete_previous_open(document: &mut serde_json::Value) {
    fn walk(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                if let Some(serde_json::Value::Object(complete)) = map.get_mut("complete") {
                    let id = complete.remove("id").expect("complete id");
                    let revision = complete
                        .remove("expected_revision")
                        .expect("complete revision");
                    complete.insert("id".into(), id);
                    complete.insert("previous".into(), "open".into());
                    complete.insert("expected_revision".into(), revision);
                }
                map.values_mut().for_each(walk);
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(walk),
            _ => {}
        }
    }
    walk(&mut document["undo_stack"]);
}

/// A v6 store whose replies carry no `sent` marker: they migrate as not yet delivered, so the
/// record's unblock or send-back delivers them, and the first save writes the document back
/// unchanged but for the version after backing up the original byte-identically.
#[test]
fn v6_replies_without_sent_migrate_as_not_yet_sent() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let mut document: serde_json::Value = serde_json::from_str(include_str!(
        "fixtures/v6_populated_store_from_dev_v10.json"
    ))
    .expect("json");
    document["format_version"] = 6.into();
    let v6 = serde_json::to_string_pretty(&document).expect("encode v6");
    assert!(!v6.contains("\"sent\""), "a v6 document has no sent marker");
    fs::write(dir.join("tsk.json"), &v6).expect("install v6 document");
    let store = TaskStore::new(&dir);

    let loaded = store.load().expect("load v6");
    assert_eq!(loaded.format_version(), STORE_FORMAT_VERSION);
    let replies: Vec<_> = loaded
        .tasks()
        .iter()
        .filter_map(|task| task.block.as_ref())
        .flat_map(|block| block.replies.iter())
        .collect();
    assert!(!replies.is_empty(), "the fixture holds a reply");
    assert!(replies.iter().all(|reply| !reply.sent));
    let block = loaded
        .tasks()
        .iter()
        .find_map(|task| {
            task.block
                .as_ref()
                .filter(|block| !block.replies.is_empty())
        })
        .expect("open block with replies");
    let owner_replies = block
        .replies
        .iter()
        .filter(|reply| reply.is_owner() && !reply.deleted)
        .count();
    assert_eq!(block.owner_entries().len(), owner_replies);

    store.save(&loaded).expect("save migrated state");
    assert_eq!(
        fs::read_to_string(dir.join("tsk.json.v6")).expect("read version backup"),
        v6,
        "the v6 document is backed up byte-identically"
    );
    let saved: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(dir.join("tsk.json")).expect("read migrated live document"),
    )
    .expect("json");
    let mut expected = document;
    expected["format_version"] = STORE_FORMAT_VERSION.into();
    with_complete_previous_open(&mut expected);
    with_dispatch_host(&mut expected);
    assert_eq!(
        saved, expected,
        "nothing but the version and each done's undo status change"
    );
}

/// A v6 done's undo entry with no previous status migrates as `open`, so undo goes
/// back to the inbox as it did before, and the first save writes the canonical current wire after
/// backing up the original byte-identically.
#[test]
fn v6_done_without_previous_status_undoes_to_open() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let v6 = include_bytes!("fixtures/v6_store_done_without_previous.json");
    assert!(
        !String::from_utf8_lossy(v6).contains("\"previous\""),
        "a v6 done's undo entry has no previous status"
    );
    fs::write(dir.join("tsk.json"), v6).expect("install v6 fixture");
    let store = TaskStore::new(&dir);

    let loaded = store.load().expect("load v6 fixture");
    assert_eq!(loaded.format_version(), STORE_FORMAT_VERSION);
    store.save(&loaded).expect("save migrated state");
    assert_eq!(
        fs::read(dir.join("tsk.json.v6")).expect("read version backup"),
        v6.as_slice(),
        "the v6 document is backed up byte-identically"
    );
    assert_eq!(
        fs::read(dir.join("tsk.json")).expect("read migrated live document"),
        platform_current_fixture().as_slice(),
        "a v6 state must serialize as canonical platform v6"
    );

    let mut reloaded = store.load().expect("reload v6");
    let id = reloaded.tasks()[0].id;
    assert_eq!(
        reloaded.get(id).expect("fixture task").status,
        HumanStatus::Done
    );
    reloaded.undo().expect("undo the migrated done");
    assert_eq!(
        reloaded.get(id).expect("fixture task").status,
        HumanStatus::Open,
        "a pre-v13 done undoes to open"
    );
}

/// A v6 assignee and its assignment undo with no kind both read as an agent profile, the
/// only kind there was, so a migrated task still dispatches. The first save writes the current format with no
/// kind keys at all, and a person assignee round-trips with its kind.
#[test]
fn v6_assignees_without_kind_migrate_as_agents_and_a_person_round_trips() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let mut v6: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/current_store_v6.json")).expect("v6 json");
    v6["tasks"][0]["assignee"] = serde_json::json!("claude");
    v6["undo_stack"] = serde_json::json!([{
        "assign": {
            "id": "11111111-1111-4111-8111-111111111111",
            "previous": "pi",
            "expected_revision": "22222222-2222-4222-8222-222222222222"
        }
    }]);
    fs::write(
        dir.join("tsk.json"),
        serde_json::to_vec_pretty(&v6).expect("encode"),
    )
    .expect("install v6 document");
    let store = TaskStore::new(&dir);

    let mut loaded = store.load().expect("load v6");
    let id = loaded.tasks()[0].id;
    assert_eq!(
        loaded.get(id).expect("task").assignee_kind,
        tsk_tui::domain::AssigneeKind::Agent
    );
    assert_eq!(
        loaded.get(id).expect("task").agent_assignee(),
        Some("claude")
    );
    store.save(&loaded).expect("save v6");
    let live = fs::read_to_string(dir.join("tsk.json")).expect("read live");
    assert!(!live.contains("assignee_kind"), "{live}");
    assert!(!live.contains("previous_kind"), "{live}");

    loaded.undo().expect("undo the migrated assignment");
    assert_eq!(
        loaded.get(id).expect("task").assigned(),
        Some(tsk_tui::domain::Assignee::agent("pi"))
    );

    loaded
        .assign(id, Some(tsk_tui::domain::Assignee::person("dana")))
        .expect("assign a person");
    store.save(&loaded).expect("save person");
    let reloaded = store.load().expect("reload");
    assert_eq!(
        reloaded.get(id).expect("task").assigned(),
        Some(tsk_tui::domain::Assignee::person("dana"))
    );
    assert_eq!(reloaded.get(id).expect("task").agent_assignee(), None);
}

/// A v6 document that hides no name migrates, backs up byte-identically, and saves as the
/// canonical current wire. A hidden name then round-trips, and its undo survives the reload.
#[test]
fn v6_store_without_hidden_names_migrates_and_a_hidden_name_round_trips() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let v6 = include_bytes!("fixtures/current_store_v6.json");
    fs::write(dir.join("tsk.json"), v6).expect("install v6 fixture");
    let store = TaskStore::new(&dir);

    let mut loaded = store.load().expect("load v6");
    assert_eq!(loaded.format_version(), STORE_FORMAT_VERSION);
    assert!(loaded.hidden_assignees().is_empty());
    store.save(&loaded).expect("save migrated state");
    assert_eq!(
        fs::read(dir.join("tsk.json.v6")).expect("read version backup"),
        v6.as_slice(),
        "the v6 original is backed up byte-identically"
    );
    assert_eq!(
        fs::read(dir.join("tsk.json")).expect("read migrated live document"),
        platform_current_fixture().as_slice(),
        "a v6 state must serialize as canonical platform v6"
    );

    assert!(loaded.hide_assignee("dnaa"));
    store.save(&loaded).expect("save the hidden name");
    let live: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("tsk.json")).expect("read live"))
            .expect("json");
    assert_eq!(live["hidden_assignees"], serde_json::json!(["dnaa"]));
    let top = live["undo_stack"]
        .as_array()
        .and_then(|stack| stack.last())
        .expect("an undo entry");
    assert_eq!(top["hide_assignee"]["name"], "dnaa");

    let mut reloaded = store.load().expect("reload v6");
    assert!(reloaded.hidden_assignees().contains("dnaa"));
    reloaded.undo().expect("undo the hide");
    assert!(reloaded.hidden_assignees().is_empty());
}

/// Two writers: a hide and an unhide this process has not saved yet survive a merge with a
/// disk copy another writer saved meanwhile, and the other writer's hide is kept.
#[test]
fn reload_merge_save_keeps_hidden_names_from_both_writers() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);
    let mut seed = DomainState::new();
    let id = seed
        .create(
            "Seed",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create seed task");
    store.save(&seed).expect("seed");

    let mut a = store.load().expect("stale writer A");
    let mut b = store.load().expect("writer B");
    b.hide_assignee("sam");
    store.save(&b).expect("B hides sam");

    a.hide_assignee("dana");
    store.reload_merge_save(&mut a).expect("A merge-save");
    let disk = store.load().expect("reload");
    assert_eq!(
        disk.hidden_assignees(),
        &std::collections::BTreeSet::from(["dana".to_string(), "sam".to_string()]),
        "both hides are on disk"
    );

    // A assigns sam again, which unhides it: a plain union with disk would bring it back.
    a.assign(id, Some(tsk_tui::domain::Assignee::person("sam")))
        .expect("assign sam");
    store
        .reload_merge_save(&mut a)
        .expect("A merge-save unhide");
    let disk = store.load().expect("reload");
    assert_eq!(
        disk.hidden_assignees(),
        &std::collections::BTreeSet::from(["dana".to_string()]),
        "the unhide wins over the disk copy"
    );
}

/// Assigning a removed name puts it back on the list inside the assignment's undo: one `ctrl+u`
/// unassigns and hides it again, and the next undoes the removal, across saves. Assigning a
/// name the task already has only shows it again, as its own undo entry; with the name shown
/// already, it records nothing.
#[test]
fn assigning_a_removed_name_shows_it_inside_the_assignment_undo() {
    use tsk_tui::domain::Assignee;
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);
    let mut state = DomainState::new();
    let kept = state
        .create(
            "Kept",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    let fresh = state
        .create(
            "Fresh",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    state
        .assign(kept, Some(Assignee::person("dana")))
        .expect("assign dana");
    assert!(state.hide_assignee("dana"));
    store.reload_merge_save(&mut state).expect("save the hide");

    state
        .assign(fresh, Some(Assignee::person("dana")))
        .expect("assign dana again");
    assert!(state.hidden_assignees().is_empty());
    store
        .reload_merge_save(&mut state)
        .expect("save the assignment");
    let mut state = store.load().expect("reload");
    state.undo().expect("undo the assignment");
    assert_eq!(state.get(fresh).expect("task").assignee, None);
    assert!(state.hidden_assignees().contains("dana"), "hidden again");
    store.reload_merge_save(&mut state).expect("save the undo");
    let mut state = store.load().expect("reload");
    state.undo().expect("undo the removal");
    assert!(
        state.hidden_assignees().is_empty(),
        "the removal undoes next"
    );

    // The task already has the name: only the list changes, and undo hides it again.
    assert!(state.hide_assignee("dana"));
    let before = undo_top(&state);
    assert!(state
        .assign(kept, Some(Assignee::person("dana")))
        .expect("same name"));
    assert!(state.hidden_assignees().is_empty());
    state.undo().expect("undo the re-show");
    assert!(state.hidden_assignees().contains("dana"));
    assert_eq!(undo_top(&state), before, "nothing else undone");
    state.undo().expect("undo the removal");
    let top = undo_top(&state);
    assert!(!state
        .assign(kept, Some(Assignee::person("dana")))
        .expect("nothing to do"));
    assert_eq!(undo_top(&state), top, "no entry for no change");
}

/// An undone removal stays undone through a save: the disk copy of its entry is not merged
/// back, so a later `ctrl+u` has nothing to replay.
#[test]
fn an_undone_removal_is_not_merged_back_from_disk() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);
    let mut state = DomainState::new();
    assert!(state.hide_assignee("dnaa"));
    store.reload_merge_save(&mut state).expect("save the hide");
    state.undo().expect("undo the hide");
    store.reload_merge_save(&mut state).expect("save the undo");
    assert_eq!(undo_top(&state), serde_json::Value::Null);
    state.undo().expect("nothing to undo");
    assert!(state.hidden_assignees().is_empty());
    assert_eq!(
        undo_top(&store.load().expect("reload")),
        serde_json::Value::Null
    );
}

/// Every way of assigning a person puts a removed name back: a new task, the CLI edit, and the
/// task page's edit.
#[test]
fn every_assignment_path_shows_a_removed_name() {
    use tsk_tui::domain::Assignee;
    let dana = || Some(Assignee::person("dana"));
    let mut state = DomainState::new();
    assert!(state.hide_assignee("dana"));
    state
        .create_configured(
            "New",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
            dana(),
            None,
        )
        .expect("create");
    assert!(state.hidden_assignees().is_empty(), "create");

    let id = state
        .create(
            "Edited",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    assert!(state.hide_assignee("dana"));
    state
        .edit_with_assignee_and_base(id, "Edited", None, TaskScope::Global, None, dana(), None)
        .expect("cli edit");
    assert!(state.hidden_assignees().is_empty(), "cli edit");

    let id = state
        .create(
            "Paged",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    assert!(state.hide_assignee("dana"));
    state
        .edit_task(
            id,
            &TaskEdit {
                assignee: Some(dana()),
                ..TaskEdit::default()
            },
        )
        .expect("page edit");
    assert!(state.hidden_assignees().is_empty(), "page edit");
}

/// Two boards: one removes a name and saves, the other (loaded before) assigns that name and
/// merge-saves. The assignment wins: the name is back on the list on disk.
#[test]
fn an_assignment_merged_after_another_writers_removal_shows_the_name() {
    use tsk_tui::domain::Assignee;
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);
    let mut seed = DomainState::new();
    let id = seed
        .create(
            "Seed",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    store.save(&seed).expect("seed");

    let mut a = store.load().expect("writer A");
    let mut b = store.load().expect("writer B");
    assert!(b.hide_assignee("dana"));
    store.save(&b).expect("B hides dana");

    a.assign(id, Some(Assignee::person("dana")))
        .expect("A assigns dana");
    store.reload_merge_save(&mut a).expect("A merge-save");
    assert!(
        store.load().expect("reload").hidden_assignees().is_empty(),
        "the assignment shows the name again"
    );
}

/// The top undo entry as stored, or null.
fn undo_top(state: &DomainState) -> serde_json::Value {
    serde_json::to_value(state).expect("state serializes")["undo_stack"]
        .as_array()
        .and_then(|stack| stack.last().cloned())
        .unwrap_or_default()
}

/// Removing a name again after an assignment re-showed it keeps that assignment undoable
/// through a save: `ctrl+u` undoes the removal, then the assignment.
#[test]
fn removing_a_reshown_name_keeps_the_assignment_undoable_across_a_save() {
    use tsk_tui::domain::Assignee;
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);
    let mut state = DomainState::new();
    let id = state
        .create(
            "T5",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    assert!(state.hide_assignee("dnaa"));
    store.reload_merge_save(&mut state).expect("save the hide");
    state
        .assign(id, Some(Assignee::person("dnaa")))
        .expect("assign dnaa");
    assert!(state.hide_assignee("dnaa"), "removed again");
    store.reload_merge_save(&mut state).expect("save");
    let mut state = store.load().expect("reload");

    state.undo().expect("undo the second removal");
    assert!(state.hidden_assignees().is_empty());
    assert_eq!(
        state.get(id).expect("task").assigned(),
        Some(Assignee::person("dnaa"))
    );
    state.undo().expect("undo the assignment");
    assert_eq!(state.get(id).expect("task").assignee, None, "unassigned");
}

/// Editing a task that already carries a removed name, from the task page or `tsk edit
/// --title`, leaves the name off the list: only a change to that name shows it.
#[test]
fn editing_a_task_that_keeps_a_removed_name_leaves_it_hidden() {
    use tsk_tui::domain::Assignee;
    let dnaa = || Some(Assignee::person("dnaa"));
    let mut state = DomainState::new();
    let id = state
        .create(
            "T11",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    state.assign(id, dnaa()).expect("assign");
    assert!(state.hide_assignee("dnaa"));
    state
        .edit_task(
            id,
            &TaskEdit {
                notes: Some(Some("new notes".into())),
                assignee: Some(dnaa()),
                ..TaskEdit::default()
            },
        )
        .expect("page edit");
    assert!(state.hidden_assignees().contains("dnaa"), "page edit");
    state
        .edit_with_assignee_and_base(
            id,
            "T11 renamed",
            None,
            TaskScope::Global,
            None,
            dnaa(),
            None,
        )
        .expect("cli edit");
    assert!(state.hidden_assignees().contains("dnaa"), "cli edit");
}

/// Another writer removing the name while this one's assignment re-showed it keeps that
/// assignment's undo on disk: its stale name step does not keep the merge from taking it.
#[test]
fn a_concurrent_removal_keeps_the_other_writers_assignment_undo() {
    use tsk_tui::domain::Assignee;
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);
    let mut seed = DomainState::new();
    let id = seed
        .create(
            "T5",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    assert!(seed.hide_assignee("dnaa"));
    store.save(&seed).expect("seed");

    let mut a = store.load().expect("writer A");
    let mut b = store.load().expect("writer B");
    a.assign(id, Some(Assignee::person("dnaa")))
        .expect("A assigns dnaa");
    store.reload_merge_save(&mut a).expect("A saves");
    b.undo().expect("B undoes the seed hide");
    assert!(b.hide_assignee("dnaa"), "B removes it again");
    store.reload_merge_save(&mut b).expect("B merge-saves");

    let mut disk = store.load().expect("reload");
    disk.undo().expect("undo B's removal");
    disk.undo().expect("undo A's assignment");
    assert_eq!(
        disk.get(id).expect("task").assignee,
        None,
        "A's assignment undone"
    );
}

/// A v6 store with an agent and a person assignee, a hidden name, an `after` link, a review
/// round with a sent reply, and a batch done on the undo stack migrates with no task change.
/// Its first save writes v7, keeps the original as `tsk.json.v6`, and the batch still undoes
/// as one.
#[test]
fn a_populated_v6_store_migrates_and_keeps_tsk_json_v6() {
    use tsk_tui::domain::{Assignee, BlockOn, ReviewDraft, OWNER};
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);
    let mut state = DomainState::new();
    let mut create = |title: &str| {
        state
            .create(
                title,
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create")
    };
    let (first, waiting, reviewed, done_a, done_b) = (
        create("prerequisite"),
        create("waiting"),
        create("reviewed"),
        create("done a"),
        create("done b"),
    );
    store.reload_merge_save(&mut state).expect("number them");
    let number = state.get(first).and_then(|task| task.number).expect("T1");
    state.set_after(waiting, &[number]).expect("after");
    state
        .assign(waiting, Some(Assignee::person("dana")))
        .expect("assign a person");
    state
        .assign(reviewed, Some(Assignee::agent("claude")))
        .expect("assign an agent");
    let draft = ReviewDraft::from_input(
        Some("built it"),
        &["tests pass".into()],
        Some("merge"),
        BlockOn::Agent("pi".into()),
    )
    .expect("draft");
    state.review(reviewed, draft, "claude").expect("review");
    let reply = state.reply(reviewed, "looks good", OWNER).expect("reply");
    let record = state.get(reviewed).unwrap().block.as_ref().unwrap().key();
    assert!(state
        .mark_reply_sent(reviewed, &record, reply, "looks good")
        .expect("mark sent"));
    assert!(state.hide_assignee("dana"));
    state.complete_batch(&[done_a, done_b]).expect("batch done");
    store.save(&state).expect("save");
    let as_v6 = store.load().expect("load the v6 save");

    let mut document: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("tsk.json")).expect("read"))
            .expect("json");
    document["format_version"] = 6.into();
    let v6 = serde_json::to_vec_pretty(&document).expect("encode v6");
    let text = String::from_utf8_lossy(&v6);
    for key in [
        "\"assignee_kind\"",
        "\"hidden_assignees\"",
        "\"after\"",
        "\"sent\": true",
        "\"batch\"",
        "\"review\"",
    ] {
        assert!(text.contains(key), "the v6 document carries {key}");
    }
    fs::write(dir.join("tsk.json"), &v6).expect("install dev v6");

    let mut loaded = store.load().expect("a dev v6 store opens");
    assert_eq!(loaded.format_version(), STORE_FORMAT_VERSION);
    assert_eq!(loaded.tasks(), as_v6.tasks(), "no task changes");
    assert!(loaded.hidden_assignees().contains("dana"));
    store.save(&loaded).expect("first save");
    assert_eq!(
        fs::read(dir.join("tsk.json.v6")).expect("read version copy"),
        v6,
        "the dev original is kept byte-identically"
    );
    let mut live: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("tsk.json")).expect("read live"))
            .expect("json");
    assert_eq!(live["format_version"], STORE_FORMAT_VERSION);
    live["format_version"] = 6.into();
    assert_eq!(live, document, "nothing but the version changes");

    loaded.undo().expect("undo the batch");
    for id in [done_a, done_b] {
        assert_ne!(loaded.get(id).expect("task").status, HumanStatus::Done);
    }
}

/// Unreleased dev builds marked their stores up to 18. The numbers above the current format are
/// refused like any newer format, and the refusal writes nothing.
#[test]
fn dev_formats_12_to_18_are_refused_without_a_write() {
    for version in 12..=18u32 {
        let dir = temp_state_dir();
        let _guard = TempDirGuard(dir.clone());
        let mut document: serde_json::Value =
            serde_json::from_slice(include_bytes!("fixtures/dev_store_v7.json")).expect("json");
        document["format_version"] = version.into();
        let bytes = serde_json::to_vec_pretty(&document).expect("encode");
        fs::write(dir.join("tsk.json"), &bytes).expect("install");
        let error = TaskStore::new(&dir)
            .load()
            .expect_err("a dev store is refused");
        assert!(
            matches!(
                error,
                tsk_tui::store::StoreError::UnsupportedFormat { found, supported }
                    if found == version && supported == STORE_FORMAT_VERSION
            ),
            "v{version}: {error}"
        );
        let entries: Vec<_> = fs::read_dir(&dir)
            .expect("list")
            .map(|entry| entry.expect("entry").file_name())
            .filter(|name| name != "tsk.json.lock")
            .collect();
        assert_eq!(
            entries,
            vec![std::ffi::OsString::from("tsk.json")],
            "v{version}"
        );
        assert_eq!(
            fs::read(dir.join("tsk.json")).expect("live"),
            bytes,
            "v{version}"
        );
    }
}

/// A title and an archive saved by two writers on one project both land: the merge takes
/// each writer's own field and never drops the other's, and an unarchive keeps the title.
#[test]
fn project_title_and_archive_from_two_writers_merge_field_by_field() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let store = TaskStore::new(&dir);
    let mut seed = DomainState::new();
    seed.create(
        "seed",
        None,
        TaskScope::Project {
            path: "/repos/p".to_string(),
        },
        ProvenanceOrigin::Manual,
        None,
    )
    .expect("create seed task");
    store.save(&seed).expect("seed one project");

    let mut a = store.load().expect("writer A");
    let mut b = store.load().expect("writer B");
    b.archive_project("/repos/p").expect("B archives P");
    store.save(&b).expect("B persists the archive");

    // A titles P against its stale copy, which has no record: B's archive must survive.
    assert_eq!(a.set_project_title("/repos/p", "Platform"), Ok(true));
    store.reload_merge_save(&mut a).expect("A merge-save");
    let disk = store.load().expect("reload");
    assert!(disk.is_project_archived("/repos/p"), "B's archive survives");
    assert_eq!(disk.project_title("/repos/p"), Some("Platform"));

    // B, still holding its own stale copy, unarchives: A's title survives that too.
    b.unarchive_project("/repos/p").expect("B unarchives P");
    store.reload_merge_save(&mut b).expect("B merge-save");
    let disk = store.load().expect("reload");
    assert!(!disk.is_project_archived("/repos/p"));
    assert_eq!(disk.project_title("/repos/p"), Some("Platform"));

    // Clearing the title of an unarchived project drops its record.
    let mut c = store.load().expect("writer C");
    assert_eq!(c.set_project_title("/repos/p", "  "), Ok(true));
    store.reload_merge_save(&mut c).expect("C merge-save");
    assert!(store.load().expect("reload").projects().is_empty());
}

/// Two saves in `dir`, the second adding a task, so `tsk.json.1` holds the first.
fn store_with_last_good(dir: &std::path::Path) -> (TaskStore, DomainState) {
    let store = TaskStore::new(dir);
    let mut state = DomainState::new();
    for title in ["first", "second"] {
        state
            .create(
                title,
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        store.reload_merge_save(&mut state).expect("save");
    }
    (store, state)
}

/// An empty board in place of a removed `tsk.json` would be saved over the only copy left.
#[test]
fn a_store_missing_beside_its_last_good_copy_refuses_and_touches_neither() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let (store, _) = store_with_last_good(&dir);
    let live = fs::read(dir.join("tsk.json")).expect("live");
    let last_good = fs::read(dir.join("tsk.json.1")).expect("last good");
    fs::remove_file(dir.join("tsk.json")).expect("remove");

    let missing = |error: &str| {
        assert!(
            error.contains("tsk.json is missing from")
                && error.contains("copy tsk.json.1 to tsk.json to recover it"),
            "{error}"
        );
    };
    missing(&store.load().expect_err("load refuses").to_string());
    let transition = store.locked_transition(|state| {
        state
            .create(
                "new",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .map(drop)
            .map_err(|error| error.to_string())
    });
    missing(&transition.expect_err("a write refuses"));
    let mut fresh = DomainState::new();
    fresh
        .create(
            "new",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    missing(
        &store
            .reload_merge_save(&mut fresh)
            .expect_err("a state no store was read into refuses")
            .to_string(),
    );
    assert!(!dir.join("tsk.json").exists());
    assert_eq!(
        fs::read(dir.join("tsk.json.1")).expect("last good"),
        last_good
    );

    // Put back, it works again. With neither file the board is new, as ever.
    fs::write(dir.join("tsk.json"), &live).expect("put back");
    assert_eq!(store.load().expect("load").tasks().len(), 2);
    fs::remove_file(dir.join("tsk.json")).expect("remove");
    fs::remove_file(dir.join("tsk.json.1")).expect("remove");
    assert!(store.load().expect("a new board").tasks().is_empty());
}

/// An open board holds every task it read, so its next save puts the store back.
#[test]
fn a_state_read_before_the_store_went_missing_writes_it_back() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let (store, mut open_board) = store_with_last_good(&dir);
    let last_good = fs::read(dir.join("tsk.json.1")).expect("last good");
    fs::remove_file(dir.join("tsk.json")).expect("remove");

    let id = open_board.tasks()[0].id;
    open_board
        .set_status(id, HumanStatus::Started)
        .expect("start");
    store.reload_merge_save(&mut open_board).expect("saved");
    let saved = store.load().expect("load");
    assert_eq!(saved.tasks().len(), 2);
    assert_eq!(saved.get(id).expect("task").status, HumanStatus::Started);
    assert_eq!(
        fs::read(dir.join("tsk.json.1")).expect("last good"),
        last_good
    );
}

/// The write-back holds the whole document, not only its open tasks: nothing else on disk
/// still has the project records, the hidden names, or a delete that can be undone.
#[test]
fn a_state_written_back_keeps_projects_hidden_names_and_undo() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let (store, mut board) = store_with_last_good(&dir);
    let project = "/w/atlas";
    board
        .create(
            "in the project",
            None,
            TaskScope::Project {
                path: project.into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    board.set_project_title(project, "Atlas").expect("title");
    board.archive_project(project).expect("archive");
    assert!(board.hide_assignee("dana"));
    let deleted = board.tasks()[0].id;
    board.soft_delete(deleted).expect("delete");
    store.reload_merge_save(&mut board).expect("save");

    fs::remove_file(dir.join("tsk.json")).expect("remove");
    board
        .create(
            "after",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    store.reload_merge_save(&mut board).expect("saved");

    let mut saved = store.load().expect("load");
    assert_eq!(saved.tasks().len(), 4);
    assert_eq!(saved.project_title(project), Some("Atlas"));
    assert!(saved.is_project_archived(project));
    assert!(saved.hidden_assignees().contains("dana"));
    assert!(saved.get(deleted).expect("task").soft_deleted);
    saved.undo().expect("undo");
    assert!(!saved.get(deleted).expect("task").soft_deleted);
}

/// An empty board was saved too, whatever its document held, so its first task still lands. The
/// board may have read that document itself or merged it from another process's save.
#[test]
fn an_empty_saved_board_writes_its_next_task_back_when_the_store_goes_missing() {
    for merged in [false, true] {
        let dir = temp_state_dir();
        let _guard = TempDirGuard(dir.clone());
        let store = TaskStore::new(&dir);
        let mut board = store.load().expect("nothing yet");
        store.save(&DomainState::new()).expect("save");
        store.save(&DomainState::new()).expect("save again");
        let disk = store.load().expect("load");
        if merged {
            board.merge_tasks_from_disk(&disk);
        } else {
            board = disk;
        }

        fs::remove_file(dir.join("tsk.json")).expect("remove");
        board
            .create(
                "first",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        store.reload_merge_save(&mut board).expect("saved");
        assert_eq!(store.load().expect("load").tasks()[0].number, Some(1));
    }
}

/// A restore replaces the whole store: a board loaded after it may write the restored store
/// back, one loaded before it may not put the old store in its place.
#[test]
fn only_a_state_read_since_the_last_restore_writes_a_missing_store_back() {
    let dir = temp_state_dir();
    let _guard = TempDirGuard(dir.clone());
    let (store, _) = store_with_last_good(&dir);
    let mut before = store.load().expect("load");
    let document = fs::read(dir.join("tsk.json")).expect("document");
    store
        .restore_document(&document, std::time::SystemTime::now())
        .expect("restore");
    let mut after = store.load().expect("load");
    fs::remove_file(dir.join("tsk.json")).expect("remove");
    assert!(dir.join("tsk.json.1").exists());

    for state in [&mut before, &mut after] {
        let id = state.tasks()[0].id;
        state.set_status(id, HumanStatus::Started).expect("start");
    }
    assert!(matches!(
        store.reload_merge_save(&mut before),
        Err(tsk_tui::store::StoreError::Restored)
    ));
    assert!(!dir.join("tsk.json").exists());
    store.reload_merge_save(&mut after).expect("saved");
    assert_eq!(store.load().expect("load").tasks().len(), 2);
}
