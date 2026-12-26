use std::io::{pipe, BufRead};
use std::sync::mpsc::{channel, Sender};
use std::sync::Barrier;

use serde_json::json;

use super::*;
use crate::message::PROTOCOL;

const WAIT: Duration = Duration::from_secs(20);

fn id(id: &str) -> EnvId {
    EnvId::parse(id).expect("id")
}

fn hello(machine: &str) -> Hello {
    Hello::new(id(machine), &["echo"])
}

/// Two ends of one connection over a pair of pipes.
fn pipes() -> (Streams, Streams) {
    let (left_reads, right_writes) = pipe().expect("pipe");
    let (right_reads, left_writes) = pipe().expect("pipe");
    (
        Streams::new(left_reads, left_writes, || {}),
        Streams::new(right_reads, right_writes, || {}),
    )
}

/// Connect both ends of `streams`, the board serving `board` and the other machine `env`.
fn linked_over(
    (left, right): (Streams, Streams),
    board: impl Handler,
    env: impl Handler,
) -> (Connection, Connection) {
    let other = thread::spawn(move || {
        connect(right, &hello("devbox"), None, env, WAIT).expect("the other side connects")
    });
    let connection =
        connect(left, &hello("board"), Some(&id("devbox")), board, WAIT).expect("connects");
    (connection, other.join().expect("other side"))
}

fn linked(board: impl Handler, env: impl Handler) -> (Connection, Connection) {
    linked_over(pipes(), board, env)
}

/// A handler from a closure over requests.
struct Serve<F>(F);

impl<F> Handler for Serve<F>
where
    F: Fn(&Peer, &str, Value) -> Result<Value, RpcError> + Send + Sync + 'static,
{
    fn request(&self, peer: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
        (self.0)(peer, method, params)
    }
}

/// Answers one hello by hand and gives back the raw ends, for a peer that breaks the rules.
fn raw_peer() -> (Connection, impl BufRead, impl Write) {
    raw_peer_of(|_: &Peer, _: &str, _| Ok(Value::Null), WRITE_STALL)
}

fn raw_peer_of<F>(serve: F, stall: Duration) -> (Connection, impl BufRead, impl Write)
where
    F: Fn(&Peer, &str, Value) -> Result<Value, RpcError> + Send + Sync + 'static,
{
    raw_peer_at(serve, stall, HEARTBEAT)
}

fn raw_peer_at<F>(
    serve: F,
    stall: Duration,
    beat: Duration,
) -> (Connection, impl BufRead, impl Write)
where
    F: Fn(&Peer, &str, Value) -> Result<Value, RpcError> + Send + Sync + 'static,
{
    let (left_reads, mut raw_writes) = pipe().expect("pipe");
    let (raw_reads, left_writes) = pipe().expect("pipe");
    let frame = serde_json::to_string(&json!({"tsk_hello": hello("devbox")})).expect("hello");
    writeln!(raw_writes, "{frame}").expect("send hello");
    let patience = Patience {
        hello: WAIT,
        given_up: &|| false,
        stall,
        beat,
    };
    let connection = connect_with(
        Streams::new(left_reads, left_writes, || {}),
        &hello("board"),
        None,
        Serve(serve),
        patience,
    )
    .expect("connects");
    let mut raw_reads = BufReader::new(raw_reads);
    read_frame(&mut raw_reads, MAX_HELLO)
        .expect("read")
        .expect("our hello");
    (connection, raw_reads, raw_writes)
}

#[test]
fn both_sides_learn_who_answered() {
    let (board, env) = linked(RefuseAll, RefuseAll);
    assert_eq!(board.hello(), &hello("devbox"));
    assert_eq!(env.hello(), &hello("board"));
    assert_eq!((board.protocol(), env.protocol()), (1, 1));
}

