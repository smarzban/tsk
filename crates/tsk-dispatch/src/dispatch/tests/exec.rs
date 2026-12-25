//! The router and its links: a machine that answers, one that is away, and one that is slow.

use std::io::pipe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::record::elsewhere;
use crate::dispatch::exec::{Connector, EnvironmentExecutor, ExecServer, LinkError, Linked};
use crate::dispatch::exec::{ExecutionRouter, ServedMachine, METHODS};
use crate::dispatch::{
    ask_after_agent, AgentCheck, ClosingMessage, Delivery, DispatchHost, HostKind, ReplyJob,
    RootPaneError, StartRoute, SystemDispatchHost,
};
use crate::domain::{Dispatch, DomainState, EnvId, ProvenanceOrigin, Task, TaskScope};
use crate::transport::{connect, Handler, Hello, Peer, RefuseAll, RpcError, Streams};
use crate::worker_hub::{WorkerEvent, WorkerHub};

const WAIT: Duration = Duration::from_secs(20);

fn id(id: &str) -> EnvId {
    EnvId::parse(id).expect("id")
}

fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let asked = Instant::now();
    while !done() {
        assert!(asked.elapsed() < WAIT, "never: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The machine `box-22222222`, in this process, with `state` as its state directory.
struct Machine {
    state: PathBuf,
    /// What it says it can do.
    methods: Vec<&'static str>,
    connected: Arc<AtomicUsize>,
}

impl Machine {
    fn new(state: PathBuf) -> Self {
        Self {
            state,
            methods: METHODS.to_vec(),
            connected: Arc::default(),
        }
    }
}

struct Served(ExecServer<SystemDispatchHost>);

impl Handler for Served {
    fn request(&self, _: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
        let answer = self.0.request(method, params);
        answer.unwrap_or_else(|| Err(RpcError::unknown_method(method)))
    }
}

impl Connector for Machine {
    fn connect(&self, env: &EnvId) -> Result<Linked, LinkError> {
        self.connected.fetch_add(1, Ordering::SeqCst);
        let (board_reads, there_writes) = pipe().expect("pipe");
        let (there_reads, board_writes) = pipe().expect("pipe");
        let state = self.state.clone();
        let served = Served(ExecServer::new(
            ServedMachine {
                endpoint: state.join("relay.sock"),
                env: env.clone(),
                hosts: Vec::new(),
                state_dir: state.clone(),
            },
            move |kind| SystemDispatchHost::in_state_dir(&state).on(kind).serving(),
            |_| {},
        ));
        let hello = Hello::new(env.clone(), &self.methods);
        std::thread::spawn(move || {
            let streams = Streams::new(there_reads, there_writes, || {});
            if let Ok(connection) = connect(streams, &hello, None, served, WAIT) {
                connection.wait();
            }
        });
        let board = id("board-11111111");
        let streams = Streams::new(board_reads, board_writes, || {});
        let hello = Hello::new(board.clone(), &[]);
        let connection = connect(streams, &hello, Some(env), RefuseAll, WAIT).expect("connect");
        Ok(Linked {
            name: "box".into(),
            host: None,
            board,
            connection,
        })
    }
}

/// A machine that is away, once `answer` lets it say so.
struct Away {
    asked: Sender<()>,
    answer: Mutex<Receiver<()>>,
}

impl Away {
    fn new() -> (Self, Receiver<()>, Sender<()>) {
        let (asked, was_asked) = channel();
        let (answer, waits) = channel();
        let away = Self {
            asked,
            answer: Mutex::new(waits),
        };
        (away, was_asked, answer)
    }
}

impl Connector for Away {
    fn connect(&self, _: &EnvId) -> Result<Linked, LinkError> {
        let _ = self.asked.send(());
        let _ = self.answer.lock().expect("one at a time").recv();
        Err(LinkError::Unreachable("box: no route to host".into()))
    }
}

/// A started task of @implementer whose dispatch ran on `env`.
fn dispatched(number: u64, env: Option<EnvId>) -> Task {
    let mut state = DomainState::new();
    let scope = TaskScope::Project {
        path: "/repos/app".into(),
    };
    let origin = ProvenanceOrigin::Manual;
    let title = format!("Task {number}");
    let id = state
        .create_assigned(title, None, scope, origin, None, Some("implementer".into()))
        .expect("task");
    let record = Dispatch { env, ..elsewhere() };
    state.record_dispatch(id, record).expect("dispatch");
    Task {
        number: Some(number),
        ..state.get(id).expect("task").clone()
    }
}

fn scratch(name: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "tsk-exec-{name}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path).expect("scratch");
    path
}

/// The event loop asks only over a link that is open already. Until then the machine counts as
/// out of reach, never as one whose agent is gone.
#[test]
fn the_event_loop_never_waits_for_a_link_to_open() {
    let (away, asked, answer) = Away::new();
    let router = ExecutionRouter::through(away).at_once();
    let mut host = SystemDispatchHost::in_state_dir("/nonexistent").routing(router.clone());
    let task = dispatched(1, Some(id("box-22222222")));
    // Nothing is known of it here, in whatever terminal the board runs.
    for kind in [HostKind::Standalone, HostKind::Herdr, HostKind::Rex] {
        let started = Instant::now();
        let (route, check) = ask_after_agent(&task, kind, &mut host);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(route, StartRoute::Plain);
        assert!(matches!(check, AgentCheck::Unreachable { .. }), "{check:?}");
    }
    asked.recv_timeout(WAIT).expect("opened in the background");
    assert!(asked.try_recv().is_err(), "once, however often it is asked");
    drop(answer);

    let dir = scratch("at-once");
    let machine = Machine::new(dir.clone());
    let connected = Arc::clone(&machine.connected);
    let router = ExecutionRouter::through(machine).at_once();
    let mut there = router.remote(&id("box-22222222"));
    assert!(there.branches(&dir).is_err());
    eventually("the link opens", || {
        // The repository is not in an allowed root, says the machine.
        there
            .branches(&dir)
            .is_err_and(|reason| reason.contains("allowed_roots"))
    });
    assert_eq!(connected.load(Ordering::SeqCst), 1);
    std::fs::remove_dir_all(dir).expect("cleanup");
}

/// One agent's machine takes its time. The reply to another lands and wakes the board
/// meanwhile, and the slow one lands by itself later.
#[test]
fn a_reply_to_a_machine_that_is_away_holds_up_no_other() {
    let hub = WorkerHub::new();
    let (away, asked, answer) = Away::new();
    let mut host = SystemDispatchHost::in_state_dir("/nonexistent")
        .on(HostKind::Rex)
        .waking(hub.waker())
        .routing(ExecutionRouter::through(away).at_once());
    let job = |number, env: Option<EnvId>| ReplyJob {
        task: dispatched(number, env),
        check: None,
        message: ClosingMessage {
            label: "unblocked",
            noun: "reply".into(),
            text: Some("The first".into()),
            entries: 1,
        },
        status: "started",
        host_kind: HostKind::Rex,
    };
    // The one that is away goes first. The local one is Herdr's, which this board cannot ask.
    let batch = host.begin_replies(vec![job(1, Some(id("box-22222222"))), job(2, None)]);
    asked.recv_timeout(WAIT).expect("the slow one is under way");
    let mut landed = Vec::new();
    eventually("the local reply lands", || {
        let (outcomes, finished) = batch.take_landed();
        landed.extend(outcomes);
        assert!(!finished, "the other is still being sent");
        !landed.is_empty()
    });
    assert!(
        matches!(&landed[..], [one] if matches!(one.delivery, Delivery::OtherHost(_))),
        "{landed:?}"
    );
    eventually("the board is woken for it", || {
        hub.drain().contains(&WorkerEvent::Reply)
    });

    drop(answer);
    eventually("the slow one lands", || {
        let (outcomes, finished) = batch.take_landed();
        landed.extend(outcomes);
        finished
    });
    assert!(
        matches!(&landed[1].delivery, Delivery::Unreachable(reason) if reason.contains("no route")),
        "{landed:?}"
    );
    eventually("the board is woken again", || {
        hub.drain().contains(&WorkerEvent::Reply)
    });
}

/// What a machine does not say is never taken for an answer.
#[test]
fn a_machine_whose_tsk_cannot_dispatch_says_to_update_it() {
    let dir = scratch("old");
    let machine = Machine {
        methods: vec!["ping"],
        ..Machine::new(dir.clone())
    };
    let router = ExecutionRouter::through(machine);
    let mut there = router.remote(&id("box-22222222"));
    let reason = there.branches(&dir).expect_err("too old");
    assert!(
        reason.contains("box has a tsk that does not run dispatches"),
        "{reason}"
    );
    let found = there.find_agent(&elsewhere(), None).expect_err("unknown");
    assert!(matches!(found, RootPaneError::Failed(_)), "{found:?}");
    std::fs::remove_dir_all(dir).expect("cleanup");
}

/// A record names the machine that may act on it, and that machine holds to it.
#[test]
fn a_record_of_another_machine_is_refused_there() {
    let dir = scratch("other");
    let router = ExecutionRouter::through(Machine::new(dir.clone()));
    let mut there = router.remote(&id("box-22222222"));
    for env in [None, Some(id("third-33333333"))] {
        let record = Dispatch { env, ..elsewhere() };
        let RootPaneError::Failed(reason) = there.find_agent(&record, None).expect_err("refused")
        else {
            panic!("never gone");
        };
        assert!(reason.contains("ran on another machine"), "{reason}");
        let closed = there.close_workspace(&record, 1).expect_err("refused");
        assert!(closed.contains("ran on another machine"), "{closed}");
    }
    std::fs::remove_dir_all(dir).expect("cleanup");
}

#[cfg(unix)]
#[test]
fn branches_and_bases_are_those_of_the_repository_there() {
    use super::kit::{git_ok, one_commit_repo};
    let root = scratch("branches");
    one_commit_repo().write_to(&root);
    let repo = root.join("repo");
    git_ok(&repo, &["branch", "release"]);
    let config = format!("[serve]\nallowed_roots = [\"{}\"]\n", root.display());
    std::fs::write(root.join("config.toml"), config).expect("config");
    let router = ExecutionRouter::through(Machine::new(root.clone()));
    let mut there = router.remote(&id("box-22222222"));
    let branches = there.branches(&repo).expect("branches");
    assert_eq!(branches.names, ["main", "release"]);
    assert_eq!(branches.default, None, "it has no origin");
    assert_eq!(there.validate_base(&repo, "release"), Ok(()));
    let unknown = there.validate_base(&repo, "nope").expect_err("unknown");
    assert!(unknown.contains("unknown base branch nope"), "{unknown}");
    let base = there.resolve_base(&repo, Some("release")).expect("resolve");
    assert_eq!(
        base.commit.as_deref(),
        Some(git_ok(&repo, &["rev-parse", "release"]).as_str())
    );
    std::fs::remove_dir_all(root).expect("cleanup");
}

/// The request was on its way when the link broke, and the board asked what became of it first.
/// However late it arrives, it launches nothing.
#[cfg(unix)]
#[test]
fn a_launch_request_the_board_gave_up_is_refused_when_it_arrives() {
    use super::kit::one_commit_repo;
    use crate::dispatch::exec::LaunchQuery;
    use crate::transport::CallError;
    let root = scratch("late");
    one_commit_repo().write_to(&root);
    let config = format!(
        "[serve]\nallowed_roots = [\"{}\"]\n[agent.implementer]\ncommand = [\"runner\"]\n",
        root.display()
    );
    std::fs::write(root.join("config.toml"), config).expect("config");
    let board = id("board-11111111");
    let primary = crate::environments::Primary::new(board.clone(), "mac".into(), "box".into());
    let marked = crate::environments::set_primary(&root, &primary).expect("marker");
    assert_eq!(marked, Ok(None));

    let env = id("box-22222222");
    let machine = Machine::new(root.clone());
    let linked = machine.connect(&env).expect("connect");
    let task = Task {
        dispatch: None,
        ..dispatched(1, None)
    };
    let query = LaunchQuery {
        operation_id: uuid::Uuid::new_v4(),
        task: task.id,
        number: 1,
        title: task.title.clone(),
    };
    let router = ExecutionRouter::through(machine);
    let found = router.remote(&env).lookup_launch(&query);
    assert!(matches!(found, Ok(None)), "{found:?}");
    let request = serde_json::json!({
        "query": query,
        "board": board,
        "task": task,
        "assignee": "implementer",
        "project": root.join("repo"),
        "base": "main",
        "again": false,
        "host": "herdr",
    });
    let refused = linked.connection.call("launch", request, WAIT);
    assert!(
        matches!(&refused, Err(CallError::Refused(error)) if error.message.contains("is over")),
        "{refused:?}"
    );
    std::fs::remove_dir_all(root).expect("cleanup");
}
