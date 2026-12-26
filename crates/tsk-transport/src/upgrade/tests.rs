use std::sync::mpsc::{channel, Receiver};
use std::sync::Mutex;
use std::thread;

use serde_json::{json, Value};
use tsk_domain::domain::EnvId;

use super::*;
use crate::connection::{connect, Connection, Handler, Peer, Streams, HEARTBEAT};
use crate::message::{Hello, RpcError};
use head::Head;

mod front;
mod live;
mod refusals;

use front::{pass_on, secure_front, Front};

const WAIT: Duration = Duration::from_secs(20);

/// Two missed beats in a row must mean silence on a busy machine too.
const BEAT: Duration = Duration::from_millis(300);

const ACCEPTED: &str =
    "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: tsk-link\r\n\r\n";

fn hello(machine: &str) -> Hello {
    Hello::new(EnvId::parse(machine).expect("id"), &["echo"])
}

/// Answers `echo`, asks the caller back for `ask-back`, and passes notifications on.
struct Echo(Mutex<std::sync::mpsc::Sender<(String, Value)>>);

impl Echo {
    fn new() -> (Self, Receiver<(String, Value)>) {
        let (send, receive) = channel();
        (Self(Mutex::new(send)), receive)
    }
}

impl Handler for Echo {
    fn request(&self, peer: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
        match method {
            "echo" => Ok(params),
            "ask-back" => peer
                .call("echo", params, WAIT)
                .map_err(|error| RpcError::new("no-answer", error.to_string())),
            _ => Err(RpcError::unknown_method(method)),
        }
    }

    fn notification(&self, _peer: &Peer, method: &str, params: Value) {
        let _ = self.0.lock().unwrap().send((method.into(), params));
    }
}

/// A server that is `board` to everyone that arrives, and says what came to it.
struct Board {
    arrived: Receiver<Connection>,
    notified: Receiver<(String, Value)>,
}

impl Board {
    fn serve(listener: Listener) -> Self {
        let (echo, notified) = Echo::new();
        let echo = std::sync::Arc::new(echo);
        let (send, arrived) = channel();
        let send = Mutex::new(send);
        thread::spawn(move || {
            listener.run(move |arrival| {
                let echo = std::sync::Arc::clone(&echo);
                let link = connect(arrival.streams, &hello("board"), None, Shared(echo), WAIT);
                drop(arrival.slot);
                if let Ok(link) = link {
                    let _ = send.lock().unwrap().send(link);
                }
            })
        });
        Self { arrived, notified }
    }
}

struct Shared(std::sync::Arc<Echo>);

impl Handler for Shared {
    fn request(&self, peer: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
        self.0.request(peer, method, params)
    }

    fn notification(&self, peer: &Peer, method: &str, params: Value) {
        self.0.notification(peer, method, params)
    }
}

/// Requests and notifications each way, and one of each inside the other.
fn talk(streams: Streams, board: &Board) -> (Connection, Connection) {
    let (echo, notified) = Echo::new();
    let expected = EnvId::parse("board").expect("id");
    let client = connect(streams, &hello("laptop"), Some(&expected), echo, WAIT).expect("hello");
    let server = board.arrived.recv_timeout(WAIT).expect("the link arrives");
    assert_eq!(client.call("echo", json!("up"), WAIT), Ok(json!("up")));
    assert_eq!(server.call("echo", json!("down"), WAIT), Ok(json!("down")));
    let nested = client.call("ask-back", json!("both"), WAIT);
    assert_eq!(nested, Ok(json!("both")));
    client.peer().notify("moved", json!(1)).expect("notify");
    let told = board.notified.recv_timeout(WAIT);
    assert_eq!(told, Ok(("moved".to_string(), json!(1))));
    server.peer().notify("changed", json!(2)).expect("notify");
    let told = notified.recv_timeout(WAIT);
    assert_eq!(told, Ok(("changed".to_string(), json!(2))));
    (client, server)
}

/// A board on loopback behind a TLS front, and the way to it.
fn served() -> (Board, LinkUrl) {
    // Each needs the other's port: `Host` names the front's, as it does through `tailscale serve`.
    let behind = std::sync::Arc::new(std::sync::OnceLock::new());
    let port = std::sync::Arc::clone(&behind);
    let front = secure_front(move |streams| pass_on(streams, *port.get().expect("a backend")));
    let host = format!("localhost:{}", front.port);
    let listener = Listener::bind(0, [host]).expect("bind");
    let port = listener.local_addr().expect("address").port();
    behind.set(port).expect("set once");
    (Board::serve(listener), front.url())
}

