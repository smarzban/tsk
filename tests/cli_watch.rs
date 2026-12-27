//! `tsk watch --once`: a baseline, then one event for the first change to a matching task,
//! or a timeout heartbeat. Waits use a 10 ms check and short timeouts so the suite stays fast.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tsk_tui::cli::context::InvocationContext;
use tsk_tui::cli::watch::{self, ChangeKind, WatchEvent, Watcher};
use tsk_tui::cli::{run_with, CliOutput};
use tsk_tui::domain::TaskName;

static SEQ: AtomicU64 = AtomicU64::new(0);

fn state_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tsk-watch-{}-{}",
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

/// A desk with T1 `Alpha` and T2 `Beta`, both open.
fn desk() -> PathBuf {
    let dir = state_dir();
    for title in ["Alpha", "Beta"] {
        assert_eq!(tsk(&dir, &["add", "-t", title, "--desk"]).code, 0);
    }
    dir
}

fn ok(dir: &Path, args: &[&str]) {
    let output = tsk(dir, args);
    assert_eq!(output.code, 0, "{args:?}: {output:?}");
}

/// A watch on `dir` with its baseline taken: `watch --once`, a 10 ms check, `args`.
fn watcher(dir: &Path, args: &[&str]) -> Watcher {
    let mut argv: Vec<String> = ["tsk", "watch", "--once", "--interval-ms", "10"]
        .iter()
        .map(|arg| arg.to_string())
        .collect();
    argv.extend(args.iter().map(|arg| arg.to_string()));
    argv.push("--state-dir".into());
    argv.push(dir.to_string_lossy().into_owned());
    Watcher::start(
        watch::parse(&argv).expect("parse watch"),
        &InvocationContext::from_process(),
    )
    .expect("start watch")
}

/// `(kind, number, status)` for each task in a changed event.
fn changed(event: WatchEvent) -> Vec<(ChangeKind, u64, String)> {
    let WatchEvent::Changed(changes) = event else {
        panic!("expected a change, got {event:?}");
    };
    changes
        .into_iter()
        .map(|change| {
            let status = change.row["status"].as_str().expect("status").to_string();
            let TaskName::Number(number) = change.number else {
                panic!("{:?} has no number", change.number);
            };
            (change.kind, number, status)
        })
        .collect()
}

#[test]
fn a_change_to_a_matching_task_is_changed() {
    let dir = desk();
    let watch = watcher(&dir, &["--desk", "--timeout", "5"]);
    ok(&dir, &["status", "T1", "started"]);
    assert_eq!(
        changed(watch.wait().expect("wait")),
        [(ChangeKind::Changed, 1, "started".into())]
    );
}

#[test]
fn a_task_entering_the_filter_is_added_and_one_leaving_is_removed() {
    let dir = desk();
    let watch = watcher(&dir, &["--desk", "--status", "review", "--timeout", "5"]);
    ok(&dir, &["status", "T1", "review", "--done", "built"]);
    assert_eq!(
        changed(watch.wait().expect("wait")),
        [(ChangeKind::Added, 1, "review".into())]
    );

    let watch = watcher(&dir, &["--desk", "--status", "review", "--timeout", "5"]);
    ok(&dir, &["status", "T1", "done"]);
    // A task that left the set reads as it is now.
    assert_eq!(
        changed(watch.wait().expect("wait")),
        [(ChangeKind::Removed, 1, "done".into())]
    );
}

#[test]
fn a_new_task_in_scope_is_added() {
    let dir = desk();
    let watch = watcher(&dir, &["--desk", "--timeout", "5"]);
    ok(&dir, &["add", "-t", "Gamma", "--desk"]);
    assert_eq!(
        changed(watch.wait().expect("wait")),
        [(ChangeKind::Added, 3, "open".into())]
    );
}

#[test]
fn an_edit_outside_the_filter_keeps_waiting_and_the_next_match_ends_it() {
    let dir = desk();
    let watch = watcher(&dir, &["--desk", "--status", "started", "--timeout", "5"]);
    let waiting = std::thread::spawn(move || {
        let event = watch.wait();
        (event, Instant::now())
    });
    ok(&dir, &["edit", "T2", "--title", "Beta renamed"]);
    // Several checks see the unrelated save and keep waiting.
    std::thread::sleep(Duration::from_millis(80));
    assert!(!waiting.is_finished(), "an unrelated edit ended the watch");
    ok(&dir, &["status", "T1", "started"]);
    let saved = Instant::now();
    let (event, woke) = waiting.join().expect("watch thread");
    assert_eq!(
        changed(event.expect("wait")),
        [(ChangeKind::Added, 1, "started".into())]
    );
    // Well under a second at a 10 ms check, with headroom for a loaded test machine.
    let latency = woke.saturating_duration_since(saved);
    assert!(latency < Duration::from_secs(1), "woke after {latency:?}");
}

