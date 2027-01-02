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
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domain::{Dispatch, DomainState, HumanStatus, Task};
use crate::fsperm;
use crate::store::{StoreError, TaskStore};

use super::{
    check::{checkouts_here, project_there, status_touched, EligibleDispatch},
    cleanup::CleanupError,
    exec::{look_up, FoundLaunch, LaunchAck},
    launch::LaunchUndo,
    naming::workspace_label,
    record,
    system::in_place::is_project_folder,
    AgentNaming, DispatchError, DispatchHost, HostKind,
};

/// Where launch claims live, beside the store.
const LAUNCHING_DIR: &str = "launching";

/// Held while a claim file is opened or removed, never while a launch runs: without it, a
/// process could lock a file another one just removed, and a third could claim the same task.
const GATE_FILE: &str = "gate.lock";

/// Under [`LAUNCHING_DIR`]: one file for each launch request that is over, of a board on another
/// machine.
const OVER_DIR: &str = "over";

/// How long a request that is over is remembered. One that comes later than this was sent over a
/// connection that ended long ago.
const REMEMBERED: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// How many requests that launched nothing are remembered at most. Whoever is at the other end may name
/// any number of them, and hears from then on that no more can be ended.
pub(super) const REMEMBERED_NOTHING: usize = 256;

/// How long after its note the commands of an interrupted launch may go on unseen. They run in
/// their own process group, so what stopped tsk did not stop them. Twice the time tsk itself
/// gives a host to answer.
pub(super) const SETTLING: Duration = Duration::from_secs(30);

/// How often a launch that waits its turn tries again.
const TURN_POLL: Duration = Duration::from_millis(100);

/// How far a launch got, noted before each step that leaves something behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchStage {
    /// The worktree is being created, at the record's path on its branch. Its workspace is
    /// unknown.
    Creating,
    /// The worktree is there and no agent runs in it: the launch failed or was taken back.
    Created,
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
    /// The launcher's own name ([`DispatchHost::write_launcher`]), empty before there is one.
    pub launcher: String,
    /// The naming still owed to the agent once its record is saved.
    pub naming: Option<AgentNaming>,
    /// The tabs that carried the agent's name before the launch opened its own, so none of them
    /// is taken for it. `None` when the host could not say.
    pub tabs_before: Option<Vec<String>>,
    /// What the launch made, for whoever takes it back after this process. `None` before it is
    /// known, and in a note from before this was kept.
    #[serde(default)]
    pub undo: Option<LaunchUndo>,
}

/// Why a task could not be claimed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimError {
    /// Another launch of this task is under way.
    Taken,
    Failed(String),
}

impl From<ClaimError> for DispatchError {
    fn from(error: ClaimError) -> Self {
        match error {
            ClaimError::Taken => Self::AlreadyLaunching,
            ClaimError::Failed(reason) => Self::Host(reason),
        }
    }
}

