//! The machine the board is shown on: one link to the machine with the store, opened again
//! whenever it ends, and the newest copy of the board that came over it.
//!
//! A thread of its own opens the link and waits for word of changes. The board's event loop only
//! reads the copy, or asks over a link that is open and gives up soon. Nothing about the link is
//! ever written to a store.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use uuid::Uuid;

use super::{
    Document, Load, Loaded, Save, Saved, Version, BOARD_CHANGED, BOARD_LOAD, BOARD_SAVE, UNANSWERED,
};
use crate::agents::{AgentLoadError, ConfigDocument, MasterSettings};
use crate::cli::args;
use crate::cli::env::own_id;
use crate::cli::env::relay::client::{configured, copy_with_waiting, dial_endpoint, Endpoint};
use crate::cli::env::remote::PING;
use crate::domain::{ChangeSet, DomainState, EnvId, STORE_FORMAT_VERSION};
use crate::environments::read_primary;
use crate::spool::BoardCopy;
use crate::store::{format_version, parse_document};
use crate::text::terminal_text;
use crate::transport::{
    connect_command_unless, ssh_command, CallError, Connection, Handler, Hello, Peer, RpcError,
};
use crate::worker_hub::{WorkerEvent, WorkerWaker};

/// How long the other machine has to answer first, a slow ssh login included.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the link's own thread waits for a whole board.
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the board's event loop waits for an answer.
const AT_ONCE: Duration = Duration::from_secs(8);
/// How often an open link is tried, and how long that try has.
const PING_EVERY: Duration = Duration::from_secs(5);
const PING_TIMEOUT: Duration = Duration::from_secs(10);
/// The waits between two tries to open the link: twice as long each time.
const RETRY_FIRST: Duration = Duration::from_millis(500);
const RETRY_MAX: Duration = Duration::from_secs(15);

/// Where the board of this machine is, when it is on another one.
pub enum Master {
    /// `[master]` in `config.toml`: over ssh, as the user there.
    Ssh {
        state_dir: PathBuf,
        ssh: String,
        tsk: Option<String>,
    },
    /// This machine is linked to it: through the server its board keeps running here.
    Linked {
        endpoint: Endpoint,
        /// Whose board was opened. This machine may be linked to another one while it is open,
        /// and what was written for the first is none of the second's.
        board: OnceLock<EnvId>,
    },
}

/// The machine whose board `args` opens, `None` for this one. A `[master]` that cannot be used
/// refuses: the board of this machine would open instead, as a second, empty one.
pub fn master(args: &[String]) -> Result<Option<Master>, String> {
    let state_dir = args::scan_state_dir(args);
    match ConfigDocument::read(&state_dir).master_settings() {
        Ok(Some(MasterSettings { ssh, tsk, .. })) => {
            let ssh = ssh.ok_or("config.toml: [master] has no ssh to reach the board with")?;
            // Now, and not on each try of a thread nobody sees.
            ssh_command(&ssh, tsk.as_deref())
                .map_err(|reason| format!("config.toml: [master] {reason}"))?;
            return Ok(Some(Master::Ssh {
                state_dir,
                ssh,
                tsk,
            }));
        }
        Err(AgentLoadError::InvalidDocument { message }) if message.starts_with("[master]") => {
            return Err(format!("config.toml: {message}"));
        }
        // Another fault in the file keeps no board from opening.
        Ok(None) | Err(_) => {}
    }
    Ok(configured(args).map(Master::linked))
}

impl Master {
    fn linked(endpoint: Endpoint) -> Self {
        let board = OnceLock::new();
        // Before anything of that board is shown. One that cannot be read is said on opening.
        if let Ok(Some(primary)) = read_primary(endpoint.state_dir()) {
            let _ = board.set(primary.id);
        }
        Self::Linked { endpoint, board }
    }

    /// This machine's state directory.
    pub fn state_dir(&self) -> &Path {
        match self {
            Self::Ssh { state_dir, .. } => state_dir,
            Self::Linked { endpoint, .. } => endpoint.state_dir(),
        }
    }

