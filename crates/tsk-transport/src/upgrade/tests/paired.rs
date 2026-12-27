//! A device on its whole way to a board: TLS, the upgrade, and who it is, before any message.

use std::net::{SocketAddr, TcpListener};

use super::front::on_localhost;
use super::*;
use crate::auth::tests::OneDevice;
use crate::auth::{admit, new_token, prove, AuthError};
use crate::connection::RefuseAll;

/// A listener behind a front for `localhost`, and its door.
fn home_behind_a_front(door: OneDevice) -> (Front, Receiver<Result<Connection, AuthError>>) {
    let front = on_localhost();
    let port = front.local_addr().expect("address").port();
    let listener = Listener::bind(0, [format!("localhost:{port}")]).expect("bind");
    let behind = listener.local_addr().expect("address").port();
    let config = server_config(LOCALHOST, b"http/1.1");
    let authority = format!("localhost:{port}");
    thread::spawn(move || {
        for socket in front.incoming() {
            let (mut socket, config) = (socket.expect("accept"), Arc::clone(&config));
            thread::spawn(move || {
                let session = rustls::ServerConnection::new(config);
                let mut session = session.expect("session");
                while session.is_handshaking() {
                    if session.complete_io(&mut socket).is_err() {
                        return;
                    }
                }
                pass_on(tls::split(session.into(), socket), behind);
            });
        }
    });
    let (send, arrived) = channel();
    let send = Mutex::new(send);
    thread::spawn(move || {
        listener.run(move |arrival| {
            let admitted = admit(
                arrival.streams,
                door.clone(),
                Some(&authority),
                WAIT,
                arrival.slot,
            );
            let link = admitted.map(|(streams, ..)| {
                connect(streams, &hello("board"), None, RefuseAll, WAIT).expect("hello")
            });
            let _ = send.lock().unwrap().send(link);
        })
    });
    (Front { port }, arrived)
}

#[test]
fn a_device_proves_itself_over_https_and_then_talks() {
    let (token, digest) = new_token().expect("token");
    let door = OneDevice::new(digest);
    let (front, arrived) = home_behind_a_front(door.clone());
    let dialled = || dial(&front.url(), &Tls::for_tests(), WAIT).expect("dial");
    let authority = front.url().authority();
    let proves = |token| prove(dialled(), door.claim(), token, Some(&authority), WAIT);
    let (streams, home, welcome) = proves(token).expect("let in");
    assert_eq!((&home, welcome.name.as_str()), (&door.home, "laptop"));
    let link = connect(streams, &hello("laptop"), None, RefuseAll, WAIT).expect("hello");
    let there = arrived.recv_timeout(WAIT).expect("arrives").expect("in");
    let refused = there.call("echo", Value::Null, WAIT).expect_err("refused");
    assert!(matches!(refused, crate::CallError::Refused(_)));
    drop(there);
    assert!(link.ended_within(WAIT).is_some());

    let (other, _) = new_token().expect("token");
    let refused = proves(other).err();
    assert_eq!(refused, Some(AuthError::HomeNotProven));
    assert!(arrived.recv_timeout(WAIT).expect("ends").is_err());
}

#[test]
fn a_stopped_listener_takes_nobody_and_gives_its_port_back() {
    let listener = Listener::bind(0, []).expect("bind");
    let address = listener.local_addr().expect("address");
    let stopper = listener.stopper().expect("stopper");
    let running = thread::spawn(move || listener.run(|_| {}));
    stopper.stop();
    running.join().expect("ends");
    stopper.stop();
    let again = TcpListener::bind(address);
    assert!(again.is_ok(), "{again:?}");
}

/// One that asked for a link before the end, and got to the end of its request after it.
#[test]
fn a_caller_under_way_when_the_listener_stops_is_hung_up_on() {
    let listener = Listener::bind(0, ["board.test".to_string()]).expect("bind");
    let address = listener.local_addr().expect("address");
    let stopper = listener.stopper().expect("stopper");
    let (send, arrived) = channel();
    let send = Mutex::new(send);
    let running = thread::spawn(move || {
        listener.run(move |arrival| {
            let _ = send.lock().unwrap().send(arrival);
        })
    });
    let ask = || {
        let mut socket = TcpStream::connect(address).expect("connect");
        socket.set_read_timeout(Some(WAIT)).expect("timeout");
        let start = "GET /v1/link HTTP/1.1\r\nHost: board.test\r\nConnection: Upgrade\r\n";
        socket.write_all(start.as_bytes()).expect("send");
        socket
    };
    let end = |mut socket: TcpStream| {
        let sent = socket.write_all(b"Upgrade: tsk-link\r\n\r\n");
        sent.expect("send");
        socket
    };
    // The one after it arrived, so the listener has this one already.
    let mut early = ask();
    let _next = end(ask());
    drop(arrived.recv_timeout(WAIT).expect("the next one arrives"));
    stopper.stop();
    running.join().expect("ends");
    early = end(early);
    let mut told = Vec::new();
    let _ = early.read_to_end(&mut told);
    // The sender goes with the last thread of the listener, so this is the end and no timeout.
    let nobody = arrived.recv_timeout(WAIT).map(|_| ());
    assert_eq!(nobody, Err(std::sync::mpsc::RecvTimeoutError::Disconnected));
}

