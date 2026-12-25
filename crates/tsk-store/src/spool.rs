//! What a linked machine keeps so its agents can work while the board is out of reach: a copy of
//! the tasks it needs (`mirror.json`), and the changes made on it in order (`outbox.jsonl`).
//!
//! Every change is written here before it is sent, so a link that dies while the board answers
//! loses nothing: the change is sent again, and the board tells it by its number. Numbers only
//! grow, also across links. Both files belong to the link `primary.json` names, and what an
//! earlier link left counts as gone.

use std::fs;
use std::io;
use std::path::Path;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::agents::write_state_file;
use crate::backup::with_lock_file;
use crate::domain::HumanStatus;
use crate::environments::{clear_primary, read_primary, set_primary, Primary};

pub(crate) const OUTBOX_FILE: &str = "outbox.jsonl";
pub(crate) const MIRROR_FILE: &str = "mirror.json";
/// Held while these files are read or changed together. Never held while waiting for the board.
pub(crate) const SPOOL_LOCK_FILE: &str = "spool.lock";
/// Held by the one process that sends changes, so they reach the board in order.
pub(crate) const SEND_LOCK_FILE: &str = "relay-send.lock";

pub(crate) fn is_private_state_name(name: &str) -> bool {
    [OUTBOX_FILE, MIRROR_FILE, SPOOL_LOCK_FILE, SEND_LOCK_FILE].contains(&name)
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
    /// The status its task had there. Another one on the board means someone changed it since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen: Option<HumanStatus>,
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

    /// The changes the board has not answered, oldest first.
    pub fn undelivered(&self) -> impl Iterator<Item = &QueuedChange> {
        self.after(self.header.delivered)
    }

    /// The changes past `seq`, oldest first.
    pub fn after(&self, seq: u64) -> impl Iterator<Item = &QueuedChange> {
        self.entries.iter().filter(move |entry| entry.seq > seq)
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

/// A copy of the part of the board this machine works with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mirror {
    pub link: Uuid,
    /// The last change from here the copy shows.
    pub applied_seq: u64,
    pub at: SystemTime,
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

/// Note that the board answered `change`. One it `applied` stays until the mirror shows it.
pub fn delivered(state_dir: &Path, change: &QueuedChange, applied: bool) -> io::Result<()> {
    with_spool_lock(state_dir, || {
        let Some(mut spool) =
            Spool::read(state_dir)?.filter(|spool| spool.primary.link == change.link)
        else {
            return Ok(());
        };
        let outbox = &mut spool.outbox;
        outbox.header.delivered = outbox.header.delivered.max(change.seq);
        let shown = spool.mirror.map(|mirror| mirror.applied_seq);
        outbox.entries.retain(|entry| {
            entry.seq != change.seq || (applied && shown.is_some_and(|shown| entry.seq > shown))
        });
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
        // Two connections of one board may bring their copies in either order.
        let newer = Mirror::read(state_dir, primary.link)
            .ok()
            .flatten()
            .is_some_and(|known| known.applied_seq > mirror.applied_seq);
        if newer {
            return Ok(true);
        }
        write_state_file(state_dir, MIRROR_FILE, &serde_json::to_string(mirror)?)?;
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

/// [`set_primary`], ending what an earlier link kept here. Marking for the link that is there
/// already keeps its changes.
pub fn mark_primary(
    state_dir: &Path,
    primary: &Primary,
) -> io::Result<Result<Option<Primary>, Primary>> {
    with_spool_lock(state_dir, || {
        let marked = set_primary(state_dir, primary)?;
        if marked.is_ok() {
            // Reading for the new link drops the entries of any other and keeps the count.
            Outbox::read(state_dir, primary.link)?.write(state_dir)?;
            if Mirror::read(state_dir, primary.link)
                .ok()
                .flatten()
                .is_none()
            {
                remove(state_dir, MIRROR_FILE)?;
            }
        }
        Ok(marked)
    })
}

/// [`clear_primary`], with everything that link kept here.
pub fn unmark_primary(state_dir: &Path, primary: &Primary) -> io::Result<bool> {
    with_spool_lock(state_dir, || {
        let cleared = clear_primary(state_dir, primary)?;
        if cleared {
            remove(state_dir, OUTBOX_FILE)?;
            remove(state_dir, MIRROR_FILE)?;
        }
        Ok(cleared)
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
            let marked = mark_primary(&self.0, &primary).expect("write");
            assert!(marked.is_ok());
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

        fn mirror(&self, link: Uuid, applied_seq: u64) -> bool {
            let mirror = Mirror {
                link,
                applied_seq,
                at: SystemTime::now(),
                document: "{}".into(),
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
        assert!(dir.mirror(link, 1));
        assert_eq!(dir.unshown(), [3]);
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
        let marked = mark_primary(&dir.0, &first).expect("write");
        assert_eq!(marked, Ok(None));
        assert_eq!(dir.waiting(), [1, 2]);
        assert!(dir.spool().mirror.is_some());

        let second = dir.link();
        assert!(dir.waiting().is_empty());
        assert_eq!(dir.spool().mirror, None);
        assert_eq!(dir.add(first.link, "late"), None, "the first link is over");
        assert!(!dir.mirror(first.link, 9), "and so is its copy");
        assert_eq!(dir.add(second.link, "new"), Some(3));

        // A link that could not be made is taken back: the first one counts on past it.
        assert!(mark_primary(&dir.0, &first).expect("write").is_ok());
        assert_eq!(
            (dir.waiting(), dir.add(first.link, "on")),
            (vec![], Some(4))
        );

        assert!(!unmark_primary(&dir.0, &second).expect("not this one"));
        assert!(unmark_primary(&dir.0, &first).expect("clear"));
        assert_eq!(read_spool(&dir.0).expect("read"), None);
        for name in [OUTBOX_FILE, MIRROR_FILE] {
            assert!(!dir.0.join(name).exists(), "{name}");
        }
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
