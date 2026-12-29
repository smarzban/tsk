//! A Home and the devices that join it, in one process. Only the network is left out: a stream
//! leads from `tsk join` straight to where the listener would hand it over.

use std::fs;
use std::io::{self, pipe, PipeWriter, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Value};

use super::link::{receive, serve, Board, Entry, Patience};
use super::log::Log;
use super::*;
use crate::cli::join::{self, join, open_with, read_code, Joined, Opened, Route};
use crate::devices::{
    read_home, with_join_lock, write_home, DEVICES_FILE, HOME_FILE, PAIRING_FILE,
};
use crate::transport::{
    connect, prove, CallError, Claim, Connection, DialError, Door, ExchangeGate, Hello, Home,
    RefuseAll, Streams,
};

const WAIT: Duration = Duration::from_secs(20);

mod rpc;
mod runner;
mod translated;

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

/// For a server that nobody reads.
fn quiet() -> Log {
    Log::to(io::sink(), io::sink())
}

/// A stream to a server of `board`, and what happened to whoever is at the other end of it.
fn arrive(board: &Arc<Board>) -> (Streams, Receiver<String>) {
    arrive_by(board, |writer| writer)
}

/// [`arrive`], where what the caller sends goes through `by`.
fn arrive_by<W: Write + Send + 'static>(
    board: &Arc<Board>,
    by: impl FnOnce(PipeWriter) -> W,
) -> (Streams, Receiver<String>) {
    arrive_at(board, Some(AT), by)
}

/// [`arrive_by`], at a server that has another address, or none.
fn arrive_at<W: Write + Send + 'static>(
    board: &Arc<Board>,
    served: Option<&str>,
    by: impl FnOnce(PipeWriter) -> W,
) -> (Streams, Receiver<String>) {
    let served = served.map(str::to_string);
    let (caller_reads, home_writes) = pipe().expect("pipe");
    let (home_reads, caller_writes) = pipe().expect("pipe");
    let (send, news) = channel();
    let board = Arc::clone(board);
    thread::spawn(move || {
        let streams = Streams::new(home_reads, home_writes, || {});
        let told = Mutex::new(send.clone());
        let result = serve(&board, streams, served.as_deref(), (), |news| {
            let _ = told.lock().unwrap().send(news.line());
        });
        if let Err(HomeError::Refused { code, .. }) = result {
            let _ = send.send(code.to_string());
        }
    });
    let streams = Streams::new(caller_reads, by(caller_writes), || {});
    (streams, news)
}

/// Does `then` right before the caller's proof goes out: Home has said who it is by now, and has
/// not heard from the caller that it is a device.
struct BeforeProof<F>(PipeWriter, Option<F>);

impl<F: FnOnce()> Write for BeforeProof<F> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.starts_with(b"{\"proof\"") {
            self.1.take().expect("one proof")();
        }
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Loses everything once it is told to, as a network does that is gone.
struct Lossy(PipeWriter, Arc<AtomicBool>);

