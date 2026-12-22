//! The shipped board opens an artifact with the system opener: the real binary on a PTY, with a
//! stand-in opener first on `PATH`, so no browser ever starts.
#![cfg(unix)]
use crate::pty;
use crate::stub::write_stub;

use std::ffi::{OsStr, OsString};
use std::fs;
use std::time::{Duration, Instant};

use tsk_tui::domain::{DomainState, ProvenanceOrigin, TaskScope};
use tsk_tui::store::TaskStore;

#[test]
fn o_on_the_real_board_hands_the_target_to_the_system_opener() {
    const URL: &str = "https://example.com/pull/42?a=1&b=2";
    let root = pty::scratch_root("artifact-opener");
    let cwd = root.join("outside");
    let bin = root.join("bin");
    let home = root.join("home");
    for dir in [&cwd, &bin, &home] {
        fs::create_dir_all(dir).unwrap();
    }
    let log = root.join("opened");
    // Written aside and renamed, so a reader never sees half of it. The words on stdout and
    // stderr must go nowhere near the board.
    let script = "#!/bin/sh\necho OPENER-NOISE\necho OPENER-NOISE >&2\n\
        printf '%s\\n' \"${0##*/}\" \"$#\" \"$@\" > \"$TSK_TEST_OPENED.part\"\n\
        mv \"$TSK_TEST_OPENED.part\" \"$TSK_TEST_OPENED\"\n";
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    write_stub(&bin.join(opener), script, 0o755);

    let mut state = DomainState::new();
    let id = state
        .create(
            "Shipment",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .unwrap();
    state.add_artifact(id, URL, None, 0, "you").unwrap();
    TaskStore::new(root.join("state")).save(&state).unwrap();

    let mut path = OsString::from(&bin);
    path.push(":/usr/bin:/bin");
    let mut session = pty::Session::spawn(
        root.clone(),
        &cwd,
        &[],
        &[
            ("PATH", path.as_os_str()),
            ("HOME", home.as_os_str()),
            ("XDG_CONFIG_HOME", home.as_os_str()),
            ("XDG_STATE_HOME", home.as_os_str()),
            ("DISPLAY", OsStr::new(":99")),
            ("TSK_TEST_OPENED", log.as_os_str()),
        ],
        30,
        100,
    );
    // The board paints word by word, so each needle is one word.
    session.output_until("Shipment");
    // Starter tasks share the desk: search for this one and open its page. Each wait also
    // drains the terminal, which would otherwise fill up and stall the board.
    session.send(b"/Shipment\r\r");
    session.output_until("ARTIFACTS");
    // Select and open, then unfold the paper trail: the board still answers.
    session.send(b"\tog");
    let mut screen = session.output_until("created");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !log.exists() {
        assert!(Instant::now() < deadline, "the opener never ran: {screen}");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        format!("{opener}\n1\n{URL}\n")
    );
    // One more frame after the opener is done: nothing it said reached the board.
    session.send(b"?");
    screen.push_str(&session.output_until("search"));
    assert!(!screen.contains("OPENER-NOISE"), "{screen}");
}