/// This process's claim on one task's launch. Clones share it. Dropped without
/// [`Self::clear`], it leaves its note for the next launch to pick up.
///
/// Any two compare equal: a claim says who may launch, not what was launched.
#[derive(Debug, Clone, Default)]
pub struct LaunchClaim {
    held: Option<Arc<Mutex<Held>>>,
    /// The machine that launched, which keeps a claim of its own until it hears of the record.
    ack: Option<LaunchAck>,
}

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
    /// What the file says, as last read or written.
    last: Option<LaunchNote>,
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
        let note = last_note(&content);
        let held = Held {
            file: Some(file),
            path,
            noted: note.is_some(),
            last: note.clone(),
        };
        let claim = Self {
            held: Some(Arc::new(Mutex::new(held))),
            ack: None,
        };
        Ok((claim, note))
    }

    /// The same claim, for a launch that `ack` tells another machine about.
    pub(super) fn answering(self, ack: LaunchAck) -> Self {
        Self {
            ack: Some(ack),
            ..self
        }
    }

    /// The same claim, for the launch `other` answers for.
    pub(super) fn answering_as(self, other: &Self) -> Self {
        Self {
            ack: other.ack.clone(),
            ..self
        }
    }

    fn held(&self) -> Option<MutexGuard<'_, Held>> {
        let held = self.held.as_ref()?;
        Some(held.lock().unwrap_or_else(|gone| gone.into_inner()))
    }

    /// Note what this launch does next. Do it only once this succeeded. The note is added below
    /// the ones before it, an interrupted launch's included: one that cannot be written whole
    /// costs none of them.
    pub(super) fn note(&self, note: &LaunchNote) -> Result<(), String> {
        let Some(mut held) = self.held() else {
            return Ok(());
        };
        held.noted = true;
        held.last = Some(note.clone());
        let Some(file) = held.file.as_mut() else {
            return Ok(());
        };
        let write = |file: &mut File| -> io::Result<()> {
            file.seek(SeekFrom::End(0))?;
            // On a line of its own, whatever half a line is there already.
            let line = format!("\n{}\n", serde_json::to_string(note)?);
            file.write_all(line.as_bytes())
        };
        write(file).map_err(|error| format!("could not note the launch: {error}"))
    }

    /// Leave the last note for the next launch, at `stage`, as of now: what this launch asked for
    /// may still happen, and the time it is given for that starts here, not when it was asked.
    /// When it cannot be written, the note before it stands.
    pub(super) fn leave(&self, stage: LaunchStage) -> Result<(), String> {
        self.renote(|note| {
            note.stage = stage;
            note.record.at = SystemTime::now();
        })
    }

    /// Note that the launch got its workspace, `session`.
    pub(super) fn note_session(&self, session: &str) -> Result<(), String> {
        self.renote(|note| {
            note.stage = LaunchStage::Created;
            note.record.session = session.to_string();
        })
    }

    /// Note the last note again with a change, if there is one.
    fn renote(&self, change: impl FnOnce(&mut LaunchNote)) -> Result<(), String> {
        let last = self.held().and_then(|held| held.last.clone());
        let Some(mut note) = last else {
            return Ok(());
        };
        change(&mut note);
        self.note(&note)
    }

    /// From here on no note can be written, as on a full disk.
    #[cfg(test)]
    pub(super) fn fail_notes(&self) {
        let mut held = self.held().expect("a real claim");
        held.file = Some(File::open(&held.path).expect("read only"));
    }

    /// What the note says is dealt with: drop it, and keep the claim for the launch that goes on.
    pub(super) fn settled(&self) {
        let Some(mut held) = self.held() else {
            return;
        };
        if held
            .file
            .as_ref()
            .is_some_and(|file| file.set_len(0).is_ok())
        {
            held.noted = false;
            held.last = None;
        }
    }

    /// The launch's record is saved: free the task, here and on the machine that launched. Only
    /// after the store's lock is released.
    pub fn recorded(&self) {
        self.clear();
        if let Some(ack) = &self.ack {
            ack.send();
        }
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

/// A launch of another task in the same store.
pub(super) struct OtherLaunch {
    pub(super) task: Uuid,
    /// It runs right now. Else it was interrupted.
    pub(super) running: bool,
    /// It may have a note that cannot be read: Windows lets nobody read a locked file.
    pub(super) unread: bool,
    pub(super) note: Option<LaunchNote>,
}

/// The launches of other tasks than `task` in the store at `state_dir`, with what each last noted.
pub(super) fn others_launching(state_dir: &Path, task: Uuid) -> Result<Vec<OtherLaunch>, String> {
    let failed = |error: io::Error| format!("could not read the launches under way: {error}");
    let directory = state_dir.join(LAUNCHING_DIR);
    let entries = match std::fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(failed(error)),
    };
    let mut found = Vec::new();
    for entry in entries {
        let path = entry.map_err(failed)?.path();
        let id = path
            .file_name()
            .and_then(|name| name.to_str()?.strip_suffix(".jsonl"))
            .and_then(|id| id.parse::<Uuid>().ok());
        let Some(id) = id.filter(|id| *id != task) else {
            continue;
        };
        let _gate = open_gate(&directory).map_err(failed)?;
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(failed(error)),
        };
        let running = match file.try_lock_shared() {
            Ok(()) => false,
            Err(std::fs::TryLockError::WouldBlock) => true,
            Err(std::fs::TryLockError::Error(error)) => return Err(failed(error)),
        };
        let mut content = Vec::new();
        let read = file.read_to_end(&mut content);
        let unread = running && read.is_err();
        if !running {
            release(file);
            read.map_err(failed)?;
        }
        found.push(OtherLaunch {
            task: id,
            running,
            unread,
            note: last_note(&content),
        });
    }
    Ok(found)
}

