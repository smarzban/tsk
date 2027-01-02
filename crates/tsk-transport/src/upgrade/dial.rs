//! The client's side: from a URL to the two directions of an upgraded stream.
//!
//! Getting there ([`reach`], [`race`]) has a short time of its own. Nothing is said on a socket
//! before [`Reached::upgrade`], which has another: a slow answer is not taken for a Home that is
//! out of reach.

use std::collections::BTreeMap;
use std::io::{self, Cursor, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use rustls::pki_types::{DnsName, ServerName};
use rustls::ClientConnection;

use super::head::{Head, HeadError};
use super::tls::{split, Tls};
use super::{Until, LINK_PATH, LINK_PROTOCOL};
use crate::connection::Streams;

const HTTPS: &str = "https://";
const HTTPS_PORT: u16 = 443;

/// How long one address of a name has before the next is tried beside it (RFC 8305).
const NEXT_ADDRESS: Duration = Duration::from_millis(250);

/// The same for one URL of several.
const NEXT_URL: Duration = Duration::from_millis(250);

/// Where a board is served: `https://`, a name, and a port when it is not 443.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkUrl {
    host: DnsName<'static>,
    port: u16,
}

impl LinkUrl {
    pub fn parse(url: &str) -> Result<Self, DialError> {
        let bad = |reason| Err(DialError::BadUrl(reason));
        let scheme = url.get(..HTTPS.len());
        if !scheme.is_some_and(|scheme| scheme.eq_ignore_ascii_case(HTTPS)) {
            return bad("it must start with https://");
        }
        let rest = &url[HTTPS.len()..];
        let authority = rest.strip_suffix('/').unwrap_or(rest);
        if authority.contains(['/', '?', '#', '@', '\\']) {
            return bad("it may hold only a name and a port");
        }
        let (host, port) = match authority.split_once(':') {
            None => (authority, HTTPS_PORT),
            Some((host, port)) => {
                let digits = port.bytes().all(|byte| byte.is_ascii_digit());
                match port.parse() {
                    Ok(port @ 1..) if digits => (host, port),
                    _ => return bad("its port is not a number from 1 to 65535"),
                }
            }
        };
        match ServerName::try_from(host.to_ascii_lowercase()) {
            Ok(ServerName::DnsName(host)) => Ok(Self { host, port }),
            _ => bad("it needs the name the certificate is for"),
        }
    }

    /// As the `Host` header has it: the name, and the port when it is not 443.
    pub fn authority(&self) -> String {
        match self.port {
            HTTPS_PORT => self.host.as_ref().to_string(),
            port => format!("{}:{port}", self.host.as_ref()),
        }
    }
}

impl std::fmt::Display for LinkUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{HTTPS}{}", self.authority())
    }
}

/// Why no upgraded stream was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialError {
    BadUrl(&'static str),
    /// This machine's CPU lacks the instructions the cryptography is written in.
    UnsupportedCpu,
    /// No connection, or it ended early.
    Unreachable(String),
    /// The other side did not prove to be the server the URL names.
    Tls(String),
    TimedOut(Duration),
    /// The server points elsewhere. Never followed.
    Redirected(u16),
    /// Any other status than the upgrade.
    Refused(u16),
    /// What answered does not speak HTTP/1.1, or upgraded to something else.
    NotTsk,
}

impl std::fmt::Display for DialError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadUrl(reason) => write!(f, "not an address of a board: {reason}"),
            Self::UnsupportedCpu => {
                write!(
                    f,
                    "this CPU lacks the AES and vector instructions tsk needs for https"
                )
            }
            Self::Unreachable(reason) => write!(f, "could not connect: {reason}"),
            Self::Tls(reason) => write!(f, "could not connect securely: {reason}"),
            Self::TimedOut(after) => write!(f, "no answer within {} seconds", after.as_secs()),
            Self::Redirected(status) => {
                write!(f, "the server points to another address (status {status}), which tsk does not follow")
            }
            Self::Refused(status) => write!(f, "the server refused the link with status {status}"),
            Self::NotTsk => write!(f, "something other than tsk answered"),
        }
    }
}