    /// What people call the machine with the board.
    fn name(&self) -> String {
        let name = match self {
            Self::Ssh { ssh, .. } => {
                let host = ssh.strip_prefix("ssh://").unwrap_or(ssh);
                let host = host.rsplit('@').next().unwrap_or(host);
                host.split([':', '/']).next().unwrap_or(host).to_string()
            }
            Self::Linked { endpoint, .. } => match read_primary(endpoint.state_dir()) {
                Ok(Some(primary)) => primary.host,
                _ => "another machine".into(),
            },
        };
        terminal_text(&name)
    }

    /// The board as this machine last knew it, to look at while the other one is away.
    fn kept(&self) -> Result<Option<DomainState>, String> {
        match self {
            Self::Ssh { state_dir, ssh, .. } => BoardCopy::read(state_dir, ssh)
                .map_err(|error| error.to_string())?
                .map(|copy| parse_document(copy.document.as_bytes()))
                .transpose()
                .map_err(|error| format!("this machine's copy cannot be read: {error}")),
            Self::Linked { endpoint, .. } => copy_with_waiting(endpoint),
        }
    }

    fn keep(&self, document: &str) {
        // A linked machine is sent a copy of its own.
        if let Self::Ssh { state_dir, ssh, .. } = self {
            let copy = BoardCopy {
                ssh: ssh.clone(),
                at: SystemTime::now(),
                document: document.to_string(),
            };
            // Only an older copy to look at when it fails.
            let _ = copy.write(state_dir);
        }
    }
}

/// Opens a connection to the machine with the board. Tests bring their own.
pub trait Dial: Send + Sync + 'static {
    /// `news` is to answer what the other side sends. `given_up` says that nobody waits any more.
    fn dial(&self, news: News, given_up: &dyn Fn() -> bool) -> Result<Dialed, NotDialed>;
}

/// Why no connection was made, for people.
#[derive(Debug)]
pub enum NotDialed {
    Away(String),
    /// What is there is not the board that was opened. Trying again does not help.
    OtherBoard(String),
}

impl<T: Into<String>> From<T> for NotDialed {
    fn from(reason: T) -> Self {
        Self::Away(reason.into())
    }
}

pub struct Dialed {
    pub connection: Connection,
    /// The link it goes by, for a linked machine.
    pub link: Option<Uuid>,
}

impl Dial for Master {
    fn dial(&self, news: News, given_up: &dyn Fn() -> bool) -> Result<Dialed, NotDialed> {
        match self {
            Self::Ssh {
                state_dir,
                ssh,
                tsk,
            } => {
                let own = own_id(state_dir).map_err(|error| error.message().to_string())?;
                let mut command = ssh_command(ssh, tsk.as_deref())?;
                let hello = Hello::new(own, &[]);
                let timeout = CONNECT_TIMEOUT;
                connect_command_unless(&mut command, &hello, None, news, timeout, given_up)
                    .map(|connection| Dialed {
                        connection,
                        link: None,
                    })
                    .map_err(|failure| failure.to_string().into())
            }
            Self::Linked { endpoint, board } => {
                // Read again each time: the machine may have been linked anew.
                let marker = read_primary(endpoint.state_dir())
                    .map_err(|error| error.to_string())?
                    .ok_or("this machine is not linked to a board")?;
                if *board.get_or_init(|| marker.id.clone()) != marker.id {
                    return Err(NotDialed::OtherBoard(
                        "this machine works for another board now; open tsk again".into(),
                    ));
                }
                Ok(Dialed {
                    connection: dial_endpoint(endpoint, news)?,
                    link: Some(marker.link),
                })
            }
        }
    }
}

