//! `tsk list` agent-facing output: the default JSON stays byte-identical to the output
//! recorded from v0.14.1 on a fixed store, and the compact, filter, and count flags read the
//! same store.

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use tsk_tui::cli::{run_with, CliOutput};

static SEQ: AtomicU64 = AtomicU64::new(0);

const STORE: &str = include_str!("fixtures/list_json/store.json");

/// A fresh state dir holding the fixture store: 44 tasks across two projects and the desk,
/// with open and closed blocks, review rounds, steps, after links, due days, and an archive.
fn fixture_state() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tsk-list-agent-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("create state dir");
    std::fs::write(dir.join("tsk.json"), STORE).expect("write fixture store");
    dir
}

fn tsk(dir: &std::path::Path, args: &[&str]) -> CliOutput {
    let mut argv = vec!["tsk".to_string()];
    argv.extend(args.iter().map(|arg| arg.to_string()));
    argv.push("--state-dir".into());
    argv.push(dir.to_string_lossy().into_owned());
    run_with(argv, Cursor::new(Vec::<u8>::new()), true)
}

#[test]
fn default_list_json_is_byte_identical_to_the_recorded_output() {
    let dir = fixture_state();
    for (args, expected) in [
        (
            &["list", "--all", "--json"][..],
            include_str!("fixtures/list_json/all.json"),
        ),
        (
            &[
                "list", "--all", "--group", "project", "--sort", "title", "--json",
            ],
            include_str!("fixtures/list_json/all-grouped.json"),
        ),
        (
            &["list", "--all", "--done", "--json"],
            include_str!("fixtures/list_json/done.json"),
        ),
        (
            &["list", "--all", "--archived", "--json"],
            include_str!("fixtures/list_json/archived.json"),
        ),
        (
            &["list", "--all", "--assignee", "me", "--json"],
            include_str!("fixtures/list_json/mine.json"),
        ),
        (
            &["list", "T41", "--json"],
            include_str!("fixtures/list_json/t41.json"),
        ),
        (
            &["list", "T30", "--json"],
            include_str!("fixtures/list_json/t30.json"),
        ),
        (
            &["list", "T33", "--json"],
            include_str!("fixtures/list_json/t33.json"),
        ),
    ] {
        let output = tsk(&dir, args);
        assert_eq!(output.code, 0, "{args:?}: {}", output.stderr);
        assert_eq!(output.stdout, expected, "{args:?}");
    }
}

fn json(dir: &std::path::Path, args: &[&str]) -> serde_json::Value {
    let output = tsk(dir, args);
    assert_eq!(output.code, 0, "{args:?}: {}", output.stderr);
    serde_json::from_str(&output.stdout).unwrap_or_else(|error| panic!("{args:?}: {error}"))
}

fn numbers(dir: &std::path::Path, args: &[&str]) -> Vec<u64> {
    let mut argv = args.to_vec();
    argv.extend(["--json", "--fields", "number"]);
    json(dir, &argv)
        .as_array()
        .expect("array")
        .iter()
        .map(|row| row["number"].as_u64().expect("number"))
        .collect()
}

fn sorted(mut values: Vec<u64>) -> Vec<u64> {
    values.sort_unstable();
    values
}

#[test]
fn needs_you_and_in_motion_match_the_board_sections() {
    let dir = fixture_state();
    // T31 waits on other text and T34 on `design`: both in motion, not needs you.
    assert_eq!(
        sorted(numbers(&dir, &["list", "--all", "--needs-you"])),
        [30, 33, 41]
    );
    assert_eq!(
        sorted(numbers(&dir, &["list", "--all", "--in-motion"])),
        [4, 8, 12, 31, 34]
    );
    assert_eq!(
        numbers(&dir, &["list", "--all", "--on-deck"]),
        numbers(&dir, &["list", "--all", "--ready"])
    );
}

