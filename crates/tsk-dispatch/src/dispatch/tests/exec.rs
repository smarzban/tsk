//! The router and its links: a machine that answers, one that is away, and one that is slow.

use std::io::pipe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::record::elsewhere;
use crate::dispatch::exec::{Connector, EnvironmentExecutor, ExecServer, LinkError, Linked};
use crate::dispatch::exec::{ExecutionRouter, ServedMachine, METHODS};
#[cfg(unix)]
use crate::dispatch::exec::{FoundLaunch, LaunchQuery};
use crate::dispatch::{
    ask_after_agent, AgentCheck, ClosingMessage, Delivery, DispatchHost, HostKind, ReplyJob,
    RootPaneError, StartRoute, SystemDispatchHost,
};
use crate::domain::{AgentHost, Dispatch, DomainState, EnvId, ProvenanceOrigin, Task, TaskScope};
#[cfg(unix)]
use crate::transport::CallError;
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
#[derive(Clone)]
struct Machine {
    state: PathBuf,
    /// The Herdr there, when it has one.
    herdr: Option<PathBuf>,
    /// How many hosts it made. Whatever it does to git, gh or a terminal goes through one.
    hosts_made: Arc<AtomicUsize>,
    /// What it says it can do.
    methods: Vec<&'static str>,
    connected: Arc<AtomicUsize>,
}

impl Machine {
    fn new(state: PathBuf) -> Self {
        Self {
            state,
            herdr: None,
            hosts_made: Arc::default(),
            methods: METHODS.to_vec(),
            connected: Arc::default(),
        }
    }
}

struct Served(ExecServer<SystemDispatchHost>);

impl Handler for Served {
    fn request(&self, board: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
        let answer = self.0.request(board.machine_id(), method, params);
        answer.unwrap_or_else(|| Err(RpcError::unknown_method(method)))
    }
}

