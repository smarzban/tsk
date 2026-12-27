//! The server's side: loopback only, and wary of everything until a link is made.

use std::io::{self, Cursor, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use super::head::{Head, HeadError};
use super::{Socket, Until, LINK_PATH, LINK_PROTOCOL};
use crate::connection::Streams;

/// How long a caller has for its whole request.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// The most callers that have not yet proven who they are, all together.
pub const MAX_PENDING: usize = 32;

/// How long a refused caller has to take the refusal, and how much more it may send meanwhile.
const REFUSAL_GRACE: Duration = Duration::from_secs(1);
const REFUSAL_DRAIN: u64 = 64 * 1024;

/// How long accepting rests after it failed, as it does while the process has no file left.
const ACCEPT_REST: Duration = Duration::from_millis(100);

/// Waits on loopback for links that a proxy on this machine passes on.
pub struct Listener {
    socket: TcpListener,
    /// The `Host` values that are this server, port included when it is not the scheme's own.
    hosts: Vec<String>,
    limits: Limits,
    stopped: Arc<AtomicBool>,
}

/// Ends a [`Listener`] from another thread.
#[derive(Clone)]
pub struct Stopper {
    stopped: Arc<AtomicBool>,
    address: SocketAddr,
}

impl Stopper {
    /// Take no more links. Those that were given away already are for whoever has them to end.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        // Accepting has no other end than someone who comes.
        let _ = TcpStream::connect_timeout(&self.address, REFUSAL_GRACE);
    }
}

/// [`HANDSHAKE_TIMEOUT`] and [`MAX_PENDING`], but for tests.
#[derive(Clone, Copy)]
pub(super) struct Limits {
    pub(super) handshake: Duration,
    pub(super) pending: usize,
}

/// A caller that asked for a link properly. Who it is, only its messages can tell.
pub struct Arrival {
    pub streams: Streams,
    /// Its place among the callers that have proven nothing.
    pub slot: Slot,
}

/// One of the [`MAX_PENDING`] places. Hold it until the caller proved who it is.
pub struct Slot(Arc<AtomicUsize>);

