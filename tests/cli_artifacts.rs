//! `tsk artifacts` and `tsk status … --artifact`: receipts, refusals, and what persists.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use tsk_tui::cli::{run_with, CliOutput};
use tsk_tui::domain::{
    DomainState, HumanStatus, ProvenanceOrigin, TaskEventKind, TaskScope, BLOCK_TEXT_MAX,
};
use tsk_tui::store::TaskStore;

const URL: &str = "https://example.com/pull/42";
/// An absolute path of this platform, with a space.
const SHOT: &str = if cfg!(windows) {
    r"C:\tmp\my shot.png"
} else {
    "/tmp/my shot.png"
};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct Board(PathBuf);

impl Drop for Board {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Board {
    /// T1 open, T2 deleted.
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tsk-cli-artifacts-{label}-{nanos}-{seq}"));
        std::fs::create_dir_all(&dir).expect("create state directory");
        let mut state = DomainState::new();
        for title in ["open", "deleted"] {
            let id = state
                .create(
                    title,
                    None,
                    TaskScope::Global,
                    ProvenanceOrigin::Manual,
                    None,
                )
                .expect("seed task");
            if title == "deleted" {
                state.soft_delete(id).expect("delete");
            }
        }
        TaskStore::new(&dir).save(&state).expect("seed store");
        Self(dir)
    }

    fn run(&self, args: &[&str]) -> CliOutput {
        let argv = ["tsk"]
            .iter()
            .chain(args)
            .map(|arg| arg.to_string())
            .chain(["--state-dir".into(), self.0.to_string_lossy().into_owned()]);
        run_with(argv, Cursor::new(Vec::new()), false)
    }

    fn json(&self, args: &[&str]) -> Value {
        let output = self.run(args);
        assert_eq!(output.code, 0, "{args:?}: {output:?}");
        serde_json::from_str(&output.stdout).expect("JSON output")
    }

    fn load(&self) -> DomainState {
        TaskStore::new(&self.0).load().expect("load store")
    }

    fn targets(&self) -> Vec<String> {
        self.load().tasks()[0]
            .artifacts
            .iter()
            .map(|artifact| artifact.target.clone())
            .collect()
    }
}

fn store_bytes(dir: &Path) -> Vec<u8> {
    std::fs::read(dir.join("tsk.json")).expect("read store")
}

#[test]
fn add_list_and_remove_print_positions_labels_and_targets() {
    let board = Board::new("human");
    assert_eq!(
        board.run(&["artifacts", "T1"]).stdout,
        "T1 has no artifacts\n"
    );
    assert_eq!(
        board
            .run(&["artifacts", "T1", "add", URL, "--label", " PR #42 "])
            .stdout,
        format!("added 1 PR #42 · {URL}\n")
    );
    assert_eq!(
        board.run(&["artifacts", "t1", "add", SHOT]).stdout,
        format!("added 2 {SHOT}\n")
    );
    assert_eq!(
        board.run(&["artifacts", "1"]).stdout,
        format!("1 PR #42 · {URL}\n2 {SHOT}\n")
    );
    // The task's own listing carries them too.
    let listed = board.run(&["list", "T1"]);
    assert!(listed.stdout.contains("◆ PR #42 · "), "{}", listed.stdout);
    assert!(
        listed.stdout.contains(&format!("◆ {SHOT}")),
        "{}",
        listed.stdout
    );
    assert_eq!(
        board.run(&["artifacts", "T1", "remove", "1"]).stdout,
        format!("removed 1 PR #42 · {URL}\n")
    );
    assert_eq!(board.targets(), [SHOT]);
    let kinds: Vec<TaskEventKind> = board.load().tasks()[0]
        .history
        .iter()
        .map(|event| event.kind)
        .collect();
    assert!(kinds.ends_with(&[
        TaskEventKind::ArtifactAdded,
        TaskEventKind::ArtifactAdded,
        TaskEventKind::ArtifactRemoved,
    ]));
}

#[test]
fn a_repeated_add_writes_nothing_unless_it_brings_a_new_label() {
    let board = Board::new("dedupe");
    board.run(&["artifacts", "T1", "add", URL, "--label", "PR"]);
    let before = store_bytes(&board.0);
    for args in [
        &["artifacts", "T1", "add", URL][..],
        &["artifacts", "T1", "add", URL, "--label", "PR"],
    ] {
        let output = board.run(args);
        assert_eq!(output.code, 0);
        assert_eq!(output.stdout, format!("unchanged 1 PR · {URL}\n"));
        assert_eq!(store_bytes(&board.0), before, "{args:?}");
    }
    let output = board.run(&["artifacts", "T1", "add", URL, "--label", "PR #42"]);
    assert_eq!(output.stdout, format!("labeled 1 PR #42 · {URL}\n"));
    assert_eq!(board.targets(), [URL]);
    let state = board.load();
    assert_eq!(
        state.tasks()[0].history.last().expect("event").kind,
        TaskEventKind::ArtifactLabeled
    );
}

