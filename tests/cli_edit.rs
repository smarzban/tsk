//! Edit CLI: `tsk edit T<n> --title/--notes`. Uses temp dirs only.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use tsk_tui::cli::{run_with, CliOutput};
use tsk_tui::domain::{DomainState, ProvenanceOrigin, TaskEventKind, TaskScope};
use tsk_tui::store::TaskStore;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_state_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("tsk-cli-edit-{label}-{nanos}-{seq}"));
    fs::create_dir_all(&dir).expect("create temp state dir");
    dir
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn cli(args: Vec<String>) -> CliOutput {
    run_with(args, Cursor::new(Vec::<u8>::new()), true)
}

fn add_task(dir: &Path, title: &str) -> CliOutput {
    cli(vec![
        "tsk".into(),
        "add".into(),
        "-t".into(),
        title.into(),
        "-n".into(),
        "original notes".into(),
        "--desk".into(),
        "--state-dir".into(),
        dir.to_string_lossy().into_owned(),
    ])
}

fn edit(dir: &Path, args: &[&str]) -> CliOutput {
    let mut command = vec![
        "tsk".into(),
        "edit".into(),
        "--state-dir".into(),
        dir.to_string_lossy().into_owned(),
    ];
    command.extend(args.iter().map(|argument| (*argument).to_string()));
    cli(command)
}