/// The board as it came from the machine with the store.
#[derive(Debug)]
pub struct Copy {
    version: Version,
    pub state: DomainState,
    /// The agent profiles there.
    pub agents: Vec<String>,
    /// How the owner's handle reads there.
    pub owner: Option<String>,
    /// The environments the hub there is connected to, `None` while none runs.
    pub hub: Option<BTreeSet<EnvId>>,
    /// As it came, until it is kept for later.
    document: String,
}

/// Why there is no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The other machine is out of reach. Nothing was asked of it.
    Away,
    /// It said no, and why.
    Refused(String),
    /// It was asked and never answered: what it was asked for may be done.
    Unanswered,
}

/// The link, shared by its thread and the board.
pub struct MasterLink {
    shared: Arc<Shared>,
}

struct Shared {
    dial: Box<dyn Dial>,
    /// Keeps a document for the next time the other machine is away.
    keep: Box<dyn Fn(&str) + Send + Sync>,
    name: String,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    open: Option<Open>,
    copy: Option<Arc<Copy>>,
    /// The version the last key was decided on. What it changed is sent as made on that one,
    /// however often, and whatever came meanwhile.
    base: Option<Version>,
    /// Moves with every new copy, and whenever the link opens or ends.
    moves: u64,
    /// Someone waits for a document. Two at a time could leave the older one behind.
    asking: bool,
    /// How the first try to open the link went is known.
    tried: bool,
    /// Why the last try to open the link failed.
    failed: Option<String>,
    /// The other machine is there and does not serve its board, and why. The link may be open.
    refused: Option<String>,
    /// `copy` is newer than the one kept for later.
    unkept: bool,
    /// The board is closed.
    over: bool,
    waker: WorkerWaker,
}

impl State {
    /// Why nothing can be asked.
    fn away(&self) -> Failure {
        let refused = self.refused.clone();
        refused.map_or(Failure::Away, Failure::Refused)
    }

    fn refuse(&mut self, refused: Option<String>) {
        if self.refused != refused {
            self.refused = refused;
            self.moves += 1;
            self.waker.wake(WorkerEvent::EnvLink);
        }
    }
}

#[derive(Clone)]
struct Open {
    connection: Arc<Connection>,
    link: Option<Uuid>,
}

/// Hears that the board changed, and gets it.
pub struct News(Weak<Shared>);

impl Handler for News {
    fn request(&self, _: &Peer, method: &str, _: Value) -> Result<Value, RpcError> {
        // Nothing on this machine is the other one's to ask for.
        Err(RpcError::unknown_method(method))
    }

    fn notification(&self, _: &Peer, method: &str, _: Value) {
        if method != BOARD_CHANGED {
            return;
        }
        if let Some(shared) = self.0.upgrade() {
            // Whoever watches the link asks again soon.
            let _ = shared.fetch(FETCH_TIMEOUT);
        }
    }
}

impl MasterLink {
    /// Start opening the link to `master`.
    pub fn to(master: Arc<Master>) -> Self {
        let name = master.name();
        let keeper = Arc::clone(&master);
        Self::start(Box::new(Shares(master)), name, move |document| {
            keeper.keep(document)
        })
    }

    /// Start opening a link through `dial` to a machine people call `name`.
    pub fn through(dial: impl Dial, name: &str) -> Self {
        Self::start(Box::new(dial), name.to_string(), |_| {})
    }

