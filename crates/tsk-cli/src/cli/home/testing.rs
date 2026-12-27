//! A Home and the way of a device to it in one process, for tests: the real server and the real
//! client, with a loopback socket between them that a test can cut.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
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
use crate::transport::{LinkUrl, Streams};

const WAIT: Duration = Duration::from_secs(20);
const URL: &str = "https://home.example.ts.net:18443";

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
    /// Every request for a change that left the device, as it was written.
    changes: Mutex<Vec<String>>,
}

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
            changes: Mutex::default(),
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

    pub fn changes(&self) -> Vec<String> {
        lock(&self.0.changes).clone()
    }

    fn opened(&self) -> Opened {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("listen");
        let here = TcpStream::connect(listener.local_addr().expect("address")).expect("connect");
        let (there, _) = listener.accept().expect("accept");
        let mut open = lock(&self.0.open);
        open.push(here.try_clone().expect("clone"));
        drop(open);
        let board = Arc::clone(&self.0.board);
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

fn route() -> Route {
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
    lost: Arc<AtomicBool>,
    home: TestHome,
}

impl Write for Writes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let text = String::from_utf8_lossy(bytes);
        if text.contains("\"method\":\"change\"") {
            lock(&self.home.0.changes).push(text.into_owned());
            match lock(&self.home.0.cut).take() {
                Some(Cut::BeforeTheSave) => {
                    let _ = self.socket.shutdown(Shutdown::Both);
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                Some(Cut::BeforeTheAnswer) => self.lost.store(true, Ordering::SeqCst),
                None => {}
            }
        }
        self.socket.write_all(bytes)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

struct Way {
    home: TestHome,
    credentials: HomeCredentials,
}

impl Dial for Way {
    fn dial(&self, news: News) -> Result<Dialed, Failure> {
        if self.home.0.off.load(Ordering::SeqCst) {
            return Err(Failure::Away("no route to host".into()));
        }
        let open = |_: &Route| Ok(self.home.opened());
        let client = Client::by(&route(), &self.credentials, news, open)?;
        Ok(Dialed(client))
    }
}

/// A new directory of this process, under the temp directory.
pub fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tsk-{label}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("a directory");
    dir
}