/// Every request is inside the handler at once, so answers can only come back by id, and they
/// are let out in the opposite order of the calls.
#[test]
fn requests_overlap_and_each_gets_its_own_answer() {
    const CALLS: usize = 8;
    let inside = Arc::new(Barrier::new(CALLS));
    let turn = Arc::new((Mutex::new(CALLS), Condvar::new()));
    let env = Serve(move |_: &Peer, method: &str, params: Value| {
        assert_eq!(method, "echo");
        inside.wait();
        let number = params["n"].as_u64().expect("n") as usize;
        let (next, changed) = &*turn;
        let mut next = changed
            .wait_while(lock(next), |next| *next != number + 1)
            .expect("turn");
        *next -= 1;
        changed.notify_all();
        Ok(json!({ "answer": number }))
    });
    let (board, _env) = linked(RefuseAll, env);
    thread::scope(|scope| {
        for n in 0..CALLS {
            let board = &board;
            scope.spawn(move || {
                let answer = board.call("echo", json!({ "n": n }), WAIT);
                assert_eq!(answer, Ok(json!({ "answer": n })));
            });
        }
    });
}

#[test]
fn a_request_can_call_back_while_it_is_being_served() {
    let env = Serve(|peer: &Peer, _: &str, params: Value| {
        let name = peer
            .call("name", Value::Null, WAIT)
            .map_err(|error| RpcError::new("callback", error.to_string()))?;
        Ok(json!([params, name]))
    });
    let board = Serve(|_: &Peer, method: &str, _| match method {
        "name" => Ok(json!("board")),
        _ => Err(RpcError::unknown_method(method)),
    });
    let (board, env) = linked(board, env);
    assert_eq!(
        board.call("ask", json!(1), WAIT),
        Ok(json!([1, "board"])),
        "the reverse request ran inside the first one"
    );
    assert_eq!(
        env.call("other", Value::Null, WAIT),
        Err(CallError::Refused(RpcError::unknown_method("other")))
    );
}

#[test]
fn notifications_arrive_in_order_both_ways() {
    struct Hears(Mutex<Sender<Value>>);
    impl Handler for Hears {
        fn request(&self, _: &Peer, method: &str, _: Value) -> Result<Value, RpcError> {
            Err(RpcError::unknown_method(method))
        }
        fn notification(&self, _: &Peer, method: &str, params: Value) {
            assert_eq!(method, "changed");
            lock(&self.0).send(params).expect("test listens");
        }
    }
    let ((to_board, board_hears), (to_env, env_hears)) = (channel(), channel());
    let (board, env) = linked(Hears(Mutex::new(to_board)), Hears(Mutex::new(to_env)));
    for (from, heard) in [(&board, env_hears), (&env, board_hears)] {
        for n in 0..200 {
            from.peer().notify("changed", json!(n)).expect("sent");
        }
        for n in 0..200 {
            assert_eq!(heard.recv_timeout(WAIT), Ok(json!(n)));
        }
    }
}

#[test]
fn another_protocol_version_refuses_on_both_sides() {
    let (left, right) = pipes();
    let later = Hello {
        protocol: ProtocolRange { min: 7, max: 9 },
        tsk: "9.9.9".into(),
        ..hello("devbox")
    };
    let theirs = later.protocol;
    let other = thread::spawn(move || connect(right, &later, None, RefuseAll, WAIT).map(drop));
    let refused = connect(left, &hello("board"), None, RefuseAll, WAIT).expect_err("too new");
    assert_eq!(
        refused,
        ConnectError::Protocol {
            ours: PROTOCOL,
            theirs,
            tsk: "9.9.9".into()
        }
    );
    assert!(matches!(
        other.join().expect("other side"),
        Err(ConnectError::Protocol { .. })
    ));
}

