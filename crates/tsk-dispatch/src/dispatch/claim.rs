//! One launch per task at a time, and what an interrupted one left behind.
//!
//! A launch makes a worktree and starts an agent before anything about it is saved. Two at once
//! would put two agents on one task, and one killed in between leaves an agent no record names.
//! So a launch first claims its task: it holds a lock on `launching/<task id>.jsonl` until its
//! record is saved or everything it made is gone, and notes there what it is about to do. The
//! system frees the lock of a process that dies, so a note nobody holds is an interrupted launch,
//! which the next dispatch or cleanup of that task picks up.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domain::{Dispatch, DomainState};
use crate::fsperm;
use crate::store::TaskStore;

use super::{
    check::EligibleDispatch, cleanup::CleanupError, naming::workspace_label, record, AgentNaming,
    DispatchError, DispatchHost, HostKind,
};

/// Where launch claims live, beside the store.
const LAUNCHING_DIR: &str = "launching";

/// Held while a claim file is opened or removed, never while a launch runs: without it, a
/// process could lock a file another one just removed, and a third could claim the same task.
const GATE_FILE: &str = "gate.lock";

/// How long after its note the commands of an interrupted launch may go on unseen. They run in
/// their own process group, so what stopped tsk did not stop them. Twice the time tsk itself
/// gives a host to answer.
pub(super) const SETTLING: Duration = Duration::from_secs(30);

/// How far a launch got, noted before each step that leaves something behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchStage {
    /// The worktree is being created on the record's branch. Its path and workspace are unknown.
    Creating,
    /// The launch line is being sent: from here on an agent may run.
    Launching,
}

/// What a launch was doing when it was last heard of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchNote {
    pub stage: LaunchStage,
    pub project: PathBuf,
    /// The dispatch on the task when the launch began, which `record` replaces. A task that
    /// holds another one since has moved on, and the note with it.
    pub replaces: Option<Dispatch>,
    /// The record the launch would have saved, as far as it was known.
    pub record: Dispatch,
    /// The agent's name in its host.
    pub agent: String,
    /// The naming still owed to the agent once its record is saved.
    pub naming: Option<AgentNaming>,
}

/// Why a task could not be claimed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimError {
    /// Another launch of this task is under way.
    Taken,
    Failed(String),
}

/// This process's claim on one task's launch. Clones share it. Dropped without
/// [`Self::clear`], it leaves its note for the next launch to pick up.
///
/// Any two compare equal: a claim says who may launch, not what was launched.
#[derive(Debug, Clone, Default)]
pub struct LaunchClaim(Option<Arc<Mutex<Held>>>);

impl PartialEq for LaunchClaim {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for LaunchClaim {}

#[derive(Debug)]
struct Held {
    /// The locked claim file, until it is cleared.
    file: Option<File>,
    path: PathBuf,
    /// The file holds a note, this launch's or an interrupted one's.
    noted: bool,
    /// The note is this launch's: whatever was there before is overwritten.
    own: bool,
}

impl LaunchClaim {
    /// Claim `task` in the store at `state_dir`, with the note an interrupted launch left.
    pub fn take(state_dir: &Path, task: Uuid) -> Result<(Self, Option<LaunchNote>), ClaimError> {
        let failed = |error: io::Error| {
            ClaimError::Failed(format!("could not claim the task to launch it: {error}"))
        };
        let directory = state_dir.join(LAUNCHING_DIR);
        fsperm::ensure_private_dir(&directory).map_err(failed)?;
        let path = directory.join(format!("{task}.jsonl"));
        let _gate = open_gate(&directory).map_err(failed)?;
        let mut file = fsperm::open_lock_file(&path).map_err(failed)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Err(ClaimError::Taken),
            Err(std::fs::TryLockError::Error(error)) => return Err(failed(error)),
        }
        let mut content = Vec::new();
        file.read_to_end(&mut content).map_err(failed)?;
        // A process that died while writing left half a line: the one before it still holds.
        let note = String::from_utf8_lossy(&content)
            .lines()
            .rev()
            .find_map(|line| serde_json::from_str(line).ok());
        let held = Held {
            file: Some(file),
            path,
            noted: note.is_some(),
            own: false,
        };
        Ok((Self(Some(Arc::new(Mutex::new(held)))), note))
    }

