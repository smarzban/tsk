//! A connection over HTTPS: the client asks for `GET /v1/link` with `Upgrade: tsk-link`, and
//! after the `101` both sides speak the framed messages of [`crate::connection`] on the stream.
//!
//! The server listens on loopback without TLS. What faces the network in front of it, such as
//! `tailscale serve`, ends TLS and passes the upgraded stream through.

mod dial;
#[cfg(any(test, feature = "test-support"))]
mod front;
mod head;
mod listen;
mod tls;

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(any(test, feature = "test-support"))]
pub use front::{trusting_fronts, HttpsFront};

pub use dial::{race, reach, DialError, LinkUrl, Race, Reached};
pub use listen::{Arrival, Listener, Slot, Stopper, HANDSHAKE_TIMEOUT, MAX_PENDING};
pub use tls::Tls;

/// What the link is asked for at.
const LINK_PATH: &str = "/v1/link";

/// The protocol the connection changes to.
const LINK_PROTOCOL: &str = "tsk-link";

/// A socket until a moment: however little the other side sends at a time, all of it together
/// may take no longer.
struct Until<'a> {
    socket: &'a TcpStream,
    deadline: Instant,
}

impl Until<'_> {
    fn left(&self) -> io::Result<Duration> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(left)
    }

    /// Let the socket wait for as long as it takes again. Every clone of it shares its timeouts.
    fn lift(self) -> io::Result<()> {
        self.socket.set_read_timeout(None)?;
        self.socket.set_write_timeout(None)
    }
}

/// Unix says `WouldBlock` for a socket timeout, Windows `TimedOut`.
fn timed_out(error: io::Error) -> io::Error {
    match error.kind() {
        io::ErrorKind::WouldBlock => io::ErrorKind::TimedOut.into(),
        _ => error,
    }
}

impl Read for Until<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.socket.set_read_timeout(Some(self.left()?))?;
        self.socket.read(buf).map_err(timed_out)
    }
}

impl Write for Until<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.socket.set_write_timeout(Some(self.left()?))?;
        self.socket.write(buf).map_err(timed_out)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

/// One socket for both directions and for whoever ends them. All hold the same handle.
#[derive(Clone)]
struct Socket(Arc<TcpStream>);

impl Socket {
    fn new(socket: TcpStream) -> Self {
        Self(Arc::new(socket))
    }

    /// End it for every thread that reads or writes, those that wait right now included.
    fn end(&self) {
        // First, so that no later call can begin to wait.
        let _ = self.0.shutdown(Shutdown::Both);
        #[cfg(windows)]
        cancel_waiting(&self.0);
    }
}

impl Read for Socket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (&*self.0).read(buf)
    }
}

impl Write for Socket {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&*self.0).write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&*self.0).flush()
    }
}

impl crate::Streams {
    /// A connected socket.
    pub fn tcp(socket: TcpStream) -> Self {
        let _ = socket.set_nodelay(true);
        let socket = Socket::new(socket);
        let closer = socket.clone();
        Self::new(socket.clone(), socket, move || closer.end())
    }
}

/// Winsock's `shutdown` refuses later calls, but leaves one that waits already waiting.
#[cfg(windows)]
fn cancel_waiting(socket: &TcpStream) {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::System::IO::CancelIoEx;

    // SAFETY: the handle stays open while `socket` is borrowed. Without an OVERLAPPED this is
    // for every call on it, and only makes them return.
    unsafe { CancelIoEx(socket.as_raw_socket() as _, std::ptr::null()) };
}

#[cfg(test)]
mod tests;
