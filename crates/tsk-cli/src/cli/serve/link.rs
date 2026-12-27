//! One device on its way in and while it is there. The same for HTTPS and for stdio.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use uuid::Uuid;

use super::log::Log;
use super::origins::Origins;
use super::rpc::{Caller, Live, Watch, METHODS};
use super::{home_id, unix_now, HomeError};
use crate::device::Secret;
use crate::devices::{Device, Devices, Entered};
use crate::domain::EnvId;
use crate::store::{StoreSignature, TaskStore};
use crate::transport::{
    admit, connect, new_token, AuthError, Claim, Door, ExchangeGate, Handler, Hello, Home, Peer,
    RpcError, Streams, Welcome, AUTH_TIMEOUT, HEARTBEAT,
};

/// How long a device that got in has for its hello.
pub(super) const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// How soon a link notices that its device was revoked, in another process as a rule.
const LOOK_EVERY: Duration = Duration::from_millis(250);

/// How long the links get to end when the server does.
const END_GRACE: Duration = Duration::from_secs(2);

/// [`AUTH_TIMEOUT`] and [`HEARTBEAT`], but for tests.
#[derive(Clone, Copy)]
pub(super) struct Patience {
    pub(super) auth: Duration,
    pub(super) beat: Duration,
}

/// The board that is served, and who is let in.
pub(in crate::cli) struct Board {
    pub(super) id: EnvId,
    pub(super) store: TaskStore,
    pub(super) devices: Devices,
    /// Who is connected.
    pub(super) live: Live,
    /// Only one link is served, and others may be by other processes.
    pub(super) alone: bool,
    origins: Origins,
    /// The board's generation, and the store it was read from.
    generation: Mutex<Option<(StoreSignature, Uuid)>>,
    ending: AtomicBool,
    links: AtomicUsize,
    pub(super) patience: Patience,
    pub(super) log: Arc<Log>,
    /// The launches on runners that are under way.
    pub(super) launching: Mutex<Vec<thread::JoinHandle<()>>>,
    /// What comes in between, for a test.
    #[cfg(test)]
    pub(super) meanwhile: Mutex<Option<Meanwhile>>,
}

/// What is done once the server gets there.
#[cfg(test)]
pub(super) type Meanwhile = (Point, Box<dyn FnOnce() + Send>);

/// Where something may come in between.
#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Point {
    /// Between the first look at a change and the locks of its save.
    Change,
    /// Between the first look at who asks and the board that they are shown.
    Look,
    /// Between the hello of a device and its place among those that are here.
    Arrival,
}

impl Board {
    pub(in crate::cli) fn open(state_dir: &Path, log: Log) -> Result<Arc<Self>, HomeError> {
        let patience = Patience {
            auth: AUTH_TIMEOUT,
            beat: HEARTBEAT,
        };
        Self::open_with(state_dir, log, patience)
    }

    /// [`Self::open`] for one link, beside which other processes may serve others.
    pub(in crate::cli) fn open_alone(state_dir: &Path, log: Log) -> Result<Arc<Self>, HomeError> {
        let mut board = Self::open(state_dir, log)?;
        if let Some(board) = Arc::get_mut(&mut board) {
            board.alone = true;
        }
        Ok(board)
    }

    pub(super) fn open_with(
        state_dir: &Path,
        log: Log,
        patience: Patience,
    ) -> Result<Arc<Self>, HomeError> {
        // Before anyone comes, so that what is wrong with this machine shows here.
        new_token().map_err(HomeError::crypto)?;
        let board = Self {
            id: home_id(state_dir)?,
            store: TaskStore::new(state_dir),
            devices: Devices::new(state_dir),
            live: Live::default(),
            alone: false,
            origins: Origins::default(),
            generation: Mutex::default(),
            ending: AtomicBool::new(false),
            links: AtomicUsize::new(0),
            patience,
            log: Arc::new(log),
            launching: Mutex::default(),
            #[cfg(test)]
            meanwhile: Mutex::default(),
        };
        board.devices.all().map_err(HomeError::store)?;
        board.home().map_err(HomeError::Store)?;
        Ok(Arc::new(board))
    }

