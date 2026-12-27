//! What a device does while its Home is out of reach. It shows the board as it came last, makes
//! changes on that by Home's own rules, and keeps them to be sent once Home is there again: the
//! oldest first, each as it was made.
//!
//! A change that Home does not take stays the first in the queue, and those behind it wait too.
//! None is dropped, made anew on another task than it was made on, or sent past another.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde_json::{json, Value};
use uuid::Uuid;

use super::copy::{other_version, HomeBoard};
use super::{Client, Failure};
use crate::age::format_age;
use crate::cli::serve::rpc::change::{Change, Changes};
use crate::cli::serve::rpc::rehearse;
use crate::cli::serve::rpc::view::{BoardView, ReleasedView, TaskView};
use crate::devices::HomeCredentials;
use crate::domain::{Handle, HandleNames};
use crate::spool::{
    delivered, enqueue, read_spool, set_mirror, spool_stamp, with_send_lock, Link, Mirror,
    NewChange, QueuedChange, Spool,
};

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
                "{} made here still to be sent; {home} did not take the first: {why}",
                changes(*waiting)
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

    fn spool(&self) -> Result<Spool, Failure> {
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
    fn take(
        &self,
        answer: Value,
        spool: Result<Spool, Failure>,
    ) -> Result<(HomeBoard, Option<Failure>), Failure> {
        let document = answer.to_string();
        let view: BoardView = serde_json::from_value(answer).map_err(|_| other_version())?;
        let kept = spool.and_then(|spool| {
            if view.generation != self.link.board_generation {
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
                true => Ok(spool),
                false => Err(joined_another()),
            }
        });
        let mut board = HomeBoard::of(view);
        Ok(match kept {
            Ok(spool) => {
                board.state.set_handles(names(&spool));
                (board, None)
            }
            Err(failure) => (board, Some(failure)),
        })
    }

    /// The board that is kept here, for a Home that `away` says is out of reach.
    pub(crate) fn kept(&self, away: &Failure) -> Result<Kept, Failure> {
        let spool = self.spool()?;
        lay_over(&spool)?.ok_or_else(|| away.clone())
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
        with_send_lock(&self.state_dir, || {
            let mut sent = Sent::default();
            loop {
                let spool = self.spool()?;
                let mut waiting = spool.outbox.undelivered();
                let Some(next) = waiting.next() else {
                    return Ok(sent);
                };
                match self.send(client, next, timeout) {
                    Ok(there) => sent.named.extend(self.settle(&spool, next, &there)?),
                    Err(Failure::Refused { message, .. }) => {
                        sent.stuck = Some((1 + waiting.count(), message));
                        return Ok(sent);
                    }
                    Err(gone) => return Err(gone),
                }
                sent.count += 1;
            }
        })?
    }

    /// Send one, and give back its tasks as Home has them.
    fn send(
        &self,
        client: &Client,
        queued: &QueuedChange,
        timeout: Duration,
    ) -> Result<Vec<TaskView>, Failure> {
        let changes: Changes =
            serde_json::from_value(queued.change.clone()).map_err(|_| other_version())?;
        match client.change(&changes, timeout) {
            Ok(done) => Ok(done.tasks),
            // It came through before, and only the answer was lost: nobody else has these ids.
            Err(Failure::Refused { code, .. }) if code == "id-taken" => {
                let answer = client.call("board", json!({}), timeout)?;
                let view: BoardView =
                    serde_json::from_value(answer).map_err(|_| other_version())?;
                Ok(view.tasks)
            }
            Err(failure) => Err(failure),
        }
    }

    /// Home took `queued`, whose tasks are among `there`. What waits behind it was made on them as
    /// they were here, and goes on to be made on what they are there.
    fn settle(
        &self,
        spool: &Spool,
        queued: &QueuedChange,
        there: &[TaskView],
    ) -> Result<Vec<(String, u64)>, Failure> {
        let numbers = there
            .iter()
            .filter_map(|task| Some((task.id, task.number?)));
        let numbers: BTreeMap<Uuid, u64> = numbers.collect();
        let settled = |entries: &mut [QueuedChange]| settle(entries, there, &numbers);
        delivered(&self.state_dir, &self.link, queued.seq, &numbers, settled)?;
        let new = spool
            .aliases
            .iter()
            .filter(|(_, alias)| alias.number.is_none());
        let named = new.filter_map(|(name, alias)| Some((name.clone(), *numbers.get(&alias.id)?)));
        Ok(named.collect())
    }
}

