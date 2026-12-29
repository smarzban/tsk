//! What a joined device keeps so its agents can work while Home is out of reach: a copy of what it
//! may see of the board (`mirror.json`), the changes made on it in order (`outbox.jsonl`), and the
//! names that tasks got here before Home numbered them (`aliases.json`). `refusal.json` is there
//! while the last word of Home was that it no longer lets this device in.
//!
//! A change made while Home is away is written here first and sent later, the oldest first. Numbers
//! only grow, also across links. The copy and the changes belong to one [`Link`]: a Home, a
//! history of its board, and the device this machine is there. A copy of another one is never
//! shown, and changes for another one are set aside, not sent.
//!
//! The board numbers the copies it sends here too ([`number_copy`]).

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::agents::{write_secret_file, write_state_file};
use crate::backup::with_lock_file;
use crate::devices::{read_home, HomeCredentials};
use crate::domain::{local_handle, EnvId};

pub(crate) const OUTBOX_FILE: &str = "outbox.jsonl";
pub(crate) const MIRROR_FILE: &str = "mirror.json";
pub(crate) const ALIASES_FILE: &str = "aliases.json";
pub(crate) const REFUSAL_FILE: &str = "refusal.json";
/// Not among those of [`spool_stamp`]: that a change is asked for again is no news.
const RETRY_FILE: &str = "retry.json";
/// Begins the name of an outbox that an earlier link left with changes in it.
const SET_ASIDE_PREFIX: &str = "outbox-";
/// Held while these files are read or changed together. Never held while waiting for the board.
pub(crate) const SPOOL_LOCK_FILE: &str = "spool.lock";
/// Held by the one process that sends changes, so they reach the board in order.
pub(crate) const SEND_LOCK_FILE: &str = "send.lock";
/// On Home: the number of the last copy made for each device.
pub(crate) const REVISIONS_FILE: &str = "mirror-revisions.json";
/// Held while the board is read for a copy and the copy gets its number.
pub(crate) const REVISIONS_LOCK_FILE: &str = "mirror-revisions.lock";

pub(crate) fn is_private_state_name(name: &str) -> bool {
    [
        OUTBOX_FILE,
        MIRROR_FILE,
        ALIASES_FILE,
        REFUSAL_FILE,
        RETRY_FILE,
        SPOOL_LOCK_FILE,
        SEND_LOCK_FILE,
        REVISIONS_FILE,
        REVISIONS_LOCK_FILE,
    ]
    .contains(&name)
        || name.starts_with(SET_ASIDE_PREFIX)
}

/// Whether the file `name` is kept here for a Home, but for the locks: it goes where that Home goes.
pub(crate) fn is_kept_of_a_home(name: &str) -> bool {
    [
        OUTBOX_FILE,
        MIRROR_FILE,
        ALIASES_FILE,
        REFUSAL_FILE,
        RETRY_FILE,
    ]
    .contains(&name)
        || is_set_aside(name)
}

/// Whether the file `name` is an outbox that an earlier link left. Nothing else that somebody keeps
/// under such a name is.
fn is_set_aside(name: &str) -> bool {
    name.starts_with(SET_ASIDE_PREFIX) && name.ends_with(".jsonl")
}

/// What a copy and the changes made on it belong to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Link {
    pub home_id: EnvId,
    pub board_generation: Uuid,
    pub device_id: Uuid,
}

impl Link {
    pub fn of(home: &HomeCredentials) -> Self {
        Self {
            home_id: home.home_id.clone(),
            board_generation: home.board_generation,
            device_id: home.device_id,
        }
    }

    /// Whether both are the same history of the same board, on whatever device.
    fn is_board_of(&self, home_id: &EnvId, generation: Uuid) -> bool {
        self.home_id == *home_id && self.board_generation == generation
    }
}

/// One change waiting in the outbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedChange {
    pub seq: u64,
    /// Names it for good. Home knows it again by this when its answer was lost.
    #[serde(default)]
    pub operation_id: Uuid,
    pub at: SystemTime,
    /// What Home is asked for, as it is sent.
    pub change: Value,
    /// The tasks it changes, as they were before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub base: Vec<Value>,
    /// The tasks it touches, as they are here once it is made.
    pub tasks: Vec<Value>,
    /// Why Home did not take it, when that is for a person to settle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<Stopped>,
}

