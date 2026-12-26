//! What is refused before anyone proved who they are, on both sides.

use std::net::TcpListener;
use std::sync::Arc;

use super::front::{on_localhost, plain_front, secure_front_with, LOCALHOST, OTHER_NAME};
use super::*;

const HOST: &str = "board.example.ts.net:8443";

/// Send `request` as it is and give back everything that is answered.
fn ask(port: u16, request: &str) -> String {
    let mut socket = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    socket.set_read_timeout(Some(WAIT)).expect("timeout");
    socket.write_all(request.as_bytes()).expect("send");
    let mut answer = String::new();
    socket.read_to_string(&mut answer).expect("answer");
    answer
}

/// A listener for [`HOST`], and the links that arrive there.
fn listening(limits: Limits) -> (u16, Receiver<Arrival>) {
    let bound = Listener::bind_with(0, [HOST.to_string()], limits);
    running(bound.expect("bind"))
}

fn running(listener: Listener) -> (u16, Receiver<Arrival>) {
    let address = listener.local_addr().expect("address");
    assert!(address.ip().is_loopback());
    let (send, arrived) = channel();
    let send = Mutex::new(send);
    thread::spawn(move || {
        listener.run(move |arrival| {
            let _ = send.lock().unwrap().send(arrival);
        })
    });
    (address.port(), arrived)
}

/// Ask for a link properly and keep the socket.
fn call(port: u16) -> TcpStream {
    let mut socket = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    let asked = socket.write_all(request(GET, HOST, "").as_bytes());
    asked.expect("send");
    socket
}

/// The start of what a caller is told that said nothing yet.
fn told(port: u16) -> [u8; 12] {
    let mut socket = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    socket.set_read_timeout(Some(WAIT)).expect("timeout");
    let mut answer = [0; 12];
    socket.read_exact(&mut answer).expect("answer");
    answer
}

/// Whether anyone connected to `listener`, which accepts only here. They wait there in the order
/// they came, so whoever did is in front of this call's own.
fn somebody_came_to(listener: &TcpListener) -> bool {
    let address = listener.local_addr().expect("address");
    let last = TcpStream::connect(address).expect("connect");
    let (_, first) = listener.accept().expect("accept");
    first != last.local_addr().expect("address")
}

const ROOMY: Limits = Limits {
    handshake: WAIT,
    pending: 32,
};

fn request(start: &str, host: &str, more: &str) -> String {
    format!("{start}\r\nHost: {host}\r\nConnection: Upgrade\r\nUpgrade: tsk-link\r\n{more}\r\n")
}

const GET: &str = "GET /v1/link HTTP/1.1";

#[test]
fn a_request_that_is_no_link_of_ours_is_refused() {
    let (port, arrived) = listening(ROOMY);
    let long = format!("Pad: {}\r\n", "a".repeat(8 * 1024));
    let refused = [
        (
            "funnel",
            403,
            request(GET, HOST, "tailscale-funnel-request: ?1\r\n"),
        ),
        (
            "browser",
            403,
            request(GET, HOST, "origin: https://board.example.ts.net:8443\r\n"),
        ),
        ("empty origin", 403, request(GET, HOST, "Origin:\r\n")),
        ("another host", 421, request(GET, "evil.example", "")),
        (
            "another port",
            421,
            request(GET, "board.example.ts.net", ""),
        ),
        (
            "host as a prefix",
            421,
            request(GET, &format!("{HOST}.evil.example"), ""),
        ),
        (
            "two hosts",
            421,
            request(GET, HOST, "Host: evil.example\r\n"),
        ),
        (
            "no host",
            421,
            format!("{GET}\r\nConnection: Upgrade\r\nUpgrade: tsk-link\r\n\r\n"),
        ),
        ("long head", 431, request(GET, HOST, &long)),
        ("body", 400, request(GET, HOST, "Content-Length: 5\r\n")),
        (
            "chunks",
            400,
            request(GET, HOST, "Transfer-Encoding: chunked\r\n"),
        ),
        ("old http", 400, request("GET /v1/link HTTP/1.0", HOST, "")),
        ("another path", 404, request("GET / HTTP/1.1", HOST, "")),
        (
            "another method",
            405,
            request("POST /v1/link HTTP/1.1", HOST, ""),
        ),
        (
            "another protocol",
            426,
            request(GET, HOST, "").replace("tsk-link", "websocket"),
        ),
        ("no upgrade", 426, format!("{GET}\r\nHost: {HOST}\r\n\r\n")),
        (
            "upgrade not in connection",
            426,
            format!("{GET}\r\nHost: {HOST}\r\nUpgrade: tsk-link\r\n\r\n"),
        ),
        (
            "connection for something else",
            426,
            request(GET, HOST, "").replace("Connection: Upgrade", "Connection: keep-alive"),
        ),
    ];
    for (what, status, request) in refused {
        let answer = ask(port, &request);
        assert!(
            answer.starts_with(&format!("HTTP/1.1 {status} ")),
            "{what}: {answer}"
        );
    }
    assert!(arrived.try_recv().is_err());
    // Its streams have to go before the caller hears the end of them.
    let accepted =
        thread::spawn(move || (arrived.recv_timeout(WAIT).expect("arrives").streams.close)());
    let answer = ask(port, &request(GET, &HOST.to_uppercase(), ""));
    assert!(answer.starts_with("HTTP/1.1 101 "), "{answer}");
    accepted.join().expect("accepted");
}

