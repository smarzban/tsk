//! What a device does while its Home is out of reach. It shows the board as it came last, makes
//! changes on that by Home's own rules, and keeps them to be sent once Home is there again: the
//! oldest first, each as it was made.
//!
//! Home knows a change again by its id, so one whose answer was lost is sent again and is there
//! once. One that Home does not take stays the first in the queue, and those behind it wait too:
//! what someone else changed as well, or what this device may no longer do, is for a person to
//! settle ([`super::sync`]). None is dropped by itself, and none is sent past another.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde_json::{json, Value};
use uuid::Uuid;

use super::copy::{other_version, HomeBoard};
use super::sync::can_keep_mine;
use super::{Client, Failure};
use crate::age::format_age;
use crate::cli::serve::rpc::change::{Change, Changes, Replay, TaskRef};
use crate::cli::serve::rpc::merge::{added, on_record_of, touches, Conflict, Field, TaskBase};
use crate::cli::serve::rpc::view::{as_seen_by, BoardView, ReleasedView, TaskView};
use crate::cli::serve::rpc::{rehearse, Applied, Replayed};
use crate::devices::HomeCredentials;
use crate::domain::{Block, Handle, HandleNames, TaskEvent};
use crate::homes::ResolvedHome;
use crate::spool::{
    delivered, enqueue, note_entry, note_retry, note_stopped, number_past, read_mirror, read_spool,
    set_mirror, spool_stamp, with_send_lock, Link, Mirror, NewChange, QueuedChange, Refusal, Spool,
    Stopped,
};

/// What a change is stopped with that someone else overtook.
pub(super) const CONFLICT: &str = "sync-conflict";

/// What Home refuses a change with for a reason that has nothing to do with it, or that ends by
/// itself. It is sent again, and nobody has to settle anything.
const PASSING: [&str; 7] = [
    "store-error",
    "busy",
    "too-long",
    "protocol-mismatch",
    "board-generation-mismatch",
    "revoked",
    "board-restored",
];

/// Keeps the board of one Home on this machine, and the changes for it.
#[derive(Debug, Clone)]
pub(crate) struct Keeper {
    state_dir: PathBuf,
    link: Link,
}

/// The board as it is kept here, with the changes that wait on it.
#[derive(Debug, Clone)]
pub(crate) struct Kept {
    pub(crate) board: HomeBoard,
    /// When it came.
    pub(crate) at: Option<SystemTime>,
    /// How many changes wait.
    pub(crate) waiting: usize,
}

impl Kept {
    /// How old it is, and what waits, for one line.
    pub(crate) fn told(&self) -> String {
        let age = self.at.map(|at| format_age(SystemTime::now(), at));
        let from = age.map_or_else(String::new, |age| format!(" from {age} ago"));
        match self.waiting {
            0 => format!("the board{from}"),
            waiting => format!("the board{from}, {} to be sent", changes(waiting)),
        }
    }
}

fn changes(count: usize) -> String {
    match count {
        1 => "1 change".into(),
        count => format!("{count} changes"),
    }
}

/// What to make on the board that is kept here, and the names its new tasks were given with it.
pub(crate) type ToMake = (Changes, HandleNames);

/// What came of a change that was kept.
pub(crate) struct Queued<T> {
    pub(crate) made: T,
    pub(crate) kept: Kept,
    /// The tasks with a number that a completion started.
    pub(crate) released: Vec<ReleasedView>,
}

/// What came of sending the changes that waited.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Sent {
    pub(crate) count: usize,
    /// The numbers that tasks have now, by what they were called here.
    pub(crate) named: Vec<(String, u64)>,
    /// How many still wait, and why Home did not take the first.
    pub(crate) stuck: Option<(usize, String)>,
    /// Someone has to settle what comes of the first one.
    pub(crate) stopped: bool,
}

