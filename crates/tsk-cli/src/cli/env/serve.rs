//! `tsk env serve --stdio`: what a linked machine answers its board. The board starts it over
//! ssh, so it runs as the user who logged in and ends with the connection.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use super::relay::client::{listen, Heard, Relaying};
use super::relay::RELAY;
use super::remote::{
    Capabilities, Dump, Marker, Outbox, OutboxAfter, RemoteProject, CAPABILITIES, CLEAR_PRIMARY,
    DISCOVER_PROJECTS, IMPORT_DUMP, MARK_PRIMARY, MIRROR, NOT_DRAINED, OUTBOX, PING, PRIMARY,
};
use super::{own_id, repos, EnvError};
use crate::agents::ConfigDocument;
use crate::cli::common;
use crate::domain::{AgentHost, DomainState, TaskScope};
use crate::environments::read_primary;
use crate::scope::is_remote_project_key;
use crate::spool::{
    mark_primary, read_spool, set_mirror, unmark_primary, Marked, Mirror, Unmarked,
};
use crate::store::{document_bytes, TaskStore};
use crate::transport::{
    connect, ConnectError, Connection, Handler, Hello, Peer, RpcError, Streams,
};

const METHODS: [&str; 9] = [
    CAPABILITIES,
    DISCOVER_PROJECTS,
    IMPORT_DUMP,
    PRIMARY,
    MARK_PRIMARY,
    CLEAR_PRIMARY,
    OUTBOX,
    MIRROR,
    PING,
];

/// How long a started server waits for the board's hello.
const HELLO_TIMEOUT: Duration = Duration::from_secs(30);

/// Answer one board over this process's stdin and stdout until it hangs up. Nothing else may
/// write to stdout meanwhile.
pub fn run(state_dir: Option<PathBuf>) -> Result<(), EnvError> {
    let state_dir = common::state_dir_or_default(state_dir);
    let hello = Hello::new(own_id(&state_dir)?, &METHODS);
    let heard = Heard::now();
    match connect(
        Streams::stdio(),
        &hello,
        None,
        Server {
            state_dir: state_dir.clone(),
            heard: heard.clone(),
        },
        HELLO_TIMEOUT,
    ) {
        Ok(connection) => {
            let _relay = relay(&state_dir, &hello, &connection, heard);
            connection.wait();
            Ok(())
        }
        // The board says why on its own machine.
        Err(ConnectError::Closed(_)) => Ok(()),
        Err(error @ ConnectError::Protocol { .. }) => {
            Err(EnvError::refused("protocol-mismatch", error.to_string()))
        }
        Err(error) => Err(EnvError::refused("unreachable", error.to_string())),
    }
}

/// Let `tsk` on this machine reach the board, when this connection is one that runs commands: a
/// board that only looks around or links does not.
fn relay(
    state_dir: &Path,
    hello: &Hello,
    connection: &Connection,
    heard: Heard,
) -> Option<Relaying> {
    let board = connection.hello();
    let ours = match read_primary(state_dir) {
        Ok(marker) => marker.is_none_or(|marker| marker.id == board.machine_id),
        Err(_) => false,
    };
    if !ours || !board.methods.iter().any(|method| method == RELAY) {
        return None;
    }
    // Without it, commands here queue until the board asks for them.
    listen(state_dir, hello, connection.peer().clone(), heard)
        .inspect_err(|error| eprintln!("tsk env serve: could not open the relay: {error}"))
        .ok()
}

struct Server {
    state_dir: PathBuf,
    heard: Heard,
}

