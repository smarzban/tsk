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

/// How many `upload-pack` invocations one `fetch_with_remote_head` performs on a given
/// `git --version` line: 1 on Git >= 2.48 (`remote.<r>.followRemoteHEAD=always`), 2 on older
/// Git (`git fetch` followed by `git remote set-head <r> --auto`).
#[allow(dead_code)]
pub fn upload_pack_calls_for_version(version_output: &str) -> usize {
    let follows_remote_head = version_output
        .trim()
        .strip_prefix("git version ")
        .and_then(|version| {
            let mut parts = version.split('.');
            let major: u32 = parts.next()?.parse().ok()?;
            let minor: u32 = parts.next()?.parse().ok()?;
            Some((major, minor) >= (2, 48))
        })
        .unwrap_or(false);
    if follows_remote_head {
        1
    } else {
        2
    }
}

/// Expected `upload-pack` calls per `fetch_with_remote_head` for the installed `git`.
#[allow(dead_code)]
pub fn upload_pack_calls_per_fetch() -> usize {
    static CALLS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CALLS.get_or_init(|| {
        Command::new("git")
            .arg("--version")
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| upload_pack_calls_for_version(&String::from_utf8_lossy(&output.stdout)))
            .unwrap_or(2)
    })
}