#[test]
fn status_on_search_and_since_filter_rows() {
    let dir = fixture_state();
    let done_or_review = numbers(&dir, &["list", "--all", "--status", "done,review"]);
    assert_eq!(done_or_review.len(), 13, "{done_or_review:?}");
    assert_eq!(
        &done_or_review[..3],
        &[41, 34, 33],
        "review rows come before done"
    );
    assert_eq!(
        sorted(numbers(&dir, &["list", "--all", "--status=blocked"])),
        [30, 31]
    );
    assert_eq!(
        sorted(numbers(&dir, &["list", "--all", "--on", "you"])),
        [30, 33, 41]
    );
    assert_eq!(numbers(&dir, &["list", "--all", "--on", "task:32"]), [31]);
    assert_eq!(
        numbers(&dir, &["list", "--all", "--on", "other:design"]),
        [34]
    );
    let search = numbers(&dir, &["list", "--all", "-q", "SEARCH index"]);
    assert!(!search.is_empty());
    assert!(search.iter().all(|number| number % 4 == 3), "{search:?}");
    assert_eq!(numbers(&dir, &["list", "--all", "--search", "t41"]), [41]);
    assert!(numbers(&dir, &["list", "--all", "--since", "9999-01-01"]).is_empty());
    assert_eq!(
        numbers(&dir, &["list", "--all", "--since", "2000-01-01T00:00:00Z"]),
        numbers(&dir, &["list", "--all"])
    );
    assert_eq!(
        numbers(
            &dir,
            &["list", "--all", "--since", "2000-01-01T01:00:00+01:00"]
        ),
        numbers(&dir, &["list", "--all"])
    );
}

#[test]
fn limit_and_offset_page_the_listed_order() {
    let dir = fixture_state();
    let all = numbers(&dir, &["list", "--all"]);
    assert_eq!(
        numbers(&dir, &["list", "--all", "--offset", "2", "--limit", "5"]),
        &all[2..7]
    );
    assert!(numbers(&dir, &["list", "--all", "--offset", "999"]).is_empty());
    assert_eq!(
        numbers(&dir, &["list", "--all", "--limit", "0"]),
        Vec::<u64>::new()
    );
}

#[test]
fn count_and_summary_print_only_numbers() {
    let dir = fixture_state();
    let all = numbers(&dir, &["list", "--all"]).len();
    assert_eq!(
        tsk(&dir, &["list", "--all", "--count"]).stdout,
        format!("{all}\n")
    );
    assert_eq!(
        tsk(&dir, &["list", "--all", "--needs-you", "--count", "--json"]).stdout,
        "{\"count\":3}\n"
    );
    let summary = json(&dir, &["list", "--all", "--summary", "--json"]);
    assert_eq!(summary["total"], all);
    assert_eq!(summary["needs_you"], 3);
    assert_eq!(summary["by_status"]["blocked"], 2);
    assert_eq!(summary["by_status"]["review"], 3);
    assert_eq!(summary["by_status"]["started"], 3);
    assert!(summary["by_status"].get("done").is_none());
    let human = tsk(&dir, &["list", "--all", "--summary"]).stdout;
    assert!(
        human.starts_with(&format!("{all} tasks · 3 need you · ")),
        "{human}"
    );
    assert_eq!(human.lines().count(), 1);
}

#[test]
fn compact_rows_drop_ids_nulls_and_empty_lists() {
    let dir = fixture_state();
    let full = tsk(&dir, &["list", "--all", "--json"]).stdout;
    let compact = tsk(&dir, &["list", "--all", "--json", "--compact"]).stdout;
    assert!(
        compact.len() * 10 < full.len() * 6,
        "{} vs {}",
        compact.len(),
        full.len()
    );
    let rows: serde_json::Value = serde_json::from_str(&compact).expect("json");
    for row in rows.as_array().expect("array") {
        let object = row.as_object().expect("object");
        assert!(!object.contains_key("id"), "{row}");
        assert!(!object.contains_key("assignee_kind"), "{row}");
        assert!(object.values().all(|value| !value.is_null()), "{row}");
        assert!(object.contains_key("number") && object.contains_key("status"));
        if object.get("steps_total").is_none() {
            assert!(!object.contains_key("steps_done"));
        }
        for value in object.values() {
            assert_ne!(value, &serde_json::json!([]), "{row}");
        }
    }
    let projected = json(
        &dir,
        &["list", "--all", "--json", "--fields", "number,title"],
    );
    for row in projected.as_array().expect("array") {
        let mut keys: Vec<&String> = row.as_object().expect("object").keys().collect();
        keys.sort();
        assert_eq!(keys, ["number", "title"]);
    }
}