/// The board hangs up before it asks for anything, and hands its handler nothing the impostor
/// sent, not even what came along with the hello.
#[test]
fn another_machine_at_the_address_refuses_before_any_request() {
    struct Records(Mutex<Sender<String>>);
    impl Handler for Records {
        fn request(&self, _: &Peer, method: &str, _: Value) -> Result<Value, RpcError> {
            lock(&self.0).send(method.into()).expect("test listens");
            Ok(Value::Null)
        }
        fn notification(&self, _: &Peer, method: &str, _: Value) {
            lock(&self.0).send(method.into()).expect("test listens");
        }
    }
    let (left_reads, mut impostor_writes) = pipe().expect("pipe");
    let (impostor_reads, left_writes) = pipe().expect("pipe");
    let greeting = serde_json::to_string(&json!({"tsk_hello": hello("impostor")})).expect("hello");
    // The end of the connection may stop a request on its own. It never stops a notification.
    let sent = [
        &greeting,
        r#"{"method":"changed"}"#,
        r#"{"id":1,"method":"secrets"}"#,
        "",
    ];
    write!(impostor_writes, "{}", sent.join("\n")).expect("send all");
    let (served, serving) = channel();
    let board = Records(Mutex::new(served));
    let streams = Streams::new(left_reads, left_writes, || {});
    let refused = connect(streams, &hello("board"), Some(&id("devbox")), board, WAIT);
    assert_eq!(
        refused.expect_err("wrong one"),
        ConnectError::WrongMachine {
            expected: id("devbox"),
            found: id("impostor")
        }
    );
    // The sender goes with the handler, so this is all it will ever get.
    assert_eq!(
        serving.recv_timeout(WAIT),
        Err(RecvTimeoutError::Disconnected)
    );
    let mut heard = BufReader::new(impostor_reads);
    let ours = read_frame(&mut heard, MAX_HELLO)
        .expect("read")
        .expect("hello");
    assert!(String::from_utf8_lossy(&ours).contains("tsk_hello"));
    assert_eq!(read_frame(&mut heard, MAX_FRAME).expect("end"), None);
}

#[test]
fn whatever_is_not_tsk_refuses_with_what_it_said() {
    for (said, expected) in [
        (
            "Welcome to box!\n".to_string(),
            ConnectError::NotTsk("Welcome to box!".into()),
        ),
        (
            "{\"jsonrpc\":\"2.0\"}\n".into(),
            ConnectError::NotTsk("{\"jsonrpc\":\"2.0\"}".into()),
        ),
        (
            "x".repeat(MAX_HELLO + 1),
            ConnectError::NotTsk(String::new()),
        ),
        (
            String::new(),
            ConnectError::Closed("the other side closed the connection".into()),
        ),
    ] {
        let streams = Streams::new(std::io::Cursor::new(said), std::io::sink(), || {});
        let refused = connect(streams, &hello("board"), None, RefuseAll, WAIT);
        assert_eq!(refused.expect_err("not tsk"), expected);
    }
}

#[test]
fn a_silent_other_side_times_out_and_is_closed() {
    let (reads, _silent) = pipe().expect("pipe");
    let (closed, closing) = channel();
    let streams = Streams::new(reads, std::io::sink(), move || {
        closed.send(()).expect("test listens")
    });
    let short = Duration::from_millis(20);
    let refused = connect(streams, &hello("board"), None, RefuseAll, short);
    assert_eq!(refused.expect_err("silence"), ConnectError::TimedOut(short));
    assert_eq!(closing.recv_timeout(WAIT), Ok(()));
}

