use std::io::{Cursor, Read};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
#[path = "support/lock_probe.rs"]
mod lock_probe;

use tsk_tui::cli::{parser, run_with};
use tsk_tui::domain::{DomainState, HumanStatus, ProvenanceOrigin, TaskScope};
use tsk_tui::store::TaskStore;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn env_lock() -> MutexGuard<'static, ()> {
    ENV_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .expect("lock environment")
}

fn temp_state_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("tsk-cli-add-{label}-{nanos}-{seq}"));
    std::fs::create_dir_all(&dir).expect("create state directory");
    dir
}

fn add(args: &[String], stdin_is_tty: bool) -> tsk_tui::cli::CliOutput {
    run_with(args, Cursor::new(Vec::<u8>::new()), stdin_is_tty)
}

fn state_dir_arg(dir: &std::path::Path) -> String {
    dir.to_string_lossy().into_owned()
}

struct PanicOnRead;

impl Read for PanicOnRead {
    fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
        panic!("stdin must not be read")
    }
}

fn task_store(dir: &std::path::Path) -> TaskStore {
    TaskStore::new(dir)
}

fn write_agents(dir: &std::path::Path) {
    std::fs::write(
        dir.join("config.toml"),
        "[agent.reviewer]\ncommand = [\"true\"]\n",
    )
    .expect("write agents");
}

fn init_git_project(path: &std::path::Path) {
    tsk_tui::git_base::stretch_default_deadlines_for_tests();
    std::fs::create_dir_all(path).expect("create project");
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test"][..],
    ] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(path)
            .status()
            .expect("run git")
            .success());
    }
    std::fs::write(path.join("README"), "seed\n").expect("seed file");
    assert!(Command::new("git")
        .args(["add", "."])
        .current_dir(path)
        .status()
        .expect("git add")
        .success());
    assert!(Command::new("git")
        .args(["commit", "-qm", "seed"])
        .current_dir(path)
        .status()
        .expect("git commit")
        .success());
    assert!(Command::new("git")
        .args(["branch", "release"])
        .current_dir(path)
        .status()
        .expect("git branch")
        .success());
}

#[test]
fn add_base_validates_against_the_resolved_task_project_and_persists() {
    let _env = env_lock();
    let dir = temp_state_dir("base");
    let project = dir.join("project");
    init_git_project(&project);

    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--title".into(),
            "based task".into(),
            "--project".into(),
            state_dir_arg(&project),
            "--base".into(),
            "release".into(),
        ],
        true,
    );
    assert_eq!(output.code, 0, "{output:?}");
    assert_eq!(
        task_store(&dir).load().expect("load").tasks()[0]
            .base
            .as_deref(),
        Some("release")
    );

    let unknown = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--title".into(),
            "unknown base".into(),
            "--project".into(),
            state_dir_arg(&project),
            "--base".into(),
            "missing".into(),
        ],
        true,
    );
    assert_eq!(unknown.code, 1, "{unknown:?}");
    assert!(unknown.stderr.contains("unknown-base"), "{unknown:?}");
    assert_eq!(task_store(&dir).load().expect("reload").tasks().len(), 1);

    let desk = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--title".into(),
            "desk base".into(),
            "--desk".into(),
            "--base".into(),
            "release".into(),
        ],
        true,
    );
    assert_eq!(desk.code, 1, "{desk:?}");
    assert!(desk.stderr.contains("unknown-base"), "{desk:?}");

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn add_assignee_flag_and_json_plan_follow_the_name_rule_and_round_trip() {
    let _env = env_lock();
    let dir = temp_state_dir("assignee");
    write_agents(&dir);
    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--title".into(),
            "assigned task".into(),
            "--assignee".into(),
            "Reviewer".into(),
            "--json".into(),
        ],
        true,
    );
    assert_eq!(output.code, 0, "{}", output.stderr);
    let added_json: serde_json::Value =
        serde_json::from_str(&output.stdout).expect("add JSON result");
    assert_eq!(added_json["assignee"], "reviewer");
    assert_eq!(added_json["assignee_kind"], "agent");
    assert_eq!(
        task_store(&dir).load().expect("load").tasks()[0]
            .assignee
            .as_deref(),
        Some("reviewer")
    );

    let plan = dir.join("plan.json");
    std::fs::write(&plan, r#"[{"title":"planned","assignee":"reviewer"}]"#).expect("write plan");
    let planned = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--file".into(),
            state_dir_arg(&plan),
        ],
        true,
    );
    assert_eq!(planned.code, 0, "{}", planned.stderr);
    assert_eq!(
        task_store(&dir).load().expect("reload").tasks()[1]
            .assignee
            .as_deref(),
        Some("reviewer")
    );

    // Any other name is a person, said out loud so a mistyped profile is caught.
    let person = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--title".into(),
            "for dana".into(),
            "--assignee".into(),
            "@Dana".into(),
        ],
        true,
    );
    assert_eq!(person.code, 0, "{}", person.stderr);
    assert_eq!(
        person.stdout,
        "added for dana\nassigned T3 to @dana (not an agent profile)\n"
    );
    let state = task_store(&dir).load().expect("reload person");
    let dana = state
        .tasks()
        .iter()
        .find(|task| task.title == "for dana")
        .expect("dana");
    assert_eq!(dana.assignee.as_deref(), Some("dana"));
    assert_eq!(dana.assignee_kind, tsk_tui::domain::AssigneeKind::Person);

    // `me` is you: no person line, stored as `you`.
    let mine = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--title".into(),
            "mine".into(),
            "--assignee".into(),
            "me".into(),
            "--json".into(),
        ],
        true,
    );
    assert_eq!(mine.code, 0, "{}", mine.stderr);
    let mine_json: serde_json::Value = serde_json::from_str(&mine.stdout).expect("mine JSON");
    assert_eq!(mine_json["assignee"], "you");
    assert_eq!(mine_json["assignee_kind"], "person");

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn add_does_not_seed_agent_profiles() {
    let _env = env_lock();
    let dir = temp_state_dir("no-agent-seed");
    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--title".into(),
            "headless task".into(),
        ],
        true,
    );

    assert_eq!(output.code, 0);
    assert!(!dir.join("config.toml").exists());

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn malformed_agent_profiles_are_lazy_and_assignment_is_a_usage_error() {
    let _env = env_lock();
    let dir = temp_state_dir("malformed-agents");
    std::fs::write(
        dir.join("config.toml"),
        "[agent.Reviewer]\ncommand = [\"true\"]\n",
    )
    .expect("write malformed agents");

    let ordinary = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--title".into(),
            "ordinary".into(),
        ],
        true,
    );
    assert_eq!(ordinary.code, 0, "{}", ordinary.stderr);

    let assigned = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--title".into(),
            "must refuse".into(),
            "--assignee".into(),
            "reviewer".into(),
        ],
        true,
    );
    assert_eq!(assigned.code, 2, "{assigned:?}");
    assert!(assigned.stderr.contains("config.toml"), "{assigned:?}");
    let state = task_store(&dir).load().expect("load state");
    assert_eq!(state.tasks().len(), 1);
    assert_eq!(state.tasks()[0].title, "ordinary");

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn json_plan_unknown_assignee_is_a_person() {
    let _env = env_lock();
    let dir = temp_state_dir("plan-unknown-agent");
    write_agents(&dir);
    let plan = dir.join("plan.json");
    std::fs::write(
        &plan,
        r#"[{"title":"valid sibling","assignee":"reviewer"},{"title":"unknown sibling","assignee":"missing"}]"#,
    )
    .expect("write plan");

    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--file".into(),
            state_dir_arg(&plan),
        ],
        true,
    );
    assert_eq!(output.code, 0, "{output:?}");
    let report: serde_json::Value = serde_json::from_str(&output.stdout).expect("plan report");
    assert_eq!(report["created"][0]["i"], 0);
    assert_eq!(report["created"][1]["i"], 1);
    let state = task_store(&dir).load().expect("load state");
    assert_eq!(state.tasks().len(), 2);
    assert_eq!(state.tasks()[0].assignee.as_deref(), Some("reviewer"));
    assert_eq!(
        state.tasks()[0].assignee_kind,
        tsk_tui::domain::AssigneeKind::Agent
    );
    assert_eq!(state.tasks()[1].assignee.as_deref(), Some("missing"));
    assert_eq!(
        state.tasks()[1].assignee_kind,
        tsk_tui::domain::AssigneeKind::Person
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn json_plan_malformed_assignee_values_refuse_per_item() {
    let _env = env_lock();
    let dir = temp_state_dir("plan-malformed-agent");
    write_agents(&dir);
    let plan = dir.join("plan.json");
    std::fs::write(
        &plan,
        r#"[{"title":"bad name","assignee":"-nope"},{"title":"bad type","assignee":7},{"title":"fine","assignee":"reviewer"}]"#,
    )
    .expect("write plan");

    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--file".into(),
            state_dir_arg(&plan),
        ],
        true,
    );
    assert_eq!(output.code, 1, "{output:?}");
    let report: serde_json::Value = serde_json::from_str(&output.stdout).expect("plan report");
    assert_eq!(report["failed"][0]["i"], 0);
    assert_eq!(report["failed"][0]["code"], "invalid-assignee");
    assert_eq!(report["failed"][1]["i"], 1);
    assert_eq!(report["failed"][1]["code"], "invalid-item");
    assert_eq!(report["created"][0]["i"], 2);
    let state = task_store(&dir).load().expect("load state");
    assert_eq!(state.tasks().len(), 1);
    assert_eq!(state.tasks()[0].title, "fine");

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn add_dedupe_distinguishes_assignees_and_matches_equal_assignees() {
    let _env = env_lock();
    let dir = temp_state_dir("assignee-dedupe");
    write_agents(&dir);
    let run = |assignee: Option<&str>| {
        let mut args = vec![
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--title".into(),
            "same title".into(),
            "--json".into(),
        ];
        if let Some(assignee) = assignee {
            args.push("--assignee".into());
            args.push(assignee.into());
        }
        add(&args, true)
    };

    let first = run(Some("reviewer"));
    assert_eq!(first.code, 0, "{first:?}");
    let different = run(None);
    assert_eq!(different.code, 0, "{different:?}");
    let repeat = run(Some("reviewer"));
    assert_eq!(repeat.code, 0, "{repeat:?}");
    let first_json: serde_json::Value = serde_json::from_str(&first.stdout).expect("first JSON");
    let different_json: serde_json::Value =
        serde_json::from_str(&different.stdout).expect("different JSON");
    let repeat_json: serde_json::Value = serde_json::from_str(&repeat.stdout).expect("repeat JSON");
    assert_eq!(first_json["outcome"], "created");
    assert_eq!(different_json["outcome"], "created");
    assert_eq!(repeat_json["outcome"], "existing");
    assert_eq!(repeat_json["id"], first_json["id"]);
    assert_ne!(different_json["id"], first_json["id"]);
    assert_eq!(
        task_store(&dir).load().expect("load state").tasks().len(),
        2
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn add_thread_flag_applies_to_every_item_and_round_trips() {
    let _env = env_lock();
    let dir = temp_state_dir("thread-flag");
    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--title".into(),
            "threaded task".into(),
            "--thread".into(),
            "Release-2026".into(),
        ],
        true,
    );

    assert_eq!(output.code, 0);
    assert_eq!(output.stdout, "added threaded task\n");
    let state = task_store(&dir).load().expect("reload threaded task");
    assert_eq!(state.tasks().len(), 1);
    assert_eq!(state.tasks()[0].thread.as_deref(), Some("release-2026"));

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn thread_flag_with_file_is_usage_error_exit_2() {
    let _env = env_lock();
    let dir = temp_state_dir("thread-file-plan");
    let plan = dir.join("plan.json");
    std::fs::write(&plan, r#"[{"title":"from file"}]"#).expect("write plan");
    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--thread".into(),
            "release".into(),
            "--file".into(),
            state_dir_arg(&plan),
        ],
        true,
    );
    assert_eq!(output.code, 2);
    assert!(output.stdout.is_empty());
    assert!(output
        .stderr
        .contains("item flags cannot be used with --file"));
    assert!(task_store(&dir)
        .load()
        .expect("load file state")
        .tasks()
        .is_empty());

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn thread_flag_ignores_piped_plan_and_creates_only_flag_task() {
    let _env = env_lock();
    let dir = temp_state_dir("thread-stdin-plan");
    let output = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&dir),
            "--thread",
            "release",
            "-t",
            "flag title",
        ],
        Cursor::new(r#"[{"title":"from stdin"}]"#),
        false,
    );

    assert_eq!(output.code, 0);
    assert_eq!(output.stdout, "added flag title\n");
    let state = task_store(&dir).load().expect("load stdin state");
    assert_eq!(state.tasks().len(), 1);
    assert_eq!(state.tasks()[0].title, "flag title");
    assert_eq!(state.tasks()[0].thread.as_deref(), Some("release"));
    assert!(state.tasks().iter().all(|task| task.title != "from stdin"));

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn plan_item_thread_applies_per_item() {
    let _env = env_lock();
    let dir = temp_state_dir("plan-item-thread");
    let plan = dir.join("plan.json");
    std::fs::write(
        &plan,
        r#"[{"title":"threaded from file","thread":"Release-2026"},{"title":"unthreaded from file","thread":null}]"#,
    )
    .expect("write plan");
    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--file".into(),
            state_dir_arg(&plan),
        ],
        true,
    );

    assert_eq!(output.code, 0);
    let state = task_store(&dir).load().expect("load file plan state");
    assert_eq!(state.tasks().len(), 2);
    assert_eq!(state.tasks()[0].thread.as_deref(), Some("release-2026"));
    assert_eq!(state.tasks()[1].thread, None);

    let stdin_dir = temp_state_dir("plan-item-thread-stdin");
    let stdin = run_with(
        ["tsk", "add", "--state-dir", &state_dir_arg(&stdin_dir)],
        Cursor::new(r#"[{"title":"threaded from stdin","thread":"ops"}]"#),
        false,
    );
    assert_eq!(stdin.code, 0);
    assert_eq!(
        task_store(&stdin_dir)
            .load()
            .expect("load stdin plan state")
            .tasks()[0]
            .thread
            .as_deref(),
        Some("ops")
    );

    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(stdin_dir);
}

