//! Real-binary PTY smoke tests for board status verbs and the task page.
//! Runs against an isolated state directory and non-git cwd; never touches `~/.tsk`
//! or a live Herdr/Rex host session.
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use serde_json::Value;
use tsk_tui::domain::HumanStatus;
use tsk_tui::store::TaskStore;

use crate::pty::{scratch_root, Session};

const SECTION_HEADERS: &[&str] = &["NEEDS YOU", "IN MOTION", "ON DECK", "DONE"];

fn run_tsk(root: &Path, cwd: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tsk"));
    command
        .args(args)
        .current_dir(cwd)
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("xdg-config"))
        .env("XDG_STATE_HOME", root.join("xdg-state"))
        .env("TSK_STATE_DIR", root.join("state"))
        .env("TSK_NO_UPDATE_CHECK", "1")
        .env_remove("HERDR_PLUGIN_CONTEXT_JSON");
    for key in [
        "TSK_AGENT",
        "TSK_HOME",
        "TSK_MODE",
        "PI_CODING_AGENT_DIR",
        "PI_CONFIG_DIR",
        "PI_PROFILE",
        "OMP_PROFILE",
    ] {
        command.env_remove(key);
    }
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("HERDR_") || name.starts_with("REX_") {
            command.env_remove(key);
        }
    }
    command.output().expect("spawn tsk CLI")
}