impl std::error::Error for DialError {}

/// A connection to the host of a URL, on which nothing was said yet.
pub struct Reached {
    url: LinkUrl,
    socket: TcpStream,
}

/// Connect to `url` within `timeout`, finding its addresses included. Goes straight to the host it
/// names: no proxy setting is looked at.
pub fn reach(url: &LinkUrl, timeout: Duration) -> Result<Reached, DialError> {
    reach_until(url, Instant::now() + timeout).map_err(|error| failed(error, timeout))
}

fn reach_until(url: &LinkUrl, deadline: Instant) -> io::Result<Reached> {
    let socket = connect(url, deadline)?;
    Ok(Reached {
        url: url.clone(),
        socket,
    })
}

/// Connect to every one of `urls` within `timeout`, all of them together. They start in their
/// order, a moment apart, or as soon as one before them failed.
pub fn race(urls: &[LinkUrl], timeout: Duration) -> Race<Reached> {
    race_by(urls, timeout, NEXT_URL, reach_until)
}

/// How long each of `count` has before the next starts beside it: `usual`, and never so long that
/// the last one would start in the second half of `time`.
fn apart(usual: Duration, time: Duration, count: usize) -> Duration {
    usual.min(time / (2 * count.max(1) as u32))
}

/// Anchored stagger clock shared by [`race_by`] and [`connect_first`].
///
/// Each next start is scheduled relative to the anchored slot rather than `Instant::now()`,
/// so timer-coalescing or scheduler jitter on a loaded machine cannot accumulate across many
/// attempts and push the final attempt past `deadline`. A fast failure pulls the anchor back
/// to `now` so the attempt started in its place still gets a full `apart` head start.
struct Stagger {
    deadline: Instant,
    apart: Duration,
    next: Instant,
}

impl Stagger {
    fn new(started: Instant, deadline: Instant, apart: Duration) -> Self {
        Self {
            deadline,
            apart,
            next: started,
        }
    }

    fn next_until(&mut self, more_waiting: bool) -> Instant {
        if !more_waiting {
            return self.deadline;
        }
        self.next = self.deadline.min(self.next + self.apart);
        self.next
    }

    fn advance_on_failure(&mut self, now: Instant) {
        self.next = self.next.min(now);
    }
}

/// What the thread that starts the connections of a [`race`] hears.
enum Event<T> {
    Came(usize, Result<T, DialError>),
    /// Whoever wanted one has it.
    Over,
}

pub(super) fn race_by<T: Send + 'static>(
    urls: &[LinkUrl],
    timeout: Duration,
    usually_apart: Duration,
    connect: impl Fn(&LinkUrl, Instant) -> io::Result<T> + Clone + Send + 'static,
) -> Race<T> {
    race_by_with(
        urls,
        timeout,
        usually_apart,
        connect,
        Receiver::recv_timeout,
    )
}