#[test]
fn plan_with_utf8_byte_order_mark_parses_from_file_and_stdin() {
    let _env = env_lock();
    let dir = temp_state_dir("plan-bom");
    let plan = dir.join("plan.json");
    std::fs::write(&plan, "\u{feff}[{\"title\":\"bom from file\"}]").expect("write plan");
    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--file".into(),
            state_dir_arg(&plan),
        ],
        true,
    );
    assert_eq!(output.code, 0, "{}", output.stderr);

    let stdin = run_with(
        ["tsk", "add", "--state-dir", &state_dir_arg(&dir)],
        Cursor::new("\u{feff}[{\"title\":\"bom from stdin\"}]"),
        false,
    );
    assert_eq!(stdin.code, 0, "{}", stdin.stderr);

    let state = task_store(&dir).load().expect("load bom plan state");
    let titles: Vec<&str> = state
        .tasks()
        .iter()
        .map(|task| task.title.as_str())
        .collect();
    assert_eq!(titles, ["bom from file", "bom from stdin"]);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn invalid_thread_flag_is_usage_error_exit_2_nothing_persisted() {
    let _env = env_lock();
    let dir = temp_state_dir("invalid-thread-flag");
    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--title".into(),
            "valid title".into(),
            "--thread".into(),
            "not_valid".into(),
        ],
        true,
    );

    assert_eq!(output.code, 2);
    assert!(output.stdout.is_empty());
    assert!(output.stderr.contains("invalid thread"));
    assert!(task_store(&dir)
        .load()
        .expect("load state")
        .tasks()
        .is_empty());

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn invalid_plan_item_thread_fails_item_exit_1_others_persist() {
    let _env = env_lock();
    let dir = temp_state_dir("invalid-plan-thread");
    let output = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&dir),
            "--file",
            "-",
        ],
        Cursor::new(
            r#"[{"title":"valid thread","thread":"release"},{"title":"invalid thread","thread":"bad_name"},{"title":"valid unthreaded","thread":null}]"#,
        ),
        true,
    );

    assert_eq!(output.code, 1);
    let result: serde_json::Value = serde_json::from_str(&output.stdout).expect("plan result");
    assert_eq!(result["created"].as_array().expect("created").len(), 2);
    assert_eq!(result["failed"][0]["i"], 1);
    assert_eq!(result["failed"][0]["title"], "invalid thread");
    assert_eq!(result["failed"][0]["code"], "invalid-thread");
    let state = task_store(&dir).load().expect("load state");
    assert_eq!(state.tasks().len(), 2);
    assert_eq!(state.tasks()[0].thread.as_deref(), Some("release"));
    assert_eq!(state.tasks()[1].thread, None);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn idempotency_key_includes_thread_both_directions() {
    let _env = env_lock();
    let threaded_first_dir = temp_state_dir("thread-idempotency-threaded-first");
    let threaded_first = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&threaded_first_dir),
            "--title".into(),
            "same title".into(),
            "--desk".into(),
            "--thread".into(),
            "Release".into(),
        ],
        true,
    );
    assert_eq!(threaded_first.code, 0);
    let unthreaded_second = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&threaded_first_dir),
            "--title".into(),
            "same title".into(),
            "--desk".into(),
        ],
        true,
    );
    assert_eq!(unthreaded_second.code, 0);
    assert_eq!(
        task_store(&threaded_first_dir)
            .load()
            .expect("load threaded-first state")
            .tasks()
            .len(),
        2
    );

    let unthreaded_first_dir = temp_state_dir("thread-idempotency-unthreaded-first");
    let unthreaded_first = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&unthreaded_first_dir),
            "--title".into(),
            "same title".into(),
            "--desk".into(),
        ],
        true,
    );
    assert_eq!(unthreaded_first.code, 0);
    let threaded_second = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&unthreaded_first_dir),
            "--title".into(),
            "same title".into(),
            "--desk".into(),
            "--thread".into(),
            "release".into(),
        ],
        true,
    );
    assert_eq!(threaded_second.code, 0);
    let normalized_duplicate = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&unthreaded_first_dir),
            "--title".into(),
            "same title".into(),
            "--desk".into(),
            "--thread".into(),
            "RELEASE".into(),
        ],
        true,
    );
    assert_eq!(normalized_duplicate.code, 0);
    assert_eq!(normalized_duplicate.stdout, "task already exists\n");
    assert_eq!(
        task_store(&unthreaded_first_dir)
            .load()
            .expect("load unthreaded-first state")
            .tasks()
            .len(),
        2
    );

    let plan_dir = temp_state_dir("thread-plan-idempotency");
    let plan = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&plan_dir),
            "--file",
            "-",
        ],
        Cursor::new(
            r#"[{"title":"plan title","project":null,"thread":null},{"title":"plan title","project":null,"thread":"Release"},{"title":"plan title","project":null,"thread":"release"}]"#,
        ),
        true,
    );
    assert_eq!(plan.code, 0);
    let result: serde_json::Value = serde_json::from_str(&plan.stdout).expect("plan result");
    assert_eq!(result["created"].as_array().expect("created").len(), 2);
    assert_eq!(result["existing"][0]["i"], 2);
    assert_eq!(
        task_store(&plan_dir)
            .load()
            .expect("load plan state")
            .tasks()
            .len(),
        2
    );

    let _ = std::fs::remove_dir_all(threaded_first_dir);
    let _ = std::fs::remove_dir_all(unthreaded_first_dir);
    let _ = std::fs::remove_dir_all(plan_dir);
}

#[cfg(unix)]
struct ReadOnlyDir {
    path: PathBuf,
    permissions: std::fs::Permissions,
}

#[cfg(unix)]
impl ReadOnlyDir {
    fn new(path: &std::path::Path) -> Self {
        let permissions = std::fs::metadata(path)
            .expect("stat state directory")
            .permissions();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o555))
            .expect("make state directory read-only");
        Self {
            path: path.to_owned(),
            permissions,
        }
    }
}

#[cfg(unix)]
impl Drop for ReadOnlyDir {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.path, self.permissions.clone());
    }
}

