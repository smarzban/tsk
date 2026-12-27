//! A Home and the devices that join it, in one process. Only the network is left out: a stream
//! leads from `tsk join` straight to where the listener would hand it over.

use std::fs;
use std::io::pipe;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::Value;

use super::link::{serve, Board, News};
use super::*;
use crate::cli::join::{self, join, read_code, undialled, Joined, Opened, Route};
use crate::devices::{read_home, HOME_FILE, PAIRING_FILE};
use crate::transport::{
    connect, prove, CallError, Claim, Connection, DialError, Hello, Home, RefuseAll, Streams,
};

const WAIT: Duration = Duration::from_secs(20);

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "tsk-serve-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        Self(dir)
    }

    fn pair(&self, name: &str, role: Role) -> PairingCode {
        pair(&self.0, name, role, true).expect("a code").code
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn words(line: &str) -> Vec<String> {
    line.split(' ').map(str::to_string).collect()
}

fn route(url: &str) -> Route {
    let args = ["tsk", "join", url].map(str::to_string);
    join::parse(&args).expect("route").route.expect("route")
}

/// A stream to a server of `board`, and what happened to whoever is at the other end of it.
fn arrive(board: &Arc<Board>) -> (Streams, Receiver<String>) {
    let (caller_reads, home_writes) = pipe().expect("pipe");
    let (home_reads, caller_writes) = pipe().expect("pipe");
    let (send, news) = channel();
    let board = Arc::clone(board);
    thread::spawn(move || {
        let streams = Streams::new(home_reads, home_writes, || {});
        let told = Mutex::new(send.clone());
        let result = serve(&board, streams, None, |news| {
            let line = match news {
                News::Paired(device) => format!("paired {}", device.name),
                News::Connected(device) => format!("connected {}", device.name),
                News::Gone(device) => format!("gone {}", device.name),
            };
            let _ = told.lock().unwrap().send(line);
        });
        if let Err(HomeError::Refused { code, .. }) = result {
            let _ = send.send(code.to_string());
        }
    });
    (Streams::new(caller_reads, caller_writes, || {}), news)
}

/// `tsk join` from `device`, over a line to `board`.
fn joins(
    device: &Dir,
    board: &Arc<Board>,
    url: &str,
    replace: bool,
    code: &str,
) -> Result<Joined, HomeError> {
    let typed = format!("{code}\n");
    join(
        &route(url),
        replace,
        &device.0,
        || read_code(&mut typed.as_bytes()),
        |_| {
            Ok(Opened {
                streams: arrive(board).0,
                said: None,
                timeout: WAIT,
            })
        },
    )
}

fn code_of<T: std::fmt::Debug>(result: Result<T, HomeError>) -> &'static str {
    match result {
        Err(HomeError::Refused { code, .. }) => code,
        other => panic!("{other:?}"),
    }
}

/// Go in as the device that `device` was paired as.
fn goes_in(device: &Dir, board: &Arc<Board>) -> (Result<Connection, String>, Receiver<String>) {
    let own = read_home(&device.0).expect("read").expect("paired");
    let (streams, news) = arrive(board);
    let claim = Claim::Device {
        id: own.device_id,
        home: Home {
            id: own.home_id.clone(),
            generation: own.board_generation,
        },
    };
    let link = prove(streams, claim, own.token, WAIT)
        .map_err(|error| error.to_string())
        .and_then(|(streams, home, _)| {
            let hello = Hello::new(EnvId::parse("laptop-11111111").expect("id"), &[]);
            let link = connect(streams, &hello, Some(&home.id), RefuseAll, WAIT);
            link.map_err(|error| error.to_string())
        });
    (link, news)
}

const URL: &str = "https://home.example.ts.net:18443";

