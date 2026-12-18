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
            &["list", "--all", "--group", "project", "--sort", "title", "--json"],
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
