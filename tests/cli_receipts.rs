//! `--json` receipts on the writing verbs: one JSON line that says what changed, so a caller
//! needs no `tsk list` read after an exit-0 write.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};
use tsk_tui::cli::{run_with, CliOutput};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn state() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tsk-receipts-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("create state dir");
    dir
}

fn tsk(dir: &Path, args: &[&str]) -> CliOutput {
    let mut argv = vec!["tsk".to_string()];
    argv.extend(args.iter().map(|arg| arg.to_string()));
    argv.push("--state-dir".into());
    argv.push(dir.to_string_lossy().into_owned());
    run_with(argv, Cursor::new(Vec::<u8>::new()), true)
}

/// Run a write that must succeed and print exactly one JSON line.
fn receipt(dir: &Path, args: &[&str]) -> Value {
    let output = tsk(dir, args);
    assert_eq!(output.code, 0, "{args:?}: {output:?}");
    assert_eq!(
        output.stdout.lines().count(),
        1,
        "{args:?}: {}",
        output.stdout
    );
    serde_json::from_str(&output.stdout).unwrap_or_else(|error| panic!("{args:?}: {error}"))
}

fn desk_task(dir: &Path, title: &str) {
    assert_eq!(tsk(dir, &["add", "-t", title, "--desk"]).code, 0);
}

#[test]
fn status_receipts_name_the_change_and_what_it_released() {
    let dir = state();
    desk_task(&dir, "First");
    desk_task(&dir, "Second");
    assert_eq!(tsk(&dir, &["edit", "T2", "--after", "1"]).code, 0);
    assert_eq!(tsk(&dir, &["status", "T2", "ready"]).code, 0);
    assert_eq!(
        receipt(
            &dir,
            &["status", "T1", "blocked", "--why", "Which?", "--json"]
        ),
        json!({"number": 1, "status": "blocked", "previous": "open"})
    );
    assert_eq!(
        receipt(&dir, &["status", "T1", "started", "--json"]),
        json!({"number": 1, "status": "started", "previous": "blocked"})
    );
    // The done starts T2, which ran after T1; nothing was dispatched, so `--clean` is null.
    assert_eq!(
        receipt(&dir, &["status", "T1", "done", "--clean", "--json"]),
        json!({"number": 1, "status": "done", "previous": "started", "released": [2], "clean": null})
    );
    assert_eq!(
        receipt(&dir, &["status", "T1", "open", "--json", "--compact"]),
        json!({"number": 1, "status": "open", "previous": "done"})
    );
    let human = tsk(&dir, &["status", "T1", "ready"]);
    assert_eq!(human.stdout, "status T1 ready First\n");
}

#[test]
fn edit_receipts_list_the_set_fields_and_their_values() {
    let dir = state();
    desk_task(&dir, "Draft");
    desk_task(&dir, "Other");
    assert_eq!(
        receipt(
            &dir,
            &[
                "edit",
                "T2",
                "--title",
                "Final",
                "--thread",
                "release",
                "--after",
                "1",
                "--notes",
                "long text",
                "--json",
            ]
        ),
        json!({
            "number": 2,
            "updated": ["title", "notes", "thread", "after"],
            "title": "Final",
            "status": "open",
            "thread": "release",
            "after": [1],
        })
    );
    assert_eq!(
        receipt(
            &dir,
            &["edit", "T2", "--clear-thread", "--json", "--compact"]
        ),
        json!({"number": 2, "updated": ["thread"], "title": "Final", "status": "open"})
    );
}

