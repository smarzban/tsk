//! What a linked machine keeps so its agents can work while the board is out of reach: a copy of
//! the tasks it needs (`mirror.json`), and the changes made on it in order (`outbox.jsonl`).
//!
//! Every change is written here before it is sent, so a link that dies while the board answers
//! loses nothing: the change is sent again, and the board tells it by its number. Numbers only
//! grow, also across links. Both files belong to the link `primary.json` names, and what an
//! earlier link left counts as gone.
//!
//! The board numbers the copies it sends here too ([`number_copy`]).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::agents::write_state_file;
use crate::backup::with_lock_file;
use crate::domain::{EnvId, HumanStatus, Task};
use crate::environments::{clear_primary, read_primary, set_primary, Primary};

pub(crate) const OUTBOX_FILE: &str = "outbox.jsonl";
pub(crate) const MIRROR_FILE: &str = "mirror.json";
/// Held while these files are read or changed together. Never held while waiting for the board.
pub(crate) const SPOOL_LOCK_FILE: &str = "spool.lock";
/// Held by the one process that sends changes, so they reach the board in order.
pub(crate) const SEND_LOCK_FILE: &str = "relay-send.lock";
/// Held while the way to a server on this machine is put in place or taken away.
pub(crate) const ENDPOINT_LOCK_FILE: &str = "relay.lock";
/// On the board: the number of the last copy made for each linked machine.
pub(crate) const REVISIONS_FILE: &str = "mirror-revisions.json";
/// The board another machine holds, as a board opened here over ssh last saw it.
pub(crate) const BOARD_COPY_FILE: &str = "board-copy.json";
/// Held while the board is read for a copy and the copy gets its number.
pub(crate) const REVISIONS_LOCK_FILE: &str = "mirror-revisions.lock";

pub(crate) fn is_private_state_name(name: &str) -> bool {
    [
        OUTBOX_FILE,
        MIRROR_FILE,
        SPOOL_LOCK_FILE,
        SEND_LOCK_FILE,
        ENDPOINT_LOCK_FILE,
        REVISIONS_FILE,
        REVISIONS_LOCK_FILE,
        BOARD_COPY_FILE,
    ]
    .contains(&name)
}

/// The review a change of its checks was meant for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeenReview {
    pub round: u32,
    /// The text of each check it sets, in the order given.
    pub checks: Vec<String>,
}

impl SeenReview {
    /// The open review of `task` and its checks at `positions`, from 1. `None` without either.
    pub fn of(task: &Task, positions: impl Iterator<Item = usize>) -> Option<Self> {
        let review = task.block.as_ref().filter(|block| block.is_review())?;
        let checks = positions
            .map(|position| Some(review.checks.get(position.checked_sub(1)?)?.text.clone()))
            .collect::<Option<_>>()?;
        Some(Self {
            round: review.round,
            checks,
        })
    }
}

/// What a change found on the machine it was made on. Something else on the board means someone
/// changed the task since.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    /// For a hand-back: the status of its task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<HumanStatus>,
    /// For checks: what they are checks of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<SeenReview>,
}

/// A command as it was given on the linked machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayedCommand {
    /// The whole command line, program name included.
    pub args: Vec<String>,
    /// Who ran it, as `TSK_AGENT` there says.
    pub actor: String,
    /// The repository it ran in, by each path that names it there. Empty outside one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roots: Vec<String>,
    /// `None` when that machine had no copy to look at, and once the board took the change as it
    /// was given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen: Option<Seen>,
}

/// One change waiting in the outbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedChange {
    pub seq: u64,
    pub link: Uuid,
    pub at: SystemTime,
    pub command: RelayedCommand,
}

/// The first line of `outbox.jsonl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Header {
    link: Uuid,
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
    fn empty(link: Uuid, last: u64) -> Self {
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

    /// Whether a change waits that a board which took everything up to `drained` has not seen.
    fn waits_past(&self, drained: Drained) -> bool {
        self.header.link != drained.link || self.undelivered().any(|entry| entry.seq > drained.seq)
    }

    fn read(state_dir: &Path, link: Uuid) -> io::Result<Self> {
        let content = match fs::read_to_string(state_dir.join(OUTBOX_FILE)) {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Self::empty(link, 0));
            }
            Err(error) => return Err(error),
        };
        let malformed = |error| io::Error::other(format!("{OUTBOX_FILE} is malformed: {error}"));
        let mut lines = content.lines();
        let header: Header =
            serde_json::from_str(lines.next().unwrap_or_default()).map_err(malformed)?;
        if header.link != link {
            return Ok(Self::empty(link, header.last));
        }
        let entries = lines
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()
            .map_err(malformed)?;
        Ok(Self { header, entries })
    }

    fn write(&self, state_dir: &Path) -> io::Result<()> {
        let mut content = serde_json::to_string(&self.header)?;
        content.push('\n');
        for entry in &self.entries {
            content.push_str(&serde_json::to_string(entry)?);
            content.push('\n');
        }
        write_state_file(state_dir, OUTBOX_FILE, &content)
    }
}

