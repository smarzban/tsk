//! A Unix socket only its owner can open.

use std::fs;
use std::io;
use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use crate::spool::with_endpoint_lock;
use crate::transport::Streams;

pub(crate) const ENDPOINT_FILE: &str = "relay.sock";

/// The longest path a socket address holds everywhere: 104 bytes with its end on macOS.
const PATH_MAX: usize = 103;

pub(super) struct Listener {
    socket: UnixListener,
    endpoint: PathBuf,
    /// The endpoint as this listener made it.
    made: (u64, u64),
    /// The directory of a socket that did not fit beside the store.
    elsewhere: Option<PathBuf>,
}

pub(super) struct Caller(UnixStream);

impl Listener {
    pub(super) fn bind(state_dir: &Path) -> io::Result<Self> {
        with_endpoint_lock(state_dir, || Self::publish(state_dir))
    }

    /// For the holder of the endpoint's lock.
    fn publish(state_dir: &Path) -> io::Result<Self> {
        let endpoint = state_dir.join(ENDPOINT_FILE);
        // Made under a name of its own, private before it can be found, then moved over whatever
        // was there: a dead server's socket, or one that lost its board.
        let own = state_dir.join(format!("relay.{}", std::process::id()));
        let _ = fs::remove_file(&own);
        let fits = |path: &Path| path.as_os_str().len() <= PATH_MAX;
        let (socket, elsewhere) = if fits(&own) && fits(&endpoint) {
            let socket = UnixListener::bind(&own)?;
            fs::set_permissions(&own, fs::Permissions::from_mode(0o600))?;
            (socket, None)
        } else {
            let random = uuid::Uuid::new_v4().simple().to_string();
            let dir = std::env::temp_dir().join(format!("tsk-relay-{}", &random[..12]));
            fs::DirBuilder::new().mode(0o700).create(&dir)?;
            let path = dir.join("sock");
            let socket = UnixListener::bind(&path)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
            symlink(&path, &own)?;
            (socket, Some(dir))
        };
        fs::rename(&own, &endpoint)?;
        Ok(Self {
            socket,
            made: identity(&endpoint)?,
            endpoint,
            elsewhere,
        })
    }

    pub(super) fn accept(&self) -> io::Result<Caller> {
        self.socket.accept().map(|(stream, _)| Caller(stream))
    }

    pub(super) fn withdraw(&self) {
        let ours = || identity(&self.endpoint).is_ok_and(|now| now == self.made);
        let state_dir = self.endpoint.parent().filter(|_| ours());
        if let Some(state_dir) = state_dir {
            // Asked again under the lock: a server may be putting its own there right now.
            let _ = with_endpoint_lock(state_dir, || match ours() {
                true => fs::remove_file(&self.endpoint),
                false => Ok(()),
            });
        }
        if let Some(dir) = &self.elsewhere {
            let _ = fs::remove_file(dir.join("sock"));
            let _ = fs::remove_dir(dir);
        }
    }
}

fn identity(path: &Path) -> io::Result<(u64, u64)> {
    fs::symlink_metadata(path).map(|metadata| (metadata.dev(), metadata.ino()))
}

impl Caller {
    pub(super) fn open(self) -> io::Result<Streams> {
        Streams::unix(self.0)
    }
}

pub(super) fn connect(endpoint: &Path) -> io::Result<Streams> {
    let target = fs::read_link(endpoint);
    let socket = UnixStream::connect(target.as_deref().unwrap_or(endpoint))?;
    Streams::unix(socket)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_socket_is_the_owners_and_the_last_listener_has_it() {
        let dir = super::super::test_dir();
        let endpoint = dir.join(ENDPOINT_FILE);
        assert!(connect(&endpoint).is_err());
        let first = Listener::bind(&dir).expect("bind");
        let mode = |path: &Path| fs::metadata(path).expect("file").permissions().mode() & 0o777;
        assert_eq!((mode(&endpoint), mode(&dir)), (0o600, 0o700));
        assert!(connect(&endpoint).is_ok());

        let second = Listener::bind(&dir).expect("take over");
        first.withdraw();
        assert!(connect(&endpoint).is_ok(), "the first took only its own");
        second.accept().expect("the second one is asked");
        // As after a crash: the file stays and nobody listens.
        drop(second);
        assert!(endpoint.exists() && connect(&endpoint).is_err());
        let third = Listener::bind(&dir).expect("over a dead one");
        assert!(connect(&endpoint).is_ok());
        third.withdraw();
        let left = fs::read_dir(&dir).expect("dir");
        let left: Vec<_> = left
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(left, ["relay.lock"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_server_at_a_time_puts_its_endpoint_there_or_takes_it_away() {
        let dir = super::super::test_dir();
        let endpoint = dir.join(ENDPOINT_FILE);
        let there = || identity(&endpoint).ok();
        let _first = Listener::bind(&dir).expect("bind");
        super::super::waits_for_the_lock(&dir, there, || {
            drop(Listener::bind(&dir).expect("bind"));
        });
        let second = Listener::bind(&dir).expect("bind");
        super::super::waits_for_the_lock(&dir, there, || second.withdraw());
        assert_eq!(there(), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_state_directory_too_deep_for_a_socket_still_has_one() {
        let dir = super::super::test_dir();
        let deep = dir.join("d".repeat(PATH_MAX));
        let listener = Listener::bind(&deep).expect("bind");
        let endpoint = deep.join(ENDPOINT_FILE);
        assert!(connect(&endpoint).is_ok());
        let elsewhere = listener.elsewhere.clone().expect("elsewhere");
        let mode = fs::metadata(&elsewhere).expect("dir").permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        listener.withdraw();
        assert!(!elsewhere.exists() && fs::symlink_metadata(&endpoint).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