/// What Home said to a change that it did not take.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stopped {
    pub code: String,
    pub message: String,
    /// What both sides changed, as Home told it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<Value>,
}

/// A change on its way into the outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewChange {
    pub change: Value,
    pub base: Vec<Value>,
    pub tasks: Vec<Value>,
    /// What the tasks that it adds are called here.
    pub names: Vec<(String, Uuid)>,
}

/// The first line of `outbox.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Header {
    link: Link,
    /// The last change the board answered.
    delivered: u64,
    /// The last number given to a change.
    last: u64,
}

/// The changes made here: the ones the board has not answered, and the ones it did that the
/// mirror does not show yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outbox {
    header: Header,
    entries: Vec<QueuedChange>,
}

impl Outbox {
    fn empty(link: Link, last: u64) -> Self {
        Self {
            header: Header {
                link,
                delivered: last,
                last,
            },
            entries: Vec::new(),
        }
    }

    /// The last change the board answered.
    pub fn answered(&self) -> u64 {
        self.header.delivered
    }

    /// The changes the board has not answered, oldest first.
    pub fn undelivered(&self) -> impl Iterator<Item = &QueuedChange> {
        self.after(self.answered())
    }

    /// The changes past `seq`, oldest first.
    pub fn after(&self, seq: u64) -> impl Iterator<Item = &QueuedChange> {
        self.entries.iter().filter(move |entry| entry.seq > seq)
    }

    /// The one on the disk, whatever link it is of.
    fn stored(state_dir: &Path) -> io::Result<Option<Self>> {
        Self::read_file(state_dir, OUTBOX_FILE)
    }

    fn read_file(state_dir: &Path, file: &str) -> io::Result<Option<Self>> {
        let content = match fs::read_to_string(state_dir.join(file)) {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let malformed = |at| move |error| malformed(file, at, &error);
        let mut lines = content.lines().zip(1..);
        let (header, _) = lines.next().unwrap_or_default();
        let header: Header = serde_json::from_str(header).map_err(malformed(1))?;
        let mut entries = lines
            .map(|(line, at)| serde_json::from_str(line).map_err(malformed(at)))
            .collect::<Result<Vec<QueuedChange>, _>>()?;
        for entry in entries.iter_mut().filter(|it| it.operation_id.is_nil()) {
            // One from before changes had a name. It gets the same one each time it is read.
            let device = header.link.device_id.as_u128();
            entry.operation_id = Uuid::from_u128(device ^ u128::from(entry.seq));
        }
        Ok(Some(Self { header, entries }))
    }

    fn read(state_dir: &Path, link: &Link) -> io::Result<Self> {
        Ok(match Self::stored(state_dir)? {
            None => Self::empty(link.clone(), 0),
            Some(other) if other.header.link != *link => {
                Self::empty(link.clone(), other.header.last)
            }
            Some(own) => own,
        })
    }

    /// Take the place of the one on the disk. What an earlier link never got to send is kept
    /// beside it.
    fn write(&self, state_dir: &Path) -> io::Result<()> {
        let before = Self::stored(state_dir)?.filter(|old| old.header.link != self.header.link);
        if let Some(old) = before.filter(|old| old.undelivered().next().is_some()) {
            let aside = free_name(state_dir, old.header.link.device_id)?;
            fs::rename(state_dir.join(OUTBOX_FILE), aside)?;
        }
        let mut content = serde_json::to_string(&self.header)?;
        content.push('\n');
        for entry in &self.entries {
            content.push_str(&serde_json::to_string(entry)?);
            content.push('\n');
        }
        write_secret_file(state_dir, OUTBOX_FILE, &content)
    }
}

/// Where to set aside the outbox of `device`: one that was set aside before stays as it is.
fn free_name(state_dir: &Path, device: Uuid) -> io::Result<PathBuf> {
    let mut again = 1;
    loop {
        let more = match again {
            1 => String::new(),
            _ => format!("-{again}"),
        };
        let path = state_dir.join(format!("{SET_ASIDE_PREFIX}{device}{more}.jsonl"));
        if !path.try_exists()? {
            return Ok(path);
        }
        again += 1;
    }
}

/// Changes that were made for a link this machine no longer has. They are never sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetAside {
    pub file: String,
    /// The changes and what they were for, or why that cannot be read.
    pub changes: Result<(Link, Vec<QueuedChange>), String>,
}

