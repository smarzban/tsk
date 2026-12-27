//! The router and its links: a machine that answers, one that is away, and one that is slow.

use std::io::pipe;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use uuid::Uuid;

use super::record::elsewhere;
use crate::dispatch::exec::{
    Approved, Approver, Connector, EnvironmentExecutor, ExecutionRouter, LinkError, Linked,
    NotApproved, METHODS,
};
use crate::dispatch::{
    ask_after_agent, AgentCheck, ClosingMessage, Delivery, DispatchHost, HostKind, ReplyJob,
    RootPaneError, StartRoute, SystemDispatchHost,
};
use crate::domain::{
    ApprovedAction, Dispatch, DomainState, EnvId, LaunchManifest, ProvenanceOrigin, SignedManifest,
    Task, TaskScope,
};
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
    let record = Dispatch {
        env,
        operation_id: Some(Uuid::from_u128(number.into())),
        ..elsewhere()
    };
    state.record_dispatch(id, record).expect("dispatch");
    Task {
        number: Some(number),
        ..state.get(id).expect("task").clone()
    }
}

/// The event loop asks only over a link that is open already. Until then the machine counts as
/// out of reach, never as one whose agent is gone.
#[test]
fn the_event_loop_never_waits_for_a_link_to_open() {
    let (away, asked, answer) = Away::new();
    let router = ExecutionRouter::through(away, Signs).at_once();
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

    let machine = OneOfTwo::connector();
    let connected = Arc::clone(&machine.connected);
    let router = ExecutionRouter::through(machine, Signs).at_once();
    let there = router.remote(&id("box-22222222"));
    let app = Path::new("/w/app");
    assert!(there.branches(app).is_err());
    eventually("the link opens", || {
        there
            .branches(app)
            .is_err_and(|why| why.reason().contains("nobody said where"))
    });
    assert_eq!(connected.load(Ordering::SeqCst), 1);
    // A refusal is an answer.
    let answered = [(id("box-22222222"), true)].into();
    assert_eq!(router.take_reached(), answered);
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
        .routing(ExecutionRouter::through(away, Signs).at_once());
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

/// The workspace of a worktree that is gone is on that machine. The board hears of it once somebody
/// there answered, and goes on meanwhile.
#[test]
fn closing_a_workspace_on_a_machine_that_is_away_holds_up_nobody() {
    let hub = WorkerHub::new();
    let (away, asked, answer) = Away::new();
    let mut host = SystemDispatchHost::in_state_dir("/nonexistent")
        .on(HostKind::Herdr)
        .waking(hub.waker())
        .routing(ExecutionRouter::through(away, Signs).at_once());
    let task = dispatched(1, Some(id("box-22222222")));
    let record = task.dispatch.expect("record");
    let closing = host.begin_workspace_closes(vec![(record, 1)]);
    // It waits for the machine there, as nothing on the event loop does.
    asked.recv_timeout(WAIT).expect("under way");
    assert_eq!(closing.take(), None);
    drop(answer);
    let mut closed = None;
    eventually("it lands", || {
        closed = closing.take();
        closed.is_some()
    });
    let closed = closed.expect("landed");
    let [(what, Some(why))] = closed.as_slice() else {
        panic!("{closed:?}");
    };
    assert_eq!(*what, crate::dispatch::WorkspaceCleanup::Kept);
    assert!(why.contains("no route to host"), "{why}");
    eventually("the board is woken", || {
        hub.drain().contains(&WorkerEvent::CleanupRow)
    });
}

/// What a machine does not say is never taken for an answer.
#[test]
fn a_machine_whose_tsk_cannot_dispatch_says_to_update_it() {
    let machine = Two {
        methods: vec!["ping"],
        ..OneOfTwo::connector()
    };
    let router = ExecutionRouter::through(machine, Signs);
    let mut there = router.remote(&id("box-22222222"));
    let reason = there.branches(Path::new("/w/app")).expect_err("too old");
    let reason = reason.reason();
    assert!(reason.contains("does not run agents"), "{reason}");
    let found = there.find_agent(&elsewhere(), None).expect_err("unknown");
    assert!(matches!(found, RootPaneError::Failed(_)), "{found:?}");
}

/// Two joined machines: `slow` says nothing before it is let go, `quick` answers at once.
struct Two {
    let_go: Arc<(Mutex<bool>, Condvar)>,
    /// What each was told to hand its agents, in the order it was told.
    told: Arc<Mutex<Vec<(EnvId, String)>>>,
    /// What each says it can do.
    methods: Vec<&'static str>,
    connected: Arc<AtomicUsize>,
}

struct OneOfTwo {
    env: EnvId,
    two: Two,
}

impl OneOfTwo {
    fn connector() -> Two {
        Two {
            let_go: Arc::default(),
            told: Arc::default(),
            methods: METHODS.to_vec(),
            connected: Arc::default(),
        }
    }
}

/// Has the owner's word for everything. Nobody here looks at the signature.
struct Signs;

impl Approver for Signs {
    fn approve(
        &self,
        _: Option<Uuid>,
        action: ApprovedAction,
        _: bool,
    ) -> Result<Approved, NotApproved> {
        let manifest = LaunchManifest {
            version: crate::domain::MANIFEST_VERSION,
            approval_id: Uuid::new_v4(),
            operation_id: Uuid::new_v4(),
            board_generation: Uuid::nil(),
            task_id: Uuid::nil(),
            number: 1,
            execution_generation: 0,
            runner_device_id: Uuid::nil(),
            project_id: "/w/app".into(),
            profile_name: "implementer".into(),
            action,
        };
        let signed = SignedManifest {
            manifest: manifest.canonical(),
            signature: String::new(),
        };
        Ok(Approved {
            manifest,
            signed,
            execution_generation: 0,
        })
    }

    fn is_over(&self, _: Uuid, _: Uuid) {}
}

impl Handler for OneOfTwo {
    fn request(&self, _: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
        if self.env.as_str().starts_with("slow") {
            let (gone, changed) = &*self.two.let_go;
            let gone = gone.lock().expect("gate");
            drop(changed.wait_while(gone, |gone| !*gone).expect("gate"));
        }
        assert_eq!(params["link"], 1);
        let ask = &params["ask"];
        match method {
            "branches" => Err(RpcError::new("unknown-project", "nobody said where")),
            "find-agent" => {
                // Tests name each dispatch after its task's number.
                let dispatch: Uuid = serde_json::from_value(ask["dispatch"].clone()).expect("id");
                let agent = format!("t{}-implementer", dispatch.as_u128());
                Ok(json!({"Ok": {
                    "pane": "w1:p1", "label": agent, "agent": {"Present": {"name": agent}},
                }}))
            }
            "deliver" => {
                let approval: SignedManifest =
                    serde_json::from_value(ask["approval"].clone()).expect("approval");
                let approved = LaunchManifest::parse(&approval.manifest).expect("manifest");
                let ApprovedAction::Deliver { text, .. } = approved.action else {
                    panic!("{approved:?}");
                };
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
        self.connected.fetch_add(1, Ordering::SeqCst);
        let there = OneOfTwo {
            env: env.clone(),
            two: Two {
                let_go: Arc::clone(&self.let_go),
                told: Arc::clone(&self.told),
                ..OneOfTwo::connector()
            },
        };
        let hello = Hello::new(env.clone(), &self.methods);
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
            link: 1,
            connection,
        })
    }
}

/// Each joined machine has a lane of its own: one that is slow holds up its own replies, which
/// then arrive in order, and none of another's.
#[test]
fn replies_to_two_machines_wait_only_for_their_own() {
    let (slow, quick) = (id("slow-22222222"), id("quick-33333333"));
    let two = OneOfTwo::connector();
    let (let_go, told) = (Arc::clone(&two.let_go), Arc::clone(&two.told));
    let mut host = SystemDispatchHost::in_state_dir("/nonexistent")
        .routing(ExecutionRouter::through(two, Signs).at_once());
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
