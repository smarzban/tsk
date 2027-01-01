#[cfg(unix)]
#[allow(dead_code)]
#[path = "support/pty.rs"]
mod pty;

use std::ffi::OsString;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
#[cfg(unix)]
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};

use tsk_tui::cli::{run_with, run_with_terminal_width};
use tsk_tui::domain::{Dispatch, DomainState, HumanStatus, ProvenanceOrigin, TaskScope};
use tsk_tui::store::TaskStore;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// A direct human listing without its trailing `activity` block, whose ages follow the clock.
fn without_activity(stdout: &str) -> String {
    match stdout.find("\n\n   activity\n") {
        Some(index) => format!("{}\n", &stdout[..index]),
        None => stdout.to_string(),
    }
}

/// The `activity` block's entries, each trailing age (`0s`, `2m`) replaced by `<age>`.
fn activity_lines(stdout: &str) -> Vec<String> {
    let Some(index) = stdout.find("\n   activity\n") else {
        return Vec::new();
    };
    stdout[index..]
        .lines()
        .skip(2)
        .map(|line| {
            let line = line.trim();
            match line.rsplit_once(' ') {
                Some((head, age))
                    if age.len() > 1
                        && age[..age.len() - 1].bytes().all(|b| b.is_ascii_digit()) =>
                {
                    format!("{head} <age>")
                }
                _ => line.to_string(),
            }
        })
        .collect()
}
static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn env_lock() -> MutexGuard<'static, ()> {
    ENV_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .expect("lock environment")
}

struct EnvironmentGuard {
    key: &'static str,
    prior: Option<OsString>,
}

impl EnvironmentGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let prior = std::env::var_os(key);
        // SAFETY: ENV_LOCK serializes this process-wide environment mutation.
        unsafe { std::env::set_var(key, value) };
        Self { key, prior }
    }

    fn context_for(cwd: &Path) -> Self {
        let context = format!(
            r#"{{"focused_pane_cwd":{}}}"#,
            serde_json::to_string(cwd).expect("serialize repo path")
        );
        Self::set("HERDR_PLUGIN_CONTEXT_JSON", context)
    }
}

impl Drop for EnvironmentGuard {
    fn drop(&mut self) {
        match &self.prior {
            Some(value) => {
                // SAFETY: ENV_LOCK remains held until this guard is dropped.
                unsafe { std::env::set_var(self.key, value) };
            }
            None => {
                // SAFETY: ENV_LOCK remains held until this guard is dropped.
                unsafe { std::env::remove_var(self.key) };
            }
        }
    }
}

fn temp_state_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("tsk-cli-list-{label}-{nanos}-{seq}"));
    std::fs::create_dir_all(&dir).expect("create state directory");
    dir
}

fn project_repo(label: &str) -> PathBuf {
    let repo = temp_state_dir(label);
    std::fs::create_dir(repo.join(".git")).expect("create git marker");
    repo
}

fn state_dir_arg(dir: &Path) -> String {
    dir.to_string_lossy().into_owned()
}

fn list(args: &[String]) -> tsk_tui::cli::CliOutput {
    run_with(args, Cursor::new(Vec::<u8>::new()), true)
}

fn list_at_width(args: &[String], terminal_width: usize) -> tsk_tui::cli::CliOutput {
    run_with_terminal_width(
        args,
        Cursor::new(Vec::<u8>::new()),
        true,
        Some(terminal_width),
    )
}

#[test]
fn list_does_not_seed_agent_profiles() {
    let _env = env_lock();
    let dir = temp_state_dir("no-agent-seed");
    let output = list(&[
        "tsk".into(),
        "list".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
        "--all".into(),
    ]);

    assert_eq!(output.code, 0);
    assert!(!dir.join("config.toml").exists());
    let _ = std::fs::remove_dir_all(dir);
}

fn create_task(state: &mut DomainState, title: &str, scope: TaskScope, status: HumanStatus) {
    let id = state
        .create(title, None, scope, ProvenanceOrigin::Manual, None)
        .expect("create task");
    state.set_status(id, status).expect("set status");
}

fn create_task_with_thread(
    state: &mut DomainState,
    title: &str,
    scope: TaskScope,
    status: HumanStatus,
    thread: Option<&str>,
) -> uuid::Uuid {
    let id = state
        .create(
            title,
            None,
            scope,
            ProvenanceOrigin::Manual,
            thread.map(str::to_owned),
        )
        .expect("create task");
    state.set_status(id, status).expect("set status");
    id
}

