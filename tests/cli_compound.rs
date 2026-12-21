//! Compound and batch writes: `add --step/--after/--status`, plan `@ref`s, `steps
//! check|uncheck`, `checks set n=state`, several tasks on `status|edit|archive|unarchive`,
//! and `status started --reply`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use tsk_tui::cli::{run_with, CliOutput};
use tsk_tui::domain::{DomainState, HumanStatus};
use tsk_tui::store::TaskStore;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct Temp(PathBuf);

impl Temp {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tsk-cli-compound-{label}-{nanos}-{seq}"));
        std::fs::create_dir_all(&dir).expect("create state directory");
        Temp(dir)
    }

    fn run(&self, rest: &[&str]) -> CliOutput {
        self.run_stdin(rest, "")
    }

    fn run_stdin(&self, rest: &[&str], stdin: &str) -> CliOutput {
        let mut args: Vec<String> = std::iter::once("tsk")
            .chain(rest.iter().copied())
            .map(str::to_string)
            .collect();
        // `--state-dir` goes before any `--`, so step and reply text stays literal.
        let at = args
            .iter()
            .position(|arg| arg == "--")
            .unwrap_or(args.len());
        args.insert(at, self.0.to_string_lossy().into_owned());
        args.insert(at, "--state-dir".into());
        run_with(args, std::io::Cursor::new(stdin.as_bytes().to_vec()), false)
    }

    fn ok(&self, rest: &[&str]) -> CliOutput {
        let output = self.run(rest);
        assert_eq!(output.code, 0, "{rest:?}: {}", output.stderr);
        output
    }

    fn json(&self, rest: &[&str]) -> Value {
        serde_json::from_str(&self.ok(rest).stdout).expect("one JSON value")
    }

    /// Add a desk task and return its number.
    fn add(&self, title: &str) -> u64 {
        self.json(&["add", "-t", title, "--desk", "--json"])["number"]
            .as_u64()
            .expect("number")
    }

    fn state(&self) -> DomainState {
        TaskStore::new(&self.0).load().expect("load")
    }

    fn task(&self, number: u64) -> Value {
        let list = self.json(&["list", &format!("T{number}"), "--json"]);
        list[0].clone()
    }

    /// The task numbers `tsk list T12 --json` shows the task running after.
    fn after(&self, number: u64) -> Vec<u64> {
        self.task(number)["after"]
            .as_array()
            .expect("after")
            .iter()
            .map(|entry| entry["task"].as_u64().expect("task number"))
            .collect()
    }

    fn status(&self, number: u64) -> HumanStatus {
        self.state()
            .tasks()
            .iter()
            .find(|task| task.number == Some(number))
            .expect("task")
            .status
    }

    fn bytes(&self) -> Vec<u8> {
        std::fs::read(self.0.join("tsk.json")).expect("read store")
    }

    /// The top of the stored undo stack, as the board's `ctrl+u` reads it.
    fn top_undo(&self) -> Value {
        let document: Value = serde_json::from_slice(&self.bytes()).expect("store JSON");
        document["undo_stack"]
            .as_array()
            .and_then(|stack| stack.last())
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn undo(&self) {
        let store = TaskStore::new(&self.0);
        let mut state = store.load().expect("load");
        state.undo().expect("undo applies");
        store.reload_merge_save(&mut state).expect("save");
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn batch_len(undo: &Value) -> usize {
    undo["batch"]["entries"]
        .as_array()
        .map_or(0, |entries| entries.len())
}

// ----- tsk add --step / --after / --status

#[test]
fn add_creates_steps_prerequisites_and_ready_in_one_call() {
    let temp = Temp::new("add-compound");
    let first = temp.add("Write the schema");
    let receipt = temp.json(&[
        "add",
        "-t",
        "Ship the API",
        "--desk",
        "--step",
        "routes",
        "--step=-handlers",
        "--after",
        &format!("T{first}"),
        "--status",
        "ready",
        "--json",
    ]);
    assert_eq!(receipt["outcome"], "created");
    assert_eq!(receipt["status"], "ready");
    assert_eq!(receipt["after"], serde_json::json!([first]));
    let steps = receipt["steps"].as_array().expect("steps");
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0]["text"], "routes");
    assert_eq!(steps[1]["text"], "-handlers");
    assert_eq!(steps[0]["done"], false);
    assert!(steps[0]["short_id"]
        .as_str()
        .is_some_and(|id| !id.is_empty()));

    let number = receipt["number"].as_u64().expect("number");
    let task = temp.task(number);
    assert_eq!(task["status"], "ready");
    assert_eq!(temp.after(number), vec![first]);
    assert_eq!(task["steps"].as_array().map(Vec::len), Some(2));

    // A plain add keeps its receipt: no status, after, or steps keys.
    let plain = temp.json(&["add", "-t", "Plain", "--desk", "--json"]);
    assert!(
        plain.get("status").is_none()
            && plain.get("after").is_none()
            && plain.get("steps").is_none(),
        "{plain}"
    );
}