#[test]
fn a_joined_machine_keeps_what_home_decided_and_every_way_there() {
    let (home, laptop) = (Dir::new(), Dir::new());
    let code = home.pair("laptop", Role::Editor);
    let board = Board::open(&home.0).expect("board");
    let first = joins(&laptop, &board, URL, false, &code.shown().to_lowercase());
    let first = first.expect("joined");
    assert!(first.paired);
    let device = &first.device;
    assert_eq!(
        (device.name.as_str(), device.role, device.runner),
        ("laptop", Role::Editor, false)
    );
    let kept = read_home(&laptop.0).expect("read").expect("kept");
    assert_eq!(kept.home_id, home_id(&home.0).expect("id"));
    let generation = TaskStore::new(&home.0).ensure_board_generation();
    assert_eq!(Ok(kept.board_generation), generation);
    assert_eq!(
        (kept.device_id, &kept.urls[..]),
        (device.device, &[URL.to_string()][..])
    );
    let known = devices(&home.0).expect("read");
    assert_eq!(known.len(), 1);
    assert_ne!(known[0].digest, kept.token, "Home has no token");

    // Another way to the same Home needs no code, and is kept once.
    let second = "https://box.example.net";
    for _ in 0..2 {
        let again = joins(&laptop, &board, second, false, "never asked");
        assert!(!again.expect("the same Home").paired);
    }
    let now = read_home(&laptop.0).expect("read").expect("kept");
    assert_eq!(now.urls, [URL, second]);
    assert_eq!((now.token, now.device_id), (kept.token, kept.device_id));

    let (link, news) = goes_in(&laptop, &board);
    let link = link.expect("in");
    assert_eq!(link.call("ping", Value::Null, WAIT), Ok(Value::Null));
    // Nothing of the board is served yet, not even to its owner.
    let refused = link.call("board-load", Value::Null, WAIT);
    assert!(matches!(refused, Err(CallError::Refused(error)) if error.code == "unknown-method"));
    drop(link);
    let lines: Vec<String> = news.iter().collect();
    assert_eq!(lines, ["connected laptop", "gone laptop"]);
}

#[test]
fn a_machine_never_goes_in_at_another_home() {
    let (home, other, laptop) = (Dir::new(), Dir::new(), Dir::new());
    let code = home.pair("laptop", Role::Worker);
    let board = Board::open(&home.0).expect("board");
    joins(&laptop, &board, URL, false, &code.shown()).expect("joined");
    let before = fs::read(laptop.0.join(HOME_FILE)).expect("read");

    let code = other.pair("laptop", Role::Owner);
    let elsewhere = Board::open(&other.0).expect("board");
    let refused = joins(&laptop, &elsewhere, URL, false, &code.shown());
    assert_eq!(code_of(refused), "wrong-home");
    let after = fs::read(laptop.0.join(HOME_FILE)).expect("read");
    assert_eq!(after, before, "nothing of the first Home is lost");

    // Unless that is what the person asks for.
    let moved = joins(&laptop, &elsewhere, URL, true, &code.shown()).expect("paired anew");
    assert!(moved.paired);
    let now = read_home(&laptop.0).expect("read").expect("kept");
    assert_eq!(now.home_id, home_id(&other.0).expect("id"));
    assert_eq!(now.urls, [URL]);
}

#[test]
fn a_code_ends_after_five_wrong_ones_after_ten_minutes_and_after_its_use() {
    let (home, laptop) = (Dir::new(), Dir::new());
    let board = Board::open(&home.0).expect("board");
    let wrong = PairingCode::random().expect("code").shown();
    let tries = |code: &str| joins(&laptop, &board, URL, false, code);
    assert_eq!(code_of(tries(&wrong)), "no-pairing", "none is open");

    let code = home.pair("laptop", Role::Editor).shown();
    // What is no code at all costs none of the tries.
    for typed in ["", "laptop", &code[1..]] {
        assert_eq!(code_of(tries(typed)), "invalid-code");
    }
    for _ in 0..5 {
        assert_eq!(code_of(tries(&wrong)), "wrong-code");
    }
    assert_eq!(
        code_of(tries(&code)),
        "no-pairing",
        "the right one, too late"
    );

    let code = home.pair("laptop", Role::Editor).shown();
    let path = home.0.join(PAIRING_FILE);
    let mut open: Value = serde_json::from_slice(&fs::read(&path).expect("read")).expect("json");
    let (now, expires) = (unix_now(), open["expires"].as_u64().expect("a time"));
    assert!((now + 590..=now + 600).contains(&expires), "ten minutes");
    open["expires"] = now.into();
    fs::write(&path, open.to_string()).expect("write");
    assert_eq!(code_of(tries(&code)), "no-pairing", "expired");

    let code = home.pair("laptop", Role::Editor).shown();
    for _ in 0..4 {
        assert_eq!(code_of(tries(&wrong)), "wrong-code");
    }
    tries(&code).expect("the fifth is right");
    let phone = Dir::new();
    let again = joins(&phone, &board, URL, false, &code);
    assert_eq!(code_of(again), "no-pairing", "used");
    assert!(read_home(&phone.0).expect("read").is_none());
    assert_eq!(devices(&home.0).expect("read").len(), 1);
}

