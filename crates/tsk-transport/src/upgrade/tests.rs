use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Mutex;
use std::thread;

use serde_json::{json, Value};
use tsk_domain::domain::EnvId;

use super::*;
use crate::connection::{
    connect, connect_with, Connection, Handler, Patience, Peer, Streams, HEARTBEAT,
};
use crate::message::{Hello, RpcError};
use head::Head;
use listen::Limits;

mod front;
mod live;
mod paired;
mod refusals;

use front::{pass_on, secure_front, server_config, Front, LOCALHOST};

const WAIT: Duration = Duration::from_secs(20);

/// Two missed beats in a row must mean silence on a busy machine too.
const BEAT: Duration = Duration::from_millis(300);

const ACCEPTED: &str =
    "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: tsk-link\r\n\r\n";

/// Both parts of getting to `url`, each with `timeout`.
fn dial(url: &LinkUrl, tls: &Tls, timeout: Duration) -> Result<Streams, DialError> {
    reach(url, timeout)?.upgrade(tls, timeout)
}

fn hello(machine: &str) -> Hello {
    Hello::new(EnvId::parse(machine).expect("id"), &["echo"])
}

/// Answers `echo`, asks the caller back for `ask-back`, and passes on notifications and whatever
/// else it is asked.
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
            _ => {
                let _ = self.0.lock().unwrap().send((method.into(), params));
                Err(RpcError::unknown_method(method))
            }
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

/// The client's end of a link to `board`.
fn greet(beat: Duration, streams: Streams, handler: Echo) -> Connection {
    let expected = EnvId::parse("board").expect("id");
    let patience = Patience {
        hello: WAIT,
        stall: WAIT,
        beat,
    };
    connect_with(
        streams,
        &hello("laptop"),
        Some(&expected),
        handler,
        patience,
    )
    .expect("hello")
}

/// Requests and notifications each way, and one of each inside the other.
fn talk(streams: Streams, board: &Board) -> (Connection, Connection) {
    talk_at(HEARTBEAT, streams, board)
}

fn talk_at(beat: Duration, streams: Streams, board: &Board) -> (Connection, Connection) {
    let (echo, notified) = Echo::new();
    let client = greet(beat, streams, echo);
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
    served_within(listen::HANDSHAKE_TIMEOUT)
}

fn served_within(handshake: Duration) -> (Board, LinkUrl) {
    // Each needs the other's port: `Host` names the front's, as it does through `tailscale serve`.
    let behind = std::sync::Arc::new(std::sync::OnceLock::new());
    let port = std::sync::Arc::clone(&behind);
    let front = secure_front(move |streams| pass_on(streams, *port.get().expect("a backend")));
    let host = format!("localhost:{}", front.port);
    let limits = Limits {
        handshake,
        pending: MAX_PENDING,
    };
    let listener = Listener::bind_with(0, [host], limits).expect("bind");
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
    let streams = dial(&url, &Tls::for_tests(), WAIT).expect("dial");
    let (client, _server) = talk_at(BEAT, streams, &board);
    client.keep_alive().expect("heartbeat");
    let asked = board.notified.recv_timeout(WAIT);
    assert_eq!(asked, Ok(("ping".to_string(), Value::Null)));
    assert_eq!(client.ended_within(BEAT * 4), None);

    let streams = dial(&silent_board().url(), &Tls::for_tests(), WAIT).expect("dial");
    let client = greet(BEAT, streams, Echo::new().0);
    client.keep_alive().expect("heartbeat");
    let ended = client.ended_within(WAIT);
    assert_eq!(ended.as_deref(), Some("the other side stopped answering"));
}

/// Accepts a link and says hello in one write, then takes everything and gives nothing.
fn silent_board() -> Front {
    secure_front(|mut streams| {
        Head::read(&mut streams.reader).expect("request");
        let answer = format!("{ACCEPTED}{}\n", json!({"tsk_hello": hello("board")}));
        streams.writer.write_all(answer.as_bytes()).expect("answer");
        let _ = io::copy(&mut streams.reader, &mut io::sink());
    })
}

/// One TLS record holds both, so the client reads its hello along with the end of the head.
#[test]
fn what_follows_the_answer_belongs_to_the_link() {
    let streams = dial(&silent_board().url(), &Tls::for_tests(), WAIT).expect("dial");
    let client = greet(HEARTBEAT, streams, Echo::new().0);
    assert_eq!(client.hello(), &hello("board"));
}

/// The timeouts of the handshake are the socket's, so what is left of them would cut the link.
#[test]
fn a_link_may_be_silent_for_longer_than_its_handshake_could_take() {
    let handshake = Duration::from_secs(2);
    let (board, url) = served_within(handshake);
    let streams = dial(&url, &Tls::for_tests(), handshake).expect("dial");
    let (client, server) = talk(streams, &board);
    assert_eq!(client.ended_within(handshake * 5 / 4), None);
    assert_eq!(server.ended_within(Duration::ZERO), None);
    assert_eq!(client.call("echo", json!("up"), WAIT), Ok(json!("up")));
    assert_eq!(server.call("echo", json!("down"), WAIT), Ok(json!("down")));
}

#[test]
fn a_socket_has_no_timeout_left_once_it_is_lifted() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let socket = TcpStream::connect(listener.local_addr().expect("address")).expect("connect");
    let (mut there, _) = listener.accept().expect("accept");
    there.write_all(b"a").expect("send");
    let mut until = Until {
        socket: &socket,
        deadline: Instant::now() + WAIT,
    };
    until.write_all(b"b").expect("write");
    until.read_exact(&mut [0]).expect("read");
    let timeouts = || {
        let read = socket.read_timeout().expect("read timeout");
        (read, socket.write_timeout().expect("write timeout"))
    };
    assert!(matches!(timeouts(), (Some(_), Some(_))));
    until.lift().expect("lift");
    assert_eq!(timeouts(), (None, None));
}