fn init_git_project(path: &Path) {
    tsk_tui::git_base::stretch_default_deadlines_for_tests();
    fs::create_dir_all(path).expect("create project");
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
    fs::write(path.join("README"), "seed\n").expect("seed file");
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
fn edit_sets_and_clears_base_validated_only_against_the_task_project() {
    let dir = temp_state_dir("base");
    let _guard = TempDirGuard(dir.clone());
    let project = dir.join("project");
    init_git_project(&project);
    let mut state = DomainState::new();
    state
        .create(
            "based",
            None,
            TaskScope::Project {
                path: project.to_string_lossy().into_owned(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("seed task");
    TaskStore::new(&dir).save(&state).expect("save task");

    let set = edit(&dir, &["T1", "--base", "release"]);
    assert_eq!(set.code, 0, "{set:?}");
    assert_eq!(
        TaskStore::new(&dir).load().expect("load").tasks()[0]
            .base
            .as_deref(),
        Some("release")
    );

    let unknown = edit(&dir, &["T1", "--base", "missing"]);
    assert_eq!(unknown.code, 1, "{unknown:?}");
    assert!(unknown.stderr.contains("unknown-base"), "{unknown:?}");
    assert_eq!(
        TaskStore::new(&dir).load().expect("reload").tasks()[0]
            .base
            .as_deref(),
        Some("release")
    );

    let clear = edit(&dir, &["T1", "--clear-base"]);
    assert_eq!(clear.code, 0, "{clear:?}");
    assert_eq!(
        TaskStore::new(&dir).load().expect("reload clear").tasks()[0].base,
        None
    );
}

#[test]
fn edit_assigns_by_the_name_rule_and_unassigns() {
    let dir = temp_state_dir("assignee");
    let _guard = TempDirGuard(dir.clone());
    fs::write(
        dir.join("config.toml"),
        "[agent.reviewer]\ncommand = [\"true\"]\n",
    )
    .expect("write profiles");
    assert_eq!(add_task(&dir, "assign me").code, 0);

    let assigned = edit(&dir, &["T1", "--assignee", "Reviewer"]);
    assert_eq!(assigned.code, 0, "{}", assigned.stderr);
    assert_eq!(
        TaskStore::new(&dir).load().expect("load").tasks()[0]
            .assignee
            .as_deref(),
        Some("reviewer")
    );

    assert_eq!(
        assigned.stdout, "edited T1 assign me\n",
        "an agent needs no note"
    );

    // A name that is not a profile is a person, said out loud so a typo shows.
    let person = edit(&dir, &["T1", "--assignee", "dana"]);
    assert_eq!(person.code, 0, "{}", person.stderr);
    assert_eq!(
        person.stdout,
        "edited T1 assign me\nassigned T1 to @dana (not an agent profile)\n"
    );
    let task = TaskStore::new(&dir).load().expect("load person").tasks()[0].clone();
    assert_eq!(task.assignee.as_deref(), Some("dana"));
    assert_eq!(task.assignee_kind, tsk_tui::domain::AssigneeKind::Person);

    // `you` and `me` are you, stored as `you`.
    for alias in ["me", "You"] {
        let mine = edit(&dir, &["T1", "--assignee", alias]);
        assert_eq!(mine.code, 0, "{}", mine.stderr);
        assert_eq!(mine.stdout, "edited T1 assign me\n");
        let task = TaskStore::new(&dir).load().expect("load you").tasks()[0].clone();
        assert_eq!(task.assignee.as_deref(), Some("you"));
        assert_eq!(task.assignee_kind, tsk_tui::domain::AssigneeKind::Person);
    }

    let unassigned = edit(&dir, &["T1", "--unassign"]);
    assert_eq!(unassigned.code, 0, "{}", unassigned.stderr);
    assert_eq!(
        TaskStore::new(&dir).load().expect("reload").tasks()[0].assignee,
        None
    );
}

#[test]
fn edit_loads_malformed_agent_profiles_only_for_assignment() {
    let dir = temp_state_dir("malformed-agents");
    let _guard = TempDirGuard(dir.clone());
    fs::write(
        dir.join("config.toml"),
        "[agent.Reviewer]\ncommand = [\"true\"]\n",
    )
    .expect("write malformed profiles");
    assert_eq!(add_task(&dir, "edit me").code, 0);

    let ordinary = edit(&dir, &["T1", "--title", "edited without profiles"]);
    assert_eq!(ordinary.code, 0, "{ordinary:?}");
    let assigned = edit(&dir, &["T1", "--assignee", "reviewer"]);
    assert_eq!(assigned.code, 2, "{assigned:?}");
    assert!(assigned.stderr.contains("config.toml"), "{assigned:?}");
    let state = TaskStore::new(&dir).load().expect("load state");
    assert_eq!(state.tasks()[0].title, "edited without profiles");
    assert_eq!(state.tasks()[0].assignee, None);
}

#[test]
fn edit_title_and_notes_and_repeat_is_idempotent() {
    let dir = temp_state_dir("round-trip");
    let _guard = TempDirGuard(dir.clone());
    assert_eq!(add_task(&dir, "old title").code, 0);

    let titled = edit(&dir, &["T1", "--title", "  new title  "]);
    assert_eq!(titled.code, 0, "{:?}", titled.stderr);
    assert_eq!(titled.stdout, "edited T1 new title\n");
    let state = TaskStore::new(&dir).load().expect("load");
    let task = &state.tasks()[0];
    assert_eq!(task.title, "new title");
    assert_eq!(task.notes.as_deref(), Some("original notes"));

    let noted = edit(&dir, &["T1", "--notes", "updated notes"]);
    assert_eq!(noted.code, 0, "{:?}", noted.stderr);
    let state = TaskStore::new(&dir).load().expect("load");
    let task = &state.tasks()[0];
    assert_eq!(task.title, "new title");
    assert_eq!(task.notes.as_deref(), Some("updated notes"));

    let events = task
        .history
        .iter()
        .filter(|event| event.kind == TaskEventKind::Edited)
        .count();
    let again = edit(
        &dir,
        &["T1", "--title", "new title", "--notes", "updated notes"],
    );
    assert_eq!(again.code, 0, "{:?}", again.stderr);
    assert_eq!(again.stdout, "edited T1 new title\n");
    let state = TaskStore::new(&dir).load().expect("load");
    let after = state.tasks()[0]
        .history
        .iter()
        .filter(|event| event.kind == TaskEventKind::Edited)
        .count();
    assert_eq!(after, events, "a repeat edit writes no second event");
}

#[test]
fn edit_clears_notes_and_keeps_scope_and_thread() {
    let dir = temp_state_dir("preserve");
    let _guard = TempDirGuard(dir.clone());
    let mut state = DomainState::new();
    let id = state
        .create(
            "keep scope",
            Some("drop these".into()),
            TaskScope::Project {
                path: "/tmp/edit-cli-project".into(),
            },
            ProvenanceOrigin::Manual,
            Some("v6".into()),
        )
        .expect("seed");
    TaskStore::new(&dir).save(&state).expect("save seed");
    let number = TaskStore::new(&dir)
        .load()
        .expect("reload")
        .get(id)
        .expect("task")
        .number
        .expect("number");

    let output = edit(&dir, &[&format!("T{number}"), "--notes="]);
    assert_eq!(output.code, 0, "{:?}", output.stderr);
    let task = TaskStore::new(&dir).load().expect("load").tasks()[0].clone();
    assert!(
        task.notes.is_none(),
        "whitespace-only notes clear the field"
    );
    assert_eq!(
        task.scope,
        TaskScope::Project {
            path: "/tmp/edit-cli-project".into(),
        }
    );
    assert_eq!(task.thread.as_deref(), Some("v6"));
    assert_eq!(task.title, "keep scope");
}

#[test]
fn edit_sets_changes_and_clears_the_thread_keeping_scope() {
    let dir = temp_state_dir("thread");
    let _guard = TempDirGuard(dir.clone());
    let mut state = DomainState::new();
    state
        .create(
            "needs a thread",
            None,
            TaskScope::Project {
                path: "/tmp/edit-cli-thread-project".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("seed");
    TaskStore::new(&dir).save(&state).expect("save seed");
    let load = || TaskStore::new(&dir).load().expect("load").tasks()[0].clone();
    let thread_edits = |task: &tsk_tui::domain::Task| {
        task.history
            .iter()
            .filter(|event| event.kind == TaskEventKind::Edited)
            .filter(|event| {
                event.detail.as_ref().map(|detail| detail.fields.clone())
                    == Some(vec![tsk_tui::domain::EditedField::Thread])
            })
            .count()
    };

    let set = edit(&dir, &["T1", "--thread", "Auth"]);
    assert_eq!(set.code, 0, "{:?}", set.stderr);
    assert_eq!(set.stdout, "edited T1 needs a thread\n");
    let task = load();
    assert_eq!(task.thread.as_deref(), Some("auth"));
    assert_eq!(thread_edits(&task), 1, "the paper trail names the thread");
    assert_eq!(
        task.scope,
        TaskScope::Project {
            path: "/tmp/edit-cli-thread-project".into(),
        }
    );

    let before_repeat = fs::read(dir.join("tsk.json")).expect("read store");
    let again = edit(&dir, &["T1", "--thread=auth"]);
    assert_eq!(again.code, 0, "{:?}", again.stderr);
    assert_eq!(
        fs::read(dir.join("tsk.json")).expect("read store"),
        before_repeat,
        "a repeat writes nothing"
    );

    let changed = edit(&dir, &["T1", "--thread", "release"]);
    assert_eq!(changed.code, 0, "{:?}", changed.stderr);
    let task = load();
    assert_eq!(task.thread.as_deref(), Some("release"));
    assert_eq!(thread_edits(&task), 2);

    let invalid = edit(&dir, &["T1", "--thread", "bad_name"]);
    assert_eq!(invalid.code, 2);
    assert!(
        invalid.stderr.contains("invalid thread name"),
        "{}",
        invalid.stderr
    );
    let both = edit(&dir, &["T1", "--thread", "x", "--clear-thread"]);
    assert_eq!(both.code, 2);
    assert_eq!(load().thread.as_deref(), Some("release"));

    let cleared = edit(&dir, &["T1", "--clear-thread"]);
    assert_eq!(cleared.code, 0, "{:?}", cleared.stderr);
    let task = load();
    assert_eq!(task.thread, None);
    assert_eq!(thread_edits(&task), 3);
    assert_eq!(task.title, "needs a thread");
}

#[test]
fn edit_notes_keeps_newlines_and_tabs_like_add() {
    let dir = temp_state_dir("multiline");
    let _guard = TempDirGuard(dir.clone());
    assert_eq!(add_task(&dir, "keep me").code, 0);
    let notes = "line one\nline\ttwo";
    let output = edit(&dir, &["T1", "--notes", notes]);
    assert_eq!(output.code, 0, "{:?}", output.stderr);
    let task = TaskStore::new(&dir).load().expect("load").tasks()[0].clone();
    assert_eq!(task.notes.as_deref(), Some(notes));
}

#[test]
fn edit_append_notes_adds_below_the_notes_after_one_blank_line() {
    let dir = temp_state_dir("append");
    let _guard = TempDirGuard(dir.clone());
    assert_eq!(add_task(&dir, "keep me").code, 0);
    assert_eq!(edit(&dir, &["T1", "--notes", "user text\n\n \n"]).code, 0);
    let before = TaskStore::new(&dir).load().expect("load").tasks()[0].clone();

    let output = edit(&dir, &["T1", "--append-notes", "## Brief\nagent text"]);
    assert_eq!(output.code, 0, "{:?}", output.stderr);
    assert_eq!(output.stdout, "edited T1 keep me\n");
    let mut state = TaskStore::new(&dir).load().expect("load");
    let task = state.tasks()[0].clone();
    assert_eq!(
        task.notes.as_deref(),
        Some("user text\n\n## Brief\nagent text"),
        "one blank line, the old trailing whitespace not doubled"
    );
    let edited = task
        .history
        .iter()
        .filter(|event| event.kind == TaskEventKind::Edited)
        .collect::<Vec<_>>();
    let before_edited = before
        .history
        .iter()
        .filter(|event| event.kind == TaskEventKind::Edited)
        .count();
    assert_eq!(edited.len(), before_edited + 1, "one paper trail entry");
    let detail = edited.last().and_then(|event| event.detail.as_ref());
    assert_eq!(
        detail.map(|detail| detail.fields.clone()),
        Some(vec![tsk_tui::domain::EditedField::Notes])
    );

    // Like --notes, an edit is not an undo step: undo leaves the appended notes.
    state.undo().expect("undo");
    assert_eq!(
        state.tasks()[0].notes.as_deref(),
        Some("user text\n\n## Brief\nagent text")
    );
}

#[test]
fn edit_append_notes_to_empty_notes_becomes_the_notes_with_other_fields() {
    let dir = temp_state_dir("append-empty");
    let _guard = TempDirGuard(dir.clone());
    assert_eq!(add_task(&dir, "old").code, 0);
    assert_eq!(edit(&dir, &["T1", "--notes="]).code, 0);

    let output = edit(&dir, &["T1", "--append-notes=-5 degrees", "--title", "new"]);
    assert_eq!(output.code, 0, "{:?}", output.stderr);
    let task = TaskStore::new(&dir).load().expect("load").tasks()[0].clone();
    assert_eq!(task.notes.as_deref(), Some("-5 degrees"));
    assert_eq!(task.title, "new");
}

#[test]
fn edit_append_notes_refuses_with_notes_and_blank_text() {
    let dir = temp_state_dir("append-usage");
    let _guard = TempDirGuard(dir.clone());
    assert_eq!(add_task(&dir, "keep me").code, 0);
    for args in [
        &["T1", "--notes", "a", "--append-notes", "b"][..],
        &["T1", "--append-notes", " "][..],
    ] {
        let output = edit(&dir, args);
        assert_eq!(output.code, 2, "{args:?}");
    }
    let task = TaskStore::new(&dir).load().expect("load").tasks()[0].clone();
    assert_eq!(task.notes.as_deref(), Some("original notes"));
}

#[test]
fn edit_refuses_empty_title_and_control_chars_without_mutation() {
    let dir = temp_state_dir("refusals");
    let _guard = TempDirGuard(dir.clone());
    assert_eq!(add_task(&dir, "keep me").code, 0);
    let state_file = dir.join("tsk.json");
    let before = fs::read(&state_file).expect("read seeded state");

    for (args, token) in [
        (["T1", "--title", "   "].as_slice(), "empty-title"),
        (["T1", "--title", "line\nbreak"].as_slice(), "invalid-title"),
    ] {
        let output = edit(&dir, args);
        assert_eq!(output.code, 1, "{token}: {:?}", output.stderr);
        assert!(output.stdout.is_empty());
        assert!(output.stderr.contains(token), "{token}: {}", output.stderr);
        assert_eq!(
            fs::read(&state_file).expect("read after refusal"),
            before,
            "{token} must persist nothing"
        );
    }
}

#[test]
fn edit_unknown_and_deleted_refuse() {
    let dir = temp_state_dir("missing");
    let _guard = TempDirGuard(dir.clone());
    let missing = edit(&dir, &["T9", "--title", "nope"]);
    assert_eq!(missing.code, 1);
    assert_eq!(
        missing.stderr,
        "tsk edit: unknown-task: T9 is not on the board\n"
    );

    assert_eq!(add_task(&dir, "delete me").code, 0);
    let mut state = TaskStore::new(&dir).load().expect("load");
    let id = state.tasks()[0].id;
    state.soft_delete(id).expect("soft delete");
    TaskStore::new(&dir).save(&state).expect("save deleted");
    let deleted = edit(&dir, &["T1", "--title", "nope"]);
    assert_eq!(deleted.code, 1);
    assert_eq!(
        deleted.stderr,
        "tsk edit: soft-deleted-task: T1 is deleted\n"
    );
}

#[test]
fn edit_without_fields_is_usage() {
    let dir = temp_state_dir("usage");
    let _guard = TempDirGuard(dir.clone());
    assert_eq!(add_task(&dir, "keep me").code, 0);
    let output = edit(&dir, &["T1"]);
    assert_eq!(output.code, 2);
    assert!(output
        .stderr
        .contains(
        "title, notes, append-notes, assignee, thread, base, checkout, env, due, after, on, --unassign, --clear-thread, --clear-base, --clear-checkout, --clear-env, --clear-due, or --clear-after is required"
    ));
}

#[test]
fn edit_help_names_title_notes_and_equals_forms() {
    let output = cli(vec!["tsk".into(), "edit".into(), "--help".into()]);
    assert_eq!(output.code, 0, "{}", output.stderr);
    assert!(output.stderr.is_empty());
    for term in [
        "usage: tsk edit",
        "--title",
        "--notes",
        "--title=<value>",
        "--notes=<value>",
        "--append-notes <text>",
        "--thread <name>",
        "--clear-thread",
        "--append-notes=<value>",
        "Arguments",
        "Options",
        "Refusals (exit 1):",
        "empty-title",
        "invalid-title",
        "Exit:",
        "0 fields written",
        "2 usage, nothing persisted",
        "3 store I/O",
    ] {
        assert!(
            output.stdout.contains(term),
            "edit help should contain {term:?}"
        );
    }
}

#[test]
fn edit_fetches_a_new_remote_base_before_validation() {
    let dir = temp_state_dir("fresh-remote-base");
    let _guard = TempDirGuard(dir.clone());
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
    let mut domain = DomainState::new();
    domain
        .create(
            "fresh edit",
            None,
            TaskScope::Project {
                path: local.to_string_lossy().into_owned(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .unwrap();
    TaskStore::new(&dir).save(&domain).unwrap();
    assert!(Command::new("git")
        .current_dir(&remote)
        .args(["branch", "new-edit"])
        .status()
        .unwrap()
        .success());
    let output = edit(&dir, &["T1", "--base", "origin/new-edit"]);
    assert_eq!(output.code, 0, "{output:?}");
    assert_eq!(
        TaskStore::new(&dir).load().unwrap().tasks()[0]
            .base
            .as_deref(),
        Some("origin/new-edit")
    );
}

/// Refreshing a base's remote is network I/O: `tsk edit` does it before taking the store's
/// lock, so a slow remote never blocks every other `tsk` writer.
#[cfg(unix)]
#[test]
fn edit_fetches_a_base_outside_the_store_lock() {
    let dir = temp_state_dir("fetch-unlocked");
    let _guard = TempDirGuard(dir.clone());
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
    let mut domain = DomainState::new();
    domain
        .create(
            "unlocked edit",
            None,
            TaskScope::Project {
                path: local.to_string_lossy().into_owned(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .unwrap();
    TaskStore::new(&dir).save(&domain).unwrap();
    let records = crate::lock_probe::record_lock_during_fetch(&local, &dir);
    assert!(Command::new("git")
        .current_dir(&remote)
        .args(["branch", "unlocked-edit"])
        .status()
        .unwrap()
        .success());
    let output = edit(&dir, &["T1", "--base", "origin/unlocked-edit"]);
    assert_eq!(output.code, 0, "{output:?}");
    assert_eq!(crate::lock_probe::lock_records(&records), ["free"]);
}

/// `tsk edit --on` changes who the open block or review waits on, in place: same record, one
/// `on_set` event, and the name rule (a profile is an agent, a task number on a block is a
/// task, anything else is text).
#[test]
fn edit_on_changes_the_open_record_in_place_by_the_name_rule() {
    let dir = temp_state_dir("on");
    let _guard = TempDirGuard(dir.clone());
    fs::write(
        dir.join("config.toml"),
        "[agent.pi]\ncommand = [\"true\"]\n",
    )
    .expect("write profiles");
    assert_eq!(add_task(&dir, "blocked one").code, 0);
    assert_eq!(add_task(&dir, "reviewed one").code, 0);
    let status = |args: &[&str]| {
        let mut command = vec![
            "tsk".to_string(),
            "status".into(),
            "--state-dir".into(),
            dir.to_string_lossy().into_owned(),
        ];
        command.extend(args.iter().map(|argument| (*argument).to_string()));
        cli(command)
    };
    assert_eq!(status(&["T1", "blocked", "--why", "need creds"]).code, 0);
    assert_eq!(
        status(&["T2", "review", "--done", "built", "--check", "works"]).code,
        0
    );
    let block_at = TaskStore::new(&dir).load().expect("load").tasks()[0]
        .block
        .clone()
        .expect("block");

    let agent = edit(&dir, &["T1", "--on", "@pi"]);
    assert_eq!(agent.code, 0, "{agent:?}");
    let state = TaskStore::new(&dir).load().expect("reload");
    let block = state.tasks()[0].block.clone().expect("still blocked");
    assert_eq!(block.on, tsk_tui::domain::BlockOn::Agent("pi".into()));
    assert_eq!(
        block.why.as_deref(),
        Some("need creds"),
        "the record keeps its text"
    );
    assert_eq!(block.at, block_at.at, "the same record");
    let event = state.tasks()[0].history.last().cloned().expect("event");
    assert_eq!(event.kind, TaskEventKind::OnSet);

    let task = edit(&dir, &["T1", "--on", "T2"]);
    assert_eq!(task.code, 0, "{task:?}");
    let own = edit(&dir, &["T1", "--on", "T1"]);
    assert_eq!(own.code, 1, "{own:?}");
    assert!(own.stderr.contains("invalid-blocker"), "{own:?}");

    let review = edit(&dir, &["T2", "--on", "coordinator"]);
    assert_eq!(review.code, 0, "{review:?}");
    let round = TaskStore::new(&dir).load().expect("reload review").tasks()[1]
        .block
        .clone()
        .expect("still in review");
    assert_eq!(
        round.on,
        tsk_tui::domain::BlockOn::Other("coordinator".into())
    );
    assert_eq!(round.round, 1, "the same round");
    assert_eq!(round.checks.len(), 1, "checks kept");

    let mine = edit(&dir, &["T2", "--on", "me"]);
    assert_eq!(mine.code, 0, "{mine:?}");
    assert!(TaskStore::new(&dir).load().expect("reload you").tasks()[1]
        .block
        .as_ref()
        .is_some_and(|round| round.on.is_you()));

    assert_eq!(add_task(&dir, "open one").code, 0);
    let nothing = edit(&dir, &["T3", "--on", "pi"]);
    assert_eq!(nothing.code, 1, "{nothing:?}");
    assert!(
        nothing.stderr.starts_with("tsk edit: not-blocked:"),
        "{nothing:?}"
    );
}

/// `[board] me` is you on input and your handle in text, but never reaches the store or JSON:
/// a typed `saeed` stores `you`, and a JSON group label stays `@you`.
#[test]
fn a_configured_me_name_reads_as_you_and_json_keeps_you() {
    let dir = temp_state_dir("me");
    let _guard = TempDirGuard(dir.clone());
    fs::write(
        dir.join("config.toml"),
        "[agent.pi]\ncommand = [\"true\"]\n\n[board]\nme = \"saeed\"\n",
    )
    .expect("write config");
    assert_eq!(add_task(&dir, "mine").code, 0);
    assert_eq!(add_task(&dir, "asked").code, 0);

    let assigned = edit(&dir, &["T1", "--assignee", "saeed"]);
    assert_eq!(assigned.code, 0, "{assigned:?}");
    assert_eq!(
        assigned.stdout, "edited T1 mine\n",
        "you are no person to warn about"
    );
    let state = TaskStore::new(&dir).load().expect("load");
    assert_eq!(state.tasks()[0].assignee.as_deref(), Some("you"));
    assert!(state.tasks()[0]
        .assigned()
        .is_some_and(|assignee| assignee.is_person()));

    let blocked = cli(vec![
        "tsk".into(),
        "status".into(),
        "T2".into(),
        "blocked".into(),
        "--why".into(),
        "which db".into(),
        "--on".into(),
        "pi".into(),
        "--state-dir".into(),
        dir.to_string_lossy().into_owned(),
    ]);
    assert_eq!(blocked.code, 0, "{blocked:?}");
    let handed = edit(&dir, &["T2", "--on", "saeed"]);
    assert_eq!(handed.code, 0, "{handed:?}");
    assert!(TaskStore::new(&dir).load().expect("reload").tasks()[1]
        .block
        .as_ref()
        .is_some_and(|block| block.on.is_you()));

    let list = |extra: &[&str]| {
        let mut command = vec!["tsk".to_string(), "list".into(), "--desk".into()];
        command.extend(extra.iter().map(|argument| (*argument).to_string()));
        command.extend(["--state-dir".into(), dir.to_string_lossy().into_owned()]);
        cli(command)
    };
    let json = list(&["--group", "assignee", "--json"]);
    assert_eq!(json.code, 0, "{json:?}");
    let rows: Vec<serde_json::Value> = serde_json::from_str(&json.stdout).expect("rows");
    let mine = rows
        .iter()
        .find(|row| row["number"] == 1)
        .expect("T1 listed");
    assert_eq!(mine["group"], "@you", "{}", json.stdout);
    assert_eq!(mine["assignee"], "you");
    assert_eq!(mine["assignee_kind"], "person");
    let asked = rows
        .iter()
        .find(|row| row["number"] == 2)
        .expect("T2 listed");
    assert_eq!(asked["block"]["on"], "you");

    let text = list(&["--group", "assignee"]);
    assert_eq!(text.code, 0, "{text:?}");
    assert!(text.stdout.contains("@saeed"), "{}", text.stdout);
}

/// The field from every flag that sets it, back to the settings, on one task and on several.
#[test]
fn add_and_edit_set_list_and_clear_the_checkout() {
    use tsk_tui::domain::CheckoutMode::{Branch, Worktree};
    let dir = temp_state_dir("checkout");
    let _guard = TempDirGuard(dir.clone());
    let state_dir = dir.to_str().expect("utf-8").to_string();
    let tsk = |args: &[&str]| {
        let mut all = vec!["tsk".to_string()];
        all.extend(args.iter().map(|arg| arg.to_string()));
        all.extend(["--state-dir".to_string(), state_dir.clone()]);
        cli(all)
    };
    let now = || {
        let state = TaskStore::new(&dir).load().expect("load");
        let tasks = state.tasks().iter();
        tasks.map(|task| task.checkout).collect::<Vec<_>>()
    };
    let added = tsk(&["add", "-t", "one", "--desk", "--checkout", "branch"]);
    assert_eq!(added.code, 0, "{added:?}");
    assert_eq!(tsk(&["add", "-t", "two", "--desk"]).code, 0);
    assert_eq!(now(), [Some(Branch), None]);
    // Another place makes it another task.
    assert_eq!(tsk(&["add", "-t", "one", "--desk"]).code, 0);
    assert_eq!(now().len(), 3);

    let edited = tsk(&["edit", "T2", "--checkout=worktree", "--json"]);
    let receipt: serde_json::Value = serde_json::from_str(&edited.stdout).expect("json");
    assert_eq!(receipt["checkout"], "worktree");
    assert_eq!(receipt["updated"], serde_json::json!(["checkout"]));
    let listed = tsk(&["list", "--desk", "--json"]);
    let rows: serde_json::Value = serde_json::from_str(&listed.stdout).expect("json");
    let row = |number: u64| {
        let mut rows = rows.as_array().expect("rows").iter();
        rows.find(|row| row["number"] == number)
            .expect("row")
            .clone()
    };
    assert_eq!(row(1)["checkout"], "branch");
    assert_eq!(row(3).get("checkout"), None, "left to the settings");
    let direct = tsk(&["list", "T1", "--json"]);
    let direct: serde_json::Value = serde_json::from_str(&direct.stdout).expect("json");
    assert_eq!(direct[0]["checkout"], "branch");
    let human = tsk(&["list", "--desk"]).stdout;
    assert!(human.contains("one checkout branch"), "{human}");

    let several = tsk(&["edit", "T1", "T2", "T3", "--checkout", "branch"]);
    assert_eq!(several.code, 0, "{several:?}");
    assert_eq!(now(), [Some(Branch); 3]);
    let mut state = TaskStore::new(&dir).load().expect("load");
    state.undo().expect("one step for all");
    let back: Vec<_> = state.tasks().iter().map(|task| task.checkout).collect();
    assert_eq!(back, [Some(Branch), Some(Worktree), None]);
    assert_eq!(tsk(&["edit", "T1", "--clear-checkout"]).code, 0);
    assert_eq!(now(), [None, Some(Branch), Some(Branch)]);

    for args in [
        &["edit", "T1", "--checkout", "main"][..],
        &["edit", "T1", "--checkout", "branch", "--clear-checkout"],
        &["add", "-t", "x", "--checkout", "branch", "--clear-checkout"],
    ] {
        let refused = tsk(args);
        assert_eq!(refused.code, 2, "{args:?}: {refused:?}");
    }
    assert_eq!(now().len(), 3);
}
