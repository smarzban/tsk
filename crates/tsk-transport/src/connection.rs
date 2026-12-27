//! A live connection: hellos, then requests, responses and notifications both ways at once.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use tsk_domain::domain::EnvId;

use crate::frame::{read_frame, MAX_FRAME, MAX_HELLO};
use crate::message::{Hello, HelloFrame, Message, ProtocolRange, RpcError};

mod heartbeat;

use heartbeat::Heard;
pub use heartbeat::HEARTBEAT;

/// The most requests either side may have waiting on the other. A caller past it gets
/// [`CallError::Busy`], and a peer past it is cut off.
pub const MAX_IN_FLIGHT: usize = 64;

/// The most notifications waiting for the handler before the peer sending them is cut off.
const MAX_NOTIFICATIONS: usize = 1024;

/// The most frames waiting to be written, and [`MAX_FRAME`] the most bytes. A sender past
/// either waits for room.
const MAX_OUTGOING: usize = 1024;

/// How long the other side may take to read one [`WRITE_CHUNK`] before it counts as gone.
const WRITE_STALL: Duration = Duration::from_secs(30);

/// How much is written at a time, so a long frame on a slow link shows that it moves.
const WRITE_CHUNK: usize = 64 * 1024;

/// How long a closing connection waits for what was already sent to go out.
const FLUSH_GRACE: Duration = Duration::from_millis(500);

/// The two directions of a connection, and what ends it: `close` must make a blocked read
/// return, unless only the process's exit can (its own stdin).
pub struct Streams {
    pub(crate) reader: Box<dyn Read + Send>,
    pub(crate) writer: Box<dyn Write + Send>,
    pub(crate) close: Box<dyn FnOnce() + Send>,
}

impl Streams {
    pub fn new(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        close: impl FnOnce() + Send + 'static,
    ) -> Self {
        Self {
            reader: Box::new(reader),
            writer: Box::new(writer),
            close: Box::new(close),
        }
    }

    /// End both directions. What was written before still goes out.
    pub fn end(self) {
        drop(self.writer);
        (self.close)();
    }

    /// This process's stdin and stdout. Nothing else may print to stdout after this.
    pub fn stdio() -> Self {
        Self::new(std::io::stdin(), std::io::stdout(), || {})
    }

    /// A connected Unix socket.
    #[cfg(unix)]
    pub fn unix(socket: std::os::unix::net::UnixStream) -> std::io::Result<Self> {
        let (reader, closer) = (socket.try_clone()?, socket.try_clone()?);
        Ok(Self::new(reader, socket, move || {
            let _ = closer.shutdown(std::net::Shutdown::Both);
        }))
    }
}

/// What this side does with what the other sends. Each request runs on a thread of its own, so
/// it may call back through `peer`; notifications run one at a time, in the order they came.
pub trait Handler: Send + Sync + 'static {
    fn request(&self, peer: &Peer, method: &str, params: Value) -> Result<Value, RpcError>;

    fn notification(&self, _peer: &Peer, _method: &str, _params: Value) {}
}

/// Serves nothing: every request is refused.
pub struct RefuseAll;

impl Handler for RefuseAll {
    fn request(&self, _peer: &Peer, method: &str, _params: Value) -> Result<Value, RpcError> {
        Err(RpcError::unknown_method(method))
    }
}

/// Why no connection was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectError {
    /// The stream ended, or could not be read or written, before a hello.
    Closed(String),
    /// Something other than tsk answered: the start of what it said.
    NotTsk(String),
    TimedOut(Duration),
    /// No common protocol version.
    Protocol {
        ours: ProtocolRange,
        theirs: ProtocolRange,
        /// The other side's tsk version.
        tsk: String,
    },
    /// Another machine answered at this address.
    WrongMachine {
        expected: EnvId,
        found: EnvId,
    },
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed(reason) => f.write_str(reason),
            Self::NotTsk(start) if start.is_empty() => {
                write!(f, "something other than tsk answered")
            }
            Self::NotTsk(start) => write!(f, "something other than tsk answered: {start}"),
            Self::TimedOut(after) => write!(f, "no answer within {} seconds", after.as_secs()),
            Self::Protocol { ours, theirs, tsk } => write!(
                f,
                "tsk {tsk} there speaks protocol {theirs}, this tsk speaks {ours}; update the older one"
            ),
            Self::WrongMachine { expected, found } => {
                write!(f, "expected machine {expected}, but {found} answered")
            }
        }
    }
}