#[test]
fn flag_add_creates_ready_task_and_prints_added_title() {
    let _env = env_lock();
    let dir = temp_state_dir("flag");
    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--title".into(),
            "  hello  world  ".into(),
        ],
        true,
    );

    assert_eq!(output.code, 0);
    assert_eq!(output.stdout, "added hello  world\n");
    assert!(output.stderr.is_empty());
    let state = task_store(&dir).load().expect("load state");
    assert_eq!(state.tasks().len(), 1);
    let task = &state.tasks()[0];
    assert_eq!(task.title, "hello  world");
    assert_eq!(task.status, HumanStatus::Open);
    assert!(task.notes.is_none());
    assert_eq!(task.provenance, ProvenanceOrigin::Capture);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn flag_add_existing_trimmed_title_and_scope_is_a_successful_noop() {
    let _env = env_lock();
    let dir = temp_state_dir("flag-existing");
    let first = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--title".into(),
            "same task".into(),
            "--notes".into(),
            "original notes".into(),
            "--desk".into(),
        ],
        true,
    );
    assert_eq!(first.code, 0);
    let id = task_store(&dir).load().expect("load task").tasks()[0].id;
    let mut state = task_store(&dir).load().expect("load task for status");
    state
        .set_status(id, HumanStatus::Done)
        .expect("set existing task status");
    task_store(&dir).save(&state).expect("save status");
    let state_file = dir.join("tsk.json");
    let before = std::fs::read(&state_file).expect("read seeded state");
    let before_mtime = std::fs::metadata(&state_file)
        .expect("stat seeded state")
        .modified()
        .expect("state mtime");
    #[cfg(unix)]
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555))
        .expect("make state dir unwritable");

    let duplicate = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--title".into(),
            "  same task  ".into(),
            "--notes".into(),
            "different notes".into(),
            "--desk".into(),
        ],
        true,
    );

    #[cfg(unix)]
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))
        .expect("restore state dir permissions");

    assert_eq!(duplicate.code, 0);
    assert_eq!(duplicate.stdout, "task already exists\n");
    assert!(duplicate.stderr.is_empty());
    assert_eq!(
        std::fs::read(&state_file).expect("read unchanged state"),
        before
    );
    assert_eq!(
        std::fs::metadata(&state_file)
            .expect("stat unchanged state")
            .modified()
            .expect("state mtime"),
        before_mtime
    );
    let state = task_store(&dir).load().expect("reload state");
    assert_eq!(state.tasks().len(), 1);
    assert_eq!(state.tasks()[0].status, HumanStatus::Done);
    assert_eq!(state.tasks()[0].notes.as_deref(), Some("original notes"));

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn flag_add_ignores_soft_deleted_title_and_scope_matches() {
    let _env = env_lock();
    let dir = temp_state_dir("flag-soft-deleted");
    let store = task_store(&dir);
    let mut seeded = DomainState::new();
    let id = seeded
        .create(
            "same task",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("seed task");
    seeded.soft_delete(id).expect("soft delete seed");
    store.save(&seeded).expect("save seed");

    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--title".into(),
            "same task".into(),
            "--desk".into(),
        ],
        true,
    );

    assert_eq!(output.code, 0);
    assert_eq!(output.stdout, "added same task\n");
    assert_eq!(store.load().expect("reload").tasks().len(), 2);

    let _ = std::fs::remove_dir_all(dir);
}

/// Seeded notice rows live at the desk with no `T` number, so a title collision must
/// create an ordinary task instead of resolving the notice as `existing` (which would
/// unwrap-panic on its missing number).
#[test]
fn flag_add_with_a_seeded_notice_title_creates_an_ordinary_task() {
    let _env = env_lock();
    let dir = temp_state_dir("flag-notice-title");
    let store = task_store(&dir);
    assert_eq!(
        tsk_tui::guides::seed_on_open(&store),
        Ok(tsk_tui::guides::CATALOG.len())
    );
    let notice_title = tsk_tui::guides::CATALOG[0].title;

    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--title".into(),
            notice_title.into(),
            "--desk".into(),
        ],
        true,
    );

    assert_eq!(output.code, 0, "a notice title must not panic the CLI");
    assert_eq!(output.stdout, format!("added {notice_title}\n"));
    let state = store.load().expect("reload state");
    assert_eq!(
        state.tasks().iter().filter(|task| task.is_notice()).count(),
        tsk_tui::guides::CATALOG.len()
    );
    let ordinary: Vec<_> = state
        .tasks()
        .iter()
        .filter(|task| !task.is_notice())
        .collect();
    assert_eq!(ordinary.len(), 1);
    assert_eq!(ordinary[0].title, notice_title);
    assert_eq!(ordinary[0].scope, TaskScope::Global);
    assert_eq!(ordinary[0].board_identifier().as_deref(), Some("T1"));

    let _ = std::fs::remove_dir_all(dir);
}

/// The JSON plan shares `existing_task` with flag add: a notice-titled item must land in
/// `created` with a `T` number, never panic mid-batch.
#[test]
fn plan_add_with_a_seeded_notice_title_creates_an_ordinary_task() {
    let _env = env_lock();
    let dir = temp_state_dir("plan-notice-title");
    let store = task_store(&dir);
    assert_eq!(
        tsk_tui::guides::seed_on_open(&store),
        Ok(tsk_tui::guides::CATALOG.len())
    );
    let notice_title = tsk_tui::guides::CATALOG[0].title;

    let plan = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&dir),
            "--file",
            "-",
        ],
        Cursor::new(
            serde_json::to_string(&serde_json::json!([
                {"title": notice_title, "project": null},
                {"title": "ordinary plan item", "project": null}
            ]))
            .expect("plan payload"),
        ),
        true,
    );

    assert_eq!(plan.code, 0, "a notice title must not panic the plan batch");
    let result: serde_json::Value = serde_json::from_str(&plan.stdout).expect("plan result");
    assert_eq!(result["failed"].as_array().expect("failed").len(), 0);
    let created = result["created"].as_array().expect("created");
    assert_eq!(created.len(), 2);
    assert_eq!(created[0]["i"], 0);
    assert_eq!(created[0]["number"], 1);
    let state = store.load().expect("reload state");
    let ordinary: Vec<_> = state
        .tasks()
        .iter()
        .filter(|task| !task.is_notice())
        .collect();
    assert_eq!(
        ordinary
            .iter()
            .map(|task| task.title.as_str())
            .collect::<Vec<_>>(),
        vec![notice_title, "ordinary plan item"]
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn flag_add_does_not_read_piped_stdin() {
    let _env = env_lock();
    let dir = temp_state_dir("piped-stdin");
    let output = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&dir),
            "-t",
            "pipe safe",
        ],
        PanicOnRead,
        false,
    );

    assert_eq!(output.code, 0);
    assert_eq!(output.stdout, "added pipe safe\n");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn flag_add_keeps_non_whitespace_notes_and_drops_whitespace_notes() {
    let _env = env_lock();
    let notes_dir = temp_state_dir("notes");
    let notes_output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&notes_dir),
            "-t".into(),
            "notes".into(),
            "--notes".into(),
            "line one\nline two".into(),
        ],
        true,
    );
    assert_eq!(notes_output.code, 0);
    assert_eq!(
        task_store(&notes_dir).load().expect("load notes").tasks()[0]
            .notes
            .as_deref(),
        Some("line one\nline two")
    );

    let blank_dir = temp_state_dir("blank-notes");
    let blank_output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&blank_dir),
            "-t".into(),
            "blank notes".into(),
            "-n".into(),
            " \t\n ".into(),
        ],
        true,
    );
    assert_eq!(blank_output.code, 0);
    assert!(task_store(&blank_dir)
        .load()
        .expect("load blank notes")
        .tasks()[0]
        .notes
        .is_none());

    let _ = std::fs::remove_dir_all(notes_dir);
    let _ = std::fs::remove_dir_all(blank_dir);
}

#[test]
fn flag_add_refuses_an_unknown_project_without_persisting() {
    let _env = env_lock();
    let dir = temp_state_dir("unknown-project");
    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "-t".into(),
            "misfiled task".into(),
            "-p".into(),
            "atlss".into(),
        ],
        true,
    );

    assert_eq!(output.code, 1, "{output:?}");
    assert!(output.stdout.is_empty());
    assert_eq!(
        output.stderr,
        "tsk add: unknown-project: project atlss is not on the board\n"
    );
    assert!(task_store(&dir)
        .load()
        .expect("load state")
        .tasks()
        .is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn flag_add_resolves_global_and_project_basename_scopes() {
    let _env = env_lock();
    let global_dir = temp_state_dir("global");
    let global_output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&global_dir),
            "-t".into(),
            "global task".into(),
            "--desk".into(),
        ],
        true,
    );
    assert_eq!(global_output.code, 0);
    assert_eq!(
        task_store(&global_dir).load().expect("load global").tasks()[0].scope,
        TaskScope::Global
    );

    let project_dir = temp_state_dir("project");
    let store = task_store(&project_dir);
    let mut seeded = DomainState::new();
    seeded
        .create(
            "existing project",
            None,
            TaskScope::Project {
                path: "/projects/Widget".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("seed project");
    store.save(&seeded).expect("save seed");
    let project_output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&project_dir),
            "-t".into(),
            "project task".into(),
            "--project".into(),
            "widget".into(),
        ],
        true,
    );
    assert_eq!(project_output.code, 0);
    assert_eq!(
        task_store(&project_dir)
            .load()
            .expect("load project")
            .tasks()[1]
            .scope,
        TaskScope::Project {
            path: "/projects/Widget".into()
        }
    );

    let _ = std::fs::remove_dir_all(global_dir);
    let _ = std::fs::remove_dir_all(project_dir);
}

