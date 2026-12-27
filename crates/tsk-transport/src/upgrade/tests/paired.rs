//! A device on its whole way to a board: TLS, the upgrade, and who it is, before any message.

use std::net::{SocketAddr, TcpListener};

use super::*;
use crate::auth::tests::OneDevice;
use crate::auth::{admit, new_token, prove, AuthError};
use crate::connection::RefuseAll;

/// A listener behind a front for `localhost`, and its door.
fn home_behind_a_front(door: OneDevice) -> (Front, Receiver<Result<Connection, AuthError>>) {
    let (send, arrived) = channel();
    let send = Mutex::new(send);
    let front = HttpsFront::open(move |arrival, authority| {
        let admitted = admit(
            arrival.streams,
            door.clone(),
            Some(authority),
            WAIT,
            arrival.slot,
        );
        let link = admitted.map(|(streams, ..)| {
            connect(streams, &hello("board"), None, RefuseAll, WAIT).expect("hello")
        });
        let _ = send.lock().unwrap().send(link);
    });
    (front.into_front(), arrived)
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

/// How far apart they start, when time plays no part in a test.
const NEVER: Duration = Duration::from_secs(3600);

/// The first way is the one that was asked for: a quicker one after it does not take its place.
#[test]
fn a_way_that_works_is_taken_before_a_quicker_one_after_it() {
    static OTHER_CAME: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    let connect = |url: &LinkUrl, _| {
        match url.authority().as_str() {
            // Only once the other is there, and was heard of.
            "slow.test" => {
                OTHER_CAME.wait();
                thread::sleep(Duration::from_millis(300));
            }
            _ => *OTHER_CAME.get_or_init(|| ()),
        };
        Ok(url.authority())
    };
    let ways = urls(&["slow.test", "quick.test"]);
    let mut race = dial::race_by(&ways, WAIT, Duration::ZERO, connect);
    assert_eq!(race.next(), Some((0, Ok("slow.test".to_string()))));
    assert_eq!(race.next(), Some((1, Ok("quick.test".to_string()))));
    assert_eq!(race.next(), None);
}

/// One that fails is no reason to wait for the moment that the next one would start at.
#[test]
fn the_next_way_starts_as_soon_as_one_failed() {
    let connect = |url: &LinkUrl, _| match url.authority().as_str() {
        "alive.test" => Ok(()),
        _ => Err(io::ErrorKind::ConnectionRefused.into()),
    };
    let dead: Vec<String> = (0..15).map(|at| format!("dead-{at}.test")).collect();
    let mut ways: Vec<&str> = dead.iter().map(String::as_str).collect();
    ways.push("alive.test");
    let asked = Instant::now();
    let race = dial::race_by(&urls(&ways), WAIT * 10, NEVER, connect);
    let came: Vec<_> = race.map(|(at, reached)| (at, reached.is_ok())).collect();
    let expected: Vec<_> = (0..16).map(|at| (at, at == 15)).collect();
    assert_eq!(came, expected);
    assert!(asked.elapsed() < WAIT, "{:?}", asked.elapsed());
}

/// Nobody says anything at the first ones, and there are more of them than moments between them
/// fit into the time. The last is tried all the same, and is the one that is left at the end.
#[test]
fn the_last_of_many_ways_still_has_its_turn() {
    let limit = Duration::from_millis(1500);
    let connect = |url: &LinkUrl, deadline| match url.authority().as_str() {
        "alive.test" => Ok(()),
        _ => silence(deadline),
    };
    let dead: Vec<String> = (0..15).map(|at| format!("dead-{at}.test")).collect();
    let mut ways: Vec<&str> = dead.iter().map(String::as_str).collect();
    ways.push("alive.test");
    let race = dial::race_by(&urls(&ways), limit, Duration::from_millis(250), connect);
    let came: Vec<_> = race.map(|(at, reached)| (at, reached.is_ok())).collect();
    assert_eq!(came.last(), Some(&(15, true)));
    assert!(came[..15].iter().all(|(_, reached)| !reached), "{came:?}");
}

/// The same for the addresses of one name.
#[test]
fn the_last_of_many_addresses_still_has_its_turn() {
    let addresses = (1..=16).map(|port| SocketAddr::from(([127, 0, 0, 1], port)));
    let deadline = Instant::now() + Duration::from_millis(1500);
    let connected = dial::connect_first(
        addresses.collect(),
        deadline,
        |address, left| match address.port() {
            16 => Ok(*address),
            _ => silence(Instant::now() + left),
        },
    );
    assert_eq!(connected.expect("connects").port(), 16);
}

/// However many ways there are, all of them together have the time of one.
#[test]
fn all_ways_together_are_given_up_after_the_time_of_one() {
    let limit = Duration::from_millis(1500);
    let ways: Vec<String> = (0..25).map(|at| format!("dead-{at}.test")).collect();
    let ways = urls(&ways.iter().map(String::as_str).collect::<Vec<_>>());
    let asked = Instant::now();
    // Even one that does not keep to its time holds nobody up.
    let connect = |_: &LinkUrl, _| -> io::Result<()> {
        thread::sleep(WAIT);
        Ok(())
    };
    let race = dial::race_by(&ways, limit, Duration::from_millis(250), connect);
    let came: Vec<_> = race.collect();
    let took = asked.elapsed();
    let gone = |at| (at, Err(DialError::TimedOut(limit)));
    assert_eq!(came, (0..25).map(gone).collect::<Vec<_>>());
    assert!(took >= limit && took < limit * 4, "{took:?}");
}

/// A way that works is not raced by the ones after it. No clock decides here: the spare one would
/// start in hours, and when it is over is known by who still holds on to `alive`.
#[test]
fn a_way_that_is_not_needed_is_never_tried() {
    let tried = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (alive, all_ended) = channel::<()>();
    let (release, gate) = channel::<()>();
    let gate = Arc::new(Mutex::new(gate));
    let counts = Arc::clone(&tried);
    let connect = move |url: &LinkUrl, _| {
        // Held until this way, and whoever may still start one, is through.
        let _alive = &alive;
        counts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if url.authority() == "spare.test" {
            let _ = gate.lock().unwrap().recv();
        }
        Ok(url.authority())
    };
    let ways = urls(&["alive.test", "spare.test"]);
    let mut race = dial::race_by(&ways, NEVER * 8, NEVER, connect);
    assert_eq!(race.next(), Some((0, Ok("alive.test".to_string()))));
    // On a thread of its own: a spare one that did start is held at the gate, and would hold it.
    let ends = thread::spawn(move || race.end());
    drop(release);
    ends.join().expect("ends");
    assert!(all_ended.recv().is_err(), "nothing is ever sent");
    assert_eq!(tried.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// The time to upgrade is over with that. A link that is quiet for longer is still a link.
#[test]
fn no_time_of_the_upgrade_is_left_on_the_link() {
    let limit = Duration::from_millis(700);
    let quiet = secure_front(move |mut streams| {
        Head::read(&mut streams.reader).expect("request");
        let _ = streams.writer.write_all(ACCEPTED.as_bytes());
        thread::sleep(limit * 2);
        let _ = streams.writer.write_all(b"late");
        let _ = io::copy(&mut streams.reader, &mut io::sink());
    });
    let reached = reach(&quiet.url(), WAIT).expect("there");
    let mut streams = reached.upgrade(&Tls::for_tests(), limit).expect("a link");
    let mut late = [0; 4];
    streams.reader.read_exact(&mut late).expect("still there");
    assert_eq!(&late, b"late");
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