fn run_tsk_json(root: &Path, cwd: &Path, args: &[&str]) -> Value {
    let out = run_tsk(root, cwd, args);
    assert!(
        out.status.success(),
        "tsk {args:?} failed ({}): stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|err| {
        panic!(
            "tsk {args:?} invalid JSON ({err}): stdout={}",
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

fn list_t1_json(root: &Path, cwd: &Path) -> Value {
    let rows = run_tsk_json(root, cwd, &["list", "T1", "--json"]);
    let items = rows
        .as_array()
        .unwrap_or_else(|| panic!("expected JSON array from `tsk list T1 --json`, got {rows}"));
    assert_eq!(items.len(), 1, "expected exactly T1 in {rows}");
    items[0].clone()
}

fn is_section_header(row: &str, lane: &str) -> bool {
    row.trim_start().starts_with(lane)
}

fn row_under_lane(rows: &[String], lane: &str, text: &str) -> Option<usize> {
    let lane_idx = rows.iter().position(|row| is_section_header(row, lane))?;
    let next_lane_idx = rows[lane_idx + 1..]
        .iter()
        .position(|row| SECTION_HEADERS.iter().any(|h| is_section_header(row, h)))
        .map(|offset| lane_idx + 1 + offset)
        .unwrap_or(rows.len());
    rows[lane_idx + 1..next_lane_idx]
        .iter()
        .position(|row| row.contains(text))
        .map(|offset| lane_idx + 1 + offset)
}

fn selected_row(rows: &[String]) -> Option<String> {
    rows.iter().find(|row| row.contains('▸')).cloned()
}

fn selected_row_key(rows: &[String]) -> Option<String> {
    let row = selected_row(rows)?;
    let tokens: Vec<&str> = row.split_whitespace().take(3).collect();
    Some(tokens.join(" "))
}

fn select_row_with_j(session: &mut Session, title: &str) {
    let initial = selected_row(&session.screen_rows());
    assert!(
        !initial.as_deref().is_some_and(|row| row.contains(title)),
        "expected initial cursor on a starter notice before navigating to {title:?}, got {initial:?}"
    );
    for _ in 0..20 {
        let before = session.screen_rows();
        if selected_row(&before).is_some_and(|row| row.contains(title)) {
            return;
        }
        let before_key = selected_row_key(&before);
        session.send(b"j");
        session.read_until_screen(&format!("cursor advance toward {title}"), |rows| {
            selected_row(rows).is_some_and(|row| row.contains(title))
                || selected_row_key(rows) != before_key
        });
    }
    panic!(
        "cursor never reached {title:?} on:\n{}",
        session.screen_rows().join("\n")
    );
}

#[test]
fn board_status_verbs_drive_start_done_drawer_and_undo_in_real_pty() {
    let root = scratch_root("board-verbs");
    let cwd = root.join("outside");
    let state_dir = root.join("state");
    fs::create_dir_all(&cwd).unwrap();

    let added = run_tsk_json(
        &root,
        &cwd,
        &[
            "add",
            "-t",
            "Verify board verbs",
            "--status",
            "ready",
            "--desk",
            "--json",
        ],
    );
    assert_eq!(added["number"], 1);
    assert_eq!(added["status"], "ready");

    let mut session = Session::spawn(root.clone(), &cwd, &[], &[], 24, 80);
    session.read_until_screen("seeded task on ON DECK with cursor", |rows| {
        row_under_lane(rows, "ON DECK", "Verify board verbs").is_some()
            && selected_row(rows).is_some()
    });

    select_row_with_j(&mut session, "Verify board verbs");

    // Verify `k` moves back up off the seeded task and `j` returns to it.
    session.send(b"k");
    session.read_until_screen("cursor moves up with k", |rows| {
        selected_row(rows).is_some_and(|row| !row.contains("Verify board verbs"))
    });
    session.send(b"j");
    session.read_until_screen("cursor returns to Verify board verbs with j", |rows| {
        selected_row(rows).is_some_and(|row| row.contains("Verify board verbs"))
    });

    // ctrl+s: ready -> started under IN MOTION with filled dot.
    session.send(b"\x13");
    session.read_until_screen("Verify board verbs started under IN MOTION", |rows| {
        row_under_lane(rows, "IN MOTION", "Verify board verbs")
            .is_some_and(|idx| rows[idx].contains('●'))
    });
    let started_cli = list_t1_json(&root, &cwd);
    assert_eq!(started_cli["status"], "started");
    let started_store = TaskStore::new(&state_dir).load().unwrap();
    assert_eq!(
        started_store
            .tasks()
            .iter()
            .find(|task| task.title == "Verify board verbs")
            .unwrap()
            .status,
        HumanStatus::Started
    );

    // ctrl+d: started -> done, leaving the live lanes.
    session.send(b"\x04");
    session.read_until_screen(
        "Verify board verbs leaves live lanes after ctrl+d",
        |rows| rows.iter().all(|row| !row.contains("Verify board verbs")),
    );
    let done_cli = list_t1_json(&root, &cwd);
    assert_eq!(done_cli["status"], "done");
    let done_store = TaskStore::new(&state_dir).load().unwrap();
    assert_eq!(
        done_store
            .tasks()
            .iter()
            .find(|task| task.title == "Verify board verbs")
            .unwrap()
            .status,
        HumanStatus::Done
    );

    // Bare `d`: open the done drawer and scroll into view if needed at 80x24.
    session.send(b"d");
    session.read_until_screen("DONE drawer opens", |rows| {
        rows.iter().any(|row| is_section_header(row, "DONE"))
    });
    for _ in 0..20 {
        let before = session.screen_rows();
        if row_under_lane(&before, "DONE", "Verify board verbs").is_some() {
            break;
        }
        let before_key = selected_row_key(&before);
        session.send(b"j");
        session.read_until_screen("scroll DONE drawer toward Verify board verbs", |rows| {
            row_under_lane(rows, "DONE", "Verify board verbs").is_some()
                || selected_row_key(rows) != before_key
        });
    }
    assert!(
        row_under_lane(&session.screen_rows(), "DONE", "Verify board verbs").is_some(),
        "Verify board verbs never appeared under DONE:\n{}",
        session.screen_rows().join("\n")
    );

    // Bare `d` closes the drawer, then ctrl+u undoes the completion back to started.
    session.send(b"d");
    session.read_until_screen("DONE drawer closes", |rows| {
        rows.iter().all(|row| !is_section_header(row, "DONE"))
    });

    session.send(b"\x15");
    session.read_until_screen("Verify board verbs restored under IN MOTION", |rows| {
        row_under_lane(rows, "IN MOTION", "Verify board verbs")
            .is_some_and(|idx| rows[idx].contains('●'))
    });
    let undone_cli = list_t1_json(&root, &cwd);
    assert_eq!(undone_cli["status"], "started");
    let undone_store = TaskStore::new(&state_dir).load().unwrap();
    assert_eq!(
        undone_store
            .tasks()
            .iter()
            .find(|task| task.title == "Verify board verbs")
            .unwrap()
            .status,
        HumanStatus::Started
    );

    session.send(b"\x11");
    assert!(session.wait_exit(Duration::from_secs(30)).success());
}

#[test]
fn task_page_opens_toggles_stored_step_and_closes_in_real_pty() {
    let root = scratch_root("task-page");
    let cwd = root.join("outside");
    let state_dir = root.join("state");
    fs::create_dir_all(&cwd).unwrap();

    let added = run_tsk_json(
        &root,
        &cwd,
        &[
            "add",
            "-t",
            "Verify task page",
            "-n",
            "plain note",
            "--status",
            "ready",
            "--desk",
            "--json",
        ],
    );
    assert_eq!(added["number"], 1);
    let step_out = run_tsk(&root, &cwd, &["steps", "T1", "add", "first step"]);
    assert!(
        step_out.status.success(),
        "steps add failed: {}",
        String::from_utf8_lossy(&step_out.stderr)
    );

    let mut session = Session::spawn(root.clone(), &cwd, &[], &[], 24, 80);
    session.read_until_screen("seeded task on ON DECK with cursor", |rows| {
        row_under_lane(rows, "ON DECK", "Verify task page").is_some()
            && selected_row(rows).is_some()
    });

    select_row_with_j(&mut session, "Verify task page");

    // Enter opens the selected task full-frame at 80x24 with its notes and unchecked step.
    session.send(b"\r");
    session.read_until_screen(
        "full-frame task page shows notes and unchecked step",
        |rows| {
            rows.iter().all(|row| !is_section_header(row, "ON DECK"))
                && rows.iter().any(|row| row.contains("Verify task page"))
                && rows.iter().any(|row| row.contains("plain note"))
                && rows.iter().any(|row| row.contains("▪ first step"))
        },
    );

    // Tab selects the stored step; Enter toggles it to done and persists to disk.
    session.send(b"\t");
    session.read_until_screen("Tab selects the stored step", |rows| {
        rows.iter().any(|row| row.contains("▸ ▪ first step"))
    });

    session.send(b"\r");
    session.read_until_screen("Enter checks the selected stored step", |rows| {
        rows.iter().any(|row| row.contains("▸ ✓ first step"))
    });
    let after_toggle = list_t1_json(&root, &cwd);
    assert_eq!(after_toggle["steps"][0]["text"], "first step");
    assert_eq!(after_toggle["steps"][0]["done"], true);
    let stored = TaskStore::new(&state_dir).load().unwrap();
    let task = stored
        .tasks()
        .iter()
        .find(|task| task.title == "Verify task page")
        .unwrap();
    assert_eq!(task.steps.len(), 1);
    assert!(task.steps[0].done);

    // Esc closes the task page back to the board without quitting.
    session.send(b"\x1b");
    session.read_until_screen("Esc closes task page back to board", |rows| {
        row_under_lane(rows, "ON DECK", "Verify task page").is_some()
            && rows.iter().all(|row| !row.contains("plain note"))
    });

    session.send(b"\x11");
    assert!(session.wait_exit(Duration::from_secs(30)).success());
}