#[test]
fn flag_add_uses_the_invocation_default_scope() {
    let _env = env_lock();
    let repo = temp_state_dir("invocation-repo");
    std::fs::create_dir(repo.join(".git")).expect("create git marker");
    let dir = temp_state_dir("invocation-state");
    let prior = std::env::var_os("HERDR_PLUGIN_CONTEXT_JSON");
    let context = format!(
        r#"{{"focused_pane_cwd":{}}}"#,
        serde_json::to_string(&repo).unwrap()
    );
    // SAFETY: ENV_LOCK serializes this test's process-wide environment mutation.
    unsafe { std::env::set_var("HERDR_PLUGIN_CONTEXT_JSON", context) };

    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "-t".into(),
            "invocation scope".into(),
        ],
        true,
    );

    match prior {
        Some(value) => {
            // SAFETY: ENV_LOCK serializes this test's process-wide environment mutation.
            unsafe { std::env::set_var("HERDR_PLUGIN_CONTEXT_JSON", value) };
        }
        None => {
            // SAFETY: ENV_LOCK serializes this test's process-wide environment mutation.
            unsafe { std::env::remove_var("HERDR_PLUGIN_CONTEXT_JSON") };
        }
    }

    assert_eq!(output.code, 0);
    assert_eq!(
        task_store(&dir)
            .load()
            .expect("load invocation state")
            .tasks()[0]
            .scope,
        TaskScope::Project {
            path: repo.to_string_lossy().into_owned()
        }
    );

    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn flag_add_outside_git_defaults_to_desk() {
    let _env = env_lock();
    let outside = temp_state_dir("invocation-outside");
    let dir = temp_state_dir("outside-state");
    let prior = std::env::var_os("HERDR_PLUGIN_CONTEXT_JSON");
    let context = format!(
        r#"{{"focused_pane_cwd":{}}}"#,
        serde_json::to_string(&outside).unwrap()
    );
    // SAFETY: ENV_LOCK serializes this test's process-wide environment mutation.
    unsafe { std::env::set_var("HERDR_PLUGIN_CONTEXT_JSON", context) };

    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "-t".into(),
            "outside scope".into(),
        ],
        true,
    );

    match prior {
        Some(value) => {
            // SAFETY: ENV_LOCK serializes this test's process-wide environment mutation.
            unsafe { std::env::set_var("HERDR_PLUGIN_CONTEXT_JSON", value) };
        }
        None => {
            // SAFETY: ENV_LOCK serializes this test's process-wide environment mutation.
            unsafe { std::env::remove_var("HERDR_PLUGIN_CONTEXT_JSON") };
        }
    }

    assert_eq!(output.code, 0);
    assert_eq!(
        task_store(&dir).load().expect("load outside state").tasks()[0].scope,
        TaskScope::Global
    );

    let _ = std::fs::remove_dir_all(outside);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn flag_add_requires_a_title() {
    let _env = env_lock();
    let dir = temp_state_dir("missing-title");
    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
        ],
        true,
    );

    assert_eq!(output.code, 2);
    assert!(output.stdout.is_empty());
    assert!(task_store(&dir)
        .load()
        .expect("load state")
        .tasks()
        .is_empty());

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn flag_add_refuses_empty_and_control_character_titles() {
    let _env = env_lock();
    let empty_dir = temp_state_dir("empty-title");
    let empty = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&empty_dir),
            "-t".into(),
            "".into(),
        ],
        true,
    );
    assert_eq!(empty.code, 1);
    assert!(empty.stdout.is_empty());
    assert!(task_store(&empty_dir)
        .load()
        .expect("load empty state")
        .tasks()
        .is_empty());

    let invalid_dir = temp_state_dir("invalid-title");
    let invalid = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&invalid_dir),
            "-t".into(),
            "hello\nworld".into(),
        ],
        true,
    );
    assert_eq!(invalid.code, 1);
    assert!(invalid.stdout.is_empty());
    assert!(invalid.stderr.contains("invalid-title"));
    assert!(task_store(&invalid_dir)
        .load()
        .expect("load invalid state")
        .tasks()
        .is_empty());

    let end_control_dir = temp_state_dir("end-control-title");
    let end_control = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&end_control_dir),
            "-t".into(),
            "hello\n".into(),
        ],
        true,
    );
    assert_eq!(end_control.code, 1);
    assert!(end_control.stdout.is_empty());
    assert!(end_control.stderr.contains("invalid-title"));
    assert!(task_store(&end_control_dir)
        .load()
        .expect("load end-control state")
        .tasks()
        .is_empty());

    let whitespace_dir = temp_state_dir("whitespace-title");
    let whitespace = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&whitespace_dir),
            "-t".into(),
            "   ".into(),
        ],
        true,
    );
    assert_eq!(whitespace.code, 1);
    assert!(whitespace.stdout.is_empty());
    assert!(task_store(&whitespace_dir)
        .load()
        .expect("load whitespace state")
        .tasks()
        .is_empty());

    let _ = std::fs::remove_dir_all(empty_dir);
    let _ = std::fs::remove_dir_all(invalid_dir);
    let _ = std::fs::remove_dir_all(end_control_dir);
    let _ = std::fs::remove_dir_all(whitespace_dir);
}

#[test]
fn flag_add_rejects_global_with_project() {
    let _env = env_lock();
    let dir = temp_state_dir("global-project");
    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "-t".into(),
            "conflict".into(),
            "--desk".into(),
            "-p".into(),
            "/projects/a".into(),
        ],
        true,
    );

    assert_eq!(output.code, 2);
    assert!(output.stdout.is_empty());
    assert!(task_store(&dir)
        .load()
        .expect("load state")
        .tasks()
        .is_empty());

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn add_without_item_flags_on_a_tty_is_usage() {
    let _env = env_lock();
    let dir = temp_state_dir("tty");
    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
        ],
        true,
    );

    assert_eq!(output.code, 2);
    assert!(output.stdout.is_empty());
    assert!(task_store(&dir)
        .load()
        .expect("load state")
        .tasks()
        .is_empty());

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn mixed_plan_persists_only_valid_items_exits_1() {
    let _env = env_lock();
    let dir = temp_state_dir("mixed-plan");
    let fixture = format!(
        "{}/tests/fixtures/cli_add_mixed_plan.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--file".into(),
            fixture,
        ],
        true,
    );

    assert_eq!(output.code, 1);
    assert!(output.stderr.is_empty());
    let result: serde_json::Value = serde_json::from_str(&output.stdout).expect("tiny result JSON");
    let created = result["created"].as_array().expect("created array");
    assert_eq!(created.len(), 1);
    assert_eq!(created[0]["i"], 0);
    assert!(created[0]["id"].as_str().is_some_and(|id| !id.is_empty()));
    assert_eq!(created[0]["title"], "ok");
    assert!(created[0].get("notes").is_none());
    let failed = result["failed"].as_array().expect("failed array");
    assert_eq!(failed.len(), 2);
    assert_eq!(failed[0]["i"], 1);
    assert_eq!(failed[0]["title"], "");
    assert_eq!(failed[0]["code"], "empty-title");
    assert_eq!(failed[1]["i"], 2);
    assert!(failed[1]["title"].is_null());
    assert_eq!(failed[1]["code"], "invalid-item");
    assert_eq!(
        task_store(&dir).load().expect("load state").tasks()[0].title,
        "ok"
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn plan_with_only_existing_tasks_is_a_successful_read_only_noop() {
    let _env = env_lock();
    let dir = temp_state_dir("plan-existing");
    let store = task_store(&dir);
    let mut seeded = DomainState::new();
    let id = seeded
        .create(
            "same task",
            Some("old notes".into()),
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("seed task");
    seeded
        .set_status(id, HumanStatus::Review)
        .expect("set status");
    store.save(&seeded).expect("save seed");
    let state_file = dir.join("tsk.json");
    let before = std::fs::read(&state_file).expect("read seeded state");
    let before_mtime = std::fs::metadata(&state_file)
        .expect("stat seeded state")
        .modified()
        .expect("state mtime");

    let output = {
        let _read_only = ReadOnlyDir::new(&dir);
        run_with(
            [
                "tsk",
                "add",
                "--state-dir",
                &state_dir_arg(&dir),
                "--file",
                "-",
            ],
            Cursor::new(r#"[{"title":"  same task  ","notes":"new notes","project":null}]"#),
            true,
        )
    };

    assert_eq!(output.code, 0);
    let result: serde_json::Value = serde_json::from_str(&output.stdout).expect("tiny result");
    assert!(result["created"].as_array().expect("created").is_empty());
    assert_eq!(
        result["existing"],
        serde_json::json!([{"i":0,"id":id,"number":1,"title":"same task"}])
    );
    assert!(result["failed"].as_array().expect("failed").is_empty());
    assert_eq!(
        std::fs::read(&state_file).expect("read unchanged state"),
        before
    );
    assert_eq!(
        std::fs::metadata(&state_file)
            .expect("stat unchanged state")
            .modified()
            .expect("state mtime"),
        before_mtime
    );
    assert_eq!(store.load().expect("reload").tasks().len(), 1);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn mixed_plan_exit_1_preserves_created_and_existing_rows_for_failed_only_retry() {
    let _env = env_lock();
    let dir = temp_state_dir("mixed-existing-failed");
    let store = task_store(&dir);
    let mut seeded = DomainState::new();
    let existing_id = seeded
        .create(
            "already exists",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("seed existing task");
    store.save(&seeded).expect("save seed");

    let initial = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&dir),
            "--file",
            "-",
        ],
        Cursor::new(
            r#"[{"title":"created now","project":null},{"title":"already exists","project":null},{"title":"\u0000","project":null}]"#,
        ),
        true,
    );

    assert_eq!(initial.code, 1);
    let result: serde_json::Value = serde_json::from_str(&initial.stdout).expect("tiny result");
    assert_eq!(result["created"].as_array().expect("created").len(), 1);
    assert_eq!(result["created"][0]["i"], 0);
    assert_eq!(
        result["existing"],
        serde_json::json!([{"i":1,"id":existing_id,"number":1,"title":"already exists"}])
    );
    assert_eq!(result["failed"].as_array().expect("failed").len(), 1);
    assert_eq!(result["failed"][0]["i"], 2);
    assert_eq!(result["failed"][0]["code"], "invalid-title");

    let retry = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&dir),
            "--file",
            "-",
        ],
        Cursor::new(r#"[{"title":"recovered failed item","project":null}]"#),
        true,
    );

    assert_eq!(retry.code, 0);
    let retry_result: serde_json::Value =
        serde_json::from_str(&retry.stdout).expect("retry result");
    assert_eq!(
        retry_result["created"].as_array().expect("created").len(),
        1
    );
    assert!(retry_result["existing"]
        .as_array()
        .expect("existing")
        .is_empty());
    assert!(retry_result["failed"]
        .as_array()
        .expect("failed")
        .is_empty());
    let state = store.load().expect("load state after retry");
    assert_eq!(state.tasks().len(), 3);
    assert_eq!(
        state
            .tasks()
            .iter()
            .filter(|task| task.title == "already exists")
            .count(),
        1
    );
    assert_eq!(
        state
            .tasks()
            .iter()
            .filter(|task| task.title == "created now")
            .count(),
        1
    );
    assert_eq!(
        state
            .tasks()
            .iter()
            .filter(|task| task.title == "recovered failed item")
            .count(),
        1
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn plan_marks_earlier_accepted_duplicate_as_existing_and_keeps_scopes_distinct() {
    let _env = env_lock();
    let dir = temp_state_dir("plan-duplicate");
    let project = dir.join("widget");
    std::fs::create_dir(&project).expect("create project directory");
    let plan = format!(
        r#"[{{"title":"same task","project":null}},{{"title":" same task ","project":null}},{{"title":"same task","project":{}}}]"#,
        serde_json::to_string(&project).expect("serialize project path")
    );
    let output = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&dir),
            "--file",
            "-",
        ],
        Cursor::new(plan),
        true,
    );

    assert_eq!(output.code, 0);
    let result: serde_json::Value = serde_json::from_str(&output.stdout).expect("tiny result");
    let created = result["created"].as_array().expect("created");
    assert_eq!(created.len(), 2);
    assert_eq!(created[0]["i"], 0);
    assert_eq!(created[1]["i"], 2);
    assert_eq!(result["existing"][0]["i"], 1);
    assert_eq!(result["existing"][0]["id"], created[0]["id"]);
    assert!(result["failed"].as_array().expect("failed").is_empty());
    let state = task_store(&dir).load().expect("load state");
    assert_eq!(state.tasks().len(), 2);
    assert_eq!(state.tasks()[0].scope, TaskScope::Global);
    assert_eq!(
        state.tasks()[1].scope,
        TaskScope::Project {
            path: project.to_string_lossy().into_owned()
        }
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn plan_reads_dash_file_and_piped_stdin_and_allows_empty_array() {
    let _env = env_lock();
    let dash_dir = temp_state_dir("dash-plan");
    let dash = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&dash_dir),
            "--file",
            "-",
        ],
        Cursor::new(r#"[{"title":"from dash"}]"#),
        true,
    );
    assert_eq!(dash.code, 0);
    assert_eq!(
        task_store(&dash_dir)
            .load()
            .expect("load dash state")
            .tasks()[0]
            .title,
        "from dash"
    );

    let piped_dir = temp_state_dir("piped-plan");
    let piped = run_with(
        ["tsk", "add", "--state-dir", &state_dir_arg(&piped_dir)],
        Cursor::new(r#"[{"title":"from pipe"}]"#),
        false,
    );
    assert_eq!(piped.code, 0);
    assert_eq!(
        task_store(&piped_dir)
            .load()
            .expect("load piped state")
            .tasks()[0]
            .title,
        "from pipe"
    );

    let empty_dir = temp_state_dir("empty-plan");
    let empty = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&empty_dir),
            "--file",
            "-",
        ],
        Cursor::new("[]"),
        true,
    );
    assert_eq!(empty.code, 0);
    assert_eq!(
        empty.stdout,
        "{\"created\":[],\"existing\":[],\"failed\":[]}\n"
    );
    assert!(task_store(&empty_dir)
        .load()
        .expect("load empty state")
        .tasks()
        .is_empty());

    let _ = std::fs::remove_dir_all(dash_dir);
    let _ = std::fs::remove_dir_all(piped_dir);
    let _ = std::fs::remove_dir_all(empty_dir);
}