/// `entries` begins with the one that Home took.
fn settle(entries: &mut [QueuedChange], there: &[TaskView], numbers: &BTreeMap<Uuid, u64>) {
    let Some((own, later)) = entries.split_first_mut() else {
        return;
    };
    let mut revisions: BTreeMap<Uuid, Uuid> = BTreeMap::new();
    for task in &mut own.tasks {
        let Ok(here) = serde_json::from_value::<TaskView>(task.clone()) else {
            continue;
        };
        let Some(there) = there.iter().find(|there| there.id == here.id) else {
            continue;
        };
        // Someone may have changed it there since: what waits was not made on that.
        if says_the_same(&here, there) {
            revisions.insert(here.revision, there.revision);
        }
        *task = json!(there);
    }
    for entry in later {
        if let Ok(mut changes) = serde_json::from_value::<Changes>(entry.change.clone()) {
            for expected in changes.expect.values_mut() {
                if let Some(there) = revisions.get(expected) {
                    *expected = *there;
                }
            }
            entry.change = json!(changes);
        }
        for task in &mut entry.tasks {
            let id = task["id"].as_str().and_then(|id| Uuid::parse_str(id).ok());
            if let Some(number) = id.and_then(|id| numbers.get(&id)) {
                task["number"] = json!(number);
            }
        }
    }
}

/// Whether a person reads the same in both. When and by whom it was made is Home's to say.
fn says_the_same(here: &TaskView, there: &TaskView) -> bool {
    let words = |task: &TaskView| {
        let block = task.block.as_ref();
        let block = block.map(|it| (it.id, it.why.clone(), it.done.clone(), it.replies.len()));
        let steps = task.steps.iter().map(|step| (step.id, step.done));
        json!([
            [
                task.title,
                task.notes,
                task.thread,
                task.assignee,
                task.base,
                task.due
            ],
            [
                json!(task.status),
                json!(task.scope),
                json!(task.machine),
                json!(task.archived)
            ],
            [
                json!(block),
                json!(steps.collect::<Vec<_>>()),
                json!(task.artifacts.len())
            ],
        ])
    };
    words(here) == words(there)
}

/// Whether a change can wait for Home: what it is made on is then still the same thing.
fn can_wait(change: &Change) -> Result<(), Failure> {
    let what = match change {
        Change::Add(_)
        | Change::Edit(_)
        | Change::Status(_)
        | Change::Steps(_)
        | Change::Checks(_)
        | Change::Artifact(_)
        | Change::Reply(_)
        | Change::EditReply(_)
        | Change::DeleteReply(_)
        | Change::Archive(_) => return Ok(()),
        Change::Checkout(_) => "noting a checkout",
        Change::Delete(_) => "a delete",
        Change::ProjectTitle(_) | Change::ProjectArchive(_) => "a change to a project",
        Change::HideAssignee(_) => "hiding a name",
        Change::Undo(_) => "an undo",
    };
    Err(needs_home(what))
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
    changes.changes.iter().try_for_each(can_wait)?;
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
    let change = NewChange {
        change: json!(changes),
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

/// The board of `spool` with every change that it does not show yet. `None` when there is none.
fn lay_over(spool: &Spool) -> Result<Option<Kept>, Failure> {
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
    let later = spool.outbox.after(spool.shown());
    let later = later.flat_map(|entry| entry.tasks.iter().cloned());
    let later: Result<Vec<TaskView>, _> = later.map(serde_json::from_value::<TaskView>).collect();
    let mut board = HomeBoard::of(view).with_tasks(later.map_err(unreadable)?);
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