#[test]
fn a_caller_that_trickles_its_request_is_hung_up_on() {
    let (port, _) = listening(Limits {
        handshake: Duration::from_millis(300),
        ..ROOMY
    });
    let mut socket = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    let started = Instant::now();
    // Each byte comes well within the limit. All of them together do not.
    while socket.write_all(b"a").is_ok() {
        assert!(started.elapsed() < WAIT, "still listened to");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn callers_that_prove_nothing_have_few_places_and_give_them_back() {
    let (port, arrived) = listening(Limits {
        pending: 2,
        ..ROOMY
    });
    let arrives = || (call(port), arrived.recv_timeout(WAIT).expect("arrives"));
    // The place is taken for as long as whoever got the link holds on to it.
    let (first, _second) = (arrives(), arrives());
    assert_eq!(&told(port), b"HTTP/1.1 503");
    drop(first);
    let _third = arrives();
}

/// The limit a board really has, through the constructor it is made with.
#[test]
fn a_board_has_32_places_for_callers_that_prove_nothing() {
    let listener = Listener::bind(0, [HOST.to_string()]).expect("bind");
    let (port, arrived) = running(listener);
    let arrives = |_| (call(port), arrived.recv_timeout(WAIT).expect("arrives"));
    let mut held: Vec<_> = (0..32).map(arrives).collect();
    assert_eq!(&told(port), b"HTTP/1.1 503");
    held.pop();
    held.push(arrives(0));
}

/// Some send their hello right behind the request, in the same packet.
#[test]
fn what_follows_the_request_belongs_to_the_link() {
    let listener = Listener::bind(0, [HOST.to_string()]).expect("bind");
    let port = listener.local_addr().expect("address").port();
    let board = Board::serve(listener);
    let hello = json!({"tsk_hello": hello("laptop")});
    let mut socket = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    let sent = format!("{}{hello}\n", request(GET, HOST, ""));
    socket.write_all(sent.as_bytes()).expect("send");
    let link = board.arrived.recv_timeout(WAIT).expect("the link arrives");
    assert_eq!(link.hello().machine_id.as_str(), "laptop");
}

#[test]
fn only_an_https_address_of_a_name_is_dialled() {
    for url in [
        "http://board.example.ts.net",
        "ws://board.example.ts.net",
        "board.example.ts.net",
        "//board.example.ts.net",
        "",
        "https://",
        "https://:8443",
        "https://127.0.0.1",
        "https://[::1]:8443",
        "https://board.example.ts.net:0",
        "https://board.example.ts.net:+443",
        "https://board.example.ts.net:65536",
        "https://board.example.ts.net:",
        "https://board.example.ts.net/v2",
        "https://board.example.ts.net?next=x",
        "https://user:secret@board.example.ts.net",
        "https://board.example.ts.net\r\nOrigin: x",
        "https://board example",
    ] {
        let refused = LinkUrl::parse(url);
        assert!(
            matches!(refused, Err(DialError::BadUrl(_))),
            "{url:?}: {refused:?}"
        );
    }
    for (url, shown) in [
        (
            "https://Board.Example.ts.net/",
            "https://board.example.ts.net",
        ),
        (
            "HTTPS://board.example.ts.net:443",
            "https://board.example.ts.net",
        ),
        (
            "https://board.example.ts.net:8443",
            "https://board.example.ts.net:8443",
        ),
    ] {
        assert_eq!(LinkUrl::parse(url).expect(url).to_string(), shown);
    }
}

/// Answer every request with `answer`.
fn answering(answer: String) -> Front {
    secure_front(move |mut streams| {
        Head::read(&mut streams.reader).expect("request");
        let _ = streams.writer.write_all(answer.as_bytes());
        drop(streams.writer);
        let _ = io::copy(&mut streams.reader, &mut io::sink());
    })
}

fn dial_error(front: &Front, tls: &Tls) -> DialError {
    dial(&front.url(), tls, WAIT).err().expect("no link")
}

#[test]
fn a_redirect_is_reported_and_not_followed() {
    let elsewhere = on_localhost();
    let port = elsewhere.local_addr().expect("address").port();
    for status in [301, 302, 303, 307, 308] {
        let front = answering(format!(
            "HTTP/1.1 {status} Elsewhere\r\nLocation: https://localhost:{port}/v1/link\r\nContent-Length: 0\r\n\r\n"
        ));
        assert_eq!(
            dial_error(&front, &Tls::for_tests()),
            DialError::Redirected(status)
        );
    }
    assert!(!somebody_came_to(&elsewhere));
}

#[test]
fn an_answer_that_is_no_upgrade_to_tsk_makes_no_link() {
    let head = |start: &str, upgrade: &str| {
        format!("{start}\r\nConnection: Upgrade\r\nUpgrade: {upgrade}\r\n\r\n")
    };
    let endless = format!(
        "HTTP/1.1 101 Switching Protocols\r\nPad: {}",
        "a".repeat(8 * 1024)
    );
    for (answer, error) in [
        (
            head("HTTP/1.1 403 Forbidden", "tsk-link"),
            DialError::Refused(403),
        ),
        (head("HTTP/1.1 200 OK", "tsk-link"), DialError::Refused(200)),
        (
            head("HTTP/1.1 101 Switching Protocols", "websocket"),
            DialError::NotTsk,
        ),
        (
            head("HTTP/1.0 101 Switching Protocols", "tsk-link"),
            DialError::NotTsk,
        ),
        (
            "HTTP/1.1 101 Switching Protocols\r\n\r\n".into(),
            DialError::NotTsk,
        ),
        (
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: tsk-link\r\n\r\n".into(),
            DialError::NotTsk,
        ),
        ("SSH-2.0-OpenSSH_9.9\r\n\r\n".into(), DialError::NotTsk),
        (endless, DialError::NotTsk),
    ] {
        let front = answering(answer.clone());
        assert_eq!(dial_error(&front, &Tls::for_tests()), error, "{answer}");
    }
}

#[test]
fn a_server_that_does_not_prove_its_name_gets_no_request() {
    let reached = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&reached);
    let front = secure_front(move |mut streams| {
        if Head::read(&mut streams.reader).is_ok() {
            count.fetch_add(1, Ordering::SeqCst);
        }
    });
    // The authorities built into tsk do not know the one that signed this certificate.
    let public = Tls::new().expect("tls");
    let strange = dial_error(&front, &public);
    assert!(
        matches!(&strange, DialError::Tls(why) if why.contains("UnknownIssuer")),
        "{strange:?}"
    );
    let misnamed = secure_front_with(OTHER_NAME, b"http/1.1", |_| {});
    let misnamed = dial_error(&misnamed, &Tls::for_tests());
    assert!(
        matches!(&misnamed, DialError::Tls(why) if why.contains("not valid for name")),
        "{misnamed:?}"
    );
    let only_http2 = secure_front_with(LOCALHOST, b"h2", |_| {});
    assert!(matches!(
        dial_error(&only_http2, &Tls::for_tests()),
        DialError::Tls(_)
    ));
    let no_tls = plain_front(|mut socket| {
        let _ = socket.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n");
        let _ = io::copy(&mut socket, &mut io::sink());
    });
    assert!(matches!(
        dial_error(&no_tls, &Tls::for_tests()),
        DialError::Tls(_)
    ));
    assert_eq!(reached.load(Ordering::SeqCst), 0);
}

#[test]
fn a_server_that_says_nothing_is_given_up() {
    let silent = plain_front(|mut socket| {
        let _ = io::copy(&mut socket, &mut io::sink());
    });
    let mute = secure_front(|mut streams| {
        let _ = io::copy(&mut streams.reader, &mut io::sink());
    });
    let limit = Duration::from_millis(300);
    for front in [silent, mute] {
        let error = dial(&front.url(), &Tls::for_tests(), limit).err();
        assert_eq!(error, Some(DialError::TimedOut(limit)));
    }
}

/// Marks the process that the test below starts.
const PROXIED: &str = "TSK_TEST_PROXIED_DIAL";

/// Dials in a process of its own whose environment names a proxy for everything.
#[test]
fn a_proxy_in_the_environment_is_never_asked() {
    if std::env::var_os(PROXIED).is_some() {
        let (board, url) = served();
        talk(dial(&url, &Tls::for_tests(), WAIT).expect("dial"), &board);
        return;
    }
    let proxy = TcpListener::bind("127.0.0.1:0").expect("bind");
    let proxy_url = format!("http://{}", proxy.local_addr().expect("address"));
    let mut child = std::process::Command::new(std::env::current_exe().expect("this test"));
    child.args([
        "--exact",
        "upgrade::tests::refusals::a_proxy_in_the_environment_is_never_asked",
    ]);
    child.env(PROXIED, "1");
    for name in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        child.env(name, &proxy_url);
    }
    child.env_remove("NO_PROXY").env_remove("no_proxy");
    let output = child.output().expect("run");
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && said.contains("1 passed"),
        "{said}"
    );
    assert!(!somebody_came_to(&proxy));
}
