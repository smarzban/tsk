//! `tsk env sync`, `tsk env hub` and `tsk env bridge`: the links a board keeps to its
//! environments. A sync brings in what waits there and leaves a fresh copy of the board. A hub
//! does that and then stays, so the commands given there run on the board as they come, and a
//! board opened there shows this one.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, ScopedJoinHandle};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::relay::board::{bring_in, Brought, MirrorSender};
use super::remote::{
    ask, ask_marker, connect_linked, connect_relaying, Marker, CALL_TIMEOUT, MARK_PRIMARY,
    NOT_DRAINED, PING, PRIMARY,
};
use super::remote_board::serve::{look, tell_changed, LOOK_EVERY};
use super::{own_id, Board, EnvError, Linked, Target};
use crate::domain::EnvId;
use crate::environments::{with_hub_lock, HubStatus, Primary};
use crate::spool::Drained;
use crate::text::terminal_text;
use crate::transport::{Connection, Peer};

/// How often a held link is checked.
const PING_EVERY: Duration = Duration::from_secs(15);

/// How often a hub reads `config.toml` again.
const CONFIG_EVERY: Duration = Duration::from_secs(5);

/// The waits between two tries to open a link: twice as long each time.
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(60);

/// One environment after a sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Synced {
    pub name: String,
    pub result: Result<Brought, EnvError>,
}

/// Bring in the changes waiting on `name`, or on every environment. Each is on its own: one out
/// of reach does not stop the others.
pub fn sync(name: Option<&str>, state_dir: Option<PathBuf>) -> Result<Vec<Synced>, EnvError> {
    let board = Board::open(state_dir)?;
    let targets = match name {
        Some(name) => vec![(name.to_string(), Ok(board.linked(name)?))],
        None => board.all_linked(),
    };
    Ok(targets
        .into_iter()
        .map(|(name, linked)| Synced {
            result: linked.and_then(|linked| sync_one(&board, &linked)),
            name,
        })
        .collect())
}

fn sync_one(board: &Board, linked: &Linked) -> Result<Brought, EnvError> {
    let connection = connect_linked(board, linked)?;
    let brought = bring_in(board, linked, &connection)?;
    match MirrorSender::default().send(board, &linked.name, &linked.id, &connection) {
        Ok(()) => Ok(brought),
        Err(error) => Err(brought.and_then_failed(error)),
    }
}

pub(super) fn unlinked_meanwhile(name: &str) -> EnvError {
    EnvError::refused(
        "unknown-environment",
        format!("{name} was unlinked meanwhile"),
    )
}

/// Changes were made on `name` each time the board had taken the ones before.
pub(super) fn still_waiting(name: &str) -> EnvError {
    EnvError::refused(
        NOT_DRAINED,
        format!("changes keep coming from {name}; try again"),
    )
}

/// Mark the machine again when its marker got lost, which would leave it writing to a store of
/// its own. Refuses when it was unlinked while other machines were asked, and otherwise says how
/// far its changes were applied. Marker and board name the same link after this.
pub(super) fn restore_marker(
    board: &Board,
    linked: &Linked,
    connection: &Connection,
) -> Result<u64, EnvError> {
    let name = &linked.name;
    let Some(record) = board
        .domain
        .environments()
        .get(&linked.id)
        .filter(|record| record.name == *name)
    else {
        return Err(unlinked_meanwhile(name));
    };
    let own = own_id(&board.state_dir)?;
    let marked: Option<Primary> = ask(connection, name, PRIMARY, (), CALL_TIMEOUT)?;
    let lost = marked.is_none();
    let link = match marked.filter(|marked| marked.id == own && marked.env == *name) {
        Some(marked) => marked.link,
        None => {
            let mut primary = Primary::new(own, crate::backup::hostname(), name.clone());
            // The same link again, so what waits there under it still counts.
            primary.link = record.link.unwrap_or(primary.link);
            let link = primary.link;
            // Its count goes with it, in case the outbox was lost too.
            let drained = record.link.filter(|_| lost).map(|link| Drained {
                link,
                seq: record.applied_seq,
            });
            let marker = Marker { primary, drained };
            if ask_marker::<Value>(connection, name, MARK_PRIMARY, &marker)?.is_none() {
                return Err(still_waiting(name));
            }
            link
        }
    };
    if record.link == Some(link) {
        return Ok(record.applied_seq);
    }
    // Linked by a tsk that did not keep it, or a link that was cut short between its two halves.
    // Everything waiting there was made under the marker's link, so it counts from the start.
    board
        .store
        .locked_transition_if_changed(|domain| Ok(((), domain.begin_link(&linked.id, link))))
        .map_err(EnvError::Store)?;
    Ok(0)
}