#[test]
fn plan_usage_errors_persist_nothing_and_do_not_read_mixed_stdin() {
    let _env = env_lock();
    let object_dir = temp_state_dir("object-plan");
    let object = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&object_dir),
            "--file",
            "-",
        ],
        Cursor::new(r#"{"title":"not an array"}"#),
        true,
    );
    assert_eq!(object.code, 2);
    assert!(object.stdout.is_empty());
    let malformed = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&object_dir),
            "--file",
            "-",
        ],
        Cursor::new("["),
        true,
    );
    assert_eq!(malformed.code, 2);
    assert!(malformed.stdout.is_empty());
    assert!(task_store(&object_dir)
        .load()
        .expect("load object state")
        .tasks()
        .is_empty());

    let mixed_dir = temp_state_dir("mixed-plan-flags");
    let mixed = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&mixed_dir),
            "-t",
            "never read",
            "--file",
            "-",
        ],
        PanicOnRead,
        false,
    );
    assert_eq!(mixed.code, 2);
    assert!(mixed.stdout.is_empty());
    assert!(task_store(&mixed_dir)
        .load()
        .expect("load mixed state")
        .tasks()
        .is_empty());

    let _ = std::fs::remove_dir_all(object_dir);
    let _ = std::fs::remove_dir_all(mixed_dir);
}

#[test]
fn plan_projects_and_item_validation_follow_the_contract() {
    let _env = env_lock();
    let repo = temp_state_dir("plan-default-repo");
    std::fs::create_dir(repo.join(".git")).expect("create git marker");
    let dir = temp_state_dir("plan-validation");
    let prior = std::env::var_os("HERDR_PLUGIN_CONTEXT_JSON");
    let context = format!(
        r#"{{"focused_pane_cwd":{}}}"#,
        serde_json::to_string(&repo).expect("serialize repo")
    );
    // SAFETY: ENV_LOCK serializes this test's process-wide environment mutation.
    unsafe { std::env::set_var("HERDR_PLUGIN_CONTEXT_JSON", context) };

    let output = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&dir),
            "--file",
            "-",
        ],
        Cursor::new(
            r#"[{"title":"global","project":null},{"title":"default"},{"title":"extra","unknown":true,"notes":null},{"title":"  bad notes  ","notes":42},{"title":"bad project","project":42},{"title":"bad\n"}]"#,
        ),
        true,
    );

    match prior {
        Some(value) => {
            // SAFETY: ENV_LOCK serializes this test's process-wide environment mutation.
            unsafe { std::env::set_var("HERDR_PLUGIN_CONTEXT_JSON", value) };
        }
        None => {
            // SAFETY: ENV_LOCK serializes this test's process-wide environment mutation.
            unsafe { std::env::remove_var("HERDR_PLUGIN_CONTEXT_JSON") };
        }
    }

    assert_eq!(output.code, 1);
    let result: serde_json::Value = serde_json::from_str(&output.stdout).expect("tiny result JSON");
    assert_eq!(result["created"].as_array().expect("created").len(), 2);
    assert_eq!(result["failed"][0]["code"], "invalid-item");
    assert_eq!(result["failed"][0]["title"], "extra");
    assert_eq!(result["failed"][1]["code"], "invalid-item");
    assert_eq!(result["failed"][1]["title"], "bad notes");
    assert_eq!(result["failed"][2]["code"], "invalid-item");
    assert_eq!(result["failed"][2]["title"], "bad project");
    assert_eq!(result["failed"][3]["code"], "invalid-title");
    let state = task_store(&dir).load().expect("load state");
    assert_eq!(state.tasks()[0].scope, TaskScope::Global);
    assert_eq!(
        state.tasks()[1].scope,
        TaskScope::Project {
            path: repo.to_string_lossy().into_owned()
        }
    );
    assert_eq!(state.tasks().len(), 2);

    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(dir);
}