/// The outboxes in `state_dir`, the one in use too, by name.
fn outboxes(state_dir: &Path) -> io::Result<Vec<String>> {
    let mut files = Vec::new();
    for file in fs::read_dir(state_dir)? {
        let file = file?;
        let name = file.file_name().to_string_lossy().into_owned();
        if (name == OUTBOX_FILE || is_set_aside(&name)) && !file.path().is_dir() {
            files.push(name);
        }
    }
    files.sort();
    Ok(files)
}

/// An outbox with changes that no board has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsent {
    pub file: String,
    /// They were made for an earlier link, and are never sent.
    pub is_set_aside: bool,
    /// How many, or why that cannot be read.
    pub changes: Result<usize, String>,
}

/// Every outbox in `state_dir` that would be missed, the one in use first.
pub fn unsent(state_dir: &Path) -> io::Result<Vec<Unsent>> {
    let link = link_of(state_dir).ok().flatten();
    let mut found = Vec::new();
    for file in outboxes(state_dir)? {
        let is_aside = |outbox: &Outbox| Some(&outbox.header.link) != link.as_ref();
        let (is_set_aside, changes) = match Outbox::read_file(state_dir, &file) {
            Ok(None) => continue,
            Ok(Some(outbox)) => match outbox.undelivered().count() {
                0 => continue,
                changes => (is_aside(&outbox), Ok(changes)),
            },
            Err(error) => (file != OUTBOX_FILE, Err(error.to_string())),
        };
        found.push(Unsent {
            file,
            is_set_aside,
            changes,
        });
    }
    found.sort_by_key(|unsent| unsent.is_set_aside);
    Ok(found)
}

/// Every outbox in `state_dir` that is not of `link` and still has changes.
fn set_aside(state_dir: &Path, link: &Link) -> io::Result<Vec<SetAside>> {
    let files = outboxes(state_dir)?;
    let mut aside = Vec::new();
    for file in files {
        let changes = match Outbox::read_file(state_dir, &file) {
            Ok(None) => continue,
            // The one in use says so itself, to whoever reads it.
            Err(_) if file == OUTBOX_FILE => continue,
            Err(error) => Err(error.to_string()),
            Ok(Some(outbox)) if file == OUTBOX_FILE && outbox.header.link == *link => continue,
            Ok(Some(outbox)) => {
                let waiting: Vec<_> = outbox.undelivered().cloned().collect();
                if waiting.is_empty() {
                    continue;
                }
                Ok((outbox.header.link, waiting))
            }
        };
        aside.push(SetAside { file, changes });
    }
    Ok(aside)
}

/// A copy of the part of the board this machine works with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mirror {
    pub link: Link,
    /// Its place among the copies the board made for this machine, from [`number_copy`].
    #[serde(default)]
    pub revision: u64,
    /// The last change from here the copy shows.
    pub applied_seq: u64,
    /// When it came, by this machine's own clock. The board leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<SystemTime>,
    /// The board, as Home sent it.
    pub document: String,
}

impl Mirror {
    /// The one on the disk, whatever link it is of.
    fn stored(state_dir: &Path) -> io::Result<Option<Self>> {
        let content = match fs::read(state_dir.join(MIRROR_FILE)) {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mirror = serde_json::from_slice(&content).map(Some);
        mirror.map_err(|error| malformed(MIRROR_FILE, error.line(), &error))
    }
}

/// Only where `file` is broken: serde's own words may quote what is in it.
fn malformed(file: &str, line: usize, error: &serde_json::Error) -> io::Error {
    let column = error.column();
    io::Error::other(format!(
        "{file} is malformed at line {line}, column {column}"
    ))
}

/// A name that a task got here before Home numbered it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Alias {
    pub id: Uuid,
    /// What Home called it, once it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
}