    #[cfg(test)]
    pub(super) fn reached(&self, point: Point) {
        let mut waiting = self.meanwhile.lock().unwrap();
        let then = waiting.take_if(|(at, _)| *at == point);
        drop(waiting);
        if let Some((_, then)) = then {
            then();
        }
    }

    /// Which board this is now. A restore makes it another one. The store is read again only when
    /// it changed: strangers ask for this too.
    fn home(&self) -> Result<Home, String> {
        let mut known = self
            .generation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // Before it is read: a save in between is then looked at once more, never missed.
        let now = self.store.state_signature();
        let generation = match (&*known, &now) {
            (Some((then, generation)), Some(now)) if then == now => *generation,
            _ => {
                let generation = self.store.ensure_board_generation()?;
                *known = now.map(|now| (now, generation));
                generation
            }
        };
        Ok(Home {
            id: self.id.clone(),
            generation,
        })
    }

    /// The device `id`, as long as it is one of the board as `home` has it. A registry that cannot
    /// be read lets nobody in.
    pub(super) fn device(&self, id: Uuid, home: &Home) -> Result<Device, RpcError> {
        let known = self
            .devices
            .get(id)
            .map_err(|error| self.unreadable(error))?;
        let device = known
            .ok_or_else(|| RpcError::new("unknown-device", "this Home does not know the device"))?;
        if device.revoked.is_some() {
            return Err(revoked());
        }
        // Said of the device by Home alone. The caller only says which board it would like.
        if device.generation != home.generation {
            return Err(restored());
        }
        Ok(device)
    }

    /// Whether this is the board `home` yet.
    pub(super) fn is_still(&self, home: &Home) -> Result<(), RpcError> {
        match self.home() {
            Ok(now) if now == *home => Ok(()),
            Ok(_) => Err(restored()),
            Err(error) => Err(self.unreadable(error)),
        }
    }

    pub(super) fn may_stay(&self, id: Uuid, home: &Home) -> bool {
        if self.ending.load(Ordering::SeqCst) || self.device(id, home).is_err() {
            return false;
        }
        match self.home() {
            Ok(now) => now == *home,
            // A store that cannot be read right now is no other board.
            Err(_) => true,
        }
    }

    /// The reason is for whoever sits at Home. A stranger may be asking.
    pub(super) fn unreadable(&self, error: impl std::fmt::Display) -> RpcError {
        self.log.warn(&error.to_string());
        RpcError::new("store-error", "the board could not be read there")
    }

    /// Have every link end, and give them a moment to.
    pub(super) fn end(&self) {
        self.ending.store(true, Ordering::SeqCst);
        let asked = Instant::now();
        while self.links.load(Ordering::SeqCst) > 0 && asked.elapsed() < END_GRACE {
            thread::sleep(Duration::from_millis(10));
        }
    }
}

/// [`Board`] as one caller finds it.
pub(super) struct Entry {
    board: Arc<Board>,
    /// The pairing that this caller makes an attempt at.
    pairing: Option<Uuid>,
    /// The digest that a runner had to prove its token against.
    runner: Option<Secret>,
}

impl Entry {
    pub(super) fn new(board: &Arc<Board>) -> Self {
        Self {
            board: Arc::clone(board),
            pairing: None,
            runner: None,
        }
    }
}

impl Door for Entry {
    fn home(&self) -> Result<Home, RpcError> {
        let home = self.board.home();
        home.map_err(|error| self.board.unreadable(error))
    }