/// A key tsk does not know holds text someone meant to save, so the item says so instead of
/// reporting success without it. An item with every known key still saves whole.
#[test]
fn a_plan_item_with_an_unknown_field_refuses_and_names_the_known_ones() {
    let _env = env_lock();
    let dir = temp_state_dir("plan-unknown-field");
    let output = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&dir),
            "--file",
            "-",
        ],
        Cursor::new(
            r#"[{"title":"lost","description":"the whole brief","ref":"a"},
                {"title":"runs after it","after":["@a"]},
                {"title":"every field","notes":"n","project":null,"thread":"t","assignee":"dana",
                 "base":null,"due":"2026-12-31","steps":["s"],"status":"ready","after":null,"ref":"b"}]"#,
        ),
        true,
    );
    assert_eq!(output.code, 1);
    let result: serde_json::Value = serde_json::from_str(&output.stdout).expect("result JSON");
    let failed = &result["failed"];
    assert_eq!(failed[0]["code"], "invalid-item");
    assert_eq!(failed[0]["title"], "lost");
    assert_eq!(failed[0]["ref"], "a");
    assert_eq!(
        failed[0]["error"],
        "unknown field \"description\"; the fields are title, notes, project, thread, assignee, base, due, steps, status, after, ref"
    );
    assert_eq!(
        failed[1]["code"], "invalid-after",
        "its prerequisite failed"
    );
    let state = task_store(&dir).load().expect("load state");
    assert_eq!(state.tasks().len(), 1);
    assert_eq!(state.tasks()[0].title, "every field");
    assert_eq!(state.tasks()[0].due.as_deref(), Some("2026-12-31"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn plan_unknown_project_refuses_only_that_item_and_persists_valid_siblings() {
    let _env = env_lock();
    let dir = temp_state_dir("plan-unknown-project");
    let output = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&dir),
            "--file",
            "-",
        ],
        Cursor::new(
            r#"[{"title":"typo","project":"atlss"},{"title":"desk sibling","project":null}]"#,
        ),
        true,
    );

    assert_eq!(output.code, 1, "{output:?}");
    let report: serde_json::Value = serde_json::from_str(&output.stdout).expect("plan report JSON");
    assert_eq!(report["failed"].as_array().expect("failed").len(), 1);
    assert_eq!(report["failed"][0]["i"], 0);
    assert_eq!(report["failed"][0]["title"], "typo");
    assert_eq!(report["failed"][0]["code"], "unknown-project");
    assert_eq!(
        report["failed"][0]["error"],
        "project atlss is not on the board"
    );
    assert_eq!(report["created"].as_array().expect("created").len(), 1);
    assert_eq!(report["created"][0]["title"], "desk sibling");
    let state = task_store(&dir).load().expect("load state");
    assert_eq!(state.tasks().len(), 1);
    assert_eq!(state.tasks()[0].title, "desk sibling");
    assert_eq!(state.tasks()[0].scope, TaskScope::Global);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn plan_project_string_uses_the_shared_basename_resolver() {
    let _env = env_lock();
    let dir = temp_state_dir("plan-project");
    let store = task_store(&dir);
    let mut seeded = DomainState::new();
    seeded
        .create(
            "existing project",
            None,
            TaskScope::Project {
                path: "/projects/Widget".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("seed project");
    store.save(&seeded).expect("save seed");

    let output = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&dir),
            "--file",
            "-",
        ],
        Cursor::new(r#"[{"title":"resolved","project":"widget"}]"#),
        true,
    );

    assert_eq!(output.code, 0);
    assert_eq!(
        task_store(&dir).load().expect("load state").tasks()[1].scope,
        TaskScope::Project {
            path: "/projects/Widget".into()
        }
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn plan_project_resolution_is_independent_of_item_order() {
    let _env = env_lock();
    let forward_dir = temp_state_dir("plan-project-order-forward");
    let forward_project = forward_dir.join("new-widget");
    std::fs::create_dir(&forward_project).expect("create forward project");
    let forward_plan = format!(
        r#"[{{"title":"explicit first","project":{}}},{{"title":"bare second","project":"new-widget"}}]"#,
        serde_json::to_string(&forward_project).expect("serialize forward project")
    );
    let forward = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&forward_dir),
            "--file",
            "-",
        ],
        Cursor::new(forward_plan),
        true,
    );
    assert_eq!(forward.code, 1, "{forward:?}");
    let forward_report: serde_json::Value =
        serde_json::from_str(&forward.stdout).expect("forward report");
    assert_eq!(forward_report["created"][0]["i"], 0);
    assert_eq!(forward_report["failed"][0]["i"], 1);
    assert_eq!(forward_report["failed"][0]["code"], "unknown-project");
    let forward_state = task_store(&forward_dir).load().expect("load forward state");
    assert_eq!(forward_state.tasks().len(), 1);
    assert_eq!(
        forward_state.tasks()[0].scope,
        TaskScope::Project {
            path: forward_project.to_string_lossy().into_owned()
        }
    );

    let reverse_dir = temp_state_dir("plan-project-order-reverse");
    let reverse_project = reverse_dir.join("new-widget");
    std::fs::create_dir(&reverse_project).expect("create reverse project");
    let reverse_plan = format!(
        r#"[{{"title":"bare first","project":"new-widget"}},{{"title":"explicit second","project":{}}}]"#,
        serde_json::to_string(&reverse_project).expect("serialize reverse project")
    );
    let reverse = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&reverse_dir),
            "--file",
            "-",
        ],
        Cursor::new(reverse_plan),
        true,
    );
    assert_eq!(reverse.code, 1, "{reverse:?}");
    let reverse_report: serde_json::Value =
        serde_json::from_str(&reverse.stdout).expect("reverse report");
    assert_eq!(reverse_report["failed"][0]["i"], 0);
    assert_eq!(reverse_report["failed"][0]["code"], "unknown-project");
    assert_eq!(reverse_report["created"][0]["i"], 1);
    let reverse_state = task_store(&reverse_dir).load().expect("load reverse state");
    assert_eq!(reverse_state.tasks().len(), 1);
    assert_eq!(
        reverse_state.tasks()[0].scope,
        TaskScope::Project {
            path: reverse_project.to_string_lossy().into_owned()
        }
    );

    let _ = std::fs::remove_dir_all(forward_dir);
    let _ = std::fs::remove_dir_all(reverse_dir);
}

