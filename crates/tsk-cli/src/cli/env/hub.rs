//! `tsk env sync` and `tsk env hub`: the links a board keeps to its environments. A sync brings
//! in what waits there and leaves a fresh copy of the board. A hub does that and then stays, so
//! the commands given there run on the board as they come.

use std::io::Write;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::relay::board::{bring_in, Brought, MirrorSender};
use super::remote::{
    ask, ask_marker, connect_linked, connect_relaying, Marker, CALL_TIMEOUT, MARK_PRIMARY,
    NOT_DRAINED, PING, PRIMARY,
};
use super::{own_id, Board, EnvError, Linked};
use crate::environments::Primary;
use crate::spool::Drained;
use crate::text::terminal_text;
use crate::transport::Connection;

/// How often a held link is checked.
const PING_EVERY: Duration = Duration::from_secs(15);

/// How often a held link looks for a change on the board to copy.
const LOOK_EVERY: Duration = Duration::from_millis(500);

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

/// Hold a link to every environment, saying on `out` when each opens and ends. Returns once the
/// last one ended, which is always a refusal: a hub is stopped, it never finishes.
pub fn hub(state_dir: Option<PathBuf>, out: &mut (impl Write + Send)) -> Result<(), EnvError> {
    let board = Board::open(state_dir)?;
    let targets = board.all_linked();
    if targets.is_empty() {
        return Err(EnvError::refused(
            "unknown-environment",
            "no environment is linked; tsk env link adds one",
        ));
    }
    let (say, said) = std::sync::mpsc::channel::<String>();
    thread::scope(|scope| {
        for (name, linked) in targets {
            let (say, board) = (say.clone(), &board);
            scope.spawn(move || {
                let ended = linked.and_then(|linked| hold(board, &linked, &say));
                if let Err(error) = ended {
                    let _ = say.send(format!("lost {name}: {}", error.message()));
                }
            });
        }
        drop(say);
        for line in said {
            // Nobody listening is no reason to drop the links.
            let _ = writeln!(out, "{}", terminal_text(&line)).and_then(|()| out.flush());
        }
    });
    Err(EnvError::refused("unreachable", "every link ended"))
}

fn hold(
    board: &Board,
    linked: &Linked,
    say: &std::sync::mpsc::Sender<String>,
) -> Result<(), EnvError> {
    let connection = connect_relaying(board, linked)?;
    let brought = bring_in(board, linked, &connection)?;
    let mut mirror = MirrorSender::default();
    let mut copied = board.store.state_signature();
    if let Err(error) = mirror.send(board, &linked.name, &linked.id, &connection) {
        return Err(brought.and_then_failed(error));
    }
    let _ = say.send(format!("connected {}", linked.name));
    if brought.applied > 0 {
        let _ = say.send(format!("applied {} from {}", brought.applied, linked.name));
    }
    for refused in brought.refused {
        let _ = say.send(refused);
    }
    let mut asked = Instant::now();
    loop {
        if let Some(reason) = connection.ended_within(LOOK_EVERY) {
            return Err(EnvError::refused("unreachable", reason));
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
}