#[test]
fn a_revoked_device_is_dropped_and_stays_out() {
    let (home, laptop) = (Dir::new(), Dir::new());
    let board = Board::open(&home.0).expect("board");
    let phone = Dir::new();
    for (device, name) in [(&laptop, "laptop"), (&phone, "phone")] {
        let code = home.pair(name, Role::Editor);
        joins(device, &board, URL, false, &code.shown()).expect("joined");
    }
    let (link, _news) = goes_in(&laptop, &board);
    let (other, _news) = goes_in(&phone, &board);
    let (link, other) = (link.expect("in"), other.expect("in"));
    assert_eq!(code_of(revoke(&home.0, "tablet")), "unknown-device");
    revoke(&home.0, "laptop").expect("revoked");
    // Before anything noticed: what it asks for from now on is refused.
    match link.call("ping", Value::Null, WAIT) {
        Err(CallError::Refused(error)) => assert_eq!(error.code, "revoked"),
        Err(CallError::Closed(_)) => {}
        other => panic!("{other:?}"),
    }
    assert!(link.ended_within(WAIT).is_some());
    assert_eq!(other.call("ping", Value::Null, WAIT), Ok(Value::Null));
    let (refused, _) = goes_in(&laptop, &board);
    assert_eq!(refused.err().as_deref(), Some("this device was revoked"));
    let rejoin = |replace, code: &str| joins(&laptop, &board, URL, replace, code);
    assert_eq!(code_of(rejoin(false, "")), "revoked");
    assert_eq!(code_of(revoke(&home.0, "laptop")), "unknown-device");
    // The way back is a new code.
    let code = home.pair("laptop", Role::ReadOnly);
    let back = rejoin(true, &code.shown()).expect("paired anew");
    assert_eq!(back.device.role, Role::ReadOnly);
}

/// The tasks a device knows are not the ones of a board that was restored.
#[test]
fn a_restored_board_lets_nobody_in_until_they_pair_again() {
    let (home, laptop) = (Dir::new(), Dir::new());
    let board = Board::open(&home.0).expect("board");
    let code = home.pair("laptop", Role::Editor);
    joins(&laptop, &board, URL, false, &code.shown()).expect("joined");
    let (link, _news) = goes_in(&laptop, &board);
    let link = link.expect("in");
    let store = TaskStore::new(&home.0);
    let restored = store.locked_transition(|state| {
        state.set_board_generation(uuid::Uuid::new_v4());
        Ok(())
    });
    restored.expect("save");
    assert!(link.ended_within(WAIT).is_some());
    let refused = joins(&laptop, &board, URL, false, "");
    assert_eq!(code_of(refused), "board-restored");
}

#[test]
fn a_code_is_only_made_at_a_terminal_and_not_for_a_name_in_use() {
    let (home, laptop) = (Dir::new(), Dir::new());
    let refused = pair(&home.0, "laptop", Role::Owner, false).map(|_| ());
    assert_eq!(code_of(refused), "needs-terminal");
    assert!(!home.0.exists());
    let board = Board::open(&home.0).expect("board");
    let first = home.pair("laptop", Role::Editor);
    // Another code takes its place.
    let second = home.pair("laptop", Role::Worker);
    let old = joins(&laptop, &board, URL, false, &first.shown());
    assert_eq!(code_of(old), "wrong-code");
    joins(&laptop, &board, URL, false, &second.shown()).expect("joined");
    let taken = pair(&home.0, "laptop", Role::Editor, true).map(|_| ());
    assert_eq!(code_of(taken), "device-exists");
}

/// A Home that is not reached safely gets nothing, and the machine keeps what it had.
#[test]
fn a_way_that_is_not_safe_is_not_taken() {
    let laptop = Dir::new();
    for (error, code) in [
        (DialError::Redirected(302), "redirected"),
        (DialError::Tls("UnknownIssuer".into()), "not-secure"),
        (DialError::Refused(403), "unreachable"),
        (DialError::NotTsk, "unreachable"),
        (DialError::UnsupportedCpu, "unsupported"),
    ] {
        let typed = PairingCode::random().map_err(HomeError::crypto);
        let refused = join(
            &route(URL),
            false,
            &laptop.0,
            || typed,
            |_| Err(undialled(&error)),
        );
        assert_eq!(code_of(refused), code);
        assert!(!laptop.0.join(HOME_FILE).exists());
    }
}