/// `aliases.json`: every name that was given here to a task of one history of one board. Someone
/// may have written it down, so it stays that task's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Aliases {
    home_id: EnvId,
    board_generation: Uuid,
    names: BTreeMap<String, Alias>,
}

impl Aliases {
    fn none(link: &Link) -> Self {
        Self {
            home_id: link.home_id.clone(),
            board_generation: link.board_generation,
            names: BTreeMap::new(),
        }
    }

    /// The names in `outbox`, made anew: of the tasks that wait to be added. None of them is one
    /// that another task here may have been given, in `mirror` or in the outbox, numbered since or
    /// not.
    fn again(link: &Link, outbox: &Outbox, mirror: Option<&Mirror>) -> Self {
        let id = |task: &Value| Uuid::parse_str(task["id"].as_str()?).ok();
        let tasks = || outbox.entries.iter().flat_map(|entry| &entry.tasks);
        let board = mirror.and_then(|mirror| serde_json::from_str::<Value>(&mirror.document).ok());
        let shown = board.iter().filter_map(|board| board["tasks"].as_array());
        let known: BTreeSet<Uuid> = tasks().chain(shown.flatten()).filter_map(id).collect();
        let new = tasks().filter(|task| task["number"].is_null());
        let new: BTreeSet<Uuid> = new.filter_map(id).collect();
        let named = |id: &Uuid| {
            let name = local_handle(*id, known.iter().copied()).to_string();
            let number = None;
            (name, Alias { id: *id, number })
        };
        Self {
            names: new.iter().map(named).collect(),
            ..Self::none(link)
        }
    }

    /// The ones on the disk. When they are damaged, those that can still be told, and why: the next
    /// write takes their place. Nothing that is sent or shown needs more of them.
    fn read_or_again(
        state_dir: &Path,
        link: &Link,
        outbox: &Outbox,
        mirror: Option<&Mirror>,
    ) -> io::Result<(Self, Option<String>)> {
        match Self::read(state_dir, link) {
            Ok(aliases) => Ok((aliases, None)),
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                Ok((Self::again(link, outbox, mirror), Some(error.to_string())))
            }
            Err(error) => Err(error),
        }
    }

    fn read(state_dir: &Path, link: &Link) -> io::Result<Self> {
        let none = || Self::none(link);
        let content = match fs::read(state_dir.join(ALIASES_FILE)) {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(none()),
            Err(error) => return Err(error),
        };
        let aliases: Self = serde_json::from_slice(&content).map_err(|error| {
            let error = malformed(ALIASES_FILE, error.line(), &error);
            io::Error::new(io::ErrorKind::InvalidData, error.to_string())
        })?;
        Ok(
            match link.is_board_of(&aliases.home_id, aliases.board_generation) {
                true => aliases,
                false => none(),
            },
        )
    }

    fn write(&self, state_dir: &Path) -> io::Result<()> {
        write_secret_file(state_dir, ALIASES_FILE, &serde_json::to_string(self)?)
    }
}

/// That Home no longer lets the device of `link` in. While it is the last that was heard of Home,
/// what is kept here is not shown: it would hide that.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Refusal {
    link: Link,
    pub code: String,
    pub message: String,
}

impl Refusal {
    /// The one that was noted for `link`. One that cannot be read still says that there was one.
    fn read(state_dir: &Path, link: &Link) -> io::Result<Option<Self>> {
        let content = match fs::read(state_dir.join(REFUSAL_FILE)) {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let refusal = serde_json::from_slice(&content).unwrap_or_else(|_| Self {
            link: link.clone(),
            code: "revoked".into(),
            message: "Home did not let this machine in the last time, and is out of reach now"
                .into(),
        });
        Ok(Some(refusal).filter(|refusal| refusal.link == *link))
    }
}

/// The changes and the copy, as they were at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spool {
    pub link: Link,
    pub outbox: Outbox,
    pub mirror: Option<Mirror>,
    /// There is a copy, and it is not of this link.
    pub mirror_of_another: bool,
    /// Why the copy that is there cannot be read. The next one takes its place.
    pub mirror_broken: Option<String>,
    /// What tasks are called here, by name.
    pub aliases: BTreeMap<String, Alias>,
    /// Why some of the names may be missing.
    pub aliases_broken: Option<String>,
    pub refusal: Option<Refusal>,
    /// The change that was sent again after a no, and has no answer yet.
    pub retried: Option<Uuid>,
}

