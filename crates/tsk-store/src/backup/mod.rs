//! Backups of the task store to git repositories, and the versions a restore picks from.
//!
//! A backup is the live `tsk.json` byte for byte, so it carries its own `format_version`,
//! plus `config.toml`. Targets are the `[[backup]]` entries of `config.toml`. Saves and full
//! board opens never wait on a backup: when a target is due they start a detached
//! `tsk backup run` child and return. Each target's last success and last error live in
//! `backup-status.json`.
//!
//! Layout, shared with the cross-machine sync that builds on it: a target holds
//! `machines/<machine-id>/` (`<host>-<8 hex>`, or 32 hex for older ids) with `tsk.json`, `config.toml` (agent `env` values removed), and
//! `machine.toml` (host name, tsk version), one commit per backup. The repository root is left
//! free on purpose: the later sync (T253) puts its shared file there.

mod config;
mod git;
mod machine;
mod redact;
mod run;
mod schedule;

#[cfg(test)]
mod tests;

use std::time::{SystemTime, UNIX_EPOCH};

pub use self::config::{
    absolute_path, add_target, load_targets, parse_targets, plain_path, remove_target,
    sanitized_config, AddOutcome, Every, Kind, Target, Trigger, ENV_PLACEHOLDER,
};
pub use self::machine::{
    hostname, known_env_id, list_versions, machine_id, read_version, repo_contents, version_config,
    Listing, RepoContents, Version,
};
pub use self::redact::{redacted, shown_location, without_credentials};
pub use self::run::{run, RunMode, RunOutcome, TargetRun};
pub use self::schedule::{
    after_open, any_due, enable_background_backups, failure_message, is_due, probe_detached,
    run_probe, statuses, take_backup_nudge, Probe, TargetStatus, NUDGE_AFTER_TASKS,
};
pub(crate) use self::schedule::{
    after_save, is_private_state_name, lock_until, with_lock_file, with_lock_file_in,
    with_lock_file_until, STATUS_TEMP_PREFIX,
};

/// A git target is listed with this many versions per machine unless `--all` asks for more.
pub const GIT_VERSIONS_SHOWN: usize = 20;
pub(super) const DAY_SECS: u64 = 24 * 60 * 60;

/// Tasks in a store document, leaving out notices and soft-deleted tasks.
pub fn count_tasks(bytes: &[u8]) -> Option<usize> {
    let document: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let tasks = document.get("tasks")?.as_array()?;
    Some(
        tasks
            .iter()
            .filter(|task| task.get("notice").is_none_or(serde_json::Value::is_null))
            .filter(|task| task.get("soft_deleted") != Some(&serde_json::Value::Bool(true)))
            .count(),
    )
}

/// 64-bit FNV-1a: change detection and short ids, not security.
pub(super) fn fnv1a(bytes: &[u8]) -> u64 {
    Fnv1a::new().update(bytes).finish()
}

/// [`fnv1a`] over several slices in turn, as if they were one, without joining them.
pub(super) struct Fnv1a(u64);

impl Fnv1a {
    pub(super) fn new() -> Self {
        Self(0xcbf29ce484222325)
    }

    pub(super) fn update(mut self, bytes: &[u8]) -> Self {
        for byte in bytes {
            self.0 = (self.0 ^ u64::from(*byte)).wrapping_mul(0x100000001b3);
        }
        self
    }

    pub(super) fn finish(self) -> u64 {
        self.0
    }
}

pub(super) fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

pub(super) fn unix_secs(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(super) fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

/// Civil date from days since the Unix epoch (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

fn split_secs(secs: u64) -> ((i64, i64, i64), (u64, u64, u64)) {
    let date = civil_from_days((secs / DAY_SECS) as i64);
    let rest = secs % DAY_SECS;
    (date, (rest / 3_600, rest % 3_600 / 60, rest % 60))
}

/// `YYYYMMDDTHHMMSSZ`, UTC: sorts by time and is safe in any file name.
pub fn utc_stamp(time: SystemTime) -> String {
    let ((year, month, day), (hour, minute, second)) = split_secs(unix_secs(time));
    format!("{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z")
}

/// `YYYY-MM-DD HH:MM UTC` for people.
pub fn human_time(secs: u64) -> String {
    let ((year, month, day), (hour, minute, _)) = split_secs(secs);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02} UTC")
}