fn race_by_with<T: Send + 'static>(
    urls: &[LinkUrl],
    timeout: Duration,
    usually_apart: Duration,
    connect: impl Fn(&LinkUrl, Instant) -> io::Result<T> + Clone + Send + 'static,
    recv: impl Fn(&Receiver<Event<T>>, Duration) -> Result<Event<T>, std::sync::mpsc::RecvTimeoutError>
        + Send
        + 'static,
) -> Race<T> {
    let started = Instant::now();
    let deadline = started + timeout;
    let apart = apart(usually_apart, timeout, urls.len());
    let (send, came) = channel();
    let (tell, events) = channel();
    let (own, count, reports) = (urls.to_vec(), urls.len(), tell.clone());
    let start_all = move || {
        let mut waiting = own.into_iter().enumerate();
        let mut trying = 0;
        let mut stagger = Stagger::new(started, deadline, apart);
        loop {
            let next = waiting.next();
            let until = match &next {
                Some(_) => stagger.next_until(waiting.len() > 0),
                None if trying == 0 => return,
                None => deadline,
            };
            if let Some((at, url)) = next {
                let (report, connect) = (reports.clone(), connect.clone());
                let run = move || {
                    let reached = connect(&url, deadline).map_err(|error| failed(error, timeout));
                    let _ = report.send(Event::Came(at, reached));
                };
                trying += 1;
                let thread = thread::Builder::new().name("tsk-link-connect".into());
                if let Err(error) = thread.spawn(run) {
                    let failed = Err(DialError::Unreachable(error.to_string()));
                    let _ = reports.send(Event::Came(at, failed));
                }
            }
            loop {
                match recv(&events, until.saturating_duration_since(Instant::now())) {
                    Ok(Event::Came(at, reached)) => {
                        trying -= 1;
                        let failed = reached.is_err();
                        if send.send((at, reached)).is_err() {
                            return;
                        }
                        if failed {
                            stagger.advance_on_failure(Instant::now());
                            break;
                        }
                    }
                    Ok(Event::Over) => return,
                    Err(_) if Instant::now() >= deadline => return,
                    Err(_) => break,
                }
            }
        }
    };
    let starter = thread::Builder::new().name("tsk-link-race".into());
    // Without it nothing comes, which reads as nobody there.
    let _starter = starter.spawn(start_all).ok();
    Race {
        came,
        early: BTreeMap::new(),
        next: 0,
        count,
        deadline,
        timeout,
        tell,
        #[cfg(test)]
        starter: _starter,
    }
}

/// What comes of each URL of a [`race`], in their order: a later one is only told of once every
/// one before it failed, or the time is up. Whoever drops it has what they wanted: those that did
/// not start yet never do, and the others are closed.
pub struct Race<T> {
    came: Receiver<(usize, Result<T, DialError>)>,
    /// What came before its turn.
    early: BTreeMap<usize, Result<T, DialError>>,
    next: usize,
    count: usize,
    deadline: Instant,
    timeout: Duration,
    tell: Sender<Event<T>>,
    #[cfg(test)]
    starter: Option<thread::JoinHandle<()>>,
}

impl<T> Iterator for Race<T> {
    type Item = (usize, Result<T, DialError>);

    fn next(&mut self) -> Option<Self::Item> {
        let at = self.next;
        if at == self.count {
            return None;
        }
        self.next += 1;
        loop {
            if let Some(reached) = self.early.remove(&at) {
                return Some((at, reached));
            }
            let left = self.deadline.saturating_duration_since(Instant::now());
            match self.came.recv_timeout(left) {
                Ok((other, reached)) => self.early.insert(other, reached),
                Err(_) => return Some((at, Err(DialError::TimedOut(self.timeout)))),
            };
        }
    }
}

impl<T> Drop for Race<T> {
    fn drop(&mut self) {
        let _ = self.tell.send(Event::Over);
    }
}

#[cfg(test)]
impl<T> Race<T> {
    /// Drop it, and wait until nothing more can start.
    pub(super) fn end(mut self) {
        let starter = self.starter.take();
        drop(self);
        starter.expect("a thread").join().expect("ends");
    }
}

fn failed(error: io::Error, timeout: Duration) -> DialError {
    match error.kind() {
        io::ErrorKind::TimedOut => DialError::TimedOut(timeout),
        // rustls puts its own reason inside.
        io::ErrorKind::InvalidData => DialError::Tls(error.to_string()),
        _ => DialError::Unreachable(error.to_string()),
    }
}

