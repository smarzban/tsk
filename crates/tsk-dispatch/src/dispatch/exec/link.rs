//! The connections a board keeps to the machines its dispatches run on: one each, opened when
//! first needed and shared by everything the process does there.

use std::collections::{BTreeMap, HashMap};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use crate::domain::EnvId;
use crate::transport::{CallError, Connection, RpcError};

use super::wire::Asked;

/// How often the link is tried while a long call waits, and how long that try has. A machine
/// that lost its network says nothing.
const PING_EVERY: Duration = Duration::from_secs(15);
const PING_TIMEOUT: Duration = Duration::from_secs(30);
/// Answered by the other machine at once.
const PING: &str = "ping";

/// The refusals the link itself makes of a request that may have been carried out.
const BROKE_OFF: [&str; 2] = ["internal", "too-long"];

/// How long a machine that did not answer is taken to be away, so the next of several requests
/// does not wait for it again.
const AWAY: Duration = Duration::from_secs(5);

/// The longest a caller that must not wait (the board's event loop) waits on an open link.
const AT_ONCE: Duration = Duration::from_secs(5);

/// Why there is no link to a machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkError {
    /// Nothing says how to reach it.
    NotSetUp(String),
    /// It is known, and not there now.
    Unreachable(String),
}

impl LinkError {
    pub fn message(&self) -> &str {
        match self {
            Self::NotSetUp(message) | Self::Unreachable(message) => message,
        }
    }
}

/// An open link.
pub struct Linked {
    /// What the board calls the machine.
    pub name: String,
    /// Which connection of the machine this is. It takes nothing meant for another one.
    pub link: u64,
    pub connection: Connection,
}

/// Opens links. Tests bring their own.
pub trait Connector: Send + Sync + 'static {
    fn connect(&self, env: &EnvId) -> Result<Linked, LinkError>;
}

/// Why a request has no answer.
#[derive(Debug)]
pub(super) enum CallFailure {
    /// It was never sent.
    NotSent(LinkError),
    /// The machine refused it.
    Refused { name: String, error: RpcError },
    /// It was sent, and may have been carried out.
    Uncertain(String),
}

impl CallFailure {
    pub(super) fn message(&self) -> String {
        match self {
            Self::NotSent(error) => error.message().to_string(),
            Self::Refused { name, error } => format!("{name}: {}", error.message),
            Self::Uncertain(reason) => reason.clone(),
        }
    }
}

#[derive(Default)]
struct Slot {
    open: Option<Arc<Linked>>,
    /// The last try, when it failed.
    failed: Option<(Instant, LinkError)>,
}

impl Slot {
    fn usable(&mut self) -> Option<Arc<Linked>> {
        let ended = |linked: &Arc<Linked>| linked.connection.ended_within(Duration::ZERO).is_some();
        if self.open.as_ref().is_some_and(ended) {
            self.open = None;
        }
        self.open.clone()
    }
}