#[test]
fn a_call_ends_with_the_connection_and_a_late_answer_is_dropped() {
    let (connection, mut reads, mut writes) = raw_peer();
    let late = connection.call("slow", Value::Null, Duration::from_millis(20));
    assert_eq!(late, Err(CallError::TimedOut));
    writeln!(writes, r#"{{"id":1,"result":"late"}}"#).expect("answer");
    thread::scope(|scope| {
        let waiting = scope.spawn(|| connection.call("next", Value::Null, WAIT));
        for method in ["slow", "next"] {
            let frame = read_frame(&mut reads, MAX_FRAME)
                .expect("read")
                .expect("request");
            assert!(String::from_utf8_lossy(&frame).contains(method));
        }
        drop(writes);
        assert_eq!(
            waiting.join().expect("call"),
            Err(CallError::Closed(
                "the other side closed the connection".into()
            ))
        );
    });
    assert_eq!(connection.wait(), "the other side closed the connection");
}

#[test]
fn a_caller_past_the_limit_is_told_and_a_peer_past_it_is_cut_off() {
    let (connection, _reads, _writes) = raw_peer();
    let instant = Duration::ZERO;
    for _ in 0..MAX_IN_FLIGHT {
        assert_eq!(
            connection.call("slow", Value::Null, instant),
            Err(CallError::TimedOut)
        );
    }
    assert_eq!(
        connection.call("one more", Value::Null, instant),
        Err(CallError::Busy)
    );

    // A held handler keeps every place taken.
    let held = Arc::new((Mutex::new(true), Condvar::new()));
    let release = Arc::clone(&held);
    let env = Serve(move |_: &Peer, _: &str, _| {
        let (held, changed) = &*held;
        drop(changed.wait_while(lock(held), |held| *held).expect("held"));
        Ok(Value::Null)
    });
    let (board, served) = linked(RefuseAll, env);
    for id in 0..=MAX_IN_FLIGHT as u64 {
        let request = Message::Request {
            id,
            method: "hold".into(),
            params: Value::Null,
        };
        let _ = board.peer().send(request, None);
    }
    let reason = served.ended_within(WAIT);
    assert!(reason.expect("cut off").contains("too many requests"));
    *lock(&release.0) = false;
    release.1.notify_all();
    served.wait();
}

#[test]
fn an_answer_nobody_asked_for_and_text_that_is_no_message_end_the_connection() {
    for (line, reason) in [
        (r#"{"id":9,"result":1}"#, "a request nobody made"),
        ("Broadcast message from root", "sent no message"),
    ] {
        let (connection, _reads, mut writes) = raw_peer();
        writeln!(writes, "{line}").expect("send");
        let ended = connection.wait();
        assert!(ended.contains(reason), "{ended}");
    }
}

#[test]
fn a_panic_in_a_handler_refuses_that_request_only() {
    let env = Serve(|_: &Peer, method: &str, _| match method {
        "bad" => panic!("expected in this test"),
        _ => Ok(json!("fine")),
    });
    let (board, _env) = linked(RefuseAll, env);
    assert!(matches!(
        board.call("bad", Value::Null, WAIT),
        Err(CallError::Refused(error)) if error.code == "internal"
    ));
    assert_eq!(board.call("good", Value::Null, WAIT), Ok(json!("fine")));
}

/// More than any pipe holds, so writing it needs a reader.
fn long() -> Value {
    json!("x".repeat(1024 * 1024))
}

/// Answers nobody reads keep their place, so they can never pile up without end.
#[test]
fn a_peer_that_reads_no_answer_is_cut_off() {
    let (serve, serving) = channel();
    let answer = move |_: &Peer, _: &str, _| {
        serve.send(()).expect("test listens");
        Ok(long())
    };
    let (connection, _unread, mut writes) = raw_peer_of(answer, WRITE_STALL);
    // Each request comes once the one before was carried out, so only answers take places.
    let mut served = 0;
    while served < 2 * MAX_IN_FLIGHT {
        writeln!(writes, r#"{{"id":{served},"method":"read"}}"#).expect("send");
        let next = Duration::from_millis(5);
        while serving.recv_timeout(next).is_err() && connection.ended_within(next).is_none() {}
        if connection.ended_within(Duration::ZERO).is_some() {
            break;
        }
        served += 1;
    }
    // One answer is on its way out. The rest took every place there is.
    assert!(served <= MAX_IN_FLIGHT + 1, "{served} requests were served");
    let reason = connection.ended_within(WAIT).expect("cut off");
    assert!(reason.contains("too many requests"), "{reason}");
}

/// The timeout of a call holds for sending it too, also behind a frame that is stuck.
#[test]
fn a_call_to_a_peer_that_stopped_reading_times_out() {
    let (connection, _unread, _writes) = raw_peer();
    let short = Duration::from_millis(50);
    let (done, finished) = channel();
    let peer = connection.peer().clone();
    thread::spawn(move || {
        // The first is stuck in the pipe, the rest behind it: past the bytes that may wait, a
        // call gives up before it is even queued.
        let calls = [long(), json!("small"), json!("x".repeat(MAX_FRAME - 64))];
        let answers = calls.map(|params| peer.call("sink", params, short));
        let _ = done.send(answers);
    });
    let answers = finished.recv_timeout(WAIT).expect("no call hangs");
    assert_eq!(answers, [(); 3].map(|()| Err(CallError::TimedOut)));
    assert_eq!(connection.ended_within(Duration::ZERO), None);
}

#[test]
fn a_peer_that_stopped_reading_ends_the_connection() {
    let stall = Duration::from_millis(50);
    let (connection, _unread, _writes) = raw_peer_of(|_, _, _| Ok(Value::Null), stall);
    connection.peer().notify("sink", long()).expect("queued");
    let waiting = connection.call("next", Value::Null, WAIT);
    let reason = "the other side stopped reading".to_string();
    assert_eq!(waiting, Err(CallError::Closed(reason.clone())));
    assert_eq!(connection.ended_within(WAIT), Some(reason));
}

/// A long message takes as long as it needs while the other side keeps reading.
#[test]
fn a_slow_reader_is_not_a_stalled_one() {
    let stall = Duration::from_millis(800);
    let (connection, mut reads, _writes) = raw_peer_of(|_, _, _| Ok(Value::Null), stall);
    connection.peer().notify("sink", long()).expect("queued");
    let started = Instant::now();
    let mut chunk = vec![0; WRITE_CHUNK];
    let mut read = 0;
    while read < 1024 * 1024 {
        thread::sleep(Duration::from_millis(60));
        read += reads.read(&mut chunk).expect("read");
    }
    assert!(started.elapsed() > stall);
    assert_eq!(connection.ended_within(Duration::ZERO), None);
}

/// What was sent just before the end still arrives.
#[test]
fn closing_sends_what_was_queued_first() {
    let (connection, mut reads, _writes) = raw_peer();
    for n in 0..50 {
        connection.peer().notify("last", json!(n)).expect("queued");
    }
    drop(connection);
    let mut heard = 0;
    while read_frame(&mut reads, MAX_FRAME).expect("read").is_some() {
        heard += 1;
    }
    assert_eq!(heard, 50);
}

/// `wait` returns only after a request the closed connection brought has been carried out.
#[test]
fn waiting_for_the_end_waits_for_the_work() {
    let (started, starting) = channel();
    let (finish, finishing) = channel::<()>();
    let finished = Arc::new(Mutex::new(false));
    let env = {
        let (finished, finishing) = (Arc::clone(&finished), Mutex::new(finishing));
        Serve(move |_: &Peer, _: &str, _| {
            started.send(()).expect("test listens");
            lock(&finishing).recv().expect("told to finish");
            *lock(&finished) = true;
            Ok(Value::Null)
        })
    };
    let (board, env) = linked(RefuseAll, env);
    let request = Message::Request {
        id: 1,
        method: "work".into(),
        params: Value::Null,
    };
    board.peer().send(request, None).expect("sent");
    starting.recv_timeout(WAIT).expect("started");
    drop(board);
    assert!(env.ended_within(WAIT).is_some(), "the board hung up");
    let (returned, returning) = channel();
    thread::spawn(move || {
        env.wait();
        returned.send(*lock(&finished)).expect("test listens");
    });
    assert_eq!(
        returning.recv_timeout(Duration::from_millis(100)),
        Err(RecvTimeoutError::Timeout),
        "the request is still being carried out"
    );
    finish.send(()).expect("still working");
    assert_eq!(returning.recv_timeout(WAIT), Ok(true));
}

#[cfg(unix)]
#[test]
fn a_unix_socket_carries_a_connection_and_closing_one_end_ends_the_other() {
    let (left, right) = std::os::unix::net::UnixStream::pair().expect("sockets");
    let streams = (
        Streams::unix(left).expect("left"),
        Streams::unix(right).expect("right"),
    );
    let echo = Serve(|_: &Peer, _: &str, params: Value| Ok(params));
    let (board, env) = linked_over(streams, RefuseAll, echo);
    assert_eq!(board.call("echo", json!("a\nb"), WAIT), Ok(json!("a\nb")));
    drop(board);
    assert_eq!(env.wait(), "the other side closed the connection");
}

/// From the first request on, and whatever the request says.
#[test]
fn a_handler_knows_the_machine_a_request_came_from() {
    let who = |peer: &Peer, _: &str, _| Ok(json!(peer.machine_id()));
    let (board, env) = linked(Serve(who), Serve(who));
    assert_eq!(board.call("who", json!("devbox"), WAIT), Ok(json!("board")));
    assert_eq!(env.call("who", Value::Null, WAIT), Ok(json!("devbox")));
    assert_eq!(board.peer().machine_id(), &board.hello().machine_id);
}

/// Whoever waited is gone: a machine that never answers must not hold up the end of the process.
#[test]
fn a_wait_that_is_given_up_ends_at_once() {
    let (reads, _silent) = pipe().expect("pipe");
    let (_ignored, writes) = pipe().expect("pipe");
    let asked = Instant::now();
    let given_up = move || asked.elapsed() > Duration::from_millis(50);
    let refused = connect_unless(
        Streams::new(reads, writes, || {}),
        &hello("board"),
        None,
        RefuseAll,
        WAIT,
        &given_up,
    );
    assert!(matches!(refused, Err(ConnectError::Closed(_))));
    assert!(asked.elapsed() < WAIT / 2);
}

/// Two missed in a row must mean silence on a busy machine too.
const BEAT: Duration = Duration::from_millis(300);

const SILENT: &str = "the other side stopped answering";

/// A connection to a peer that answers nothing, to be kept alive every [`BEAT`].
fn to_a_mute_peer() -> (Connection, impl BufRead, impl Write) {
    raw_peer_at(|_, _, _| Ok(Value::Null), WRITE_STALL, BEAT)
}

#[test]
fn keeping_alive_asks_and_ends_a_link_that_gives_no_answer() {
    let (connection, mut reads, _writes) = to_a_mute_peer();
    connection.keep_alive().expect("heartbeat");
    let (send, asked) = channel();
    thread::spawn(move || {
        while let Ok(Some(frame)) = read_frame(&mut reads, MAX_FRAME) {
            let _ = send.send(Message::decode(&frame));
        }
    });
    let asked = asked.recv_timeout(WAIT).expect("a question comes");
    assert!(matches!(asked, Ok(Message::Request { method, .. }) if method == "ping"));
    assert_eq!(connection.ended_within(WAIT).as_deref(), Some(SILENT));
}

#[test]
fn a_connection_beats_every_15_seconds_unless_a_test_says_otherwise() {
    let (board, _env) = linked(RefuseAll, RefuseAll);
    assert_eq!(board.peer.shared.beat, Duration::from_secs(15));
}

/// A long message on a slow line keeps every answer behind it waiting.
#[test]
fn a_heartbeat_takes_a_message_that_still_arrives_for_a_sign_of_life() {
    let (connection, _reads, mut writes) = to_a_mute_peer();
    connection.keep_alive().expect("heartbeat");
    let started = Instant::now();
    while started.elapsed() < BEAT * 5 {
        writes.write_all(b" ").expect("a little more");
        assert_eq!(connection.ended_within(Duration::from_millis(20)), None);
    }
    assert_eq!(connection.ended_within(WAIT).as_deref(), Some(SILENT));
}

/// The question itself is behind a long message there, so no answer can come yet.
#[test]
fn a_heartbeat_waits_for_a_message_that_is_still_on_its_way_out() {
    let (connection, mut reads, _writes) = to_a_mute_peer();
    // More than is read below, 16 KiB every 20 ms.
    let upload = json!("x".repeat(2 * 1024 * 1024));
    connection.peer().notify("sink", upload).expect("queued");
    // Only now: a slow machine takes longer than two beats to make the message.
    connection.keep_alive().expect("heartbeat");
    let started = Instant::now();
    let mut chunk = vec![0; 16 * 1024];
    while started.elapsed() < BEAT * 5 {
        assert!(reads.read(&mut chunk).expect("read") > 0);
        assert_eq!(connection.ended_within(Duration::from_millis(20)), None);
    }
    // Once it is out, the silence after it counts.
    thread::spawn(move || std::io::copy(&mut reads, &mut std::io::sink()));
    assert_eq!(connection.ended_within(WAIT).as_deref(), Some(SILENT));
}