/// Hold a link to every environment until `stop` says so, whatever happens to one meanwhile. Says
/// on `out` when each opens and ends. Machines linked or unlinked while it runs come and go.
///
/// `tsk env hub` and `tsk env bridge` are both this: every link is opened from the board's
/// machine, so it takes no difference whether that one stays on or is a laptop.
pub fn hub(
    state_dir: Option<PathBuf>,
    out: &mut impl Write,
    stop: &dyn Fn() -> bool,
) -> Result<(), EnvError> {
    let board = Board::open(state_dir)?;
    if board.all_linked().is_empty() {
        return Err(EnvError::refused(
            "unknown-environment",
            "no environment is linked; tsk env link adds one",
        ));
    }
    let state_dir = board.state_dir.clone();
    with_hub_lock(&state_dir, || hold_all(board, out, stop))
        .map_err(|error| EnvError::Store(format!("could not lock the links: {error}")))?
        .ok_or_else(|| {
            EnvError::refused(
                "already-running",
                "another tsk env hub or bridge holds the links of this board",
            )
        })
}

/// One machine a hub holds a link to.
struct Held<'scope> {
    target: Target,
    line: Arc<Line>,
    /// `None` when the board does not know how to reach it: nothing to try before that changes.
    thread: Option<ScopedJoinHandle<'scope, ()>>,
}

/// What a hub and the thread of one link share.
#[derive(Default)]
struct Line {
    over: AtomicBool,
    peer: Mutex<Option<Peer>>,
}

impl Line {
    fn over(&self) -> bool {
        self.over.load(Ordering::SeqCst)
    }

    fn carry(&self, peer: &Peer) {
        *self.peer.lock().unwrap_or_else(PoisonError::into_inner) = Some(peer.clone());
        if self.over() {
            peer.close();
        }
    }

    /// End the link, also one that waits for an answer.
    fn end(&self) {
        self.over.store(true, Ordering::SeqCst);
        let peer = self.peer.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(peer) = &*peer {
            peer.close();
        }
    }
}

fn hold_all(mut board: Board, out: &mut impl Write, stop: &dyn Fn() -> bool) {
    let status = &HubStatus::publish(&board.state_dir);
    let (say, said) = mpsc::channel::<String>();
    let mut write = |line: String| {
        // Nobody listening is no reason to drop the links.
        let _ = writeln!(out, "{}", terminal_text(&line)).and_then(|()| out.flush());
    };
    thread::scope(|scope| {
        let mut held: BTreeMap<EnvId, Held> = BTreeMap::new();
        let mut read = board.store.state_signature();
        let mut looked = Instant::now();
        while !stop() {
            status.retry();
            let wanted = board.links();
            held.retain(|id, link| {
                if !wanted
                    .iter()
                    .any(|(known, target)| known == id && *target == link.target)
                {
                    // One that is reached another way now starts again once this one has ended:
                    // two at a time would take each other's place there.
                    link.line.end();
                }
                let ended = link
                    .thread
                    .as_ref()
                    .is_none_or(|thread| thread.is_finished());
                !(ended && link.line.over())
            });
            for (id, target) in wanted {
                held.entry(id).or_insert_with(|| {
                    let line = Arc::new(Line::default());
                    let (name, linked) = &target;
                    let thread = match linked {
                        Ok(linked) => {
                            let (linked, line, say) =
                                (linked.clone(), Arc::clone(&line), say.clone());
                            let state_dir = board.state_dir.clone();
                            Some(scope.spawn(move || {
                                stay_linked(state_dir, &linked, &line, status, &say)
                            }))
                        }
                        Err(error) => {
                            let _ = say.send(format!("lost {name}: {}", error.message()));
                            None
                        }
                    };
                    Held {
                        target,
                        line,
                        thread,
                    }
                });
            }
            if let Ok(line) = said.recv_timeout(LOOK_EVERY) {
                write(line);
                said.try_iter().for_each(&mut write);
            }
            // The store says when it changed. How a machine is reached is in config.toml.
            let now = board.store.state_signature();
            if now != read || looked.elapsed() >= CONFIG_EVERY {
                // One that cannot be read right now leaves the links as they are.
                if let Ok(again) = Board::open(Some(board.state_dir.clone())) {
                    (board, read) = (again, now);
                }
                looked = Instant::now();
            }
        }
        held.values().for_each(|link| link.line.end());
    });
    said.try_iter().for_each(&mut write);
}