impl Handler for Server {
    fn request(&self, _: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
        self.heard.again();
        match method {
            PING => Ok(Value::Null),
            CAPABILITIES => self.capabilities().map(|answer| json!(answer)),
            DISCOVER_PROJECTS => self.projects().map(|answer| json!(answer)),
            IMPORT_DUMP => self.dump().map(|answer| json!(answer)),
            PRIMARY => read_primary(&self.state_dir)
                .map(|marker| json!(marker))
                .map_err(store_error),
            MARK_PRIMARY => {
                let Marker { primary, drained } = read_params(method, params)?;
                match mark_primary(&self.state_dir, &primary, drained).map_err(store_error)? {
                    Marked::Replacing(before) => Ok(json!(before)),
                    Marked::Waiting => Err(not_drained()),
                    Marked::OtherBoard(other) => Err(RpcError::new(
                        "other-primary",
                        format!(
                            "this machine is {} on the board of {}; unlink it there first",
                            other.env, other.host
                        ),
                    )),
                }
            }
            CLEAR_PRIMARY => {
                let Marker { primary, drained } = read_params(method, params)?;
                match unmark_primary(&self.state_dir, &primary, drained).map_err(store_error)? {
                    Unmarked::Waiting => Err(not_drained()),
                    done => Ok(Value::Bool(done == Unmarked::Cleared)),
                }
            }
            OUTBOX => {
                let OutboxAfter { after } = read_params(method, params)?;
                let spool = read_spool(&self.state_dir).map_err(store_error)?;
                let entries = spool
                    .iter()
                    .flat_map(|spool| spool.outbox.after(after))
                    .map(|change| json!(change))
                    .collect();
                Ok(json!(Outbox { entries }))
            }
            MIRROR => {
                let mirror: Mirror = read_params(method, params)?;
                set_mirror(&self.state_dir, &mirror)
                    .map(Value::Bool)
                    .map_err(store_error)
            }
            _ => Err(RpcError::unknown_method(method)),
        }
    }
}

impl Server {
    fn state(&self) -> Result<DomainState, RpcError> {
        TaskStore::new(&self.state_dir).load().map_err(store_error)
    }

    fn capabilities(&self) -> Result<Capabilities, RpcError> {
        Ok(Capabilities {
            hostname: crate::backup::hostname(),
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            hosts: [AgentHost::Herdr, AgentHost::Rex]
                .into_iter()
                .map(AgentHost::key)
                .filter(|host| crate::setup_agent::program_on_path(host))
                .map(str::to_string)
                .collect(),
            tasks: live_tasks(&self.state()?).count(),
            primary: read_primary(&self.state_dir).map_err(store_error)?,
        })
    }

    fn dump(&self) -> Result<Dump, RpcError> {
        let bytes = document_bytes(&self.state()?).map_err(store_error)?;
        String::from_utf8(bytes)
            .map(|document| Dump { document })
            .map_err(store_error)
    }

    fn projects(&self) -> Result<Vec<RemoteProject>, RpcError> {
        let state = self.state()?;
        let mut tasks: BTreeMap<PathBuf, usize> = BTreeMap::new();
        for task in live_tasks(&state) {
            if let TaskScope::Project { path } = &task.scope {
                if !is_remote_project_key(path) {
                    *tasks.entry(PathBuf::from(path)).or_default() += 1;
                }
            }
        }
        let roots = ConfigDocument::read(&self.state_dir)
            .serve_settings()
            .map_err(|error| RpcError::new("agent-config", error.to_string()))?
            .allowed_roots;
        let mut paths: BTreeSet<PathBuf> = tasks.keys().cloned().collect();
        paths.extend(repos::repositories_under(&roots));
        Ok(paths
            .into_iter()
            .filter_map(|path| {
                Some(RemoteProject {
                    // A path that is not text cannot be named on the board.
                    path: path.to_str()?.to_string(),
                    remotes: repos::remotes(&path).into_iter().collect(),
                    tasks: tasks.get(&path).copied().unwrap_or_default(),
                    allowed: is_under(&path, &roots),
                })
            })
            .collect())
    }
}

fn live_tasks(state: &DomainState) -> impl Iterator<Item = &crate::domain::Task> {
    state
        .tasks()
        .iter()
        .map(|task| &**task)
        .filter(|task| !task.soft_deleted && !task.is_notice())
}

/// Whether `path` is one of `roots` or inside one, links resolved on both sides.
fn is_under(path: &Path, roots: &[PathBuf]) -> bool {
    path.canonicalize().is_ok_and(|path| {
        roots
            .iter()
            .filter_map(|root| root.canonicalize().ok())
            .any(|root| path.starts_with(root))
    })
}

fn read_params<T: DeserializeOwned>(method: &str, params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params)
        .map_err(|error| RpcError::new("invalid-params", format!("{method}: {error}")))
}

fn not_drained() -> RpcError {
    RpcError::new(
        NOT_DRAINED,
        "changes wait here that the board has not taken",
    )
}

fn store_error(error: impl std::fmt::Display) -> RpcError {
    RpcError::new("store-error", error.to_string())
}