    fn digest(
        &mut self,
        claim: &Claim,
        home: &Home,
        deadline: Instant,
    ) -> Result<Secret, RpcError> {
        let board = &self.board;
        match claim {
            Claim::Pairing => {
                let attempt = board.devices.until(deadline).attempt_pairing(unix_now);
                let attempt = attempt.map_err(|error| board.unreadable(error))?;
                let pairing = attempt.ok_or_else(no_pairing)?;
                self.pairing = Some(pairing.id);
                Ok(pairing.digest)
            }
            Claim::Device { id, .. } => board.device(*id, home).map(|device| device.digest),
            Claim::Runner { id, .. } => {
                let device = board.device(*id, home)?;
                let digest = device.runner_digest.filter(|_| device.runner);
                self.runner = digest.clone();
                digest.ok_or_else(no_runner)
            }
        }
    }

    fn admit(
        &mut self,
        claim: &Claim,
        home: &Home,
        gate: &ExchangeGate,
    ) -> Result<Welcome, RpcError> {
        let board = &self.board;
        let devices = board.devices.until(gate.deadline());
        let commit = || gate.commit();
        // The proof was for `home`. Whether that is still the board is settled by the change itself.
        let (entered, token, unknown) = match claim {
            Claim::Pairing => {
                let pairing = self.pairing.ok_or_else(no_pairing)?;
                let (token, digest) = new_token().map_err(|error| board.unreadable(error))?;
                let generation = home.generation;
                let made = devices.complete_pairing(pairing, digest, generation, unix_now, commit);
                (made, Some(token), no_pairing())
            }
            Claim::Device { id, .. } => {
                let seen = devices.seen(*id, home.generation, unix_now, commit);
                (seen, None, revoked())
            }
            Claim::Runner { id, .. } => {
                let digest = self.runner.as_ref().ok_or_else(no_runner)?;
                let seen = devices.seen_runner(*id, digest, home.generation, unix_now, commit);
                (seen, None, no_runner())
            }
        };
        let device = match entered.map_err(|error| board.unreadable(error))? {
            Entered::Device(device) => device,
            Entered::Unknown => return Err(unknown),
            Entered::Restored => return Err(restored()),
        };
        let link = matches!(claim, Claim::Runner { .. }).then_some(device.runner_link);
        Ok(Welcome {
            link,
            device: device.id,
            name: device.name,
            role: device.role,
            runner: device.runner,
            token,
        })
    }
}

fn no_pairing() -> RpcError {
    RpcError::new(
        "no-pairing",
        "no pairing code is open, or it is used up; make one with tsk serve pair",
    )
}

fn no_runner() -> RpcError {
    let why = "this device runs no agents for the board; tsk serve pair --runner lets it";
    RpcError::new("no-runner", why)
}

fn revoked() -> RpcError {
    RpcError::new("revoked", "this device was revoked")
}

pub(super) fn restored() -> RpcError {
    RpcError::new(
        "board-restored",
        "the board was restored since this machine was paired; pair it again",
    )
}

/// What a device that got in asks for goes to the one place where that is decided.
struct Session {
    board: Arc<Board>,
    caller: Caller,
    watch: Arc<Watch>,
    /// Held until the device is among those that are here.
    arriving: Arc<Mutex<()>>,
}

impl Handler for Session {
    fn request(&self, _: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
        // It may ask at once who is here, and is one of them.
        drop(self.arriving.lock());
        self.board.answer(&self.caller, &self.watch, method, params)
    }
}

/// Counts a link while it lasts.
struct Counted<'a>(&'a AtomicUsize);