impl Sent {
    /// Each as one line, for whoever gave the command. `home` is what people call Home.
    pub(crate) fn told(&self, home: &str) -> Vec<String> {
        let mut told = Vec::new();
        if self.count > 0 {
            let named = self.named.iter();
            let named: Vec<_> = named.map(|(is, now)| format!("{is} is T{now}")).collect();
            told.push(match named.is_empty() {
                true => format!("sent {} to {home}", changes(self.count)),
                false => format!(
                    "sent {} to {home}: {}",
                    changes(self.count),
                    named.join(", ")
                ),
            });
        }
        if let Some((waiting, why)) = &self.stuck {
            told.push(format!(
                "{} made here still to be sent; {home} did not take the first: {why}{}",
                changes(*waiting),
                if self.stopped {
                    "; tsk sync status shows it"
                } else {
                    ""
                }
            ));
        }
        told
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        refused("store-error", error.to_string())
    }
}

fn refused(code: &str, message: impl Into<String>) -> Failure {
    Failure::Refused {
        code: code.into(),
        message: message.into(),
    }
}

/// What Home refuses a device with that it lets in no more.
pub(super) const ENDED: [&str; 2] = ["revoked", "board-restored"];

/// What is refused for a file, a queue or a length that was in the way, here or at Home. It says
/// nothing against showing the board that is open.
pub(super) const IN_THE_WAY: [&str; 4] = ["store-error", "busy", "too-long", "home-unreachable"];

fn refused_as(refusal: &Refusal) -> Failure {
    refused(&refusal.code, refusal.message.as_str())
}

/// This machine is no longer the device it was as the command began.
fn joined_another() -> Failure {
    refused("not-joined", "this machine joined another Home meanwhile")
}

impl Keeper {
    pub(crate) fn new(state_dir: impl Into<PathBuf>, credentials: &HomeCredentials) -> Self {
        Self {
            state_dir: state_dir.into(),
            link: Link::of(credentials),
        }
    }

    pub(super) fn spool(&self) -> Result<Spool, Failure> {
        let spool = read_spool(&self.state_dir)?;
        spool
            .filter(|spool| spool.link == self.link)
            .ok_or_else(joined_another)
    }

    /// Ask Home for the board, and keep it. The failure beside it is why it is not kept: the board
    /// is as good without that.
    pub(crate) fn board(
        &self,
        client: &Client,
        timeout: Duration,
    ) -> Result<(HomeBoard, Option<Failure>), Failure> {
        // Before Home is asked: what it answered by now is in the board that it sends then.
        let spool = self.spool();
        self.take(client.call("board", json!({}), timeout)?, spool)
    }

    /// [`Self::board`]. `None` when nobody had answered by the end of `timeout`.
    pub(crate) fn board_within(
        &self,
        client: &Client,
        timeout: Duration,
    ) -> Result<Option<HomeBoard>, Failure> {
        let spool = self.spool();
        let answer = client.call_within("board", timeout)?;
        let board = answer.map(|answer| self.take(answer, spool)).transpose()?;
        Ok(board.map(|(board, _)| board))
    }

    /// Keep the board in `answer`. `spool` is from before it was asked for.
    pub(super) fn take(
        &self,
        answer: Value,
        spool: Result<Spool, Failure>,
    ) -> Result<(HomeBoard, Option<Failure>), Failure> {
        let document = answer.to_string();
        let view: BoardView = serde_json::from_value(answer).map_err(|_| other_version())?;
        let same = view.generation == self.link.board_generation;
        let named = spool.as_ref().ok().filter(|_| same).map(names);
        let kept = spool.and_then(|spool| {
            if !same {
                return Err(refused("board-restored", "the board is another one by now"));
            }
            let mirror = Mirror {
                link: self.link.clone(),
                revision: view.revision,
                applied_seq: spool.outbox.answered(),
                at: None,
                document,
            };
            match set_mirror(&self.state_dir, &mirror)? {
                true => Ok(()),
                false => Err(joined_another()),
            }
        });
        let mut board = HomeBoard::of(view);
        // Whether it can be kept or not, somebody may have written down what a task was called.
        board.state.set_handles(named.unwrap_or_default());
        Ok((board, kept.err()))
    }

    /// The board that is kept here, for a Home that `away` says is out of reach.
    pub(crate) fn kept(&self, away: &Failure) -> Result<Kept, Failure> {
        let spool = self.spool()?;
        lay_over(&spool)?.ok_or_else(|| away.clone())
    }

    /// Home let this device in: an earlier refusal is over.
    pub(crate) fn entered(&self) {
        // What it leaves behind only refuses more than it has to, until the next time.
        let _ = note_entry(&self.state_dir, &self.link, None);
    }