    fn held(&self) -> Option<MutexGuard<'_, Held>> {
        let held = self.0.as_ref()?;
        Some(held.lock().unwrap_or_else(|gone| gone.into_inner()))
    }

    /// Note what this launch does next. Do it only once this succeeded.
    pub(super) fn note(&self, note: &LaunchNote) -> Result<(), String> {
        let Some(mut held) = self.held() else {
            return Ok(());
        };
        let own = std::mem::replace(&mut held.own, true);
        held.noted = true;
        let Some(file) = held.file.as_mut() else {
            return Ok(());
        };
        let write = |file: &mut File| -> io::Result<()> {
            if !own {
                file.set_len(0)?;
            }
            file.seek(SeekFrom::End(0))?;
            let mut line = serde_json::to_vec(note)?;
            line.push(b'\n');
            file.write_all(&line)
        };
        write(file).map_err(|error| format!("could not note the launch: {error}"))
    }

    /// The launch is recorded, or nothing of it is left to pick up: free the task.
    pub fn clear(&self) {
        if let Some(mut held) = self.held() {
            held.remove();
        }
    }
}

impl Held {
    fn remove(&mut self) {
        let Some(file) = self.file.take() else {
            return;
        };
        // Emptied first: a file that cannot be removed then notes nothing.
        let _ = file.set_len(0);
        let gate = self.path.parent().map(open_gate);
        // Closed before the removal: Windows keeps an open file's name.
        release(file);
        if let Some(Ok(_gate)) = gate {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if !self.noted {
            self.remove();
        } else if let Some(file) = self.file.take() {
            release(file);
        }
    }
}

/// Free a claim file's lock and close it. Closing alone is not enough: a program another thread
/// is starting shares the open file, and the lock with it, until it runs.
fn release(file: File) {
    let _ = file.unlock();
}

/// Take the directory's gate, waiting for whoever holds it: they open or remove one file.
fn open_gate(directory: &Path) -> io::Result<File> {
    let gate = fsperm::open_lock_file(&directory.join(GATE_FILE))?;
    gate.lock()?;
    Ok(gate)
}

/// A worktree of a project, by what an interrupted launch knew of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorktreeBy<'a> {
    Branch(&'a str),
    Path(&'a Path),
}

/// A worktree git lists and whose directory is there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedWorktree {
    pub path: PathBuf,
    /// Git keeps a worktree locked while it creates it.
    pub locked: bool,
}

/// What an interrupted launch left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Leftover {
    /// No worktree, and nothing that could still make one.
    Nothing,
    /// A worktree whose agent was never launched, with a workspace to launch it in.
    Worktree(Dispatch),
    /// The launch line went out: the agent may run.
    Agent(Dispatch),
}

/// Claim `job`'s task for a launch. Another launch may have finished since the job was checked,
/// so the dispatch the board holds now has to be the one it was checked with. Returns the note
/// of an interrupted launch when the task has not moved on from it.
pub(super) fn claim_job(
    job: &EligibleDispatch,
    host: &mut impl DispatchHost,
) -> Result<(LaunchClaim, Option<LaunchNote>), DispatchError> {
    let (claim, note) = host.claim_launch(job.id).map_err(|error| match error {
        ClaimError::Taken => DispatchError::AlreadyLaunching,
        ClaimError::Failed(reason) => DispatchError::Host(reason),
    })?;
    let stored = host.stored_dispatch(job.id).map_err(DispatchError::Store)?;
    if let Some(stored) = stored.filter(|stored| stored.as_ref() != job.checked_dispatch()) {
        return Err(match stored {
            Some(record) => DispatchError::AlreadyDispatched(record.worktree),
            None => DispatchError::Store(format!(
                "T{}'s dispatch is no longer in the store; nothing launched",
                job.number
            )),
        });
    }
    let note = note.filter(|note| note.replaces.as_ref() == job.checked_dispatch());
    Ok((claim, note))
}