/// What the attempts below wait for: the first for the second, which is only made because the
/// first is taking its time.
static SECOND_STARTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();

/// A name whose first address nobody answers at, as with a VPN that is off. The addresses only
/// tell the two apart: nothing here opens a socket.
#[test]
fn a_dead_first_address_does_not_keep_the_next_waiting() {
    let [dead, alive]: [SocketAddr; 2] =
        ["127.0.0.1:1", "127.0.0.1:2"].map(|address| address.parse().expect("address"));
    let connected = dial::connect_first(vec![dead, alive], Instant::now() + WAIT, |address, _| {
        if address.port() == 1 {
            // Never on its own: without the second it would hold everything up for good.
            SECOND_STARTED.wait();
            thread::sleep(WAIT);
            return Err(io::ErrorKind::TimedOut.into());
        }
        SECOND_STARTED.get_or_init(|| ());
        Ok(*address)
    });
    assert_eq!(connected.expect("connects"), alive);
}

#[test]
fn a_name_that_leads_nowhere_says_why() {
    let connect = |address: &SocketAddr, left| TcpStream::connect_timeout(address, left);
    let nobody = TcpListener::bind("127.0.0.1:0").expect("bind");
    let closed = nobody.local_addr().expect("address");
    drop(nobody);
    let refused = dial::connect_first(vec![closed, closed], Instant::now() + WAIT, connect);
    let refused = refused.expect_err("nobody there").kind();
    assert_eq!(refused, io::ErrorKind::ConnectionRefused);
    let none = dial::connect_first(vec![], Instant::now() + WAIT, connect);
    assert_eq!(
        none.expect_err("no address").kind(),
        io::ErrorKind::NotFound
    );
}

fn urls(hosts: &[&str]) -> Vec<LinkUrl> {
    let urls = hosts.iter().map(|host| format!("https://{host}"));
    urls.map(|url| LinkUrl::parse(&url).expect("url")).collect()
}

/// Nobody answers there, for as long as there is time.
fn silence<T>(deadline: Instant) -> io::Result<T> {
    thread::sleep(deadline.saturating_duration_since(Instant::now()));
    Err(io::ErrorKind::TimedOut.into())
}

/// The first way is dead, and the second is tried while it still is.
#[test]
fn a_dead_way_takes_no_time_from_the_next() {
    static OTHER_CAME: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    let connect = |url: &LinkUrl, deadline| {
        if url.authority() == "dead.test" {
            // Never on its own: without the other it would hold everything up for good.
            OTHER_CAME.wait();
            return silence(deadline);
        }
        OTHER_CAME.get_or_init(|| ());
        Ok(url.authority())
    };
    let ways = urls(&["dead.test", "alive.test"]);
    let mut race = dial::race_by(&ways, WAIT, connect);
    assert_eq!(race.next(), Some((1, Ok("alive.test".to_string()))));
}

/// However many ways there are, all of them together have the time of one.
#[test]
fn all_ways_together_are_given_up_after_the_time_of_one() {
    let limit = Duration::from_millis(1500);
    let ways = urls(&["a.test", "b.test", "c.test", "d.test"]);
    let asked = Instant::now();
    let race = dial::race_by(&ways, limit, |_, deadline| silence::<()>(deadline));
    let mut came: Vec<_> = race.collect();
    let took = asked.elapsed();
    came.sort_by_key(|(at, _)| *at);
    let gone = |at| (at, Err(DialError::TimedOut(limit)));
    assert_eq!(came, [gone(0), gone(1), gone(2), gone(3)]);
    assert!(took >= limit && took < limit * 2, "{took:?}");
}

/// A way that works is not raced by the ones after it.
#[test]
fn a_way_that_is_not_needed_is_never_tried() {
    static TRIED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let ways = urls(&["alive.test", "spare.test"]);
    let mut race = dial::race_by(&ways, WAIT, |url, _| {
        TRIED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(url.authority())
    });
    assert_eq!(race.next(), Some((0, Ok("alive.test".to_string()))));
    drop(race);
    // Past the moment that the second one would have started at.
    thread::sleep(Duration::from_millis(600));
    assert_eq!(TRIED.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// A Home that is there and slow to answer is not one that is out of reach.
#[test]
fn an_answer_may_take_longer_than_getting_there() {
    let slow = secure_front(|mut streams| {
        Head::read(&mut streams.reader).expect("request");
        thread::sleep(Duration::from_millis(900));
        let _ = streams.writer.write_all(ACCEPTED.as_bytes());
        let _ = io::copy(&mut streams.reader, &mut io::sink());
    });
    let reached = reach(&slow.url(), Duration::from_millis(500)).expect("there");
    let upgraded = reached.upgrade(&Tls::for_tests(), WAIT);
    assert!(upgraded.is_ok(), "{:?}", upgraded.err());
}
