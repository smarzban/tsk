//! The board's end: run what a linked machine asks for, count its changes, and keep its copy of
//! the board up to date.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::gate::{self, Verdict};
use super::{relayed_actor, RelayAnswer, RelayCall, RELAY};
use crate::cli::context::{InvocationContext, Outcome};
use crate::cli::env::remote::{ask, Outbox, OutboxAfter, CALL_TIMEOUT, MIRROR, OUTBOX, PRIMARY};
use crate::cli::env::{hub, Board, EnvError, Linked};
use crate::cli::{owner_name, run_in, CliOutput};
use crate::domain::{DomainState, EnvId, OperationId};
use crate::environments::Primary;
use crate::spool::{Mirror, QueuedChange};
use crate::store::{document_bytes, TaskStore};
use crate::transport::{Connection, Handler, Peer, RpcError};

/// Answers one linked machine, whichever link of it asks.
pub(in crate::cli::env) struct BoardSide {
    pub(in crate::cli::env) state_dir: PathBuf,
    pub(in crate::cli::env) env: EnvId,
}

impl Handler for BoardSide {
    fn request(&self, _: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
        if method != RELAY {
            return Err(RpcError::unknown_method(method));
        }
        let call: RelayCall = serde_json::from_value(params)
            .map_err(|error| RpcError::new("invalid-params", format!("{method}: {error}")))?;
        self.answer(call).map(|answer| json!(answer))
    }
}

impl BoardSide {
    /// Run `call`, which may be refused by the gate: `run_in` asks it for every relayed command.
    fn answer(&self, call: RelayCall) -> Result<RelayAnswer, RpcError> {
        let stale = || {
            RpcError::new(
                "stale-link",
                "that link is over; tsk env sync on the board renews it",
            )
        };
        let state = TaskStore::new(&self.state_dir)
            .load()
            .map_err(|error| RpcError::new("store-error", error.to_string()))?;
        let record = state
            .environments()
            .get(&self.env)
            .filter(|record| record.link == Some(call.link))
            .ok_or_else(stale)?;
        // Without its number a change that is sent again would apply again.
        if call.seq.is_none() && matches!(gate::check(&call.command.args), Verdict::Write(_)) {
            return Err(RpcError::new("invalid-params", "a change needs its number"));
        }
        let owner = owner_name(&self.state_dir);
        let actor = relayed_actor(
            &call.command.actor,
            &self.env,
            &record.name,
            owner.as_deref(),
        );
        let mut context = InvocationContext::relayed(
            self.env.clone(),
            actor,
            call.command.roots,
            self.state_dir.clone(),
        );
        context.op_id = call.seq.map(|seq| OperationId {
            env: self.env.clone(),
            link: call.link,
            seq,
        });
        context.seen = call.command.seen.filter(|_| call.replay);
        let output = run_in(
            call.command.args,
            &mut std::io::empty(),
            false,
            call.width,
            &context,
        );
        let CliOutput {
            stdout,
            stderr,
            code,
        } = output;
        let outcome = context.outcome();
        if outcome == Outcome::OtherLink {
            return Err(stale());
        }
        Ok(RelayAnswer {
            stdout,
            stderr,
            code,
            counted: outcome != Outcome::Unsaved,
            repeated: outcome == Outcome::Repeated,
        })
    }
}

/// What a linked machine brought.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Brought {
    /// Changes the board took.
    pub applied: usize,
    /// Why it did not take the others, each naming its command.
    pub refused: Vec<String>,
}

/// Apply every change waiting on `linked`, oldest first. Each is counted in the save that
/// applies it, so one that comes again, over this connection or another, changes nothing.
pub(in crate::cli::env) fn bring_in(
    board: &Board,
    linked: &Linked,
    connection: &Connection,
) -> Result<Brought, EnvError> {
    let after = board.while_links_hold(|board| hub::restore_marker(board, linked, connection))?;
    apply_waiting(
        &board.state_dir,
        &linked.name,
        &linked.id,
        connection,
        after,
    )
}