    fn start(
        dial: Box<dyn Dial>,
        name: String,
        keep: impl Fn(&str) + Send + Sync + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            dial,
            keep: Box::new(keep),
            name,
            state: Mutex::default(),
            changed: Condvar::new(),
        });
        let keeping = Arc::clone(&shared);
        let started = thread::Builder::new()
            .name("tsk-board-link".into())
            .spawn(move || keeping.stay_linked());
        if started.is_err() {
            shared.lock().tried = true;
        }
        Self { shared }
    }

    /// What people call the machine with the board.
    pub fn name(&self) -> &str {
        &self.shared.name
    }

    /// Wake the board through `waker` from now on.
    pub fn wake_through(&self, waker: WorkerWaker) {
        self.shared.lock().waker = waker;
    }

    /// Wait up to `patience` for the first try to open the link, and say whether one is open.
    pub fn opened_within(&self, patience: Duration) -> bool {
        let shared = &self.shared;
        let waited = shared
            .changed
            .wait_timeout_while(shared.lock(), patience, |state| !state.tried);
        waited
            .unwrap_or_else(PoisonError::into_inner)
            .0
            .open
            .is_some()
    }

    /// How the first try to open the link went is known.
    pub fn tried(&self) -> bool {
        self.shared.lock().tried
    }

    pub fn is_open(&self) -> bool {
        self.shared.lock().open.is_some()
    }

    /// Moves with every new copy, and whenever the link opens or ends.
    pub fn moves(&self) -> u64 {
        self.shared.lock().moves
    }

    /// The newest copy that came, without asking for a newer one.
    pub fn latest(&self) -> Result<Arc<Copy>, Failure> {
        let state = self.shared.lock();
        match (&state.open, &state.copy) {
            (Some(_), Some(copy)) if state.refused.is_none() => Ok(Arc::clone(copy)),
            _ => Err(state.away()),
        }
    }

    /// Why the last try to open the link failed, for people.
    pub fn failed(&self) -> Option<String> {
        self.shared.lock().failed.clone()
    }

    /// The board as it is there now. For the event loop: it gives up soon.
    pub fn fresh(&self) -> Result<Arc<Copy>, Failure> {
        let copy = self.shared.fetch(AT_ONCE)?;
        self.shared.lock().base = Some(copy.version.clone());
        Ok(copy)
    }

    /// Save `changes` there. The board they are on now, and what they started. For the event
    /// loop. After [`Failure::Unanswered`] the same changes may be sent again: they apply once.
    pub fn save(&self, changes: ChangeSet) -> Result<(Arc<Copy>, Option<String>), Failure> {
        self.shared.save(changes, AT_ONCE)
    }
}

impl Drop for MasterLink {
    fn drop(&mut self) {
        let open = {
            let mut state = self.shared.lock();
            state.over = true;
            state.open.take()
        };
        self.shared.changed.notify_all();
        self.shared.keep_copy();
        if let Some(open) = open {
            open.connection.peer().close();
        }
    }
}

/// [`Master`], held by the link and by what keeps its copies.
struct Shares(Arc<Master>);