    /// What `failure`, the end of a try to reach Home, comes to. That Home no longer lets this
    /// device in is noted, and stays so while Home is out of reach: nobody opens what is kept by
    /// leaving the network.
    pub(crate) fn heard(&self, failure: Failure) -> Failure {
        match &failure {
            Failure::Refused { code, message } if ENDED.contains(&code.as_str()) => {
                let refused = Some((code.as_str(), message.as_str()));
                let _ = note_entry(&self.state_dir, &self.link, refused);
                failure
            }
            Failure::Refused { .. } => failure,
            Failure::Away(_) | Failure::Unanswered(_) => {
                let spool = self.spool().ok();
                let refused = spool.and_then(|spool| spool.refusal);
                refused.map_or(failure, |refusal| refused_as(&refusal))
            }
        }
    }

    /// Why some of the names that tasks were given here may be missing.
    pub(crate) fn names_broken(&self) -> Option<String> {
        self.spool().ok()?.aliases_broken
    }

    /// Moves whenever [`Self::kept`] may answer differently.
    pub(crate) fn stamp(&self) -> u64 {
        spool_stamp(&self.state_dir)
    }

    /// How many changes wait to be sent.
    pub(crate) fn waiting(&self) -> usize {
        self.spool()
            .map_or(0, |spool| spool.outbox.undelivered().count())
    }

    /// Have `make` say what to change on the board that is kept here, and keep that to be sent.
    /// Nothing else changes it meanwhile.
    pub(crate) fn queue<T, E: From<Failure>>(
        &self,
        make: impl FnOnce(&HomeBoard) -> Result<(T, Option<ToMake>), E>,
    ) -> Result<Queued<T>, E> {
        let queued = enqueue(&self.state_dir, &self.link, |spool| {
            let nothing = || refused("home-unreachable", "no board is kept here");
            let kept = lay_over(spool)?.ok_or_else(nothing)?;
            let (made, change) = make(&kept.board)?;
            let Some((changes, names)) = change else {
                let released = Vec::new();
                return Ok((
                    Queued {
                        made,
                        kept,
                        released,
                    },
                    None,
                ));
            };
            let (kept, change, released) = queue_on(kept, &changes, names)?;
            Ok((
                Queued {
                    made,
                    kept,
                    released,
                },
                Some(change),
            ))
        });
        queued.map_err(Failure::from)?.ok_or_else(joined_another)?
    }

    /// Send what waits, the oldest first. An error is a Home that went away again, or never said
    /// whether it took one: that one is sent again the next time.
    pub(crate) fn send_waiting(&self, client: &Client, timeout: Duration) -> Result<Sent, Failure> {
        if self.spool()?.outbox.undelivered().next().is_none() {
            return Ok(Sent::default());
        }
        self.alone(|| {
            let mut sent = Sent::default();
            loop {
                let spool = self.spool()?;
                let mut waiting = spool.outbox.undelivered();
                let Some(next) = waiting.next() else {
                    return Ok(sent);
                };
                if next.stopped.is_some() {
                    // Home may take it this time, and the answer be lost. Nobody may then be told
                    // that it was dropped.
                    note_retry(&self.state_dir, &self.link, Some(next.operation_id))?;
                }
                let stopped = match self.send(client, next, timeout) {
                    Ok(Replayed::Applied(applied)) => {
                        sent.named.extend(self.settle(&spool, next, &applied)?);
                        self.answered(next);
                        sent.count += 1;
                        continue;
                    }
                    Ok(Replayed::Behind(last)) if last >= next.seq => {
                        number_past(&self.state_dir, &self.link, last)?;
                        continue;
                    }
                    Ok(Replayed::Behind(_)) => return Err(other_version().into()),
                    Ok(Replayed::Conflict(conflict)) => Stopped {
                        code: CONFLICT.into(),
                        message: conflict.why.clone(),
                        conflict: Some(json!(conflict)),
                    },
                    Err(Failure::Refused { code, message }) => {
                        if PASSING.contains(&code.as_str()) {
                            // A store may fail right after it was written.
                            let is_known = code != "store-error";
                            if is_known {
                                self.answered(next);
                            }
                            sent.stopped = is_known && next.stopped.is_some();
                            sent.stuck = Some((1 + waiting.count(), message));
                            return Ok(sent);
                        }
                        Stopped {
                            code,
                            message,
                            conflict: None,
                        }
                    }
                    Err(gone) => return Err(gone),
                };
                let stopped = still_shown(next, stopped);
                sent.stopped = true;
                sent.stuck = Some((1 + waiting.count(), stopped.message.clone()));
                note_stopped(&self.state_dir, &self.link, next.seq, stopped)?;
                self.answered(next);
                return Ok(sent);
            }
        })
    }

