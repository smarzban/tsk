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