/// How far a board has taken the changes made under a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Drained {
    pub link: Uuid,
    pub seq: u64,
}

/// A copy of the part of the board this machine works with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mirror {
    pub link: Uuid,
    /// Its place among the copies the board made for this machine, from [`number_copy`].
    #[serde(default)]
    pub revision: u64,
    /// The last change from here the copy shows.
    pub applied_seq: u64,
    /// When it came, by this machine's own clock. The board leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<SystemTime>,
    /// A store document, in the format the board's tsk writes.
    pub document: String,
}

impl Mirror {
    fn read(state_dir: &Path, link: Uuid) -> io::Result<Option<Self>> {
        let content = match fs::read(state_dir.join(MIRROR_FILE)) {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mirror: Self = serde_json::from_slice(&content)
            .map_err(|error| io::Error::other(format!("{MIRROR_FILE} is malformed: {error}")))?;
        Ok(Some(mirror).filter(|mirror| mirror.link == link))
    }
}

/// The whole board of the machine `[master]` names, to look at while that one is out of reach.
/// Nothing is ever changed on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardCopy {
    /// Where `[master]` said the board is. One from another place is of no use.
    pub ssh: String,
    pub at: SystemTime,
    /// A store document, in the format the tsk there writes.
    pub document: String,
}

impl BoardCopy {
    /// The copy kept of the board at `ssh`.
    pub fn read(state_dir: &Path, ssh: &str) -> io::Result<Option<Self>> {
        let content = match fs::read(state_dir.join(BOARD_COPY_FILE)) {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let copy: Self = serde_json::from_slice(&content).map_err(|error| {
            io::Error::other(format!("{BOARD_COPY_FILE} is malformed: {error}"))
        })?;
        Ok(Some(copy).filter(|copy| copy.ssh == ssh))
    }

    pub fn write(&self, state_dir: &Path) -> io::Result<()> {
        write_state_file(state_dir, BOARD_COPY_FILE, &serde_json::to_string(self)?)
    }
}

/// The marker, the changes and the copy, as they were at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spool {
    pub primary: Primary,
    pub outbox: Outbox,
    pub mirror: Option<Mirror>,
}

impl Spool {
    fn read(state_dir: &Path) -> io::Result<Option<Self>> {
        let Some(primary) = read_primary(state_dir)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            outbox: Outbox::read(state_dir, primary.link)?,
            mirror: Mirror::read(state_dir, primary.link)?,
            primary,
        }))
    }
}

fn with_spool_lock<T>(state_dir: &Path, body: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    with_lock_file(state_dir, SPOOL_LOCK_FILE, true, body)
}

/// Run `body` as the one process that sends this machine's changes.
pub fn with_send_lock<T>(state_dir: &Path, body: impl FnOnce() -> T) -> io::Result<T> {
    with_lock_file(state_dir, SEND_LOCK_FILE, true, || Ok(body()))
}

/// Run `body`, which puts the way to a server in `state_dir` in place or takes it away.
pub fn with_endpoint_lock<T>(
    state_dir: &Path,
    body: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    with_lock_file(state_dir, ENDPOINT_LOCK_FILE, true, body)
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
    // Without a marker it may be any directory, and taking the lock would make it a private one.
    if read_primary(state_dir)?.is_none() {
        return Ok(None);
    }
    with_spool_lock(state_dir, || Spool::read(state_dir))
}

