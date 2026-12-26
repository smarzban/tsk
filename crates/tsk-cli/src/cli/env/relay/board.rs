//! The board's end: run what a linked machine asks for, count its changes, and keep its copy of
//! the board up to date.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::gate::{self, Verdict};
use super::{not_taken, relayed_actor, RelayAnswer, RelayCall, RELAY};
use crate::cli::context::{InvocationContext, Outcome};
use crate::cli::env::remote::{ask, Outbox, OutboxAfter, CALL_TIMEOUT, MIRROR, OUTBOX, PRIMARY};
use crate::cli::env::remote_board::serve::BoardServer;
use crate::cli::env::{hub, own_id, Board, EnvError, Linked};
use crate::cli::{owner_name, run_in, CliOutput};
use crate::domain::{DomainState, EnvId, OperationId};
use crate::environments::Primary;
use crate::spool::{number_copy, Drained, Mirror, QueuedChange};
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
            // Whoever shows the board there is one of that machine's programs, like whoever gives
            // a command there.
            return BoardServer::for_linked(&self.state_dir, self.env.clone())
                .answer(method, params)
                .unwrap_or_else(|| Err(RpcError::unknown_method(method)));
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
        // One that comes as it is given is judged by the board alone: the copy there may be a
        // moment old.
        context.seen = call.replay.then(|| call.command.seen.unwrap_or_default());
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

impl Brought {
    fn add(&mut self, more: Self) {
        self.applied += more.applied;
        self.refused.extend(more.refused);
    }

    /// `error`, which ended the work, with what was refused before it: the board has counted
    /// those, so nobody will hear of them again.
    pub(in crate::cli::env) fn and_then_failed(self, error: EnvError) -> EnvError {
        let said = |message: String| [vec![message], self.refused].concat().join("; ");
        match error {
            EnvError::Refused { code, message } => EnvError::refused(code, said(message)),
            EnvError::Config(message) => EnvError::Config(said(message)),
            EnvError::Store(message) => EnvError::Store(said(message)),
        }
    }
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
    .map(|(brought, _)| brought)
}

/// [`bring_in`] for a link whose marker is known to be the board's, and how far that went. Takes
/// no link lock, for a caller that holds it.
fn apply_waiting(
    state_dir: &Path,
    name: &str,
    env: &EnvId,
    connection: &Connection,
    after: u64,
) -> Result<(Brought, u64), EnvError> {
    let outbox: Outbox = ask(
        connection,
        name,
        OUTBOX,
        OutboxAfter { after },
        CALL_TIMEOUT,
    )?;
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
    let mut drained = after;
    for change in changes {
        let args = change.command.args.clone();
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
            });
        let answer = match answer {
            Ok(answer) => answer,
            Err(error) => return Err(brought.and_then_failed(error)),
        };
        if !answer.counted {
            // The ones after it must wait for it.
            let reason = answer.stderr.trim_end().to_string();
            return Err(brought.and_then_failed(if answer.code == 3 {
                EnvError::Store(reason)
            } else {
                // Made by a tsk that allows more than this one.
                EnvError::refused(
                    "unsupported-outbox",
                    format!("{name}: {reason}; update tsk here"),
                )
            }));
        }
        drained = change.seq;
        if answer.repeated {
            continue;
        }
        if answer.code == 0 {
            brought.applied += 1;
        } else {
            brought
                .refused
                .push(format!("{name}: {}", not_taken(&args, &answer)));
        }
    }
    Ok((brought, drained))
}

/// Sends a linked machine its copy of the board, each time it differs from the last one sent.
#[derive(Default)]
pub(in crate::cli::env) struct MirrorSender {
    /// The number of that one, and what it showed.
    sent: Option<(u64, Shown)>,
}

/// What a copy shows: the last change from there, and the document.
type Shown = (u64, String);

