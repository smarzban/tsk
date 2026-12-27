//! One device on its way in and while it is there. The same for HTTPS and for stdio.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use uuid::Uuid;

use super::{home_id, unix_now, HomeError};
use crate::device::Secret;
use crate::devices::{Device, Devices};
use crate::domain::EnvId;
use crate::store::{StoreSignature, TaskStore};
use crate::transport::{
    admit, connect, new_token, AuthError, Claim, Door, Handler, Hello, Home, Peer, RpcError, Slot,
    Streams, Welcome, AUTH_TIMEOUT,
};

/// Whether the other side is there. What a device may do with the board comes on top of this.
const PING: &str = "ping";

/// How long a device that got in has for its hello.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// How soon a link notices that its device was revoked, in another process as a rule.
const LOOK_EVERY: Duration = Duration::from_millis(250);

/// How long the links get to end when the server does.
const END_GRACE: Duration = Duration::from_secs(2);

/// The board that is served, and who is let in.
pub(super) struct Board {
    id: EnvId,
    store: TaskStore,
    devices: Devices,
    /// The board's generation, and the store it was read from.
    generation: Mutex<Option<(StoreSignature, Uuid)>>,
    ending: AtomicBool,
    links: AtomicUsize,
}

impl Board {
    pub(super) fn open(state_dir: &Path) -> Result<Arc<Self>, HomeError> {
        // Before anyone comes, so that what is wrong with this machine shows here.
        new_token().map_err(HomeError::crypto)?;
        let board = Self {
            id: home_id(state_dir)?,
            store: TaskStore::new(state_dir),
            devices: Devices::new(state_dir),
            generation: Mutex::default(),
            ending: AtomicBool::new(false),
            links: AtomicUsize::new(0),
        };
        board.devices.all().map_err(HomeError::store)?;
        board.home().map_err(HomeError::Store)?;
        Ok(Arc::new(board))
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

    /// The device `id` as long as it may be here. A registry that cannot be read lets nobody in.
    fn device(&self, id: Uuid) -> Option<Device> {
        let device = self.devices.get(id).ok().flatten();
        device.filter(|device| device.revoked.is_none())
    }

    fn may_stay(&self, id: Uuid, home: &Home) -> bool {
        if self.ending.load(Ordering::SeqCst) || self.device(id).is_none() {
            return false;
        }
        match self.home() {
            Ok(now) => now == *home,
            // A store that cannot be read right now is no other board.
            Err(_) => true,
        }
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
struct Entry {
    board: Arc<Board>,
    /// The pairing that this caller makes an attempt at.
    pairing: Option<Uuid>,
}

impl Door for Entry {
    fn home(&self) -> Result<Home, RpcError> {
        self.board.home().map_err(|error| unreadable(&error))
    }

    fn digest(&mut self, claim: &Claim) -> Result<Secret, RpcError> {
        let devices = &self.board.devices;
        match claim {
            Claim::Pairing => {
                let attempt = devices.attempt_pairing(unix_now()).map_err(unreadable)?;
                let pairing = attempt.ok_or_else(no_pairing)?;
                self.pairing = Some(pairing.id);
                Ok(pairing.digest)
            }
            Claim::Device { id, .. } => {
                let device = devices.get(*id).map_err(unreadable)?;
                let device = device.ok_or_else(|| {
                    RpcError::new("unknown-device", "this Home does not know the device")
                })?;
                match device.revoked {
                    None => Ok(device.digest),
                    Some(_) => Err(revoked()),
                }
            }
        }
    }

    fn admit(&mut self, claim: &Claim) -> Result<Welcome, RpcError> {
        let devices = &self.board.devices;
        let (device, token) = match claim {
            Claim::Pairing => {
                let pairing = self.pairing.ok_or_else(no_pairing)?;
                let (token, digest) = new_token().map_err(unreadable)?;
                let made = devices.complete_pairing(pairing, digest, unix_now());
                let device = made.map_err(unreadable)?.ok_or_else(no_pairing)?;
                (device, Some(token))
            }
            Claim::Device { id, .. } => {
                let seen = devices.seen(*id, unix_now()).map_err(unreadable)?;
                (seen.ok_or_else(revoked)?, None)
            }
        };
        Ok(Welcome {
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

fn revoked() -> RpcError {
    RpcError::new("revoked", "this device was revoked")
}

/// The reason is for whoever sits at Home. A stranger may be asking.
fn unreadable(error: impl std::fmt::Display) -> RpcError {
    eprintln!("tsk serve: {error}");
    RpcError::new("store-error", "the board could not be read there")
}

/// What a device that got in may ask for.
struct Session {
    board: Arc<Board>,
    device: Uuid,
}

impl Handler for Session {
    fn request(&self, _: &Peer, method: &str, _: Value) -> Result<Value, RpcError> {
        // Each time: a link lives on for a moment after its device was revoked.
        if self.board.device(self.device).is_none() {
            return Err(revoked());
        }
        match method {
            PING => Ok(Value::Null),
            _ => Err(RpcError::unknown_method(method)),
        }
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

/// What happened to someone who came, for whoever runs the server.
pub(super) enum News<'a> {
    Paired(&'a Welcome),
    Connected(&'a Welcome),
    Gone(&'a Welcome),
}

/// Let in whoever is at the other end of `streams`, if they prove to be a device of `board`, and
/// serve them for as long as they are one. `slot` is given back once they did.
pub(super) fn serve(
    board: &Arc<Board>,
    streams: Streams,
    slot: Option<Slot>,
    news: impl Fn(News<'_>),
) -> Result<(), HomeError> {
    let _counted = Counted::new(&board.links);
    let entry = Entry {
        board: Arc::clone(board),
        pairing: None,
    };
    let refused = |error: AuthError| HomeError::refused("not-let-in", error.to_string());
    let (streams, claim, device) = admit(streams, entry, AUTH_TIMEOUT).map_err(refused)?;
    drop(slot);
    let Claim::Device { home, .. } = claim else {
        news(News::Paired(&device));
        // It comes back with its token.
        streams.end();
        return Ok(());
    };
    let session = Session {
        board: Arc::clone(board),
        device: device.device,
    };
    let hello = Hello::new(board.id.clone(), &[PING]);
    let link = connect(streams, &hello, None, session, HELLO_TIMEOUT)
        .map_err(|error| HomeError::refused("no-link", error.to_string()))?;
    news(News::Connected(&device));
    // Without it a device that went away without a word would stay for ever. It still works.
    let _ = link.keep_alive();
    while link.ended_within(LOOK_EVERY).is_none() {
        if !board.may_stay(device.device, &home) {
            break;
        }
    }
    drop(link);
    news(News::Gone(&device));
    Ok(())
}

/// Whoever logged in over ssh is let in like anyone else: by proving to be a device.
pub(super) fn over_stdio(state_dir: &Path) -> Result<(), HomeError> {
    let board = Board::open(state_dir)?;
    // Nothing else may print to stdout meanwhile.
    serve(&board, Streams::stdio(), None, |_| {})
}