impl std::error::Error for ConnectError {}

/// Why a call has no result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// The other side answered with a refusal.
    Refused(RpcError),
    /// No answer in time. The request may still have been carried out.
    TimedOut,
    /// The connection ended first. The request may still have been carried out.
    Closed(String),
    /// [`MAX_IN_FLIGHT`] requests are waiting already. Nothing was sent.
    Busy,
    /// The message is longer than [`MAX_FRAME`]. Nothing was sent.
    TooLong,
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(error) => f.write_str(&error.message),
            Self::TimedOut => write!(f, "no answer in time"),
            Self::Closed(reason) => f.write_str(reason),
            Self::Busy => write!(f, "too many requests are waiting for an answer"),
            Self::TooLong => write!(f, "the message is too long to send"),
        }
    }
}

impl std::error::Error for CallError {}

/// The other side, for sending. Clones share one connection.
#[derive(Clone)]
pub struct Peer {
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    /// Told when anything in `state` changes that someone may wait for.
    changed: Condvar,
    /// Held while the streams end, so every closer returns only once they have.
    close: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// [`WRITE_STALL`], but for tests.
    stall: Duration,
    /// [`HEARTBEAT`], but for tests.
    beat: Duration,
    /// When the other side last sent anything.
    heard: Mutex<Instant>,
    /// The machine the accepted hello named. Set before anything from it is served.
    machine: OnceLock<EnvId>,
}

/// One frame for the writer.
struct Outgoing {
    frame: Vec<u8>,
    /// The request it answers.
    answers: Option<u64>,
}

type Answer = Result<Value, RpcError>;

#[derive(Default)]
struct State {
    next_id: u64,
    /// Requests sent and not answered. `None` once the caller stopped waiting: the other side
    /// still counts it, so it keeps its place until the answer comes.
    waiting: HashMap<u64, Option<SyncSender<Answer>>>,
    /// Requests received whose answer the writer has not taken yet.
    serving: HashSet<u64>,
    /// Threads still running a handler or handing over its answer.
    working: usize,
    /// Frames for the writer, in the order they go out.
    outgoing: VecDeque<Outgoing>,
    /// The bytes in `outgoing`.
    outgoing_bytes: usize,
    /// When the frame being written last moved. `None` while nothing is.
    writing_since: Option<Instant>,
    /// The writer is done, and this side's stream with it.
    writer_ended: bool,
    /// Why the connection ended, once it has.
    closed: Option<String>,
}

impl State {
    fn has_room_for(&self, frame: &[u8]) -> bool {
        self.outgoing.is_empty()
            || (self.outgoing.len() < MAX_OUTGOING
                && self.outgoing_bytes + frame.len() <= MAX_FRAME)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // No panic happens while one of these is held that would leave it half changed.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Peer {
    /// Whether both send on the same connection.
    pub fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }

    /// The machine at the other end, by the hello this connection was accepted with. What a
    /// request says of its sender proves nothing.
    pub fn machine_id(&self) -> &EnvId {
        let machine = self.shared.machine.get();
        machine.expect("a peer is handed out once its hello passed")
    }

    /// Send a request and wait for its answer, up to `timeout` for both together.
    pub fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, CallError> {
        let asked = Instant::now();
        let (answer, answered) = sync_channel(1);
        let id = {
            let mut state = lock(&self.shared.state);
            if let Some(reason) = &state.closed {
                return Err(CallError::Closed(reason.clone()));
            }
            if state.waiting.len() >= MAX_IN_FLIGHT {
                return Err(CallError::Busy);
            }
            state.next_id += 1;
            let id = state.next_id;
            state.waiting.insert(id, Some(answer));
            id
        };
        let request = Message::Request {
            id,
            method: method.to_string(),
            params,
        };
        if let Err(error) = self.send(request, asked.checked_add(timeout)) {
            lock(&self.shared.state).waiting.remove(&id);
            return Err(error);
        }
        match answered.recv_timeout(timeout.saturating_sub(asked.elapsed())) {
            Ok(answer) => answer.map_err(CallError::Refused),
            Err(RecvTimeoutError::Disconnected) => Err(CallError::Closed(self.closed_reason())),
            Err(RecvTimeoutError::Timeout) => {
                if let Some(waiting) = lock(&self.shared.state).waiting.get_mut(&id) {
                    *waiting = None;
                }
                // The answer may have come between the two.
                answered
                    .try_recv()
                    .map_or(Err(CallError::TimedOut), |answer| {
                        answer.map_err(CallError::Refused)
                    })
            }
        }
    }