/// [`bring_in`] for a link whose marker is known to be the board's. Takes no link lock, for a
/// caller that holds it.
pub(in crate::cli::env) fn apply_waiting(
    state_dir: &Path,
    name: &str,
    env: &EnvId,
    connection: &Connection,
    after: u64,
) -> Result<Brought, EnvError> {
    let after = OutboxAfter { after };
    let outbox: Outbox = ask(connection, name, OUTBOX, after, CALL_TIMEOUT)?;
    let count = outbox.entries.len();
    let changes: Vec<QueuedChange> = outbox
        .entries
        .into_iter()
        .map(serde_json::from_value)
        .collect::<Result<_, _>>()
        .map_err(|_| {
            EnvError::refused(
                "unsupported-outbox",
                format!(
                    "{name} has {count} changes waiting that this tsk cannot apply; update tsk here"
                ),
            )
        })?;
    let side = BoardSide {
        state_dir: state_dir.to_path_buf(),
        env: env.clone(),
    };
    let mut brought = Brought::default();
    for change in changes {
        let command = change.command.args.iter().skip(1).take(3);
        let command: Vec<String> = command.cloned().collect();
        let answer = side
            .answer(RelayCall {
                link: change.link,
                command: change.command,
                width: None,
                seq: Some(change.seq),
                replay: true,
            })
            .map_err(|error| {
                EnvError::refused("remote-refused", format!("{name}: {}", error.message))
            })?;
        if !answer.counted {
            // The ones after it must wait for it.
            let reason = answer.stderr.trim_end().to_string();
            return Err(if answer.code == 3 {
                EnvError::Store(reason)
            } else {
                // Made by a tsk that allows more than this one.
                EnvError::refused(
                    "unsupported-outbox",
                    format!("{name}: {reason}; update tsk here"),
                )
            });
        }
        if answer.repeated {
            continue;
        }
        if answer.code == 0 {
            brought.applied += 1;
        } else {
            brought.refused.push(format!(
                "{name}: not taken: {}: {}",
                command.join(" "),
                answer.stderr.trim_end()
            ));
        }
    }
    Ok(brought)
}

/// Sends a linked machine its copy of the board, each time it differs from the last one sent.
#[derive(Default)]
pub(in crate::cli::env) struct MirrorSender {
    sent: Option<(u64, String)>,
}

impl MirrorSender {
    pub(in crate::cli::env) fn send(
        &mut self,
        board: &Board,
        linked: &Linked,
        connection: &Connection,
    ) -> Result<(), EnvError> {
        // An older tsk there keeps no copy.
        let methods = &connection.hello().methods;
        if !methods.iter().any(|method| method == MIRROR) {
            return Ok(());
        }
        let state = board
            .store
            .load()
            .map_err(|error| EnvError::Store(error.to_string()))?;
        let Some((record, link)) = state
            .environments()
            .get(&linked.id)
            .and_then(|record| Some((record, record.link?)))
        else {
            return Err(hub::unlinked_meanwhile(&linked.name));
        };
        let copy = (record.applied_seq, document(&state, &linked.id)?);
        if self.sent.as_ref() == Some(&copy) {
            return Ok(());
        }
        let mirror = Mirror {
            link,
            applied_seq: copy.0,
            at: std::time::SystemTime::now(),
            document: copy.1.clone(),
        };
        if ask::<bool>(connection, &linked.name, MIRROR, &mirror, CALL_TIMEOUT)? {
            self.sent = Some(copy);
        }
        Ok(())
    }
}

fn document(state: &DomainState, env: &EnvId) -> Result<String, EnvError> {
    let bytes = document_bytes(&state.mirror_for(env));
    bytes
        .map_err(|error| EnvError::Store(error.to_string()))
        .and_then(|bytes| {
            String::from_utf8(bytes).map_err(|error| EnvError::Store(error.to_string()))
        })
}

/// Bring in what waits on the machine `env` before its link ends or is replaced, which ends the
/// outbox there too. Nothing waits for this board under a marker it does not count. For a
/// caller that holds the link lock.
pub(in crate::cli::env) fn settle(
    board: &Board,
    name: &str,
    env: &EnvId,
    connection: &Connection,
) -> Result<Brought, EnvError> {
    let marker: Option<Primary> = ask(connection, name, PRIMARY, (), CALL_TIMEOUT)?;
    match board.domain.environments().get(env) {
        Some(record) if marker.is_some_and(|marker| record.link == Some(marker.link)) => {
            apply_waiting(&board.state_dir, name, env, connection, record.applied_seq)
        }
        _ => Ok(Brought::default()),
    }
}