    /// Home said what became of `queued`, and that is written down. A note that stays only leaves it
    /// to be asked for once more before anyone settles it.
    fn answered(&self, queued: &QueuedChange) {
        if queued.stopped.is_some() {
            let _ = note_retry(&self.state_dir, &self.link, None);
        }
    }

    /// Run `body` while no other process of this machine sends or settles what waits.
    pub(super) fn alone<T>(&self, body: impl FnOnce() -> Result<T, Failure>) -> Result<T, Failure> {
        with_send_lock(&self.state_dir, body)?
    }

    pub(super) fn link(&self) -> &Link {
        &self.link
    }

    pub(super) fn state_dir(&self) -> &std::path::Path {
        &self.state_dir
    }

    /// Send one, and say what Home made of it.
    fn send(
        &self,
        client: &Client,
        queued: &QueuedChange,
        timeout: Duration,
    ) -> Result<Replayed, Failure> {
        let base = queued.base.iter().cloned().map(serde_json::from_value);
        let base = base.collect::<Result<Vec<TaskBase>, _>>();
        let changes = serde_json::from_value::<Changes>(queued.change.clone());
        let (Ok(base), Ok(changes)) = (base, changes) else {
            return Err(other_version().into());
        };
        let replay = Replay {
            operation_id: queued.operation_id,
            seq: queued.seq,
            home_id: self.link.home_id.clone(),
            board_generation: self.link.board_generation,
            device_id: self.link.device_id,
            base,
            changes,
        };
        client.replay(&replay, timeout)
    }

    /// Home has `queued`. What waits behind it was made on its tasks as they were here, and goes on
    /// to be made on what they are there.
    fn settle(
        &self,
        spool: &Spool,
        queued: &QueuedChange,
        applied: &Applied,
    ) -> Result<Vec<(String, u64)>, Failure> {
        let numbers = &applied.numbers;
        let settled = |entries: &mut [QueuedChange]| settle(entries, applied);
        delivered(&self.state_dir, &self.link, queued.seq, numbers, settled)?;
        let new = spool
            .aliases
            .iter()
            .filter(|(_, alias)| alias.number.is_none());
        let named = new.filter_map(|(name, alias)| Some((name.clone(), *numbers.get(&alias.id)?)));
        Ok(named.collect())
    }
}

/// What `queued` is stopped with once Home said `now` to it. A conflict stays the one that somebody
/// may have read, until they act on it: what they decide is about that, and Home tells them of
/// anything newer then. A refusal is told, and keeps it as well.
///
/// One that nobody could keep theirs in goes, whatever comes: there was nothing to decide on it but
/// to drop the change, and Home may have brought back by now what it was about.
fn still_shown(queued: &QueuedChange, now: Stopped) -> Stopped {
    let before = queued.stopped.as_ref();
    let seen = before.and_then(|before| before.conflict.clone());
    let Some(seen) = seen.filter(|_| can_keep_mine(queued)) else {
        return now;
    };
    let why = serde_json::from_value::<Conflict>(seen.clone()).map(|seen| seen.why);
    match why {
        Ok(message) if now.code == CONFLICT => Stopped {
            message,
            conflict: Some(seen),
            ..now
        },
        Ok(_) => Stopped {
            conflict: Some(seen),
            ..now
        },
        Err(_) => now,
    }
}