#[test]
fn add_refuses_a_status_other_than_open_or_ready_and_bad_prerequisites() {
    let temp = Temp::new("add-refusals");
    let first = temp.add("First");
    let before = temp.bytes();
    for status in ["started", "blocked", "review", "done"] {
        let output = temp.run(&["add", "-t", "x", "--desk", "--status", status]);
        assert_eq!(output.code, 2, "{status}: {}", output.stderr);
        assert!(
            output.stderr.contains("--status takes open or ready"),
            "{}",
            output.stderr
        );
    }
    let output = temp.run(&["add", "-t", "x", "--desk", "--after", "T99"]);
    assert_eq!(output.code, 1, "{}", output.stderr);
    assert!(
        output.stderr.starts_with("tsk add: invalid-after:"),
        "{}",
        output.stderr
    );
    temp.ok(&["status", &format!("T{first}"), "done"]);
    let before_done = temp.bytes();
    let output = temp.run(&["add", "-t", "x", "--desk", "--after", &format!("T{first}")]);
    assert_eq!(
        output.code, 1,
        "a done prerequisite refuses: {}",
        output.stderr
    );
    assert_eq!(temp.bytes(), before_done, "nothing saved");
    let output = temp.run(&["add", "-t", "x", "--desk", "--step", " "]);
    assert_eq!(output.code, 1);
    assert!(
        output.stderr.starts_with("tsk add: empty-step-text"),
        "{}",
        output.stderr
    );
    assert_ne!(before, temp.bytes(), "the done saved");
}

// ----- JSON plans with @refs

#[test]
fn a_plan_wires_its_own_items_by_ref_in_any_order() {
    let temp = Temp::new("plan-refs");
    let outside = temp.add("Outside prerequisite");
    let plan = serde_json::json!([
        {"title": "Deploy", "ref": "deploy", "after": ["@api", format!("T{outside}")], "project": null},
        {"title": "Schema", "ref": "schema", "project": null, "steps": ["tables", "indexes"]},
        {"title": "API", "ref": "api", "after": ["@schema"], "status": "ready", "project": null},
    ]);
    let output = temp.run_stdin(&["add"], &plan.to_string());
    assert_eq!(output.code, 0, "{}", output.stdout);
    let result: Value = serde_json::from_str(&output.stdout).expect("plan result");
    let created = result["created"].as_array().expect("created");
    assert_eq!(created.len(), 3);
    let number = |plan_ref: &str| {
        created
            .iter()
            .find(|entry| entry["ref"] == plan_ref)
            .and_then(|entry| entry["number"].as_u64())
            .expect("ref reported with its number")
    };
    assert_eq!(created[0]["i"], 0, "reported in item order");
    let (deploy, schema, api) = (number("deploy"), number("schema"), number("api"));
    assert_eq!(temp.after(api), vec![schema]);
    assert_eq!(temp.task(api)["status"], "ready");
    assert_eq!(temp.after(deploy), vec![api, outside]);
    assert_eq!(temp.task(schema)["steps"].as_array().map(Vec::len), Some(2));
}

#[test]
fn a_plan_resent_after_its_first_item_is_done_matches_its_items_and_adds_the_new_one() {
    let temp = Temp::new("plan-resend");
    let plan = serde_json::json!([
        {"title": "Schema", "ref": "a", "project": null},
        {"title": "API", "ref": "b", "after": ["@a"], "project": null},
    ]);
    let first: Value =
        serde_json::from_str(&temp.run_stdin(&["add"], &plan.to_string()).stdout).expect("plan");
    let a = first["created"][0]["number"].as_u64().expect("a");
    let b = first["created"][1]["number"].as_u64().expect("b");
    temp.ok(&["status", &format!("T{a}"), "done"]);

    let resent = serde_json::json!([
        {"title": "Schema", "ref": "a", "project": null},
        {"title": "API", "ref": "b", "after": ["@a"], "project": null},
        {"title": "Deploy", "ref": "c", "after": ["@b"], "project": null},
    ]);
    let output = temp.run_stdin(&["add"], &resent.to_string());
    assert_eq!(output.code, 0, "{}", output.stdout);
    let result: Value = serde_json::from_str(&output.stdout).expect("plan result");
    let existing: Vec<u64> = result["existing"]
        .as_array()
        .expect("existing")
        .iter()
        .filter_map(|entry| entry["number"].as_u64())
        .collect();
    assert_eq!(existing, vec![a, b]);
    let created = result["created"].as_array().expect("created");
    assert_eq!(created.len(), 1, "{result}");
    assert_eq!(created[0]["ref"], "c");
    let c = created[0]["number"].as_u64().expect("c");
    assert_eq!(temp.after(c), vec![b]);
}

