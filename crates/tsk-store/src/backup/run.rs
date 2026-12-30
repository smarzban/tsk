//! Backup run orchestration: lock coalescing, change detection, payload preparation, and status updates.

use std::fs;
use std::io;
use std::path::Path;
use std::time::SystemTime;

use crate::fsperm;

use super::config::{load_targets, sanitized_config, Kind, Target, Trigger};
use super::git::{backup_to_git, pack_loose_objects, sync_clone, tidy_clone, Fetch};
use super::machine::{hostname, machine_id, Machine};
use super::redact::target_error;
use super::schedule::{
    is_due, load_status, open_lock, save_status, trigger_flag, LockGuard, PENDING_LOCK_FILE,
    REPACK_EVERY, RUN_LOCK_FILE,
};
use super::{count_tasks, unix_secs, Fnv1a};

/// Which targets a run backs up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    /// Every target, now (`tsk backup now`).
    Now,
    /// Only due targets whose copy is out of date (the background run).
    Due(Trigger),
    /// The one target at this index of `[[backup]]`, now (`tsk backup add` tests it).
    One(usize),
}

/// One target and what a run did for it.
pub type TargetRun = (Target, Result<RunOutcome, String>);

/// What a run did for one target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    /// A copy was written; the string says where.
    Written(String),
    /// The target already holds this store.
    UpToDate,
    NotDue,
    /// There is no `tsk.json` yet. A git target was still reached (cloned or fetched).
    NoStore,
}

/// Back the live store up to the targets `mode` selects. Runs one at a time per state
/// directory. A background run first records its trigger, then takes the single waiter's
/// slot; a run that finds the slot taken exits, and the waiter, once it holds the run lock,
/// backs up for every trigger recorded until then, its own included.
pub fn run(state_dir: &Path, mode: RunMode, now: SystemTime) -> Result<Vec<TargetRun>, String> {
    let select = |targets: Vec<Target>| -> Vec<Target> {
        match mode {
            RunMode::One(index) => targets.into_iter().skip(index).take(1).collect(),
            RunMode::Now | RunMode::Due(_) => targets,
        }
    };
    // One target would get what belongs to several Homes, whose owners need not be the same.
    if crate::homes::has_named_homes(state_dir) {
        return Err(
            "this machine works on another machine's board, which is backed up there".into(),
        );
    }
    // A first look without the lock only to skip the common no-target case; the targets
    // backed up are read again once the run lock is held.
    if select(load_targets(state_dir)?).is_empty() {
        return Ok(Vec::new());
    }
    fsperm::ensure_private_dir(state_dir).map_err(|error| error.to_string())?;
    let _pending = if let RunMode::Due(trigger) = mode {
        // Recorded before the slot check: a run that loses the slot leaves its trigger to the
        // waiter, which reads the flags only after it releases the slot.
        fs::write(trigger_flag(state_dir, trigger), b"").map_err(|e| e.to_string())?;
        let pending = open_lock(state_dir, PENDING_LOCK_FILE).map_err(|e| e.to_string())?;
        match pending.try_lock() {
            Ok(()) => Some(LockGuard(pending)),
            Err(fs::TryLockError::WouldBlock) => return Ok(Vec::new()),
            Err(fs::TryLockError::Error(error)) => return Err(error.to_string()),
        }
    } else {
        None
    };
    let run_lock = open_lock(state_dir, RUN_LOCK_FILE).map_err(|e| e.to_string())?;
    run_lock.lock().map_err(|e| e.to_string())?;
    let _run = LockGuard(run_lock);
    drop(_pending);
    // Read under the lock: `tsk backup remove` rewrites config.toml under it, so a run that
    // waited never pushes to a target removed meanwhile.
    let targets = select(load_targets(state_dir)?);
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    let triggers: Vec<Trigger> = match mode {
        RunMode::Now | RunMode::One(_) => Vec::new(),
        RunMode::Due(own) => {
            let mut triggers = vec![own];
            for trigger in [Trigger::Save, Trigger::Open] {
                if fs::remove_file(trigger_flag(state_dir, trigger)).is_ok()
                    && !triggers.contains(&trigger)
                {
                    triggers.push(trigger);
                }
            }
            triggers
        }
    };

    let bytes = match fs::read(state_dir.join("tsk.json")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // Nothing to copy, but a git target is still reached, so a bad URL or missing
            // access shows now rather than at the first backup.
            if let RunMode::Due(_) = mode {
                return Ok(targets
                    .into_iter()
                    .map(|target| (target, Ok(RunOutcome::NoStore)))
                    .collect());
            }
            // Recorded like a backup's result, so `tsk backup list` and the board show a
            // target that cannot be reached.
            let mut status = load_status(state_dir);
            let now_secs = unix_secs(now);
            let results: Vec<TargetRun> = targets
                .into_iter()
                .map(|target| {
                    let reached = sync_clone(state_dir, &target, Fetch::Always)
                        .map(|_| RunOutcome::NoStore)
                        .map_err(|error| target_error(&target, error));
                    let record = status.targets.entry(target.key()).or_default();
                    record.last_attempt = Some(now_secs);
                    record.last_error = reached.as_ref().err().cloned();
                    (target, reached)
                })
                .collect();
            save_status(state_dir, &status)
                .map_err(|error| format!("could not record backup status: {error}"))?;
            return Ok(results);
        }
        Err(error) => return Err(format!("could not read tsk.json: {error}")),
    };
    let config = match fs::read_to_string(state_dir.join("config.toml")) {
        Ok(config) => sanitized_config(&config),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("could not read config.toml: {error}")),
    };
    // The change check comes first: a run whose targets are not due, or already hold this
    // store, never parses it.
    let hash = format!(
        "{:016x}",
        Fnv1a::new()
            .update(&bytes)
            .update(b"\0config.toml\0")
            .update(config.as_deref().unwrap_or_default().as_bytes())
            .finish()
    );
    let mut status = load_status(state_dir);
    let now_secs = unix_secs(now);
    let mut prepared: Option<Prepared> = None;
    let mut results = Vec::new();
    for target in targets {
        let record = status.targets.entry(target.key()).or_default();
        if let RunMode::Due(_) = mode {
            let due = triggers
                .iter()
                .any(|trigger| is_due(target.every, *trigger, record, now_secs));
            if !due {
                results.push((target, Ok(RunOutcome::NotDue)));
                continue;
            }
            if record.last_hash.as_deref() == Some(hash.as_str()) && record.last_error.is_none() {
                record.last_success = Some(now_secs);
                results.push((target, Ok(RunOutcome::UpToDate)));
                continue;
            }
        }
        let prepared = match &mut prepared {
            Some(prepared) => prepared,
            None => prepared.insert(Prepared::of(state_dir, &bytes)?),
        };
        if let Some(error) = &prepared.invalid {
            record.last_attempt = Some(now_secs);
            record.last_error = Some(error.clone());
            results.push((target, Err(error.clone())));
            continue;
        }
        let (machine, copy) = (
            &prepared.machine,
            &prepared.payload(&bytes, config.as_deref()),
        );
        // Only a background run after a success pushes before fetching. `tsk backup now`
        // always reaches the remote, and a failure is never met with the same stale push.
        let optimistic = matches!(mode, RunMode::Due(_)) && record.last_error.is_none();
        record.last_attempt = Some(now_secs);
        let outcome = match target.kind {
            Kind::Git => backup_to_git(state_dir, &target, machine, copy, now, optimistic),
        }
        .map_err(|error| target_error(&target, error));
        if let Ok(RunOutcome::Written(_)) = outcome {
            record.commits_since_gc = record.commits_since_gc.saturating_add(1);
        }
        if outcome.is_ok() && !matches!(mode, RunMode::Due(_)) {
            tidy_clone(state_dir, &target);
            record.commits_since_gc = 0;
        } else if outcome.is_ok() && record.commits_since_gc >= REPACK_EVERY {
            pack_loose_objects(state_dir, &target);
            record.commits_since_gc = 0;
        }
        match &outcome {
            Ok(_) => {
                record.last_success = Some(now_secs);
                record.last_error = None;
                record.last_hash = Some(hash.clone());
            }
            Err(error) => {
                record.last_error = Some(error.clone());
            }
        }
        results.push((target, outcome));
    }
    save_status(state_dir, &status)
        .map_err(|error| format!("could not record backup status: {error}"))?;
    Ok(results)
}