#[test]
fn steps_and_checks_receipts_carry_the_counts_after_the_change() {
    let dir = state();
    desk_task(&dir, "Ship");
    let added = receipt(&dir, &["steps", "T1", "add", "Write tests", "--json"]);
    assert_eq!(added["action"], "add");
    assert_eq!(added["step"]["text"], "Write tests");
    assert_eq!(added["step"]["done"], false);
    assert_eq!(
        (added["steps_done"].clone(), added["steps_total"].clone()),
        (json!(0), json!(1))
    );
    // The second add's short id is unique among both steps; the first one's may not be.
    let second = receipt(&dir, &["steps", "T1", "add", "Write docs", "--json"]);
    let short_id = second["step"]["short_id"]
        .as_str()
        .expect("short id")
        .to_string();
    let toggled = receipt(&dir, &["steps", "T1", "toggle", &short_id, "--json"]);
    assert_eq!(toggled["action"], "toggle");
    assert_eq!(toggled["step"]["done"], true);
    assert_eq!(
        (
            toggled["steps_done"].clone(),
            toggled["steps_total"].clone()
        ),
        (json!(1), json!(2))
    );
    let removed = receipt(&dir, &["steps", "T1", "remove", &short_id, "--json"]);
    assert_eq!(removed["action"], "remove");
    assert!(removed["step"].get("done").is_none());
    assert_eq!(
        (
            removed["steps_done"].clone(),
            removed["steps_total"].clone()
        ),
        (json!(0), json!(1))
    );

    assert_eq!(
        tsk(
            &dir,
            &["status", "T1", "review", "--check", "tests", "--check", "docs"]
        )
        .code,
        0
    );
    assert_eq!(
        receipt(&dir, &["checks", "T1", "set", "2", "failed", "--json"]),
        json!({
            "number": 1,
            "check": 2,
            "state": "failed",
            "checks": [
                {"index": 1, "text": "tests", "state": "open"},
                {"index": 2, "text": "docs", "state": "failed"},
            ],
        })
    );
}

#[test]
fn reply_and_archive_receipts() {
    let dir = state();
    desk_task(&dir, "Pick a database");
    assert_eq!(
        tsk(&dir, &["status", "T1", "blocked", "--why", "Which?"]).code,
        0
    );
    assert_eq!(
        receipt(&dir, &["reply", "T1", "Postgres", "--json"]),
        json!({"number": 1, "kind": "block", "by": "you"})
    );
    assert_eq!(
        receipt(&dir, &["archive", "T1", "--json"]),
        json!({"number": 1, "archived": true})
    );
    assert_eq!(
        receipt(&dir, &["unarchive", "T1", "--json", "--compact"]),
        json!({"number": 1, "archived": false})
    );
}

#[test]
fn add_compact_leaves_out_null_fields() {
    let dir = state();
    let full = receipt(&dir, &["add", "-t", "Plain", "--desk", "--json"]);
    assert!(full["project"].is_null());
    let compact = receipt(
        &dir,
        &["add", "-t", "Plainer", "--desk", "--json", "--compact"],
    );
    let object = compact.as_object().expect("object");
    assert!(object.values().all(|value| !value.is_null()), "{compact}");
    assert_eq!(compact["outcome"], "created");
    assert_eq!(compact["number"], 2);
}

#[test]
fn compact_without_json_is_a_usage_error_on_every_writing_verb() {
    let dir = state();
    desk_task(&dir, "Task");
    for args in [
        &["add", "-t", "x", "--desk", "--compact"][..],
        &["status", "T1", "ready", "--compact"],
        &["edit", "T1", "--title", "y", "--compact"],
        &["steps", "T1", "add", "s", "--compact"],
        &["checks", "T1", "set", "1", "passed", "--compact"],
        &["artifacts", "T1", "add", "https://a.dev", "--compact"],
        &["artifacts", "T1", "--compact"],
        &["reply", "T1", "hi", "--compact"],
        &["archive", "T1", "--compact"],
        &["unarchive", "T1", "--compact"],
        &["dispatch", "T1", "--compact"],
        &["dispatch", "T1", "--show-prompt", "--json"],
        &["clean", "T1", "--compact"],
    ] {
        let output = tsk(&dir, args);
        assert_eq!(output.code, 2, "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
    // Nothing above persisted.
    let listed = tsk(
        &dir,
        &["list", "--desk", "--json", "--fields", "title,status"],
    );
    assert_eq!(
        listed.stdout,
        "[{\"status\":\"open\",\"title\":\"Task\"}]\n"
    );
}