impl Slot {
    fn take(taken: &Arc<AtomicUsize>, most: usize) -> Option<Self> {
        let more = |now| (now < most).then_some(now + 1);
        taken
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, more)
            .ok()
            .map(|_| Self(Arc::clone(taken)))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Listener {
    /// Listen on `port` of 127.0.0.1 (0 picks one) for requests to one of `hosts`.
    pub fn bind(port: u16, hosts: impl IntoIterator<Item = String>) -> io::Result<Self> {
        let limits = Limits {
            handshake: HANDSHAKE_TIMEOUT,
            pending: MAX_PENDING,
        };
        Self::bind_with(port, hosts, limits)
    }

    pub(super) fn bind_with(
        port: u16,
        hosts: impl IntoIterator<Item = String>,
        limits: Limits,
    ) -> io::Result<Self> {
        Ok(Self {
            socket: TcpListener::bind((Ipv4Addr::LOCALHOST, port))?,
            hosts: hosts.into_iter().collect(),
            limits,
            stopped: Arc::default(),
        })
    }

    pub fn stopper(&self) -> io::Result<Stopper> {
        Ok(Stopper {
            stopped: Arc::clone(&self.stopped),
            address: self.local_addr()?,
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    /// Give every link to `arrived`, each on a thread of its own, until a [`Stopper`] ends it.
    pub fn run(self, arrived: impl Fn(Arrival) + Send + Sync + 'static) {
        let taken = Arc::new(AtomicUsize::new(0));
        let shared = Arc::new((self.hosts, arrived, Arc::clone(&self.stopped)));
        loop {
            let accepted = self.socket.accept();
            if self.stopped.load(Ordering::SeqCst) {
                return;
            }
            let Ok((socket, _)) = accepted else {
                thread::sleep(ACCEPT_REST);
                continue;
            };
            let Some(slot) = Slot::take(&taken, self.limits.pending) else {
                // Not waited for: this thread is everyone's.
                let _ = socket.set_nonblocking(true);
                let _ = (&socket).write(refusal(503).as_bytes());
                continue;
            };
            let shared = Arc::clone(&shared);
            let deadline = Instant::now() + self.limits.handshake;
            // Without a thread the caller is hung up on.
            let _ = thread::Builder::new()
                .name("tsk-link-accept".into())
                .spawn(move || {
                    let (hosts, arrived, stopped) = &*shared;
                    if let Ok(Some(streams)) = answer(socket, hosts, deadline) {
                        if stopped.load(Ordering::SeqCst) {
                            return (streams.close)();
                        }
                        arrived(Arrival { streams, slot });
                    }
                });
        }
    }
}

/// Answer one request. `None` when it was refused.
fn answer(socket: TcpStream, hosts: &[String], deadline: Instant) -> io::Result<Option<Streams>> {
    let mut until = Until {
        socket: &socket,
        deadline,
    };
    let checked = match Head::read(&mut until) {
        Ok((head, rest)) => check(&head, hosts).map(|()| rest),
        Err(HeadError::TooLong) => Err(431),
        Err(HeadError::Malformed) => Err(400),
        Err(HeadError::Io(error)) => return Err(error),
    };
    let rest = match checked {
        Ok(rest) => rest,
        Err(status) => {
            until.deadline = Instant::now() + REFUSAL_GRACE;
            until.write_all(refusal(status).as_bytes())?;
            socket.shutdown(Shutdown::Write)?;
            // Closing on something unread would take the refusal back.
            io::copy(&mut until.take(REFUSAL_DRAIN), &mut io::sink())?;
            return Ok(None);
        }
    };
    let accepted = format!(
        "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: {LINK_PROTOCOL}\r\n\r\n"
    );
    until.write_all(accepted.as_bytes())?;
    until.lift()?;
    socket.set_nodelay(true)?;
    let socket = Socket::new(socket);
    Ok(Some(Streams::new(
        Cursor::new(rest).chain(socket.clone()),
        socket.clone(),
        move || socket.end(),
    )))
}

/// Whether a request may have a link, or the status that refuses it.
fn check(head: &Head, hosts: &[String]) -> Result<(), u16> {
    // From the open internet, through Tailscale Funnel.
    if head.has("tailscale-funnel-request") {
        return Err(403);
    }
    // From a page in a browser. tsk never sends one.
    if head.has("origin") {
        return Err(403);
    }
    // A name that someone else pointed at this machine.
    let ours = |host: &str| hosts.iter().any(|ours| ours.eq_ignore_ascii_case(host));
    if !head.only("host").is_some_and(ours) {
        return Err(421);
    }
    if head.has("content-length") || head.has("transfer-encoding") {
        return Err(400);
    }
    let mut asked = head.start.split(' ');
    let (method, path, version) = (asked.next(), asked.next(), asked.next());
    if version != Some("HTTP/1.1") || asked.next().is_some() {
        return Err(400);
    }
    if path != Some(LINK_PATH) {
        return Err(404);
    }
    if method != Some("GET") {
        return Err(405);
    }
    if !head.upgrades_to(LINK_PROTOCOL) {
        return Err(426);
    }
    Ok(())
}

fn refusal(status: u16) -> String {
    let (reason, header) = match status {
        400 => ("Bad Request", ""),
        403 => ("Forbidden", ""),
        404 => ("Not Found", ""),
        405 => ("Method Not Allowed", "Allow: GET\r\n"),
        421 => ("Misdirected Request", ""),
        426 => ("Upgrade Required", "Upgrade: tsk-link\r\n"),
        431 => ("Request Header Fields Too Large", ""),
        _ => ("Service Unavailable", ""),
    };
    let connection = if status == 426 {
        "Upgrade, close"
    } else {
        "close"
    };
    format!("HTTP/1.1 {status} {reason}\r\n{header}Connection: {connection}\r\nContent-Length: 0\r\n\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listener_has_the_limits_that_are_documented() {
        let listener = Listener::bind(0, []).expect("bind");
        assert_eq!(listener.limits.handshake, HANDSHAKE_TIMEOUT);
        assert_eq!(listener.limits.pending, MAX_PENDING);
    }
}