/// The change that goes to Home once more, after Home said no to it. Noted before it is sent, and gone
/// once Home answered: while it is there, that change may be on the board by now, whatever was said
/// before. Beside the outbox, whose files say by a change that there is something to send.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Retry {
    link: Link,
    operation_id: Uuid,
}

impl Retry {
    /// The change that was noted for `link`. When that cannot be read it is the first of `outbox`,
    /// as no other one is ever sent.
    fn read(state_dir: &Path, link: &Link, outbox: &Outbox) -> io::Result<Option<Uuid>> {
        let content = match fs::read(state_dir.join(RETRY_FILE)) {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(match serde_json::from_slice::<Self>(&content) {
            Ok(retry) => Some(retry.operation_id).filter(|_| retry.link == *link),
            Err(_) => outbox.undelivered().next().map(|first| first.operation_id),
        })
    }
}

impl Spool {
    /// Why Home did not take `entry`. `None` as well while it may have taken it since.
    pub fn stopped<'a>(&self, entry: &'a QueuedChange) -> Option<&'a Stopped> {
        let is_open = self.retried == Some(entry.operation_id);
        entry.stopped.as_ref().filter(|_| !is_open)
    }

    fn read(state_dir: &Path) -> io::Result<Option<Self>> {
        let Some(link) = link_of(state_dir)? else {
            return Ok(None);
        };
        let (stored, mirror_broken) = match Mirror::stored(state_dir) {
            Ok(stored) => (stored, None),
            Err(error) => (None, Some(error.to_string())),
        };
        let kept = stored.is_some();
        let mirror = stored.filter(|mirror| mirror.link == link);
        let outbox = Outbox::read(state_dir, &link)?;
        let (aliases, aliases_broken) =
            Aliases::read_or_again(state_dir, &link, &outbox, mirror.as_ref())?;
        Ok(Some(Self {
            mirror_of_another: kept && mirror.is_none(),
            mirror_broken,
            mirror,
            aliases: aliases.names,
            aliases_broken,
            refusal: Refusal::read(state_dir, &link)?,
            retried: Retry::read(state_dir, &link, &outbox)?,
            outbox,
            link,
        }))
    }

    /// The last change from here that the copy shows.
    pub fn shown(&self) -> u64 {
        self.mirror.as_ref().map_or(0, |mirror| mirror.applied_seq)
    }
}

/// The link of the device whose state is in `state_dir`. `None` when it joined no board.
fn link_of(state_dir: &Path) -> io::Result<Option<Link>> {
    Ok(read_home(state_dir)?.map(|home| Link::of(&home)))
}

fn with_spool_lock<T>(state_dir: &Path, body: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    with_lock_file(state_dir, SPOOL_LOCK_FILE, true, body)
}

/// Run `body` as the one process that sends this machine's changes.
pub fn with_send_lock<T>(state_dir: &Path, body: impl FnOnce() -> T) -> io::Result<T> {
    with_lock_file(state_dir, SEND_LOCK_FILE, true, || Ok(body()))
}