/// `entries` begins with the one that Home has.
fn settle(entries: &mut [QueuedChange], applied: &Applied) {
    let Some((own, later)) = entries.split_first_mut() else {
        return;
    };
    own.stopped = None;
    let touched = touched_by(own);
    let here: BTreeMap<Uuid, TaskBase> = {
        let tasks = own.tasks.iter().filter_map(view_of);
        tasks.map(|task| (task.id, TaskBase::of(&task))).collect()
    };
    for task in own
        .tasks
        .iter_mut()
        .chain(later.iter_mut().flat_map(|entry| &mut entry.tasks))
    {
        if let Some(number) = id_of(task).and_then(|id| applied.numbers.get(&id)) {
            task["number"] = json!(number);
        }
        name_by_number(task, &applied.numbers);
    }
    // One that was made right on top of what this one said is made on what Home has of that now. It
    // may be more than was said here, once somebody settled a conflict. What this one did not say
    // stays as it was: if it is another thing at Home, that is for whoever made the later one.
    for now in &applied.tasks {
        let (Some(here), Some(fields)) = (here.get(&now.id), touched.get(&now.id)) else {
            continue;
        };
        for entry in later.iter_mut() {
            let Ok(mut changes) = serde_json::from_value::<Changes>(entry.change.clone()) else {
                continue;
            };
            let is_it = is_about(entry, now.id);
            for base in &mut entry.base {
                let Ok(mut before) = serde_json::from_value::<TaskBase>(base.clone()) else {
                    continue;
                };
                if before.id != now.id {
                    continue;
                }
                for field in fields {
                    if !before.same(*field, here, |_| None) {
                        continue;
                    }
                    if *field == Field::Block {
                        // Someone else's reply may have the place of one from here by now. Where
                        // this cannot be told it stays as it was, and is a conflict.
                        let Some(moved) = on_record_of(&changes, &is_it, &before, now) else {
                            continue;
                        };
                        changes = moved;
                    }
                    before.take(*field, now);
                }
                *base = json!(before);
            }
            entry.change = json!(changes);
        }
    }
}

/// What `queued` says something new about, for each task that was there.
pub(super) fn touched_by(queued: &QueuedChange) -> BTreeMap<Uuid, BTreeSet<Field>> {
    let changes = serde_json::from_value::<Changes>(queued.change.clone());
    let named = |of: TaskRef| match of {
        TaskRef::Id(id) => Some(id),
        TaskRef::Number(number) => {
            let mut tasks = queued.tasks.iter();
            tasks
                .find(|task| task["number"] == json!(number))
                .and_then(id_of)
        }
    };
    changes.map_or_else(|_| BTreeMap::new(), |changes| touches(&changes, named))
}

/// Tells whether a task that `queued` names is `id`.
pub(super) fn is_about(queued: &QueuedChange, id: Uuid) -> impl Fn(TaskRef) -> bool {
    let mut tasks = queued.tasks.iter();
    let number = tasks
        .find(|task| id_of(task) == Some(id))
        .and_then(|task| task["number"].as_u64());
    move |of| match of {
        TaskRef::Id(named) => named == id,
        TaskRef::Number(named) => Some(named) == number,
    }
}

pub(super) fn view_of(task: &Value) -> Option<TaskView> {
    serde_json::from_value(task.clone()).ok()
}

/// What a change is in conflict about, when it is.
pub(super) fn conflict_of(queued: &QueuedChange) -> Option<Conflict> {
    let stopped = queued.stopped.as_ref()?;
    let conflict = stopped
        .conflict
        .clone()
        .filter(|_| stopped.code == CONFLICT)?;
    serde_json::from_value(conflict).ok()
}

/// What `task` waits for by an id that is among `numbers` it waits for by that number, as at Home.
fn name_by_number(task: &mut Value, numbers: &BTreeMap<Uuid, u64>) {
    let Ok(ids) = serde_json::from_value::<Vec<Uuid>>(task["after_ids"].clone()) else {
        return;
    };
    let (known, unknown): (Vec<Uuid>, Vec<Uuid>) =
        ids.into_iter().partition(|id| numbers.contains_key(id));
    if let Some(after) = task["after"].as_array_mut() {
        for number in known.iter().map(|id| json!(numbers[id])) {
            if !after.contains(&number) {
                after.push(number);
            }
        }
        task["after_ids"] = json!(unknown);
    }
}

fn id_of(task: &Value) -> Option<Uuid> {
    Uuid::parse_str(task["id"].as_str()?).ok()
}

pub(crate) fn needs_home(what: &str) -> Failure {
    refused(
        "home-unreachable",
        format!("{what} needs Home, which cannot be reached"),
    )
}