/// Give `command` the next number and keep it, durably, for the link `link`. `None` when that is
/// no longer the link of this machine.
pub fn enqueue(
    state_dir: &Path,
    link: Uuid,
    command: RelayedCommand,
) -> io::Result<Option<QueuedChange>> {
    with_spool_lock(state_dir, || {
        let Some(mut spool) = Spool::read(state_dir)?.filter(|spool| spool.primary.link == link)
        else {
            return Ok(None);
        };
        // A copy that counts further than the outbox means the outbox was lost: a number the
        // board has seen would read there as a change it has applied.
        let shown = spool.mirror.map_or(0, |mirror| mirror.applied_seq);
        let header = &mut spool.outbox.header;
        header.last = header.last.max(shown) + 1;
        let change = QueuedChange {
            seq: header.last,
            link,
            at: SystemTime::now(),
            command,
        };
        spool.outbox.entries.push(change.clone());
        spool.outbox.write(state_dir)?;
        Ok(Some(change))
    })
}

/// Note that the board answered `change`. One it `applied` stays, as it is given here, until the
/// mirror shows it.
pub fn delivered(state_dir: &Path, change: &QueuedChange, applied: bool) -> io::Result<()> {
    with_spool_lock(state_dir, || {
        let Some(mut spool) =
            Spool::read(state_dir)?.filter(|spool| spool.primary.link == change.link)
        else {
            return Ok(());
        };
        let outbox = &mut spool.outbox;
        outbox.header.delivered = outbox.header.delivered.max(change.seq);
        let shown = spool.mirror.map_or(0, |mirror| mirror.applied_seq);
        outbox
            .entries
            .retain(|entry| entry.seq != change.seq || (applied && entry.seq > shown));
        for entry in &mut outbox.entries {
            if entry.seq == change.seq {
                *entry = change.clone();
            }
        }
        outbox.write(state_dir)
    })
}

