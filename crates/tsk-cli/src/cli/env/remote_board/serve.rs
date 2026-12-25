//! The machine with the store: hands out its board and saves what a board elsewhere changed.
//! Nothing here starts a process, and nothing it is asked can make it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use uuid::Uuid;

use super::policy::{admit, Sender};
use super::{Document, Load, Loaded, Save, Saved, BOARD_CHANGED, BOARD_LOAD, BOARD_SAVE};
use crate::agents::ConfigDocument;
use crate::cli::env::remote::PING;
use crate::delivery::record_dismissed_notices;
use crate::dispatch::{released_message, save_releasing_elsewhere};
use crate::domain::{acting_as, DomainState, EnvId, StoreSignature, OWNER};
use crate::store::{document_bytes, TaskStore};
use crate::transport::{Connection, Handler, Peer, RpcError};

/// How often the store is looked at for a change to tell. An open board does it as often.
pub(in crate::cli::env) const LOOK_EVERY: Duration = Duration::from_millis(250);

/// Serves one board to one other machine.
#[derive(Debug, Clone)]
pub struct BoardServer {
    state_dir: PathBuf,
    /// The linked machine whose requests come here. `None` is the user of this one, over ssh.
    env: Option<EnvId>,
}

impl BoardServer {
    /// For a connection that only this machine's own user can have opened.
    pub fn for_owner(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            env: None,
        }
    }

    /// For what the linked machine `env` passes on.
    pub fn for_linked(state_dir: impl Into<PathBuf>, env: EnvId) -> Self {
        Self {
            state_dir: state_dir.into(),
            env: Some(env),
        }
    }

    /// The answer to `method`, `None` when it is none of these.
    pub(in crate::cli::env) fn answer(
        &self,
        method: &str,
        params: Value,
    ) -> Option<Result<Value, RpcError>> {
        match method {
            BOARD_LOAD => Some(self.load(params)),
            BOARD_SAVE => Some(self.save(params)),
            _ => None,
        }
    }

    fn load(&self, params: Value) -> Result<Value, RpcError> {
        let Load { link, known } = read(BOARD_LOAD, params)?;
        let store = TaskStore::new(&self.state_dir);
        // Before the document is read: a save between the two then counts as another change.
        let version = version(store.state_signature(), link);
        if known.as_ref() == Some(&version) {
            return Ok(json!(Loaded {
                version,
                board: None
            }));
        }
        let state = store.load().map_err(store_error)?;
        self.may_ask(&state, link)?;
        let board = Some(self.document(&state)?);
        Ok(json!(Loaded { version, board }))
    }

    fn save(&self, params: Value) -> Result<Value, RpcError> {
        let Save { link, mut changes } = read(BOARD_SAVE, params)?;
        let store = TaskStore::new(&self.state_dir);
        let mut state = store.load().map_err(store_error)?;
        self.may_ask(&state, link)?;
        let owner = crate::cli::owner_name(&self.state_dir);
        let sender = match &self.env {
            None => Sender::Owner,
            Some(env) => Sender::Linked {
                env,
                name: state.environment_name(env),
                owner: owner.as_deref(),
            },
        };
        // Judged on this read of the store. The save merges under the lock and refuses a task
        // that changed since, so nothing gets in unjudged.
        admit(&state, &mut changes, &sender)
            .map_err(|reason| RpcError::new("change-refused", reason))?;
        let actor = sender.signs(OWNER);
        let nothing =
            changes.tasks.is_empty() && changes.projects.is_empty() && changes.hidden.is_empty();
        let mut note = None;
        if !nothing {
            state.take_changes(changes);
            let released = acting_as(&actor, || {
                save_releasing_elsewhere(&store, &mut state, &actor)
            });
            note = released_message(&released.map_err(store_error)?);
            // As after any board's save. The tasks are saved, whatever becomes of this.
            let _ = record_dismissed_notices(&store, state.tasks());
        }
        let signature = match state.merge_saved_signature() {
            Some(signature) => Some(signature),
            None => store.state_signature(),
        };
        Ok(json!(Saved {
            version: version(signature, link),
            board: self.document(&state)?,
            note,
        }))
    }

    /// A machine may ask for as long as the very link it asks over is the board's.
    fn may_ask(&self, state: &DomainState, link: Option<Uuid>) -> Result<(), RpcError> {
        let Some(env) = &self.env else {
            return Ok(());
        };
        let record = state.environments().get(env);
        if link.is_some() && record.is_some_and(|record| record.link == link) {
            return Ok(());
        }
        Err(RpcError::new(
            "stale-link",
            "that link is over; tsk env sync on the board renews it",
        ))
    }

    fn document(&self, state: &DomainState) -> Result<Document, RpcError> {
        let bytes = document_bytes(state).map_err(store_error)?;
        let config = ConfigDocument::read(&self.state_dir);
        let profiles = config.agent_profiles().unwrap_or_default();
        Ok(Document {
            document: String::from_utf8(bytes).map_err(store_error)?,
            restore_token: state.restore_token().unwrap_or_default().to_string(),
            agents: profiles.names().map(str::to_string).collect(),
            owner: config.owner_name(&profiles).name,
        })
    }
}

impl Handler for BoardServer {
    fn request(&self, _: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
        if method == PING {
            return Ok(Value::Null);
        }
        self.answer(method, params)
            .unwrap_or_else(|| Err(RpcError::unknown_method(method)))
    }
}

/// Tell the other side each time the board in `state_dir` changes, until `connection` ends.
pub fn tell_changes(state_dir: &Path, connection: &Connection) {
    on_changes(state_dir, connection, || tell_changed(connection.peer()));
}

/// Call `tell` each time the board in `state_dir` changes, until `connection` ends.
pub(in crate::cli::env) fn on_changes(state_dir: &Path, connection: &Connection, tell: impl Fn()) {
    let store = TaskStore::new(state_dir);
    let mut told = store.state_signature();
    while connection.ended_within(LOOK_EVERY).is_none() {
        let now = store.state_signature();
        if now != told {
            told = now;
            tell();
        }
    }
}

/// An older tsk there does not know it, and takes no harm from it.
pub(in crate::cli::env) fn tell_changed(peer: &Peer) {
    // One that is gone finds out by itself.
    let _ = peer.notify(BOARD_CHANGED, Value::Null);
}

fn version(signature: Option<StoreSignature>, link: Option<Uuid>) -> String {
    format!("{signature:?} {link:?}")
}

fn read<T: DeserializeOwned>(method: &str, params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params)
        .map_err(|error| RpcError::new("invalid-params", format!("{method}: {error}")))
}

fn store_error(error: impl std::fmt::Display) -> RpcError {
    RpcError::new("store-error", error.to_string())
}