/// Takes nothing until it is let go, and says when something waits for it.
struct Gate {
    waiting: std::sync::mpsc::Sender<()>,
    open: Receiver<()>,
}

impl Write for Gate {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _ = self.waiting.send(());
        // Open for good once the other end is dropped.
        let _ = self.open.recv();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The write is known to be inside the socket, not only slow to get there.
#[test]
fn a_read_goes_on_while_a_write_waits_inside_the_socket() {
    let tls = Tls::for_tests();
    let name = rustls::pki_types::ServerName::try_from("localhost").expect("name");
    let mut client = rustls::ClientConnection::new(tls.0, name).expect("client");
    let config = server_config(LOCALHOST, b"http/1.1");
    let mut server = rustls::ServerConnection::new(config).expect("server");
    while client.is_handshaking() || server.is_handshaking() {
        let mut flight = Vec::new();
        while client.wants_write() {
            client.write_tls(&mut flight).expect("client writes");
        }
        let mut flight = &flight[..];
        while !flight.is_empty() {
            server.read_tls(&mut flight).expect("server reads");
            server.process_new_packets().expect("from the client");
        }
        let mut flight = Vec::new();
        while server.wants_write() {
            server.write_tls(&mut flight).expect("server writes");
        }
        let mut flight = &flight[..];
        while !flight.is_empty() {
            client.read_tls(&mut flight).expect("client reads");
            client.process_new_packets().expect("from the server");
        }
    }
    server.writer().write_all(b"first").expect("say");
    let mut said = Vec::new();
    while server.wants_write() {
        server.write_tls(&mut said).expect("server writes");
    }

    let (waiting, waits) = channel();
    let (open, opened) = channel();
    let gate = Gate {
        waiting,
        open: opened,
    };
    let (mut reader, mut writer) = tls::halves(client.into(), io::Cursor::new(said), gate);
    let writing = thread::spawn(move || writer.write_all(b"up"));
    waits.recv_timeout(WAIT).expect("the write is inside");
    let (hear, heard) = channel();
    thread::spawn(move || {
        let mut text = [0; 5];
        reader.read_exact(&mut text).expect("read");
        hear.send(text).expect("told");
    });
    assert_eq!(heard.recv_timeout(WAIT).as_ref(), Ok(b"first"));
    assert!(!writing.is_finished());
    drop(open);
    writing.join().expect("writer").expect("written");
}

/// Writes for as long as there is room, to another side that takes nothing.
struct Stuck {
    writing: thread::JoinHandle<()>,
    wrote: std::sync::Arc<AtomicUsize>,
}

impl Stuck {
    fn behind(mut writer: impl Write + Send + 'static) -> Self {
        let wrote = std::sync::Arc::new(AtomicUsize::new(0));
        let count = std::sync::Arc::clone(&wrote);
        let writing = thread::spawn(move || {
            while writer.write_all(&[0; 64 * 1024]).is_ok() {
                count.fetch_add(1, Ordering::SeqCst);
            }
        });
        let stuck = Self { writing, wrote };
        stuck.wait_until_stuck();
        stuck
    }

    /// Linux finds room for a little more whenever it hears from the other side, so this holds
    /// only until the next read.
    fn wait_until_stuck(&self) {
        let (started, mut before) = (Instant::now(), 0);
        loop {
            thread::sleep(Duration::from_millis(500));
            self.assert_waiting();
            let now = self.wrote.load(Ordering::SeqCst);
            if now == before && now > 0 {
                return;
            }
            before = now;
            assert!(started.elapsed() < WAIT, "never stuck: {now} writes");
        }
    }

    fn assert_waiting(&self) {
        assert!(!self.writing.is_finished(), "the writes ended");
    }

    fn assert_closing_ends_it(self, close: impl FnOnce(), reading: thread::JoinHandle<()>) {
        self.wait_until_stuck();
        assert!(!reading.is_finished());
        close();
        let closed = Instant::now();
        loop {
            let left = (!reading.is_finished(), !self.writing.is_finished());
            if left == (false, false) {
                return;
            }
            let waited = closed.elapsed();
            assert!(waited < WAIT, "still waiting (read, write): {left:?}");
            thread::sleep(Duration::from_millis(5));
        }
    }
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
    let mut reader = streams.reader;
    let stuck = Stuck::behind(streams.writer);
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
        stuck.assert_waiting();
    }
    stuck.assert_closing_ends_it(streams.close, reading);
}

/// The same for the board's end, which has no TLS of its own.
#[test]
fn closing_an_arrival_ends_its_waiting_read_and_write() {
    let listener = Listener::bind(0, ["board.test".to_string()]).expect("bind");
    let port = listener.local_addr().expect("address").port();
    let (send, arrived) = channel();
    let send = Mutex::new(send);
    thread::spawn(move || listener.run(move |arrival| drop(send.lock().unwrap().send(arrival))));
    let mut caller = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    let request = "GET /v1/link HTTP/1.1\r\nHost: board.test\r\nConnection: Upgrade\r\nUpgrade: tsk-link\r\n\r\n";
    caller.write_all(request.as_bytes()).expect("send");
    let streams = arrived.recv_timeout(WAIT).expect("arrives").streams;
    let mut reader = streams.reader;
    let reading = thread::spawn(move || drop(reader.read(&mut [0])));
    Stuck::behind(streams.writer).assert_closing_ends_it(streams.close, reading);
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