/// Number what `read` makes of the board in `state_dir` for the machine `env`. No other process
/// reads or numbers one meanwhile, so of two copies the higher number never shows the older
/// board. `read` gets the last number, and gives `None` when no new copy is needed.
pub fn number_copy<T, E>(
    state_dir: &Path,
    env: &EnvId,
    read: impl FnOnce(u64) -> Result<Option<T>, E>,
) -> io::Result<Result<Option<(u64, T)>, E>> {
    with_lock_file(state_dir, REVISIONS_LOCK_FILE, true, || {
        // One that is lost or broken starts from the clock, which is past every number it gave.
        let mut last: BTreeMap<String, u64> = fs::read(state_dir.join(REVISIONS_FILE))
            .ok()
            .and_then(|content| serde_json::from_slice(&content).ok())
            .unwrap_or_default();
        let known = last.get(env.as_str()).copied().unwrap_or_default();
        let copy = match read(known) {
            Ok(Some(copy)) => copy,
            Ok(None) => return Ok(Ok(None)),
            Err(error) => return Ok(Err(error)),
        };
        let clock = SystemTime::now().duration_since(UNIX_EPOCH);
        let clock = clock.map_or(0, |since| since.as_millis() as u64);
        let revision = clock.max(known + 1);
        last.insert(env.to_string(), revision);
        write_state_file(state_dir, REVISIONS_FILE, &serde_json::to_string(&last)?)?;
        Ok(Ok(Some((revision, copy))))
    })
}

/// What `state_dir` holds, `None` when it belongs to no board.
pub fn read_spool(state_dir: &Path) -> io::Result<Option<Spool>> {
    // It may be any directory then, and taking the lock would make it a private one.
    if link_of(state_dir)?.is_none() {
        return Ok(None);
    }
    with_spool_lock(state_dir, || Spool::read(state_dir))
}

/// The copy of `link` in `state_dir`, and nothing else that is there. It takes no lock: whoever only
/// looks which Home has a project waits for no command that works with that one.
pub fn read_mirror(state_dir: &Path, link: &Link) -> io::Result<Option<Mirror>> {
    Ok(Mirror::stored(state_dir)?.filter(|mirror| mirror.link == *link))
}

/// What `state_dir` holds, with every change that was made there for another link. `None` when it
/// belongs to no board.
pub fn read_all_waiting(state_dir: &Path) -> io::Result<Option<(Spool, Vec<SetAside>)>> {
    if link_of(state_dir)?.is_none() {
        return Ok(None);
    }
    with_spool_lock(state_dir, || {
        let Some(spool) = Spool::read(state_dir)? else {
            return Ok(None);
        };
        let aside = set_aside(state_dir, &spool.link)?;
        Ok(Some((spool, aside)))
    })
}

/// Names what `state_dir` holds, cheap to read: while it stays the same there is nothing to read
/// again.
pub fn spool_stamp(state_dir: &Path) -> u64 {
    let mut digest = DefaultHasher::new();
    for name in [OUTBOX_FILE, MIRROR_FILE, ALIASES_FILE, REFUSAL_FILE] {
        let file = fs::metadata(state_dir.join(name)).ok();
        let file = file.map(|file| (file.len(), file.modified().ok(), of_disk(&file)));
        file.hash(&mut digest);
    }
    digest.finish()
}

/// Which file it is: each is written anew, and a clock may be coarse.
#[cfg(unix)]
fn of_disk(file: &fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::ino(file)
}

#[cfg(not(unix))]
fn of_disk(_: &fs::Metadata) -> u64 {
    0
}

/// Note that Home let the device of `link` in, or that it did not: the code and the words of that
/// refusal. What waits to be sent stays, as nothing proves who refused.
pub fn note_entry(state_dir: &Path, link: &Link, refused: Option<(&str, &str)>) -> io::Result<()> {
    let path = state_dir.join(REFUSAL_FILE);
    // It is asked for by every command, and nearly never there.
    if refused.is_none() && !path.try_exists()? {
        return Ok(());
    }
    with_spool_lock(state_dir, || {
        if link_of(state_dir)?.as_ref() != Some(link) {
            return Ok(());
        }
        let Some((code, message)) = refused else {
            return match fs::remove_file(&path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            };
        };
        let refusal = Refusal {
            link: link.clone(),
            code: code.into(),
            message: message.into(),
        };
        if Refusal::read(state_dir, link)?.as_ref() == Some(&refusal) {
            return Ok(());
        }
        write_secret_file(state_dir, REFUSAL_FILE, &serde_json::to_string(&refusal)?)
    })
}