/// A process that died while writing left half a line: the one before it still holds.
fn last_note(content: &[u8]) -> Option<LaunchNote> {
    String::from_utf8_lossy(content)
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str(line).ok())
}

/// Take the directory's gate, waiting for whoever holds it: they open or remove one file.
fn open_gate(directory: &Path) -> io::Result<File> {
    let gate = fsperm::open_lock_file(&directory.join(GATE_FILE))?;
    gate.lock()?;
    Ok(gate)
}

/// Whether the launch request `operation` is over, with the record of what it launched.
pub(super) fn operation_over(
    state_dir: &Path,
    operation: Uuid,
) -> Result<Option<Option<Dispatch>>, String> {
    match std::fs::read(over_file(state_dir, operation)) {
        Ok(content) => serde_json::from_slice(&content)
            .map(Some)
            .map_err(|error| format!("could not read what became of a launch: {error}")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("could not read what became of a launch: {error}")),
    }
}

/// Remember that the launch request `operation` is over, and forget the ones long past. Asked
/// again, however late, it launches nothing. Call it under the claim on its task.
///
/// Fails when too many that launched nothing are remembered already. None of those is ever let go for
/// another one: its request may still be on its way.
pub(super) fn end_operation(
    state_dir: &Path,
    operation: Uuid,
    launched: Option<&Dispatch>,
) -> Result<(), String> {
    let write = || -> io::Result<()> {
        let path = over_file(state_dir, operation);
        let directory = path.parent().expect("the file has a directory");
        let launching = state_dir.join(LAUNCHING_DIR);
        fsperm::ensure_private_dir(&launching)?;
        fsperm::ensure_private_dir(directory)?;
        // One at a time, or together they would be too many.
        let _gate = open_gate(&launching)?;
        let mut nothing = 0;
        for entry in std::fs::read_dir(directory)?.flatten() {
            let Ok(file) = entry.metadata() else { continue };
            let age = file.modified().ok().and_then(|at| at.elapsed().ok());
            if age.is_some_and(|age| age > REMEMBERED) {
                let _ = std::fs::remove_file(entry.path());
            } else if file.len() == NOTHING.len() as u64 {
                nothing += 1;
            }
        }
        if launched.is_none() {
            if path.exists() {
                return Ok(());
            }
            if nothing >= REMEMBERED_NOTHING {
                return Err(io::Error::other(
                    "too many unanswered launch lookups remembered",
                ));
            }
        }
        // Written whole or not at all: half a file would read as no answer for good.
        let part = path.with_extension("part");
        let mut file = fsperm::open_lock_file(&part)?;
        file.set_len(0)?;
        file.write_all(&serde_json::to_vec(&launched)?)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&part, &path)
    };
    write().map_err(|error| format!("could not note what became of the launch: {error}"))
}

/// What the file of a request says that launched nothing.
const NOTHING: &str = "null";

fn over_file(state_dir: &Path, operation: Uuid) -> PathBuf {
    let directory = state_dir.join(LAUNCHING_DIR).join(OVER_DIR);
    directory.join(format!("{operation}.json"))
}

/// The worktree an interrupted launch made, by what is known of it. Never by its branch alone:
/// that one may be checked out in the user's own checkout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorktreeBy<'a> {
    pub path: &'a Path,
    /// The branch it was made on. `None` once an agent may have switched it.
    pub branch: Option<&'a str>,
}

/// A worktree git lists and whose directory is there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedWorktree {
    pub path: PathBuf,
    /// Git keeps a worktree locked while it creates it.
    pub locked: bool,
    /// The commit that is checked out there.
    pub head: Option<String>,
}