#[test]
fn json_receipts_and_lists_carry_the_artifact() {
    let board = Board::new("json");
    let added = board.json(&["artifacts", "T1", "add", URL, "--json"]);
    assert_eq!(added["number"], 1);
    assert_eq!(added["action"], "add");
    assert_eq!(added["changed"], true);
    assert_eq!(added["artifacts_total"], 1);
    assert_eq!(added["artifact"]["index"], 1);
    assert_eq!(added["artifact"]["target"], URL);
    assert!(added["artifact"]["label"].is_null());
    assert_eq!(added["artifact"]["round"], 0);
    assert!(
        added["artifact"]["at"].is_array(),
        "the store's own time form"
    );

    let again = board.json(&["artifacts", "T1", "add", URL, "--json", "--compact"]);
    assert_eq!(again["changed"], false);
    assert!(again["artifact"].get("label").is_none(), "{again}");

    let listed = board.json(&["artifacts", "T1", "--json"]);
    assert_eq!(listed["number"], 1);
    assert_eq!(listed["artifacts"][0]["index"], 1);
    assert_eq!(listed["artifacts"][0]["target"], URL);

    // `tsk list <task> --json` names the field always; `--compact` drops an empty one.
    let row = board.json(&["list", "T1", "--json"]);
    assert_eq!(row[0]["artifacts"][0]["target"], URL);
    let event = &row[0]["activity"][0];
    assert_eq!(event["kind"], "artifact_added");
    assert_eq!(event["detail"]["artifact"], URL);
    assert!(event["detail"].get("label").is_none(), "{event}");
    board.json(&["artifacts", "T1", "add", URL, "--label", "PR #42", "--json"]);
    let row = board.json(&["list", "T1", "--json"]);
    assert_eq!(row[0]["artifacts"][0]["label"], "PR #42");
    let event = &row[0]["activity"][0];
    assert_eq!(event["kind"], "artifact_labeled");
    assert_eq!(event["detail"]["label"], "PR #42");
    let picked = board.json(&["list", "T1", "--json", "--fields", "artifacts"]);
    assert_eq!(picked[0]["artifacts"][0]["target"], URL);
    let removed = board.json(&["artifacts", "T1", "remove", "1", "--json"]);
    assert_eq!(removed["action"], "remove");
    assert_eq!(removed["artifacts_total"], 0);
    let row = board.json(&["list", "T1", "--json"]);
    assert_eq!(row[0]["artifacts"], serde_json::json!([]));
    let compact = board.json(&["list", "T1", "--json", "--compact"]);
    assert!(compact[0].get("artifacts").is_none(), "{compact}");
}

#[test]
fn refusals_exit_1_with_their_code_and_persist_nothing() {
    let board = Board::new("refusals");
    board.run(&["artifacts", "T1", "add", URL]);
    let before = store_bytes(&board.0);
    let long = format!("https://a.dev/{}", "x".repeat(BLOCK_TEXT_MAX));
    let long_label = "x".repeat(BLOCK_TEXT_MAX + 1);
    for (args, code) in [
        (
            &["artifacts", "T1", "add", "notes.md"][..],
            "invalid-artifact",
        ),
        (
            &["artifacts", "T1", "add", "ftp://a.dev/x"],
            "invalid-artifact",
        ),
        (
            &["artifacts", "T1", "add", r"\\server\share\a.txt"],
            "invalid-artifact",
        ),
        (&["artifacts", "T1", "add", &long], "artifact-too-long"),
        (
            &["artifacts", "T1", "add", URL, "--label", " "],
            "empty-artifact-label",
        ),
        (
            &["artifacts", "T1", "add", URL, "--label", &long_label],
            "artifact-label-too-long",
        ),
        (&["artifacts", "T1", "remove", "2"], "unknown-artifact"),
        (&["artifacts", "T9", "add", URL], "unknown-task"),
    ] {
        let output = board.run(args);
        assert_eq!(output.code, 1, "{args:?}: {output:?}");
        assert!(output.stdout.is_empty());
        assert!(
            output
                .stderr
                .starts_with(&format!("tsk artifacts: {code}: ")),
            "{args:?}: {}",
            output.stderr
        );
        assert_eq!(store_bytes(&board.0), before, "{args:?}");
    }
    for args in [
        &["artifacts"][..],
        &["artifacts", "T1", "add"],
        &["artifacts", "T1", "remove", "x"],
        &["artifacts", "T1", "--compact"],
        &["artifacts", "T1", "add", URL, "--bogus"],
    ] {
        assert_eq!(board.run(args).code, 2, "{args:?}");
    }
}

#[test]
fn a_deleted_task_lists_and_takes_no_artifacts() {
    let board = Board::new("deleted");
    let before = store_bytes(&board.0);
    for args in [&["artifacts", "T2", "add", URL][..], &["artifacts", "T2"]] {
        let output = board.run(args);
        assert_eq!(output.code, 1, "{args:?}: {output:?}");
        assert_eq!(
            output.stderr,
            "tsk artifacts: soft-deleted-task: T2 is deleted\n"
        );
    }
    assert_eq!(store_bytes(&board.0), before);
}