/// Note that the change `operation` of `link` is about to be sent again after a no, or with `None`
/// that Home answered.
pub fn note_retry(state_dir: &Path, link: &Link, operation: Option<Uuid>) -> io::Result<()> {
    let path = state_dir.join(RETRY_FILE);
    if operation.is_none() && !path.try_exists()? {
        return Ok(());
    }
    with_spool_lock(state_dir, || {
        if link_of(state_dir)?.as_ref() != Some(link) {
            return Ok(());
        }
        let Some(operation_id) = operation else {
            return match fs::remove_file(&path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            };
        };
        let link = link.clone();
        let retry = Retry { link, operation_id };
        write_secret_file(state_dir, RETRY_FILE, &serde_json::to_string(&retry)?)
    })
}

/// Make a change for the link `link` on what is kept here, and keep it with the next number,
/// durably. No other process reads or changes any of it meanwhile, so two changes are never made
/// on the same state. `make` gives no change when nothing is different. `None` when `link` is no
/// longer the link of this machine.
pub fn enqueue<T, E>(
    state_dir: &Path,
    link: &Link,
    make: impl FnOnce(&Spool) -> Result<(T, Option<NewChange>), E>,
) -> io::Result<Option<Result<T, E>>> {
    with_spool_lock(state_dir, || {
        let Some(mut spool) = Spool::read(state_dir)?.filter(|spool| spool.link == *link) else {
            return Ok(None);
        };
        let (made, change) = match make(&spool) {
            Ok((made, Some(change))) => (made, change),
            Ok((made, None)) => return Ok(Some(Ok(made))),
            Err(error) => return Ok(Some(Err(error))),
        };
        // First: a name without its task does no harm, and a task without its name would be lost
        // to whoever was told of it.
        if !change.names.is_empty() {
            let (outbox, mirror) = (&spool.outbox, spool.mirror.as_ref());
            let (mut aliases, _) = Aliases::read_or_again(state_dir, link, outbox, mirror)?;
            let names = change.names.into_iter();
            aliases
                .names
                .extend(names.map(|(name, id)| (name, Alias { id, number: None })));
            aliases.write(state_dir)?;
        }
        // A copy that counts further than the outbox means the outbox was lost: a number the
        // copy shows would read there as a change that it has.
        let shown = spool.shown();
        let header = &mut spool.outbox.header;
        header.last = header.last.max(shown) + 1;
        spool.outbox.entries.push(QueuedChange {
            seq: header.last,
            operation_id: Uuid::new_v4(),
            at: SystemTime::now(),
            change: change.change,
            base: change.base,
            tasks: change.tasks,
            stopped: None,
        });
        spool.outbox.write(state_dir)?;
        Ok(Some(Ok(made)))
    })
}

/// Change what waits in the outbox of `link` by `change`, which gets the changes the board has not
/// answered, oldest first. Nothing is written when it fails, however far it got, nor when they are
/// the same after it: whoever watches the files would take that for news. `None` when `link` is no
/// longer the link of this machine.
pub fn change_waiting<T, E>(
    state_dir: &Path,
    link: &Link,
    change: impl FnOnce(&mut Vec<QueuedChange>) -> Result<T, E>,
) -> io::Result<Option<Result<T, E>>> {
    with_spool_lock(state_dir, || {
        let Some(mut spool) = Spool::read(state_dir)?.filter(|spool| spool.link == *link) else {
            return Ok(None);
        };
        let answered = spool.outbox.answered();
        let entries = &mut spool.outbox.entries;
        let from = entries.partition_point(|entry| entry.seq <= answered);
        let before = entries.split_off(from);
        let mut waiting = before.clone();
        let made = change(&mut waiting);
        if made.is_ok() && waiting != before {
            entries.append(&mut waiting);
            spool.outbox.write(state_dir)?;
        }
        Ok(Some(made))
    })
}

/// Note why Home did not take the change `seq` of `link`.
pub fn note_stopped(state_dir: &Path, link: &Link, seq: u64, stopped: Stopped) -> io::Result<()> {
    let noted = change_waiting(state_dir, link, |waiting| {
        if let Some(entry) = waiting.iter_mut().find(|entry| entry.seq == seq) {
            entry.stopped = Some(stopped);
        }
        Ok::<_, Infallible>(())
    });
    noted.map(drop)
}

