//! A loopback port, for a system without Unix sockets. Any user of the machine can connect to
//! one, so each side first shows a secret from a file in the state directory: the caller that it
//! may read that directory, and the server that it wrote the file, not whoever got its port next.

use std::fs;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::agents::write_state_file;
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
        write_state_file(state_dir, ENDPOINT_FILE, &serde_json::to_string(&address)?)?;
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
        if read(&self.endpoint).is_ok_and(|now| now == self.address) {
            let _ = fs::remove_file(&self.endpoint);
        }
    }
}

impl Caller {
    pub(super) fn open(mut self) -> io::Result<Streams> {
        expect(&mut self.stream, self.address.caller)?;
        self.stream.write_all(self.address.server.as_bytes())?;
        streams(self.stream)
    }
}

pub(super) fn connect(endpoint: &Path) -> io::Result<Streams> {
    let address = read(endpoint)?;
    let to = SocketAddr::from((Ipv4Addr::LOCALHOST, address.port));
    let mut stream = TcpStream::connect_timeout(&to, PATIENCE)?;
    stream.write_all(address.caller.as_bytes())?;
    expect(&mut stream, address.server)?;
    streams(stream)
}

fn read(endpoint: &Path) -> io::Result<Address> {
    Ok(serde_json::from_slice(&fs::read(endpoint)?)?)
}

fn expect(stream: &mut TcpStream, secret: Uuid) -> io::Result<()> {
    stream.set_read_timeout(Some(PATIENCE))?;
    let mut shown = [0; 16];
    stream.read_exact(&mut shown)?;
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
        thread::scope(|scope| {
            let caller = scope.spawn(|| connect(&endpoint).is_ok());
            let (mut stream, _) = port.accept().expect("caller");
            stream.write_all(&[7; 16]).expect("write");
            assert!(!caller.join().expect("caller"));
        });

        listener.withdraw();
        assert!(endpoint.exists(), "another server has it now");
        Listener::bind(&dir).expect("bind").withdraw();
        assert!(!endpoint.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
