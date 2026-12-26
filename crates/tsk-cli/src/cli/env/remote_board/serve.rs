//! The machine with the store: hands out its board and saves what a board elsewhere changed.
//! Nothing here starts a process, and nothing it is asked can make it.

use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use uuid::Uuid;

use super::policy::{admit, Sender};
use super::{
    Document, Load, Loaded, Save, Saved, StoreVersion, Version, BOARD_CHANGED, BOARD_LOAD,
    BOARD_SAVE,
};
use crate::agents::{ConfigDocument, ConfigStamp};
use crate::cli::env::remote::PING;
use crate::delivery::record_dismissed_notices;
use crate::dispatch::{released_message, save_releasing_elsewhere};
use crate::domain::{DomainState, EnvId, StoreSignature, OWNER};
use crate::environments::read_hub_status;
use crate::store::{document_bytes, StoreError, TaskStore};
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
        let settings = Settings::read(&self.state_dir);
        let (file, around) = (file_version(store.state_signature()), settings.around(link));
        if let Some(version) = known {
            if (&version.store.file, &version.around) == (&file, &around) {
                return Ok(json!(Loaded {
                    version,
                    board: None
                }));
            }
        }
        let state = store.load().map_err(store_error)?;
        #[cfg(test)]
        tests::reached(tests::Point::Read);
        self.may_ask(&state, link)?;
        let version = Version {
            store: store_version(file, &state)?,
            around,
        };
        let board = Some(settings.beside(&state)?);
        Ok(json!(Loaded { version, board }))
    }

    fn save(&self, params: Value) -> Result<Value, RpcError> {
        let Save {
            link,
            on,
            mut changes,
        } = read(BOARD_SAVE, params)?;
        let store = TaskStore::new(&self.state_dir);
        let settings = Settings::read(&self.state_dir);
        let owner = crate::cli::owner_name(&self.state_dir);
        #[cfg(test)]
        tests::reached(tests::Point::BeforeTheLock);
        // Judged by the state it is saved on, under the store lock: nothing gets in between.
        let make = |board: &DomainState| -> Result<_, Refusal> {
            self.may_ask(board, link)?;
            let sender = match &self.env {
                None => Sender::Owner,
                Some(env) => Sender::Linked {
                    env,
                    name: board.environment_name(env),
                    owner: owner.as_deref(),
                },
            };
            let now = store_version(file_version(store.state_signature()), board)?;
            admit(board, &mut changes, &sender, on.as_ref() != Some(&now))
                .map_err(|reason| RpcError::new("change-refused", reason))?;
            let nothing = changes.tasks.is_empty()
                && changes.projects.is_empty()
                && changes.hidden.is_empty();
            if nothing {
                return Ok(None);
            }
            let mut changed = board.clone();
            changed.take_changes(changes);
            Ok(Some((changed, sender.signs(OWNER))))
        };
        let saved = save_releasing_elsewhere(&store, make).map_err(|Refusal(error)| error)?;
        let mut note = None;
        if let Some(released) = saved.released {
            note = released_message(&released);
            // As after any board's save. The tasks are saved, whatever becomes of this.
            let _ = record_dismissed_notices(&store, saved.state.tasks());
        }
        let version = Version {
            store: store_version(file_version(saved.signature), &saved.state)?,
            around: settings.around(link),
        };
        Ok(json!(Saved {
            version,
            board: settings.beside(&saved.state)?,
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
}

/// Why a save was refused, the store's own reasons among them.
struct Refusal(RpcError);

impl From<RpcError> for Refusal {
    fn from(error: RpcError) -> Self {
        Self(error)
    }
}

impl From<StoreError> for Refusal {
    fn from(error: StoreError) -> Self {
        Self(store_error(error))
    }
}

fn file_version(signature: Option<StoreSignature>) -> String {
    format!("{signature:?}")
}

fn store_version(file: String, state: &DomainState) -> Result<StoreVersion, RpcError> {
    let unversioned = serde_json::to_vec(&(state.projects(), state.hidden_assignees()));
    let mut digest = DefaultHasher::new();
    unversioned.map_err(store_error)?.hash(&mut digest);
    Ok(StoreVersion {
        file,
        unversioned: format!("{:016x}", digest.finish()),
    })
}

/// What a board shown elsewhere goes by besides the store: what `config.toml` says, and what the
/// hub is connected to.
struct Settings {
    /// The agent profiles, by name.
    agents: Vec<String>,
    owner: Option<String>,
    hub: Option<BTreeSet<EnvId>>,
}

impl Settings {
    fn read(state_dir: &Path) -> Self {
        let config = ConfigDocument::read(state_dir);
        let profiles = config.agent_profiles().unwrap_or_default();
        Self {
            agents: profiles.names().map(str::to_string).collect(),
            owner: config.owner_name(&profiles).name,
            hub: read_hub_status(state_dir),
        }
    }

    /// Names these settings, served over `link`.
    fn around(&self, link: Option<Uuid>) -> String {
        json!([link, self.agents, self.owner, self.hub]).to_string()
    }

    fn beside(self, state: &DomainState) -> Result<Document, RpcError> {
        let bytes = document_bytes(state).map_err(store_error)?;
        Ok(Document {
            document: String::from_utf8(bytes).map_err(store_error)?,
            restore_token: state.restore_token().unwrap_or_default().to_string(),
            agents: self.agents,
            owner: self.owner,
            hub: self.hub,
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

/// Call `tell` each time the board in `state_dir` or its settings change, until `connection` ends.
pub(in crate::cli::env) fn on_changes(state_dir: &Path, connection: &Connection, tell: impl Fn()) {
    let store = TaskStore::new(state_dir);
    let mut told = look(&store);
    while connection.ended_within(LOOK_EVERY).is_none() {
        let now = look(&store);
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

/// What [`look`] saw.
type Seen = (Option<StoreSignature>, ConfigStamp, Option<BTreeSet<EnvId>>);

/// What moves when the board in `store`, the settings beside it, or the links of its hub change.
/// Two `stat`s, and one small file while a hub runs.
pub(in crate::cli::env) fn look(store: &TaskStore) -> Seen {
    let dir = store.path();
    (
        store.state_signature(),
        ConfigDocument::stamp(dir),
        read_hub_status(dir),
    )
}

fn read<T: DeserializeOwned>(method: &str, params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params)
        .map_err(|error| RpcError::new("invalid-params", format!("{method}: {error}")))
}

fn store_error(error: impl std::fmt::Display) -> RpcError {
    RpcError::new("store-error", error.to_string())
}

#[cfg(test)]
mod tests;