impl MirrorSender {
    pub(in crate::cli::env) fn send(
        &mut self,
        board: &Board,
        name: &str,
        env: &EnvId,
        connection: &Connection,
    ) -> Result<(), EnvError> {
        // An older tsk there keeps no copy.
        let methods = &connection.hello().methods;
        if !methods.iter().any(|method| method == MIRROR) {
            return Ok(());
        }
        let numbered = number_copy(&board.state_dir, env, |last| {
            let state = board
                .store
                .load()
                .map_err(|error| EnvError::Store(error.to_string()))?;
            let Some((record, link)) = state
                .environments()
                .get(env)
                .and_then(|record| Some((record, record.link?)))
            else {
                return Err(hub::unlinked_meanwhile(name));
            };
            let shown = (record.applied_seq, document(&state, env)?);
            // The last one there, unless another process sent one after it.
            let there = matches!(&self.sent, Some((sent, same)) if *sent == last && *same == shown);
            Ok((!there).then_some((link, shown)))
        });
        let numbered = numbered.map_err(|error| EnvError::Store(error.to_string()))??;
        let Some((revision, (link, shown))) = numbered else {
            return Ok(());
        };
        let mirror = Mirror {
            link,
            revision,
            applied_seq: shown.0,
            at: None,
            document: shown.1.clone(),
        };
        if ask::<bool>(connection, name, MIRROR, &mirror, CALL_TIMEOUT)? {
            self.sent = Some((revision, shown));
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

/// How often a link that ends asks for the changes made since it last did.
const SETTLE_TRIES: usize = 10;

/// Bring in what waits on the machine `env`, then `close` its outbox there: end or replace its
/// link. That gets the marker there, and how far its changes were taken when the board counts
/// them, and gives `None` when more came meanwhile, which starts this over. Nothing waits for
/// this board under a marker it does not count. For a caller that holds the link lock.
pub(in crate::cli::env) fn settle<T>(
    board: &Board,
    name: &str,
    env: &EnvId,
    connection: &Connection,
    close: impl Fn(Option<Primary>, Option<Drained>) -> Result<Option<T>, EnvError>,
) -> Result<(Brought, T), EnvError> {
    let mut brought = Brought::default();
    let own = own_id(&board.state_dir)?;
    let record = board.domain.environments().get(env);
    let mut after = record.map_or(0, |record| record.applied_seq);
    for _ in 0..SETTLE_TRIES {
        let marker = ask::<Option<Primary>>(connection, name, PRIMARY, (), CALL_TIMEOUT);
        let marker = match marker {
            Ok(marker) => marker,
            Err(error) => return Err(brought.and_then_failed(error)),
        };
        // What another board waits for is not this one's to take or to miss.
        let ours = marker.as_ref().filter(|marker| marker.id == own);
        let link = ours.map(|marker| marker.link);
        let mut drained = None;
        match link {
            Some(link) if record.is_some_and(|record| record.link == Some(link)) => {
                let more = apply_waiting(&board.state_dir, name, env, connection, after);
                let (more, seq) = match more {
                    Ok(more) => more,
                    Err(error) => return Err(brought.and_then_failed(error)),
                };
                brought.add(more);
                after = seq;
                drained = Some(Drained { link, seq });
            }
            Some(_) => {
                // An older tsk there keeps none.
                let every = OutboxAfter { after: 0 };
                let left = ask::<Outbox>(connection, name, OUTBOX, every, CALL_TIMEOUT);
                let left = left.map_or(0, |outbox| outbox.entries.len());
                if left > 0 {
                    brought.refused.push(format!(
                        "{name}: not taken: {left} made under a link that is over"
                    ));
                }
            }
            None => {}
        }
        match close(marker, drained) {
            Ok(Some(closed)) => return Ok((brought, closed)),
            Ok(None) => {}
            Err(error) => return Err(brought.and_then_failed(error)),
        }
    }
    Err(brought.and_then_failed(hub::still_waiting(name)))
}