/// Keep the link to one machine, opening it again each time it ends.
fn stay_linked(
    state_dir: PathBuf,
    linked: &Linked,
    line: &Line,
    status: &HubStatus,
    say: &Sender<String>,
) {
    let mut wait = RETRY_FIRST;
    let mut told: Option<String> = None;
    while !line.over() {
        let mut opened = false;
        let ended = Board::open(Some(state_dir.clone()))
            .and_then(|board| hold(&board, linked, line, status, say, &mut opened));
        let reason = match ended {
            Ok(()) => return,
            Err(error) => error.message().to_string(),
        };
        if line.over() {
            return;
        }
        if opened {
            wait = RETRY_FIRST;
        }
        // The same reason again and again tells nobody anything.
        if opened || told.as_ref() != Some(&reason) {
            let _ = say.send(format!("lost {}: {reason}", linked.name));
            told = Some(reason);
        }
        let until = Instant::now() + wait;
        while !line.over() && Instant::now() < until {
            thread::sleep(LOOK_EVERY.min(until.saturating_duration_since(Instant::now())));
        }
        wait = (wait * 2).min(RETRY_MAX);
    }
}

/// Open the link to one machine and work it until it ends, which is a refusal, or until it is no
/// longer wanted. `opened` once it is up.
fn hold(
    board: &Board,
    linked: &Linked,
    line: &Line,
    status: &HubStatus,
    say: &Sender<String>,
    opened: &mut bool,
) -> Result<(), EnvError> {
    let connection = connect_relaying(board, linked, &|| line.over())?;
    line.carry(connection.peer());
    let brought = bring_in(board, linked, &connection)?;
    let mut mirror = MirrorSender::default();
    let mut copied = board.store.state_signature();
    if let Err(error) = mirror.send(board, &linked.name, &linked.id, &connection) {
        return Err(brought.and_then_failed(error));
    }
    *opened = true;
    let _connected = status.connected(&linked.id);
    let _ = say.send(format!("connected {}", linked.name));
    if brought.applied > 0 {
        let _ = say.send(format!("applied {} from {}", brought.applied, linked.name));
    }
    for refused in brought.refused {
        let _ = say.send(refused);
    }
    let mut told = look(&board.store);
    let mut asked = Instant::now();
    while !line.over() {
        if let Some(reason) = connection.ended_within(LOOK_EVERY) {
            return Err(EnvError::refused("unreachable", reason));
        }
        // First, for whoever looks at the board there. The copy is for when this link is gone.
        let seen = look(&board.store);
        if seen != told {
            told = seen;
            tell_changed(connection.peer());
        }
        // Taken before the store is read: a save between the two shows as a change next time.
        let now = board.store.state_signature();
        if now != copied {
            match mirror.send(board, &linked.name, &linked.id, &connection) {
                Ok(()) => copied = now,
                // One that cannot be read right now is tried again. The link is no worse for it.
                Err(EnvError::Store(_)) => {}
                Err(error) => return Err(error),
            }
        }
        if asked.elapsed() >= PING_EVERY {
            ask::<Value>(&connection, &linked.name, PING, (), CALL_TIMEOUT)?;
            asked = Instant::now();
        }
    }
    Ok(())
}