impl Reached {
    /// Prove who is there and upgrade, within `timeout`. No redirect is followed.
    pub fn upgrade(self, tls: &Tls, timeout: Duration) -> Result<Streams, DialError> {
        let Self { url, socket } = self;
        let failed = |error| failed(error, timeout);
        socket.set_nodelay(true).map_err(failed)?;
        let server = ServerName::DnsName(url.host.clone());
        let mut session = ClientConnection::new(Arc::clone(&tls.0), server)
            .map_err(|error| DialError::Tls(error.to_string()))?;
        let mut until = Until {
            socket: &socket,
            deadline: Instant::now() + timeout,
        };
        let mut stream = rustls::Stream::new(&mut session, &mut until);
        let request = format!(
            "GET {LINK_PATH} HTTP/1.1\r\nHost: {}\r\nConnection: Upgrade\r\nUpgrade: {LINK_PROTOCOL}\r\n\r\n",
            url.authority()
        );
        let sent = stream.write_all(request.as_bytes());
        sent.and_then(|()| stream.flush()).map_err(failed)?;
        let (head, rest) = Head::read(&mut stream).map_err(|error| match error {
            HeadError::Io(error) => failed(error),
            HeadError::TooLong | HeadError::Malformed => DialError::NotTsk,
        })?;
        match status(&head.start).ok_or(DialError::NotTsk)? {
            101 if head.upgrades_to(LINK_PROTOCOL) => {}
            101 => return Err(DialError::NotTsk),
            status @ 300..=399 => return Err(DialError::Redirected(status)),
            status => return Err(DialError::Refused(status)),
        }
        until.lift().map_err(failed)?;
        let mut streams = split(session.into(), socket);
        streams.reader = Box::new(Cursor::new(rest).chain(streams.reader));
        Ok(streams)
    }
}

/// The status of an HTTP/1.1 answer.
fn status(line: &str) -> Option<u16> {
    let rest = line.strip_prefix("HTTP/1.1 ")?;
    let code = rest.split(' ').next()?;
    let three_digits = code.len() == 3 && code.bytes().all(|byte| byte.is_ascii_digit());
    three_digits.then(|| code.parse().ok()).flatten()
}

fn connect(url: &LinkUrl, deadline: Instant) -> io::Result<TcpStream> {
    let left = deadline.saturating_duration_since(Instant::now());
    connect_first(resolve(url, left)?, deadline, |address, left| {
        TcpStream::connect_timeout(address, left)
    })
}

/// Connect to whichever of `addresses` answers first. They start in order, a moment apart, so one
/// that nobody answers at costs that moment and not the whole time. `connect` has the rest of the
/// time for each.
pub(super) fn connect_first<T: Send + 'static>(
    addresses: Vec<SocketAddr>,
    deadline: Instant,
    connect: fn(&SocketAddr, Duration) -> io::Result<T>,
) -> io::Result<T> {
    connect_first_with(addresses, deadline, connect, Receiver::recv_timeout)
}

fn connect_first_with<T: Send + 'static>(
    addresses: Vec<SocketAddr>,
    deadline: Instant,
    connect: impl Fn(&SocketAddr, Duration) -> io::Result<T> + Clone + Send + 'static,
    recv: impl Fn(
        &Receiver<io::Result<T>>,
        Duration,
    ) -> Result<io::Result<T>, std::sync::mpsc::RecvTimeoutError>,
) -> io::Result<T> {
    let left = || match deadline.saturating_duration_since(Instant::now()) {
        Duration::ZERO => Err(io::Error::from(io::ErrorKind::TimedOut)),
        left => Ok(left),
    };
    let mut last = io::Error::new(io::ErrorKind::NotFound, "the name has no address");
    let started = Instant::now();
    let time = deadline.saturating_duration_since(started);
    let apart = apart(NEXT_ADDRESS, time, addresses.len());
    let mut stagger = Stagger::new(started, deadline, apart);
    let mut waiting = addresses.into_iter();
    let (send, results) = channel();
    let mut trying = 0;
    loop {
        let next = waiting.next();
        let until = match &next {
            Some(address) => {
                let (send, address, left, connect) =
                    (send.clone(), *address, left()?, connect.clone());
                // Left behind when another is faster. What it connects to is closed again.
                thread::Builder::new()
                    .name("tsk-link-connect".into())
                    .spawn(move || {
                        let _ = send.send(connect(&address, left));
                    })?;
                trying += 1;
                stagger.next_until(waiting.len() > 0)
            }
            None if trying == 0 => return Err(last),
            None => deadline,
        };
        let patience = until.saturating_duration_since(Instant::now());
        match recv(&results, patience) {
            Ok(Ok(socket)) => return Ok(socket),
            Ok(Err(error)) => {
                trying -= 1;
                last = error;
                stagger.advance_on_failure(Instant::now());
            }
            Err(_) if next.is_some() && waiting.len() > 0 => {}
            Err(_) if trying > 0 && Instant::now() < deadline => {}
            Err(_) => return Err(io::ErrorKind::TimedOut.into()),
        }
    }
}

