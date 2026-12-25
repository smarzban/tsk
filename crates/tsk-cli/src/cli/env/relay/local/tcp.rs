//! A loopback port, for a system without Unix sockets. Any user of the machine can connect to
//! one, so each side first shows a secret from a file in the state directory: the caller that it
//! may read that directory, and the server that it wrote the file, not whoever got its port next.

use std::fs;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::agents::write_state_file;
use crate::spool::with_endpoint_lock;
use crate::transport::Streams;

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const ENDPOINT_FILE: &str = "relay.json";

/// How long either side has to show its secret.
const PATIENCE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Address {
    port: u16,
    /// What a caller shows.
    caller: Uuid,
    /// What the server answers with.
    server: Uuid,
}

pub(super) struct Listener {
    socket: TcpListener,
    endpoint: PathBuf,
    address: Address,
}

pub(super) struct Caller {
    stream: TcpStream,
    address: Address,
}

impl Listener {
    pub(super) fn bind(state_dir: &Path) -> io::Result<Self> {
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = Address {
            port: socket.local_addr()?.port(),
            caller: Uuid::new_v4(),
            server: Uuid::new_v4(),
        };
        let content = serde_json::to_string(&address)?;
        with_endpoint_lock(state_dir, || {
            write_state_file(state_dir, ENDPOINT_FILE, &content)
        })?;
        Ok(Self {
            socket,
            endpoint: state_dir.join(ENDPOINT_FILE),
            address,
        })
    }

    pub(super) fn accept(&self) -> io::Result<Caller> {
        let (stream, _) = self.socket.accept()?;
        Ok(Caller {
            stream,
            address: self.address.clone(),
        })
    }

    pub(super) fn withdraw(&self) {
        let ours = || read(&self.endpoint).is_ok_and(|now| now == self.address);
        let state_dir = self.endpoint.parent().filter(|_| ours());
        if let Some(state_dir) = state_dir {
            // Asked again under the lock: a server may be putting its own there right now.
            let _ = with_endpoint_lock(state_dir, || match ours() {
                true => fs::remove_file(&self.endpoint),
                false => Ok(()),
            });
        }
    }
}

impl Caller {
    pub(super) fn open(self) -> io::Result<Streams> {
        self.open_within(PATIENCE)
    }

    fn open_within(mut self, patience: Duration) -> io::Result<Streams> {
        let deadline = Instant::now() + patience;
        expect(&mut self.stream, self.address.caller, deadline)?;
        self.stream.write_all(self.address.server.as_bytes())?;
        streams(self.stream)
    }
}

pub(super) fn connect(endpoint: &Path) -> io::Result<Streams> {
    let address = read(endpoint)?;
    let deadline = Instant::now() + PATIENCE;
    let to = SocketAddr::from((Ipv4Addr::LOCALHOST, address.port));
    let mut stream = TcpStream::connect_timeout(&to, PATIENCE)?;
    stream.write_all(address.caller.as_bytes())?;
    expect(&mut stream, address.server, deadline)?;
    streams(stream)
}

fn read(endpoint: &Path) -> io::Result<Address> {
    Ok(serde_json::from_slice(&fs::read(endpoint)?)?)
}

/// Read the other side's secret until `deadline`, however slowly it comes.
fn expect(stream: &mut TcpStream, secret: Uuid, deadline: Instant) -> io::Result<()> {
    let mut shown = [0; 16];
    let mut read = 0;
    while read < shown.len() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        stream.set_read_timeout(Some(left))?;
        match stream.read(&mut shown[read..]) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(more) => read += more,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    // Every byte is looked at, so the time taken says nothing about where it differs.
    let differs = shown.iter().zip(secret.as_bytes());
    if differs.fold(0, |differs, (a, b)| differs | (a ^ b)) != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the other side does not know the secret",
        ));
    }
    stream.set_read_timeout(None)
}

fn streams(stream: TcpStream) -> io::Result<Streams> {
    stream.set_nodelay(true)?;
    let (reader, closer) = (stream.try_clone()?, stream.try_clone()?);
    Ok(Streams::new(reader, stream, move || {
        let _ = closer.shutdown(Shutdown::Both);
    }))
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    #[test]
    fn both_sides_show_a_secret_first() {
        let dir = super::super::test_dir();
        let endpoint = dir.join(ENDPOINT_FILE);
        assert!(connect(&endpoint).is_err());
        let listener = Listener::bind(&dir).expect("bind");
        thread::scope(|scope| {
            let caller = scope.spawn(|| connect(&endpoint).is_ok());
            assert!(listener.accept().expect("caller").open().is_ok());
            assert!(caller.join().expect("caller"));
        });

        // Another user, who can reach the port and not read the file.
        let to = (Ipv4Addr::LOCALHOST, listener.address.port);
        let mut stranger = TcpStream::connect(to).expect("connect");
        stranger.write_all(&[7; 16]).expect("write");
        let refused = listener.accept().expect("caller").open().err();
        let refused = refused.expect("refused").kind();
        assert_eq!(refused, io::ErrorKind::PermissionDenied);

        // Another program that got the port of a server that crashed.
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let stale = Address {
            port: port.local_addr().expect("address").port(),
            ..listener.address.clone()
        };
        let content = serde_json::to_string(&stale).expect("json");
        fs::write(&endpoint, content).expect("write");
        // It may say anything, also what it was just told.
        for echo in [false, true] {
            thread::scope(|scope| {
                let caller = scope.spawn(|| connect(&endpoint).err().map(|error| error.kind()));
                let (mut stream, _) = port.accept().expect("caller");
                let mut shown = [0; 16];
                stream.read_exact(&mut shown).expect("read");
                let answer = if echo { shown } else { [7; 16] };
                stream.write_all(&answer).expect("write");
                let refused = caller.join().expect("caller");
                assert_eq!(refused, Some(io::ErrorKind::PermissionDenied), "{echo}");
            });
        }

        listener.withdraw();
        assert!(endpoint.exists(), "another server has it now");
        Listener::bind(&dir).expect("bind").withdraw();
        assert!(!endpoint.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// One byte at a time, each in good time.
    #[test]
    fn a_caller_has_so_long_in_all_to_show_the_secret() {
        let dir = super::super::test_dir();
        let listener = Listener::bind(&dir).expect("bind");
        let to = (Ipv4Addr::LOCALHOST, listener.address.port);
        let mut slow = TcpStream::connect(to).expect("connect");
        let caller = listener.accept().expect("caller");
        let secret = listener.address.caller;
        thread::scope(|scope| {
            scope.spawn(move || {
                for byte in secret.as_bytes() {
                    thread::sleep(Duration::from_millis(50));
                    if slow.write_all(&[*byte]).is_err() {
                        return;
                    }
                }
            });
            // Sixteen of those take twice as long.
            let refused = caller.open_within(Duration::from_millis(400)).err();
            let refused = refused.expect("refused").kind();
            let late = [io::ErrorKind::TimedOut, io::ErrorKind::WouldBlock];
            assert!(late.contains(&refused), "{refused:?}");
        });
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_server_at_a_time_puts_its_endpoint_there_or_takes_it_away() {
        let dir = super::super::test_dir();
        let listener = Listener::bind(&dir).expect("bind");
        super::super::waits_for_the_lock(
            &dir,
            || read(&listener.endpoint).ok(),
            || drop(Listener::bind(&dir).expect("bind")),
        );
        let second = Listener::bind(&dir).expect("bind");
        super::super::waits_for_the_lock(
            &dir,
            || read(&second.endpoint).ok(),
            || second.withdraw(),
        );
        assert!(!second.endpoint.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