#[test]
fn a_plan_refuses_unknown_self_looping_failed_and_shared_refs_per_item() {
    let temp = Temp::new("plan-ref-refusals");
    let plan = serde_json::json!([
        {"title": "Unknown", "after": ["@nope"], "project": null},
        {"title": "Self", "ref": "self", "after": ["@self"], "project": null},
        {"title": "Ping", "ref": "ping", "after": ["@pong"], "project": null},
        {"title": "Pong", "ref": "pong", "after": ["@ping"], "project": null},
        {"title": "Bad", "ref": "bad", "status": "started", "project": null},
        {"title": "After bad", "ref": "after-bad", "after": ["@bad"], "project": null},
        {"title": "After after bad", "after": ["@after-bad"], "project": null},
        {"title": "Twin one", "ref": "twin", "project": null},
        {"title": "Twin two", "ref": "twin", "project": null},
        {"title": "Bad name", "ref": "no spaces", "project": null},
        {"title": "Fine", "ref": "fine", "project": null},
        {"title": "After fine", "after": ["@fine"], "project": null},
    ]);
    let output = temp.run_stdin(&["add"], &plan.to_string());
    assert_eq!(output.code, 1, "a plan with failures exits 1");
    let result: Value = serde_json::from_str(&output.stdout).expect("plan result");
    let failed = result["failed"].as_array().expect("failed");
    let code = |i: u64| {
        failed
            .iter()
            .find(|failure| failure["i"] == i)
            .map(|failure| failure["code"].as_str().expect("code").to_string())
    };
    assert_eq!(code(0).as_deref(), Some("invalid-after"));
    assert_eq!(code(1).as_deref(), Some("invalid-after"));
    assert_eq!(code(2).as_deref(), Some("invalid-after"));
    assert_eq!(code(3).as_deref(), Some("invalid-after"));
    assert_eq!(code(4).as_deref(), Some("invalid-item"));
    assert_eq!(
        code(5).as_deref(),
        Some("invalid-after"),
        "a failed ref fails its dependants"
    );
    assert_eq!(code(6).as_deref(), Some("invalid-after"), "and theirs");
    assert_eq!(code(7).as_deref(), Some("invalid-ref"));
    assert_eq!(code(8).as_deref(), Some("invalid-ref"));
    assert_eq!(code(9).as_deref(), Some("invalid-ref"));
    let created = result["created"].as_array().expect("created");
    assert_eq!(created.len(), 2, "{created:?}");
    let fine = created[0]["number"].as_u64().expect("fine");
    let after_fine = created[1]["number"].as_u64().expect("after fine");
    assert_eq!(temp.after(after_fine), vec![fine]);
}

// ----- tsk steps check / uncheck

