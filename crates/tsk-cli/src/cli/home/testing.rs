//! A Home and the way of a device to it in one process, for tests: the real server and the real
//! client, with a loopback socket between them that a test can cut.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use super::link::{Dial, Dialed, News};
use super::{Client, Failure};
use crate::cli::join::{join, read_code, Opened, Route};
use crate::cli::serve::link::{serve, Board};
use crate::cli::serve::log::Log;
use crate::cli::serve::{pair, HomeError};
use crate::device::Role;
use crate::devices::{read_home, HomeCredentials};
use crate::transport::{Handler, LinkUrl, Streams};

const WAIT: Duration = Duration::from_secs(20);
const URL: &str = "https://home.example.ts.net:18443";

type Meanwhile = Box<dyn FnOnce() + Send>;

/// Where the link ends during the next change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cut {
    BeforeTheSave,
    BeforeTheAnswer,
}

/// Home, and what a test sees and does on the way there. Clones are the same one.
#[derive(Clone)]
pub struct TestHome(Arc<Inner>);

struct Inner {
    board: Arc<Board>,
    off: AtomicBool,
    open: Mutex<Vec<TcpStream>>,
    cut: Mutex<Option<Cut>>,
    /// What happens at Home while the next change is on its way.
    meanwhile: Mutex<Option<Meanwhile>>,
    /// Every request for a change that left the device, as it was written.
    changes: Mutex<Vec<String>>,
    /// All that any device sent here.
    heard: Mutex<Vec<u8>>,
    /// Requests for the board that are kept back, each with where it goes. `None` lets them pass.
    held: Mutex<Option<Vec<Held>>>,
    /// Requests for the board that are refused from now on.
    refuses: AtomicUsize,
    dialled: AtomicUsize,
    /// How many links there were so far, and how many of them, from the first, are asleep.
    links: AtomicUsize,
    asleep: AtomicUsize,
}

/// A request, and the way it was going.
type Held = (TcpStream, Vec<u8>);

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

impl TestHome {
    /// Serve the board in `state_dir`.
    pub fn open(state_dir: &Path) -> Self {
        let board = Board::open(state_dir, Log::to(io::sink(), io::sink()));
        let Ok(board) = board else {
            panic!("no board to serve in {}", state_dir.display());
        };
        Self(Arc::new(Inner {
            board,
            off: AtomicBool::new(false),
            open: Mutex::default(),
            cut: Mutex::default(),
            meanwhile: Mutex::default(),
            changes: Mutex::default(),
            heard: Mutex::default(),
            held: Mutex::default(),
            refuses: AtomicUsize::new(0),
            dialled: AtomicUsize::new(0),
            links: AtomicUsize::new(0),
            asleep: AtomicUsize::new(0),
        }))
    }

    /// Join the device `name`, whose state directory is `device`, to the board in `state_dir`.
    pub fn join(&self, state_dir: &Path, name: &str, role: Role, device: &Path) -> HomeCredentials {
        let code = pair(state_dir, name, role, true).unwrap_or_else(|error| panic!("{error:?}"));
        let typed = format!("{}\n", code.code.shown());
        let code = || read_code(&mut typed.as_bytes());
        let joined = join(&route(), false, device, code, |_| Ok(self.opened()));
        joined.unwrap_or_else(|error| panic!("{error:?}"));
        let kept = read_home(device).ok().flatten();
        kept.expect("joined")
    }

    /// The way there of the device of `credentials`.
    pub fn way(&self, credentials: HomeCredentials) -> impl Dial {
        Way {
            home: self.clone(),
            credentials,
        }
    }

