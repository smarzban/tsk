//! What the two sides of `tsk env` say to each other, and the board's side of asking.

use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::relay::board::BoardSide;
use super::relay::RELAY;
use super::{own_id, Board, EnvError, Linked};
use crate::agents::EnvironmentSettings;
use crate::domain::EnvId;
use crate::environments::Primary;
use crate::spool::Drained;
use crate::transport::{
    connect_command, ssh_command, CallError, ConnectError, Connection, Handler, Hello, RefuseAll,
};

/// Asks for [`Capabilities`].
pub(super) const CAPABILITIES: &str = "capabilities";
/// Asks for the machine's [`RemoteProject`]s.
pub(super) const DISCOVER_PROJECTS: &str = "discover-projects";
/// Asks for the machine's own store as a [`Dump`].
pub(super) const IMPORT_DUMP: &str = "import-dump";
/// Asks for the machine's [`Primary`] marker, if it has one.
pub(super) const PRIMARY: &str = "primary";
/// Sets the [`Primary`] in its [`Marker`] params, and answers with the one it replaced.
pub(super) const MARK_PRIMARY: &str = "mark-primary";
/// Removes the marker of the link whose [`Primary`] is in its [`Marker`] params, and no other.
pub(super) const CLEAR_PRIMARY: &str = "clear-primary";
/// Refuses [`MARK_PRIMARY`] or [`CLEAR_PRIMARY`]: changes wait there past [`Marker::drained`].
pub(super) const NOT_DRAINED: &str = "outbox-not-drained";
/// Asks for the changes made there since [`OutboxAfter`].
pub(super) const OUTBOX: &str = "outbox";
/// Replaces the machine's copy of the board with the [`Mirror`](crate::spool::Mirror) in its
/// params. False when that is from another link than its marker's.
pub(super) const MIRROR: &str = "mirror";
/// Answers at once: the link is alive.
pub(super) const PING: &str = "ping";

/// How long the other machine has to answer first, a slow ssh login included.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// For an answer that reads many repositories, or sends a whole store.
pub(super) const LONG_CALL_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    /// The machine's host name.
    pub hostname: String,
    pub os: String,
    pub arch: String,
    /// The terminal hosts found there, `herdr` or `rex`.
    pub hosts: Vec<String>,
    /// Live tasks in the machine's own store.
    pub tasks: usize,
    /// The board it belongs to already.
    pub primary: Option<Primary>,
}

/// A project on the other machine: a repository under its `[serve] allowed_roots`, or one its
/// own store has tasks for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteProject {
    pub path: String,
    /// Its git remotes as `host/owner/name`, never with credentials.
    pub remotes: Vec<String>,
    /// Live tasks in the machine's own store.
    pub tasks: usize,
    /// Whether it is under `allowed_roots`.
    pub allowed: bool,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Dump {
    /// The store document, in the format the other machine's tsk writes.
    pub(super) document: String,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Marker {
    #[serde(flatten)]
    pub(super) primary: Primary,
    /// How far the board took the changes waiting there, which this would otherwise drop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) drained: Option<Drained>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct OutboxAfter {
    pub(super) after: u64,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Outbox {
    pub(super) entries: Vec<Value>,
}

/// Connect to `settings` over ssh. `expected` is the machine that must answer. The other side
/// may ask this one nothing.
pub(super) fn connect(
    own: &EnvId,
    name: &str,
    settings: &EnvironmentSettings,
    expected: Option<&EnvId>,
) -> Result<Connection, EnvError> {
    connect_serving(own, name, settings, expected, &[], RefuseAll)
}

/// [`connect`], answering `methods` with `handler`.
fn connect_serving(
    own: &EnvId,
    name: &str,
    settings: &EnvironmentSettings,
    expected: Option<&EnvId>,
    methods: &[&str],
    handler: impl Handler,
) -> Result<Connection, EnvError> {
    let ssh = settings.ssh.as_deref().ok_or_else(|| {
        EnvError::refused(
            "not-configured",
            format!("[env.{name}] in config.toml has no ssh; link it again"),
        )
    })?;
    let mut command = ssh_command(ssh, settings.tsk.as_deref())
        .map_err(|reason| EnvError::Config(format!("config.toml: [env.{name}] {reason}")))?;
    let hello = Hello::new(own.clone(), methods);
    connect_command(&mut command, &hello, expected, handler, CONNECT_TIMEOUT).map_err(|failure| {
        match &failure.error {
            ConnectError::Protocol { .. } => {
                EnvError::refused("protocol-mismatch", failure.error.to_string())
            }
            ConnectError::WrongMachine { expected, found } => EnvError::refused(
                "machine-mismatch",
                format!(
                    "{name} is machine {expected}, but {found} answered at {ssh}; to link that one, unlink {name} first or pick another name"
                ),
            ),
            _ => EnvError::refused("unreachable", format!("{name}: {failure}")),
        }
    })
}

/// Connect to an environment the board already knows, and only to that very machine.
pub(super) fn connect_linked(board: &Board, linked: &Linked) -> Result<Connection, EnvError> {
    let own = own_id(&board.state_dir)?;
    connect(&own, &linked.name, &linked.settings, Some(&linked.id))
}

/// [`connect_linked`], and run the commands given there for as long as it is open.
pub(super) fn connect_relaying(board: &Board, linked: &Linked) -> Result<Connection, EnvError> {
    let own = own_id(&board.state_dir)?;
    let side = BoardSide {
        state_dir: board.state_dir.clone(),
        env: linked.id.clone(),
    };
    connect_serving(
        &own,
        &linked.name,
        &linked.settings,
        Some(&linked.id),
        &[RELAY],
        side,
    )
}

/// Ask `connection` for `method` and read its answer.
pub(super) fn ask<T: DeserializeOwned>(
    connection: &Connection,
    name: &str,
    method: &str,
    params: impl Serialize,
    timeout: Duration,
) -> Result<T, EnvError> {
    let params = serde_json::to_value(params).expect("params are serializable");
    read_answer(name, method, connection.call(method, params, timeout))
}

/// Ask for `method`, [`MARK_PRIMARY`] or [`CLEAR_PRIMARY`]. `None` when it did nothing because
/// changes wait there past `marker.drained`.
pub(super) fn ask_marker<T: DeserializeOwned>(
    connection: &Connection,
    name: &str,
    method: &str,
    marker: &Marker,
) -> Result<Option<T>, EnvError> {
    let params = serde_json::to_value(marker).expect("params are serializable");
    match connection.call(method, params, CALL_TIMEOUT) {
        Err(CallError::Refused(refusal)) if refusal.code == NOT_DRAINED => Ok(None),
        answer => read_answer(name, method, answer).map(Some),
    }
}

fn read_answer<T: DeserializeOwned>(
    name: &str,
    method: &str,
    answer: Result<Value, CallError>,
) -> Result<T, EnvError> {
    let answer = answer.map_err(|error| match error {
        CallError::Refused(refusal) => EnvError::refused(
            "remote-refused",
            format!("{name}: {}: {}", refusal.code, refusal.message),
        ),
        other => EnvError::refused("unreachable", format!("{name}: {other}")),
    })?;
    serde_json::from_value(answer).map_err(|error| {
        EnvError::refused(
            "remote-refused",
            format!("{name} answered {method} with something else: {error}"),
        )
    })
}