fn queue_on(
    kept: Kept,
    changes: &Changes,
    names: HandleNames,
) -> Result<(Kept, NewChange, Vec<ReleasedView>), Failure> {
    if let Some(what) = changes.changes.iter().find_map(Change::cannot_wait) {
        return Err(needs_home(what));
    }
    let Kept { board, at, waiting } = kept;
    let owner = board.owner.as_deref();
    let you = &board.you;
    let made = rehearse(
        &board.state,
        you,
        &board.signs,
        &board.agents,
        owner,
        changes,
    );
    let made = made.map_err(|error| refused(&error.code, error.message))?;
    let mut next = board.with_tasks(made.tasks.clone());
    let known = board.state.handles();
    let mut all = known.clone();
    all.extend(names);
    next.state.set_handles(all);
    next.state.leave_numbers_to_home();
    let mut all = next.state.handles().clone();
    all.extend(next.state.new_handles());
    let new = all.iter().filter(|(handle, _)| !known.contains_key(handle));
    // Home goes by what the tasks were, and not by revisions that it never had.
    let unbound = Changes {
        expect: BTreeMap::new(),
        ..changes.clone()
    };
    let change = NewChange {
        change: json!(unbound),
        base: made.base.iter().map(|task| json!(task)).collect(),
        tasks: made.tasks.iter().map(|task| json!(task)).collect(),
        names: new.map(|(handle, id)| (handle.to_string(), *id)).collect(),
    };
    next.state.set_handles(all);
    let number = |id: &Uuid| made.state.get(*id)?.number;
    let released = made.started.iter().filter_map(|(id, by)| {
        Some(ReleasedView {
            number: number(id)?,
            after: number(by)?,
            started: true,
            needs_approval: false,
        })
    });
    let released = released.collect();
    let waiting = waiting + 1;
    let board = next;
    Ok((Kept { board, at, waiting }, change, released))
}

/// What tasks are called here.
fn names(spool: &Spool) -> HandleNames {
    let named = spool.aliases.iter();
    named
        .filter_map(|(name, alias)| Some((Handle::parse(name)?, alias.id)))
        .collect()
}

/// The copy of the board of `home` that is kept here, as it came: nobody is asked, nothing is sent,
/// and what waits is not on it. The error is why there is none, after the name of that Home.
pub(in crate::cli) fn copy_of(home: &ResolvedHome) -> Result<HomeBoard, String> {
    let mirror = read_mirror(&home.home_dir, &Link::of(&home.credentials));
    let mirror = mirror.map_err(|error| format!("cannot be read here: {error}"))?;
    let mirror = mirror.ok_or("has no copy of its board here yet")?;
    let view: BoardView = serde_json::from_str(&mirror.document)
        .map_err(|_| "has a copy here that another tsk kept".to_string())?;
    Ok(HomeBoard::of(view))
}

/// The board of `spool` with every change that it does not show yet. `None` when there is none.
fn lay_over(spool: &Spool) -> Result<Option<Kept>, Failure> {
    if let Some(refusal) = &spool.refusal {
        return Err(refused_as(refusal));
    }
    if let Some(broken) = &spool.mirror_broken {
        return Err(refused("home-unreachable", broken.as_str()));
    }
    let Some(mirror) = &spool.mirror else {
        return match spool.mirror_of_another {
            true => Err(refused(
                "home-unreachable",
                "the board that is kept here is of another Home, or of this one before a restore",
            )),
            false => Ok(None),
        };
    };
    let unreadable = |_| refused("home-unreachable", "another tsk kept the board here");
    let view: BoardView = serde_json::from_str(&mirror.document).map_err(unreadable)?;
    let mut latest: BTreeMap<Uuid, TaskView> = {
        let tasks = view.tasks.iter().cloned();
        tasks.map(|task| (task.id, task)).collect()
    };
    let mut changed: Vec<Uuid> = Vec::new();
    for entry in spool.outbox.after(spool.shown()) {
        let changes: Changes = serde_json::from_value(entry.change.clone()).map_err(unreadable)?;
        let new = added(&changes);
        let touched = touched_by(entry);
        for task in &entry.tasks {
            let mut task: TaskView = serde_json::from_value(task.clone()).map_err(unreadable)?;
            match latest.get(&task.id) {
                Some(before) => {
                    let base = entry
                        .base
                        .iter()
                        .filter_map(|base| serde_json::from_value::<TaskBase>(base.clone()).ok());
                    let base = base.into_iter().find(|base| base.id == task.id);
                    let fields = touched.get(&task.id);
                    follow(&mut task, before, &changes, base.as_ref(), fields);
                }
                None if new.contains(&task.id) => {}
                // One that Home shows no more is deleted, or no longer this device's to see. What
                // was made on it still waits, and Home says what comes of it.
                None => continue,
            }
            if !changed.contains(&task.id) {
                changed.push(task.id);
            }
            latest.insert(task.id, task);
        }
    }
    let you = view.you.clone();
    let mut board = HomeBoard::of(view);
    let changed = changed.iter().filter_map(|id| latest.remove(id));
    let changed = changed.map(|task| as_seen_by(&you, &board.state, task));
    board = board.with_tasks(changed.collect());
    board.state.set_handles(names(spool));
    board.state.leave_numbers_to_home();
    // As a save does it: what waits for a task by its id waits for its number once it has one.
    board.state.assign_numbers_for_persistence();
    Ok(Some(Kept {
        board,
        at: mirror.at,
        waiting: spool.outbox.undelivered().count(),
    }))
}