    pub fn go_away(&self) {
        self.0.off.store(true, Ordering::SeqCst);
        for socket in lock(&self.0.open).drain(..) {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    pub fn come_back(&self) {
        self.0.off.store(false, Ordering::SeqCst);
    }

    pub fn cut(&self, cut: Cut) {
        *lock(&self.0.cut) = Some(cut);
    }

    /// Do this while the next change is on its way to Home.
    pub fn meanwhile(&self, then: impl FnOnce() + Send + 'static) {
        *lock(&self.0.meanwhile) = Some(Box::new(then));
    }

    pub fn changes(&self) -> Vec<String> {
        lock(&self.0.changes).clone()
    }

    /// All that was ever sent here, as text.
    pub fn heard(&self) -> String {
        String::from_utf8_lossy(&lock(&self.0.heard)).into_owned()
    }

    /// Keep every request for the board back from now on.
    pub fn hold_boards(&self) {
        *lock(&self.0.held) = Some(Vec::new());
    }

    pub fn held_boards(&self) -> usize {
        lock(&self.0.held).as_ref().map_or(0, Vec::len)
    }

    pub fn let_boards_go(&self) {
        for (mut there, request) in lock(&self.0.held).take().into_iter().flatten() {
            let _ = there.write_all(&request);
        }
    }

    /// Nothing gets through on the links that are open now, and none of them ends: so it is when a
    /// machine sleeps, or a network forgets a connection. A new one works.
    pub fn sleep_on_open_links(&self) {
        let links = self.0.links.load(Ordering::SeqCst);
        self.0.asleep.store(links, Ordering::SeqCst);
    }

    /// Refuse the next request for the board, as a Home does whose store is busy.
    pub fn refuse_a_board(&self) {
        self.0.refuses.fetch_add(1, Ordering::SeqCst);
    }

    /// How often a device came by its [`Self::way`].
    pub fn dialled(&self) -> usize {
        self.0.dialled.load(Ordering::SeqCst)
    }

    /// Go there as the device of `credentials`.
    pub(super) fn client(
        &self,
        credentials: &HomeCredentials,
        handler: impl Handler,
    ) -> Result<Client, Failure> {
        if self.0.off.load(Ordering::SeqCst) {
            return Err(Failure::Away("no route to host".into()));
        }
        self.0.dialled.fetch_add(1, Ordering::SeqCst);
        let open = |_: &Route| Ok(self.opened());
        Ok(Client::by(&route(), credentials, handler, open)?)
    }

    pub(super) fn opened(&self) -> Opened {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("listen");
        let here = TcpStream::connect(listener.local_addr().expect("address")).expect("connect");
        let (there, _) = listener.accept().expect("accept");
        let mut open = lock(&self.0.open);
        open.push(here.try_clone().expect("clone"));
        drop(open);
        let board = Arc::clone(&self.0.board);
        let answers = there.try_clone().expect("clone");
        thread::spawn(move || {
            let at = route().authority();
            let _: Result<(), HomeError> =
                serve(&board, streams(&there), at.as_deref(), (), |_| {});
        });
        let lost = Arc::new(AtomicBool::new(false));
        let reads = Reads {
            socket: here.try_clone().expect("clone"),
            lost: Arc::clone(&lost),
        };
        let writes = Writes {
            socket: here.try_clone().expect("clone"),
            answers,
            number: self.0.links.fetch_add(1, Ordering::SeqCst),
            lost,
            home: self.clone(),
        };
        let streams = Streams::new(reads, writes, move || {
            let _ = here.shutdown(Shutdown::Both);
        });
        Opened {
            streams,
            said: None,
            timeout: WAIT,
        }
    }
}

pub(super) fn route() -> Route {
    Route::Https(LinkUrl::parse(URL).expect("a link"))
}

fn streams(socket: &TcpStream) -> Streams {
    let [reads, writes, closes] = [(); 3].map(|()| socket.try_clone().expect("clone"));
    Streams::new(reads, writes, move || {
        let _ = closes.shutdown(Shutdown::Both);
    })
}

/// Loses what comes once the link was cut before an answer.
struct Reads {
    socket: TcpStream,
    lost: Arc<AtomicBool>,
}

impl Read for Reads {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.socket.read(buffer)?;
        if self.lost.load(Ordering::SeqCst) {
            let _ = self.socket.shutdown(Shutdown::Both);
            return Ok(0);
        }
        Ok(read)
    }
}

struct Writes {
    socket: TcpStream,
    /// Where Home writes its answers.
    answers: TcpStream,
    /// Which link it is, from 0.
    number: usize,
    lost: Arc<AtomicBool>,
    home: TestHome,
}

impl Write for Writes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.number < self.home.0.asleep.load(Ordering::SeqCst) {
            return Ok(bytes.len());
        }
        lock(&self.home.0.heard).extend_from_slice(bytes);
        let text = String::from_utf8_lossy(bytes);
        if text.contains("\"method\":\"change\"") {
            lock(&self.home.0.changes).push(text.to_string());
            let meanwhile = lock(&self.home.0.meanwhile).take();
            if let Some(then) = meanwhile {
                then();
            }
            match lock(&self.home.0.cut).take() {
                Some(Cut::BeforeTheSave) => {
                    let _ = self.socket.shutdown(Shutdown::Both);
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                Some(Cut::BeforeTheAnswer) => self.lost.store(true, Ordering::SeqCst),
                None => {}
            }
        }
        if text.contains("\"method\":\"board\"") {
            let refuses = &self.home.0.refuses;
            let refused = refuses.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            });
            if refused.is_ok() {
                self.refuse(&text)?;
                return Ok(bytes.len());
            }
            if let Some(held) = lock(&self.home.0.held).as_mut() {
                held.push((self.socket.try_clone()?, bytes.to_vec()));
                return Ok(bytes.len());
            }
        }
        self.socket.write_all(bytes)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

impl Writes {
    /// Answer `request` as a Home does that cannot read its store.
    fn refuse(&mut self, request: &str) -> io::Result<()> {
        let request: serde_json::Value = serde_json::from_str(request)?;
        let answer = serde_json::json!({
            "id": request["id"],
            "error": {"code": "store-error", "message": "the store is busy"},
        });
        self.answers.write_all(format!("{answer}\n").as_bytes())
    }
}

struct Way {
    home: TestHome,
    credentials: HomeCredentials,
}

impl Dial for Way {
    fn dial(&self, news: News) -> Result<Dialed, Failure> {
        Ok(Dialed(self.home.client(&self.credentials, news)?))
    }
}

/// A new directory of this process, under the temp directory.
pub fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tsk-{label}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("a directory");
    dir
}
