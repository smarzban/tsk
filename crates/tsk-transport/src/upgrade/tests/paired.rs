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
            let link = admit(arrival.streams, door.clone(), WAIT).map(|(streams, ..)| {
                drop(arrival.slot);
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
    let (streams, home, welcome) = prove(dialled(), door.claim(), token, WAIT).expect("let in");
    assert_eq!((&home, welcome.name.as_str()), (&door.home, "laptop"));
    let link = connect(streams, &hello("laptop"), None, RefuseAll, WAIT).expect("hello");
    let there = arrived.recv_timeout(WAIT).expect("arrives").expect("in");
    let refused = there.call("echo", Value::Null, WAIT).expect_err("refused");
    assert!(matches!(refused, crate::CallError::Refused(_)));
    drop(there);
    assert!(link.ended_within(WAIT).is_some());

    let (other, _) = new_token().expect("token");
    let refused = prove(dialled(), door.claim(), other, WAIT).err();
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

/// A name whose first address nobody answers at, as with a VPN that is off.
#[test]
fn a_dead_first_address_costs_a_moment() {
    let alive = TcpListener::bind("127.0.0.1:0").expect("bind");
    // Set aside for documentation (RFC 5737), so nothing is ever there.
    let dead: SocketAddr = "192.0.2.1:443".parse().expect("address");
    let alive = alive.local_addr().expect("address");
    let started = Instant::now();
    let socket = dial::connect_first(vec![dead, alive], started + WAIT).expect("connects");
    assert_eq!(socket.peer_addr().expect("peer"), alive);
    assert!(started.elapsed() < WAIT / 4, "{:?}", started.elapsed());

    let nobody = TcpListener::bind("127.0.0.1:0").expect("bind");
    let closed = nobody.local_addr().expect("address");
    drop(nobody);
    let refused = dial::connect_first(vec![closed, closed], Instant::now() + WAIT);
    let refused = refused.expect_err("nobody there").kind();
    assert_eq!(refused, io::ErrorKind::ConnectionRefused);
    let none = dial::connect_first(vec![], Instant::now() + WAIT);
    assert_eq!(
        none.expect_err("no address").kind(),
        io::ErrorKind::NotFound
    );
}