#[test]
fn task_operands_watch_only_those_tasks() {
    let dir = desk();
    let watch = watcher(&dir, &["T2", "--timeout", "5"]);
    ok(&dir, &["status", "T1", "started"]);
    ok(&dir, &["edit", "T2", "--title", "Beta two"]);
    assert_eq!(
        changed(watch.wait().expect("wait")),
        [(ChangeKind::Changed, 2, "open".into())]
    );
}

#[test]
fn a_prerequisite_going_done_changes_the_waiting_task_row() {
    let dir = desk();
    ok(&dir, &["edit", "T2", "--after", "T1"]);
    let watch = watcher(&dir, &["T2", "--timeout", "5"]);
    ok(&dir, &["status", "T1", "done"]);
    assert_eq!(
        changed(watch.wait().expect("wait")),
        [(ChangeKind::Changed, 2, "open".into())]
    );
}

#[test]
fn nothing_matching_changing_times_out_with_exit_0() {
    let dir = desk();
    let watch = watcher(&dir, &["--desk", "--status", "review", "--timeout", "1"]);
    ok(&dir, &["edit", "T2", "--title", "Beta renamed"]);
    let started = Instant::now();
    assert_eq!(watch.wait().expect("wait"), WatchEvent::Timeout);
    assert!(started.elapsed() < Duration::from_secs(3));

    let json = tsk(&dir, &["watch", "--once", "--json", "--timeout", "0"]);
    assert_eq!(json.code, 0, "{json:?}");
    assert_eq!(json.stdout, "{\"event\":\"timeout\"}\n");
    assert!(json.stderr.is_empty());
    let text = tsk(&dir, &["watch", "--once", "--desk", "--timeout", "0"]);
    assert_eq!((text.code, text.stdout.as_str()), (0, "timeout\n"));
}

#[test]
fn the_default_timeout_is_four_minutes() {
    let args: Vec<String> = ["tsk", "watch", "--once"].map(String::from).to_vec();
    let input = watch::parse(&args).expect("parse");
    assert_eq!(input.timeout, Duration::from_secs(240));
    assert_eq!(input.interval, None);
}

#[test]
fn immediate_prints_tasks_that_already_match() {
    let dir = desk();
    ok(&dir, &["status", "T2", "review", "--done", "built"]);
    let output = tsk(
        &dir,
        &[
            "watch",
            "--once",
            "--json",
            "--compact",
            "--desk",
            "--needs-you",
            "--immediate",
        ],
    );
    assert_eq!(output.code, 0, "{output:?}");
    let value: serde_json::Value = serde_json::from_str(&output.stdout).expect("JSON");
    assert_eq!(value["event"], "matched");
    let tasks = value["tasks"].as_array().expect("tasks");
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["number"], 2);
    assert_eq!(tasks[0]["change"], "matched");
    assert_eq!(tasks[0]["review"]["done"], "built");
    assert!(tasks[0].get("id").is_none(), "--compact drops the id");

    // Nothing matching: --immediate waits like any watch.
    let none = tsk(
        &dir,
        &[
            "watch",
            "--once",
            "--json",
            "--desk",
            "--in-motion",
            "--immediate",
            "--timeout",
            "0",
        ],
    );
    assert_eq!(none.stdout, "{\"event\":\"timeout\"}\n");
}

#[test]
fn json_events_carry_list_rows_and_fields_keep_change() {
    let dir = desk();
    let output = tsk(
        &dir,
        &[
            "watch",
            "--once",
            "--json",
            "--desk",
            "--immediate",
            "--fields",
            "number,status",
        ],
    );
    assert_eq!(output.code, 0, "{output:?}");
    assert_eq!(
        output.stdout,
        "{\"event\":\"matched\",\"tasks\":[{\"change\":\"matched\",\"number\":1,\"status\":\"open\"},{\"change\":\"matched\",\"number\":2,\"status\":\"open\"}]}\n"
    );
    let text = tsk(&dir, &["watch", "--once", "--desk", "--immediate"]);
    assert_eq!(text.stdout, "matched T1 open Alpha\nmatched T2 open Beta\n");

    // The full row is the row `tsk list --json` prints.
    let full = tsk(
        &dir,
        &["watch", "--once", "--json", "--desk", "--immediate"],
    );
    let event: serde_json::Value = serde_json::from_str(&full.stdout).expect("JSON");
    let list: serde_json::Value =
        serde_json::from_str(&tsk(&dir, &["list", "--desk", "--json"]).stdout).expect("JSON");
    let mut row = event["tasks"][0].clone();
    row.as_object_mut().expect("row").remove("change");
    let listed = list
        .as_array()
        .expect("rows")
        .iter()
        .find(|listed| listed["number"] == 1)
        .expect("T1 listed");
    assert_eq!(&row, listed);
}

