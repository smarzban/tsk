//! `tsk env sync` and `tsk env hub`: the links a board keeps to its environments. Nothing is
//! queued on another machine yet, so today they prove the links and hold them open.

use std::io::Write;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use serde_json::Value;

use super::remote::{
    ask, connect_linked, Outbox, OutboxAfter, CALL_TIMEOUT, MARK_PRIMARY, OUTBOX, PING,
};
use super::{own_id, Board, EnvError, Linked};
use crate::environments::Primary;
use crate::text::terminal_text;

/// How often a held link is checked.
const PING_EVERY: Duration = Duration::from_secs(15);

/// One environment after a sync: `Ok` when it had nothing left to bring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Synced {
    pub name: String,
    pub result: Result<(), EnvError>,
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

fn sync_one(board: &Board, linked: &Linked) -> Result<(), EnvError> {
    let connection = connect_linked(board, linked)?;
    // A marker that got lost would leave that machine writing to a store of its own.
    let primary = Primary::new(
        own_id(&board.state_dir)?,
        crate::backup::hostname(),
        linked.name.clone(),
    );
    ask::<Value>(
        &connection,
        &linked.name,
        MARK_PRIMARY,
        &primary,
        CALL_TIMEOUT,
    )?;
    let after = OutboxAfter {
        after: linked.applied_seq,
    };
    let outbox: Outbox = ask(&connection, &linked.name, OUTBOX, after, CALL_TIMEOUT)?;
    if outbox.entries.is_empty() {
        return Ok(());
    }
    Err(EnvError::refused(
        "unsupported-outbox",
        format!(
            "{} has {} changes waiting that this tsk cannot apply; update tsk here",
            linked.name,
            outbox.entries.len()
        ),
    ))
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
    let connection = connect_linked(board, linked)?;
    ask::<Value>(&connection, &linked.name, PING, (), CALL_TIMEOUT)?;
    let _ = say.send(format!("connected {}", linked.name));
    loop {
        if let Some(reason) = connection.ended_within(PING_EVERY) {
            return Err(EnvError::refused("unreachable", reason));
        }
        ask::<Value>(&connection, &linked.name, PING, (), CALL_TIMEOUT)?;
    }
}