/// The system resolver takes no timeout, so it is asked on a thread that may be left behind.
fn resolve(url: &LinkUrl, timeout: Duration) -> io::Result<Vec<SocketAddr>> {
    let (host, port) = (url.host.as_ref().to_string(), url.port);
    let (send, receive) = sync_channel(1);
    thread::Builder::new()
        .name("tsk-link-resolve".into())
        .spawn(move || {
            let found = (host.as_str(), port).to_socket_addrs();
            let _ = send.send(found.map(Vec::from_iter));
        })?;
    receive
        .recv_timeout(timeout)
        .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Simulates a loaded runner where every non-zero timeout overshoots by `overshoot`.
    fn jittery_recv<M>(
        overshoot: Duration,
    ) -> impl Fn(&Receiver<M>, Duration) -> Result<M, std::sync::mpsc::RecvTimeoutError> + Clone
    {
        move |rx, timeout| {
            let result = rx.recv_timeout(timeout);
            if result.is_err() && !timeout.is_zero() {
                thread::sleep(overshoot);
            }
            result
        }
    }

    #[test]
    fn race_by_reaches_the_last_url_despite_repeated_late_wakeups() {
        let limit = Duration::from_millis(1200);
        let urls: Vec<LinkUrl> = (0..15)
            .map(|i| format!("https://dead-{i}.test"))
            .chain(std::iter::once("https://alive.test".to_string()))
            .map(|u| LinkUrl::parse(&u).expect("url"))
            .collect();
        let connect = |url: &LinkUrl, deadline: Instant| match url.authority().as_str() {
            "alive.test" => Ok(()),
            _ => {
                thread::sleep(deadline.saturating_duration_since(Instant::now()));
                Err(io::ErrorKind::TimedOut.into())
            }
        };
        // 15 * (37.5ms + 55ms) = 1387ms > 1200ms under relative waits; anchored stagger
        // catches up via zero-duration waits and still reaches alive.test well before deadline.
        let race = race_by_with(
            &urls,
            limit,
            NEXT_URL,
            connect,
            jittery_recv(Duration::from_millis(55)),
        );
        let came: Vec<_> = race.map(|(at, reached)| (at, reached.is_ok())).collect();
        assert_eq!(came.last(), Some(&(15, true)), "{came:?}");
        assert!(came[..15].iter().all(|(_, ok)| !ok), "{came:?}");
    }

    #[test]
    fn connect_first_reaches_the_last_address_despite_repeated_late_wakeups() {
        let limit = Duration::from_millis(1200);
        let addresses: Vec<SocketAddr> = (1..=16)
            .map(|port| SocketAddr::from(([127, 0, 0, 1], port)))
            .collect();
        let deadline = Instant::now() + limit;
        let connected = connect_first_with(
            addresses,
            deadline,
            |address, left| match address.port() {
                16 => Ok(*address),
                _ => {
                    thread::sleep(left);
                    Err(io::ErrorKind::TimedOut.into())
                }
            },
            jittery_recv(Duration::from_millis(55)),
        );
        assert_eq!(connected.expect("connects").port(), 16);
    }

    #[test]
    fn race_by_fast_refusals_do_not_delay_fallback_after_a_silent_url() {
        let urls: Vec<LinkUrl> = [
            "https://refuse-0.test",
            "https://refuse-1.test",
            "https://refuse-2.test",
            "https://silent-3.test",
            "https://alive-4.test",
        ]
        .into_iter()
        .map(|u| LinkUrl::parse(u).expect("url"))
        .collect();
        let (tx, rx) = channel();
        let started = Instant::now();
        let race = race_by(
            &urls,
            Duration::from_millis(3000),
            NEXT_URL,
            move |url, deadline| match url.authority().as_str() {
                "alive-4.test" => {
                    let _ = tx.send(Instant::now());
                    Ok(())
                }
                "silent-3.test" => {
                    thread::sleep(deadline.saturating_duration_since(Instant::now()));
                    Err(io::ErrorKind::TimedOut.into())
                }
                _ => Err(io::ErrorKind::ConnectionRefused.into()),
            },
        );
        // Without advance_on_failure, 3 fast refusals leave next at ~1000ms instead of ~250ms.
        let alive_at = rx.recv_timeout(Duration::from_millis(650));
        race.end();
        let elapsed = alive_at
            .expect("alive-4 should start after one stagger slot (~250ms), not four (~1000ms)")
            .saturating_duration_since(started);
        assert!(elapsed < Duration::from_millis(650), "{elapsed:?}");
    }

    #[test]
    fn connect_first_fast_refusals_do_not_delay_fallback_after_a_silent_address() {
        let addresses: Vec<SocketAddr> = (1..=5)
            .map(|port| SocketAddr::from(([127, 0, 0, 1], port)))
            .collect();
        let started = Instant::now();
        let deadline = started + Duration::from_millis(3000);
        let connected = connect_first(addresses, deadline, |address, left| match address.port() {
            5 => Ok(*address),
            4 => {
                thread::sleep(left);
                Err(io::ErrorKind::TimedOut.into())
            }
            _ => Err(io::ErrorKind::ConnectionRefused.into()),
        });
        let elapsed = started.elapsed();
        assert_eq!(connected.expect("connects").port(), 5);
        assert!(
            elapsed < Duration::from_millis(650),
            "port 5 should start after one stagger slot (~250ms), not four (~1000ms): {elapsed:?}"
        );
    }

    #[test]
    fn stagger_anchors_schedule_so_wakeup_jitter_never_drifts_past_deadline() {
        let started = Instant::now();
        let timeout = Duration::from_millis(1500);
        let deadline = started + timeout;
        let count = 16;
        let step = apart(NEXT_URL, timeout, count);
        let mut stagger = Stagger::new(started, deadline, step);

        let mut clock = started;
        for index in 0..count {
            let until = stagger.next_until(index + 1 < count);
            if index + 1 < count {
                let wait = until.saturating_duration_since(clock);
                if !wait.is_zero() {
                    clock += wait + Duration::from_millis(60);
                }
            } else {
                assert_eq!(until, deadline);
            }
        }
        assert!(
            clock < started + Duration::from_millis(900),
            "final attempt started too late: {:?}",
            clock.saturating_duration_since(started)
        );
    }

    #[test]
    fn stagger_fast_failure_gives_the_replacement_attempt_a_full_slot() {
        let started = Instant::now();
        let deadline = started + Duration::from_millis(1500);
        let step = Duration::from_millis(250);
        let mut stagger = Stagger::new(started, deadline, step);

        let first_until = stagger.next_until(true);
        assert_eq!(first_until, started + step);

        let failed_at = started + Duration::from_millis(10);
        stagger.advance_on_failure(failed_at);
        let second_until = stagger.next_until(true);
        assert_eq!(second_until, failed_at + step);

        let late_failure = second_until + Duration::from_millis(40);
        stagger.advance_on_failure(late_failure);
        assert_eq!(stagger.next_until(true), second_until + step);
    }
}