#[test]
fn watch_refuses_bad_input_before_waiting() {
    let dir = desk();
    for (args, reason) in [
        (&["watch", "--json"][..], "--once is required"),
        (
            &["watch", "--once", "--count"],
            "watch does not take --count",
        ),
        (
            &["watch", "--once", "--format", "tsv"],
            "watch does not take --format",
        ),
        (
            &["watch", "--once", "--since=1h"],
            "watch does not take --since",
        ),
        (
            &["watch", "--once", "--timeout", "3601"],
            "invalid --timeout 3601",
        ),
        (
            &["watch", "--once", "--timeout", "soon"],
            "invalid --timeout soon",
        ),
        (
            &["watch", "--once", "--interval-ms", "0"],
            "invalid --interval-ms 0",
        ),
        (
            &["watch", "--once", "--timeout", "1", "--timeout", "2"],
            "--timeout given more than once",
        ),
        (
            &["watch", "--once", "T1", "--immediate"],
            "--immediate with a task operand needs --status",
        ),
        (
            &["watch", "--once", "--json", "--fields", "number,bogus"],
            "unknown --fields bogus",
        ),
        (&["watch", "--once", "--compact"], "--compact needs --json"),
        (
            &["watch", "--once", "--bogus"],
            "unknown watch argument --bogus",
        ),
    ] {
        let started = Instant::now();
        let output = tsk(&dir, args);
        assert_eq!(output.code, 2, "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(
            output.stderr.starts_with("tsk watch: ") && output.stderr.contains(reason),
            "{args:?}: {}",
            output.stderr
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{args:?} waited"
        );
    }
}

/// The command is fine and the task is not there: the refusal every other verb gives.
#[test]
fn watch_refuses_an_unknown_task_with_its_code() {
    let dir = desk();
    let output = tsk(&dir, &["watch", "--once", "T1", "T9", "--json"]);
    assert_eq!(output.code, 1);
    assert!(output.stdout.is_empty());
    assert_eq!(
        output.stderr,
        "tsk watch: unknown-task: T9 is not on the board\n"
    );
}

#[test]
fn watch_help_is_listed_and_dash_h_matches() {
    let help = |args: &[&str]| run_with(args.to_vec(), Cursor::new(Vec::<u8>::new()), true);
    let long = help(&["tsk", "watch", "--help"]);
    assert_eq!(long.code, 0);
    assert_eq!(long, help(&["tsk", "watch", "-h"]));
    assert_eq!(long, help(&["tsk", "help", "watch"]));
    assert!(long.stdout.contains("--timeout <secs>") && long.stdout.contains("(240)"));
    assert!(tsk_tui::cli::presenter::top_level_help().contains("  watch    "));
}

/// The numbers an `--immediate --json` watch prints, or none on a timeout.
fn immediate_numbers(dir: &Path, args: &[&str]) -> Vec<u64> {
    let mut argv = vec![
        "watch",
        "--once",
        "--json",
        "--immediate",
        "--timeout",
        "0",
        "--fields",
        "number",
    ];
    argv.extend_from_slice(args);
    let output = tsk(dir, &argv);
    assert_eq!(output.code, 0, "{args:?}: {output:?}");
    let value: serde_json::Value = serde_json::from_str(&output.stdout).expect("JSON");
    value["tasks"]
        .as_array()
        .map(|tasks| {
            tasks
                .iter()
                .map(|task| task["number"].as_u64().expect("number"))
                .collect()
        })
        .unwrap_or_default()
}

/// A rerun after a timeout must still see a task that reached the state it waits for in
/// between: with a filter, the operand form takes `--immediate`.
#[test]
fn a_task_operand_with_a_filter_reports_a_state_reached_before_the_watch() {
    let dir = desk();
    ok(&dir, &["status", "T1", "review", "--done", "built"]);
    let without = tsk(&dir, &["watch", "--once", "T1", "--timeout", "0"]);
    assert_eq!(without.stdout, "timeout\n");
    assert_eq!(
        immediate_numbers(&dir, &["T1", "--status", "blocked,review"]),
        [1]
    );
    assert!(immediate_numbers(&dir, &["T2", "--status", "blocked,review"]).is_empty());

    // Without --immediate the filter makes the operand's arrival an `added`.
    let watch = watcher(
        &dir,
        &["T2", "--status", "blocked,review", "--timeout", "5"],
    );
    ok(&dir, &["status", "T2", "blocked", "--why", "which way?"]);
    assert_eq!(
        changed(watch.wait().expect("wait")),
        [(ChangeKind::Added, 2, "blocked".into())]
    );
}