impl Dial for Shares {
    fn dial(&self, news: News, given_up: &dyn Fn() -> bool) -> Result<Dialed, NotDialed> {
        self.0.dial(news, given_up)
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Open the link, and again each time it ends, until the board is closed.
    fn stay_linked(self: Arc<Self>) {
        let mut wait = RETRY_FIRST;
        while !self.lock().over {
            if self.link_once() {
                wait = RETRY_FIRST;
            }
            self.lock().tried = true;
            self.changed.notify_all();
            self.keep_copy();
            let waited = self
                .changed
                .wait_timeout_while(self.lock(), wait, |state| !state.over);
            drop(waited);
            wait = (wait * 2).min(RETRY_MAX);
        }
    }

    /// Open the link and stay with it until it ends. False when it never opened.
    fn link_once(self: &Arc<Self>) -> bool {
        let given_up = || self.lock().over;
        let dialed = self.dial.dial(News(Arc::downgrade(self)), &given_up);
        let Dialed { connection, link } = match dialed {
            Ok(dialed) => dialed,
            Err(NotDialed::Away(reason)) => {
                self.failed(reason, None);
                return false;
            }
            Err(NotDialed::OtherBoard(reason)) => {
                self.failed(reason.clone(), Some(reason));
                return false;
            }
        };
        let open = Open {
            connection: Arc::new(connection),
            link,
        };
        // Open means that the board came over it. A server may answer whose board is away.
        match self.fetch_over(&open, FETCH_TIMEOUT) {
            Ok(_) => {}
            Err(Failure::Refused(reason)) => {
                self.failed(reason.clone(), Some(reason));
                return false;
            }
            Err(Failure::Away | Failure::Unanswered) => {
                self.failed(format!("{} does not answer", self.name), None);
                return false;
            }
        }
        {
            let mut state = self.lock();
            if state.over {
                return true;
            }
            state.open = Some(open.clone());
            state.tried = true;
            (state.failed, state.refused) = (None, None);
            state.moves += 1;
            state.waker.wake(WorkerEvent::EnvLink);
        }
        self.changed.notify_all();
        loop {
            // What changed between the copy and here was told to nobody. Later, this makes good
            // for news whose board could not be had, or that never came.
            if let Err(Failure::Away | Failure::Unanswered) = self.fetch(FETCH_TIMEOUT) {
                break;
            }
            self.keep_copy();
            if open.connection.ended_within(PING_EVERY).is_some() {
                break;
            }
            let alive = open.connection.call(PING, Value::Null, PING_TIMEOUT);
            if alive.is_err() {
                break;
            }
        }
        self.let_go(&open);
        true
    }

    /// The link did not open, and why. With `refused`, the other machine is there.
    fn failed(&self, reason: String, refused: Option<String>) {
        let mut state = self.lock();
        state.failed = Some(reason);
        state.refuse(refused);
    }

    /// The link `open` is of no more use. Never waits for the other side.
    fn let_go(&self, open: &Open) {
        {
            let mut state = self.lock();
            let current = state.open.as_ref();
            if current.is_some_and(|now| Arc::ptr_eq(&now.connection, &open.connection)) {
                state.open = None;
                state.moves += 1;
                state.waker.wake(WorkerEvent::EnvLink);
            }
        }
        let connection = Arc::clone(&open.connection);
        // Closing gives the other side a moment, which the event loop does not have. Without a
        // thread, the last holder of the connection closes it.
        let _ = thread::Builder::new().spawn(move || connection.peer().close());
    }

    fn open(&self) -> Result<Open, Failure> {
        let state = self.lock();
        state.open.clone().ok_or_else(|| state.away())
    }

    fn fetch(&self, timeout: Duration) -> Result<Arc<Copy>, Failure> {
        let open = self.open()?;
        let fetched = self.fetch_over(&open, timeout);
        match fetched {
            Err(Failure::Away | Failure::Unanswered) => {
                self.let_go(&open);
                // Asking changed nothing there.
                Err(Failure::Away)
            }
            fetched => {
                // The copy here may be an old one until the next board comes.
                let refused = match &fetched {
                    Err(Failure::Refused(reason)) => Some(reason.clone()),
                    _ => None,
                };
                self.lock().refuse(refused);
                fetched
            }
        }
    }

    fn fetch_over(&self, open: &Open, timeout: Duration) -> Result<Arc<Copy>, Failure> {
        let asked = Instant::now();
        let _turn = self.turn(timeout).ok_or(Failure::Unanswered)?;
        let known = self.lock().copy.clone();
        let params = json!(Load {
            link: open.link,
            known: known.as_ref().map(|copy| copy.version.clone()),
        });
        let left = timeout.saturating_sub(asked.elapsed());
        let loaded: Loaded = self.ask(open, BOARD_LOAD, params, left)?;
        match (loaded.board, known) {
            (Some(board), _) => self.take(loaded.version, board),
            (None, Some(known)) => Ok(known),
            (None, None) => Err(Failure::Refused("it sent no board".into())),
        }
    }

    fn save(
        &self,
        changes: ChangeSet,
        timeout: Duration,
    ) -> Result<(Arc<Copy>, Option<String>), Failure> {
        let asked = Instant::now();
        let open = self.open()?;
        let _turn = self.turn(timeout).ok_or(Failure::Away)?;
        let base = self.lock().base.clone();
        let params = json!(Save {
            link: open.link,
            on: base.map(|base| base.store),
            changes,
        });
        let left = timeout.saturating_sub(asked.elapsed());
        match self.ask::<Saved>(&open, BOARD_SAVE, params, left) {
            Ok(saved) => {
                self.lock().base = Some(saved.version.clone());
                Ok((self.take(saved.version, saved.board)?, saved.note))
            }
            Err(failure) => {
                if !matches!(failure, Failure::Refused(_)) {
                    self.let_go(&open);
                }
                Err(failure)
            }
        }
    }

    fn ask<T: DeserializeOwned>(
        &self,
        open: &Open,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<T, Failure> {
        let answer = open.connection.call(method, params, timeout);
        let answer = answer.map_err(|error| match error {
            CallError::Refused(refusal) => match refusal.code.as_str() {
                "primary-unreachable" | "stale-link" => Failure::Away,
                UNANSWERED => Failure::Unanswered,
                "unknown-method" => Failure::Refused(format!(
                    "the tsk on {} shows its board on no other machine; update it there",
                    self.name
                )),
                // Its handler gave up part way, or could not say what came of it.
                "internal" | "too-long" => Failure::Unanswered,
                _ => Failure::Refused(refusal.message),
            },
            CallError::TimedOut | CallError::Closed(_) => Failure::Unanswered,
            CallError::Busy | CallError::TooLong => Failure::Refused(error.to_string()),
        })?;
        serde_json::from_value(answer).map_err(|_| self.other_version())
    }

    fn other_version(&self) -> Failure {
        let name = &self.name;
        Failure::Refused(format!(
            "this machine and {name} run different versions of tsk; update the older one"
        ))
    }

    /// Make what came the newest copy.
    fn take(&self, version: Version, board: Document) -> Result<Arc<Copy>, Failure> {
        // A change made on another format would lose what this tsk does not know.
        if format_version(board.document.as_bytes()) != Some(STORE_FORMAT_VERSION) {
            return Err(self.other_version());
        }
        let mut state =
            parse_document(board.document.as_bytes()).map_err(|_| self.other_version())?;
        state.set_restore_token(board.restore_token);
        state.mark_saved();
        let copy = Arc::new(Copy {
            version,
            state,
            agents: board.agents,
            owner: board.owner,
            hub: board.hub,
            document: board.document,
        });
        let mut shared = self.lock();
        shared.copy = Some(Arc::clone(&copy));
        shared.unkept = true;
        shared.moves += 1;
        shared.waker.wake(WorkerEvent::RemoteState);
        Ok(copy)
    }

    /// Be the one who asks for a document, waiting up to `timeout` for the one before.
    fn turn(&self, timeout: Duration) -> Option<Turn<'_>> {
        let waited = self
            .changed
            .wait_timeout_while(self.lock(), timeout, |state| state.asking);
        let (mut state, _) = waited.unwrap_or_else(PoisonError::into_inner);
        if state.asking {
            return None;
        }
        state.asking = true;
        Some(Turn(self))
    }

    fn keep_copy(&self) {
        let copy = {
            let mut state = self.lock();
            let unkept = std::mem::take(&mut state.unkept);
            state.copy.clone().filter(|_| unkept)
        };
        if let Some(copy) = copy {
            (self.keep)(&copy.document);
        }
    }
}

struct Turn<'a>(&'a Shared);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.0.lock().asking = false;
        self.0.changed.notify_all();
    }
}

/// The board as this machine last knew it, `None` when it never did.
pub fn kept(master: &Master) -> Result<Option<DomainState>, String> {
    let mut state = match master.kept()? {
        Some(state) => state,
        None => return Ok(None),
    };
    // To look at only: nothing on it waits to be saved.
    state.clear_merge_bases();
    state.take_completed();
    state.mark_saved();
    Ok(Some(state))
}

/// This machine's own id, which its checkouts on the board go by.
pub fn this_machine(master: &Master) -> Result<EnvId, String> {
    own_id(master.state_dir()).map_err(|error| error.message().to_string())
}