/// Take a newer copy of the board, which answers every change up to the ones it shows. False
/// when it is from another link.
pub fn set_mirror(state_dir: &Path, mirror: &Mirror) -> io::Result<bool> {
    with_spool_lock(state_dir, || {
        let Some(primary) = read_primary(state_dir)?.filter(|primary| primary.link == mirror.link)
        else {
            return Ok(false);
        };
        // Two connections of one board may bring their copies in either order. How many changes
        // from here they show says nothing about the board's own.
        let newer = Mirror::read(state_dir, primary.link)
            .ok()
            .flatten()
            .is_some_and(|known| known.revision > mirror.revision);
        if newer {
            return Ok(true);
        }
        let kept = Mirror {
            at: Some(SystemTime::now()),
            ..mirror.clone()
        };
        write_state_file(state_dir, MIRROR_FILE, &serde_json::to_string(&kept)?)?;
        let mut outbox = Outbox::read(state_dir, primary.link)?;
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

/// What [`mark_primary`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Marked {
    /// It is marked. The marker this replaced, if any.
    Replacing(Option<Primary>),
    /// It belongs to another board, whose marker stays.
    OtherBoard(Primary),
    /// Changes wait under the link it has now that its board has not taken. Nothing changed.
    Waiting,
}

/// [`set_primary`], ending what an earlier link kept here. With `drained`, only when nothing
/// waits past it, so a change that came after the board looked is never dropped. Marking for the
/// link that is there already, or was, keeps its changes and counts on from `drained`.
pub fn mark_primary(
    state_dir: &Path,
    primary: &Primary,
    drained: Option<Drained>,
) -> io::Result<Marked> {
    with_spool_lock(state_dir, || {
        let replaced = read_primary(state_dir)?
            .filter(|marker| marker.id == primary.id && marker.link != primary.link);
        if let (Some(marker), Some(drained)) = (replaced, drained) {
            if marker.link != drained.link
                || Outbox::read(state_dir, marker.link)?.waits_past(drained)
            {
                return Ok(Marked::Waiting);
            }
        }
        let before = match set_primary(state_dir, primary)? {
            Ok(before) => before,
            Err(other) => return Ok(Marked::OtherBoard(other)),
        };
        // Reading for the new link drops the entries of any other and keeps the count.
        let mut outbox = Outbox::read(state_dir, primary.link)?;
        if let Some(drained) = drained.filter(|drained| drained.link == primary.link) {
            // An outbox that is gone would give out numbers the board has seen.
            let header = &mut outbox.header;
            header.delivered = header.delivered.max(drained.seq);
            header.last = header.last.max(drained.seq);
        }
        outbox.write(state_dir)?;
        if Mirror::read(state_dir, primary.link)
            .ok()
            .flatten()
            .is_none()
        {
            remove(state_dir, MIRROR_FILE)?;
        }
        Ok(Marked::Replacing(before))
    })
}

/// What [`unmark_primary`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unmarked {
    Cleared,
    /// The marker is of another link, or there is none.
    AnotherLink,
    /// As [`Marked::Waiting`].
    Waiting,
}

/// [`clear_primary`], with everything that link kept here. With `drained`, only when nothing
/// waits past it.
pub fn unmark_primary(
    state_dir: &Path,
    primary: &Primary,
    drained: Option<Drained>,
) -> io::Result<Unmarked> {
    with_spool_lock(state_dir, || {
        let ours = read_primary(state_dir)?.is_some_and(|marker| marker.link == primary.link);
        if let Some(drained) = drained.filter(|_| ours) {
            if Outbox::read(state_dir, primary.link)?.waits_past(drained) {
                return Ok(Unmarked::Waiting);
            }
        }
        if !clear_primary(state_dir, primary)? {
            return Ok(Unmarked::AnotherLink);
        }
        remove(state_dir, OUTBOX_FILE)?;
        remove(state_dir, MIRROR_FILE)?;
        Ok(Unmarked::Cleared)
    })
}

fn remove(state_dir: &Path, name: &str) -> io::Result<()> {
    match fs::remove_file(state_dir.join(name)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::domain::EnvId;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "tsk-spool-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("dir");
            Self(dir)
        }

        /// Mark it for a new link of one board.
        fn link(&self) -> Primary {
            let id = EnvId::parse("mac-11111111").expect("id");
            let primary = Primary::new(id, "mac".into(), "devbox".into());
            let marked = mark_primary(&self.0, &primary, None).expect("write");
            assert!(matches!(marked, Marked::Replacing(_)), "{marked:?}");
            primary
        }

        fn add(&self, link: Uuid, text: &str) -> Option<u64> {
            enqueue(&self.0, link, command(text))
                .expect("write")
                .map(|change| change.seq)
        }

        fn spool(&self) -> Spool {
            read_spool(&self.0).expect("read").expect("marked")
        }

        fn waiting(&self) -> Vec<u64> {
            let spool = self.spool();
            spool.outbox.undelivered().map(|entry| entry.seq).collect()
        }

        /// The changes a reader lays over the mirror.
        fn unshown(&self) -> Vec<u64> {
            let spool = self.spool();
            let shown = spool.mirror.map_or(0, |mirror| mirror.applied_seq);
            spool.outbox.after(shown).map(|entry| entry.seq).collect()
        }

        /// Bring the first copy that shows the changes up to `applied_seq`.
        fn mirror(&self, link: Uuid, applied_seq: u64) -> bool {
            self.copy(link, applied_seq * 10, applied_seq, "{}")
        }

        fn copy(&self, link: Uuid, revision: u64, applied_seq: u64, document: &str) -> bool {
            let mirror = Mirror {
                link,
                revision,
                applied_seq,
                at: None,
                document: document.into(),
            };
            set_mirror(&self.0, &mirror).expect("write")
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn command(text: &str) -> RelayedCommand {
        RelayedCommand {
            args: ["tsk", "reply", "T1", text].map(str::to_string).to_vec(),
            actor: "claude".into(),
            roots: Vec::new(),
            seen: None,
        }
    }

    #[test]
    fn a_board_copy_is_only_of_the_board_it_was_taken_from() {
        let dir = Dir::new();
        assert_eq!(BoardCopy::read(&dir.0, "sam@box").expect("none"), None);
        let copy = BoardCopy {
            ssh: "sam@box".into(),
            at: SystemTime::now(),
            document: "{}".into(),
        };
        copy.write(&dir.0).expect("write");
        let kept = BoardCopy::read(&dir.0, "sam@box").expect("read");
        assert_eq!(kept.as_ref(), Some(&copy));
        assert_eq!(BoardCopy::read(&dir.0, "sam@other").expect("read"), None);
        assert!(is_private_state_name(BOARD_COPY_FILE));
    }

    #[test]
    fn a_change_waits_until_it_is_answered_and_shows_until_the_mirror_has_it() {
        let dir = Dir::new();
        assert_eq!(read_spool(&dir.0).expect("read"), None);
        assert_eq!(read_spool(&dir.0.join("nowhere")).expect("read"), None);
        assert_eq!(fs::read_dir(&dir.0).expect("dir").count(), 0);
        let link = dir.link().link;
        assert!(dir.mirror(link, 0));
        for (seq, text) in [(1, "a\nb"), (2, "two"), (3, "three")] {
            assert_eq!(dir.add(link, text), Some(seq));
        }
        assert_eq!(dir.waiting(), [1, 2, 3]);
        let first = dir.spool().outbox.undelivered().next().cloned();
        let first = first.expect("an entry");
        assert_eq!(first.command, command("a\nb"));

        // Applied: answered, and still laid over the mirror that does not show it.
        delivered(&dir.0, &first, true).expect("write");
        assert_eq!((dir.waiting(), dir.unshown()), (vec![2, 3], vec![1, 2, 3]));
        // Refused: there is nothing to show.
        let second = dir.spool().outbox.undelivered().next().cloned();
        delivered(&dir.0, &second.expect("an entry"), false).expect("write");
        assert_eq!((dir.waiting(), dir.unshown()), (vec![3], vec![1, 3]));
        assert!(dir.mirror(link, 2));
        assert_eq!((dir.waiting(), dir.unshown()), (vec![3], vec![3]));
        // An older copy that arrives late takes nothing back.
        let known = dir.spool().mirror;
        assert_eq!(known.as_ref().map(|mirror| mirror.applied_seq), Some(2));
        assert!(dir.mirror(link, 1));
        assert_eq!((dir.unshown(), dir.spool().mirror), (vec![3], known));
        assert!(dir.mirror(link, 3));
        assert_eq!((dir.waiting(), dir.unshown()), (vec![], vec![]));
        assert_eq!(dir.add(link, "four"), Some(4), "an empty outbox counts on");
    }

    #[test]
    fn a_later_link_starts_empty_and_never_reuses_a_number() {
        let dir = Dir::new();
        let first = dir.link();
        assert!(dir.mirror(first.link, 0));
        dir.add(first.link, "one");
        dir.add(first.link, "two");

        // Marked again for the same link: its marker got lost, its changes did not.
        fs::remove_file(dir.0.join(crate::environments::PRIMARY_FILE)).expect("lose it");
        let marked = mark_primary(&dir.0, &first, None).expect("write");
        assert_eq!(marked, Marked::Replacing(None));
        assert_eq!(dir.waiting(), [1, 2]);
        assert!(dir.spool().mirror.is_some());

        let second = dir.link();
        assert!(dir.waiting().is_empty());
        assert_eq!(dir.spool().mirror, None);
        assert_eq!(dir.add(first.link, "late"), None, "the first link is over");
        assert!(!dir.mirror(first.link, 9), "and so is its copy");
        assert_eq!(dir.add(second.link, "new"), Some(3));

        // A link that could not be made is taken back: the first one counts on past it.
        let marked = mark_primary(&dir.0, &first, None).expect("write");
        assert_eq!(marked, Marked::Replacing(Some(second.clone())));
        assert_eq!(
            (dir.waiting(), dir.add(first.link, "on")),
            (vec![], Some(4))
        );

        let unmark = |primary| unmark_primary(&dir.0, primary, None).expect("write");
        assert_eq!(unmark(&second), Unmarked::AnotherLink);
        assert_eq!(unmark(&first), Unmarked::Cleared);
        assert_eq!(read_spool(&dir.0).expect("read"), None);
        for name in [OUTBOX_FILE, MIRROR_FILE] {
            assert!(!dir.0.join(name).exists(), "{name}");
        }
    }

    /// The board looked before the last change was made here.
    #[test]
    fn a_link_does_not_end_while_a_change_waits_that_its_board_has_not_seen() {
        let dir = Dir::new();
        let first = dir.link();
        let link = first.link;
        dir.add(link, "one");
        dir.add(link, "two");
        let next = Primary::new(first.id.clone(), "mac".into(), "devbox".into());
        let mark = |to: &Primary, link, seq| {
            mark_primary(&dir.0, to, Some(Drained { link, seq })).expect("write")
        };
        let unmark =
            |link, seq| unmark_primary(&dir.0, &first, Some(Drained { link, seq })).expect("write");
        let before = dir.spool();
        assert_eq!(mark(&next, link, 1), Marked::Waiting);
        assert_eq!(unmark(link, 1), Unmarked::Waiting);
        // What another link's changes came to says nothing about these.
        assert_eq!(mark(&next, next.link, 2), Marked::Waiting);
        assert_eq!(unmark(next.link, 2), Unmarked::Waiting);
        assert_eq!(dir.spool(), before);

        // One the board answered on another connection meanwhile does not wait.
        let second = before.outbox.undelivered().nth(1).expect("two").clone();
        delivered(&dir.0, &second, true).expect("write");
        assert_eq!(mark(&next, link, 1), Marked::Replacing(Some(first.clone())));
        assert_eq!(dir.add(next.link, "three"), Some(3));

        // Nor does a link that could not be made end with what was given under it.
        assert_eq!(mark(&first, next.link, 0), Marked::Waiting);
        assert_eq!(dir.waiting(), [3]);
        assert_eq!(mark(&first, next.link, 3), Marked::Replacing(Some(next)));
        assert_eq!(unmark(link, 3), Unmarked::Cleared);

        // Marked again as the same link, it counts on where the board is.
        assert_eq!(mark(&first, link, 3), Marked::Replacing(None));
        assert_eq!((dir.waiting(), dir.add(link, "on")), (vec![], Some(4)));
    }

    /// Both copies show the same changes from here: only the board's own differ.
    #[test]
    fn a_copy_of_an_older_board_never_replaces_a_newer_one() {
        let dir = Dir::new();
        let link = dir.link().link;
        let shown = || dir.spool().mirror.expect("a copy").document;
        assert!(dir.copy(link, 7, 0, "with a step"));
        assert!(dir.copy(link, 6, 0, "without it"));
        assert_eq!(shown(), "with a step");
        assert!(dir.copy(link, 8, 0, "with another"));
        assert_eq!(shown(), "with another");
    }

    /// The board's clock may be anywhere.
    #[test]
    fn a_copy_is_as_old_as_this_machine_has_it() {
        let dir = Dir::new();
        let before = SystemTime::now();
        let mirror = Mirror {
            link: dir.link().link,
            revision: 1,
            applied_seq: 0,
            at: Some(before + std::time::Duration::from_secs(3600)),
            document: "{}".into(),
        };
        assert!(set_mirror(&dir.0, &mirror).expect("write"));
        let at = dir.spool().mirror.expect("a copy").at.expect("a time");
        assert!((before..=SystemTime::now()).contains(&at), "{at:?}");
    }

    #[test]
    fn copies_are_numbered_in_the_order_the_board_was_read() {
        let dir = Dir::new();
        let [one, other] = ["box-11111111", "mac-22222222"].map(|id| EnvId::parse(id).expect("id"));
        let number = |env: &EnvId| {
            let numbered = number_copy(&dir.0, env, |last| Ok::<_, ()>(Some(last)));
            numbered.expect("write").expect("read").expect("a copy")
        };
        let (first, last) = number(&one);
        assert_eq!(last, 0);
        assert_eq!(number(&other).1, 0, "each machine has its own");
        // Asked for within one millisecond, or with the clock set back.
        let ahead = first + 1_000_000;
        let content = format!(r#"{{"{one}":{ahead}}}"#);
        fs::write(dir.0.join(REVISIONS_FILE), content).expect("write");
        assert_eq!(number(&one), (ahead + 1, ahead));
        let none = number_copy(&dir.0, &one, |_| Ok::<Option<()>, ()>(None));
        assert_eq!(none.expect("read"), Ok(None));
        assert_eq!(number(&one), (ahead + 2, ahead + 1), "no copy, no number");
        // Lost, it goes on from the clock, not from nothing.
        fs::remove_file(dir.0.join(REVISIONS_FILE)).expect("lose it");
        assert!(number(&one).0 >= first);

        // Nobody reads the board for a copy while another process does.
        let reading = number_copy(&dir.0, &one, |_| {
            let lock = fs::File::open(dir.0.join(REVISIONS_LOCK_FILE)).expect("lock");
            Err::<Option<()>, _>(lock.try_lock().is_err())
        });
        assert_eq!(reading.expect("read"), Err(true));
    }

    #[test]
    fn a_lost_outbox_never_gives_out_a_number_the_board_has_seen() {
        let dir = Dir::new();
        let link = dir.link().link;
        assert!(dir.mirror(link, 40));
        fs::remove_file(dir.0.join(OUTBOX_FILE)).expect("lose it");
        assert_eq!(dir.add(link, "new"), Some(41));
        // One that cannot be read refuses, where an empty one would drop what waits in it.
        fs::write(dir.0.join(OUTBOX_FILE), "{").expect("break it");
        assert!(enqueue(&dir.0, link, command("x")).is_err());
        assert_eq!(fs::read(dir.0.join(OUTBOX_FILE)).expect("kept"), b"{");
    }
}