impl<'a> Counted<'a> {
    fn new(links: &'a AtomicUsize) -> Self {
        links.fetch_add(1, Ordering::SeqCst);
        Self(links)
    }
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What happened to someone who came.
pub(in crate::cli) enum News<'a> {
    Paired(&'a Welcome),
    Connected(&'a Welcome),
    Gone(&'a Welcome),
}

impl News<'_> {
    pub(super) fn line(&self) -> String {
        match self {
            Self::Paired(device) => format!("paired {} as {}", device.name, device.role.key()),
            Self::Connected(device) => format!("connected {}", who(device)),
            Self::Gone(device) => format!("disconnected {}", who(device)),
        }
    }
}

fn who(device: &Welcome) -> String {
    let as_runner = device.link.map_or("", |_| " as a runner");
    format!("{}{as_runner}", device.name)
}

/// [`serve`] one who came to a server that runs for many, and leave word of it in its log.
pub(super) fn receive(
    board: &Arc<Board>,
    streams: Streams,
    authority: &str,
    held: impl Send + 'static,
) {
    let say = |news: News<'_>| board.log.say(news.line());
    let came = serve(board, streams, Some(authority), held, say);
    if let Err(HomeError::Refused { message, .. }) = came {
        let line = format!("turned a caller away: {message}");
        board.log.warn(&line);
    }
}

/// Let in whoever is at the other end of `streams`, if they prove to be a device of `board`, and
/// serve them for as long as they are one. `authority` is the `https://` address they came to,
/// `None` over ssh. `held` is given back once they did, or once nothing is
/// done for them any more.
pub(in crate::cli) fn serve(
    board: &Arc<Board>,
    streams: Streams,
    authority: Option<&str>,
    held: impl Send + 'static,
    news: impl Fn(News<'_>),
) -> Result<(), HomeError> {
    let _counted = Counted::new(&board.links);
    let entry = Entry::new(board);
    let refused = |error: AuthError| HomeError::refused("not-let-in", error.to_string());
    let (streams, claim, device) =
        admit(streams, entry, authority, board.patience.auth, held).map_err(refused)?;
    let home = match claim {
        Claim::Device { home, .. } => home,
        Claim::Runner { home, .. } => {
            return super::runner::serve(board, streams, &device, &home, news)
        }
        Claim::Pairing => {
            news(News::Paired(&device));
            // It comes back with its token.
            streams.end();
            return Ok(());
        }
    };
    let caller = Caller {
        device: device.device,
        home,
    };
    let watch = Arc::new(Watch::default());
    let arriving = Arc::new(Mutex::new(()));
    let session = Session {
        board: Arc::clone(board),
        caller: caller.clone(),
        watch: Arc::clone(&watch),
        arriving: Arc::clone(&arriving),
    };
    // It may have a clone of a project that is here. It can look at the board without that.
    if let Err(error) = board.origins.note(&board.store) {
        board.log.warn(&error);
    }
    // Tasks can be sent to its machine from now on. It can look at the board without that.
    if let Err(error) = board.enroll(&caller) {
        board.log.warn(&error.message);
    }
    let hello = Hello::new(board.id.clone(), &METHODS);
    let entering = arriving.lock();
    let link = connect(streams, &hello, None, session, HELLO_TIMEOUT)
        .map_err(|error| HomeError::refused("no-link", error.to_string()))?;
    #[cfg(test)]
    board.reached(Point::Arrival);
    let here = board.live.enter(caller.device, link.hello(), link.peer());
    drop(entering);
    news(News::Connected(&device));
    // Without it a device that went away without a word would stay for ever. It still works.
    let _ = link.keep_alive_every(board.patience.beat);
    thread::scope(|scope| {
        let teller = thread::Builder::new().name("tsk-serve-tell".into());
        let told = teller.spawn_scoped(scope, || board.tell(&link, &caller, &watch));
        while told.is_ok() && link.ended_within(LOOK_EVERY).is_none() {
            if !board.may_stay(caller.device, &caller.home) {
                break;
            }
        }
        link.peer().close();
        board.live.wake();
    });
    drop((here, link));
    news(News::Gone(&device));
    Ok(())
}

/// Whoever logged in over ssh is let in like anyone else: by proving to be a device.
pub(super) fn over_stdio(state_dir: &Path) -> Result<(), HomeError> {
    // Nothing else may print to stdout meanwhile.
    let board = Board::open_alone(state_dir, Log::to_stderr())?;
    let served = serve(&board, Streams::stdio(), None, (), |_| {});
    board.finish_launches();
    board.log.finish();
    served
}
