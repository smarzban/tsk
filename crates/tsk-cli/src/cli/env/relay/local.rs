//! The way from a `tsk` process to the `tsk env serve` on the same machine, open to this user
//! only: a Unix socket, or on Windows a loopback port with two secrets in a private file.
//!
//! One path stands for it. Whoever listens last has it: a server whose board went away without
//! a word may still be running when the next link opens.

use std::io;
use std::path::Path;

use crate::transport::Streams;

#[cfg(any(windows, test))]
mod tcp;
#[cfg(unix)]
mod unix;

#[cfg(windows)]
use tcp as platform;
#[cfg(unix)]
use unix as platform;

pub(crate) use platform::ENDPOINT_FILE;

/// Listens until dropped.
pub(super) struct Listener(platform::Listener);

/// Someone who connected, before they have shown that they may.
pub(super) struct Caller(platform::Caller);

impl Listener {
    pub(super) fn bind(state_dir: &Path) -> io::Result<Self> {
        platform::Listener::bind(state_dir).map(Self)
    }

    pub(super) fn accept(&self) -> io::Result<Caller> {
        self.0.accept().map(Caller)
    }

    /// Take the endpoint away, unless another server has it now.
    pub(super) fn withdraw(&self) {
        self.0.withdraw();
    }
}

impl Caller {
    /// May wait for the other side.
    pub(super) fn open(self) -> io::Result<Streams> {
        self.0.open()
    }
}

/// Connect to the server that `endpoint` stands for.
pub(super) fn connect(endpoint: &Path) -> io::Result<Streams> {
    platform::connect(endpoint)
}

/// A directory for one test. Short: a socket's path must fit in about 100 bytes.
#[cfg(test)]
pub(super) fn test_dir() -> std::path::PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("tsk-ipc-{}-{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    dir
}

/// `act` changes what is `there` in `dir`, and never while another server has the lock.
#[cfg(test)]
fn waits_for_the_lock<T: PartialEq + std::fmt::Debug>(
    dir: &Path,
    there: impl Fn() -> T,
    act: impl FnOnce() + Send,
) {
    std::thread::scope(|scope| {
        let before = there();
        let acting = crate::spool::with_endpoint_lock(dir, || {
            let acting = scope.spawn(act);
            std::thread::sleep(std::time::Duration::from_millis(200));
            assert_eq!(there(), before);
            assert!(!acting.is_finished());
            Ok(acting)
        });
        acting.expect("lock").join().expect("done");
        assert_ne!(there(), before);
    });
}