#[test]
fn scope_and_filter_flags_pick_tasks_as_list_does() {
    let dir = desk();
    let project = state_dir().join("atlas");
    std::fs::create_dir_all(&project).expect("project dir");
    let project = project.to_string_lossy().into_owned();
    ok(
        &dir,
        &[
            "add",
            "-t",
            "Gamma",
            "-p",
            &project,
            "--thread",
            "release",
            "--assignee",
            "me",
        ],
    );
    ok(&dir, &["status", "T2", "blocked", "--why", "which way?"]);
    for (args, expected) in [
        (&["--all"][..], &[1, 2, 3][..]),
        (&["--desk"], &[1, 2]),
        (&["-p", project.as_str()], &[3]),
        (&["-p", "atlas"], &[3]),
        (&["--all", "--thread", "release"], &[3]),
        (&["--all", "--assignee", "me"], &[3]),
        (&["--all", "--status", "blocked"], &[2]),
        (&["--all", "--needs-you"], &[2]),
        (&["--all", "--on", "you"], &[2]),
        (&["--all", "--in-motion"], &[]),
        (&["--all", "-q", "gamma"], &[3]),
    ] {
        assert_eq!(immediate_numbers(&dir, args), expected, "{args:?}");
    }
}

#[test]
fn an_ambiguous_project_refuses_and_an_unreadable_store_exits_3() {
    let dir = desk();
    let root = state_dir();
    for side in ["a", "b"] {
        let project = root.join(side).join("site");
        std::fs::create_dir_all(&project).expect("project dir");
        ok(&dir, &["add", "-t", side, "-p", &project.to_string_lossy()]);
    }
    let output = tsk(&dir, &["watch", "--once", "-p", "site", "--timeout", "0"]);
    assert_eq!(output.code, 1, "{output:?}");
    assert!(output.stderr.starts_with("tsk watch: unknown-project: "));

    let broken = state_dir();
    std::fs::write(broken.join("tsk.json"), "{ not json").expect("write store");
    let output = tsk(&broken, &["watch", "--once", "--all", "--timeout", "0"]);
    assert_eq!(output.code, 3, "{output:?}");
    assert!(output.stderr.starts_with("tsk watch: "), "{output:?}");
}

/// The coordinator skill's own watch, run as written: a hand-back it is waiting for must end it.
/// `tsk watch --needs-you` is what waits on you, so a builder told to hand back to a name is
/// watched by that name.
#[test]
fn the_coordinator_skills_watch_fires_on_the_hand_back_it_waits_for() {
    let skill = include_str!("../skills/tsk-coordinator/SKILL.md");
    let start = skill.find("`tsk watch T12 ").expect("the skill's watch") + 1;
    let command = skill[start..].split('`').next().expect("closing backtick");
    assert!(command.ends_with(" --needs-you --immediate"), "{command}");
    assert!(skill.contains("hands back `--on coordinator`, swap `--needs-you` for that"));
    let watch = |dir: &std::path::Path, waits_on: &str| {
        let command = command
            .replace("T12", "T1")
            .replace("--needs-you", waits_on);
        let mut args: Vec<&str> = command.split(' ').skip(1).collect();
        args.extend(["--timeout", "0"]);
        let output = tsk(dir, &args);
        assert_eq!(output.code, 0, "{args:?}: {output:?}");
        let event: serde_json::Value = serde_json::from_str(&output.stdout).expect("JSON");
        event["event"].as_str().expect("event").to_string()
    };
    for hand_back in [
        &["status", "T1", "review", "--done", "built"][..],
        &["status", "T1", "blocked", "--why", "Which one?"],
    ] {
        let dir = desk();
        assert_eq!(watch(&dir, "--needs-you"), "timeout");
        ok(&dir, hand_back);
        assert_eq!(watch(&dir, "--needs-you"), "matched", "{hand_back:?}");

        // `review_on = "coordinator"`, or a brief that says so.
        let dir = desk();
        ok(&dir, &[hand_back, &["--on", "coordinator"]].concat());
        assert_eq!(watch(&dir, "--on coordinator"), "matched", "{hand_back:?}");
        assert_eq!(watch(&dir, "--needs-you"), "timeout", "{hand_back:?}");

        // The hand-over to you ends the coordinator's own wait.
        ok(&dir, &["edit", "T1", "--on", "you"]);
        assert_eq!(watch(&dir, "--on coordinator"), "timeout", "{hand_back:?}");
        assert_eq!(watch(&dir, "--needs-you"), "matched", "{hand_back:?}");
    }
}