#[test]
fn compact_keeps_assignee_kind_only_for_named_people_other_than_you() {
    use tsk_tui::domain::{Assignee, DomainState, ProvenanceOrigin, TaskScope, OWNER};
    use tsk_tui::store::TaskStore;

    let dir = std::env::temp_dir().join(format!(
        "tsk-list-compact-person-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let store = TaskStore::new(&dir);
    let mut state = DomainState::new();
    let create = |state: &mut DomainState, title: &str, assignee: Option<Assignee>| {
        let id = state
            .create(
                title,
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("task");
        state.assign(id, assignee).expect("assign");
    };
    create(&mut state, "unassigned", None);
    create(&mut state, "agent", Some(Assignee::agent("claude")));
    create(&mut state, "mine", Some(Assignee::person(OWNER)));
    create(&mut state, "named person", Some(Assignee::person("dana")));
    store.save(&state).expect("save");

    let by_number = |rows: &serde_json::Value, number: u64| {
        rows.as_array()
            .expect("array")
            .iter()
            .find(|row| row["number"] == number)
            .cloned()
            .expect("row")
    };
    for rows in [
        json(&dir, &["list", "--all", "--json", "--compact"]),
        json(
            &dir,
            &["list", "T1", "T2", "T3", "T4", "--json", "--compact"],
        ),
    ] {
        assert!(by_number(&rows, 1).get("assignee_kind").is_none(), "{rows}");
        assert!(by_number(&rows, 2).get("assignee_kind").is_none(), "{rows}");
        assert!(by_number(&rows, 3).get("assignee_kind").is_none(), "{rows}");
        let dana = by_number(&rows, 4);
        assert_eq!(dana["assignee"], "dana", "{dana}");
        assert_eq!(dana["assignee_kind"], "person", "{dana}");
    }
    let watched = json(
        &dir,
        &[
            "watch",
            "--once",
            "--all",
            "--json",
            "--compact",
            "--immediate",
        ],
    );
    let watched_rows = &watched["tasks"];
    assert!(by_number(watched_rows, 2).get("assignee_kind").is_none());
    assert!(by_number(watched_rows, 3).get("assignee_kind").is_none());
    assert_eq!(by_number(watched_rows, 4)["assignee_kind"], "person");
    std::fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn a_task_in_full_compacts_and_includes_parts_on_request() {
    let dir = fixture_state();
    let full = tsk(&dir, &["list", "T41", "--json"]).stdout;
    let compact = json(&dir, &["list", "T41", "--json", "--compact"]);
    let task = &compact[0];
    let compact_bytes = serde_json::to_string(&compact).expect("json").len();
    assert!(
        compact_bytes * 2 < full.len(),
        "{compact_bytes} vs {}",
        full.len()
    );
    assert!(task.get("id").is_none());
    assert!(task.get("activity").is_none());
    assert!(task.get("past_blocks").is_none());
    assert_eq!(task["past_blocks_count"], 1);
    assert_eq!(task["past_reviews_count"], 1);
    assert!(task["activity_count"].as_u64().expect("count") > 0);
    assert!(task["steps"][0].get("id").is_none());
    assert!(task["steps"][0]["short_id"].is_string());
    assert_eq!(task["review"]["round"], 2);

    let included = json(
        &dir,
        &[
            "list",
            "T41",
            "--json",
            "--compact",
            "--include",
            "last-closed,history:2,past,ids",
        ],
    );
    let task = &included[0];
    assert_eq!(task["last_closed"]["kind"], "review");
    assert_eq!(task["last_closed"]["round"], 1);
    assert_eq!(task["last_closed"]["resolution"], "sent_back");
    assert_eq!(task["activity"].as_array().expect("activity").len(), 2);
    assert_eq!(task["past_blocks"].as_array().expect("past").len(), 1);
    assert!(task["id"].is_string());
    assert!(task["steps"][0]["id"].is_string());
    assert!(task.get("activity_count").is_none());
}

/// The keys of an object, sorted.
fn keys(value: &serde_json::Value) -> Vec<&str> {
    let mut keys: Vec<&str> = value
        .as_object()
        .unwrap_or_else(|| panic!("object: {value}"))
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    keys
}

#[test]
fn compact_leaves_out_closed_bookkeeping_and_marks_that_are_false() {
    let dir = fixture_state();
    let included = |flags: &[&str]| {
        let mut args = vec!["list", "T41", "--json"];
        args.extend(flags);
        json(&dir, &args)[0].clone()
    };
    let full = included(&["--include", "last-closed,past"]);
    let compact = included(&["--compact", "--include", "last-closed,past"]);
    assert_eq!(
        keys(&full["last_closed"]),
        [
            "answered",
            "at",
            "by",
            "checks",
            "closed_at",
            "closed_by",
            "done",
            "edited",
            "feedback",
            "kind",
            "next",
            "on",
            "resolution",
            "round",
        ]
    );
    assert_eq!(
        keys(&compact["last_closed"]),
        [
            "by",
            "done",
            "feedback",
            "kind",
            "next",
            "resolution",
            "round"
        ],
        "what was asked, what came back, and how it closed"
    );
    // The open review keeps when it was handed back and on whom, in the same JSON types.
    assert_eq!(full["review"]["edited"], false);
    assert_eq!(full["review"]["answered"], false);
    assert_eq!(
        keys(&compact["review"]),
        ["at", "by", "checks", "done", "on", "round"]
    );
    assert_eq!(compact["review"]["at"], full["review"]["at"]);
    assert!(compact["review"]["at"].is_array());
    // A mark that is true stays, and a past record keeps its dates.
    let past = &compact["past_blocks"][0];
    assert_eq!(past["answered"], true);
    assert!(past.get("edited").is_none(), "{past}");
    assert!(past["closed_at"].is_array(), "{past}");

    // A filtered row, on list and on watch.
    let row = |value: &serde_json::Value| {
        value
            .as_array()
            .expect("rows")
            .iter()
            .find(|row| row["number"] == 41)
            .cloned()
            .expect("T41")
    };
    let filter = ["--all", "--needs-you", "--json", "--compact"];
    let listed = row(&json(&dir, &[&["list"][..], &filter].concat()));
    let watched = json(
        &dir,
        &[&["watch", "--once", "--immediate"][..], &filter].concat(),
    );
    let watched = row(&watched["tasks"]);
    for row in [&listed, &watched] {
        assert_eq!(
            keys(&row["review"]),
            ["at", "by", "checks", "done", "on", "round"]
        );
    }
}

#[test]
fn compact_says_where_a_dispatched_agent_works_and_include_adds_the_rest() {
    use tsk_tui::domain::{AgentHost, Dispatch};
    use tsk_tui::store::TaskStore;

    let dir = fixture_state();
    let store = TaskStore::new(&dir);
    let mut state = store.load().expect("load");
    let id = state
        .tasks()
        .iter()
        .find(|task| task.number == Some(12))
        .expect("T12")
        .id;
    state
        .record_dispatch(
            id,
            Dispatch {
                argv: vec!["claude".into(), "a long prompt".into()],
                worktree: "/tmp/w/tsk-t12".into(),
                branch: "tsk/t12".into(),
                base: Some("main".into()),
                base_ref: Some("refs/heads/main".into()),
                base_commit: Some("0123456789abcdef".into()),
                base_remote: Some("origin".into()),
                host: AgentHost::Herdr,
                session: "w1".into(),
                at: std::time::SystemTime::now(),
                cleaned: false,
                env: None,
                operation_id: None,
            },
        )
        .expect("record dispatch");
    state
        .record_dispatch_cleaned(id, tsk_tui::domain::CleanupOutcome::Removed)
        .expect("cleaned");
    store.save(&state).expect("save");

    let dispatch = |flags: &[&str]| {
        let mut args = vec!["list", "T12", "--json"];
        args.extend(flags);
        json(&dir, &args)[0]["dispatch"].clone()
    };
    let whole = dispatch(&[]);
    assert_eq!(keys(&whole).len(), 12, "{whole}");
    let where_it_works = ["base", "branch", "cleaned", "host", "session", "worktree"];
    assert_eq!(keys(&dispatch(&["--compact"])), where_it_works);
    let mut with_argv = where_it_works.to_vec();
    with_argv.insert(0, "argv");
    assert_eq!(
        keys(&dispatch(&["--compact", "--include", "argv"])),
        with_argv
    );
    let details = dispatch(&["--compact", "--include", "dispatch"]);
    assert!(details.get("argv").is_none(), "{details}");
    assert_eq!(keys(&details).len(), 11, "{details}");
    assert_eq!(
        dispatch(&["--compact", "--include", "dispatch,argv"]),
        whole
    );
    assert_eq!(
        dispatch(&["--fields", "dispatch.branch,dispatch.host"]),
        serde_json::json!({ "branch": "tsk/t12", "host": "herdr" })
    );
}

#[test]
fn fields_pick_keys_inside_an_object() {
    let dir = fixture_state();
    let filter = ["--all", "--needs-you", "--json", "--fields"];
    let listed = |fields: &str| {
        let rows = json(&dir, &[&["list"][..], &filter, &[fields]].concat());
        rows.as_array().expect("rows").clone()
    };
    // Each row carries only the objects it has, and nests the key as the full output does.
    assert_eq!(
        listed("number,block.why,review.done,review.round"),
        [
            serde_json::json!({ "number": 30, "block": { "why": "Which database?" } }),
            serde_json::json!({ "number": 41, "review": { "done": "Fixed smoke", "round": 2 } }),
            serde_json::json!({ "number": 33, "review": { "done": "Shipped the fix", "round": 1 } }),
        ]
    );
    // The whole object wins over one key in it.
    assert_eq!(
        listed("block,block.why"),
        listed("block"),
        "block with block.why is block"
    );
    let watched = json(
        &dir,
        &[
            &["watch", "--once", "--immediate"][..],
            &filter,
            &["number,block.why"],
        ]
        .concat(),
    );
    assert_eq!(
        watched["tasks"][0],
        serde_json::json!({ "change": "matched", "number": 30, "block": { "why": "Which database?" } })
    );
    let closed = json(
        &dir,
        &[
            "list",
            "T41",
            "--json",
            "--include",
            "last-closed",
            "--fields",
            "last_closed.resolution",
        ],
    );
    assert_eq!(
        closed,
        serde_json::json!([{ "last_closed": { "resolution": "sent_back" } }])
    );
}

/// A bad key is refused before any task is read, whatever the tasks hold.
#[test]
fn fields_refuse_a_key_an_object_does_not_have() {
    let dir = fixture_state();
    for (field, reason) in [
        (
            "block.colour",
            "unknown --fields block.colour, block has answered, at, by, edited, needs, on, \
             options, replies, why\n",
        ),
        (
            "review.why",
            "unknown --fields review.why, review has answered, at, by, checks, done, edited, \
             feedback, next, on, round\n",
        ),
        (
            "title.length",
            "unknown --fields title.length: title has no keys to pick from\n",
        ),
        (
            "colour.why",
            "unknown --fields colour.why, expected some of ",
        ),
        ("block.", "unknown --fields block., block has "),
        (
            "review.checks.text",
            "unknown --fields review.checks.text, review has ",
        ),
    ] {
        for (verb, args) in [
            ("list", &["list", "--ready", "--all"][..]),
            ("watch", &["watch", "--once", "--timeout", "0", "--all"]),
        ] {
            let output = tsk(&dir, &[args, &["--json", "--fields", field]].concat());
            assert_eq!(output.code, 2, "{verb} {field}: {output:?}");
            assert!(output.stdout.is_empty(), "{verb} {field}");
            let expected = format!("tsk {verb}: {reason}");
            assert!(
                output.stderr.starts_with(&expected),
                "{verb} {field}: {}",
                output.stderr
            );
        }
    }
}

#[test]
fn several_tasks_list_in_the_order_given() {
    let dir = fixture_state();
    let both = json(&dir, &["list", "T41", "T30", "--json"]);
    assert_eq!(both[0]["number"], 41);
    assert_eq!(both[1]["number"], 30);
    // One task keeps its exact default bytes; two are the same rows in one array.
    let one = tsk(&dir, &["list", "T30", "--json"]).stdout;
    let two = tsk(&dir, &["list", "T41", "T30", "--json"]).stdout;
    assert!(two.ends_with(&one[1..]), "{two}");
    let tsv = tsk(&dir, &["list", "T41", "T30", "T41", "--format", "tsv"]).stdout;
    let lines: Vec<&str> = tsv.lines().collect();
    assert_eq!(lines.len(), 2, "a repeated task lists once: {tsv}");
    assert!(
        lines[0].starts_with("T41\treview\tAtlas\tauth\t-\t"),
        "{tsv}"
    );
    assert!(lines[1].starts_with("T30\tblocked\t"), "{tsv}");
    let human = tsk(&dir, &["list", "T41", "T30"]).stdout;
    assert!(
        human.contains("REVIEW") && human.contains("BLOCKED"),
        "{human}"
    );
    let missing = tsk(&dir, &["list", "T41", "T999", "--json"]);
    assert_eq!(missing.code, 1);
    assert!(missing.stdout.is_empty());
    assert_eq!(
        missing.stderr,
        "tsk list: unknown-task: T999 is not on the board\n"
    );
}

#[test]
fn tsv_lines_have_six_fields_each() {
    let dir = fixture_state();
    let tsv = tsk(&dir, &["list", "--all", "--format", "tsv"]).stdout;
    assert_eq!(tsv.lines().count(), numbers(&dir, &["list", "--all"]).len());
    for line in tsv.lines() {
        assert_eq!(line.split('\t').count(), 6, "{line}");
    }
    assert!(
        tsv.contains("\tdesk\t-\t-\tDesk chore number 4 with"),
        "{tsv}"
    );
    let done = tsk(&dir, &["list", "--all", "--status", "done,review"]).stdout;
    assert!(done.contains("\nDONE\n"), "{done}");
}

#[test]
fn conflicting_agent_flags_are_usage_errors() {
    let dir = fixture_state();
    for args in [
        &["list", "--compact"][..],
        &["list", "--fields", "number"],
        &["list", "--json", "--format", "tsv"],
        &["list", "--json", "--include", "past"],
        &["list", "T41", "--include", "past"],
        &["list", "--json", "--include", "dispatch"],
        &["list", "T41", "--include", "dispatch"],
        &["list", "T41", "--json", "--include", "everything"],
        &["list", "T41", "--count"],
        &["list", "T41", "--needs-you"],
        &["list", "--count", "--summary"],
        &["list", "--count", "--limit", "2"],
        &["list", "--status", "open", "--ready"],
        &["list", "--status", "sleeping"],
        &["list", "--needs-you", "--in-motion"],
        &["list", "--needs-you", "--done"],
        &["list", "--since", "yesterday"],
        &["list", "--since", "2026-13-01"],
        &["list", "--limit", "many"],
        &["list", "--format", "xml"],
        &["list", "--all", "--json", "--fields", "number,colour"],
        // Waiting filters with a status filter they can never meet.
        &["list", "--on", "you", "--open"],
        &["list", "--on", "you", "--ready"],
        &["list", "--on", "you", "--on-deck"],
        &["list", "--needs-you", "--status", "open"],
        &["list", "--needs-you", "--status", "started"],
        &["list", "--needs-you", "--status", "done"],
        &["list", "--on", "you", "--status", "open,started"],
        &["list", "--in-motion", "--status", "open,ready"],
        &["list", "--in-motion", "--status", "done"],
    ] {
        let output = tsk(&dir, args);
        assert_eq!(output.code, 2, "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(
            output.stderr.starts_with("tsk list: "),
            "{args:?}: {}",
            output.stderr
        );
    }
}

#[test]
fn waiting_filters_narrow_with_a_status_they_can_meet() {
    let dir = fixture_state();
    for args in [
        &[
            "list",
            "--all",
            "--needs-you",
            "--status",
            "blocked",
            "--json",
        ][..],
        &[
            "list",
            "--all",
            "--needs-you",
            "--status",
            "open,review",
            "--json",
        ],
        &[
            "list",
            "--all",
            "--in-motion",
            "--status",
            "started",
            "--json",
        ],
        &[
            "list", "--all", "--on", "claude", "--status", "review", "--json",
        ],
        &[
            "list",
            "--all",
            "--on",
            "you",
            "--status",
            "blocked,review",
            "--json",
        ],
    ] {
        let output = tsk(&dir, args);
        assert_eq!(output.code, 0, "{args:?}: {output:?}");
        serde_json::from_str::<serde_json::Value>(&output.stdout).expect("json rows");
    }
    let blocked = numbers(
        &dir,
        &["list", "--all", "--needs-you", "--status", "blocked"],
    );
    let all = numbers(&dir, &["list", "--all", "--needs-you"]);
    assert!(
        blocked.iter().all(|number| all.contains(number)),
        "{blocked:?} ⊄ {all:?}"
    );
}