/// The real dial: what answers has no certificate for the name.
#[test]
fn a_server_without_a_certificate_hears_no_claim() {
    let laptop = Dir::new();
    let listener = std::net::TcpListener::bind("localhost:0").expect("bind");
    let port = listener.local_addr().expect("address").port();
    let heard = thread::spawn(move || {
        let (mut socket, _) = listener.accept().expect("caller");
        let mut heard = vec![0; 4096];
        let read = std::io::Read::read(&mut socket, &mut heard).expect("hello");
        let _ = std::io::Write::write_all(&mut socket, b"HTTP/1.1 101 Switching Protocols\r\n\r\n");
        heard.truncate(read);
        heard
    });
    let code = PairingCode::random().map_err(HomeError::crypto);
    let there = route(&format!("https://localhost:{port}"));
    let refused = join(&there, false, &laptop.0, || code, join::open);
    assert_eq!(code_of(refused), "not-secure");
    let heard = heard.join().expect("server");
    assert_eq!(heard[0], 0x16, "a TLS handshake, not a request");
    assert!(!String::from_utf8_lossy(&heard).contains("tsk_auth"));
}

#[test]
fn join_takes_a_safe_address_and_never_a_code() {
    let parse = |line: &str| join::parse(&words(line));
    for line in [
        "tsk join",
        "tsk join http://home.ts.net",
        "tsk join home.ts.net",
        "tsk join https://user:pw@home.ts.net",
        "tsk join https://home.ts.net/other",
        "tsk join https://home.ts.net --ssh box",
        "tsk join https://home.ts.net --tsk /bin/tsk",
        "tsk join https://home.ts.net --insecure",
        "tsk join --ssh=-oProxyCommand=id",
        "tsk join --ssh box --tsk a;b",
        "tsk join --ssh box --ssh box",
    ] {
        assert!(parse(line).is_err(), "{line}");
    }
    for line in [
        "tsk join https://home.ts.net --code ABCD-EFGH",
        "tsk join https://home.ts.net --code=ABCD-EFGH",
        "tsk join https://home.ts.net ABCD-EFGH",
        "tsk join https://home.ts.net --pin=ABCD-EFGH",
        "tsk join --ssh box ABCD-EFGH",
    ] {
        let error = parse(line).expect_err(line);
        assert!(!error.contains("ABCD"), "{line}: {error}");
    }
    let ssh = parse("tsk join --ssh sam@box --tsk ~/bin/tsk --replace").expect("parse");
    assert!(ssh.replace);
    let Some(Route::Ssh(ssh)) = ssh.route else {
        panic!("{ssh:?}");
    };
    assert_eq!(
        (ssh.destination.as_str(), ssh.tsk.as_deref()),
        ("sam@box", Some("~/bin/tsk"))
    );
    let https = parse("tsk join HTTPS://Home.ts.net/").expect("parse");
    assert_eq!(
        https.route.expect("route").to_string(),
        "https://home.ts.net"
    );
}

#[test]
fn serve_takes_one_action_with_its_own_flags() {
    let parse = |line: &str| parse(&words(line));
    for (line, action) in [
        (
            "tsk serve --tailscale-serve",
            ServeAction::Tailscale {
                https: 18443,
                port: 0,
            },
        ),
        (
            "tsk serve --tailscale-serve --https-port 9443 --port=7000",
            ServeAction::Tailscale {
                https: 9443,
                port: 7000,
            },
        ),
        ("tsk serve --stdio", ServeAction::Stdio),
        (
            "tsk serve pair --name laptop --role read-only",
            ServeAction::Pair {
                name: "laptop".into(),
                role: Role::ReadOnly,
            },
        ),
        ("tsk serve devices --json", ServeAction::Devices),
        (
            "tsk serve revoke laptop",
            ServeAction::Revoke {
                name: "laptop".into(),
            },
        ),
    ] {
        assert_eq!(parse(line).expect(line).action, Some(action), "{line}");
    }
    for line in [
        "tsk serve",
        "tsk serve --port 7000",
        "tsk serve --tailscale-serve --stdio",
        "tsk serve --tailscale-serve --https-port 0",
        "tsk serve --tailscale-serve --https-port 65536",
        "tsk serve --tailscale-serve --port +1",
        "tsk serve --tailscale-serve --json",
        "tsk serve --stdio --port 1",
        "tsk serve pair --name laptop",
        "tsk serve pair --role editor",
        "tsk serve pair --name laptop --role admin",
        "tsk serve pair --name lap/top --role editor",
        "tsk serve pair laptop --name laptop --role editor",
        "tsk serve revoke",
        "tsk serve revoke a b",
        "tsk serve devices all",
        "tsk serve unknown",
        "tsk serve --host 0.0.0.0 --tailscale-serve",
    ] {
        assert!(parse(line).is_err(), "{line}");
    }
}