#[test]
fn steps_check_and_uncheck_are_idempotent_and_all_or_nothing() {
    let temp = Temp::new("steps-check");
    let receipt = temp.json(&[
        "add", "-t", "Steps", "--desk", "--step", "one", "--step", "two", "--step", "three",
        "--json",
    ]);
    let number = receipt["number"].as_u64().expect("number");
    let task = format!("T{number}");
    let ids: Vec<String> = receipt["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .map(|step| step["short_id"].as_str().expect("short id").to_string())
        .collect();

    let checked = temp.json(&["steps", &task, "check", &ids[0], &ids[2], "--json"]);
    assert_eq!(checked["action"], "check");
    assert_eq!(checked["steps"].as_array().map(Vec::len), Some(2));
    assert_eq!(checked["steps_done"], 2);
    assert_eq!(checked["steps_total"], 3);

    let before = temp.bytes();
    let again = temp.ok(&["steps", &task, "check", &ids[0], &ids[2]]);
    assert_eq!(
        again.stdout,
        "checked ".to_string() + &ids[0] + " [x] one\nchecked " + &ids[2] + " [x] three\n"
    );
    assert_eq!(temp.bytes(), before, "a repeat changes nothing");

    let refused = temp.run(&["steps", &task, "uncheck", &ids[0], "zzzz"]);
    assert_eq!(refused.code, 1);
    assert!(
        refused.stderr.starts_with("tsk steps: unknown-step"),
        "{}",
        refused.stderr
    );
    assert_eq!(temp.bytes(), before, "one bad id changes nothing");

    let unchecked = temp.json(&["steps", &task, "uncheck", &ids[0], &ids[1], "--json"]);
    assert_eq!(unchecked["action"], "uncheck");
    assert_eq!(unchecked["steps_done"], 1);
}

// ----- tsk checks set n=state

#[test]
fn checks_set_takes_several_pairs_atomically_and_keeps_the_single_form() {
    let temp = Temp::new("checks-many");
    let number = temp.add("Review me");
    let task = format!("T{number}");
    temp.ok(&[
        "status", &task, "review", "--done", "built it", "--check", "A works", "--check",
        "B works", "--check", "C works",
    ]);
    let receipt = temp.json(&["checks", &task, "set", "1=passed", "3=failed", "--json"]);
    assert_eq!(
        receipt["set"],
        serde_json::json!([{"check": 1, "state": "passed"}, {"check": 3, "state": "failed"}])
    );
    assert_eq!(receipt["checks"][1]["state"], "open");
    assert_eq!(receipt["checks"][2]["state"], "failed");

    let before = temp.bytes();
    let refused = temp.run(&["checks", &task, "set", "2=passed", "9=passed"]);
    assert_eq!(refused.code, 1);
    assert!(
        refused.stderr.starts_with("tsk checks: unknown-check"),
        "{}",
        refused.stderr
    );
    assert_eq!(temp.bytes(), before, "one bad position changes nothing");

    let usage = temp.run(&["checks", &task, "set", "2=passed", "2=failed"]);
    assert_eq!(usage.code, 2, "{}", usage.stderr);

    let single = temp.ok(&["checks", &task, "set", "2", "passed"]);
    assert_eq!(
        single.stdout, "check 2 passed: B works\n",
        "single form unchanged"
    );
}

// ----- several tasks on status / edit / archive

#[test]
fn status_on_several_tasks_is_one_save_and_one_undo() {
    let temp = Temp::new("status-many");
    let first = temp.add("First");
    let second = temp.add("Second");
    let third = temp.add("Third");
    let (a, b) = (format!("T{first}"), format!("T{second}"));

    let output = temp.ok(&["status", &a, &b, &a, "ready"]);
    assert_eq!(
        output.stdout,
        format!("status T{first} ready First\nstatus T{second} ready Second\n"),
        "one row per task, a repeat once"
    );
    assert_eq!(batch_len(&temp.top_undo()), 2, "{}", temp.top_undo());
    temp.undo();
    assert_eq!(temp.status(first), HumanStatus::Open);
    assert_eq!(temp.status(second), HumanStatus::Open);

    let receipts = temp.json(&["status", &a, &b, "blocked", "--json"]);
    assert_eq!(
        receipts,
        serde_json::json!([
            {"number": first, "status": "blocked", "previous": "open"},
            {"number": second, "status": "blocked", "previous": "open"},
        ])
    );

    // An unknown task refuses the whole set before any change.
    let before = temp.bytes();
    let refused = temp.run(&["status", &a, "T99", "open"]);
    assert_eq!(refused.code, 1);
    assert!(
        refused.stderr.starts_with("tsk status: unknown-task: T99"),
        "{}",
        refused.stderr
    );
    assert_eq!(temp.bytes(), before);

    // Flags that act on one task refuse with several.
    for flags in [
        &["done", "--clean"][..],
        &["done", "--merge"][..],
        &["started", "--again"][..],
        &["blocked", "--why", "x"][..],
    ] {
        let mut args = vec!["status", &a, &b];
        args.extend_from_slice(flags);
        let usage = temp.run(&args);
        assert_eq!(usage.code, 2, "{flags:?}: {}", usage.stderr);
    }

    // A single task's output is unchanged.
    let single = temp.ok(&["status", &format!("T{third}"), "ready"]);
    assert_eq!(single.stdout, format!("status T{third} ready Third\n"));
    let single = temp.ok(&["status", &format!("T{third}"), "open", "--json"]);
    assert_eq!(
        single.stdout,
        format!("{{\"number\":{third},\"previous\":\"ready\",\"status\":\"open\"}}\n")
    );
}

#[test]
fn edit_on_several_tasks_sets_assignee_and_after_as_one_undo() {
    let temp = Temp::new("edit-many");
    let first = temp.add("First");
    let second = temp.add("Second");
    let prerequisite = temp.add("Prerequisite");
    let (a, b) = (format!("T{first}"), format!("T{second}"));
    let receipts = temp.json(&[
        "edit",
        &a,
        &b,
        "--assignee",
        "sam",
        "--after",
        &format!("T{prerequisite}"),
        "--json",
    ]);
    let receipts = receipts.as_array().expect("one receipt per task");
    assert_eq!(receipts.len(), 2);
    assert_eq!(receipts[1]["number"], second);
    assert_eq!(receipts[1]["assignee"], "sam");
    assert_eq!(receipts[1]["after"], serde_json::json!([prerequisite]));
    assert_eq!(batch_len(&temp.top_undo()), 4, "two fields on two tasks");
    temp.undo();
    for number in [first, second] {
        let task = temp.task(number);
        assert!(task["assignee"].is_null(), "{task}");
        assert_eq!(temp.after(number), Vec::<u64>::new(), "{task}");
    }

    let usage = temp.run(&["edit", &a, &b, "--thread", "auth"]);
    assert_eq!(usage.code, 2);
    assert!(
        usage.stderr.contains("--thread takes one task"),
        "{}",
        usage.stderr
    );

    let before = temp.bytes();
    let refused = temp.run(&["edit", &a, &b, "--after", &a]);
    assert_eq!(refused.code, 1, "{}", refused.stderr);
    assert!(
        refused.stderr.contains("invalid-after"),
        "{}",
        refused.stderr
    );
    assert_eq!(temp.bytes(), before, "nothing saved");

    let single = temp.ok(&["edit", &a, "--assignee", "sam"]);
    assert_eq!(
        single.stdout,
        format!("edited T{first} First\nassigned T{first} to @sam (not an agent profile)\n")
    );
}

#[test]
fn archive_and_unarchive_on_several_tasks_are_one_undo() {
    let temp = Temp::new("archive-many");
    let first = temp.add("First");
    let second = temp.add("Second");
    let (a, b) = (format!("T{first}"), format!("T{second}"));
    temp.ok(&["archive", &b]);
    let receipts = temp.json(&["archive", &a, &b, "--json"]);
    assert_eq!(
        receipts,
        serde_json::json!([
            {"number": first, "archived": true},
            {"number": second, "archived": true},
        ]),
        "an already archived task stays archived"
    );
    assert_eq!(batch_len(&temp.top_undo()), 1, "only the task that changed");
    let output = temp.ok(&["unarchive", &a, &b]);
    assert_eq!(
        output.stdout,
        format!("unarchived T{first} First\nunarchived T{second} Second\n")
    );
    assert_eq!(batch_len(&temp.top_undo()), 2);
    temp.undo();
    let state = temp.state();
    assert!(state.tasks().iter().all(|task| task.archived));
}

// ----- tsk status started --reply

#[test]
fn status_started_reply_answers_the_block_and_starts_in_one_save() {
    let temp = Temp::new("reply-start");
    let number = temp.add("Blocked task");
    let task = format!("T{number}");
    temp.ok(&["status", &task, "blocked", "--why", "which endpoint?"]);
    let receipt = temp.json(&["status", &task, "started", "--reply", "use v2", "--json"]);
    assert_eq!(receipt["status"], "started");
    assert_eq!(receipt["previous"], "blocked");
    assert_eq!(receipt["reply"]["kind"], "block");
    let state = temp.state();
    let stored = state
        .tasks()
        .iter()
        .find(|task| task.number == Some(number))
        .expect("task");
    assert_eq!(stored.status, HumanStatus::Started);
    let record = stored.past_blocks.last().expect("the closed block");
    assert!(record.replies.iter().any(|reply| reply.text == "use v2"));

    let human = temp.add("Review task");
    let review = format!("T{human}");
    temp.ok(&[
        "status", &review, "review", "--done", "built", "--check", "works",
    ]);
    let output = temp.ok(&[
        "status",
        &review,
        "started",
        "--reply",
        "fix the edge case",
        "--send",
    ]);
    assert_eq!(
        output.stdout,
        format!(
            "replied T{human} as you Review task\nstatus T{human} started Review task\nnot sent: the task has no agent assignee\n"
        )
    );

    let open = temp.add("Open task");
    let before = temp.bytes();
    let refused = temp.run(&["status", &format!("T{open}"), "started", "--reply", "hi"]);
    assert_eq!(refused.code, 1);
    assert!(
        refused.stderr.starts_with("tsk status: not-blocked"),
        "{}",
        refused.stderr
    );
    assert_eq!(temp.bytes(), before, "nothing saved");

    for args in [
        &["status", "T1", "ready", "--reply", "hi"][..],
        &["status", "T1", "started", "--send"][..],
        &["status", "T1", "T2", "started", "--reply", "hi"][..],
    ] {
        let usage = temp.run(args);
        assert_eq!(usage.code, 2, "{args:?}: {}", usage.stderr);
    }
}