/// Have `task`, as `changes` left it here, take from `before`, which is what Home shows of it now,
/// what they did not say. They were made on `base`, and say something new about `fields`; without
/// either, only whom it waits for and its dispatch are Home's. Home may show less of that by now
/// than it did as they were made.
fn follow(
    task: &mut TaskView,
    before: &TaskView,
    changes: &Changes,
    base: Option<&TaskBase>,
    fields: Option<&BTreeSet<Field>>,
) {
    if let (Some(base), Some(fields)) = (base, fields) {
        follow_fields(task, before, base, fields);
    }
    let is_it = |of: &TaskRef| match of {
        TaskRef::Id(id) => *id == task.id,
        TaskRef::Number(number) => Some(*number) == before.number,
    };
    let (mut sets_after, mut sets_on) = (false, false);
    for change in &changes.changes {
        match change {
            Change::Edit(edit) if is_it(&edit.task) => {
                sets_after |= edit.after.is_some() || edit.after_ids.is_some();
                sets_on |= edit.on.is_some();
            }
            Change::Status(set) if is_it(&set.task) => {
                sets_on |= set.words.as_ref().is_some_and(|words| words.on.is_some());
            }
            _ => {}
        }
    }
    if !sets_after {
        task.after.clone_from(&before.after);
        task.after_ids.clone_from(&before.after_ids);
    }
    task.dispatch.clone_from(&before.dispatch);
    let known = |record: &Block| {
        let mut there = before.past_blocks.iter().chain(&before.block);
        there.find(|it| (it.id, it.at, it.round) == (record.id, record.at, record.round))
    };
    let open = task.block.as_mut().filter(|_| !sets_on);
    for record in task.past_blocks.iter_mut().chain(open) {
        if let Some(there) = known(record) {
            record.on.clone_from(&there.on);
        }
    }
}

/// [`follow`], for each part of a task that has a [`Field`].
fn follow_fields(
    task: &mut TaskView,
    before: &TaskView,
    base: &TaskBase,
    fields: &BTreeSet<Field>,
) {
    let now = TaskBase::of(before);
    let mut moved = false;
    for field in Field::ALL {
        if fields.contains(&field) || now.same(field, base, |_| None) {
            continue;
        }
        moved = true;
        now.put(field, task);
    }
    if !fields.contains(&Field::Block) && now.same(Field::Block, &TaskBase::of(task), |_| None) {
        task.past_blocks.clone_from(&before.past_blocks);
    }
    if moved {
        let known = before.history.iter().cloned();
        // By when they were: what one names may be hidden from this device by now.
        let is_known = |it: &TaskEvent| before.history.iter().any(|known| known.at == it.at);
        let own = task.history.iter().filter(|it| !is_known(it));
        task.history = known.chain(own.cloned()).collect();
        // What is changed on this board next was made on this task, and on no other: the same two
        // always come to the same revision, and any other two to another.
        let (here, there) = (task.revision.as_u128(), before.revision.as_u128());
        task.revision = Uuid::from_u128(here ^ there.rotate_left(1));
    }
}