/// A task as the store holds it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredTask {
    /// There is no store to ask. An open board still holds its tasks, and its next save writes
    /// them back.
    NoStore,
    /// The store no longer has the task.
    Gone,
    Held(Box<Task>),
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

/// Claim `job`'s task for a launch, waiting for another launch of it when the job says so. The
/// job was checked before the claim, maybe minutes ago, so the task has to be what it was then
/// ([`still_to_launch`]). Returns the note of an interrupted launch when the task has not moved
/// on from it.
pub(super) fn claim_job(
    job: &EligibleDispatch,
    host: &mut impl DispatchHost,
) -> Result<(LaunchClaim, Option<LaunchNote>), DispatchError> {
    let asked = Instant::now();
    let taken = loop {
        match host.claim_launch(job.id) {
            Err(ClaimError::Taken) if asked.elapsed() < job.waits_for_turn() => {
                std::thread::sleep(TURN_POLL);
            }
            taken => break taken,
        }
    };
    let (claim, note) = taken?;
    if let Some(asked) = &job.asked {
        // The board gave this request up, or heard its answer, before it got here.
        let over = host.operation_over(asked.operation_id);
        if over.map_err(DispatchError::Host)?.is_some() {
            return Err(DispatchError::Host("that launch request is over".into()));
        }
    }
    check_stored(job, host)?;
    let note = note.filter(|note| note.replaces.as_ref() == job.checked_dispatch());
    Ok((claim, note))
}

/// Whether the task as the store holds it now is still one to launch `job` for.
pub(super) fn check_stored(
    job: &EligibleDispatch,
    host: &mut impl DispatchHost,
) -> Result<(), DispatchError> {
    match host.stored_task(job.id).map_err(DispatchError::Store)? {
        StoredTask::NoStore => {
            if job
                .released
                .as_ref()
                .is_some_and(|turn| !same_launch_words(&turn.started, &job.task))
            {
                return Err(DispatchError::Host(format!(
                    "T{} was edited just before its launch; nothing launched",
                    job.number
                )));
            }
            Ok(())
        }
        StoredTask::Gone => Err(DispatchError::UnknownTask),
        StoredTask::Held(stored) => still_to_launch(job, &stored),
    }
}

/// Whether `a` and `b` carry identical prompt-facing words and records for a released launch.
fn same_launch_words(a: &Task, b: &Task) -> bool {
    (&a.title, &a.notes, &a.steps, &a.base, a.checkout)
        == (&b.title, &b.notes, &b.steps, &b.base, b.checkout)
        && (&a.artifacts, &a.block, &a.past_blocks) == (&b.artifacts, &b.block, &b.past_blocks)
}

/// Whether the `stored` task is still one to launch `job` for: not dispatched, finished, or put
/// away since the job was checked, and its project, machine and agent the same. A task a done started is
/// held to how that done left it, since the job may have been checked long after: it must not
/// have been given a status since either. One a person started launches, and keeps the status.
fn still_to_launch(job: &EligibleDispatch, stored: &Task) -> Result<(), DispatchError> {
    let started = job.released.as_ref().map(|turn| &turn.started);
    let decided_on = [&job.task, started.unwrap_or(&job.task)];
    if stored.dispatch.as_ref() != job.checked_dispatch() {
        return Err(match &stored.dispatch {
            Some(record) => DispatchError::AlreadyDispatched(record.worktree.clone()),
            None => DispatchError::Store(format!(
                "T{}'s dispatch is no longer in the store; nothing launched",
                job.number
            )),
        });
    }
    let changed = |what: &str| {
        DispatchError::Host(format!(
            "T{} {what} just before its launch; nothing launched",
            job.number
        ))
    };
    if stored.soft_deleted {
        Err(DispatchError::SoftDeletedTask)
    } else if stored.archived {
        Err(DispatchError::ArchivedTask)
    } else if stored.status == HumanStatus::Done {
        Err(DispatchError::DoneTask)
    } else if decided_on.iter().any(|task| task.scope != stored.scope) {
        Err(changed("moved to another project"))
    } else if decided_on.iter().any(|task| task.env != stored.env) {
        Err(changed("moved to another machine"))
    } else if decided_on
        .iter()
        .any(|task| task.agent_assignee() != stored.agent_assignee())
    {
        Err(changed("was reassigned"))
    } else if started.is_some_and(|started| status_touched(started, stored)) {
        Err(changed("was given a status"))
    } else if started.is_some_and(|started| {
        !same_launch_words(started, stored) || !same_launch_words(started, &job.task)
    }) {
        Err(changed("was edited"))
    } else {
        Ok(())
    }
}