#[test]
fn list_filters_by_assignee_and_json_includes_nullable_assignee() {
    let _env = env_lock();
    let dir = temp_state_dir("assignee");
    let mut state = DomainState::new();
    let assigned = state
        .create(
            "assigned",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create assigned");
    state
        .assign(assigned, Some("reviewer".into()))
        .expect("assign");
    state
        .create(
            "unassigned",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create unassigned");
    TaskStore::new(&dir).save(&state).expect("save");

    let filtered = list(&[
        "tsk".into(),
        "list".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
        "--all".into(),
        "--assignee".into(),
        "reviewer".into(),
    ]);
    assert_eq!(filtered.code, 0, "{}", filtered.stderr);
    assert!(filtered.stdout.contains("assigned"));
    assert!(!filtered.stdout.contains("T2"), "{}", filtered.stdout);

    let json = list(&[
        "tsk".into(),
        "list".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
        "--all".into(),
        "--json".into(),
    ]);
    assert_eq!(json.code, 0, "{}", json.stderr);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&json.stdout).expect("json rows");
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|row| row["assignee"] == "reviewer"));
    assert!(rows.iter().any(|row| row["assignee"].is_null()));

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_human_and_json_include_each_tasks_optional_base() {
    let _env = env_lock();
    let dir = temp_state_dir("base");
    let mut state = DomainState::new();
    let based = state
        .create(
            "based",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create based");
    state
        .set_base(based, Some("release".into()))
        .expect("set base");
    state
        .create(
            "defaulted",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create defaulted");
    TaskStore::new(&dir).save(&state).expect("save");

    let human = list(&[
        "tsk".into(),
        "list".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
        "--all".into(),
    ]);
    assert_eq!(human.code, 0, "{human:?}");
    assert!(human.stdout.contains("based ⎇ release"), "{human:?}");

    let json = list(&[
        "tsk".into(),
        "list".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
        "--all".into(),
        "--json".into(),
    ]);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&json.stdout).expect("json rows");
    assert!(rows.iter().any(|row| row["base"] == "release"));
    assert!(rows.iter().any(|row| row["base"].is_null()));

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_defaults_to_invocation_project_open_tasks_in_human_and_json_group_order() {
    let _env = env_lock();
    let repo = project_repo("default-repo");
    let _context = EnvironmentGuard::context_for(&repo);
    let dir = temp_state_dir("default-rows");
    let project = TaskScope::Project {
        path: repo.to_string_lossy().into_owned(),
    };
    let mut state = DomainState::new();
    create_task(
        &mut state,
        "review target",
        project.clone(),
        HumanStatus::Review,
    );
    create_task(
        &mut state,
        "ready target",
        project.clone(),
        HumanStatus::Ready,
    );
    create_task(
        &mut state,
        "started target",
        project.clone(),
        HumanStatus::Started,
    );
    create_task(
        &mut state,
        "blocked target",
        project.clone(),
        HumanStatus::Blocked,
    );
    create_task(
        &mut state,
        "open target",
        project.clone(),
        HumanStatus::Open,
    );
    create_task(
        &mut state,
        "global hidden",
        TaskScope::Global,
        HumanStatus::Ready,
    );
    create_task(
        &mut state,
        "other hidden",
        TaskScope::Project {
            path: "/projects/other".into(),
        },
        HumanStatus::Ready,
    );
    create_task(
        &mut state,
        "done hidden",
        project.clone(),
        HumanStatus::Done,
    );
    let deleted = state
        .create(
            "deleted hidden",
            None,
            project.clone(),
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create deleted task");
    state.soft_delete(deleted).expect("soft delete task");
    TaskStore::new(&dir).save(&state).expect("seed store");

    let human = list(&[
        "tsk".into(),
        "list".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(human.code, 0);
    assert!(human.stderr.is_empty());
    assert_eq!(
        human.stdout,
        "STARTED\n - 3 started target\n\nREADY\n - 2 ready target\n\nOPEN\n - 5 open target\n\nBLOCKED\n - 4 blocked target\n\nREVIEW\n - 1 review target\n"
    );

    let json = list(&[
        "tsk".into(),
        "list".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(json.code, 0);
    assert!(json.stderr.is_empty());
    let rows: Vec<serde_json::Value> = serde_json::from_str(&json.stdout).expect("JSON rows");
    assert_eq!(
        rows.iter()
            .map(|row| row["title"].as_str().expect("title"))
            .collect::<Vec<_>>(),
        vec![
            "started target",
            "ready target",
            "open target",
            "blocked target",
            "review target"
        ]
    );
    for row in &rows {
        assert!(row["id"].as_str().is_some_and(|id| !id.is_empty()));
        assert_eq!(row["project"], repo.to_string_lossy().as_ref());
    }

    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_resolves_named_and_global_scopes() {
    let _env = env_lock();
    let repo = project_repo("scope-repo");
    let _context = EnvironmentGuard::context_for(&repo);
    let dir = temp_state_dir("scopes");
    let mut state = DomainState::new();
    create_task(
        &mut state,
        "widget task",
        TaskScope::Project {
            path: "/projects/Widget".into(),
        },
        HumanStatus::Ready,
    );
    create_task(
        &mut state,
        "global task",
        TaskScope::Global,
        HumanStatus::Ready,
    );
    TaskStore::new(&dir).save(&state).expect("seed store");

    let named = list(&[
        "tsk".into(),
        "list".into(),
        "-p".into(),
        "widget".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(named.code, 0);
    let named_rows: Vec<serde_json::Value> =
        serde_json::from_str(&named.stdout).expect("named JSON rows");
    assert_eq!(named_rows.len(), 1);
    assert_eq!(named_rows[0]["title"], "widget task");
    assert_eq!(named_rows[0]["project"], "/projects/Widget");

    let global = list(&[
        "tsk".into(),
        "list".into(),
        "--desk".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(global.code, 0);
    let global_rows: Vec<serde_json::Value> =
        serde_json::from_str(&global.stdout).expect("global JSON rows");
    assert_eq!(global_rows.len(), 1);
    assert_eq!(global_rows[0]["title"], "global task");
    assert!(global_rows[0]["project"].is_null());

    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_done_and_deleted_filters_are_status_and_soft_delete_specific() {
    let _env = env_lock();
    let repo = project_repo("filters-repo");
    let _context = EnvironmentGuard::context_for(&repo);
    let dir = temp_state_dir("filters");
    let project = TaskScope::Project {
        path: repo.to_string_lossy().into_owned(),
    };
    let mut state = DomainState::new();
    create_task(
        &mut state,
        "done visible",
        project.clone(),
        HumanStatus::Done,
    );
    let deleted_ready = state
        .create(
            "deleted ready",
            None,
            project.clone(),
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create deleted ready");
    state.soft_delete(deleted_ready).expect("soft delete ready");
    let deleted_done = state
        .create(
            "deleted done",
            None,
            project.clone(),
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create deleted done");
    state.complete(deleted_done).expect("complete deleted task");
    state.soft_delete(deleted_done).expect("soft delete done");
    create_task(
        &mut state,
        "other done",
        TaskScope::Global,
        HumanStatus::Done,
    );
    TaskStore::new(&dir).save(&state).expect("seed store");

    let done = list(&[
        "tsk".into(),
        "list".into(),
        "--done".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(done.code, 0);
    assert_eq!(done.stdout, "DONE\n - 1 done visible\n");

    let deleted = list(&[
        "tsk".into(),
        "list".into(),
        "--deleted".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(deleted.code, 0);
    let deleted_rows: Vec<serde_json::Value> =
        serde_json::from_str(&deleted.stdout).expect("deleted JSON rows");
    // Newest deletion first. "deleted ready" was deleted earlier, so a later
    // undoable action finalized it into trash.jsonl; "deleted done" is still a
    // live soft-delete. The deleted view merges both.
    assert_eq!(
        deleted_rows
            .iter()
            .map(|row| row["title"].as_str().expect("title"))
            .collect::<Vec<_>>(),
        vec!["deleted done", "deleted ready"]
    );
    assert_eq!(deleted_rows[0]["status"], "done");
    assert_eq!(deleted_rows[1]["status"], "open");

    let deleted_human = list(&[
        "tsk".into(),
        "list".into(),
        "--deleted".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(deleted_human.code, 0);
    assert_eq!(
        deleted_human.stdout,
        "DELETED\n - 3 deleted done\n - 2 deleted ready\n"
    );

    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_all_groups_each_status_by_concise_scope_for_every_filter() {
    let _env = env_lock();
    let repo = project_repo("all-repo");
    let _context = EnvironmentGuard::context_for(&repo);
    let dir = temp_state_dir("all");
    let project = TaskScope::Project {
        path: repo.to_string_lossy().into_owned(),
    };
    let mut state = DomainState::new();
    create_task(
        &mut state,
        "global started",
        TaskScope::Global,
        HumanStatus::Started,
    );
    create_task(
        &mut state,
        "project started",
        project.clone(),
        HumanStatus::Started,
    );
    create_task(
        &mut state,
        "other started",
        TaskScope::Project {
            path: "/projects/other".into(),
        },
        HumanStatus::Started,
    );
    create_task(
        &mut state,
        "project ready",
        project.clone(),
        HumanStatus::Ready,
    );
    create_task(
        &mut state,
        "other blocked",
        TaskScope::Project {
            path: "/projects/other".into(),
        },
        HumanStatus::Blocked,
    );
    create_task(
        &mut state,
        "global review",
        TaskScope::Global,
        HumanStatus::Review,
    );
    create_task(&mut state, "project done", project, HumanStatus::Done);
    create_task(
        &mut state,
        "global done",
        TaskScope::Global,
        HumanStatus::Done,
    );
    let deleted_global = state
        .create(
            "global deleted",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create global deleted task");
    state
        .soft_delete(deleted_global)
        .expect("soft delete global task");
    let deleted_other = state
        .create(
            "other deleted",
            None,
            TaskScope::Project {
                path: "/projects/other".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create other deleted task");
    state
        .soft_delete(deleted_other)
        .expect("soft delete other task");
    TaskStore::new(&dir).save(&state).expect("seed store");
    let project_name = repo
        .file_name()
        .and_then(|name| name.to_str())
        .expect("project basename");

    let open = list(&[
        "tsk".into(),
        "list".into(),
        "--all".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(open.code, 0);
    assert_eq!(
        open.stdout,
        format!(
            "STARTED\n  other\n    - 3 other started\n  {project_name}\n    - 2 project started\n  desk\n    - 1 global started\n\nREADY\n  {project_name}\n    - 4 project ready\n\nBLOCKED\n  other\n    - 5 other blocked\n\nREVIEW\n  desk\n    - 6 global review\n"
        )
    );

    let open_json = list(&[
        "tsk".into(),
        "list".into(),
        "--all".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    let open_rows: Vec<serde_json::Value> =
        serde_json::from_str(&open_json.stdout).expect("open JSON rows");
    assert_eq!(
        open_rows
            .iter()
            .map(|row| row["title"].as_str().expect("title"))
            .collect::<Vec<_>>(),
        // Newest status change first within STARTED, as on the board.
        vec![
            "other started",
            "project started",
            "global started",
            "project ready",
            "other blocked",
            "global review",
        ]
    );

    let done = list(&[
        "tsk".into(),
        "list".into(),
        "--all".into(),
        "--done".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(done.code, 0);
    let done_rows: Vec<serde_json::Value> = serde_json::from_str(&done.stdout).expect("JSON rows");
    assert_eq!(
        done_rows
            .iter()
            .map(|row| row["title"].as_str().expect("title"))
            .collect::<Vec<_>>(),
        vec!["global done", "project done"]
    );
    for row in &done_rows {
        assert_eq!(
            row.as_object()
                .expect("JSON row")
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec![
                "after",
                "assignee",
                "assignee_kind",
                "base",
                "before",
                "id",
                "number",
                "project",
                "status",
                "steps_done",
                "steps_total",
                "thread",
                "title"
            ]
        );
    }
    let done_human = list(&[
        "tsk".into(),
        "list".into(),
        "--all".into(),
        "--done".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(
        done_human.stdout,
        format!("DONE\n  desk\n    - 8 global done\n  {project_name}\n    - 7 project done\n")
    );

    let deleted = list(&[
        "tsk".into(),
        "list".into(),
        "--all".into(),
        "--deleted".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(deleted.code, 0);
    let deleted_rows: Vec<serde_json::Value> =
        serde_json::from_str(&deleted.stdout).expect("JSON rows");
    assert_eq!(
        deleted_rows
            .iter()
            .map(|row| row["title"].as_str().expect("title"))
            .collect::<Vec<_>>(),
        // Newest deletion first: "other deleted" was soft-deleted after "global deleted".
        vec!["other deleted", "global deleted"]
    );
    let deleted_human = list(&[
        "tsk".into(),
        "list".into(),
        "--all".into(),
        "--deleted".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(
        deleted_human.stdout,
        "DELETED\n  other\n    - 10 other deleted\n  desk\n    - 9 global deleted\n"
    );

    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_all_distinguishes_global_from_project_global_and_uses_visible_scope_labels() {
    let _env = env_lock();
    let dir = temp_state_dir("all-colliding-scopes");
    let mut state = DomainState::new();
    create_task(
        &mut state,
        "global task",
        TaskScope::Global,
        HumanStatus::Ready,
    );
    create_task(
        &mut state,
        "project global token",
        TaskScope::Project {
            path: "global".into(),
        },
        HumanStatus::Ready,
    );
    create_task(
        &mut state,
        "project global path",
        TaskScope::Project {
            path: "/work/global".into(),
        },
        HumanStatus::Ready,
    );
    create_task(
        &mut state,
        "work api",
        TaskScope::Project {
            path: "/work/api".into(),
        },
        HumanStatus::Ready,
    );
    create_task(
        &mut state,
        "personal api",
        TaskScope::Project {
            path: "/personal/api".into(),
        },
        HumanStatus::Ready,
    );
    create_task(
        &mut state,
        "whitespace scope",
        TaskScope::Project {
            path: " \t ".into(),
        },
        HumanStatus::Ready,
    );
    TaskStore::new(&dir).save(&state).expect("seed store");

    let output = list(&[
        "tsk".into(),
        "list".into(),
        "--all".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);

    assert_eq!(output.code, 0);
    assert_eq!(
        output.stdout,
        "READY\n  desk\n    - 1 global task\n  project: global\n    - 2 project global token\n  work/global\n    - 3 project global path\n  work/api\n    - 4 work api\n  personal/api\n    - 5 personal api\n  project: <empty project 1>\n    - 6 whitespace scope\n"
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_all_uses_shortest_unique_trailing_scope_labels_across_statuses() {
    let _env = env_lock();
    let dir = temp_state_dir("all-cross-status-scopes");
    let mut state = DomainState::new();
    create_task(
        &mut state,
        "project global",
        TaskScope::Project {
            path: "global".into(),
        },
        HumanStatus::Started,
    );
    create_task(
        &mut state,
        "work api",
        TaskScope::Project {
            path: "/work/api".into(),
        },
        HumanStatus::Started,
    );
    create_task(&mut state, "global", TaskScope::Global, HumanStatus::Ready);
    create_task(
        &mut state,
        "blank one",
        TaskScope::Project { path: " ".into() },
        HumanStatus::Ready,
    );
    create_task(
        &mut state,
        "personal api",
        TaskScope::Project {
            path: "/personal/api".into(),
        },
        HumanStatus::Blocked,
    );
    create_task(
        &mut state,
        "blank two",
        TaskScope::Project { path: "\t".into() },
        HumanStatus::Review,
    );
    TaskStore::new(&dir).save(&state).expect("seed store");

    let output = list(&[
        "tsk".into(),
        "list".into(),
        "--all".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);

    assert_eq!(output.code, 0);
    assert_eq!(
        output.stdout,
        "STARTED\n  work/api\n    - 2 work api\n  global\n    - 1 project global\n\nREADY\n  desk\n    - 3 global\n  project: <empty project 1>\n    - 4 blank one\n\nBLOCKED\n  personal/api\n    - 5 personal api\n\nREVIEW\n  project: <empty project 2>\n    - 6 blank two\n"
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_all_preserves_raw_scope_syntax_after_trailing_segments_are_exhausted() {
    let _env = env_lock();
    let dir = temp_state_dir("all-raw-scope-syntax");
    let mut state = DomainState::new();
    for (title, path) in [
        ("absolute api", "/work/api"),
        ("relative api", "work/api"),
        ("trailing api", "/work/api/"),
        ("repeated api", "//work//api"),
    ] {
        create_task(
            &mut state,
            title,
            TaskScope::Project { path: path.into() },
            HumanStatus::Ready,
        );
    }
    TaskStore::new(&dir).save(&state).expect("seed store");

    let output = list(&[
        "tsk".into(),
        "list".into(),
        "--all".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);

    assert_eq!(output.code, 0);
    assert_eq!(
        output.stdout,
        "READY\n  project: \"/work/api\"\n    - 1 absolute api\n  project: \"work/api\"\n    - 2 relative api\n  project: \"/work/api/\"\n    - 3 trailing api\n  project: \"//work//api\"\n    - 4 repeated api\n"
    );
    assert!(
        !output.stdout.contains("(scope "),
        "syntactically distinct scopes must remain distinguishable without synthetic suffixes"
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_all_visibly_escapes_and_disambiguates_control_scope_labels() {
    let _env = env_lock();
    let dir = temp_state_dir("all-escaped-scope-label");
    let mut state = DomainState::new();
    for (title, path) in [
        ("control scope task", "\u{001b}[2Japi"),
        ("literal escape scope task", "\\u{001b}[2Japi"),
    ] {
        create_task(
            &mut state,
            title,
            TaskScope::Project { path: path.into() },
            HumanStatus::Ready,
        );
    }
    TaskStore::new(&dir).save(&state).expect("seed store");

    let output = list(&[
        "tsk".into(),
        "list".into(),
        "--all".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);

    assert_eq!(output.code, 0);
    assert!(!output.stdout.contains('\u{001b}'));
    let labels = output
        .stdout
        .lines()
        .filter(|line| line.starts_with("  ") && !line.starts_with("    "))
        .collect::<Vec<_>>();
    assert_eq!(labels.len(), 2);
    assert_ne!(labels[0], labels[1]);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn human_list_escapes_terminal_control_titles_without_changing_json() {
    let _env = env_lock();
    let dir = temp_state_dir("terminal-control-title");
    let title = "control\u{001b}]52;c;clipboard\u{0007}";
    let escaped = "control\\u{001b}]52;c;clipboard\\u{0007}";
    let mut state = DomainState::new();
    create_task(&mut state, title, TaskScope::Global, HumanStatus::Ready);
    create_task(&mut state, title, TaskScope::Global, HumanStatus::Done);
    let deleted = state
        .create(
            title,
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create deleted task");
    state.soft_delete(deleted).expect("soft delete task");
    TaskStore::new(&dir).save(&state).expect("seed store");

    for view in [vec![], vec!["--done"], vec!["--deleted"]] {
        let mut args = vec![
            "tsk".into(),
            "list".into(),
            "--desk".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
        ];
        args.extend(view.into_iter().map(String::from));
        let human = list(&args);
        assert_eq!(human.code, 0);
        assert!(human.stderr.is_empty());
        assert!(human.stdout.contains(escaped));
        assert!(!human.stdout.contains('\u{001b}'));
        assert!(!human.stdout.contains('\u{0007}'));
    }

    let json = list(&[
        "tsk".into(),
        "list".into(),
        "--desk".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(json.code, 0);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&json.stdout).expect("JSON rows");
    assert_eq!(rows[0]["title"], title);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn direct_human_list_wraps_notes_with_a_hanging_indent() {
    let dir = temp_state_dir("wrapped-notes");
    let mut state = DomainState::new();
    let title = "wrap target with a title long enough to wrap at fifty columns";
    let notes = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda";
    let step = "implement the surprisingly long step and verify every continuation remains aligned";
    let task = state
        .create(
            title,
            Some(notes.into()),
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            Some("release-2026-long-thread".into()),
        )
        .expect("create wrapping notes task");
    state.add_step(task, step).expect("seed wrapping step");
    TaskStore::new(&dir).save(&state).expect("seed store");

    let output = list_at_width(
        &[
            "tsk".into(),
            "list".into(),
            task.to_string(),
            "--state-dir".into(),
            state_dir_arg(&dir),
        ],
        50,
    );

    assert_eq!(output.code, 0);
    assert_eq!(
        without_activity(&output.stdout),
        "OPEN\n - 1 wrap target with a title long enough to wrap \n     at fifty columns\n   alpha beta gamma delta epsilon zeta eta theta \n   iota kappa lambda\n\n   [ ] implement the surprisingly long step and \n       verify every continuation remains aligned\n\n   #release-2026-long-thread\n"
    );
    assert!(
        output.stdout.lines().all(|line| line.len() <= 50),
        "every explicit row fits the reported terminal width: {}",
        output.stdout
    );

    let redirected = list(&[
        "tsk".into(),
        "list".into(),
        task.to_string(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    for logical_line in [
        format!(" - 1 {title}"),
        format!("   {notes}"),
        format!("   [ ] {step}"),
    ] {
        assert!(
            redirected.stdout.lines().any(|line| line == logical_line),
            "redirected output split {logical_line:?}: {}",
            redirected.stdout
        );
    }

    let json = list_at_width(
        &[
            "tsk".into(),
            "list".into(),
            task.to_string(),
            "--json".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
        ],
        50,
    );
    assert_eq!(json.stdout.lines().count(), 1, "JSON must not wrap");
    let rows: Vec<serde_json::Value> = serde_json::from_str(&json.stdout).expect("valid JSON");
    assert_eq!(rows[0]["notes"], notes);
    assert_eq!(rows[0]["steps"][0]["text"], step);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn scoped_human_list_wraps_task_rows_and_scope_labels() {
    let dir = temp_state_dir("wrapped-list-rows");
    let mut state = DomainState::new();
    create_task_with_thread(
        &mut state,
        "a very long task title that wraps across the supported terminal floor",
        TaskScope::Project {
            path: "/projects/a-very-long-project-name-that-needs-wrapping-at-fifty-columns".into(),
        },
        HumanStatus::Ready,
        Some("release-2026-long"),
    );
    TaskStore::new(&dir).save(&state).expect("seed store");

    let output = list_at_width(
        &[
            "tsk".into(),
            "list".into(),
            "--all".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
        ],
        50,
    );

    assert_eq!(output.code, 0);
    assert!(
        output.stdout.lines().all(|line| line.len() <= 50),
        "every list row fits the reported terminal width: {}",
        output.stdout
    );

    assert!(
        output
            .stdout
            .lines()
            .any(|line| line.starts_with("  ") && line.contains("fifty")),
        "scope label did not wrap with its hanging indent: {}",
        output.stdout
    );
    assert!(
        output
            .stdout
            .lines()
            .any(|line| line.starts_with("        ") && line.contains("terminal")),
        "scoped task row did not wrap with its hanging indent: {}",
        output.stdout
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn unscoped_human_list_wraps_threaded_task_rows() {
    let dir = temp_state_dir("wrapped-unscoped-row");
    let mut state = DomainState::new();
    create_task_with_thread(
        &mut state,
        "a default list task title that must wrap across the supported fifty column floor",
        TaskScope::Global,
        HumanStatus::Ready,
        Some("release-2026-long"),
    );
    TaskStore::new(&dir).save(&state).expect("seed store");

    let output = list_at_width(
        &[
            "tsk".into(),
            "list".into(),
            "--desk".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
        ],
        50,
    );

    assert_eq!(output.code, 0);
    assert!(output.stdout.lines().all(|line| line.len() <= 50));
    assert!(
        output
            .stdout
            .lines()
            .any(|line| line.starts_with("     ") && line.contains("supported")),
        "unscoped task row did not wrap with its hanging indent: {}",
        output.stdout
    );
    assert!(output.stdout.contains("#release-2026-long"));

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_help_wraps_at_eighty_while_usage_errors_follow_the_terminal_width() {
    let help = list_at_width(&["tsk".into(), "list".into(), "--help".into()], 50);
    let wide_help = list_at_width(&["tsk".into(), "list".into(), "--help".into()], 100);
    assert_eq!(help.code, 0);
    assert_eq!(help.stdout, wide_help.stdout);
    let help_width = help
        .stdout
        .lines()
        .map(|line| line.chars().count())
        .max()
        .unwrap();
    assert!(
        help_width <= 80,
        "help exceeded its reference width: {}",
        help.stdout
    );

    let usage = list_at_width(&["tsk".into(), "list".into(), "--bogus".into()], 50);
    assert_eq!(usage.code, 2);
    assert!(usage.stdout.is_empty());
    assert!(
        usage.stderr.lines().all(|line| line.chars().count() <= 50),
        "usage exceeded terminal width: {}",
        usage.stderr
    );
}

#[cfg(unix)]
#[test]
fn binary_uses_stdout_terminal_width_and_leaves_redirects_unwrapped() {
    let root = pty::scratch_root("list-terminal-width");
    let title =
        "a terminal width handoff title deliberately longer than fifty columns at the boundary";
    let mut state = DomainState::new();
    let task = create_task_with_thread(
        &mut state,
        title,
        TaskScope::Global,
        HumanStatus::Ready,
        None,
    );
    TaskStore::new(root.join("state"))
        .save(&state)
        .expect("seed PTY store");
    let number = TaskStore::new(root.join("state"))
        .load()
        .expect("reload PTY store")
        .get(task)
        .unwrap()
        .number
        .unwrap()
        .to_string();
    let args = ["list", number.as_str()];

    let redirected = pty::run_with_tty_stdin_and_piped_output(
        &root,
        &std::env::current_dir().unwrap(),
        &args,
        24,
        50,
    );
    assert!(redirected.status.success());
    let redirected = String::from_utf8(redirected.stdout).unwrap();
    assert!(
        redirected
            .lines()
            .any(|line| line == format!(" - 1 {title}")),
        "piped stdout must stay unwrapped even when stdin is a terminal: {redirected}"
    );

    let mut terminal =
        pty::Session::spawn(root, &std::env::current_dir().unwrap(), &args, &[], 24, 50);
    let rendered = terminal.output_until("boundary").replace("\r\n", "\n");
    assert!(terminal.wait_exit(Duration::from_secs(2)).success());
    assert!(
        rendered.lines().all(|line| line.chars().count() <= 50),
        "terminal output exceeded its width: {rendered}"
    );
    assert!(
        rendered
            .lines()
            .any(|line| line.starts_with("     ") && line.contains("fifty")),
        "binary did not hand the terminal width to list rendering: {rendered}"
    );
}

#[test]
fn direct_human_list_keeps_note_lines_and_escapes_other_controls() {
    let _env = env_lock();
    let dir = temp_state_dir("terminal-control-notes");
    let notes = "first\tcell\nsecond\u{001b}]52;c;clipboard\u{0007}";
    let mut state = DomainState::new();
    let task = state
        .create(
            "notes target",
            Some(notes.into()),
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            Some("release".into()),
        )
        .expect("create notes task");
    TaskStore::new(&dir).save(&state).expect("seed store");

    let human = list(&[
        "tsk".into(),
        "list".into(),
        task.to_string(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(human.code, 0);
    assert_eq!(
        without_activity(&human.stdout),
        "OPEN\n - 1 notes target\n   first\\u{0009}cell\n   second\\u{001b}]52;c;clipboard\\u{0007}\n\n   #release\n"
    );
    assert!(!human.stdout.contains('\t'));
    assert!(!human.stdout.contains('\u{001b}'));
    assert!(!human.stdout.contains('\u{0007}'));

    let json = list(&[
        "tsk".into(),
        "list".into(),
        task.to_string(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&json.stdout).expect("JSON rows");
    assert_eq!(rows[0]["notes"], notes);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn human_list_escapes_terminal_control_thread_markers_without_changing_json() {
    let _env = env_lock();
    let dir = temp_state_dir("terminal-control-thread");
    let thread = "release\u{001b}]52;c;clipboard\u{0007}";
    let escaped = "release\\u{001b}]52;c;clipboard\\u{0007}";
    let mut state = DomainState::new();
    create_task_with_thread(
        &mut state,
        "threaded task",
        TaskScope::Global,
        HumanStatus::Ready,
        Some(thread),
    );
    TaskStore::new(&dir).save(&state).expect("seed store");

    let human = list(&[
        "tsk".into(),
        "list".into(),
        "--desk".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(human.code, 0);
    assert!(human.stdout.contains(escaped));
    assert!(!human.stdout.contains('\u{001b}'));
    assert!(!human.stdout.contains('\u{0007}'));

    let json = list(&[
        "tsk".into(),
        "list".into(),
        "--desk".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(json.code, 0);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&json.stdout).expect("JSON rows");
    assert_eq!(rows[0]["thread"], thread);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_equals_state_dir_form_accepts_dash_leading_value() {
    let cwd = temp_state_dir("equals-dash-state");
    let state_dir = cwd.join("-state");
    let mut state = DomainState::new();
    create_task(
        &mut state,
        "equals state task",
        TaskScope::Global,
        HumanStatus::Ready,
    );
    TaskStore::new(&state_dir).save(&state).expect("seed state");
    let binary =
        std::env::var("CARGO_BIN_EXE_tsk").expect("Cargo must provide the tsk binary path");

    let output = std::process::Command::new(binary)
        .current_dir(&cwd)
        .args(["list", "--desk", "--json", "--state-dir=-state"])
        .output()
        .expect("run equals state directory");

    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).expect("JSON rows");
    assert_eq!(rows[0]["title"], "equals state task");

    let _ = std::fs::remove_dir_all(cwd);
}

#[test]
fn bare_list_outside_a_repo_stays_on_desk_while_the_directory_is_addressable() {
    let _env = env_lock();
    let outside = temp_state_dir("outside-repo");
    let _context = EnvironmentGuard::context_for(&outside);
    let dir = temp_state_dir("outside-rows");
    let mut state = DomainState::new();
    create_task(
        &mut state,
        "global task",
        TaskScope::Global,
        HumanStatus::Ready,
    );
    create_task(
        &mut state,
        "directory task",
        TaskScope::Project {
            path: outside.to_string_lossy().into_owned(),
        },
        HumanStatus::Ready,
    );
    TaskStore::new(&dir).save(&state).expect("seed store");

    let output = list(&[
        "tsk".into(),
        "list".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);

    assert_eq!(output.code, 0);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&output.stdout).expect("JSON rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["title"], "global task");
    assert!(rows[0]["project"].is_null());

    let project = list(&[
        "tsk".into(),
        "list".into(),
        "--project".into(),
        outside.to_string_lossy().into_owned(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(project.code, 0);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&project.stdout).expect("project JSON");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["title"], "directory task");
    assert_eq!(rows[0]["project"], outside.to_string_lossy().as_ref());

    let _ = std::fs::remove_dir_all(outside);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_rejects_conflicting_scope_and_filter_flags_and_missing_project_values() {
    let _env = env_lock();
    let dir = temp_state_dir("conflicts");

    for args in [
        vec![
            "tsk".into(),
            "list".into(),
            "--all".into(),
            "--project".into(),
            "/projects/a".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
        ],
        vec![
            "tsk".into(),
            "list".into(),
            "--all".into(),
            "--desk".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
        ],
        vec![
            "tsk".into(),
            "list".into(),
            "--desk".into(),
            "--project".into(),
            "/projects/a".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
        ],
        vec![
            "tsk".into(),
            "list".into(),
            "--done".into(),
            "--deleted".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
        ],
        vec![
            "tsk".into(),
            "list".into(),
            "-p".into(),
            "--json".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
        ],
        vec![
            "tsk".into(),
            "list".into(),
            "-p".into(),
            "-maintenance".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
        ],
    ] {
        let output = list(&args);
        assert_eq!(output.code, 2);
        assert!(output.stdout.is_empty());
        assert!(output.stderr.contains("usage: tsk list"));
    }

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_thread_parse_rejects_invalid_space_and_equals_forms() {
    let _env = env_lock();
    let dir = temp_state_dir("invalid-thread");

    for thread in ["--thread", "--thread=bad_name"] {
        let mut args = vec!["tsk".into(), "list".into(), thread.into()];
        if thread == "--thread" {
            args.push("bad_name".into());
        }
        args.extend(["--state-dir".into(), state_dir_arg(&dir)]);
        let output = list(&args);
        assert_eq!(output.code, 2, "{thread}");
        assert!(output.stdout.is_empty(), "{thread}");
        assert!(output.stderr.contains("invalid thread name"), "{thread}");
    }

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_equals_project_form_accepts_dash_leading_scope() {
    let _env = env_lock();
    let dir = temp_state_dir("equals-project");
    let mut state = DomainState::new();
    create_task(
        &mut state,
        "maintenance task",
        TaskScope::Project {
            path: "-maintenance".into(),
        },
        HumanStatus::Ready,
    );
    TaskStore::new(&dir).save(&state).expect("seed store");

    let output = list(&[
        "tsk".into(),
        "list".into(),
        "--project=-maintenance".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);

    assert_eq!(output.code, 0);
    assert_eq!(
        serde_json::from_str::<Vec<serde_json::Value>>(&output.stdout).expect("JSON rows"),
        vec![serde_json::json!({
            "id": state.tasks()[0].id,
            "number": 1,
            "title": "maintenance task",
            "status": "ready",
            "project": "-maintenance",
            "assignee": null,
            "assignee_kind": null,
            "base": null,
            "thread": null,
            "after": [],
            "before": [],
            "steps_done": 0,
            "steps_total": 0,
        })]
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_when_state_dir_is_a_file_exits_3() {
    let _env = env_lock();
    let parent = temp_state_dir("state-dir-file");
    let state_file = parent.join("not-a-directory");
    std::fs::write(&state_file, "not a directory").expect("create state-dir file");

    let output = list(&[
        "tsk".into(),
        "list".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&state_file),
    ]);

    assert_eq!(output.code, 3);
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());

    let _ = std::fs::remove_dir_all(parent);
}

#[test]
fn list_state_dir_flag_wins_over_environment() {
    let _env = env_lock();
    let environment_dir = temp_state_dir("environment");
    let argument_dir = temp_state_dir("argument");
    let mut environment_state = DomainState::new();
    create_task(
        &mut environment_state,
        "environment task",
        TaskScope::Global,
        HumanStatus::Ready,
    );
    TaskStore::new(&environment_dir)
        .save(&environment_state)
        .expect("save environment state");
    let mut argument_state = DomainState::new();
    create_task(
        &mut argument_state,
        "argument task",
        TaskScope::Global,
        HumanStatus::Ready,
    );
    TaskStore::new(&argument_dir)
        .save(&argument_state)
        .expect("save argument state");
    let _state_dir = EnvironmentGuard::set("TSK_STATE_DIR", &environment_dir);

    let output = list(&[
        "tsk".into(),
        "list".into(),
        "--desk".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&argument_dir),
    ]);

    assert_eq!(output.code, 0);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&output.stdout).expect("JSON rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["title"], "argument task");

    let _ = std::fs::remove_dir_all(environment_dir);
    let _ = std::fs::remove_dir_all(argument_dir);
}

#[test]
fn list_uses_environment_state_dir_by_default() {
    let _env = env_lock();
    let dir = temp_state_dir("default");
    let mut state = DomainState::new();
    create_task(
        &mut state,
        "environment default task",
        TaskScope::Global,
        HumanStatus::Ready,
    );
    TaskStore::new(&dir)
        .save(&state)
        .expect("save default state");
    let _state_dir = EnvironmentGuard::set("TSK_STATE_DIR", &dir);

    let output = list(&[
        "tsk".into(),
        "list".into(),
        "--desk".into(),
        "--json".into(),
    ]);

    assert_eq!(output.code, 0);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&output.stdout).expect("JSON rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["title"], "environment default task");

    let _ = std::fs::remove_dir_all(dir);
}

/// One task whose steps carry chosen ids `aaa1…`/`aaa2…`, shaped through
/// the store document because step ids are otherwise minted by the domain.
fn state_with_steps(done_first: bool) -> (DomainState, tsk_tui::domain::Step) {
    let mut state = DomainState::new();
    let id = state
        .create(
            "steps target",
            Some("First note\nSecond note".into()),
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            Some("release".into()),
        )
        .expect("seed steps task");
    state.add_step(id, "First step").expect("seed first step");
    state.add_step(id, "Second step").expect("seed second step");
    if done_first {
        let first = state.tasks()[0].steps[0].id;
        state.toggle_step(id, first).expect("seed first step done");
    }
    let mut document = serde_json::to_value(&state).expect("serialize seed state");
    for (index, id) in [
        "aaa11111-0000-4000-8000-000000000001",
        "aaa22222-0000-4000-8000-000000000002",
    ]
    .into_iter()
    .enumerate()
    {
        document["tasks"][0]["steps"][index]["id"] =
            serde_json::json!(uuid::Uuid::parse_str(id).expect("shaped step id"));
    }
    let shaped: DomainState = serde_json::from_value(document).expect("state with shaped step ids");
    let first_step = shaped.tasks()[0].steps[0].clone();
    (shaped, first_step)
}

#[test]
fn list_task_prints_step_lines_with_state_and_short_id() {
    let dir = temp_state_dir("step-lines");
    let (state, first_step) = state_with_steps(true);
    let task = state.tasks()[0].id;
    TaskStore::new(&dir).save(&state).expect("seed store");

    let output = list(&[
        "tsk".into(),
        "list".into(),
        task.to_string(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);

    assert_eq!(output.code, 0, "{}", output.stderr);
    assert!(output.stderr.is_empty());
    assert_eq!(
        without_activity(&output.stdout),
        "OPEN\n - 1 steps target\n   First note\n   Second note\n\n   [x] First step\n   [ ] Second step\n\n   #release\n",
        "direct detail separates notes, steps, and the trailing thread"
    );
    assert_eq!(
        activity_lines(&output.stdout),
        vec![
            "step checked · you <age>",
            "2 steps added · you <age>",
            "created · you <age>",
        ],
        "the activity block lists the latest entries, newest first, grouped"
    );
    assert!(
        first_step.id.to_string().starts_with("aaa1"),
        "printed short id must prefix the step identity"
    );

    let json = list(&[
        "tsk".into(),
        "list".into(),
        task.to_string(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(json.code, 0);
    let expected_json = format!(
        "[{{\"id\":\"{}\",\"number\":1,\"project\":null,\"status\":\"open\",\"title\":\"steps target\",\"notes\":\"First note\\nSecond note\",\"steps\":[{{\"id\":\"{}\",\"done\":true,\"short_id\":\"aaa1\",\"text\":\"First step\"}},{{\"id\":\"aaa22222-0000-4000-8000-000000000002\",\"done\":false,\"short_id\":\"aaa2\",\"text\":\"Second step\"}}],\"steps_done\":1,\"steps_total\":2,\"artifacts\":[],\"assignee\":null,\"assignee_kind\":null,\"base\":null,\"thread\":\"release\",\"after\":[],\"before\":[],\"activity\":",
        task, first_step.id
    );
    assert_eq!(
        json.stdout.split_once("\"activity\":").map(|(head, _)| head.to_string() + "\"activity\":"),
        Some(expected_json),
        "direct JSON keeps title, notes, steps, and thread together in contract order, then activity"
    );
    let value: serde_json::Value = serde_json::from_str(&json.stdout).expect("direct JSON");
    let activity = value[0]["activity"].as_array().expect("activity list");
    assert_eq!(
        activity
            .iter()
            .map(|event| (event["kind"].as_str(), event["by"].as_str()))
            .collect::<Vec<_>>(),
        vec![
            (Some("step_checked"), Some("you")),
            (Some("step_added"), Some("you")),
            (Some("step_added"), Some("you")),
            (Some("created"), Some("you")),
        ],
        "activity lists every event newest first with its author"
    );
    assert!(activity
        .iter()
        .all(|event| event["at"].is_array() && event.get("detail").is_some()));

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn direct_json_includes_the_full_existing_dispatch_base_and_commit() {
    let dir = temp_state_dir("dispatch-detail");
    let mut state = DomainState::new();
    let id = state
        .create(
            "dispatched",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create task");
    state
        .record_dispatch(
            id,
            Dispatch {
                argv: vec!["runner".into()],
                worktree: "/tmp/worktree".into(),
                branch: "tsk/t1-dispatched".into(),
                base: Some("origin/main".into()),
                base_commit: Some("0123456789abcdef".into()),
                base_remote: None,
                base_ref: None,
                host: tsk_tui::domain::AgentHost::Herdr,
                session: "workspace-1".into(),
                at: SystemTime::now(),
                cleaned: false,
                env: None,
                operation_id: None,
            },
        )
        .expect("record dispatch");
    TaskStore::new(&dir).save(&state).expect("seed store");

    let output = list(&[
        "tsk".into(),
        "list".into(),
        "T1".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(output.code, 0, "{output:?}");
    let rows: Vec<serde_json::Value> = serde_json::from_str(&output.stdout).expect("JSON rows");
    assert_eq!(rows[0]["dispatch"]["base"], "origin/main");
    assert_eq!(rows[0]["dispatch"]["base_commit"], "0123456789abcdef");
    assert_eq!(rows[0]["dispatch"]["host"], "herdr");
    assert_eq!(rows[0]["dispatch"]["session"], "workspace-1");
    assert_eq!(
        rows[0]["dispatch"]["herdr_workspace_id"], "workspace-1",
        "a Herdr dispatch keeps its workspace id under the original key"
    );

    // An agent in one pane of a workspace names the workspace there.
    let mut record = state.get(id).unwrap().dispatch.clone().unwrap();
    record.session = "w1/w1:p2".into();
    assert_eq!(record.herdr_workspace(), Some("w1"));
    state
        .record_dispatch(id, record.clone())
        .expect("record split dispatch");
    TaskStore::new(&dir).save(&state).expect("save");
    let output = list(&[
        "tsk".into(),
        "list".into(),
        "T1".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&output.stdout).expect("JSON rows");
    assert_eq!(rows[0]["dispatch"]["session"], "w1/w1:p2");
    assert_eq!(rows[0]["dispatch"]["herdr_workspace_id"], "w1");

    // A Rex dispatch names its session only.
    record.host = tsk_tui::domain::AgentHost::Rex;
    record.session = "session:s1".into();
    state
        .record_dispatch(id, record)
        .expect("record Rex dispatch");
    TaskStore::new(&dir).save(&state).expect("save");
    let output = list(&[
        "tsk".into(),
        "list".into(),
        "T1".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&output.stdout).expect("JSON rows");
    assert_eq!(rows[0]["dispatch"]["host"], "rex");
    assert_eq!(rows[0]["dispatch"]["session"], "session:s1");
    assert!(rows[0]["dispatch"].get("herdr_workspace_id").is_none());

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_task_without_steps_keeps_task_rows_and_rejects_conflicting_flags() {
    let dir = temp_state_dir("task-without-steps");
    let mut state = DomainState::new();
    create_task(
        &mut state,
        "plain target",
        TaskScope::Global,
        HumanStatus::Ready,
    );
    TaskStore::new(&dir).save(&state).expect("seed store");
    let task = state.tasks()[0].id;

    let plain = list(&[
        "tsk".into(),
        "list".into(),
        task.to_string(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(plain.code, 0);
    assert_eq!(
        without_activity(&plain.stdout),
        "READY\n - 1 plain target\n"
    );

    let plain_json = list(&[
        "tsk".into(),
        "list".into(),
        task.to_string(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(plain_json.code, 0);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&plain_json.stdout).expect("JSON rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["notes"], serde_json::Value::Null);
    assert_eq!(rows[0]["steps"], serde_json::json!([]));
    assert_eq!(rows[0]["thread"], serde_json::Value::Null);
    let raw = plain_json.stdout.as_str();
    assert!(
        raw.contains("\"status\":\"ready\",\"title\":\"plain target\",\"notes\":null,\"steps\":[],\"steps_done\":0,\"steps_total\":0,\"artifacts\":[],\"assignee\":null,\"assignee_kind\":null,\"base\":null,\"thread\":null"),
        "direct JSON keeps empty detail fields and their contract order: {raw}"
    );

    for extra in ["--desk", "--all", "--done", "--deleted"] {
        let output = list(&[
            "tsk".into(),
            "list".into(),
            task.to_string(),
            extra.into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
        ]);
        assert_eq!(output.code, 2, "task id with {extra} is usage");
        assert!(output.stdout.is_empty());
        assert!(output.stderr.contains("usage: tsk list"));
    }
    let threaded = list(&[
        "tsk".into(),
        "list".into(),
        task.to_string(),
        "--thread".into(),
        "release".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(threaded.code, 2, "task id with --thread is usage");
    assert!(threaded.stdout.is_empty());
    assert!(threaded.stderr.contains("usage: tsk list"));

    let invalid = list(&[
        "tsk".into(),
        "list".into(),
        "not-a-uuid".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(invalid.code, 2);
    assert!(invalid.stdout.is_empty());
    assert!(invalid.stderr.contains("invalid task id"));

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_thread_filters_after_scope_selection() {
    let _env = env_lock();
    let dir = temp_state_dir("thread-filter");
    let mut state = DomainState::new();
    create_task_with_thread(
        &mut state,
        "selected thread",
        TaskScope::Project {
            path: "/projects/selected".into(),
        },
        HumanStatus::Ready,
        Some("release"),
    );
    create_task_with_thread(
        &mut state,
        "selected other thread",
        TaskScope::Project {
            path: "/projects/selected".into(),
        },
        HumanStatus::Ready,
        Some("ops"),
    );
    create_task_with_thread(
        &mut state,
        "other scope same thread",
        TaskScope::Project {
            path: "/projects/other".into(),
        },
        HumanStatus::Ready,
        Some("release"),
    );
    TaskStore::new(&dir).save(&state).expect("seed store");

    let scoped = list(&[
        "tsk".into(),
        "list".into(),
        "--project".into(),
        "selected".into(),
        "--thread".into(),
        "Release".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);

    assert_eq!(scoped.code, 0, "{}", scoped.stderr);
    assert_eq!(
        serde_json::from_str::<Vec<serde_json::Value>>(&scoped.stdout)
            .expect("scoped JSON rows")
            .iter()
            .map(|row| row["title"].as_str().expect("title"))
            .collect::<Vec<_>>(),
        vec!["selected thread"]
    );

    let all = list(&[
        "tsk".into(),
        "list".into(),
        "--all".into(),
        "--thread=RELEASE".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(all.code, 0, "{}", all.stderr);
    assert_eq!(
        serde_json::from_str::<Vec<serde_json::Value>>(&all.stdout)
            .expect("all JSON rows")
            .iter()
            .map(|row| row["title"].as_str().expect("title"))
            .collect::<Vec<_>>(),
        vec!["selected thread", "other scope same thread"]
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn json_rows_always_carry_thread_field() {
    let _env = env_lock();
    let dir = temp_state_dir("thread-json");
    let mut state = DomainState::new();
    create_task_with_thread(
        &mut state,
        "threaded",
        TaskScope::Global,
        HumanStatus::Ready,
        Some("release"),
    );
    create_task(
        &mut state,
        "unthreaded",
        TaskScope::Global,
        HumanStatus::Ready,
    );
    TaskStore::new(&dir).save(&state).expect("seed store");

    let output = list(&[
        "tsk".into(),
        "list".into(),
        "--desk".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);

    assert_eq!(output.code, 0, "{}", output.stderr);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&output.stdout).expect("JSON rows");
    assert_eq!(rows[0]["thread"], "release");
    assert!(rows[1].get("thread").expect("unthreaded field").is_null());

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn json_list_rows_include_number() {
    let _env = env_lock();
    let dir = temp_state_dir("json-number");
    let mut state = DomainState::new();
    create_task(
        &mut state,
        "numbered task",
        TaskScope::Global,
        HumanStatus::Ready,
    );
    TaskStore::new(&dir).save(&state).expect("seed store");

    let output = list(&[
        "tsk".into(),
        "list".into(),
        "--desk".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);

    assert_eq!(output.code, 0, "{}", output.stderr);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&output.stdout).expect("JSON rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["number"], 1);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn human_list_rows_show_bare_digits() {
    let _env = env_lock();
    let dir = temp_state_dir("human-number");
    let mut state = DomainState::new();
    create_task(
        &mut state,
        "numbered task",
        TaskScope::Global,
        HumanStatus::Ready,
    );
    TaskStore::new(&dir).save(&state).expect("seed store");

    let output = list(&[
        "tsk".into(),
        "list".into(),
        "--desk".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);

    assert_eq!(output.code, 0, "{}", output.stderr);
    assert_eq!(output.stdout, "READY\n - 1 numbered task\n");
    assert!(!output.stdout.contains("#1"));
    assert!(!output.stdout.contains("T1"));

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_displayed_or_bare_number_finds_the_task_from_another_cwd() {
    let _env = env_lock();
    let invocation_repo = project_repo("number-invocation");
    let _context = EnvironmentGuard::context_for(&invocation_repo);
    let dir = temp_state_dir("number-other-cwd");
    let mut state = DomainState::new();
    let task = create_task_with_thread(
        &mut state,
        "other project task",
        TaskScope::Project {
            path: "/projects/other".into(),
        },
        HumanStatus::Ready,
        None,
    );
    TaskStore::new(&dir).save(&state).expect("seed store");
    let number = TaskStore::new(&dir)
        .load()
        .expect("load store")
        .get(task)
        .expect("task")
        .number
        .expect("task number");

    for operand in [
        number.to_string(),
        format!("T{number}"),
        format!("t{number}"),
    ] {
        let output = list(&[
            "tsk".into(),
            "list".into(),
            operand,
            "--json".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
        ]);

        assert_eq!(output.code, 0, "{}", output.stderr);
        let rows: Vec<serde_json::Value> = serde_json::from_str(&output.stdout).expect("JSON rows");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["id"], task.to_string());
    }
    let _ = std::fs::remove_dir_all(invocation_repo);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_bare_digits_finds_done_and_deleted_tasks() {
    let dir = temp_state_dir("number-done-deleted");
    let mut state = DomainState::new();
    let done = state
        .create(
            "done target",
            Some("done notes".into()),
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            Some("done-thread".into()),
        )
        .expect("create done task");
    state
        .set_status(done, HumanStatus::Done)
        .expect("finish task");
    state.add_step(done, "done step").expect("add done step");
    let deleted = state
        .create(
            "deleted target",
            Some("deleted notes".into()),
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            Some("deleted-thread".into()),
        )
        .expect("create deleted task");
    state
        .add_step(deleted, "deleted step")
        .expect("add deleted step");
    state.soft_delete(deleted).expect("soft delete task");
    TaskStore::new(&dir).save(&state).expect("seed store");

    let persisted = TaskStore::new(&dir).load().expect("load store");
    for (task, label) in [(done, "done"), (deleted, "deleted")] {
        let number = persisted
            .get(task)
            .expect("task")
            .number
            .expect("task number");
        let args = [
            "tsk".into(),
            "list".into(),
            number.to_string(),
            "--state-dir".into(),
            state_dir_arg(&dir),
        ];
        let human = list(&args);
        assert_eq!(human.code, 0, "{}", human.stderr);
        let notes_at = human.stdout.find(&format!("   {label} notes")).unwrap();
        let step_at = human.stdout.find(&format!("   [ ] {label} step")).unwrap();
        let thread_at = human.stdout.find(&format!("   #{label}-thread")).unwrap();
        assert!(
            notes_at < step_at && step_at < thread_at,
            "{}",
            human.stdout
        );

        let mut json_args = args.to_vec();
        json_args.insert(3, "--json".into());
        let output = list(&json_args);
        assert_eq!(output.code, 0, "{}", output.stderr);
        let rows: Vec<serde_json::Value> = serde_json::from_str(&output.stdout).expect("JSON rows");
        assert_eq!(rows[0]["id"], task.to_string());
        assert_eq!(rows[0]["notes"], format!("{label} notes"));
        assert_eq!(rows[0]["steps"][0]["text"], format!("{label} step"));
        assert_eq!(rows[0]["thread"], format!("{label}-thread"));
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_uuid_still_finds_the_task() {
    let dir = temp_state_dir("uuid-address");
    let mut state = DomainState::new();
    let task = create_task_with_thread(
        &mut state,
        "uuid target",
        TaskScope::Global,
        HumanStatus::Ready,
        None,
    );
    TaskStore::new(&dir).save(&state).expect("seed store");

    let output = list(&[
        "tsk".into(),
        "list".into(),
        task.to_string(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(output.code, 0, "{}", output.stderr);
    assert_eq!(
        serde_json::from_str::<Vec<serde_json::Value>>(&output.stdout).expect("JSON rows")[0]["id"],
        task.to_string()
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_bare_digits_with_scope_or_status_flags_is_usage() {
    let dir = temp_state_dir("number-filter-usage");
    let mut state = DomainState::new();
    let task = create_task_with_thread(
        &mut state,
        "number target",
        TaskScope::Global,
        HumanStatus::Ready,
        None,
    );
    TaskStore::new(&dir).save(&state).expect("seed store");
    let number = TaskStore::new(&dir)
        .load()
        .expect("load store")
        .get(task)
        .expect("task")
        .number
        .expect("task number")
        .to_string();

    for flag in ["--desk", "--all", "--thread=release", "--done", "--deleted"] {
        let output = list(&[
            "tsk".into(),
            "list".into(),
            number.clone(),
            flag.into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
        ]);
        assert_eq!(output.code, 2, "number with {flag}");
        assert!(output.stdout.is_empty());
        assert!(output.stderr.contains("usage: tsk list"));
        assert!(output.stderr.contains("cannot be used with"));
        assert!(!output.stderr.contains("invalid task id"));
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_unknown_number_matches_unknown_uuid_refusal() {
    let dir = temp_state_dir("unknown-number");
    let unknown_number = list(&[
        "tsk".into(),
        "list".into(),
        "999".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    let unknown_uuid = list(&[
        "tsk".into(),
        "list".into(),
        "00000000-0000-4000-8000-000000000001".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(unknown_number.code, unknown_uuid.code);
    assert!(unknown_number.stdout.is_empty());
    // The same refusal, each naming the address it could not find.
    assert_eq!(
        unknown_number.stderr.replace("T999", "<task>"),
        unknown_uuid
            .stderr
            .replace("00000000-0000-4000-8000-000000000001", "<task>")
    );
    // One line with the code every other verb gives, and no usage: the command was fine.
    assert_eq!(unknown_number.code, 1);
    assert_eq!(
        unknown_number.stderr,
        "tsk list: unknown-task: T999 is not on the board\n"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn human_output_appends_thread_marker_iff_row_threaded_snapshots() {
    let _env = env_lock();
    let repo = project_repo("thread-human");
    let _context = EnvironmentGuard::context_for(&repo);
    let dir = temp_state_dir("thread-human");
    let project = TaskScope::Project {
        path: repo.to_string_lossy().into_owned(),
    };
    let mut state = DomainState::new();
    create_task_with_thread(
        &mut state,
        "scoped threaded",
        project.clone(),
        HumanStatus::Ready,
        Some("alpha"),
    );
    create_task(
        &mut state,
        "scoped unthreaded",
        project.clone(),
        HumanStatus::Ready,
    );
    create_task_with_thread(
        &mut state,
        "global threaded",
        TaskScope::Global,
        HumanStatus::Ready,
        Some("ops"),
    );
    let step = create_task_with_thread(
        &mut state,
        "step threaded",
        TaskScope::Global,
        HumanStatus::Done,
        Some("steps"),
    );
    state.add_step(step, "Keep this line").expect("add step");
    TaskStore::new(&dir).save(&state).expect("seed store");
    let project_name = repo
        .file_name()
        .and_then(|name| name.to_str())
        .expect("project basename");

    let scoped = list(&[
        "tsk".into(),
        "list".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(
        scoped.stdout,
        "READY\n - 1 scoped threaded #alpha\n - 2 scoped unthreaded\n"
    );

    let all = list(&[
        "tsk".into(),
        "list".into(),
        "--all".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(
        all.stdout,
        format!(
            "READY\n  {project_name}\n    - 1 scoped threaded #alpha\n    - 2 scoped unthreaded\n  desk\n    - 3 global threaded #ops\n"
        )
    );

    let single = list(&[
        "tsk".into(),
        "list".into(),
        step.to_string(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(
        without_activity(&single.stdout),
        "DONE\n - 4 step threaded\n   [ ] Keep this line\n\n   #steps\n"
    );

    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn default_list_views_exclude_archived_tasks_and_tasks_of_archived_projects() {
    let dir = temp_state_dir("archived-excluded");
    let mut state = DomainState::new();
    create_task(
        &mut state,
        "archived open task",
        TaskScope::Global,
        HumanStatus::Ready,
    );
    create_task(
        &mut state,
        "visible open task",
        TaskScope::Global,
        HumanStatus::Ready,
    );
    create_task(
        &mut state,
        "archived done task",
        TaskScope::Global,
        HumanStatus::Done,
    );
    create_task(
        &mut state,
        "visible done task",
        TaskScope::Global,
        HumanStatus::Done,
    );
    let project_archived_id = state
        .create(
            "project archived open",
            None,
            TaskScope::Project {
                path: "/repos/gone".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    state
        .archive_project("/repos/gone")
        .expect("archive project");
    for title in ["archived open task", "archived done task"] {
        let id = state
            .tasks()
            .iter()
            .find(|task| task.title == title)
            .expect("created task")
            .id;
        state.archive_task(id).expect("archive task");
    }
    let _ = project_archived_id;
    TaskStore::new(&dir).save(&state).expect("seed store");

    let output = list(&[
        "tsk".into(),
        "list".into(),
        "--all".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(output.code, 0);
    assert!(
        output.stdout.contains("visible open task"),
        "the live task lists: {output:?}"
    );
    for absent in [
        "archived open task",
        "archived done task",
        "project archived open",
    ] {
        assert!(
            !output.stdout.contains(absent),
            "the open view must exclude {absent:?}: {output:?}"
        );
    }

    let done = list(&[
        "tsk".into(),
        "list".into(),
        "--done".into(),
        "--all".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(done.code, 0);
    assert!(
        done.stdout.contains("visible done task") && !done.stdout.contains("archived done task"),
        "the done view excludes archived tasks: {done:?}"
    );
}

#[test]
fn every_list_view_omits_notices_and_a_notice_uuid_is_unknown() {
    let dir = temp_state_dir("notices-omitted");
    let mut state = DomainState::new();
    create_task(
        &mut state,
        "ordinary task",
        TaskScope::Global,
        HumanStatus::Ready,
    );
    create_task(
        &mut state,
        "ordinary done",
        TaskScope::Global,
        HumanStatus::Done,
    );
    let notice = |state: &mut DomainState, catalog_id: &str, title: &str, status| {
        state
            .create_notice(
                catalog_id,
                title,
                None,
                status,
                TaskScope::Global,
                Vec::new(),
            )
            .expect("create notice")
    };
    let open_notice = notice(&mut state, "welcome", "open notice", HumanStatus::Ready);
    notice(&mut state, "seen", "done notice", HumanStatus::Done);
    let deleted_notice = notice(&mut state, "gone", "deleted notice", HumanStatus::Ready);
    state.soft_delete(deleted_notice).expect("soft delete");
    let archived_notice = notice(&mut state, "filed", "archived notice", HumanStatus::Ready);
    state.archive_task(archived_notice).expect("archive");
    TaskStore::new(&dir).save(&state).expect("seed store");

    let run = |extra: &[&str]| {
        let mut args: Vec<String> = vec!["tsk".into(), "list".into(), "--desk".into()];
        args.extend(extra.iter().map(|flag| flag.to_string()));
        args.push("--state-dir".into());
        args.push(state_dir_arg(&dir));
        list(&args)
    };

    let open = run(&[]);
    assert_eq!(open.code, 0);
    assert_eq!(open.stdout, "READY\n - 1 ordinary task\n");

    let done = run(&["--done"]);
    assert_eq!(done.code, 0);
    assert_eq!(done.stdout, "DONE\n - 2 ordinary done\n");

    let deleted = run(&["--deleted"]);
    assert_eq!(deleted.code, 0);
    assert_eq!(deleted.stdout, "", "a deleted notice is not a deleted row");

    let archived = run(&["--archived"]);
    assert_eq!(archived.code, 0);
    assert_eq!(
        archived.stdout, "",
        "an archived notice is not an archived row"
    );

    let json = run(&["--json"]);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&json.stdout).expect("JSON rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["number"], 1);
    assert!(rows[0].get("notice").is_none());

    let by_uuid = list(&[
        "tsk".into(),
        "list".into(),
        open_notice.to_string(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(by_uuid.code, 1);
    assert!(by_uuid.stderr.contains("unknown-task: "), "{by_uuid:?}");
}

#[test]
fn list_archived_marks_task_and_project_rows_once_per_id() {
    let dir = temp_state_dir("archived-view");
    let mut state = DomainState::new();
    create_task(
        &mut state,
        "individually archived",
        TaskScope::Global,
        HumanStatus::Ready,
    );
    let individually = state
        .tasks()
        .iter()
        .find(|task| task.title == "individually archived")
        .expect("created")
        .id;
    state.archive_task(individually).expect("archive it");
    create_task(
        &mut state,
        "in archived project",
        TaskScope::Project {
            path: "/repos/gone".into(),
        },
        HumanStatus::Started,
    );
    let _in_project = state
        .tasks()
        .iter()
        .find(|task| task.title == "in archived project")
        .expect("created")
        .id;
    let both_id = state
        .create(
            "archived in archived project",
            None,
            TaskScope::Project {
                path: "/repos/gone".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    state.archive_task(both_id).expect("archive it");
    state
        .archive_project("/repos/gone")
        .expect("archive project");
    // One soft-deleted archived task never lists.
    let deleted_id = state
        .create(
            "archived deleted",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    state.archive_task(deleted_id).expect("archive it");
    state.soft_delete(deleted_id).expect("soft delete it");
    TaskStore::new(&dir).save(&state).expect("seed store");

    let human = list(&[
        "tsk".into(),
        "list".into(),
        "--archived".into(),
        "--all".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(human.code, 0, "{:?}", human.stderr);
    let listed: Vec<&str> = human
        .stdout
        .lines()
        .filter(|line| line.trim_start().starts_with("- "))
        .collect();
    assert_eq!(listed.len(), 3, "one row per archived task id: {human:?}");
    assert!(
        human.stdout.contains("individually archived · archived"),
        "{human:?}"
    );
    assert!(
        human
            .stdout
            .contains("in archived project · project archived"),
        "{human:?}"
    );
    assert!(
        human
            .stdout
            .contains("archived in archived project · archived"),
        "{human:?}"
    );
    assert!(
        !human.stdout.contains("archived deleted"),
        "soft-deleted archived tasks never list: {human:?}"
    );

    let json = list(&[
        "tsk".into(),
        "list".into(),
        "--archived".into(),
        "--all".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(json.code, 0);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&json.stdout).expect("JSON rows");
    assert_eq!(rows.len(), 3, "one row per id");
    let row_for = |title: &str| {
        rows.iter()
            .find(|row| row["title"] == title)
            .unwrap_or_else(|| panic!("no row for {title}"))
    };
    assert_eq!(row_for("individually archived")["archived"], "archived");
    assert_eq!(
        row_for("in archived project")["archived"],
        "project archived"
    );
    assert_eq!(
        row_for("archived in archived project")["archived"],
        "archived",
        "the task flag wins over the project mark"
    );
}

#[test]
fn archived_conflicts_are_usage_errors() {
    let dir = temp_state_dir("archived-conflicts");
    for (extra, label) in [
        (vec!["--done".to_string()], "--done"),
        (vec!["--deleted".to_string()], "--deleted"),
    ] {
        let mut args = vec![
            "tsk".to_string(),
            "list".to_string(),
            "--archived".to_string(),
            "--state-dir".to_string(),
            state_dir_arg(&dir),
        ];
        args.extend(extra);
        let output = list(&args);
        assert_eq!(output.code, 2, "{label}: {output:?}");
        assert!(
            output.stderr.contains("--archived"),
            "{label} conflict must name --archived: {:?}",
            output.stderr
        );
    }

    let with_task = list(&[
        "tsk".into(),
        "list".into(),
        "--archived".into(),
        "T1".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(with_task.code, 2, "{with_task:?}");
    assert!(
        with_task.stderr.contains("--archived"),
        "task-operand conflict must name --archived: {:?}",
        with_task.stderr
    );
}

#[test]
fn list_open_and_ready_filters_and_json_status() {
    let dir = temp_state_dir("open-ready-filter");
    let mut state = DomainState::new();
    create_task(
        &mut state,
        "inbox row",
        TaskScope::Global,
        HumanStatus::Open,
    );
    create_task(
        &mut state,
        "picked row",
        TaskScope::Global,
        HumanStatus::Ready,
    );
    create_task(
        &mut state,
        "started row",
        TaskScope::Global,
        HumanStatus::Started,
    );
    TaskStore::new(&dir).save(&state).expect("seed store");

    let open = list(&[
        "tsk".into(),
        "list".into(),
        "--open".into(),
        "--json".into(),
        "--desk".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(open.code, 0, "{}", open.stderr);
    let open_rows: Vec<serde_json::Value> = serde_json::from_str(&open.stdout).expect("open JSON");
    assert_eq!(open_rows.len(), 1);
    assert_eq!(open_rows[0]["title"], "inbox row");
    assert_eq!(open_rows[0]["status"], "open");

    let ready = list(&[
        "tsk".into(),
        "list".into(),
        "--ready".into(),
        "--json".into(),
        "--desk".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(ready.code, 0, "{}", ready.stderr);
    let ready_rows: Vec<serde_json::Value> =
        serde_json::from_str(&ready.stdout).expect("ready JSON");
    assert_eq!(ready_rows.len(), 1);
    assert_eq!(ready_rows[0]["title"], "picked row");
    assert_eq!(ready_rows[0]["status"], "ready");

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_open_and_ready_conflicts_are_usage_errors() {
    let dir = temp_state_dir("open-ready-conflicts");
    for extra in [
        vec!["--ready".to_string()],
        vec!["--done".to_string()],
        vec!["--deleted".to_string()],
        vec!["--archived".to_string()],
    ] {
        let mut args = vec![
            "tsk".to_string(),
            "list".to_string(),
            "--open".to_string(),
            "--state-dir".to_string(),
            state_dir_arg(&dir),
        ];
        args.extend(extra.clone());
        let output = list(&args);
        assert_eq!(output.code, 2, "{extra:?}: {output:?}");
        assert!(output.stdout.is_empty());
        assert!(output.stderr.contains("cannot be used"));
    }

    let with_task = list(&[
        "tsk".into(),
        "list".into(),
        "T1".into(),
        "--ready".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(with_task.code, 2, "{with_task:?}");
    assert!(with_task.stderr.contains("cannot be used"));

    let _ = std::fs::remove_dir_all(dir);
}

/// Launched from `work/alpha` while the store knows the same repository as the
/// symlink `links/beta` (plus a legacy task under the launch spelling and one under a
/// second alias `mirror/alpha`), bare `list` and
/// `-p` by either basename or path list the project's tasks and nothing else.
#[cfg(unix)]
#[test]
fn list_from_an_aliased_launch_repo_matches_the_stored_project() {
    let _env = env_lock();
    let root = temp_state_dir("alias-root");
    let real = root.join("work").join("alpha");
    std::fs::create_dir_all(real.join(".git")).expect("create git marker");
    std::fs::create_dir(root.join("links")).expect("links directory");
    let alias = root.join("links").join("beta");
    std::os::unix::fs::symlink(&real, &alias).expect("alias");
    // A second alias sharing the launch basename must not make `-p alpha` ambiguous.
    std::fs::create_dir(root.join("mirror")).expect("mirror directory");
    let mirror = root.join("mirror").join("alpha");
    std::os::unix::fs::symlink(&real, &mirror).expect("mirror alias");
    let other = project_repo("alias-other");
    let _context = EnvironmentGuard::context_for(&real);
    let dir = temp_state_dir("alias-rows");
    let mut state = DomainState::new();
    let stored = TaskScope::Project {
        path: alias.to_string_lossy().into_owned(),
    };
    create_task(&mut state, "stored", stored.clone(), HumanStatus::Ready);
    create_task(
        &mut state,
        "legacy twin",
        TaskScope::Project {
            path: real.to_string_lossy().into_owned(),
        },
        HumanStatus::Open,
    );
    create_task(
        &mut state,
        "mirror",
        TaskScope::Project {
            path: mirror.to_string_lossy().into_owned(),
        },
        HumanStatus::Started,
    );
    create_task(&mut state, "desk", TaskScope::Global, HumanStatus::Ready);
    create_task(
        &mut state,
        "elsewhere",
        TaskScope::Project {
            path: other.to_string_lossy().into_owned(),
        },
        HumanStatus::Ready,
    );
    TaskStore::new(&dir).save(&state).expect("save fixture");

    for project in [
        None,
        Some("alpha".to_string()),
        Some("beta".to_string()),
        Some(real.to_string_lossy().into_owned()),
    ] {
        let mut args: Vec<String> = vec![
            "tsk".into(),
            "list".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--json".into(),
        ];
        if let Some(project) = &project {
            args.extend(["-p".into(), project.clone()]);
        }
        let output = list(&args);
        assert_eq!(output.code, 0, "{}", output.stderr);
        let rows: Vec<serde_json::Value> = serde_json::from_str(&output.stdout).expect("rows");
        let mut titles: Vec<&str> = rows
            .iter()
            .map(|row| row["title"].as_str().expect("title"))
            .collect();
        titles.sort();
        assert_eq!(
            titles,
            vec!["legacy twin", "mirror", "stored"],
            "-p {project:?}"
        );
    }
    let reloaded = TaskStore::new(&dir).load().expect("reload");
    assert_eq!(
        reloaded.tasks()[0].scope,
        stored,
        "list never moves a scope"
    );
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(other);
    let _ = std::fs::remove_dir_all(dir);
}

/// A verb run by a dispatched agent (`TSK_AGENT`) records the agent as the author, with what
/// changed; the same verb without it records you. JSON lists both, newest first.
#[test]
fn activity_records_the_agent_from_tsk_agent_and_you_otherwise() {
    let _lock = env_lock();
    let dir = temp_state_dir("activity-author");
    let mut state = DomainState::new();
    create_task(
        &mut state,
        "authored target",
        TaskScope::Global,
        HumanStatus::Open,
    );
    TaskStore::new(&dir).save(&state).expect("seed store");
    let status = |to: &str| {
        run_with(
            [
                "tsk",
                "status",
                "1",
                to,
                "--state-dir",
                &state_dir_arg(&dir),
            ],
            Cursor::new(Vec::<u8>::new()),
            true,
        )
    };
    {
        let _agent = EnvironmentGuard::set("TSK_AGENT", "claude");
        assert_eq!(status("started").code, 0);
    }
    {
        let _agent = EnvironmentGuard::set("TSK_AGENT", "");
        assert_eq!(status("ready").code, 0);
    }
    {
        // `edit` names no author itself: the whole verb runs as the agent.
        let _agent = EnvironmentGuard::set("TSK_AGENT", "claude");
        let edit = run_with(
            [
                "tsk",
                "edit",
                "1",
                "--notes",
                "from the agent",
                "--state-dir",
                &state_dir_arg(&dir),
            ],
            Cursor::new(Vec::<u8>::new()),
            true,
        );
        assert_eq!(edit.code, 0, "{}", edit.stderr);
    }
    let json = list(&[
        "tsk".into(),
        "list".into(),
        "1".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    let value: serde_json::Value = serde_json::from_str(&json.stdout).expect("json");
    let activity = value[0]["activity"].as_array().expect("activity");
    assert_eq!(activity[0]["by"], "claude");
    assert_eq!(activity[0]["kind"], "edited");
    assert_eq!(
        activity[0]["detail"],
        serde_json::json!({"fields": ["notes"]})
    );
    let activity = &activity[1..];
    assert_eq!(activity[0]["by"], "you");
    assert_eq!(
        activity[0]["detail"],
        serde_json::json!({"from": "started", "to": "ready"})
    );
    assert_eq!(activity[1]["by"], "claude");
    assert_eq!(activity[1]["kind"], "status_set");
    assert_eq!(
        activity[1]["detail"],
        serde_json::json!({"from": "open", "to": "started"})
    );

    let plain = list(&[
        "tsk".into(),
        "list".into(),
        "1".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
    ]);
    assert_eq!(
        activity_lines(&plain.stdout)[..3],
        [
            "notes edited · @claude <age>".to_string(),
            "started → ready · you <age>".to_string(),
            "open → started · @claude <age>".to_string(),
        ]
    );
}

fn cli(dir: &Path, args: &[&str]) -> tsk_tui::cli::CliOutput {
    let mut argv: Vec<String> = vec!["tsk".into()];
    argv.extend(args.iter().map(|arg| (*arg).to_owned()));
    argv.push("--state-dir".into());
    argv.push(state_dir_arg(dir));
    run_with(&argv, Cursor::new(Vec::<u8>::new()), true)
}

fn listed_numbers(dir: &Path, args: &[&str]) -> Vec<u64> {
    let mut list_args = vec!["list", "--json"];
    list_args.extend_from_slice(args);
    let output = cli(dir, &list_args);
    assert_eq!(output.code, 0, "{}", output.stderr);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&output.stdout).expect("JSON rows");
    rows.iter()
        .map(|row| row["number"].as_u64().expect("number"))
        .collect()
}

fn set_status(dir: &Path, task: &str, status: &str) {
    let output = cli(dir, &["status", task, status]);
    assert_eq!(output.code, 0, "{}", output.stderr);
}

#[test]
fn list_ready_puts_the_oldest_pick_first_like_the_board() {
    let _env = env_lock();
    let dir = temp_state_dir("ready-pick-order");
    let mut state = DomainState::new();
    for title in ["first captured", "second captured"] {
        state
            .create(
                title,
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create task");
    }
    TaskStore::new(&dir).save(&state).expect("seed store");

    // GitHub #123: T2 picked before T1 lists first.
    set_status(&dir, "T2", "ready");
    set_status(&dir, "T1", "ready");
    assert_eq!(listed_numbers(&dir, &["--desk", "--ready"]), vec![2, 1]);
    assert_eq!(listed_numbers(&dir, &["--desk"]), vec![2, 1]);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_orders_each_status_group_like_its_board_section() {
    let _env = env_lock();
    let dir = temp_state_dir("group-order");
    let mut state = DomainState::new();
    for number in 1..=12 {
        state
            .create(
                format!("task {number}"),
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create task");
    }
    TaskStore::new(&dir).save(&state).expect("seed store");

    // Within each pair the lower number changes status first.
    for (first, second, status) in [
        ("T1", "T2", "started"),
        ("T3", "T4", "ready"),
        ("T7", "T8", "blocked"),
        ("T9", "T10", "review"),
        ("T11", "T12", "done"),
    ] {
        set_status(&dir, first, status);
        set_status(&dir, second, status);
    }
    // Open stays capture order even when the later capture changed status first.
    set_status(&dir, "T6", "ready");
    set_status(&dir, "T6", "open");
    set_status(&dir, "T5", "ready");
    set_status(&dir, "T5", "open");

    // STARTED, BLOCKED, REVIEW (and done): newest status change first. READY: oldest
    // pick first. OPEN: oldest capture first.
    assert_eq!(
        listed_numbers(&dir, &["--desk"]),
        vec![2, 1, 3, 4, 5, 6, 8, 7, 10, 9]
    );
    assert_eq!(listed_numbers(&dir, &["--desk", "--done"]), vec![12, 11]);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_all_groups_interleaved_scopes_by_first_row_and_keeps_board_order_inside() {
    let _env = env_lock();
    let dir = temp_state_dir("interleaved-scopes");
    let other = TaskScope::Project {
        path: "/projects/other".into(),
    };
    let mut state = DomainState::new();
    for number in 1..=8 {
        let scope = if number % 2 == 1 {
            TaskScope::Global
        } else {
            other.clone()
        };
        state
            .create(
                format!("task {number}"),
                None,
                scope,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create task");
    }
    TaskStore::new(&dir).save(&state).expect("seed store");

    // Started in capture order (newest change first lists 4, 3, 2, 1); picked in
    // reverse capture order (oldest pick first lists 8, 7, 6, 5).
    for task in ["T1", "T2", "T3", "T4"] {
        set_status(&dir, task, "started");
    }
    for task in ["T8", "T7", "T6", "T5"] {
        set_status(&dir, task, "ready");
    }

    // JSON is the flat board order, scopes interleaved.
    assert_eq!(
        listed_numbers(&dir, &["--all"]),
        vec![4, 3, 2, 1, 8, 7, 6, 5]
    );
    // Human output groups each status by scope: groups ordered by their first row,
    // rows inside a group in board order.
    let human = cli(&dir, &["list", "--all"]);
    assert_eq!(human.code, 0, "{}", human.stderr);
    assert_eq!(
        human.stdout,
        "STARTED\n  other\n    - 4 task 4\n    - 2 task 2\n  desk\n    - 3 task 3\n    - 1 task 1\n\nREADY\n  other\n    - 8 task 8\n    - 6 task 6\n  desk\n    - 7 task 7\n    - 5 task 5\n"
    );

    let _ = std::fs::remove_dir_all(dir);
}

/// Two repos plus the desk, threads spread across them. Status changes are spaced so
/// the board's hottest-first group order is deterministic; later rows are hotter.
/// Returns (state dir, alpha repo, beta repo).
fn seed_threads_across_scopes(label: &str) -> (PathBuf, PathBuf, PathBuf) {
    let dir = temp_state_dir(label);
    let alpha = project_repo(&format!("{label}-alpha"));
    let beta = project_repo(&format!("{label}-beta"));
    let scope = |repo: &Path| TaskScope::Project {
        path: repo.to_string_lossy().into_owned(),
    };
    let mut state = DomainState::new();
    for (title, scope, status, thread) in [
        (
            "alpha api",
            scope(&alpha),
            HumanStatus::Started,
            Some("api"),
        ),
        ("beta loose", scope(&beta), HumanStatus::Started, None),
        (
            "alpha release",
            scope(&alpha),
            HumanStatus::Started,
            Some("release"),
        ),
        (
            "desk release",
            TaskScope::Global,
            HumanStatus::Started,
            Some("release"),
        ),
        ("desk loose", TaskScope::Global, HumanStatus::Started, None),
        (
            "beta release",
            scope(&beta),
            HumanStatus::Ready,
            Some("release"),
        ),
    ] {
        create_task_with_thread(&mut state, title, scope, status, thread);
        std::thread::sleep(std::time::Duration::from_millis(3));
    }
    TaskStore::new(&dir).save(&state).expect("seed store");
    (dir, alpha, beta)
}

fn list_args(dir: &Path, rest: &[&str]) -> Vec<String> {
    let mut args: Vec<String> = vec!["tsk".into(), "list".into()];
    args.extend(rest.iter().map(|arg| arg.to_string()));
    args.extend(["--state-dir".into(), state_dir_arg(dir)]);
    args
}

fn json_rows(output: &tsk_tui::cli::CliOutput) -> Vec<serde_json::Value> {
    assert_eq!(output.code, 0, "{}", output.stderr);
    serde_json::from_str(&output.stdout).expect("JSON rows")
}

fn titles(rows: &[serde_json::Value]) -> Vec<String> {
    rows.iter()
        .map(|row| row["title"].as_str().expect("title").to_owned())
        .collect()
}

fn groups(rows: &[serde_json::Value]) -> Vec<String> {
    rows.iter()
        .map(|row| row["group"].as_str().expect("group").to_owned())
        .collect()
}

#[test]
fn list_repeated_scope_or_thread_flag_is_usage() {
    let _env = env_lock();
    let (dir, _alpha, _beta) = seed_threads_across_scopes("repeated");
    let state = state_dir_arg(&dir);

    for repeated in [
        vec!["-p", "alpha", "-p", "beta"],
        vec!["--project=alpha", "--project", "beta"],
        vec!["--thread", "api", "--thread=release"],
        vec!["--state-dir", state.as_str()],
        vec!["--all", "--group", "thread", "--group", "none"],
        vec!["--sort=title", "--sort", "recent"],
    ] {
        let output = list(&list_args(&dir, &repeated));
        assert_eq!(output.code, 2, "{repeated:?}: {}", output.stdout);
        assert!(output.stdout.is_empty(), "{repeated:?}");
        assert!(
            output.stderr.contains("given more than once"),
            "{repeated:?}: {}",
            output.stderr
        );
    }

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_no_thread_filters_within_scope() {
    let _env = env_lock();
    let (dir, alpha, beta) = seed_threads_across_scopes("no-thread");
    let alpha_path = alpha.to_string_lossy().into_owned();
    let beta_path = beta.to_string_lossy().into_owned();

    let all = json_rows(&list(&list_args(&dir, &["--all", "--no-thread", "--json"])));
    assert_eq!(titles(&all), vec!["desk loose", "beta loose"]);
    assert!(all.iter().all(|row| row["thread"].is_null()));
    let desk = json_rows(&list(&list_args(
        &dir,
        &["--desk", "--no-thread", "--json"],
    )));
    assert_eq!(titles(&desk), vec!["desk loose"]);
    let project = json_rows(&list(&list_args(
        &dir,
        &["-p", &beta_path, "--no-thread", "--json"],
    )));
    assert_eq!(titles(&project), vec!["beta loose"]);
    let alpha_only = json_rows(&list(&list_args(
        &dir,
        &["-p", &alpha_path, "--no-thread", "--json"],
    )));
    assert!(alpha_only.is_empty(), "alpha has no unthreaded task");

    // Every view: done, archived, deleted.
    let mut state = TaskStore::new(&dir).load().expect("load");
    let id_of = |state: &DomainState, title: &str| {
        state
            .tasks()
            .iter()
            .find(|task| task.title == title)
            .expect("seeded task")
            .id
    };
    let (loose, release) = (id_of(&state, "desk loose"), id_of(&state, "desk release"));
    state.set_status(loose, HumanStatus::Done).expect("done");
    state.set_status(release, HumanStatus::Done).expect("done");
    TaskStore::new(&dir).save(&state).expect("save");
    let done = json_rows(&list(&list_args(
        &dir,
        &["--desk", "--done", "--no-thread", "--json"],
    )));
    assert_eq!(titles(&done), vec!["desk loose"]);

    state.archive_task(loose).expect("archive");
    state.archive_task(release).expect("archive");
    TaskStore::new(&dir).save(&state).expect("save");
    let archived = json_rows(&list(&list_args(
        &dir,
        &["--all", "--archived", "--no-thread", "--json"],
    )));
    assert_eq!(titles(&archived), vec!["desk loose"]);

    let beta_loose = id_of(&state, "beta loose");
    let alpha_api = id_of(&state, "alpha api");
    state.soft_delete(beta_loose).expect("delete");
    state.soft_delete(alpha_api).expect("delete");
    TaskStore::new(&dir).save(&state).expect("save");
    let deleted = json_rows(&list(&list_args(
        &dir,
        &["--all", "--deleted", "--no-thread", "--json"],
    )));
    assert_eq!(titles(&deleted), vec!["beta loose"]);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_no_thread_conflicts_with_thread() {
    let _env = env_lock();
    let dir = temp_state_dir("no-thread-conflict");

    for args in [
        vec!["--no-thread", "--thread", "api"],
        vec!["--thread=api", "--no-thread"],
    ] {
        let output = list(&list_args(&dir, &args));
        assert_eq!(output.code, 2, "{args:?}");
        assert!(output.stdout.is_empty());
        assert!(
            output
                .stderr
                .contains("--no-thread cannot be used with --thread"),
            "{}",
            output.stderr
        );
    }
    let task = list(&list_args(&dir, &["T1", "--no-thread"]));
    assert_eq!(task.code, 2);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_group_thread_orders_groups_hottest_first_under_each_status() {
    let _env = env_lock();
    let (dir, _alpha, _beta) = seed_threads_across_scopes("group-thread");

    let rows = json_rows(&list(&list_args(
        &dir,
        &["--all", "--group", "thread", "--json"],
    )));
    // STARTED: `no thread` holds the hottest row (desk loose), then #release, then #api.
    assert_eq!(
        titles(&rows),
        vec![
            "desk loose",
            "beta loose",
            "desk release",
            "alpha release",
            "alpha api",
            "beta release",
        ]
    );
    assert_eq!(
        groups(&rows),
        vec![
            "no thread",
            "no thread",
            "#release",
            "#release",
            "#api",
            "#release"
        ]
    );

    let human = list(&list_args(&dir, &["--all", "--group=thread"]));
    assert_eq!(human.code, 0, "{}", human.stderr);
    assert!(
        human
            .stdout
            .starts_with("STARTED\n  no thread\n    - 5 desk loose · desk\n"),
        "{}",
        human.stdout
    );
    assert!(
        human
            .stdout
            .contains("\nREADY\n  #release\n    - 6 beta release · "),
        "{}",
        human.stdout
    );
    assert!(
        !human.stdout.contains(" #release ·"),
        "rows drop the grouped thread"
    );

    // Ungrouped JSON keeps no `group` key.
    let plain = json_rows(&list(&list_args(&dir, &["--all", "--json"])));
    assert!(plain.iter().all(|row| row.get("group").is_none()));

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_group_project_needs_all_and_orders_hottest_first() {
    let _env = env_lock();
    let (dir, alpha, beta) = seed_threads_across_scopes("group-project");

    let rows = json_rows(&list(&list_args(
        &dir,
        &["--all", "--group", "project", "--sort", "title", "--json"],
    )));
    // STARTED: desk holds the hottest row, then alpha, then beta; title order inside.
    assert_eq!(
        titles(&rows),
        vec![
            "desk loose",
            "desk release",
            "alpha api",
            "alpha release",
            "beta loose",
            "beta release",
        ]
    );
    let basename = |repo: &Path| {
        repo.file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned()
    };
    let (a, b) = (basename(&alpha), basename(&beta));
    assert_eq!(groups(&rows), vec!["desk", "desk", &a, &a, &b, &b]);

    let human = list(&list_args(&dir, &["--all", "--group", "project"]));
    assert_eq!(human.code, 0, "{}", human.stderr);
    assert!(
        human
            .stdout
            .starts_with("STARTED\n  desk\n    - 5 desk loose\n    - 4 desk release #release\n"),
        "{}",
        human.stdout
    );

    // A single scope has one project, like the project board's `g` choices.
    let alpha_path = alpha.to_string_lossy().into_owned();
    for args in [
        vec!["--group", "project"],
        vec!["--desk", "--group", "project"],
        vec!["-p", alpha_path.as_str(), "--group", "project"],
        vec!["-p", alpha_path.as_str(), "--sort", "project"],
    ] {
        let output = list(&list_args(&dir, &args));
        assert_eq!(output.code, 2, "{args:?}");
        assert!(output.stdout.is_empty());
        assert!(output.stderr.contains("need --all"), "{}", output.stderr);
    }

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_group_and_sort_combine_with_scope_and_thread() {
    let _env = env_lock();
    let (dir, alpha, _beta) = seed_threads_across_scopes("group-combos");
    let alpha_path = alpha.to_string_lossy().into_owned();

    // -p + --group thread: one project's rows grouped by thread.
    let project = json_rows(&list(&list_args(
        &dir,
        &["-p", &alpha_path, "--group", "thread", "--json"],
    )));
    assert_eq!(titles(&project), vec!["alpha release", "alpha api"]);
    assert_eq!(groups(&project), vec!["#release", "#api"]);

    // -p + --sort title: recent order is alpha release, alpha api.
    let by_title = json_rows(&list(&list_args(
        &dir,
        &["-p", &alpha_path, "--sort", "title", "--json"],
    )));
    assert_eq!(titles(&by_title), vec!["alpha api", "alpha release"]);

    // --all + --sort project: alpha, beta, then the desk last; ties keep recent order.
    let by_project = json_rows(&list(&list_args(
        &dir,
        &["--all", "--sort", "project", "--json"],
    )));
    assert_eq!(
        titles(&by_project),
        vec![
            "alpha release",
            "alpha api",
            "beta loose",
            "desk loose",
            "desk release",
            "beta release",
        ]
    );
    assert!(by_project.iter().all(|row| row.get("group").is_none()));

    // Human --all --sort without --group keeps the sort inside each status: no scope
    // sub-headings regroup it, and each row names its scope.
    let human = list(&list_args(&dir, &["--all", "--sort", "title"]));
    assert_eq!(human.code, 0, "{}", human.stderr);
    let started: Vec<&str> = human
        .stdout
        .lines()
        .skip(1)
        .take_while(|line| !line.is_empty())
        .collect();
    assert_eq!(started.len(), 5, "{}", human.stdout);
    for (line, title) in started.iter().zip([
        "alpha api",
        "alpha release",
        "beta loose",
        "desk loose",
        "desk release",
    ]) {
        assert!(
            line.starts_with(" - "),
            "flat rows, no scope sub-heading: {line}"
        );
        assert!(line.contains(title), "{line} should be {title}");
    }
    assert!(started[3].ends_with(" · desk"), "{}", started[3]);

    // --all + --thread + --group project: the cross-project thread view.
    let thread = json_rows(&list(&list_args(
        &dir,
        &[
            "--all", "--thread", "release", "--group", "project", "--json",
        ],
    )));
    assert_eq!(
        titles(&thread),
        vec!["desk release", "alpha release", "beta release"]
    );
    assert_eq!(groups(&thread)[0], "desk");

    // --all + --sort thread (ungrouped): unthreaded last, ties keep recent order.
    let sorted = json_rows(&list(&list_args(
        &dir,
        &["--all", "--sort", "thread", "--json"],
    )));
    assert_eq!(
        titles(&sorted),
        vec![
            "alpha api",
            "desk release",
            "alpha release",
            "desk loose",
            "beta loose",
            "beta release",
        ]
    );

    // A dimension the filter fixes, and the drawer views, refuse like the board.
    for args in [
        vec!["--thread", "api", "--group", "thread"],
        vec!["--no-thread", "--sort", "thread"],
        vec!["--done", "--group", "thread"],
        vec!["--archived", "--sort", "title"],
        vec!["--done", "--sort", "recent"],
        vec!["--archived", "--group", "none"],
        vec!["--deleted", "--sort=recent"],
        vec!["T1", "--sort", "recent"],
        vec!["T1", "--group=none"],
        vec!["--deleted", "--all", "--group", "project"],
        vec!["--group", "status"],
        vec!["--sort", "newest"],
        vec!["T1", "--group", "thread"],
    ] {
        let output = list(&list_args(&dir, &args));
        assert_eq!(output.code, 2, "{args:?}: {}", output.stdout);
        assert!(output.stdout.is_empty(), "{args:?}");
    }

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_all_thread_includes_desk_tasks() {
    let _env = env_lock();
    let (dir, _alpha, _beta) = seed_threads_across_scopes("all-thread-desk");

    let rows = json_rows(&list(&list_args(
        &dir,
        &["--all", "--thread", "release", "--json"],
    )));
    assert_eq!(
        titles(&rows),
        vec!["desk release", "alpha release", "beta release"]
    );
    assert!(rows[0]["project"].is_null(), "the desk task is included");

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_desk_thread_filters_desk_only() {
    let _env = env_lock();
    let (dir, _alpha, _beta) = seed_threads_across_scopes("desk-thread");

    let rows = json_rows(&list(&list_args(
        &dir,
        &["--desk", "--thread", "release", "--json"],
    )));
    assert_eq!(titles(&rows), vec!["desk release"]);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_thread_combines_with_done_and_archived() {
    let _env = env_lock();
    let (dir, _alpha, _beta) = seed_threads_across_scopes("thread-views");
    let mut state = TaskStore::new(&dir).load().expect("load");
    let ids: Vec<(String, uuid::Uuid)> = state
        .tasks()
        .iter()
        .map(|task| (task.title.clone(), task.id))
        .collect();
    let id = |title: &str| ids.iter().find(|(t, _)| t == title).expect("seeded").1;
    for title in ["alpha release", "alpha api", "desk release"] {
        state
            .set_status(id(title), HumanStatus::Done)
            .expect("done");
    }
    state.archive_task(id("desk release")).expect("archive");
    state.archive_task(id("desk loose")).expect("archive");
    TaskStore::new(&dir).save(&state).expect("save");

    let done = json_rows(&list(&list_args(
        &dir,
        &["--all", "--done", "--thread", "release", "--json"],
    )));
    assert_eq!(titles(&done), vec!["alpha release"]);
    let archived = json_rows(&list(&list_args(
        &dir,
        &["--all", "--archived", "--thread", "release", "--json"],
    )));
    assert_eq!(titles(&archived), vec!["desk release"]);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_group_and_sort_by_assignee_match_the_board() {
    let _env = env_lock();
    let (dir, _alpha, _beta) = seed_threads_across_scopes("group-assignee");
    let store = TaskStore::new(&dir);
    let mut state = store.load().expect("load seed");
    for (title, assignee) in [
        ("alpha api", "claude"),
        ("desk loose", "claude"),
        ("beta loose", "pi"),
    ] {
        let id = state
            .tasks()
            .iter()
            .find(|task| task.title == title)
            .expect("seeded task")
            .id;
        state.assign(id, Some(assignee.into())).expect("assign");
    }
    store.save(&state).expect("save assignees");

    let rows = json_rows(&list(&list_args(
        &dir,
        &["--all", "--group", "assignee", "--json"],
    )));
    let started: Vec<(String, String)> = rows
        .iter()
        .filter(|row| row["status"] == "started")
        .map(|row| {
            (
                row["group"].as_str().expect("group label").to_owned(),
                row["title"].as_str().expect("title").to_owned(),
            )
        })
        .collect();
    // One run per assignee under the status, unassigned rows grouped as `unassigned`.
    let mut seen: Vec<String> = Vec::new();
    for (group, _) in &started {
        if seen.last() != Some(group) {
            assert!(!seen.contains(group), "{group} split: {started:?}");
            seen.push(group.clone());
        }
    }
    assert_eq!(
        seen.iter().map(String::as_str).collect::<Vec<_>>(),
        vec!["@claude", "unassigned", "@pi"],
        "{started:?}"
    );

    let human = list(&list_args(&dir, &["--all", "--group=assignee"]));
    assert_eq!(human.code, 0, "{}", human.stderr);
    assert!(
        human
            .stdout
            .contains("\n  @claude\n    - 5 desk loose · desk\n    - 1 alpha api #api · "),
        "{}",
        human.stdout
    );
    assert!(
        human
            .stdout
            .lines()
            .filter(|line| line.starts_with("    - "))
            .all(|line| !line.contains('@')),
        "rows drop the grouped assignee: {}",
        human.stdout
    );
    assert!(
        human.stdout.contains(" · desk\n"),
        "scope label: {}",
        human.stdout
    );

    let sorted = json_rows(&list(&list_args(
        &dir,
        &["--all", "--sort", "assignee", "--json"],
    )));
    let started: Vec<serde_json::Value> = sorted
        .iter()
        .filter(|row| row["status"] == "started")
        .map(|row| row["assignee"].clone())
        .collect();
    assert_eq!(
        started,
        vec![
            serde_json::json!("claude"),
            serde_json::json!("claude"),
            serde_json::json!("pi"),
            serde_json::Value::Null,
            serde_json::Value::Null,
        ]
    );

    for refused in [
        vec!["--all", "--assignee", "claude", "--group", "assignee"],
        vec!["--all", "--assignee=claude", "--sort=assignee"],
        vec!["--all", "--assignee", "claude", "--assignee", "pi"],
    ] {
        let output = list(&list_args(&dir, &refused));
        assert_eq!(output.code, 2, "{refused:?}: {}", output.stdout);
        assert!(output.stdout.is_empty(), "{refused:?}");
    }

    let _ = std::fs::remove_dir_all(dir);
}

/// Two real project directories sharing the basename `wp-content`, one task in each.
fn seed_colliding_basenames(label: &str) -> (PathBuf, String, String) {
    let dir = temp_state_dir(label);
    let mut paths = Vec::new();
    for site in ["site-a", "site-b"] {
        let project = dir.join(site).join("wordpress").join("wp-content");
        std::fs::create_dir_all(&project).expect("create project directory");
        let path = project.to_string_lossy().into_owned();
        let added = list(&[
            "tsk".into(),
            "add".into(),
            "-t".into(),
            format!("{site} task"),
            "-p".into(),
            path.clone(),
            "--state-dir".into(),
            state_dir_arg(&dir),
        ]);
        assert_eq!(added.code, 0, "{}", added.stderr);
        paths.push(path);
    }
    let b = paths.pop().expect("site-b");
    let a = paths.pop().expect("site-a");
    (dir, a, b)
}

#[test]
fn list_project_refuses_a_basename_shared_by_two_projects() {
    let _env = env_lock();
    let (dir, a, b) = seed_colliding_basenames("ambiguous-p");
    for args in [vec!["-p", "wp-content"], vec!["-p", "WP-CONTENT", "--json"]] {
        let output = list_at_width(&list_args(&dir, &args), 400);
        assert_eq!(output.code, 1, "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}: {}", output.stdout);
        assert_eq!(
            output.stderr,
            format!(
                "tsk list: unknown-project: project {} is ambiguous: {a}, {b}\n",
                args[1]
            ),
            "{args:?}"
        );
    }

    // A full path still lists one project, and an unknown name still lists nothing.
    let one = json_rows(&list(&list_args(&dir, &["-p", a.as_str(), "--json"])));
    assert_eq!(titles(&one), vec!["site-a task"]);
    let none = json_rows(&list(&list_args(&dir, &["-p", "nothing-here", "--json"])));
    assert!(none.is_empty());

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn list_group_project_labels_colliding_basenames_by_their_shortest_unique_suffix() {
    let _env = env_lock();
    let (dir, _a, _b) = seed_colliding_basenames("ambiguous-group");

    let rows = json_rows(&list(&list_args(
        &dir,
        &["--all", "--group", "project", "--sort", "title", "--json"],
    )));
    let mut labelled = rows
        .iter()
        .map(|row| {
            (
                row["title"].as_str().expect("title").to_owned(),
                row["group"].as_str().expect("group").to_owned(),
            )
        })
        .collect::<Vec<_>>();
    labelled.sort();
    assert_eq!(
        labelled,
        vec![
            (
                "site-a task".to_string(),
                "site-a/wordpress/wp-content".to_string()
            ),
            (
                "site-b task".to_string(),
                "site-b/wordpress/wp-content".to_string()
            ),
        ]
    );

    let human = list_at_width(&list_args(&dir, &["--all", "--group", "project"]), 400);
    assert_eq!(human.code, 0, "{}", human.stderr);
    for site in ["site-a", "site-b"] {
        assert!(
            human
                .stdout
                .contains(&format!("  {site}/wordpress/wp-content\n    - ")),
            "{}",
            human.stdout
        );
    }
    assert!(
        !human.stdout.contains("\n  wp-content\n"),
        "{}",
        human.stdout
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn list_group_project_keeps_equivalent_spellings_in_one_labelled_group() {
    let _env = env_lock();
    let dir = temp_state_dir("equivalent-group");
    let real = dir.join("real").join("wp-content");
    let other = dir.join("other").join("wp-content");
    std::fs::create_dir_all(&real).expect("create real project");
    std::fs::create_dir_all(&other).expect("create other project");
    let alias_parent = dir.join("alias");
    std::fs::create_dir(&alias_parent).expect("create alias parent");
    let alias = alias_parent.join("wp-content");
    std::os::unix::fs::symlink(&real, &alias).expect("symlink alias");

    let mut state = DomainState::new();
    for (title, path) in [
        ("real task", &real),
        ("alias task", &alias),
        ("other task", &other),
    ] {
        create_task(
            &mut state,
            title,
            TaskScope::Project {
                path: path.to_string_lossy().into_owned(),
            },
            HumanStatus::Open,
        );
    }
    TaskStore::new(&dir).save(&state).expect("seed store");

    let rows = json_rows(&list(&list_args(
        &dir,
        &["--all", "--group", "project", "--json"],
    )));
    let group_of = |title: &str| {
        rows.iter()
            .find(|row| row["title"] == title)
            .map(|row| row["group"].as_str().expect("group").to_owned())
            .expect("row")
    };
    assert_eq!(group_of("real task"), group_of("alias task"), "{rows:?}");
    assert_ne!(group_of("real task"), group_of("other task"), "{rows:?}");
    assert_eq!(group_of("other task"), "other/wp-content");

    let human = list_at_width(&list_args(&dir, &["--all", "--group", "project"]), 400);
    assert_eq!(human.code, 0, "{}", human.stderr);
    let headings = human
        .stdout
        .lines()
        .filter(|line| line.starts_with("  ") && !line.starts_with("    "))
        .collect::<Vec<_>>();
    assert_eq!(headings.len(), 2, "{}", human.stdout);

    let _ = std::fs::remove_dir_all(dir);
}

/// A started, blocked or review task with steps says `steps done/total` in the human listing;
/// every JSON row, the task in full included, carries the two counts.
#[test]
fn list_shows_step_progress_on_live_rows_and_counts_in_every_json_row() {
    let _env = env_lock();
    let dir = temp_state_dir("step-progress");
    let mut state = DomainState::new();
    let stepped = |state: &mut DomainState, title: &str, status: HumanStatus, done: usize| {
        let id = state
            .create(
                title,
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                Some("auth".into()),
            )
            .expect("create");
        for index in 0..3 {
            let step = state.add_step(id, format!("step {index}")).expect("step");
            if index < done {
                state.toggle_step(id, step).expect("toggle");
            }
        }
        state.set_status(id, status).expect("status");
        id
    };
    stepped(&mut state, "live one", HumanStatus::Started, 2);
    stepped(&mut state, "ready one", HumanStatus::Ready, 1);
    stepped(&mut state, "blocked one", HumanStatus::Blocked, 0);
    stepped(&mut state, "review one", HumanStatus::Review, 3);
    stepped(&mut state, "done one", HumanStatus::Done, 3);
    let shelved = stepped(&mut state, "shelved one", HumanStatus::Started, 1);
    state.archive_task(shelved).expect("archive");
    create_task(
        &mut state,
        "bare one",
        TaskScope::Global,
        HumanStatus::Started,
    );
    TaskStore::new(&dir).save(&state).expect("save");
    let args = |extra: &[&str]| {
        let mut args: Vec<String> = vec![
            "tsk".into(),
            "list".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
        ];
        args.extend(extra.iter().map(|arg| arg.to_string()));
        args
    };

    let human = list(&args(&["--all"]));
    assert_eq!(human.code, 0, "{human:?}");
    let line = |title: &str| {
        human
            .stdout
            .lines()
            .find(|line| line.contains(title))
            .unwrap_or_else(|| panic!("{title}: {}", human.stdout))
            .trim_end()
            .to_string()
    };
    // The count follows the thread; every live status carries it, ready does not.
    for (title, count) in [
        ("live one", "2/3"),
        ("blocked one", "0/3"),
        ("review one", "3/3"),
    ] {
        assert!(
            line(title).ends_with(&format!("{title} #auth · steps {count}")),
            "{human:?}"
        );
    }
    assert!(line("ready one").ends_with("ready one #auth"), "{human:?}");
    assert!(line("bare one").ends_with("bare one"), "{human:?}");

    // A flat listing puts the scope after the count.
    let flat = list(&args(&["--all", "--sort", "title"]));
    assert!(
        flat.stdout.lines().any(|line| line
            .trim_end()
            .ends_with("live one #auth · steps 2/3 · desk")),
        "{flat:?}"
    );
    let done = list(&args(&["--all", "--done"]));
    assert!(
        done.stdout
            .lines()
            .any(|line| line.trim_end().ends_with("done one #auth")),
        "{done:?}"
    );
    // The archived view marks the row and says no count, even for a started task.
    let archived = list(&args(&["--all", "--archived"]));
    assert!(
        archived
            .stdout
            .lines()
            .any(|line| line.trim_end().ends_with("shelved one #auth · archived")),
        "{archived:?}"
    );

    let json = list(&args(&["--all", "--json"]));
    let rows: Vec<serde_json::Value> = serde_json::from_str(&json.stdout).expect("json rows");
    let counts = |title: &str| {
        let row = rows
            .iter()
            .find(|row| row["title"] == title)
            .unwrap_or_else(|| panic!("{title}: {}", json.stdout));
        (row["steps_done"].clone(), row["steps_total"].clone())
    };
    assert_eq!(counts("live one"), (2.into(), 3.into()));
    assert_eq!(counts("ready one"), (1.into(), 3.into()));
    assert_eq!(counts("bare one"), (0.into(), 0.into()));

    let direct = list(&args(&["1", "--json"]));
    let rows: Vec<serde_json::Value> = serde_json::from_str(&direct.stdout).expect("json row");
    assert_eq!(rows[0]["steps_done"], 2, "{direct:?}");
    assert_eq!(rows[0]["steps_total"], 3, "{direct:?}");

    let _ = std::fs::remove_dir_all(dir);
}