/// What a run works out from the store only once some target needs a copy written: whether
/// it parses (a damaged store is never copied over good backups), this machine, and the
/// store's summary for the commit message.
struct Prepared {
    invalid: Option<String>,
    machine: Machine,
    summary: (Option<usize>, Option<u32>),
}

impl Prepared {
    fn of(state_dir: &Path, bytes: &[u8]) -> Result<Self, String> {
        Ok(Self {
            invalid: crate::store::check_document(bytes)
                .err()
                .map(|error| format!("store does not parse, not backed up: {error}")),
            machine: Machine {
                id: machine_id(state_dir).map_err(|error| error.to_string())?,
                hostname: hostname(),
            },
            summary: (count_tasks(bytes), crate::store::format_version(bytes)),
        })
    }

    fn payload<'a>(&self, store: &'a [u8], config: Option<&'a str>) -> Payload<'a> {
        Payload {
            store,
            config: config.map(str::as_bytes),
            machine_toml: format!(
                "# Written by tsk backup: which machine these files come from.\nhostname = {:?}\ntsk_version = {:?}\n",
                self.machine.hostname,
                env!("CARGO_PKG_VERSION")
            ),
            summary: Summary {
                tasks: self.summary.0,
                format: self.summary.1,
            },
        }
    }
}

/// What one backup writes: the store, `config.toml` beside it when there is one (already
/// stripped of secrets), `machine.toml`, and what its commit message records.
pub(super) struct Payload<'a> {
    pub(super) store: &'a [u8],
    pub(super) config: Option<&'a [u8]>,
    pub(super) machine_toml: String,
    pub(super) summary: Summary,
}

/// What a commit message records about its backup, so `tsk restore` lists versions from one
/// `git log` without reading each file.
pub(super) struct Summary {
    pub(super) tasks: Option<usize>,
    pub(super) format: Option<u32>,
}