/// Give every change of `link` that waits a number past `last`, in the order they have: the board
/// counted that far. So it is when the outbox was lost here, and began anew.
pub fn number_past(state_dir: &Path, link: &Link, last: u64) -> io::Result<()> {
    with_spool_lock(state_dir, || {
        let Some(mut spool) = Spool::read(state_dir)?.filter(|spool| spool.link == *link) else {
            return Ok(());
        };
        let outbox = &mut spool.outbox;
        let answered = outbox.answered();
        // What was answered is on the board, and nothing else has to be known of it.
        outbox.entries.retain(|entry| entry.seq > answered);
        outbox.header.delivered = answered.max(last);
        let mut next = outbox.header.delivered;
        for entry in &mut outbox.entries {
            next += 1;
            entry.seq = next;
        }
        outbox.header.last = outbox.header.last.max(next);
        outbox.write(state_dir)
    })
}

/// Note that Home has the change `seq` of `link`, and which numbers it gave out with it. The change
/// stays until the copy shows it. `rewrite` makes good, in it and in the later ones, what is known
/// better by now.
pub fn delivered(
    state_dir: &Path,
    link: &Link,
    seq: u64,
    numbers: &BTreeMap<Uuid, u64>,
    rewrite: impl FnOnce(&mut [QueuedChange]),
) -> io::Result<()> {
    with_spool_lock(state_dir, || {
        let Some(mut spool) = Spool::read(state_dir)?.filter(|spool| spool.link == *link) else {
            return Ok(());
        };
        let (outbox, mirror) = (&spool.outbox, spool.mirror.as_ref());
        let (mut aliases, broken) = Aliases::read_or_again(state_dir, link, outbox, mirror)?;
        let mut named = broken.is_some();
        for alias in aliases.names.values_mut() {
            if let Some(number) = numbers.get(&alias.id).filter(|_| alias.number.is_none()) {
                alias.number = Some(*number);
                named = true;
            }
        }
        if named {
            aliases.write(state_dir)?;
        }
        let shown = spool.shown();
        let outbox = &mut spool.outbox;
        outbox.header.delivered = outbox.header.delivered.max(seq);
        outbox.entries.retain(|entry| entry.seq > shown);
        let from = outbox.entries.partition_point(|entry| entry.seq < seq);
        rewrite(&mut outbox.entries[from..]);
        outbox.write(state_dir)
    })
}

/// Take a newer copy of the board. The changes that it shows are done with. False when it is of
/// another link. One without a number is not taken: nobody can say that it is the newer one.
pub fn set_mirror(state_dir: &Path, mirror: &Mirror) -> io::Result<bool> {
    if mirror.revision == 0 {
        return Err(io::Error::other("the board came without its number"));
    }
    with_spool_lock(state_dir, || {
        if link_of(state_dir)?.as_ref() != Some(&mirror.link) {
            return Ok(false);
        }
        // Two connections of one board may bring their copies in either order. How many changes
        // from here they show says nothing about the board's own.
        let newer = Mirror::stored(state_dir)
            .ok()
            .flatten()
            .is_some_and(|known| known.link == mirror.link && known.revision > mirror.revision);
        if newer {
            return Ok(true);
        }
        let kept = Mirror {
            at: Some(SystemTime::now()),
            ..mirror.clone()
        };
        write_secret_file(state_dir, MIRROR_FILE, &serde_json::to_string(&kept)?)?;
        let mut outbox = Outbox::read(state_dir, &mirror.link)?;
        if outbox.entries.is_empty() && outbox.header.last >= mirror.applied_seq {
            return Ok(true);
        }
        let header = &mut outbox.header;
        header.delivered = header.delivered.max(mirror.applied_seq);
        header.last = header.last.max(mirror.applied_seq);
        outbox
            .entries
            .retain(|entry| entry.seq > mirror.applied_seq);
        outbox.write(state_dir)?;
        Ok(true)
    })
}

#[cfg(test)]
mod tests;