#[test]
fn flag_add_rejects_flag_like_item_values_without_persisting() {
    let _env = env_lock();

    for (label, item_flags) in [
        ("title", vec!["--title", "--desk"]),
        (
            "notes",
            vec!["--title", "ordinary title", "--notes", "--desk"],
        ),
        (
            "project",
            vec!["--title", "ordinary title", "--project", "--desk"],
        ),
    ] {
        let dir = temp_state_dir(label);
        let mut args = vec![
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
        ];
        args.extend(item_flags.into_iter().map(String::from));

        let output = add(&args, true);

        assert_eq!(output.code, 2, "{label}");
        assert!(output.stdout.is_empty(), "{label}");
        assert!(output.stderr.contains("missing value"), "{label}");
        assert!(task_store(&dir)
            .load()
            .expect("load state")
            .tasks()
            .is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[test]
fn flag_add_equals_forms_allow_dash_leading_values() {
    let _env = env_lock();
    let dir = temp_state_dir("dash-leading-values");
    let mut seeded = DomainState::new();
    seeded
        .create(
            "project anchor",
            None,
            TaskScope::Project {
                path: "/projects/-maintenance".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create project anchor");
    task_store(&dir).save(&seeded).expect("save project anchor");
    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--title=-fix parser".into(),
            "--notes=-5 degrees".into(),
            "--project=-maintenance".into(),
        ],
        true,
    );

    assert_eq!(output.code, 0);
    assert_eq!(output.stdout, "added -fix parser\n");
    let state = task_store(&dir).load().expect("load state");
    let task = &state.tasks()[1];
    assert_eq!(task.title, "-fix parser");
    assert_eq!(task.notes.as_deref(), Some("-5 degrees"));
    assert_eq!(
        task.scope,
        TaskScope::Project {
            path: "/projects/-maintenance".into()
        }
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn flag_add_equals_state_dir_and_file_forms_accept_dash_leading_values() {
    let cwd = temp_state_dir("equals-dash-paths");
    std::fs::write(
        cwd.join("-plan.json"),
        r#"[{"title":"equals file task","project":null}]"#,
    )
    .expect("write dash-leading plan");
    let binary =
        std::env::var("CARGO_BIN_EXE_tsk").expect("Cargo must provide the tsk binary path");

    let output = Command::new(binary)
        .current_dir(&cwd)
        .args(["add", "--state-dir=-state", "--file=-plan.json"])
        .output()
        .expect("run equals forms");

    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(
        task_store(&cwd.join("-state"))
            .load()
            .expect("load equals state")
            .tasks()[0]
            .title,
        "equals file task"
    );

    let stdin = parser::parse_flag_add(&["tsk".into(), "add".into(), "--file=-".into()])
        .expect("parse stdin file marker");
    assert_eq!(stdin.file, Some(PathBuf::from("-")));

    let _ = std::fs::remove_dir_all(cwd);
}

#[test]
fn flag_add_rejects_flag_like_state_dir_and_file_values_without_mutating() {
    let _env = env_lock();
    let cwd = temp_state_dir("flag-like-global-value");
    let state_dir = temp_state_dir("flag-like-global-state");
    let binary =
        std::env::var("CARGO_BIN_EXE_tsk").expect("Cargo must provide the tsk binary path");

    let state_dir_output = Command::new(&binary)
        .current_dir(&cwd)
        .env("TSK_STATE_DIR", &state_dir)
        .args(["add", "--state-dir", "--desk", "--title", "junk"])
        .output()
        .expect("run flag-like state-dir value");
    assert_eq!(state_dir_output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&state_dir_output.stderr).contains("missing value for --state-dir")
    );
    assert!(!cwd.join("--desk").exists());

    let file = Command::new(binary)
        .current_dir(&cwd)
        .env("TSK_STATE_DIR", &state_dir)
        .args(["add", "--file", "--desk"])
        .output()
        .expect("run flag-like file value");
    assert_eq!(file.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&file.stderr).contains("missing value for --file"));
    assert!(!cwd.join("--desk").exists());

    let _ = std::fs::remove_dir_all(cwd);
    let _ = std::fs::remove_dir_all(state_dir);
}

#[test]
fn flag_add_json_reports_created_and_existing_resolved_tasks() {
    let _env = env_lock();
    let dir = temp_state_dir("json");
    let project = dir.join("project");
    std::fs::create_dir(&project).expect("create project directory");
    let project_text = project.to_string_lossy().into_owned();
    let args = [
        "tsk".into(),
        "add".into(),
        "--json".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
        "-t".into(),
        "  json task  ".into(),
        "-p".into(),
        project_text.clone(),
    ];

    let created = add(&args, true);
    assert_eq!(created.code, 0);
    assert!(created.stderr.is_empty());
    let created: serde_json::Value = serde_json::from_str(&created.stdout).expect("created JSON");
    assert_eq!(created["outcome"], "created");
    assert_eq!(created["title"], "json task");
    assert_eq!(created["project"], project_text);
    let id = created["id"].as_str().expect("created id").to_owned();
    assert_eq!(created["assignee"], serde_json::Value::Null);
    assert_eq!(created["assignee_kind"], serde_json::Value::Null);
    assert_eq!(created.as_object().expect("created object").len(), 7);

    let existing = add(&args, true);
    assert_eq!(existing.code, 0);
    assert!(existing.stderr.is_empty());
    let existing: serde_json::Value =
        serde_json::from_str(&existing.stdout).expect("existing JSON");
    assert_eq!(existing["outcome"], "existing");
    assert_eq!(existing["id"], id);
    assert_eq!(existing["title"], "json task");
    assert_eq!(existing["project"], project.to_string_lossy().as_ref());
    assert_eq!(existing["assignee"], serde_json::Value::Null);
    assert_eq!(existing.as_object().expect("existing object").len(), 7);

    let global = add(
        &[
            "tsk".into(),
            "add".into(),
            "--json".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "-t".into(),
            "global JSON task".into(),
            "--desk".into(),
        ],
        true,
    );
    assert_eq!(global.code, 0);
    let global: serde_json::Value = serde_json::from_str(&global.stdout).expect("global JSON");
    assert_eq!(global["outcome"], "created");
    assert!(global["project"].is_null());

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn json_created_and_existing_include_number() {
    let _env = env_lock();
    let dir = temp_state_dir("json-number");
    let args = [
        "tsk".into(),
        "add".into(),
        "--json".into(),
        "--desk".into(),
        "--state-dir".into(),
        state_dir_arg(&dir),
        "--title".into(),
        "numbered task".into(),
    ];

    let created = add(&args, true);
    assert_eq!(created.code, 0, "{}", created.stderr);
    let created: serde_json::Value = serde_json::from_str(&created.stdout).expect("created JSON");
    assert_eq!(created["outcome"], "created");
    assert_eq!(created["number"], 1);

    let existing = add(&args, true);
    assert_eq!(existing.code, 0, "{}", existing.stderr);
    let existing: serde_json::Value =
        serde_json::from_str(&existing.stdout).expect("existing JSON");
    assert_eq!(existing["outcome"], "existing");
    assert_eq!(existing["number"], 1);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn plan_created_and_existing_include_number() {
    let _env = env_lock();
    let dir = temp_state_dir("plan-number");
    let run_plan = || {
        run_with(
            [
                "tsk",
                "add",
                "--state-dir",
                &state_dir_arg(&dir),
                "--file",
                "-",
            ],
            Cursor::new(r#"[{"title":"numbered plan task","project":null}]"#),
            true,
        )
    };

    let created = run_plan();
    assert_eq!(created.code, 0, "{}", created.stderr);
    let created: serde_json::Value = serde_json::from_str(&created.stdout).expect("created plan");
    assert_eq!(created["created"][0]["number"], 1);

    let existing = run_plan();
    assert_eq!(existing.code, 0, "{}", existing.stderr);
    let existing: serde_json::Value =
        serde_json::from_str(&existing.stdout).expect("existing plan");
    assert_eq!(existing["existing"][0]["number"], 1);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn existing_add_does_not_advance_the_counter() {
    let _env = env_lock();
    let dir = temp_state_dir("existing-number-counter");
    let existing = || {
        add(
            &[
                "tsk".into(),
                "add".into(),
                "--desk".into(),
                "--state-dir".into(),
                state_dir_arg(&dir),
                "--title".into(),
                "first task".into(),
            ],
            true,
        )
    };
    assert_eq!(existing().code, 0);
    assert_eq!(existing().code, 0);

    let next = add(
        &[
            "tsk".into(),
            "add".into(),
            "--json".into(),
            "--desk".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "--title".into(),
            "second task".into(),
        ],
        true,
    );
    assert_eq!(next.code, 0, "{}", next.stderr);
    let next: serde_json::Value = serde_json::from_str(&next.stdout).expect("next JSON");
    assert_eq!(next["number"], 2);
    assert_eq!(
        task_store(&dir)
            .load()
            .expect("load state")
            .next_task_number,
        3
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn add_when_state_dir_is_a_file_exits_3() {
    let _env = env_lock();
    let parent = temp_state_dir("state-dir-file");
    let state_file = parent.join("not-a-directory");
    std::fs::write(&state_file, "not a directory").expect("create state-dir file");

    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&state_file),
            "--title".into(),
            "cannot persist".into(),
        ],
        true,
    );

    assert_eq!(output.code, 3);
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());

    let _ = std::fs::remove_dir_all(parent);
}

#[test]
fn state_dir_flag_wins_over_environment() {
    let _env = env_lock();
    let environment_dir = temp_state_dir("environment");
    let argument_dir = temp_state_dir("argument");
    let prior = std::env::var_os("TSK_STATE_DIR");
    // SAFETY: ENV_LOCK serializes this test's process-wide environment mutation.
    unsafe { std::env::set_var("TSK_STATE_DIR", &environment_dir) };

    let output = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&argument_dir),
            "-t".into(),
            "argument state".into(),
        ],
        true,
    );

    match prior {
        Some(value) => {
            // SAFETY: ENV_LOCK serializes this test's process-wide environment mutation.
            unsafe { std::env::set_var("TSK_STATE_DIR", value) };
        }
        None => {
            // SAFETY: ENV_LOCK serializes this test's process-wide environment mutation.
            unsafe { std::env::remove_var("TSK_STATE_DIR") };
        }
    }

    assert_eq!(output.code, 0);
    assert_eq!(
        task_store(&argument_dir)
            .load()
            .expect("load argument state")
            .tasks()
            .len(),
        1
    );
    assert!(task_store(&environment_dir)
        .load()
        .expect("load environment state")
        .tasks()
        .is_empty());

    let _ = std::fs::remove_dir_all(environment_dir);
    let _ = std::fs::remove_dir_all(argument_dir);
}

#[test]
fn add_into_an_archived_project_exits_1_with_project_archived_and_names_the_ways_out() {
    let _env = env_lock();
    let repo = temp_state_dir("archived-repo");
    std::fs::create_dir(repo.join(".git")).expect("create git marker");
    let dir = temp_state_dir("archived-add");
    // Seed a task in the repo scope and archive the project.
    let seeded = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&dir),
            "-t",
            "seed",
            "-p",
            &repo.to_string_lossy(),
        ],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(seeded.code, 0, "{:?}", seeded.stderr);
    let mut writable = TaskStore::new(&dir).load().expect("load store");
    writable
        .archive_project(&repo.to_string_lossy())
        .expect("archive the repo project");
    TaskStore::new(&dir)
        .save(&writable)
        .expect("persist record");

    let prior = std::env::var_os("HERDR_PLUGIN_CONTEXT_JSON");
    let context = format!(
        r#"{{"focused_pane_cwd":{}}}"#,
        serde_json::to_string(&repo).expect("serialize repo")
    );
    // SAFETY: ENV_LOCK serializes this test's process-wide environment mutation.
    unsafe { std::env::set_var("HERDR_PLUGIN_CONTEXT_JSON", context) };

    // Explicit -p into the archived project: exit 1, the refusal names the ways out.
    let explicit = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&dir),
            "-t",
            "x",
            "-p",
            &repo.to_string_lossy(),
        ],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(explicit.code, 1, "{explicit:?}");
    for needle in ["project-archived", "--desk", "-p", "tsk project unarchive"] {
        assert!(
            explicit.stderr.contains(needle),
            "stderr must contain {needle:?}: {:?}",
            explicit.stderr
        );
    }

    // The cwd default resolves to the same archived project: same refusal.
    let from_cwd = run_with(
        ["tsk", "add", "--state-dir", &state_dir_arg(&dir), "-t", "x"],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(from_cwd.code, 1);
    assert!(from_cwd.stderr.contains("project-archived"));

    // Nothing was persisted.
    let listed = run_with(
        [
            "tsk",
            "list",
            "--all",
            "--json",
            "--state-dir",
            &state_dir_arg(&dir),
        ],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(listed.code, 0);
    assert!(
        !listed.stdout.contains("\"x\""),
        "no refused draft persisted: {listed:?}"
    );

    // --desk still succeeds.
    let desk = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&dir),
            "-t",
            "desk side task",
            "--desk",
        ],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(desk.code, 0, "{desk:?}");

    match prior {
        Some(value) => unsafe { std::env::set_var("HERDR_PLUGIN_CONTEXT_JSON", value) },
        None => unsafe { std::env::remove_var("HERDR_PLUGIN_CONTEXT_JSON") },
    }
    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn plan_items_resolving_to_an_archived_project_refuse_with_project_archived() {
    let _env = env_lock();
    let repo = temp_state_dir("plan-archived-repo");
    std::fs::create_dir(repo.join(".git")).expect("create git marker");
    let dir = temp_state_dir("plan-archived");
    let seeded = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&dir),
            "-t",
            "seed",
            "-p",
            &repo.to_string_lossy(),
        ],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(seeded.code, 0, "{:?}", seeded.stderr);
    let mut writable = TaskStore::new(&dir).load().expect("load store");
    writable
        .archive_project(&repo.to_string_lossy())
        .expect("archive the repo project");
    TaskStore::new(&dir)
        .save(&writable)
        .expect("persist record");

    let prior = std::env::var_os("HERDR_PLUGIN_CONTEXT_JSON");
    let context = format!(
        r#"{{"focused_pane_cwd":{}}}"#,
        serde_json::to_string(&repo).expect("serialize repo")
    );
    // SAFETY: ENV_LOCK serializes this test's process-wide environment mutation.
    unsafe { std::env::set_var("HERDR_PLUGIN_CONTEXT_JSON", context) };

    // Item 0 omits `project` and resolves to the archived cwd default; item 1 names it
    // explicitly; item 2 is a desk item and must persist.
    let output = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&dir),
            "--file",
            "-",
        ],
        Cursor::new(
            format!(
                r#"[{{"title":"plan default"}},{{"title":"plan explicit","project":{}}},{{"title":"plan desk","project":null}}]"#,
                serde_json::to_string(&repo.to_string_lossy()).expect("serialize path")
            )
            .into_bytes(),
        ),
        true,
    );

    match prior {
        Some(value) => unsafe { std::env::set_var("HERDR_PLUGIN_CONTEXT_JSON", value) },
        None => unsafe { std::env::remove_var("HERDR_PLUGIN_CONTEXT_JSON") },
    }

    assert_eq!(output.code, 1, "{output:?}");
    let report: serde_json::Value = serde_json::from_str(&output.stdout).expect("plan report JSON");
    let failed = report["failed"].as_array().expect("failed rows");
    assert_eq!(
        failed.len(),
        2,
        "both archived-project items refuse: {report}"
    );
    assert_eq!(failed[0]["code"], "project-archived");
    assert_eq!(failed[0]["title"], "plan default");
    assert_eq!(
        failed[0]["error"],
        "project is archived: use --desk, -p, or tsk project unarchive"
    );
    assert_eq!(failed[1]["code"], "project-archived");
    assert_eq!(failed[1]["title"], "plan explicit");
    let created = report["created"].as_array().expect("created rows");
    assert_eq!(created.len(), 1);
    assert_eq!(created[0]["title"], "plan desk");

    let store = TaskStore::new(&dir).load().expect("load store");
    assert!(
        store
            .tasks()
            .iter()
            .all(|task| task.title != "plan default" && task.title != "plan explicit"),
        "refused plan items persisted nothing"
    );
    assert!(
        store.tasks().iter().any(|task| task.title == "plan desk"),
        "the desk item persisted"
    );
    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn plan_failed_rows_keep_item_order_when_an_archived_refusal_precedes_a_parse_failure() {
    let _env = env_lock();
    let repo = temp_state_dir("plan-archived-order-repo");
    std::fs::create_dir(repo.join(".git")).expect("create git marker");
    let dir = temp_state_dir("plan-archived-order");
    let seeded = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&dir),
            "-t",
            "seed",
            "-p",
            &repo.to_string_lossy(),
        ],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(seeded.code, 0, "{:?}", seeded.stderr);
    let mut writable = TaskStore::new(&dir).load().expect("load store");
    writable
        .archive_project(&repo.to_string_lossy())
        .expect("archive the repo project");
    TaskStore::new(&dir)
        .save(&writable)
        .expect("persist record");

    // Item 0 is an archived-project refusal (decided inside the transaction), item 1 is a
    // parse failure (decided before it), item 2 persists. `failed` must still read 0, 1.
    let output = run_with(
        [
            "tsk",
            "add",
            "--state-dir",
            &state_dir_arg(&dir),
            "--file",
            "-",
        ],
        Cursor::new(
            format!(
                r#"[{{"title":"archived first","project":{}}},{{"title":"   "}},{{"title":"desk last","project":null}}]"#,
                serde_json::to_string(&repo.to_string_lossy()).expect("serialize path")
            )
            .into_bytes(),
        ),
        true,
    );
    assert_eq!(output.code, 1, "{output:?}");
    let report: serde_json::Value = serde_json::from_str(&output.stdout).expect("plan report JSON");
    let failed = report["failed"].as_array().expect("failed rows");
    let indices: Vec<u64> = failed
        .iter()
        .map(|row| row["i"].as_u64().expect("index"))
        .collect();
    assert_eq!(
        indices,
        vec![0, 1],
        "failed rows are in item order: {report}"
    );
    assert_eq!(failed[0]["code"], "project-archived");
    assert_eq!(failed[1]["code"], "empty-title");
    let _ = std::fs::remove_dir_all(repo);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn flag_and_plan_add_fetch_new_remote_base_before_validation() {
    let _env = env_lock();
    let dir = temp_state_dir("fresh-remote-base");
    let remote = dir.join("remote");
    let local = dir.join("local");
    init_git_project(&remote);
    assert!(Command::new("git")
        .args(["clone", "-q"])
        .arg(&remote)
        .arg(&local)
        .status()
        .unwrap()
        .success());
    for (index, branch) in ["new-flag", "new-plan"].iter().enumerate() {
        assert!(Command::new("git")
            .current_dir(&remote)
            .args(["branch", branch])
            .status()
            .unwrap()
            .success());
        let base = format!("origin/{branch}");
        let output = if index == 0 {
            run_with(
                [
                    "tsk",
                    "add",
                    "--state-dir",
                    &state_dir_arg(&dir),
                    "-p",
                    &local.to_string_lossy(),
                    "-t",
                    "fresh flag",
                    "--base",
                    &base,
                ],
                Cursor::new(Vec::<u8>::new()),
                true,
            )
        } else {
            let plan = serde_json::json!([{"title": "fresh plan", "project": local, "base": base}]);
            run_with(
                [
                    "tsk",
                    "add",
                    "--state-dir",
                    &state_dir_arg(&dir),
                    "--file",
                    "-",
                ],
                Cursor::new(serde_json::to_vec(&plan).unwrap()),
                true,
            )
        };
        assert_eq!(output.code, 0, "{output:?}");
        assert!(TaskStore::new(&dir)
            .load()
            .unwrap()
            .tasks()
            .iter()
            .any(|task| task.base.as_deref() == Some(base.as_str())));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Refreshing a base's remote is network I/O: flag and plan adds do it before taking the
/// store's lock, so a slow remote never blocks every other `tsk` writer.
#[cfg(unix)]
#[test]
fn flag_and_plan_add_fetch_a_base_outside_the_store_lock() {
    let _env = env_lock();
    let dir = temp_state_dir("fetch-unlocked");
    let remote = dir.join("remote");
    let local = dir.join("local");
    init_git_project(&remote);
    assert!(Command::new("git")
        .args(["clone", "-q"])
        .arg(&remote)
        .arg(&local)
        .status()
        .unwrap()
        .success());
    let records = lock_probe::record_lock_during_fetch(&local, &dir);
    let calls_per_fetch = lock_probe::upload_pack_calls_per_fetch(&local);
    for (index, branch) in ["unlocked-flag", "unlocked-plan"].iter().enumerate() {
        assert!(Command::new("git")
            .current_dir(&remote)
            .args(["branch", branch])
            .status()
            .unwrap()
            .success());
        let base = format!("origin/{branch}");
        let output = if index == 0 {
            run_with(
                [
                    "tsk",
                    "add",
                    "--state-dir",
                    &state_dir_arg(&dir),
                    "-p",
                    &local.to_string_lossy(),
                    "-t",
                    "unlocked flag",
                    "--base",
                    &base,
                ],
                Cursor::new(Vec::<u8>::new()),
                true,
            )
        } else {
            let plan =
                serde_json::json!([{"title": "unlocked plan", "project": local, "base": base}]);
            run_with(
                [
                    "tsk",
                    "add",
                    "--state-dir",
                    &state_dir_arg(&dir),
                    "--file",
                    "-",
                ],
                Cursor::new(serde_json::to_vec(&plan).unwrap()),
                true,
            )
        };
        assert_eq!(output.code, 0, "{output:?}");
        assert_eq!(
            lock_probe::lock_records(&records),
            vec!["free"; (index + 1) * calls_per_fetch],
            "one fetch per add, with the store unlocked"
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Launched from `work/alpha` while the store knows the same repository as the
/// symlink `links/beta`, every add route lands on the stored spelling, and the launch
/// basename `alpha` still resolves (it names the repository you launched from).
#[cfg(unix)]
#[test]
fn adds_from_an_aliased_launch_repo_keep_the_stored_project_spelling() {
    let _env = env_lock();
    let root = temp_state_dir("alias-root");
    let real = root.join("work").join("alpha");
    std::fs::create_dir_all(real.join(".git")).expect("create git marker");
    std::fs::create_dir(root.join("links")).expect("links directory");
    let alias = root.join("links").join("beta");
    std::os::unix::fs::symlink(&real, &alias).expect("alias");
    let stored = alias.to_string_lossy().into_owned();
    let dir = temp_state_dir("alias-state");
    let seeded = add(
        &[
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "-t".into(),
            "seeded".into(),
            "-p".into(),
            stored.clone(),
        ],
        true,
    );
    assert_eq!(seeded.code, 0, "{}", seeded.stderr);

    let prior = std::env::var_os("HERDR_PLUGIN_CONTEXT_JSON");
    let context = format!(
        r#"{{"focused_pane_cwd":{}}}"#,
        serde_json::to_string(&real).unwrap()
    );
    // SAFETY: ENV_LOCK serializes this test's process-wide environment mutation.
    unsafe { std::env::set_var("HERDR_PLUGIN_CONTEXT_JSON", context) };
    let flag = |title: &str, project: Option<&str>| {
        let mut args: Vec<String> = vec![
            "tsk".into(),
            "add".into(),
            "--state-dir".into(),
            state_dir_arg(&dir),
            "-t".into(),
            title.into(),
        ];
        if let Some(project) = project {
            args.extend(["-p".into(), project.into()]);
        }
        add(&args, true)
    };
    let outputs = [
        flag("default scope", None),
        flag("launch basename", Some("alpha")),
        flag("stored basename", Some("beta")),
        flag("launch path", Some(&real.to_string_lossy())),
        run_with(
            [
                "tsk",
                "add",
                "--state-dir",
                &state_dir_arg(&dir),
                "--file",
                "-",
            ],
            Cursor::new(r#"[{"title":"plan default"},{"title":"plan launch","project":"alpha"}]"#),
            true,
        ),
    ];
    match prior {
        Some(value) => {
            // SAFETY: ENV_LOCK serializes this test's process-wide environment mutation.
            unsafe { std::env::set_var("HERDR_PLUGIN_CONTEXT_JSON", value) };
        }
        None => {
            // SAFETY: ENV_LOCK serializes this test's process-wide environment mutation.
            unsafe { std::env::remove_var("HERDR_PLUGIN_CONTEXT_JSON") };
        }
    }

    for output in &outputs {
        assert_eq!(output.code, 0, "{}{}", output.stdout, output.stderr);
    }
    let state = task_store(&dir).load().expect("load alias state");
    let scopes: Vec<(&str, &TaskScope)> = state
        .tasks()
        .iter()
        .map(|task| (task.title.as_str(), &task.scope))
        .collect();
    assert_eq!(scopes.len(), 7);
    for (title, scope) in scopes {
        assert_eq!(
            scope,
            &TaskScope::Project {
                path: stored.clone()
            },
            "{title} must land on the stored spelling"
        );
    }
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(dir);
}

/// `tsk add --json` without its title, in a harness that closes stdin: nobody wrote a plan, so
/// the refusal is about the title. A plan that is there, or a file that is empty, is still judged
/// as one.
#[test]
fn add_without_a_title_or_a_plan_asks_for_the_title() {
    let dir = temp_state_dir("no-title-no-plan");
    let state_dir = state_dir_arg(&dir);
    let add = |extra: &[&str], stdin: &str, stdin_is_tty| {
        let mut args = vec!["tsk", "add", "--state-dir", &state_dir];
        args.extend(extra);
        run_with(args, Cursor::new(stdin.as_bytes().to_vec()), stdin_is_tty)
    };
    let title = "tsk add: title is required: use -t <title>, or pipe a JSON plan\n";
    for (stdin, stdin_is_tty) in [
        ("", false),
        (" \n", false),
        ("\u{feff}\r\n", false),
        ("", true),
    ] {
        let refused = add(&["--json"], stdin, stdin_is_tty);
        assert_eq!(refused.code, 2, "{stdin:?}");
        assert!(refused.stdout.is_empty());
        assert!(refused.stderr.starts_with(title), "{}", refused.stderr);
    }
    let broken = add(&["--json"], "[", false);
    assert!(
        broken.stderr.contains("invalid JSON plan"),
        "{}",
        broken.stderr
    );
    let file = dir.join("plan.json");
    std::fs::write(&file, "").expect("empty plan");
    let empty = add(&["--file", &file.to_string_lossy()], "", false);
    assert!(
        empty.stderr.contains("invalid JSON plan"),
        "{}",
        empty.stderr
    );
    let _ = std::fs::remove_dir_all(dir);
}
