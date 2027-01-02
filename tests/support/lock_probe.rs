//! Watch whether a store's lock is held while git fetches from a remote.
//!
//! The remote's `uploadpack` becomes a script that, as the fetch reaches it, tries the
//! store's lock without waiting and records `free` or `held`, then serves the fetch.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Make every fetch of `project`'s `origin` record whether `state_dir`'s store lock is
/// held at that moment. Returns the file the records go to, one line per fetch.
pub fn record_lock_during_fetch(project: &Path, state_dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script = state_dir.join("probe-upload-pack.sh");
    let records = state_dir.join("probe-records");
    let quote = |path: &Path| format!("'{}'", path.display().to_string().replace('\'', r"'\''"));
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             python3 -c 'import fcntl, sys\n\
             f = open(sys.argv[1], \"a\")\n\
             try:\n    fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB); state = \"free\"\n\
             except OSError:\n    state = \"held\"\n\
             open(sys.argv[2], \"a\").write(state + \"\\n\")' {} {}\n\
             exec git upload-pack \"$@\"\n",
            quote(&state_dir.join("tsk.json.lock")),
            quote(&records),
        ),
    )
    .expect("probe script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    assert!(Command::new("git")
        .current_dir(project)
        .args(["config", "remote.origin.uploadpack"])
        .arg(&script)
        .status()
        .expect("git config")
        .success());
    records
}

/// The records so far.
pub fn lock_records(records: &Path) -> Vec<String> {
    std::fs::read_to_string(records)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// Expected `upload-pack` calls per `fetch_with_remote_head` for the installed `git`, using
/// `tsk`'s own version check: 1 on Git >= 2.48 (`followRemoteHEAD=always`), 2 on older Git
/// (`git fetch` followed by `git remote set-head <r> --auto`).
#[allow(dead_code)]
pub fn upload_pack_calls_per_fetch(project: &Path) -> usize {
    if tsk_tui::git_base::git_follows_remote_head_for_tests(project) {
        1
    } else {
        2
    }
}