impl Connector for Machine {
    fn connect(&self, env: &EnvId) -> Result<Linked, LinkError> {
        self.connected.fetch_add(1, Ordering::SeqCst);
        let (board_reads, there_writes) = pipe().expect("pipe");
        let (there_reads, board_writes) = pipe().expect("pipe");
        let state = self.state.clone();
        let (herdr, made) = (self.herdr.clone(), Arc::clone(&self.hosts_made));
        let served = Served(ExecServer::new(
            ServedMachine {
                env: env.clone(),
                hosts: herdr.iter().map(|_| AgentHost::Herdr).collect(),
                state_dir: state.clone(),
            },
            move |kind| {
                made.fetch_add(1, Ordering::SeqCst);
                SystemDispatchHost::in_state_dir(&state)
                    .on(kind)
                    .with_herdr(herdr.clone().unwrap_or("/nonexistent/herdr".into()))
                    .with_gh("/nonexistent/gh")
                    .serving()
            },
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

/// Make the machine whose state is in `state` one that joined `board`, or none.
fn link_to(state: &Path, board: Option<&str>) {
    let _ = std::fs::remove_file(state.join(crate::devices::HOME_FILE));
    if let Some(board) = board {
        let home = json!({
            "version": crate::devices::HomeCredentials::VERSION,
            "home_id": board,
            "board_generation": uuid::Uuid::nil(),
            "device_id": uuid::Uuid::new_v4(),
            "name": "box",
            "urls": [],
            "ssh": null,
            "token": "ab".repeat(32),
        });
        let home = serde_json::from_value(home).expect("credentials");
        crate::devices::write_home(state, &home).expect("write");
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
    // Not open yet is no news about the machine. That it did not answer is.
    assert!(router.take_reached().is_empty());
    drop(answer);
    let away = [(id("box-22222222"), false)].into();
    eventually("it is away", || router.take_reached() == away);

    let dir = scratch("at-once");
    link_to(&dir, Some("board-11111111"));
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
    // A refusal is an answer.
    let answered = [(id("box-22222222"), true)].into();
    assert_eq!(router.take_reached(), answered);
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
    link_to(&dir, Some("board-11111111"));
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
    link_to(&root, Some("board-11111111"));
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
    let root = scratch("late");
    one_commit_repo().write_to(&root);
    let config = format!(
        "[serve]\nallowed_roots = [\"{}\"]\n[agent.implementer]\ncommand = [\"runner\"]\n",
        root.display()
    );
    std::fs::write(root.join("config.toml"), config).expect("config");
    link_to(&root, Some("board-11111111"));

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
    assert_eq!(found, Ok(FoundLaunch::Nothing));
    let request = serde_json::json!({
        "query": query,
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

/// Two joined machines: `slow` says nothing before it is let go, `quick` answers at once.
struct Two {
    let_go: Arc<(Mutex<bool>, Condvar)>,
    /// What each was told to hand its agents, in the order it was told.
    told: Arc<Mutex<Vec<(EnvId, String)>>>,
}

struct OneOfTwo {
    env: EnvId,
    two: Two,
}

impl Handler for OneOfTwo {
    fn request(&self, _: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
        if self.env.as_str().starts_with("slow") {
            let (gone, changed) = &*self.two.let_go;
            let gone = gone.lock().expect("gate");
            drop(changed.wait_while(gone, |gone| !*gone).expect("gate"));
        }
        match method {
            "find-agent" => Ok(json!({"Ok": {
                "pane": "w1:p1",
                "label": params["agent"],
                "agent": {"Present": {"name": params["agent"]}},
            }})),
            "deliver" => {
                let text = params["text"].as_str().expect("text").to_string();
                let mut told = self.two.told.lock().expect("told");
                told.push((self.env.clone(), text));
                Ok(json!("Sent"))
            }
            other => panic!("{other}"),
        }
    }
}

impl Connector for Two {
    fn connect(&self, env: &EnvId) -> Result<Linked, LinkError> {
        let (board_reads, there_writes) = pipe().expect("pipe");
        let (there_reads, board_writes) = pipe().expect("pipe");
        let there = OneOfTwo {
            env: env.clone(),
            two: Two {
                let_go: Arc::clone(&self.let_go),
                told: Arc::clone(&self.told),
            },
        };
        let hello = Hello::new(env.clone(), &METHODS);
        std::thread::spawn(move || {
            let streams = Streams::new(there_reads, there_writes, || {});
            if let Ok(connection) = connect(streams, &hello, None, there, WAIT) {
                connection.wait();
            }
        });
        let streams = Streams::new(board_reads, board_writes, || {});
        let hello = Hello::new(id("board-11111111"), &[]);
        let connection = connect(streams, &hello, Some(env), RefuseAll, WAIT).expect("connect");
        Ok(Linked {
            name: env.to_string(),
            host: None,
            connection,
        })
    }
}

/// Each joined machine has a lane of its own: one that is slow holds up its own replies, which
/// then arrive in order, and none of another's.
#[test]
fn replies_to_two_machines_wait_only_for_their_own() {
    let (slow, quick) = (id("slow-22222222"), id("quick-33333333"));
    let two = Two {
        let_go: Arc::default(),
        told: Arc::default(),
    };
    let (let_go, told) = (Arc::clone(&two.let_go), Arc::clone(&two.told));
    let mut host = SystemDispatchHost::in_state_dir("/nonexistent")
        .routing(ExecutionRouter::through(two).at_once());
    let job = |number, env: &EnvId| ReplyJob {
        task: dispatched(number, Some(env.clone())),
        check: None,
        message: ClosingMessage {
            label: "unblocked",
            noun: "reply".into(),
            text: None,
            entries: 1,
        },
        status: "started",
        host_kind: HostKind::Standalone,
    };
    let batch = host.begin_replies(vec![
        job(1, &slow),
        job(2, &quick),
        job(3, &slow),
        job(4, &quick),
    ]);
    let mut landed = Vec::new();
    eventually("both replies to the quick one land", || {
        let (outcomes, finished) = batch.take_landed();
        landed.extend(outcomes);
        assert!(!finished, "the slow one has not answered");
        landed.len() == 2
    });
    let to = |env: &EnvId, number: u64| (env.clone(), format!("[tsk T{number} unblocked]"));
    let quick_ones = [to(&quick, 2), to(&quick, 4)];
    assert_eq!(*told.lock().expect("told"), quick_ones);

    *let_go.0.lock().expect("gate") = true;
    let_go.1.notify_all();
    eventually("both replies to the slow one land", || {
        let (outcomes, finished) = batch.take_landed();
        landed.extend(outcomes);
        finished
    });
    assert_eq!(landed.len(), 4);
    let sent = |one: &crate::dispatch::ReplyOutcome| one.delivery == Delivery::Sent;
    assert!(landed.iter().all(sent), "{landed:?}");
    assert_eq!(
        told.lock().expect("told")[2..],
        [to(&slow, 1), to(&slow, 3)]
    );
}

/// What the server does and refuses, with real git and launchers and the stand-in Herdr of the
/// end-to-end tests. Its requests are the board's own, sent as they are.
#[cfg(unix)]
mod served {
    use uuid::Uuid;

    use super::super::kit::{git_ok, one_commit_repo};
    use super::*;
    use crate::dispatch::claim::{LaunchClaim, LaunchNote, LaunchStage};
    use crate::dispatch::launch::{Created, LaunchUndo};

    struct Rig {
        root: PathBuf,
        repo: PathBuf,
        env: EnvId,
        machine: Machine,
        task: Task,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    impl Rig {
        fn new(name: &str) -> Self {
            let root = scratch(name);
            one_commit_repo().write_to(&root);
            // Git and Herdr name a worktree without the links on the way to it.
            let root = root.canonicalize().expect("root");
            std::fs::create_dir_all(root.join("home")).expect("home");
            let herdr = include_str!("../../../../../tests/support/herdr-machine.sh");
            let at_home = format!(
                "#!/bin/sh\nexport HOME='{}' SHELL=/bin/sh\n{herdr}",
                root.join("home").display()
            );
            crate::test_stub::write_stub(&root.join("herdr"), at_home, 0o755);
            std::fs::write(root.join("agent"), "echo >>\"$HOME/starts\"\n").expect("agent");
            let rig = Self {
                repo: root.join("repo"),
                env: id("box-22222222"),
                machine: Machine {
                    herdr: Some(root.join("herdr")),
                    ..Machine::new(root.clone())
                },
                task: Task {
                    dispatch: None,
                    ..dispatched(1, None)
                },
                root,
            };
            rig.allow(&rig.root);
            link_to(&rig.root, Some("board-11111111"));
            rig
        }

        fn allow(&self, root: &Path) {
            let config = format!(
                "[serve]\nallowed_roots = [\"{}\"]\n[agent.implementer]\ncommand = [\"/bin/sh\", \"{}\"]\n",
                root.display(),
                self.root.join("agent").display()
            );
            std::fs::write(self.root.join("config.toml"), config).expect("config");
        }

        fn connect(&self) -> Linked {
            self.machine.connect(&self.env).expect("connect")
        }

        /// Ask over a connection of its own.
        fn ask(&self, method: &str, params: Value) -> Result<Value, CallError> {
            self.connect().connection.call(method, params, WAIT)
        }

        /// [`Self::ask`], once the server of an earlier connection let go of the task.
        fn ask_next(&self, method: &str, params: Value) -> Value {
            let mut answer = Err(CallError::Busy);
            eventually("the earlier server lets go", || {
                answer = self.ask(method, params.clone());
                !matches!(&answer, Err(CallError::Refused(error)) if error.code == "already-launching")
            });
            answer.unwrap_or_else(|error| panic!("{method}: {error}"))
        }

        fn query(&self, operation: Uuid) -> Value {
            json!(LaunchQuery {
                operation_id: operation,
                task: self.task.id,
                number: 1,
                title: self.task.title.clone(),
            })
        }

        fn launch(&self, operation: Uuid, replaces: Option<Dispatch>) -> Value {
            json!({
                "query": self.query(operation),
                "again": replaces.is_some(),
                "task": Task { dispatch: replaces, ..self.task.clone() },
                "assignee": "implementer",
                "project": self.repo,
                "base": "main",
                "host": null,
            })
        }

        /// Dispatch the task and say that it is on record: the record as the board has it.
        fn dispatched(&self) -> Dispatch {
            let (linked, operation) = (self.connect(), Uuid::new_v4());
            let call = |method: &str, params| {
                let answer = linked.connection.call(method, params, WAIT);
                answer.unwrap_or_else(|error| panic!("{method}: {error}"))
            };
            let launched = call("launch", self.launch(operation, None));
            call("ack-launch", self.query(operation));
            assert_eq!((self.starts(), self.noted()), (1, None));
            serde_json::from_value(launched["record"].clone()).expect("record")
        }

        /// A launch for `operation` that was cut off at `stage`, with its worktree made.
        fn cut_off(
            &self,
            operation: Uuid,
            stage: LaunchStage,
            undo: Option<LaunchUndo>,
        ) -> PathBuf {
            let (worktree, branch) = (self.root.join("worktrees/repo/tsk-t1"), "tsk/t1");
            let at = worktree.to_str().expect("utf-8");
            git_ok(&self.repo, &["worktree", "add", "-q", "-b", branch, at]);
            let (claim, _) = LaunchClaim::take(&self.root, self.task.id).expect("claim");
            let note = LaunchNote {
                stage,
                project: self.repo.clone(),
                replaces: None,
                record: Dispatch {
                    worktree: at.into(),
                    branch: branch.into(),
                    base_commit: Some(git_ok(&self.repo, &["rev-parse", "main"])),
                    session: String::new(),
                    env: Some(self.env.clone()),
                    operation_id: Some(operation),
                    ..elsewhere()
                },
                agent: "t1-implementer".into(),
                launcher: String::new(),
                naming: None,
                tabs_before: None,
                undo,
            };
            claim.note(&note).expect("note");
            worktree
        }

        fn starts(&self) -> usize {
            let starts = std::fs::read_to_string(self.root.join("home/starts"));
            starts.unwrap_or_default().lines().count()
        }

        /// The request that the machine's own note of the task is of.
        fn noted(&self) -> Option<Uuid> {
            let note = self.root.join(format!("launching/{}.jsonl", self.task.id));
            let note = std::fs::read_to_string(note).unwrap_or_default();
            let last = note.lines().rev().find(|line| !line.is_empty())?;
            let last: LaunchNote = serde_json::from_str(last).expect("a note");
            last.record.operation_id
        }

        /// A valid request of every kind, about the dispatch `record`.
        fn requests(&self, record: &Dispatch) -> Vec<(&'static str, Value)> {
            let query = self.query(Uuid::new_v4());
            let base = json!({"project": self.repo, "base": "main"});
            let cleanup = json!({
                "task": self.task.id, "number": 1, "title": self.task.title,
                "project": self.repo, "record": record, "fetch": false,
            });
            let requests = vec![
                ("launch-ready", json!({"project": self.repo, "host": null})),
                ("branches", base.clone()),
                ("resolve-base", base.clone()),
                ("validate-base", base),
                (
                    "find-agent",
                    json!({"record": record, "agent": "t1-implementer"}),
                ),
                (
                    "deliver",
                    json!({
                        "record": record, "agent": "t1-implementer", "pane": "w1:p1",
                        "label": null, "text": "hello",
                    }),
                ),
                ("launch", self.launch(Uuid::new_v4(), Some(record.clone()))),
                ("lookup-launch", query.clone()),
                ("ack-launch", query.clone()),
                ("undo-launch", query),
                ("inspect-cleanup", cleanup.clone()),
                ("clean", cleanup),
                ("close-workspace", json!({"record": record, "number": 1})),
                ("probe-pr", json!({"project": self.repo, "record": record})),
                (
                    "merge-pr",
                    json!({
                        "task": self.task.id, "number": 1, "project": self.repo,
                        "record": record, "method": "Merge",
                    }),
                ),
            ];
            let asked: Vec<_> = requests.iter().map(|(method, _)| *method).collect();
            assert_eq!(asked, METHODS, "one of each");
            requests
        }
    }

    fn code(answer: &Result<Value, CallError>) -> Option<&str> {
        match answer {
            Err(CallError::Refused(error)) => Some(&error.code),
            _ => None,
        }
    }

    /// Over a connection that is open already too: who is linked is read for each request.
    #[test]
    fn a_board_the_machine_is_not_linked_to_gets_nothing_done() {
        let rig = Rig::new("unlinked");
        let record = rig.dispatched();
        let linked = rig.connect();
        let ask = |method: &str, params| linked.connection.call(method, params, WAIT);
        let ready = json!({"project": rig.repo, "host": null});
        assert_eq!(ask("launch-ready", ready.clone()), Ok(json!("herdr")));

        let worktree = PathBuf::from(&record.worktree);
        for board in [None, Some("other-33333333")] {
            link_to(&rig.root, board);
            let made = rig.machine.hosts_made.load(Ordering::SeqCst);
            for (method, mut params) in rig.requests(&record) {
                // Saying that it is the right one helps nobody.
                params["board"] = json!(board);
                let answer = ask(method, params);
                assert_eq!(code(&answer), Some("other-home"), "{method}: {answer:?}");
            }
            let made_since = rig.machine.hosts_made.load(Ordering::SeqCst) - made;
            assert_eq!(
                made_since, 0,
                "{board:?}: git and Herdr were asked for nothing"
            );
        }
        assert_eq!(rig.starts(), 1);
        assert!(worktree.exists() && rig.root.join("home/herdr/w1").exists());
        link_to(&rig.root, Some("board-11111111"));
        assert_eq!(ask("launch-ready", ready), Ok(json!("herdr")));
    }

    #[test]
    fn a_repository_that_is_not_allowed_any_more_is_not_touched() {
        let rig = Rig::new("revoked");
        let record = rig.dispatched();
        let linked = rig.connect();
        // It is a file, and no repository is in it.
        rig.allow(&rig.root.join("agent"));
        let made = rig.machine.hosts_made.load(Ordering::SeqCst);
        // These name no repository, only an agent or a launch of the machine's own.
        let elsewhere = [
            "find-agent",
            "deliver",
            "lookup-launch",
            "ack-launch",
            "undo-launch",
            "close-workspace",
        ];
        let mut refused = Vec::new();
        for (method, params) in rig.requests(&record) {
            if !elsewhere.contains(&method) {
                let answer = linked.connection.call(method, params, WAIT);
                assert_eq!(code(&answer), Some("not-allowed"), "{method}: {answer:?}");
                refused.push(method);
            }
        }
        for method in ["launch", "inspect-cleanup", "clean", "probe-pr", "merge-pr"] {
            assert!(refused.contains(&method), "{method}");
        }
        assert_eq!(rig.machine.hosts_made.load(Ordering::SeqCst), made);
        assert!(Path::new(&record.worktree).exists());

        // Allowed again, each of them is understood and gets as far as a host.
        rig.allow(&rig.root);
        for (method, params) in rig.requests(&record) {
            let answer = linked.connection.call(method, params, WAIT);
            let code = code(&answer);
            assert!(
                !matches!(code, Some("not-allowed" | "invalid-params")),
                "{method}: {answer:?}"
            );
        }
        assert!(rig.machine.hosts_made.load(Ordering::SeqCst) > made);
    }

    /// Only the project of a relaunch is checked against the allowed roots, so its worktree and
    /// its workspace have to be that project's.
    #[test]
    fn a_relaunch_goes_nowhere_but_into_its_own_worktree() {
        let rig = Rig::new("foreign");
        let record = rig.dispatched();
        // Another repository's worktree, open in a workspace.
        let (other, foreign) = (rig.root.join("other"), rig.root.join("foreign"));
        git_ok(&rig.root, &["clone", "-q", "repo", "other"]);
        let at = foreign.to_str().expect("utf-8");
        git_ok(&other, &["worktree", "add", "-q", "-b", "theirs", at]);
        std::fs::create_dir_all(rig.root.join("home/herdr/w7")).expect("workspace");
        std::fs::write(rig.root.join("home/herdr/w7/path"), at).expect("workspace");

        let changed = |change: &dyn Fn(&mut Dispatch)| {
            let mut record = record.clone();
            change(&mut record);
            record
        };
        let refused = [
            (
                "another repository's worktree",
                changed(&|record| {
                    record.worktree = at.into();
                    record.session = "w7".into();
                }),
                "is not a worktree of",
            ),
            (
                "the repository itself",
                changed(&|record| {
                    record.worktree = rig.repo.to_str().expect("utf-8").into();
                    record.session = "w99".into();
                }),
                "is not a worktree of",
            ),
            (
                "a workspace on another checkout",
                changed(&|record| record.session = "w7".into()),
                "workspace w7 is not open on",
            ),
            (
                "a dispatch of the board's own machine",
                changed(&|record| record.env = None),
                "ran on another machine",
            ),
            (
                "a dispatch of a third machine",
                changed(&|record| record.env = Some(id("third-33333333"))),
                "ran on another machine",
            ),
        ];
        for (what, record, reason) in refused {
            let answer = rig.ask("launch", rig.launch(Uuid::new_v4(), Some(record)));
            assert!(
                matches!(&answer, Err(CallError::Refused(error)) if error.message.contains(reason)),
                "{what}: {answer:?}"
            );
            assert_eq!((rig.starts(), rig.noted()), (1, None), "{what}");
        }
        let again = rig.ask("launch", rig.launch(Uuid::new_v4(), Some(record.clone())));
        let again = again.expect("its own worktree");
        assert_eq!(again["record"]["worktree"], json!(record.worktree));
        assert_eq!(rig.starts(), 2);
    }

    /// It was typed into a pane that was there before, so nothing the machine could close would
    /// end it. The request stays open until someone answers for the agent.
    #[test]
    fn a_relaunch_that_cannot_be_taken_back_is_said_to_run() {
        let rig = Rig::new("reused");
        let record = rig.dispatched();
        let operation = Uuid::new_v4();
        let linked = rig.connect();
        let launched = linked
            .connection
            .call("launch", rig.launch(operation, Some(record)), WAIT);
        launched.expect("relaunched");
        let held = linked
            .connection
            .call("undo-launch", rig.query(operation), WAIT);
        let held = held.expect("an answer");
        drop(linked);
        let later = rig.ask_next("undo-launch", rig.query(operation));
        for left in [held, later] {
            assert_eq!(left["workspace_open"], true, "{left}");
            assert_eq!(left["what"], "the agent relaunched in workspace w1");
        }
        let found = rig.ask_next("lookup-launch", rig.query(operation));
        assert_eq!(found["launched"]["record"]["session"], "w1", "{found}");
        assert_eq!((rig.starts(), rig.noted()), (2, Some(operation)));
        rig.ask_next("ack-launch", rig.query(operation));
        assert_eq!(rig.noted(), None);
    }

    /// The answer to the first look may be lost as well, so each look says the same until the
    /// board has the worktree on record.
    #[test]
    fn a_worktree_without_an_agent_is_found_until_it_is_on_record() {
        let rig = Rig::new("orphan");
        let operation = Uuid::new_v4();
        let worktree = rig.cut_off(operation, LaunchStage::Creating, None);
        let at = worktree.to_str().expect("utf-8");
        for _ in 0..2 {
            let found = rig.ask_next("lookup-launch", rig.query(operation));
            let record = &found["worktree"]["record"];
            assert_eq!(record["worktree"], at, "{found}");
            assert_eq!(record["session"], "w1", "{found}");
        }
        // The request itself is over, however late it arrives.
        let late = rig.ask("launch", rig.launch(operation, None));
        assert!(
            matches!(&late, Err(CallError::Refused(error)) if error.message.contains("is over")),
            "{late:?}"
        );
        assert_eq!(rig.noted(), Some(operation));
        rig.ask_next("ack-launch", rig.query(operation));
        assert_eq!((rig.noted(), rig.starts()), (None, 0));
        assert!(worktree.exists(), "the board's to clean up now");
    }

    /// The launch went on in the worktree of one that was cut off before it, and was cut off too.
    /// It made only the workspace, yet nothing has the worktree on record.
    #[test]
    fn a_worktree_two_cut_off_launches_shared_is_taken_back_whole() {
        let rig = Rig::new("shared");
        let operation = Uuid::new_v4();
        let undo = LaunchUndo {
            project: rig.repo.clone(),
            created: Created::Workspace,
            resumed: true,
        };
        let worktree = rig.cut_off(operation, LaunchStage::Created, Some(undo));
        assert_eq!(
            rig.ask_next("undo-launch", rig.query(operation)),
            Value::Null
        );
        assert!(!worktree.exists());
        assert_eq!(git_ok(&rig.repo, &["branch", "--list", "tsk/*"]), "");
        assert_eq!((rig.noted(), rig.starts()), (None, 0));
    }

    /// A word about a request the board gave up arrives while the answer to a later one is lost.
    #[test]
    fn an_old_request_says_nothing_about_a_newer_launch() {
        let rig = Rig::new("stale");
        let (old, new) = (Uuid::new_v4(), Uuid::new_v4());
        let stale = |ask: &dyn Fn(&str, Value) -> Value| {
            assert_eq!(ask("lookup-launch", rig.query(old)), json!("nothing"));
            assert_eq!(ask("ack-launch", rig.query(old)), Value::Null);
            assert_eq!(ask("undo-launch", rig.query(old)), Value::Null);
            assert_eq!(rig.noted(), Some(new), "the newer one's note stays");
        };
        let linked = rig.connect();
        let launched = linked
            .connection
            .call("launch", rig.launch(new, None), WAIT);
        launched.expect("launched");
        // Over the connection that still holds the newer launch, and then over others.
        stale(&|method, params| {
            let answer = linked.connection.call(method, params, WAIT);
            answer.unwrap_or_else(|error| panic!("{method}: {error}"))
        });
        drop(linked);
        stale(&|method, params| rig.ask_next(method, params));

        let found = rig.ask_next("lookup-launch", rig.query(new));
        let worktree = found["launched"]["record"]["worktree"].as_str();
        assert!(Path::new(worktree.expect("found")).exists(), "{found}");
        assert_eq!(rig.starts(), 1);
        rig.ask_next("ack-launch", rig.query(new));
        assert_eq!(rig.noted(), None);
    }
}