#[test]
fn a_review_attaches_its_artifacts_to_the_round_it_opens() {
    let board = Board::new("review");
    let output = board.run(&[
        "status",
        "T1",
        "review",
        "--done",
        "built it",
        "--artifact",
        URL,
        &format!("--artifact={SHOT}"),
    ]);
    assert_eq!(output.code, 0, "{output:?}");
    let state = board.load();
    let task = &state.tasks()[0];
    assert_eq!(task.status, HumanStatus::Review);
    assert_eq!(task.block.as_ref().expect("record").round, 1);
    let rounds: Vec<(&str, u32)> = task
        .artifacts
        .iter()
        .map(|artifact| (artifact.target.as_str(), artifact.round))
        .collect();
    assert_eq!(rounds, [(URL, 1), (SHOT, 1)]);

    // Another call on the open review adds to the same round and keeps the summary.
    let output = board.run(&["status", "T1", "review", "--artifact", "https://b.dev/run"]);
    assert_eq!(output.code, 0, "{output:?}");
    let state = board.load();
    let task = &state.tasks()[0];
    assert_eq!(task.artifacts[2].round, 1);
    assert_eq!(
        task.block.as_ref().expect("record").done.as_deref(),
        Some("built it")
    );
}

#[test]
fn a_block_attaches_artifacts_outside_any_round() {
    let board = Board::new("block");
    let output = board.run(&[
        "status",
        "T1",
        "blocked",
        "--why",
        "broken",
        "--artifact",
        URL,
    ]);
    assert_eq!(output.code, 0, "{output:?}");
    let state = board.load();
    assert_eq!(state.tasks()[0].status, HumanStatus::Blocked);
    assert_eq!(state.tasks()[0].artifacts[0].round, 0);

    // The same command on the open block adds to it and keeps the reason.
    let second = "https://example.com/runs/7";
    let output = board.run(&["status", "T1", "blocked", "--artifact", second]);
    assert_eq!(output.code, 0, "{output:?}");
    let state = board.load();
    let task = &state.tasks()[0];
    let attached: Vec<(&str, u32)> = task
        .artifacts
        .iter()
        .map(|artifact| (artifact.target.as_str(), artifact.round))
        .collect();
    assert_eq!(attached, [(URL, 0), (second, 0)]);
    let block = task.block.as_ref().expect("open block");
    assert_eq!(block.why.as_deref(), Some("broken"));
}

/// You delete a task, then an agent hands another one back with a link: `ctrl+u` still brings
/// the deleted task back, and never takes the agent's work.
#[test]
fn a_hand_back_with_an_artifact_leaves_your_last_delete_to_undo() {
    for (status, flag) in [("review", "--done"), ("blocked", "--why")] {
        let board = Board::new("hand-back");
        let store = TaskStore::new(&board.0);
        let mut state = board.load();
        let deleted = state
            .create(
                "Deleted by you",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("task");
        store.reload_merge_save(&mut state).expect("save");
        state.soft_delete(deleted).expect("delete");
        store.reload_merge_save(&mut state).expect("save");
        let trashed = store.load_trash().expect("trash").len();

        // The first call opens the record, the second edits it.
        for (text, target) in [("A", URL), ("B", "https://example.com/runs/7")] {
            let output = board.run(&["status", "T1", status, flag, text, "--artifact", target]);
            assert_eq!(output.code, 0, "{output:?}");
        }
        assert_eq!(
            store.load_trash().expect("trash").len(),
            trashed,
            "{status}: the delete can still be undone"
        );
        let mut state = board.load();
        state.undo().expect("undo");
        assert!(!state.get(deleted).expect("task").soft_deleted, "{status}");
        let handed_back = &state.tasks()[0];
        assert!(handed_back.block.is_some(), "{status}");
        assert_eq!(handed_back.artifacts.len(), 2, "{status}");
    }
}

#[test]
fn a_refused_status_artifact_changes_nothing() {
    let board = Board::new("status-refusal");
    let before = store_bytes(&board.0);
    for status in ["review", "blocked"] {
        let output = board.run(&[
            "status",
            "T1",
            status,
            "--artifact",
            URL,
            "--artifact",
            "relative/path",
        ]);
        assert_eq!(output.code, 1, "{output:?}");
        assert!(
            output.stderr.starts_with("tsk status: invalid-artifact: "),
            "{output:?}"
        );
        assert_eq!(store_bytes(&board.0), before);
    }
    let output = board.run(&["status", "T1", "started", "--artifact", URL]);
    assert_eq!(output.code, 2);
    assert!(
        output
            .stderr
            .contains("--artifact requires blocked or review status"),
        "{output:?}"
    );
    assert_eq!(store_bytes(&board.0), before);
}