/// Find out what `note`'s launch left. Refuses while its commands may still be running: what
/// they make next would be missed, and a second launch would run beside it.
pub(super) fn leftover(
    note: &LaunchNote,
    label: &str,
    host: &mut impl DispatchHost,
) -> Result<Leftover, DispatchError> {
    let mut record = note.record.clone();
    let settling = SystemTime::now()
        .duration_since(record.at)
        .is_ok_and(|age| age < SETTLING);
    let still_going = || {
        DispatchError::Host(
            "its last launch was interrupted moments ago and may still be finishing; try again \
             in half a minute"
                .into(),
        )
    };
    let by = match note.stage {
        LaunchStage::Creating => WorktreeBy::Branch(&note.record.branch),
        // Its agent may have switched branches since.
        LaunchStage::Launching => WorktreeBy::Path(Path::new(&note.record.worktree)),
    };
    let found = host
        .find_worktree(&note.project, by)
        .map_err(DispatchError::Host)?;
    let Some(worktree) = found else {
        return match settling {
            true => Err(still_going()),
            false => Ok(Leftover::Nothing),
        };
    };
    match note.stage {
        LaunchStage::Creating if worktree.locked => Err(DispatchError::Host(format!(
            "git is still creating {} for a launch that was interrupted; try again when it has \
             finished, or remove a stopped one with git worktree remove -f -f \"{}\"",
            worktree.path.display(),
            worktree.path.display()
        ))),
        LaunchStage::Creating => {
            // Opening a worktree that is open already answers with its workspace.
            let opened = host
                .open_worktree(&note.project, &worktree.path, label)
                .map_err(DispatchError::Host)?;
            record.worktree = opened.path.to_string_lossy().into_owned();
            record.session = opened.workspace_id;
            Ok(Leftover::Worktree(record))
        }
        LaunchStage::Launching => {
            match host
                .launched_session(&record, &note.agent)
                .map_err(DispatchError::Host)?
            {
                Some(session) => {
                    record.session = session;
                    Ok(Leftover::Agent(record))
                }
                None if settling => Err(still_going()),
                None => Ok(Leftover::Worktree(record)),
            }
        }
    }
}

/// Before a cleanup of `id`: put a launch that was interrupted on its task, so the cleanup finds
/// what it left and holds it to the same checks as any dispatch. Changes nothing when no launch
/// was interrupted.
pub fn record_interrupted(
    store: &TaskStore,
    local: &mut DomainState,
    id: Uuid,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<(), CleanupError> {
    let Some(task) = local.get(id) else {
        return Ok(());
    };
    let (held, label) = (
        task.dispatch.clone(),
        workspace_label(task.number.unwrap_or_default(), &task.title),
    );
    let (claim, note) = host.claim_launch(id).map_err(|error| {
        CleanupError::Host(match error {
            ClaimError::Taken => DispatchError::AlreadyLaunching.to_string(),
            ClaimError::Failed(reason) => reason,
        })
    })?;
    let Some(note) = note else {
        return Ok(());
    };
    if note.replaces != held {
        claim.clear();
        return Ok(());
    }
    if host_kind.agent_host() != Some(note.record.host) {
        return Err(CleanupError::OtherHost(note.record.host));
    }
    let left = leftover(&note, &label, host).map_err(|error| match error {
        DispatchError::Host(reason) => CleanupError::Host(reason),
        error => CleanupError::Host(error.to_string()),
    })?;
    if let Leftover::Worktree(found) | Leftover::Agent(found) = left {
        let ((), saved) = record::save_recording(store, local, found, |state, found| {
            let current = state.get(id).map(|task| &task.dispatch);
            if current == Some(&note.replaces) {
                state
                    .record_dispatch_keeping_undo(id, found)
                    .expect("the task was just read");
            }
        });
        saved.map_err(|error| CleanupError::Store(error.to_string()))?;
    }
    claim.clear();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A copy of the open file stands in for a program that another thread is just starting.
    #[test]
    fn a_dropped_claim_is_free_while_a_starting_program_shares_its_file() {
        let directory = std::env::temp_dir().join(format!("tsk-claim-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&directory).expect("state dir");
        let task = Uuid::new_v4();
        let (claim, _) = LaunchClaim::take(&directory, task).expect("claim");
        let shared = {
            let mut held = claim.held().expect("a real claim");
            held.noted = true;
            held.file.as_ref().expect("open").try_clone().expect("copy")
        };
        drop(claim);
        let next = LaunchClaim::take(&directory, task).map(drop);
        drop(shared);
        std::fs::remove_dir_all(&directory).expect("clean up");
        assert_eq!(next, Ok(()));
    }
}