pub(super) struct Links {
    connector: Box<dyn Connector>,
    slots: Mutex<HashMap<EnvId, Arc<Mutex<Slot>>>>,
    /// Whether each machine asked for something since this was last read answered in the end.
    reached: Mutex<BTreeMap<EnvId, bool>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Links {
    pub(super) fn new(connector: impl Connector) -> Self {
        Self {
            connector: Box::new(connector),
            slots: Mutex::default(),
            reached: Mutex::default(),
        }
    }

    fn note(&self, env: &EnvId, reached: bool) {
        lock(&self.reached).insert(env.clone(), reached);
    }

    pub(super) fn take_reached(&self) -> BTreeMap<EnvId, bool> {
        std::mem::take(&mut lock(&self.reached))
    }

    /// The machine's own slot, so one that is slow to answer holds up no other.
    fn slot(&self, env: &EnvId) -> Arc<Mutex<Slot>> {
        Arc::clone(lock(&self.slots).entry(env.clone()).or_default())
    }

    /// The open link to `env`, opening one when there is none.
    fn open(&self, env: &EnvId) -> Result<Arc<Linked>, LinkError> {
        let slot = self.slot(env);
        let mut slot = lock(&slot);
        if let Some(linked) = slot.usable() {
            return Ok(linked);
        }
        if let Some((at, error)) = &slot.failed {
            if at.elapsed() < AWAY {
                return Err(error.clone());
            }
        }
        match self.connector.connect(env) {
            Ok(linked) => {
                let linked = Arc::new(linked);
                slot.open = Some(Arc::clone(&linked));
                slot.failed = None;
                self.note(env, true);
                Ok(linked)
            }
            Err(error) => {
                if matches!(error, LinkError::Unreachable(_)) {
                    self.note(env, false);
                }
                slot.failed = Some((Instant::now(), error.clone()));
                Err(error)
            }
        }
    }

    /// The open link to `env`. Without one, a thread starts opening it and this fails at once.
    fn open_now(self: &Arc<Self>, env: &EnvId) -> Result<Arc<Linked>, LinkError> {
        let slot = self.slot(env);
        let usable = match slot.try_lock() {
            Ok(mut slot) => slot.usable(),
            Err(TryLockError::Poisoned(slot)) => slot.into_inner().usable(),
            // Someone is opening it.
            Err(TryLockError::WouldBlock) => None,
        };
        usable.ok_or_else(|| {
            let (links, opening) = (Arc::clone(self), env.clone());
            if slot.try_lock().is_ok() {
                let _ = thread::Builder::new()
                    .name("tsk-link-open".into())
                    .spawn(move || drop(links.open(&opening)));
            }
            LinkError::Unreachable(format!("no link to {env} is open yet"))
        })
    }

    /// Ask `env` for `method`. With `waits` unset, only over a link that is open, and not for
    /// long.
    pub(super) fn call<T: DeserializeOwned>(
        self: &Arc<Self>,
        env: &EnvId,
        waits: bool,
        method: &str,
        ask: Value,
        timeout: Duration,
    ) -> Result<(T, Arc<Linked>), CallFailure> {
        let (linked, timeout) = match waits {
            true => (self.open(env), timeout),
            false => (self.open_now(env), timeout.min(AT_ONCE)),
        };
        let linked = linked.map_err(CallFailure::NotSent)?;
        let name = &linked.name;
        if !linked
            .connection
            .hello()
            .methods
            .iter()
            .any(|m| m == method)
        {
            return Err(CallFailure::NotSent(LinkError::NotSetUp(format!(
                "{name} does not run agents for a board; update tsk there"
            ))));
        }
        let answer = call_watched(&linked.connection, method, asked(linked.link, ask), timeout);
        match &answer {
            Ok(_) | Err(CallError::Refused(_)) => self.note(env, true),
            Err(CallError::TimedOut | CallError::Closed(_)) => self.note(env, false),
            // Nothing was asked of it.
            Err(CallError::Busy | CallError::TooLong) => {}
        }
        let answer = answer.map_err(|error| match error {
            // Its handler gave up part way, or did the work and could not say what came of it.
            CallError::Refused(error) if BROKE_OFF.contains(&error.code.as_str()) => {
                CallFailure::Uncertain(format!("{name}: {}", error.message))
            }
            CallError::Refused(error) => CallFailure::Refused {
                name: name.clone(),
                error,
            },
            CallError::Busy | CallError::TooLong => {
                CallFailure::NotSent(LinkError::Unreachable(format!("{name}: {error}")))
            }
            CallError::TimedOut => {
                // Whoever comes next gets a link of its own rather than this one's silence.
                self.let_go(env, &linked);
                CallFailure::Uncertain(format!("{name}: {error}"))
            }
            CallError::Closed(_) => CallFailure::Uncertain(format!("{name}: {error}")),
        })?;
        let answer = serde_json::from_value(answer).map_err(|error| {
            CallFailure::Uncertain(format!(
                "{name} answered {method} with something else: {error}"
            ))
        })?;
        Ok((answer, linked))
    }

    fn let_go(&self, env: &EnvId, linked: &Arc<Linked>) {
        let slot = self.slot(env);
        let mut slot = lock(&slot);
        if slot
            .open
            .as_ref()
            .is_some_and(|open| Arc::ptr_eq(open, linked))
        {
            slot.open = None;
        }
    }
}

/// [`Connection::call`], ending the connection when the other machine stops answering while a
/// long call waits.
fn call_watched(
    connection: &Connection,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value, CallError> {
    if timeout <= PING_EVERY {
        return connection.call(method, params, timeout);
    }
    thread::scope(|scope| {
        let (done, finished) = channel::<()>();
        scope.spawn(move || {
            while finished.recv_timeout(PING_EVERY) == Err(RecvTimeoutError::Timeout) {
                let answer = connection.call(PING, Value::Null, PING_TIMEOUT);
                if matches!(answer, Err(CallError::TimedOut | CallError::Closed(_))) {
                    connection.peer().close();
                    return;
                }
            }
        });
        let answer = connection.call(method, params, timeout);
        drop(done);
        answer
    })
}

/// `ask` for the connection `link`.
pub(super) fn asked(link: u64, ask: Value) -> Value {
    json(Asked { link, ask })
}

pub(super) fn json(value: impl Serialize) -> Value {
    serde_json::to_value(value).expect("params are serializable")
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct Counts(Arc<AtomicUsize>);

    impl Connector for Counts {
        fn connect(&self, _: &EnvId) -> Result<Linked, LinkError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(LinkError::Unreachable("no route to host".into()))
        }
    }

    #[test]
    fn a_machine_that_did_not_answer_is_away_for_a_while_only() {
        let tried = Arc::new(AtomicUsize::new(0));
        let links = Links::new(Counts(Arc::clone(&tried)));
        let env = EnvId::parse("box-22222222").expect("id");
        // As if the last try had failed that long ago.
        let failed_before = |ago: Duration| {
            let slot = links.slot(&env);
            let mut slot = lock(&slot);
            let (at, _) = slot.failed.as_mut().expect("it failed");
            *at = Instant::now().checked_sub(ago).expect("a time");
        };
        assert!(links.open(&env).is_err());
        failed_before(AWAY / 2);
        assert!(links.open(&env).is_err());
        assert_eq!(tried.load(Ordering::SeqCst), 1, "not tried again yet");
        assert_eq!(links.take_reached(), [(env.clone(), false)].into());
        assert!(links.take_reached().is_empty(), "said once");
        failed_before(AWAY);
        assert!(links.open(&env).is_err());
        assert_eq!(tried.load(Ordering::SeqCst), 2);
    }
}