    /// Send a notification: no answer, and no word on whether it was handled. Waits while too
    /// much is waiting to go out, which a peer that stopped reading ends by losing the
    /// connection.
    pub fn notify(&self, method: &str, params: Value) -> Result<(), CallError> {
        let notification = Message::Notification {
            method: method.to_string(),
            params,
        };
        self.send(notification, None)
    }

    /// End the connection. Calls waiting on it fail.
    pub fn close(&self) {
        self.close_because("the connection was closed");
    }

    fn ended_within(&self, timeout: Duration) -> Option<String> {
        let shared = &self.shared;
        let (state, _) = shared
            .changed
            .wait_timeout_while(lock(&shared.state), timeout, |state| state.closed.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        state.closed.clone()
    }

    fn closed_reason(&self) -> String {
        lock(&self.shared.state)
            .closed
            .clone()
            .unwrap_or_else(|| "the connection was closed".into())
    }

    fn send(&self, message: Message, deadline: Option<Instant>) -> Result<(), CallError> {
        let frame = message.encode();
        if frame.len() > MAX_FRAME {
            return Err(CallError::TooLong);
        }
        self.enqueue(frame, None, deadline)
    }

    /// Hand `frame` to the writer, waiting for room until `deadline`. No sender ever touches the
    /// stream itself, so a peer that stops reading holds up none of them.
    fn enqueue(
        &self,
        mut frame: Vec<u8>,
        answers: Option<u64>,
        deadline: Option<Instant>,
    ) -> Result<(), CallError> {
        let shared = &self.shared;
        let mut state = lock(&shared.state);
        loop {
            if let Some(reason) = &state.closed {
                return Err(CallError::Closed(reason.clone()));
            }
            if state.has_room_for(&frame) {
                break;
            }
            let left = deadline.map(|at| at.saturating_duration_since(Instant::now()));
            state = match left {
                Some(Duration::ZERO) => return Err(CallError::TimedOut),
                Some(left) => {
                    let woken = shared.changed.wait_timeout(state, left);
                    woken.unwrap_or_else(PoisonError::into_inner).0
                }
                None => {
                    let woken = shared.changed.wait(state);
                    woken.unwrap_or_else(PoisonError::into_inner)
                }
            };
        }
        frame.push(b'\n');
        state.outgoing_bytes += frame.len();
        state.outgoing.push_back(Outgoing { frame, answers });
        drop(state);
        shared.changed.notify_all();
        Ok(())
    }

    /// Start the threads that write, and that notice when writing stops moving.
    fn start_writing(&self, writer: Box<dyn Write + Send>) -> std::io::Result<()> {
        let peer = self.clone();
        thread::Builder::new()
            .name("tsk-link-writer".into())
            .spawn(move || peer.write_outgoing(writer))?;
        let peer = self.clone();
        thread::Builder::new()
            .name("tsk-link-watch".into())
            .spawn(move || peer.watch_writing())?;
        Ok(())
    }

    fn write_outgoing(&self, mut writer: Box<dyn Write + Send>) {
        let mut failed = None;
        while let Some(frame) = self.next_outgoing() {
            let mut chunks = frame.chunks(WRITE_CHUNK);
            let written = chunks.try_for_each(|chunk| {
                writer.write_all(chunk)?;
                lock(&self.shared.state).writing_since = Some(Instant::now());
                Ok(())
            });
            if let Err(error) = written.and_then(|()| writer.flush()) {
                failed = Some(error);
                break;
            }
        }
        // The end of this stream is how a healthy peer learns to stop, so it comes before
        // anything waits for that peer.
        drop(writer);
        {
            let mut state = lock(&self.shared.state);
            state.writing_since = None;
            state.writer_ended = true;
        }
        self.shared.changed.notify_all();
        if let Some(error) = failed {
            self.close_because(&format!("could not write to the other side: {error}"));
        }
    }

    /// The next frame to write, `None` once the connection ended and nothing is left.
    fn next_outgoing(&self) -> Option<Vec<u8>> {
        let shared = &self.shared;
        let mut state = lock(&shared.state);
        state.writing_since = None;
        loop {
            if let Some(Outgoing { frame, answers }) = state.outgoing.pop_front() {
                state.outgoing_bytes -= frame.len();
                state.writing_since = Some(Instant::now());
                // Not later: once the answer is read, the other side may reuse the place. Not
                // earlier: until here nothing says the other side reads its answers.
                if let Some(id) = answers {
                    state.serving.remove(&id);
                }
                shared.changed.notify_all();
                return Some(frame);
            }
            if state.closed.is_some() {
                return None;
            }
            let woken = shared.changed.wait(state);
            state = woken.unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// End the connection once a write has not moved for [`Shared::stall`]: the other side is
    /// there and no longer reads, which no error ever says.
    fn watch_writing(&self) {
        let shared = &self.shared;
        let mut state = lock(&shared.state);
        while !state.writer_ended {
            state = match state.writing_since.map(|since| since.elapsed()) {
                None => {
                    let woken = shared.changed.wait(state);
                    woken.unwrap_or_else(PoisonError::into_inner)
                }
                Some(still) if still < shared.stall => {
                    let woken = shared.changed.wait_timeout(state, shared.stall - still);
                    woken.unwrap_or_else(PoisonError::into_inner).0
                }
                Some(_) => {
                    drop(state);
                    self.close_because("the other side stopped reading");
                    return;
                }
            };
        }
    }

    fn close_because(&self, reason: &str) {
        let shared = &self.shared;
        {
            let mut state = lock(&shared.state);
            if state.closed.is_none() {
                state.closed = Some(reason.to_string());
                // Dropping the senders wakes every caller.
                state.waiting.clear();
            }
        }
        shared.changed.notify_all();
        let mut close = lock(&shared.close);
        if let Some(close) = close.take() {
            // What was sent before still goes out, and then the end of the stream. A writer the
            // other side holds up stays until `close` ends the stream under it.
            let flushed =
                shared
                    .changed
                    .wait_timeout_while(lock(&shared.state), FLUSH_GRACE, |state| {
                        !state.writer_ended
                    });
            drop(flushed);
            close();
        }
    }

    /// Handle everything the other side sends until the stream ends. Never writes, so a peer
    /// that is slow to read can never stop this side from reading.
    fn read_all(&self, reader: &mut impl BufRead, handler: &Arc<dyn Handler>) {
        let (notifications, queued) = sync_channel::<(String, Value)>(MAX_NOTIFICATIONS);
        let notified = {
            let (peer, handler) = (self.clone(), Arc::clone(handler));
            self.work(move || {
                for (method, params) in queued {
                    let _ = catch_unwind(AssertUnwindSafe(|| {
                        handler.notification(&peer, &method, params)
                    }));
                }
            })
        };
        let reason = loop {
            if !notified {
                break "could not start a thread".to_string();
            }
            let message = match read_frame(reader, MAX_FRAME) {
                Ok(None) => break "the other side closed the connection".to_string(),
                Err(error) => break format!("could not read from the other side: {error}"),
                Ok(Some(frame)) => match Message::decode(&frame) {
                    Ok(message) => message,
                    Err(error) => break format!("the other side sent no message: {error}"),
                },
            };
            match message {
                Message::Notification { method, params } => {
                    match notifications.try_send((method, params)) {
                        Ok(()) | Err(TrySendError::Disconnected(_)) => {}
                        Err(TrySendError::Full(_)) => {
                            break "the other side sent too many notifications".into()
                        }
                    }
                }
                Message::Response { id, result } => {
                    match lock(&self.shared.state).waiting.remove(&id) {
                        Some(Some(answer)) => drop(answer.try_send(result)),
                        Some(None) => {}
                        None => break "the other side answered a request nobody made".into(),
                    }
                }
                Message::Request { id, method, params } => {
                    {
                        let mut state = lock(&self.shared.state);
                        if state.closed.is_some() {
                            break "the connection was closed".into();
                        }
                        if state.serving.len() >= MAX_IN_FLIGHT || !state.serving.insert(id) {
                            break "the other side sent too many requests, or one id twice".into();
                        }
                    }
                    let (peer, handler) = (self.clone(), Arc::clone(handler));
                    if !self.work(move || peer.serve(&*handler, id, &method, params)) {
                        break "could not start a thread".into();
                    }
                }
            }
        };
        self.close_because(&reason);
    }

    /// Run `work` on a thread [`Connection::wait`] waits for. False when none could start.
    fn work(&self, work: impl FnOnce() + Send + 'static) -> bool {
        lock(&self.shared.state).working += 1;
        let done = Done(self.clone());
        thread::Builder::new()
            .name("tsk-link".into())
            .spawn(move || {
                let _done = done;
                work();
            })
            .is_ok()
    }

    fn serve(&self, handler: &dyn Handler, id: u64, method: &str, params: Value) {
        let result = catch_unwind(AssertUnwindSafe(|| handler.request(self, method, params)))
            .unwrap_or_else(|_| Err(RpcError::new("internal", format!("{method} failed"))));
        let mut frame = Message::Response { id, result }.encode();
        if frame.len() > MAX_FRAME {
            let refusal = RpcError::new("too-long", format!("the answer to {method} is too long"));
            frame = Message::Response {
                id,
                result: Err(refusal),
            }
            .encode();
        }
        let _ = self.enqueue(frame, Some(id), None);
    }
}

/// Counts a working thread out, also when it never started.
struct Done(Peer);

impl Drop for Done {
    fn drop(&mut self) {
        lock(&self.0.shared.state).working -= 1;
        self.0.shared.changed.notify_all();
    }
}

/// An open connection. Dropping it closes it.
pub struct Connection {
    peer: Peer,
    hello: Hello,
    protocol: u32,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("hello", &self.hello)
            .field("protocol", &self.protocol)
            .finish_non_exhaustive()
    }
}

impl Connection {
    pub fn peer(&self) -> &Peer {
        &self.peer
    }

    /// What the other side said it is.
    pub fn hello(&self) -> &Hello {
        &self.hello
    }

    /// The protocol version both sides speak on it.
    pub fn protocol(&self) -> u32 {
        self.protocol
    }

    /// [`Peer::call`] on the other side.
    pub fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, CallError> {
        self.peer.call(method, params, timeout)
    }

    /// Why the connection ended, waiting up to `timeout` for it to. `None` while it is open.
    pub fn ended_within(&self, timeout: Duration) -> Option<String> {
        self.peer.ended_within(timeout)
    }

    /// Wait until the connection ended and every request it brought has been carried out, and
    /// say why it ended.
    pub fn wait(&self) -> String {
        let shared = &self.peer.shared;
        let state = shared
            .changed
            .wait_while(lock(&shared.state), |state| {
                state.closed.is_none() || state.working > 0
            })
            .unwrap_or_else(PoisonError::into_inner);
        state.closed.clone().unwrap_or_default()
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.peer.close();
    }
}

/// Exchange hellos over `streams` and start serving `handler`. `expected` is the machine that
/// must answer. Nothing but this side's hello is sent, and nothing the other side asks is
/// served, before its hello passed.
pub fn connect(
    streams: Streams,
    hello: &Hello,
    expected: Option<&EnvId>,
    handler: impl Handler,
    timeout: Duration,
) -> Result<Connection, ConnectError> {
    connect_unless(streams, hello, expected, handler, timeout, &|| false)
}

/// [`connect`], ending early once `given_up` says that nobody waits for it any more.
pub fn connect_unless(
    streams: Streams,
    hello: &Hello,
    expected: Option<&EnvId>,
    handler: impl Handler,
    timeout: Duration,
    given_up: &dyn Fn() -> bool,
) -> Result<Connection, ConnectError> {
    let patience = Patience {
        hello: timeout,
        given_up,
        stall: WRITE_STALL,
        beat: HEARTBEAT,
    };
    connect_with(streams, hello, expected, handler, patience)
}

/// How long the other side is waited for.
pub(crate) struct Patience<'a> {
    pub(crate) hello: Duration,
    pub(crate) given_up: &'a dyn Fn() -> bool,
    /// For it to read a chunk.
    pub(crate) stall: Duration,
    /// Between two signs of life, once [`Connection::keep_alive`] asks for them.
    pub(crate) beat: Duration,
}

/// How often a wait for a hello looks whether it was given up.
const GIVE_UP_CHECK: Duration = Duration::from_millis(100);

pub(crate) fn connect_with(
    streams: Streams,
    hello: &Hello,
    expected: Option<&EnvId>,
    handler: impl Handler,
    patience: Patience<'_>,
) -> Result<Connection, ConnectError> {
    let peer = Peer {
        shared: Arc::new(Shared {
            state: Mutex::default(),
            changed: Condvar::new(),
            close: Mutex::new(Some(streams.close)),
            stall: patience.stall,
            beat: patience.beat,
            heard: Mutex::new(Instant::now()),
            machine: OnceLock::new(),
        }),
    };
    let greeted = peer
        .start_writing(streams.writer)
        .map_err(no_thread)
        .and_then(|()| greet(&peer, streams.reader, hello, expected, handler, &patience));
    match greeted {
        Ok((hello, protocol)) => Ok(Connection {
            peer,
            hello,
            protocol,
        }),
        Err(error) => {
            peer.close();
            Err(error)
        }
    }
}

fn no_thread(error: std::io::Error) -> ConnectError {
    ConnectError::Closed(format!("could not start a thread: {error}"))
}

fn greet(
    peer: &Peer,
    reader: Box<dyn Read + Send>,
    hello: &Hello,
    expected: Option<&EnvId>,
    handler: impl Handler,
    patience: &Patience<'_>,
) -> Result<(Hello, u32), ConnectError> {
    let (heard, hearing) = sync_channel(1);
    let (accept, accepted) = sync_channel::<()>(1);
    let reading = peer.clone();
    thread::Builder::new()
        .name("tsk-link-reader".into())
        .spawn(move || {
            let mut reader = BufReader::new(Heard {
                peer: reading.clone(),
                reader,
            });
            let _ = heard.send(read_hello(&mut reader));
            // Ends without a word when the hello was refused.
            if accepted.recv().is_ok() {
                let handler: Arc<dyn Handler> = Arc::new(handler);
                reading.read_all(&mut reader, &handler);
            }
        })
        .map_err(no_thread)?;
    let frame = serde_json::to_vec(&HelloFrame {
        tsk_hello: hello.clone(),
    })
    .expect("a hello is serializable");
    // A failed write means the other side is gone. What it said first tells more.
    let _ = peer.enqueue(frame, None, None);
    let asked = Instant::now();
    let theirs = loop {
        let left = patience.hello.saturating_sub(asked.elapsed());
        match hearing.recv_timeout(left.min(GIVE_UP_CHECK)) {
            Ok(theirs) => break theirs?,
            Err(_) if (patience.given_up)() => {
                return Err(ConnectError::Closed("nobody waits for it any more".into()))
            }
            Err(RecvTimeoutError::Timeout) if left > GIVE_UP_CHECK => {}
            Err(_) => return Err(ConnectError::TimedOut(patience.hello)),
        }
    };
    let ours = hello.protocol;
    let protocol = ours
        .common(theirs.protocol)
        .ok_or_else(|| ConnectError::Protocol {
            ours,
            theirs: theirs.protocol,
            tsk: theirs.tsk.clone(),
        })?;
    if let Some(expected) = expected.filter(|expected| **expected != theirs.machine_id) {
        return Err(ConnectError::WrongMachine {
            expected: expected.clone(),
            found: theirs.machine_id,
        });
    }
    let _ = peer.shared.machine.set(theirs.machine_id.clone());
    let _ = accept.send(());
    Ok((theirs, protocol))
}

fn read_hello(reader: &mut impl BufRead) -> Result<Hello, ConnectError> {
    let frame = read_frame(reader, MAX_HELLO)
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::InvalidData => ConnectError::NotTsk(String::new()),
            _ => ConnectError::Closed(format!("could not read from the other side: {error}")),
        })?
        .ok_or_else(|| ConnectError::Closed("the other side closed the connection".into()))?;
    serde_json::from_slice::<HelloFrame>(&frame)
        .map(|frame| frame.tsk_hello)
        .map_err(|_| {
            let start: String = String::from_utf8_lossy(&frame).chars().take(120).collect();
            ConnectError::NotTsk(start.trim().to_string())
        })
}

#[cfg(test)]
mod tests;