#[test]
fn a_link_over_tls_carries_messages_both_ways() {
    let (board, url) = served();
    let (client, server) = talk(dial(&url, &Tls::for_tests(), WAIT).expect("dial"), &board);
    // Long ones cross each other: neither direction may wait for the other.
    let long = json!("x".repeat(4 * 1024 * 1024));
    thread::scope(|both| {
        for side in [&client, &server] {
            let long = &long;
            both.spawn(move || {
                assert_eq!(side.call("echo", long.clone(), WAIT).as_ref(), Ok(long));
            });
        }
    });
}

#[test]
fn either_side_can_end_a_link_and_the_next_dial_makes_a_new_one() {
    let (board, url) = served();
    let tls = Tls::for_tests();
    let clean = Some("the other side closed the connection".to_string());
    let (client, server) = talk(dial(&url, &tls, WAIT).expect("dial"), &board);
    drop(server);
    assert_eq!(client.ended_within(WAIT), clean);
    let (client, server) = talk(dial(&url, &tls, WAIT).expect("dial again"), &board);
    drop(client);
    assert_eq!(server.ended_within(WAIT), clean);
}

#[test]
fn a_heartbeat_keeps_a_link_and_ends_one_that_fell_silent() {
    let (board, url) = served();
    let (client, _server) = talk(dial(&url, &Tls::for_tests(), WAIT).expect("dial"), &board);
    client.keep_alive_every(BEAT).expect("heartbeat");
    assert_eq!(client.ended_within(BEAT * 4), None);

    // Says hello, then takes everything and gives nothing.
    let front = secure_front(|mut streams| {
        Head::read(&mut streams.reader).expect("request");
        let hello = json!({"tsk_hello": hello("board")});
        writeln!(streams.writer, "{ACCEPTED}{hello}").expect("answer");
        let _ = io::copy(&mut streams.reader, &mut io::sink());
    });
    let streams = dial(&front.url(), &Tls::for_tests(), WAIT).expect("dial");
    let (echo, _) = Echo::new();
    let client = connect(streams, &hello("laptop"), None, echo, WAIT).expect("hello");
    client.keep_alive_every(BEAT).expect("heartbeat");
    let ended = client.ended_within(WAIT);
    assert_eq!(ended.as_deref(), Some("the other side stopped answering"));
}

/// The other side stops reading, so a write waits for the socket. Reads go on meanwhile, and
/// closing ends both.
#[test]
fn a_waiting_write_holds_up_no_read_and_closing_ends_both() {
    let (say, says) = channel::<&'static [u8]>();
    let says = Mutex::new(Some(says));
    let front = secure_front(move |mut streams| {
        Head::read(&mut streams.reader).expect("request");
        streams
            .writer
            .write_all(ACCEPTED.as_bytes())
            .expect("answer");
        for text in says.lock().unwrap().take().expect("one caller") {
            streams.writer.write_all(text).expect("say");
        }
    });
    let streams = dial(&front.url(), &Tls::for_tests(), WAIT).expect("dial");
    let (mut reader, mut writer) = (streams.reader, streams.writer);
    let (wrote, written) = channel();
    let writing = thread::spawn(move || loop {
        match writer.write_all(&[0; 64 * 1024]) {
            Ok(()) => wrote.send(()).expect("told"),
            Err(error) => break error,
        }
    });
    // Until no more fits into the buffers on the way.
    while written.recv_timeout(Duration::from_millis(500)).is_ok() {}
    assert!(!writing.is_finished());

    let (hear, heard) = channel();
    let reading = thread::spawn(move || {
        let mut text = [0; 5];
        while reader.read_exact(&mut text).is_ok() {
            hear.send(text).expect("told");
        }
    });
    for text in [b"first", b"again"] {
        say.send(text).expect("front");
        assert_eq!(heard.recv_timeout(WAIT).as_ref(), Ok(text));
    }
    assert!(!reading.is_finished() && !writing.is_finished());
    (streams.close)();
    let closing = Instant::now();
    while !(reading.is_finished() && writing.is_finished()) {
        assert!(closing.elapsed() < WAIT, "closing left one waiting");
        thread::sleep(Duration::from_millis(5));
    }
}

/// A line cut without a goodbye must not look like a clean end.
#[test]
fn a_cut_line_is_no_clean_end() {
    let front = secure_front(|mut streams| {
        Head::read(&mut streams.reader).expect("request");
        streams
            .writer
            .write_all(ACCEPTED.as_bytes())
            .expect("answer");
        (streams.close)();
    });
    let mut streams = dial(&front.url(), &Tls::for_tests(), WAIT).expect("dial");
    assert!(streams.reader.read(&mut [0; 1]).is_err());
}