impl Write for Lossy {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.1.load(Ordering::SeqCst) {
            return Ok(bytes.len());
        }
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Someone holds the terminal, for as long as the sender is there.
struct Stuck(Receiver<()>);

impl Write for Stuck {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let _ = self.0.recv();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Says when it goes.
struct Held(Arc<AtomicBool>);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn eventually(what: &str, done: impl Fn() -> bool) {
    let asked = Instant::now();
    while !done() {
        assert!(asked.elapsed() < WAIT, "never: {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

/// Restore the board at `home` as it is, which gives it another history.
fn restore(home: &Path) {
    let store = TaskStore::new(home);
    let document = fs::read(store.state_file()).expect("read");
    let restored = store.restore_document(&document, SystemTime::now());
    restored.expect("restore");
}

/// `tsk join` from `device`, over a line to `board`.
fn joins(
    device: &Dir,
    board: &Arc<Board>,
    url: &str,
    replace: bool,
    code: &str,
) -> Result<Joined, HomeError> {
    let route = route(url);
    let Route::Https(there) = &route else {
        panic!("{url}");
    };
    let at = there.authority();
    let streams = || arrive_at(board, Some(&at), |writer| writer).0;
    joins_over(device, &route, replace, code, streams)
}

fn joins_over(
    device: &Dir,
    route: &Route,
    replace: bool,
    code: &str,
    streams: impl FnOnce() -> Streams,
) -> Result<Joined, HomeError> {
    let typed = format!("{code}\n");
    let open = |_: &Route| {
        Ok(Opened {
            streams: streams(),
            said: None,
            timeout: WAIT,
        })
    };
    let code = || read_code(&mut typed.as_bytes());
    join(route, replace, &device.0, code, open)
}

fn code_of<T: std::fmt::Debug>(result: Result<T, HomeError>) -> &'static str {
    match result {
        Err(HomeError::Refused { code, .. }) => code,
        other => panic!("{other:?}"),
    }
}

/// Go in as the device that `device` was paired as.
fn goes_in(device: &Dir, board: &Arc<Board>) -> (Result<Connection, AuthError>, Receiver<String>) {
    let (streams, news) = arrive(board);
    (goes_in_over(device, streams), news)
}

fn goes_in_over(device: &Dir, streams: Streams) -> Result<Connection, AuthError> {
    let own = read_home(&device.0).expect("read").expect("paired");
    let claim = Claim::Device {
        id: own.device_id,
        home: Home {
            id: own.home_id,
            generation: own.board_generation,
        },
    };
    let (streams, home, _) = prove(streams, claim, own.token, Some(AT), WAIT)?;
    let hello = Hello::new(EnvId::parse("laptop-11111111").expect("id"), &[]);
    Ok(connect(streams, &hello, Some(&home.id), RefuseAll, WAIT).expect("hello"))
}

/// The code that Home turned a device away with.
fn turned_away(result: Result<Connection, AuthError>) -> String {
    match result {
        Err(AuthError::Refused(error)) => error.code,
        other => panic!("{:?}", other.err()),
    }
}

const URL: &str = "https://home.example.ts.net:18443";
const AT: &str = "home.example.ts.net:18443";

#[test]
fn a_joined_machine_keeps_what_home_decided_and_every_way_there() {
    let (home, laptop) = (Dir::new(), Dir::new());
    let code = home.pair("laptop", Role::Editor);
    let board = Board::open(&home.0, quiet()).expect("board");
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

    // Nor does it cost the way over ssh, or that one the others.
    let ssh = words("tsk join --ssh sam@box --tsk ~/bin/tsk");
    let ssh = join::parse(&ssh).expect("parse").route.expect("route");
    let line = || arrive_at(&board, None, |writer| writer).0;
    joins_over(&laptop, &ssh, false, "", line).expect("the same Home");
    let third = "https://third.example.net";
    joins(&laptop, &board, third, false, "").expect("the same Home");
    let now = read_home(&laptop.0).expect("read").expect("kept");
    let kept_ssh = now.ssh.expect("the way over ssh");
    assert_eq!(
        (kept_ssh.destination.as_str(), kept_ssh.tsk.as_deref()),
        ("sam@box", Some("~/bin/tsk"))
    );
    assert_eq!(now.urls, [URL, second, third]);

    let (link, news) = goes_in(&laptop, &board);
    let link = link.expect("in");
    assert_eq!(link.call("ping", Value::Null, WAIT), Ok(Value::Null));
    // The document of the store is served to nobody.
    let refused = link.call("board-load", Value::Null, WAIT);
    assert!(matches!(refused, Err(CallError::Refused(error)) if error.code == "unknown-method"));
    drop(link);
    let lines: Vec<String> = news.iter().collect();
    assert_eq!(lines, ["connected laptop", "disconnected laptop"]);
}

#[test]
fn a_machine_never_goes_in_at_another_home() {
    let (home, other, laptop) = (Dir::new(), Dir::new(), Dir::new());
    let code = home.pair("laptop", Role::Worker);
    let board = Board::open(&home.0, quiet()).expect("board");
    joins(&laptop, &board, URL, false, &code.shown()).expect("joined");
    let before = fs::read(laptop.0.join(HOME_FILE)).expect("read");

    let code = other.pair("laptop", Role::Owner);
    let elsewhere = Board::open(&other.0, quiet()).expect("board");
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
    let board = Board::open(&home.0, quiet()).expect("board");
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
    let board = Board::open(&home.0, quiet()).expect("board");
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
    assert_eq!(turned_away(refused), "revoked");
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
    let board = Board::open(&home.0, quiet()).expect("board");
    let code = home.pair("laptop", Role::Editor);
    joins(&laptop, &board, URL, false, &code.shown()).expect("joined");
    let (link, _news) = goes_in(&laptop, &board);
    let link = link.expect("in");
    restore(&home.0);
    assert!(link.ended_within(WAIT).is_some());
    let refused = joins(&laptop, &board, URL, false, "");
    assert_eq!(code_of(refused), "board-restored");

    // A device that says it knows the restored board is not one that was paired with it.
    let mut own = read_home(&laptop.0).expect("read").expect("paired");
    let generation = TaskStore::new(&home.0).ensure_board_generation();
    own.board_generation = generation.expect("a generation");
    write_home(&laptop.0, &own).expect("write");
    let before = registry(&home);
    let (refused, news) = goes_in(&laptop, &board);
    assert_eq!(turned_away(refused), "board-restored");
    assert_eq!(news.iter().collect::<Vec<_>>(), ["not-let-in"]);
    assert_eq!(registry(&home), before, "not even seen");
}

fn registry(home: &Dir) -> [Option<Vec<u8>>; 2] {
    [DEVICES_FILE, PAIRING_FILE].map(|name| fs::read(home.0.join(name)).ok())
}

/// The restore comes while someone is on the way in. What they proved was for the board before.
#[test]
fn a_restore_during_the_proof_lets_nobody_in() {
    let (home, laptop, phone) = (Dir::new(), Dir::new(), Dir::new());
    let board = Board::open(&home.0, quiet()).expect("board");
    let known = home.pair("phone", Role::Editor);
    joins(&phone, &board, URL, false, &known.shown()).expect("joined");
    let code = home.pair("laptop", Role::Editor).shown();
    let midway = || {
        let home = home.0.clone();
        let then = move || restore(&home);
        arrive_by(&board, |writer| BeforeProof(writer, Some(then)))
    };
    let opened = devices(&home.0).expect("read");
    // The phone first: it knows the board as it is until then.
    let (streams, news) = midway();
    assert_eq!(turned_away(goes_in_over(&phone, streams)), "board-restored");
    assert_eq!(news.iter().collect::<Vec<_>>(), ["not-let-in"]);
    let refused = joins_over(&laptop, &route(URL), false, &code, || midway().0);
    assert_eq!(code_of(refused), "board-restored");
    assert!(read_home(&laptop.0).expect("read").is_none());
    assert_eq!(
        devices(&home.0).expect("read"),
        opened,
        "nobody new or seen"
    );
    // The code is good yet, for the board as it is now.
    joins(&laptop, &board, URL, false, &code).expect("joined");
    goes_in(&laptop, &board).0.expect("in");
}

/// The address leads to someone else, who passes it all on to the real Home. It is not kept, and
/// so nothing later goes through them either.
#[test]
fn the_address_of_a_relay_is_never_kept() {
    let (home, laptop) = (Dir::new(), Dir::new());
    let board = Board::open(&home.0, quiet()).expect("board");
    let code = home.pair("laptop", Role::Editor).shown();
    let evil = route("https://evil.example.ts.net:18443");
    let through = |route: &Route| joins_over(&laptop, route, false, &code, || arrive(&board).0);
    assert_eq!(code_of(through(&evil)), "wrong-code");
    assert!(!laptop.0.join(HOME_FILE).exists());
    assert!(devices(&home.0).expect("read").is_empty());
    joins(&laptop, &board, URL, false, &code).expect("joined");
    let before = fs::read(laptop.0.join(HOME_FILE)).expect("read");
    let ssh = words("tsk join --ssh sam@evil");
    let ssh = join::parse(&ssh).expect("parse").route.expect("route");
    for route in [&evil, &ssh] {
        assert_eq!(code_of(through(route)), "wrong-home", "{route}");
        let after = fs::read(laptop.0.join(HOME_FILE)).expect("read");
        assert_eq!(after, before, "{route}");
    }
}

/// Its caller was hung up on while Home looked at the registry.
#[test]
fn whoever_ran_out_of_time_uses_up_no_code_and_becomes_no_device() {
    let (home, laptop) = (Dir::new(), Dir::new());
    let board = Board::open(&home.0, quiet()).expect("board");
    let known = home.pair("laptop", Role::Editor);
    let known = joins(&laptop, &board, URL, false, &known.shown()).expect("joined");
    let code = home.pair("phone", Role::Editor);
    let later = || ExchangeGate::new(Instant::now() + WAIT);
    let at_home = Entry::new(&board).home().expect("home");
    let device = Claim::Device {
        id: known.device.device,
        home: at_home.clone(),
    };
    for claim in [Claim::Pairing, device] {
        let mut entry = Entry::new(&board);
        let digest = entry.digest(&claim, &at_home, Instant::now() + WAIT);
        let digest = digest.expect("asked");
        if claim == Claim::Pairing {
            assert_eq!(digest, code.digest().expect("digest"));
        }
        let before = registry(&home);
        let gate = later();
        assert!(gate.time_out());
        let refused = entry.admit(&claim, &at_home, &gate).expect_err("too late");
        assert_eq!(refused.code, "store-error");
        assert_eq!(registry(&home), before, "{claim:?}");
        // The same proof, had it been in time.
        let gate = later();
        entry.admit(&claim, &at_home, &gate).expect("in time");
        assert!(!gate.time_out());
    }
    assert_eq!(devices(&home.0).expect("read").len(), 2);
}

/// Another process has the registry and does not let go. Whoever waits for it is given up on, and
/// what they take up is free again while it still has it.
#[test]
fn a_registry_that_is_held_uses_up_no_code_and_no_place() {
    let (home, laptop) = (Dir::new(), Dir::new());
    let patience = Patience {
        auth: Duration::from_secs(2),
        beat: WAIT,
    };
    let board = Board::open_with(&home.0, quiet(), patience).expect("board");
    let code = home.pair("laptop", Role::Editor);
    let lock = fs::File::options()
        .write(true)
        .open(home.0.join("devices.lock"))
        .expect("the lock of the registry");
    let lock = Arc::new(lock);
    let (caller_reads, home_writes) = pipe().expect("pipe");
    let (home_reads, caller_writes) = pipe().expect("pipe");
    let gone = Arc::new(AtomicBool::new(false));
    let serving = {
        let (board, held) = (Arc::clone(&board), Held(Arc::clone(&gone)));
        let streams = Streams::new(home_reads, home_writes, || {});
        thread::spawn(move || serve(&board, streams, Some(AT), held, |_| {}))
    };
    let held = Arc::new(AtomicBool::new(false));
    let taken = {
        let (lock, held) = (Arc::clone(&lock), Arc::clone(&held));
        move || {
            lock.lock().expect("lock");
            held.store(true, Ordering::SeqCst);
        }
    };
    let writer = BeforeProof(caller_writes, Some(taken));
    let streams = Streams::new(caller_reads, writer, || {});
    let secret = code.secret().expect("secret");
    assert!(prove(streams, Claim::Pairing, secret, Some(AT), WAIT).is_err());
    assert!(held.load(Ordering::SeqCst), "it got as far as the proof");
    assert_eq!(code_of(serving.join().expect("ends")), "not-let-in");
    eventually("its place is free", || gone.load(Ordering::SeqCst));
    assert!(devices(&home.0).expect("read").is_empty());
    lock.unlock().expect("unlock");
    let board = Board::open(&home.0, quiet()).expect("board");
    joins(&laptop, &board, URL, false, &code.shown()).expect("the code is good yet");
}

/// Nobody reads what the server prints, and its links must not notice.
#[test]
fn a_terminal_that_is_held_keeps_no_link_waiting() {
    let (home, laptop) = (Dir::new(), Dir::new());
    let code = home.pair("laptop", Role::Editor);
    let first = Board::open(&home.0, quiet()).expect("board");
    joins(&laptop, &first, URL, false, &code.shown()).expect("joined");
    let ((release_out, out), (release_err, err)) = (channel(), channel());
    let board = Board::open(&home.0, Log::to(Stuck(out), Stuck(err))).expect("board");

    let (caller_reads, home_writes) = pipe().expect("pipe");
    let (home_reads, caller_writes) = pipe().expect("pipe");
    let come = |streams: Streams| {
        let gone = Arc::new(AtomicBool::new(false));
        let (board, held) = (Arc::clone(&board), Held(Arc::clone(&gone)));
        (
            thread::spawn(move || receive(&board, streams, AT, held)),
            gone,
        )
    };
    let (serving, _) = come(Streams::new(home_reads, home_writes, || {}));
    let link = goes_in_over(&laptop, Streams::new(caller_reads, caller_writes, || {}));
    let link = link.expect("in");
    // Far more than the lines that wait.
    let strangers = (0..200).map(|_| come(Streams::new(io::empty(), io::sink(), || {})));
    let strangers: Vec<_> = strangers.collect();
    eventually("every stranger is done with", || {
        strangers
            .iter()
            .all(|(serving, gone)| serving.is_finished() && gone.load(Ordering::SeqCst))
    });
    assert_eq!(link.call("ping", Value::Null, WAIT), Ok(Value::Null));
    revoke(&home.0, "laptop").expect("revoked");
    assert!(link.ended_within(WAIT).is_some());
    eventually("its link is done with", || serving.is_finished());
    let asked = Instant::now();
    board.end();
    board.log.finish();
    assert!(asked.elapsed() < Duration::from_secs(10));
    drop((release_out, release_err));
}

/// A device that went away without a word.
#[test]
fn a_device_that_falls_silent_is_dropped() {
    let (home, laptop) = (Dir::new(), Dir::new());
    let patience = Patience {
        auth: WAIT,
        beat: Duration::from_millis(500),
    };
    let board = Board::open_with(&home.0, quiet(), patience).expect("board");
    let code = home.pair("laptop", Role::Editor);
    joins(&laptop, &board, URL, false, &code.shown()).expect("joined");
    let lost = Arc::new(AtomicBool::new(false));
    let (streams, news) = arrive_by(&board, |writer| Lossy(writer, Arc::clone(&lost)));
    let link = goes_in_over(&laptop, streams).expect("in");
    let next = || news.recv_timeout(WAIT);
    assert_eq!(next().as_deref(), Ok("connected laptop"));
    // It says nothing of its own, but it answers.
    assert_eq!(link.ended_within(Duration::from_millis(2500)), None);
    lost.store(true, Ordering::SeqCst);
    assert_eq!(next().as_deref(), Ok("disconnected laptop"));
}

/// Who may come in is not known any more, so nobody may.
#[test]
fn a_registry_that_cannot_be_read_ends_every_link() {
    let (home, laptop) = (Dir::new(), Dir::new());
    let board = Board::open(&home.0, quiet()).expect("board");
    let code = home.pair("laptop", Role::Owner);
    joins(&laptop, &board, URL, false, &code.shown()).expect("joined");
    let (link, news) = goes_in(&laptop, &board);
    let link = link.expect("in");
    let registry = home.0.join(DEVICES_FILE);
    let good = fs::read(&registry).expect("read");
    fs::write(&registry, b"{\"version\":").expect("write");
    assert!(link.ended_within(WAIT).is_some());
    let lines: Vec<_> = news.iter().collect();
    assert_eq!(lines, ["connected laptop", "disconnected laptop"]);
    assert_eq!(turned_away(goes_in(&laptop, &board).0), "store-error");
    fs::write(&registry, good).expect("write");
    goes_in(&laptop, &board).0.expect("in again");
}

/// Codes and devices are for whoever sits at Home. Its owner on another machine does not.
#[test]
fn no_device_can_pair_list_or_revoke_not_even_the_owners() {
    let (home, laptop) = (Dir::new(), Dir::new());
    let board = Board::open(&home.0, quiet()).expect("board");
    let code = home.pair("laptop", Role::Owner);
    let joined = joins(&laptop, &board, URL, false, &code.shown()).expect("joined");
    assert_eq!(joined.device.role, Role::Owner);
    let link = goes_in(&laptop, &board).0.expect("in");
    home.pair("phone", Role::Editor);
    let before = registry(&home);
    assert!(before.iter().all(Option::is_some));
    let params = serde_json::json!({"name": "laptop", "role": "owner"});
    for method in [
        "pair",
        "revoke",
        "devices",
        "serve",
        "join",
        "serve/pair",
        "serve/revoke",
        "serve/devices",
        "serve-pair",
        "serve-revoke",
        "serve-devices",
        "devices/list",
        "devices/revoke",
        "tsk serve pair",
        "run",
    ] {
        match link.call(method, params.clone(), WAIT) {
            Err(CallError::Refused(error)) => assert_eq!(error.code, "unknown-method", "{method}"),
            other => panic!("{method}: {other:?}"),
        }
    }
    assert_eq!(registry(&home), before);
}

/// Nothing is asked of a person, or of Home, that a second `tsk join` would then throw away.
#[test]
fn only_one_join_runs_at_a_time() {
    let (home, laptop) = (Dir::new(), Dir::new());
    let board = Board::open(&home.0, quiet()).expect("board");
    let second = |replace| {
        let run = || {
            let code = || panic!("asked for a code");
            join(&route(URL), replace, &laptop.0, code, |_| {
                panic!("went there")
            })
        };
        with_join_lock(&laptop.0, run).expect("the first one has it")
    };
    assert_eq!(code_of(second(false)), "busy");
    assert!(!laptop.0.join(HOME_FILE).exists());
    let code = home.pair("laptop", Role::Editor);
    joins(&laptop, &board, URL, false, &code.shown()).expect("joined");
    let before = fs::read(laptop.0.join(HOME_FILE)).expect("read");
    for replace in [false, true] {
        assert_eq!(code_of(second(replace)), "busy");
        let after = fs::read(laptop.0.join(HOME_FILE)).expect("read");
        assert_eq!(after, before);
    }
}

/// It gets a token for the one Home here, which must not get a name or another one beside it by then.
#[test]
fn a_runner_is_enrolled_only_while_nobody_joins() {
    let (home, laptop) = (Dir::new(), Dir::new());
    let board = Board::open(&home.0, quiet()).expect("board");
    let code = home.pair("laptop", Role::Editor);
    joins(&laptop, &board, URL, false, &code.shown()).expect("joined");
    let enroll = || {
        let mut typed = io::Cursor::new("no code\n");
        let done = crate::cli::runner::enroll(&laptop.0, &mut typed, false);
        (done.map(drop), typed.position())
    };
    let (refused, read) = with_join_lock(&laptop.0, || enroll()).expect("the first one has it");
    assert_eq!(code_of(refused), "busy");
    assert_eq!(read, 0, "it asked for the code");
    assert_eq!(code_of(enroll().0), "invalid-code");
}

#[test]
fn a_log_prints_in_order_and_only_what_a_terminal_takes() {
    #[derive(Clone, Default)]
    struct Printed(Arc<Mutex<Vec<u8>>>);
    impl Write for Printed {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let (out, err) = (Printed::default(), Printed::default());
    let log = Log::to(out.clone(), err.clone());
    log.say("connected laptop");
    log.warn("a \u{1b}[2J stranger");
    log.say("disconnected laptop");
    log.finish();
    log.say("too late");
    let text = |printed: &Printed| String::from_utf8(printed.0.lock().unwrap().clone());
    let said = "connected laptop\ndisconnected laptop\n".to_string();
    assert_eq!(text(&out), Ok(said));
    let failed = text(&err).expect("text");
    assert!(failed.starts_with("tsk serve: a ") && failed.ends_with(" stranger\n"));
    assert!(!failed.contains('\u{1b}'), "{failed:?}");
}

#[test]
fn a_code_is_only_made_at_a_terminal_and_not_for_a_name_in_use() {
    let (home, laptop) = (Dir::new(), Dir::new());
    let refused = pair(&home.0, "laptop", Role::Owner, false).map(|_| ());
    assert_eq!(code_of(refused), "needs-terminal");
    assert!(!home.0.exists());
    let board = Board::open(&home.0, quiet()).expect("board");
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
            |there| open_with(there, |_, _| Err(error)),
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

/// The code may take minutes to type, and this machine is not joined yet.
#[test]
fn a_board_that_is_made_while_the_code_is_typed_is_not_hidden() {
    let home = Dir::new();
    let board = Board::open(&home.0, quiet()).expect("board");
    let device = Dir::new();
    let code = home.pair("laptop", Role::Editor);
    let typed = format!("{}\n", code.shown());
    let store = TaskStore::new(&device.0);
    let code = || {
        store
            .locked_transition(|state| {
                Ok(rpc::add(state, "mine", crate::domain::TaskScope::Global))
            })
            .expect("save");
        read_code(&mut typed.as_bytes())
    };
    let open = |_: &Route| {
        Ok(Opened {
            streams: arrive(&board).0,
            said: None,
            timeout: WAIT,
        })
    };
    match join(&route(URL), false, &device.0, code, open) {
        Err(HomeError::Refused { code, message }) => {
            assert_eq!(code, "has-a-board");
            assert!(message.contains("tsk serve revoke laptop"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert!(!device.0.join(HOME_FILE).exists());
    assert_eq!(store.load().expect("load").tasks().len(), 1);
}

/// A project gets its address when it is pushed for the first time, long after it was looked at.
#[test]
fn a_clone_is_matched_to_a_project_that_got_its_address_later() {
    let mut world = rpc::World::new();
    let app = Dir::new();
    fs::create_dir_all(&app.0).expect("directory");
    let git = |args: &[&str]| {
        let status = crate::process::git_command(&app.0).args(args).status();
        assert!(status.expect("git").success(), "{args:?}");
    };
    git(&["init", "--quiet"]);
    let key = app.0.to_string_lossy().into_owned();
    world.at_home(|state| rpc::add(state, "work", rpc::project(&key)));
    let first = world.client("phone", Role::Editor);
    first.read("ping");
    let origin = |world: &rpc::World| {
        let state = world.state();
        let record = state.projects().get(&key).cloned();
        record.and_then(|record| record.origin)
    };
    assert_eq!(origin(&world), None);
    let saved = world.state();

    git(&["remote", "add", "origin", "git@example.com:@acme/app.git"]);
    let clone = json!({"checkout": {
        "path": "/src/app",
        "origin": "example.com/@acme/app",
        "title": "app",
    }});
    let laptop = world.client("laptop", Role::Editor);
    assert!(origin(&world).is_some(), "with nothing else changed there");
    assert_eq!(world.state().tasks(), saved.tasks());
    let answer = laptop.ask("change", json!({ "changes": [clone] }));
    let answer = answer.expect("a checkout");
    assert_eq!(
        answer["targets"][0]["project"],
        json!(key),
        "and no second one"
    );
}