impl LaunchNote {
    /// The worktree this launch made, or was making.
    pub(super) fn worktree(&self) -> WorktreeBy<'_> {
        WorktreeBy {
            path: Path::new(&self.record.worktree),
            branch: (self.stage == LaunchStage::Creating).then_some(self.record.branch.as_str()),
        }
    }

    /// What this launch left in `self.project`, for a task that belongs to another project now:
    /// nothing there is the task's to use or remove. `None` when git lists no worktree of it.
    pub(super) fn left_elsewhere(&self, host: &mut impl DispatchHost) -> Option<String> {
        let mut by = self.worktree();
        let in_folder = is_project_folder(&self.project, by.path);
        if in_folder {
            // The folder is always there: only the branch says that the launch left something.
            by.branch = Some(&self.record.branch);
        }
        let found = host.find_worktree(&self.project, by).ok()??;
        if in_folder {
            return Some(format!(
                "an interrupted launch left {} checked out in {}, the task's project then; stop \
                 any agent there and switch back",
                self.record.branch,
                self.project.display()
            ));
        }
        Some(format!(
            "an interrupted launch left {} in {}, the task's project then; stop any agent there \
             and remove it with git worktree remove",
            found.path.display(),
            self.project.display()
        ))
    }
}

/// Find out what `note`'s launch left. Refuses while its commands may still be running: what
/// they make next would be missed, and a second launch would run beside it.
pub(super) fn leftover(
    claim: &LaunchClaim,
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
    let found = host
        .find_worktree(&note.project, note.worktree())
        .map_err(DispatchError::Host)?;
    let Some(worktree) = found else {
        return match note.stage {
            LaunchStage::Creating | LaunchStage::Launching if settling => Err(still_going()),
            _ => Ok(Leftover::Nothing),
        };
    };
    match note.stage {
        LaunchStage::Creating if worktree.locked => Err(DispatchError::Host(format!(
            "git is still creating {} for a launch that was interrupted; try again when it has \
             finished, or remove a stopped one with git worktree remove -f -f \"{}\"",
            worktree.path.display(),
            worktree.path.display()
        ))),
        LaunchStage::Creating | LaunchStage::Created => {
            // Whoever noted that may have stopped before the launcher went.
            retire_launcher(host, &note.launcher)?;
            // The project's own folder gets a new workspace each time: go on in the one it has.
            let in_folder = is_project_folder(&note.project, &worktree.path);
            if in_folder && !record.session.is_empty() && host.root_pane(&record.session).is_ok() {
                return Ok(Leftover::Worktree(record));
            }
            // Opening a worktree that is open already answers with its workspace.
            let opened = host
                .open_worktree(&note.project, &worktree.path, label)
                .map_err(DispatchError::Host)?;
            record.worktree = opened.path.to_string_lossy().into_owned();
            record.session = opened.workspace_id;
            if in_folder && !record.session.is_empty() {
                // The launch may still be refused: the next one goes on in this workspace.
                let _ = claim.note_session(&record.session);
            }
            Ok(Leftover::Worktree(record))
        }
        // Its launcher deletes itself as the agent starts: while it is there, none has, and no
        // tab of that name is this launch's.
        LaunchStage::Launching if host.launcher_unused(&note.launcher) => match settling {
            true => Err(still_going()),
            false => {
                // Noted first: a note of a launch without its launcher says that an agent started.
                claim
                    .leave(LaunchStage::Created)
                    .map_err(DispatchError::Host)?;
                retire_launcher(host, &note.launcher)?;
                Ok(Leftover::Worktree(record))
            }
        },
        LaunchStage::Launching => {
            match host.launched_session(note).map_err(DispatchError::Host)? {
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

/// Take away a launcher that never ran, so whatever may still open finds nothing to run. Refuses
/// while it cannot: a second launch would run beside that one.
fn retire_launcher(host: &mut impl DispatchHost, launcher: &str) -> Result<(), DispatchError> {
    if host.launcher_unused(launcher) {
        host.remove_launcher(launcher);
        if host.launcher_unused(launcher) {
            return Err(DispatchError::Host(
                "could not remove the launcher of an interrupted launch, which may still start \
                 its agent; check the launchers folder in the state directory"
                    .into(),
            ));
        }
    }
    Ok(())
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
    let (claim, note) = host.claim_launch(id).map_err(|error| {
        CleanupError::Host(match error {
            ClaimError::Taken => DispatchError::AlreadyLaunching.to_string(),
            ClaimError::Failed(reason) => reason,
        })
    })?;
    let Some(note) = note else {
        return Ok(());
    };
    // Read under the claim: a launch may have been recorded since `local` was loaded, and the
    // note may be of one after it.
    match store.load() {
        Ok(fresh) => *local = fresh,
        Err(StoreError::Missing { .. }) => {}
        Err(error) => return Err(CleanupError::Store(error.to_string())),
    }
    let Some(task) = local.get(id) else {
        return Ok(());
    };
    if note.replaces != task.dispatch {
        claim.clear();
        return Ok(());
    }
    if let Some(env) = &note.record.env {
        // Asked of another machine, which knows what became of it.
        let found = look_up(
            &note,
            id,
            task.number.unwrap_or_default(),
            &task.title,
            host,
        )
        .map_err(|error| CleanupError::Host(error.to_string()))?;
        let launched = match found {
            FoundLaunch::Launched(launched) | FoundLaunch::Worktree(launched) => launched,
            FoundLaunch::Nothing => {
                claim.clear();
                return Ok(());
            }
        };
        if !project_there(local, &task.scope, env).is_ok_and(|now| now == note.project) {
            return Err(CleanupError::Host(format!(
                "an interrupted launch left {} in {}, the task's project then; stop any agent \
                 there and remove it with git worktree remove on that machine",
                launched.record.worktree,
                note.project.display()
            )));
        }
        save_interrupted(store, local, id, &note, launched.record)?;
        claim.clear();
        launched.claim.recorded();
        return Ok(());
    }
    if !checkouts_here(local, &task.scope).contains(&note.project) {
        return match note.left_elsewhere(host) {
            Some(left) => Err(CleanupError::Host(left)),
            None => Ok(()),
        };
    }
    let label = workspace_label(task.number.unwrap_or_default(), &task.title);
    if host_kind.agent_host() != Some(note.record.host) {
        return Err(CleanupError::OtherHost(note.record.host));
    }
    let left = leftover(&claim, &note, &label, host).map_err(|error| match error {
        DispatchError::Host(reason) => CleanupError::Host(reason),
        error => CleanupError::Host(error.to_string()),
    })?;
    if let Leftover::Worktree(found) | Leftover::Agent(found) = left {
        save_interrupted(store, local, id, &note, found)?;
    }
    claim.clear();
    Ok(())
}

/// Record what `note`'s launch left, unless the task was dispatched since.
fn save_interrupted(
    store: &TaskStore,
    local: &mut DomainState,
    id: Uuid,
    note: &LaunchNote,
    found: Dispatch,
) -> Result<(), CleanupError> {
    let ((), saved) = record::save_recording(store, local, found, |state, found| {
        let current = state.get(id).map(|task| &task.dispatch);
        if current == Some(&note.replaces) {
            state
                .record_dispatch_keeping_undo(id, found)
                .expect("the task was just read");
        }
    });
    saved.map_err(|error| CleanupError::Store(error.to_string()))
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
