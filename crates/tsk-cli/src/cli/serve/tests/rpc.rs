//! What each role may do, what each gets to see, and who hears of a change: asked over a link, the
//! way a device asks.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;
use uuid::Uuid;

use super::super::link::Point;
use super::super::rpc::change::Replay;
use super::super::rpc::{Caller, Replayed, Watch};
use super::*;
use crate::dispatch::take_launches;
use crate::domain::{
    acting_as, AgentHost, Assignee, BlockDraft, BlockOn, Dispatch, DomainState, HumanStatus,
    ProvenanceOrigin, ReviewDraft, Task, TaskScope, OWNER,
};
use crate::transport::{Handler, Peer, RpcError};

/// In the prompt, the environment and the terminal of agents. None of it may ever be sent.
const SECRETS: [&str; 7] = [
    "SECRET-ARGV",
    "SECRET-PROMPT",
    "SECRET-ENV",
    "SECRET-SESSION",
    "SECRET-REMOTE",
    "SECRET-REF",
    "SECRET-UNDO",
];
/// Paths on Home, for its owner only.
const HOME_PATHS: [&str; 2] = ["/HOME-WORKTREE", "/HOME-CHECKOUT"];

/// A device that hears what it is told.
pub(super) struct Client {
    link: Connection,
    told: Receiver<(String, Value)>,
    pub(super) device: Device,
}

struct Listening(Mutex<std::sync::mpsc::Sender<(String, Value)>>);

impl Handler for Listening {
    fn request(&self, _: &Peer, method: &str, _: Value) -> Result<Value, RpcError> {
        Err(RpcError::unknown_method(method))
    }

    fn notification(&self, _: &Peer, method: &str, params: Value) {
        let _ = self.0.lock().unwrap().send((method.to_string(), params));
    }
}

impl Client {
    pub(super) fn ask(&self, method: &str, params: Value) -> Result<Value, String> {
        match self.link.call(method, params, WAIT) {
            Ok(answer) => Ok(answer),
            Err(CallError::Refused(error)) => Err(error.code),
            Err(error) => panic!("{method}: {error}"),
        }
    }

    pub(super) fn read(&self, method: &str) -> Value {
        let answer = self.ask(method, Value::Null);
        answer.unwrap_or_else(|code| panic!("{method}: {code}"))
    }

    fn change(&self, change: Value) -> Result<Value, String> {
        self.ask("change", json!({ "changes": [change] }))
    }

    /// Take back what the board shows as the last thing.
    fn undo(&self) -> Result<Value, String> {
        let board = self.read("board");
        let last = board["undo"].as_array().and_then(|undo| undo.last());
        let entry = last.map_or("none", |last| last["entry"].as_str().expect("a name"));
        self.change(json!({"undo": {"entry": entry}}))
    }

    /// Who is there, as this device is told.
    fn present(&self) -> Vec<Value> {
        let present = self.read("presence")["here"].clone();
        present.as_array().expect("a list").clone()
    }

    fn numbers(&self) -> BTreeSet<u64> {
        let board = self.read("board");
        let tasks = board["tasks"].as_array().expect("tasks").clone();
        tasks
            .iter()
            .filter_map(|task| task["number"].as_u64())
            .collect()
    }
}

/// A Home with a device of each role on its board.
pub(super) struct World {
    home: Dir,
    board: Arc<Board>,
    /// What the devices keep.
    kept: Vec<Dir>,
}

impl World {
    pub(super) fn new() -> Self {
        let home = Dir::new();
        let board = Board::open(&home.0, quiet()).expect("board");
        Self {
            home,
            board,
            kept: Vec::new(),
        }
    }

    fn store(&self) -> TaskStore {
        TaskStore::new(&self.home.0)
    }

    pub(super) fn state(&self) -> DomainState {
        self.store().load().expect("load")
    }

    pub(super) fn task(&self, number: u64) -> Task {
        let state = self.state();
        state.task_by_number(number).expect("task").clone()
    }

    fn document(&self) -> Vec<u8> {
        fs::read(self.store().state_file()).expect("read")
    }

    /// Put the store back to `document`, as another process would replace it.
    fn put_back(&self, document: &[u8]) {
        replace(&self.store().state_file(), document);
    }

    /// Change the board as someone at Home does.
    pub(super) fn at_home<T>(&self, change: impl FnOnce(&mut DomainState) -> T) -> T {
        self.store()
            .locked_transition(|state| Ok(change(state)))
            .expect("save")
    }

    pub(super) fn client(&mut self, name: &str, role: Role) -> Client {
        let kept = Dir::new();
        let code = self.home.pair(name, role);
        joins(&kept, &self.board, URL, false, &code.shown()).expect("joined");
        let client = self.connect(&kept, "0.16.0");
        self.kept.push(kept);
        client
    }

    fn connect(&self, kept: &Dir, tsk: &str) -> Client {
        let own = read_home(&kept.0).expect("read").expect("paired");
        let claim = Claim::Device {
            id: own.device_id,
            home: Home {
                id: own.home_id,
                generation: own.board_generation,
            },
        };
        let (streams, _) = arrive(&self.board);
        let (streams, home, _) = prove(streams, claim, own.token, Some(AT), WAIT).expect("in");
        // Whatever it calls itself here: it says so to every Home.
        let mut hello = Hello::new(EnvId::parse("laptop-11111111").expect("id"), &[]);
        hello.tsk = tsk.to_string();
        let (send, told) = channel();
        let listening = Listening(Mutex::new(send));
        let link = connect(streams, &hello, Some(&home.id), listening, WAIT).expect("hello");
        let device = Devices::new(&self.home.0).get(own.device_id);
        Client {
            link,
            told,
            device: device.expect("read").expect("device"),
        }
    }

    /// What a request of `client` comes to right here: no link is there to end first.
    fn directly(&self, client: &Client, params: Value) -> Result<Value, String> {
        let changes = serde_json::from_value(params).expect("changes");
        let caller = self.caller(&client.device);
        let done = self.board.change(&caller, &changes);
        done.map(|done| json!(done)).map_err(|error| error.code)
    }

    fn caller(&self, device: &Device) -> Caller {
        Caller {
            device: device.id,
            home: Home {
                id: home_id(&self.home.0).expect("id"),
                generation: device.generation,
            },
        }
    }

    /// Have `then` run once the server gets to `point`.
    fn meanwhile(&self, point: Point, then: impl FnOnce() + Send + 'static) {
        *self.board.meanwhile.lock().unwrap() = Some((point, Box::new(then)));
    }

    fn was_there(&self) -> bool {
        self.board.meanwhile.lock().unwrap().is_none()
    }

    /// How often the links were woken so far.
    fn wakes(&self) -> u64 {
        self.board.live.wait_after(u64::MAX, Duration::ZERO)
    }

    /// Give the device `id` another role, as nothing in tsk does yet.
    fn set_role(home: &Path, id: Uuid, role: Role) {
        let path = home.join(DEVICES_FILE);
        let mut file: Value =
            serde_json::from_slice(&fs::read(&path).expect("read")).expect("json");
        let devices = file["devices"].as_array_mut().expect("devices");
        let device = devices.iter_mut().find(|it| it["id"] == json!(id));
        device.expect("device")["role"] = json!(role);
        replace(&path, file.to_string().as_bytes());
    }
}

/// Put `content` in the place of `file` in one step: the server looks at it all the time.
fn replace(file: &Path, content: &[u8]) {
    let beside = file.with_extension("beside");
    fs::write(&beside, content).expect("write");
    // Windows may refuse while someone reads it.
    eventually("replaced", || fs::rename(&beside, file).is_ok());
}

pub(super) fn project(path: &str) -> TaskScope {
    TaskScope::Project { path: path.into() }
}

pub(super) fn add(state: &mut DomainState, title: &str, scope: TaskScope) -> Uuid {
    let id = state.create(title, None, scope, ProvenanceOrigin::Manual, None);
    let id = id.expect("create");
    state.assign_numbers_for_persistence();
    id
}

pub(super) fn dispatched(on: Option<EnvId>) -> Dispatch {
    Dispatch {
        argv: vec!["SECRET-ARGV".into(), "SECRET-PROMPT".into()],
        worktree: "/HOME-WORKTREE".into(),
        branch: "tsk/t".into(),
        base: Some("main".into()),
        base_ref: Some("SECRET-REF".into()),
        base_commit: Some("0123abc".into()),
        base_remote: Some("SECRET-REMOTE".into()),
        host: AgentHost::Herdr,
        session: "SECRET-SESSION".into(),
        at: SystemTime::now(),
        cleaned: false,
        env: on,
        operation_id: Some(Uuid::new_v4()),
    }
}

/// The four devices, and a board with
///
/// - T1, the worker's: sent to its machine, after T2, up for review with one check and one step
/// - T2, which T1 waits for, itself after T3
/// - T3, in a project of its own
/// - T4, dispatched on Home, blocked by its agent
/// - T5, sent to the editor's machine and never dispatched
struct Four {
    world: World,
    clients: BTreeMap<Role, Client>,
}

const T1: u64 = 1;
const T2: u64 = 2;
const T3: u64 = 3;
const T4: u64 = 4;
const T5: u64 = 5;

impl Four {
    pub(super) fn new() -> Self {
        let mut world = World::new();
        fs::write(
            world.home.0.join("config.toml"),
            "[agent.claude]\ncommand = [\"SECRET-ARGV\"]\nprompt = \"SECRET-PROMPT\"\n\
             [agent.claude.env]\nTOKEN = \"SECRET-ENV\"\n",
        )
        .expect("config");
        let clients: BTreeMap<Role, Client> = Role::ALL
            .into_iter()
            .map(|role| (role, world.client(role.key(), role)))
            .collect();
        let machine = |role: Role| clients[&role].device.machine();
        world.at_home(|state| {
            let app = "/w/app";
            let [t1, t2] = ["own", "before it"].map(|title| add(state, title, project(app)));
            let t3 = add(state, "secret work", project("/w/other"));
            let [t4, t5] = ["at home", "elsewhere"].map(|title| add(state, title, project(app)));
            state
                .set_task_env(t1, Some(machine(Role::Worker)))
                .expect("env");
            state.set_after(t1, &[T2]).expect("after");
            state.set_after(t2, &[T3]).expect("after");
            state.add_step(t1, "a step").expect("step");
            let draft = ReviewDraft::from_input(None, &["it works".into()], None, BlockOn::You);
            let draft = draft.expect("draft");
            state.review(t1, draft, "worker").expect("review");
            for id in [t4, t5] {
                let claude = Assignee::agent("claude");
                state.assign(id, Some(claude)).expect("assign");
            }
            state.record_dispatch(t4, dispatched(None)).expect("record");
            let draft = BlockDraft::from_input(Some("why"), None, &[], BlockOn::You);
            state
                .block(t4, draft.expect("draft"), "claude")
                .expect("block");
            state
                .set_task_env(t5, Some(machine(Role::Editor)))
                .expect("env");
            let step = state.add_step(t3, "SECRET-UNDO").expect("step");
            state
                .with_steps_undo(t3, |state| state.rename_step(t3, step, "said"))
                .expect("rename");
            state
                .add_checkout(app, None, "/HOME-CHECKOUT")
                .expect("checkout");
        });
        Self { world, clients }
    }

    fn client(&self, role: Role) -> &Client {
        &self.clients[&role]
    }

    fn last_undo(&self) -> Value {
        let board = self.client(Role::Owner).read("board");
        let undo = board["undo"].as_array().expect("undo").last().cloned();
        undo.expect("one")["entry"].clone()
    }

    fn step(&self) -> Uuid {
        self.world.task(T1).steps[0].id
    }
}

/// Every kind of change there is, by what is said when one is asked for that is not.
fn kinds_of(what: impl Fn(Value) -> String) -> BTreeSet<String> {
    let message = what(json!({ "no-such-kind": {} }));
    let (_, kinds) = message.split_once("expected one of ").expect("a list");
    let names = kinds.split('`').skip(1).step_by(2);
    names.map(str::to_string).collect()
}

/// Changes on the worker's own task, with what each role hears: nothing when it is done, else the
/// code of the refusal. In the order of the roles.
fn matrix(four: &Four) -> Vec<(Value, [&'static str; 4])> {
    const NO: &str = "role-refused";
    const HOME: &str = "home-only";
    /// No approval of the task as it is. Only the owner gets as far as that.
    const STALE: [&str; 4] = [NO, NO, NO, "approval-stale"];
    const WORK: [&str; 4] = [NO, "", "", ""];
    const EDIT: [&str; 4] = [NO, NO, "", ""];
    const OWNER_ONLY: [&str; 4] = [NO, NO, NO, ""];
    /// Nobody, and the owner hears that it is for Home.
    const NOBODY: [&str; 4] = [NO, NO, NO, HOME];
    let step = four.step();
    let on = |status: &str| json!({"status": {"task": T1, "status": status}});
    let steps = |change: Value| json!({"steps": {"task": T1, "step": change}});
    let attach =
        |target: &str| json!({"artifact": {"task": T1, "artifact": {"add": {"target": target}}}});
    let handed = |words: Value| json!({"status": {"task": T1, "status": "review", "words": words}});
    let edit = |field: &str, value: Value| json!({"edit": {"task": T1, field: value}});
    vec![
        // A hand-back, with words and without.
        (on("blocked"), WORK),
        (on("review"), WORK),
        (
            json!({"status": {"task": T1, "status": "blocked", "words": {"why": "a key"}}}),
            WORK,
        ),
        (
            handed(
                json!({"done": "all of it", "checks": ["look"], "artifacts": ["https://a.dev/1"]}),
            ),
            WORK,
        ),
        // Every other status, each a plain one.
        (on("open"), EDIT),
        (on("ready"), EDIT),
        (on("done"), EDIT),
        (
            json!({"status": {"task": T1, "status": "started", "force": true}}),
            EDIT,
        ),
        // What would reach an agent.
        (
            json!({"status": {"task": T1, "status": "started", "again": true}}),
            NOBODY,
        ),
        (
            json!({"status": {"task": T1, "status": "done", "clean": true}}),
            NOBODY,
        ),
        (
            json!({"status": {"task": T1, "status": "done", "merge": true}}),
            NOBODY,
        ),
        (
            json!({"status": {"task": T1, "status": "review", "clean": true}}),
            NOBODY,
        ),
        (
            json!({"reply": {"task": T1, "text": "go on", "send": true}}),
            NOBODY,
        ),
        // Steps.
        (
            steps(json!({"check": {"steps": [step], "done": true}})),
            WORK,
        ),
        (steps(json!({"toggle": {"step": step}})), WORK),
        (steps(json!({"add": {"text": "more"}})), EDIT),
        (
            steps(json!({"rename": {"step": step, "text": "other"}})),
            EDIT,
        ),
        (steps(json!({"move": {"step": step, "to": 0}})), EDIT),
        (steps(json!({"remove": {"step": step}})), EDIT),
        (
            json!({"checks": {"task": T1, "set": [[1, "passed"]]}}),
            WORK,
        ),
        (json!({"reply": {"task": T1, "text": "a word"}}), WORK),
        // Artifacts: a worker's are https:// or nothing.
        (attach("https://a.dev/pull/1"), WORK),
        (attach("HTTPS://a.dev/pull/1"), WORK),
        (attach("http://a.dev/pull/1"), EDIT),
        (attach("/etc/passwd"), EDIT),
        (attach("C:\\work\\notes.md"), EDIT),
        (
            attach("file:///etc/passwd"),
            [NO, NO, "invalid-artifact", "invalid-artifact"],
        ),
        (
            attach("\\\\server\\share"),
            [NO, NO, "invalid-artifact", "invalid-artifact"],
        ),
        (
            attach("javascript:alert(1)"),
            [NO, NO, "invalid-artifact", "invalid-artifact"],
        ),
        (handed(json!({"artifacts": ["http://a.dev"]})), EDIT),
        (
            handed(json!({"artifacts": ["https://a.dev", "/etc/passwd"]})),
            EDIT,
        ),
        (
            json!({"artifact": {"task": T1, "artifact": {"remove": {"target": "https://a.dev"}}}}),
            [NO, NO, "unknown-artifact", "unknown-artifact"],
        ),
        // The rest of an editor's work.
        (json!({"add": {"title": "new", "project": "/w/app"}}), EDIT),
        (edit("title", json!("other")), EDIT),
        (edit("notes", json!("other")), EDIT),
        (edit("append_notes", json!("more")), EDIT),
        (edit("project", Value::Null), EDIT),
        (edit("thread", json!("v2")), EDIT),
        (edit("assignee", json!("claude")), EDIT),
        (edit("base", json!("main")), EDIT),
        (edit("checkout", json!("branch")), EDIT),
        (edit("machine", Value::Null), EDIT),
        (edit("due", json!("2027-01-02")), EDIT),
        (edit("after", json!([])), EDIT),
        (edit("on", json!("sam")), EDIT),
        (json!({"archive": {"task": T1, "archived": true}}), EDIT),
        (
            json!({"checkout": {"path": "/src/app", "project": "/w/app"}}),
            EDIT,
        ),
        // The owner's own.
        (json!({"delete": {"task": T1}}), OWNER_ONLY),
        (
            json!({"edit-reply": {"task": T1, "reply": 0, "text": "x"}}),
            [NO, NO, NO, "unknown-reply"],
        ),
        (
            json!({"delete-reply": {"task": T1, "reply": 0}}),
            [NO, NO, NO, "unknown-reply"],
        ),
        (
            json!({"project-title": {"project": "/w/app", "title": "App"}}),
            OWNER_ONLY,
        ),
        (
            json!({"project-archive": {"project": "/w/app", "archived": true}}),
            OWNER_ONLY,
        ),
        (json!({"hide-assignee": {"name": "sam"}}), OWNER_ONLY),
        (
            json!({"approve": {"task": T1, "approval": {"manifest": "{}", "signature": ""}}}),
            STALE,
        ),
        (json!({"undo": {"entry": four.last_undo()}}), OWNER_ONLY),
    ]
}

/// Each role against each kind of change: what is refused leaves the store as it was, byte for
/// byte, and what is not is there afterwards.
#[test]
fn each_role_makes_the_changes_it_may_and_no_other() {
    let four = Four::new();
    let rows = matrix(&four);
    let said = |change: Value| {
        let changes = json!({ "changes": [change] });
        let asked = four.client(Role::Owner).link.call("change", changes, WAIT);
        match asked {
            Err(CallError::Refused(error)) => error.message,
            other => panic!("{other:?}"),
        }
    };
    let tried: BTreeSet<String> = rows
        .iter()
        .flat_map(|(change, _)| change.as_object().expect("a change").keys().cloned())
        .collect();
    assert_eq!(tried, kinds_of(said), "every kind of change has a row");

    let before = four.world.document();
    for (change, expected) in rows {
        for (role, expected) in Role::ALL.into_iter().zip(expected) {
            let done = four.client(role).change(change.clone());
            let after = four.world.document();
            match expected {
                "" => {
                    let answer = done.unwrap_or_else(|code| panic!("{role:?} {change}: {code}"));
                    assert!(answer["board"]["version"].is_string());
                    // A move to where it is, or a review that is open, is done already.
                    let same = change.to_string().contains("\"move\"")
                        || change == json!({"status": {"task": T1, "status": "review"}});
                    assert_eq!(after == before, same, "{role:?} {change}");
                }
                code => {
                    assert_eq!(done.expect_err("refused"), code, "{role:?} {change}");
                    assert!(after == before, "{role:?} {change}: something was saved");
                }
            }
            four.world.put_back(&before);
        }
    }
}

/// The same for reads, and for what has no method at all: devices, backups and launches are for
/// whoever sits at Home, also when the owner asks.
#[test]
fn each_role_reads_and_none_reaches_what_is_not_served() {
    let four = Four::new();
    let before = (four.world.document(), registry(&four.world.home));
    for (role, client) in &four.clients {
        for method in ["ping", "board", "projects", "presence", "watch"] {
            client.read(method);
        }
        let task = client.ask("task", json!({ "task": T1 }));
        assert_eq!(task.expect("own")["title"], "own", "{role:?}");
        // The editor's machine runs no agents, and no git runs here instead.
        let machine = four.client(Role::Editor).device.machine();
        for env in [None, Some(machine)] {
            let asked = json!({"project": "/w/app", "env": env, "base": "main"});
            let expected = match role {
                Role::ReadOnly | Role::Worker => Err("role-refused".to_string()),
                Role::Editor | Role::Owner => Ok(json!("nobody")),
            };
            assert_eq!(client.ask("check-base", asked), expected, "{role:?}");
        }
        for method in [
            "pair",
            "revoke",
            "devices",
            "serve-pair",
            "serve-revoke",
            "backup",
            "restore",
            "trash",
            "dispatch",
            "clean",
            "merge",
            "launch",
            "relay",
            "board-load",
            "board-save",
            "env",
            "config",
            "update",
            "Board",
            "",
        ] {
            let refused = client.ask(method, json!({"name": "worker", "role": "owner"}));
            assert_eq!(refused, Err("unknown-method".into()), "{role:?} {method}");
        }
        // A field that nobody knows is refused, wherever it stands.
        for (method, params) in [
            ("ping", json!({"x": 1})),
            ("board", json!({"role": "owner"})),
            ("board", json!({"undo": true})),
            ("task", json!({"task": T1, "raw": true})),
            ("task", json!({"task": "T1"})),
            ("task", json!({})),
            ("presence", json!({"revoked": true})),
            ("change", json!({})),
            ("change", json!({"changes": []})),
            ("change", json!({"changes": [], "role": "owner"})),
            (
                "change",
                json!({"actor": "you", "changes": [{"reply": {"task": T1, "text": "x"}}]}),
            ),
            (
                "change",
                json!({"changes": [{"reply": {"task": T1, "text": "x", "by": "you"}}]}),
            ),
            (
                "change",
                json!({"changes": [{"status": {"task": T1, "status": "review", "dispatch": {}}}]}),
            ),
            (
                "change",
                json!({"changes": [{"status": {"task": T1, "status": "review", "words": {"by": "you"}}}]}),
            ),
            ("change", json!({"changes": [{"dispatch": {"task": T1}}]})),
            ("change", json!({"changes": [{"pair": {"name": "x"}}]})),
            ("change", json!({"changes": [{"undo": {}}]})),
            (
                "change",
                json!({"changes": [{"undo": {"entry": "a"}}, {"undo": {"entry": "a"}}]}),
            ),
        ] {
            let refused = client.ask(method, params.clone());
            assert_eq!(
                refused,
                Err("invalid-params".into()),
                "{role:?} {method} {params}"
            );
        }
        let many = vec![json!({"reply": {"task": T1, "text": "x"}}); 257];
        let many = client.ask("change", json!({ "changes": many }));
        assert_eq!(many, Err("invalid-params".into()));
    }
    let after = (four.world.document(), registry(&four.world.home));
    assert!(before == after, "nothing was saved");
}

/// A worker changes its own tasks, and reads the ones right before them. Any other is not there for
/// it: it hears the same as of one that never was.
#[test]
fn a_worker_changes_its_own_tasks_and_reads_what_they_wait_for() {
    let four = Four::new();
    let worker = four.client(Role::Worker);
    assert_eq!(worker.numbers(), BTreeSet::from([T1, T2]));
    let everyone = BTreeSet::from([T1, T2, T3, T4, T5]);
    for role in [Role::ReadOnly, Role::Editor, Role::Owner] {
        assert_eq!(four.client(role).numbers(), everyone, "{role:?}");
    }
    let keys = |projects: Value| -> Vec<String> {
        let projects = projects.as_array().expect("projects").clone();
        let keys = projects.iter().map(|project| project["key"].as_str());
        keys.map(|key| key.expect("a key").to_string()).collect()
    };
    assert_eq!(keys(worker.read("projects")), ["/w/app"]);
    assert_eq!(keys(worker.read("board")["projects"].clone()), ["/w/app"]);
    let editors = four.client(Role::Editor).read("projects");
    assert_eq!(keys(editors), ["/w/app", "/w/other"]);
    let board = worker.read("board");
    assert_eq!(board["agents"], json!([]));
    assert_eq!(board["machines"].as_array().map(Vec::len), Some(1));
    assert!(!board.to_string().contains("secret work"));

    let before = four.world.document();
    let id = |number| json!(four.world.task(number).id);
    let others = [
        json!(T3),
        json!(T4),
        json!(T5),
        id(T3),
        id(T4),
        json!(99),
        json!(Uuid::new_v4()),
    ];
    for task in &others {
        let there = worker.ask("task", json!({ "task": task }));
        assert_eq!(there, Err("unknown-task".into()), "{task}");
        for change in [
            json!({"status": {"task": task, "status": "blocked"}}),
            json!({"status": {"task": task, "status": "review", "words": {"done": "x"}}}),
            json!({"steps": {"task": task, "step": {"toggle": {"step": four.step()}}}}),
            json!({"checks": {"task": task, "set": [[1, "passed"]]}}),
            json!({"artifact": {"task": task, "artifact": {"add": {"target": "https://a.dev"}}}}),
            json!({"reply": {"task": task, "text": "x"}}),
        ] {
            let refused = worker.change(change.clone());
            assert_eq!(refused, Err("unknown-task".into()), "{change}");
        }
    }
    // Nor does it learn which numbers there are from what it may name.
    for number in [T3, 99] {
        let words = json!({"on": format!("T{number}")});
        let block = json!({"status": {"task": T1, "status": "blocked", "words": words}});
        assert_eq!(worker.change(block), Err("invalid-blocker".into()));
    }
    // One change that is not its own takes the others with it.
    let mixed = json!({"changes": [
        {"reply": {"task": T1, "text": "mine"}},
        {"reply": {"task": T4, "text": "not mine"}},
    ]});
    assert_eq!(worker.ask("change", mixed), Err("unknown-task".into()));
    assert!(four.world.document() == before, "nothing was saved");

    // What it waits for is there to be read, whatever could be done to it.
    let step = four.world.at_home(|state| {
        let id = state.task_by_number(T2).expect("task").id;
        let step = state.add_step(id, "a step").expect("step");
        let draft = ReviewDraft::from_input(None, &["it works".into()], None, BlockOn::You);
        let draft = draft.expect("draft");
        state.review(id, draft, "claude").expect("review");
        step
    });
    let before = four.world.document();
    let there = worker.ask("task", json!({ "task": T2 })).expect("read");
    assert_eq!(there["title"], "before it");
    for change in [
        json!({"status": {"task": T2, "status": "blocked"}}),
        json!({"status": {"task": T2, "status": "blocked", "words": {"why": "x"}}}),
        json!({"status": {"task": T2, "status": "review", "words": {"done": "x"}}}),
        json!({"steps": {"task": T2, "step": {"toggle": {"step": step}}}}),
        json!({"steps": {"task": T2, "step": {"check": {"steps": [step], "done": true}}}}),
        json!({"checks": {"task": T2, "set": [[1, "passed"]]}}),
        json!({"artifact": {"task": T2, "artifact": {"add": {"target": "https://a.dev"}}}}),
        json!({"reply": {"task": T2, "text": "x"}}),
    ] {
        let refused = worker.change(change.clone());
        assert_eq!(refused, Err("role-refused".into()), "{change}");
    }
    assert!(four.world.document() == before, "nothing was saved");
    // It may still say that it waits for it.
    let words = json!({"why": "not there yet", "on": "T2"});
    let block = json!({"status": {"task": T1, "status": "blocked", "words": words}});
    worker.change(block).expect("its own");

    // Its own is not touched by it any more once that is done.
    let step = four.step();
    four.world.at_home(|state| {
        let id = state.task_by_number(T1).expect("task").id;
        state.complete(id).expect("done");
        let _ = state.take_completed();
    });
    let before = four.world.document();
    let done = [
        json!({"status": {"task": T1, "status": "blocked"}}),
        json!({"status": {"task": T1, "status": "review"}}),
        json!({"status": {"task": T1, "status": "blocked", "words": {"why": "x"}}}),
        json!({"status": {"task": T1, "status": "review", "words": {"done": "x"}}}),
        json!({"steps": {"task": T1, "step": {"toggle": {"step": step}}}}),
        json!({"steps": {"task": T1, "step": {"check": {"steps": [step], "done": true}}}}),
        json!({"checks": {"task": T1, "set": [[1, "passed"]]}}),
        json!({"artifact": {"task": T1, "artifact": {"add": {"target": "https://a.dev"}}}}),
        json!({"reply": {"task": T1, "text": "x"}}),
    ];
    for change in done {
        let refused = worker.change(change.clone());
        assert_eq!(refused, Err("role-refused".into()), "{change}");
    }
    assert!(four.world.document() == before, "nothing was saved");
}

/// Of a task that is hidden from a worker not even the number shows, wherever another one names it.
#[test]
fn a_worker_sees_no_number_of_a_hidden_task() {
    let four = Four::new();
    let owner = four.client(Role::Owner);
    let set = |task: u64, status: &str| json!({"status": {"task": task, "status": status}});
    // T3 starts T2, which says so.
    owner.change(set(T2, "ready")).expect("ready");
    owner.change(set(T3, "done")).expect("done");
    assert_eq!(four.world.task(T2).status, HumanStatus::Started);
    let pending = Uuid::new_v4();
    four.world.at_home(|state| {
        let [t1, t2] = [T1, T2].map(|number| state.task_by_number(number).expect("task").id);
        state.add_after_id(t2, pending).expect("after");
        for on in [BlockOn::Task(T3), BlockOn::You] {
            state.set_status(t2, HumanStatus::Started).expect("started");
            let draft = BlockDraft::from_input(Some("why"), None, &[], on).expect("draft");
            state.block(t2, draft, "claude").expect("block");
        }
        for on in [T5, T3] {
            state.set_on(t2, BlockOn::Task(on)).expect("on");
        }
        state.set_on(t1, BlockOn::Task(T2)).expect("on");
    });
    let task = |role, number: u64| {
        let task = four.client(role).ask("task", json!({ "task": number }));
        task.expect("task")
    };
    let of_worker = task(Role::Worker, T2);
    assert_eq!(of_worker["after"], json!([]));
    assert_eq!(of_worker["after_ids"], json!([]));
    assert_eq!(of_worker["block"]["on"], "other:another task");
    assert_eq!(of_worker["past_blocks"][0]["on"], "other:another task");
    let started_by = |task: &Value| -> Vec<Value> {
        let history = task["history"].as_array().expect("history").iter();
        let after = history.map(|event| event["detail"]["after"].clone());
        after.filter(|after| !after.is_null()).collect()
    };
    assert_eq!(started_by(&of_worker), Vec::<Value>::new());
    let text = of_worker.to_string() + &four.client(Role::Worker).read("board").to_string();
    for hidden in ["task:3", "task:5", &pending.to_string()] {
        assert!(!text.contains(hidden), "{hidden}: {text}");
    }
    // What it sees is named, and the others see it all.
    assert_eq!(task(Role::Worker, T1)["after"], json!([T2]));
    assert_eq!(task(Role::Worker, T1)["block"]["on"], "task:2");
    for role in [Role::ReadOnly, Role::Editor, Role::Owner] {
        let whole = task(role, T2);
        assert_eq!(whole["after"], json!([T3]), "{role:?}");
        assert_eq!(whole["after_ids"], json!([pending]), "{role:?}");
        assert_eq!(whole["block"]["on"], "task:3", "{role:?}");
        assert_eq!(started_by(&whole), [json!(T3)], "{role:?}");
    }
}

/// Whoever is revoked, or given a lesser role, gets nothing of what is saved after that, also when
/// they asked before.
#[test]
fn a_look_shows_nothing_that_was_saved_after_a_revoke() {
    let four = Four::new();
    let home = four.world.home.0.clone();
    let owner = &four.client(Role::Owner).device;
    let before = four.world.document();
    let look = |what: Box<dyn FnOnce() + Send>, method: &str| {
        let at = home.clone();
        four.world.meanwhile(Point::Look, move || {
            what();
            let saved = TaskStore::new(&at).locked_transition(|state| {
                let id = state.task_by_number(T1).expect("task").id;
                state
                    .edit(id, "saved after", None, project("/w/later"), None)
                    .expect("edit");
                Ok(state
                    .assign(id, Some(Assignee::person("sam")))
                    .expect("assign"))
            });
            assert_eq!(saved, Ok(true));
        });
        let params = match method {
            "task" => json!({ "task": T1 }),
            _ => Value::Null,
        };
        let caller = four.world.caller(owner);
        let board = &four.world.board;
        let answer = board.answer(&caller, &Watch::default(), method, params);
        assert!(four.world.was_there(), "{method}: it got that far");
        four.world.put_back(&before);
        answer.map_err(|error| error.code)
    };
    let id = owner.id;
    let as_role = |role: Role| -> Box<dyn FnOnce() + Send> {
        let at = home.clone();
        Box::new(move || World::set_role(&at, id, role))
    };
    // It is the owner's yet, who sees it all.
    let board = look(as_role(Role::Owner), "board").expect("the owner's");
    assert!(board.to_string().contains("saved after") && !board["undo"].is_null());
    // The owner's undo is not for someone who was only a reader when that was saved.
    let board = look(as_role(Role::ReadOnly), "board").expect("a reader's");
    assert_eq!(board["you"]["role"], "read-only");
    assert!(board["undo"].is_null() && !board.to_string().contains("/HOME-"));
    for (method, there) in [
        ("board", Ok(())),
        ("projects", Ok(())),
        ("task", Err("unknown-task")),
    ] {
        World::set_role(&home, id, Role::Owner);
        let answer = look(as_role(Role::Worker), method);
        // None of the tasks is that machine's.
        let text = answer.as_ref().map(Value::to_string).unwrap_or_default();
        assert!(
            !text.contains("saved after") && !text.contains("/w/"),
            "{text}"
        );
        assert_eq!(answer.map(drop), there.map_err(String::from), "{method}");
    }
    World::set_role(&home, id, Role::Owner);
    let registry = fs::read(home.join(DEVICES_FILE)).expect("read");
    for method in ["board", "projects", "task"] {
        let at = home.clone();
        let revoked = Box::new(move || drop(revoke(&at, "owner").expect("revoked")));
        assert_eq!(look(revoked, method), Err("revoked".into()), "{method}");
        replace(&home.join(DEVICES_FILE), &registry);
    }
}

/// Whose task it is goes by where its agent runs, else by where it was sent. Not by which machine
/// has the project, and not by what a device calls itself.
#[test]
fn a_task_is_the_workers_by_what_home_wrote_down() {
    let four = Four::new();
    let worker = four.client(Role::Worker);
    let machine = worker.device.machine();
    let with = |change: &dyn Fn(&mut DomainState)| {
        let before = four.world.document();
        four.world.at_home(|state| change(state));
        let numbers = worker.numbers();
        four.world.put_back(&before);
        numbers
    };
    let id = |number: u64| four.world.task(number).id;
    let (t1, t3) = (id(T1), id(T3));
    // Its agent runs there, wherever the task would go next.
    let there = with(&|state| {
        let record = dispatched(Some(machine.clone()));
        state.record_dispatch(t3, record).expect("record");
    });
    assert_eq!(there, BTreeSet::from([T1, T2, T3]));
    // It is sent there, and its agent runs at Home yet.
    let busy = with(&|state| {
        state.record_dispatch(t1, dispatched(None)).expect("record");
    });
    assert_eq!(busy, BTreeSet::new());
    // The agent is done there and cleaned up after, and nothing else sends it there.
    let over = with(&|state| {
        let mut record = dispatched(Some(machine.clone()));
        state.record_dispatch(t3, record.clone()).expect("record");
        record.cleaned = true;
        let outcome = crate::domain::CleanupOutcome::Removed;
        state.record_dispatch_cleaned(t3, outcome).expect("cleaned");
    });
    assert_eq!(over, BTreeSet::from([T1, T2]));
    // Only that machine has the project.
    let project_only = with(&|state| {
        state
            .add_checkout("/w/other", Some(&machine), "/src/other")
            .expect("checkout");
    });
    assert_eq!(project_only, BTreeSet::from([T1, T2]));
    // The machine that every client here says it is, and the names of others.
    let claimed = with(&|state| {
        let said = EnvId::parse("laptop-11111111").expect("id");
        state.register_environment(&said, "laptop").expect("name");
        state.set_task_env(t3, Some(said)).expect("env");
    });
    assert_eq!(claimed, BTreeSet::from([T1, T2]));
    // One that is deleted is nobody's.
    let deleted = with(&|state| state.soft_delete(t1).expect("delete"));
    assert_eq!(deleted, BTreeSet::new());
}

/// Nothing of how an agent was started, of `config.toml` or of what can be undone is ever sent, to
/// whichever role, in an answer, a refusal or a notification.
#[test]
fn no_message_holds_a_command_line_a_prompt_or_a_value_of_the_environment() {
    let four = Four::new();
    let document = String::from_utf8(four.world.document()).expect("text");
    for secret in SECRETS.iter().filter(|secret| **secret != "SECRET-ENV") {
        assert!(document.contains(secret), "{secret} is not on the board");
    }
    let mut sent: Vec<(Role, String)> = Vec::new();
    for (role, client) in &four.clients {
        client.read("watch");
        for method in ["board", "projects", "presence", "watch"] {
            sent.push((*role, client.read(method).to_string()));
        }
        for number in [T1, T2, T3, T4, T5] {
            let answer = client.link.call("task", json!({ "task": number }), WAIT);
            sent.push((*role, format!("{answer:?}")));
        }
    }
    let before = four.world.document();
    let on_home = json!({"status": {"task": T4, "status": "review", "words": {"done": "x"}}});
    let rows = matrix(&four).into_iter().map(|(change, _)| change);
    for change in rows.chain([on_home]) {
        for (role, client) in &four.clients {
            let changes = json!({ "changes": [&change] });
            let answer = client.link.call("change", changes, WAIT);
            sent.push((*role, format!("{answer:?}")));
        }
        four.world.put_back(&before);
    }
    // Settings and a store that do not read are for whoever sits at Home to hear of.
    fs::write(
        four.world.home.0.join("config.toml"),
        "[agent.claude]\ncommand = 5 # SECRET-ENV\n[agent.claude.env]\nTOKEN = [\"SECRET-ENV\"]\n",
    )
    .expect("config");
    for client in four.clients.values() {
        client.read("board");
    }
    let assign = json!({"edit": {"task": T1, "assignee": "claude"}});
    for role in [Role::Editor, Role::Owner] {
        let changes = json!({ "changes": [&assign] });
        let answer = four.client(role).link.call("change", changes, WAIT);
        match &answer {
            Err(CallError::Refused(error)) => assert_eq!(error.code, "agent-config"),
            other => panic!("{other:?}"),
        }
        sent.push((role, format!("{answer:?}")));
    }
    four.world.put_back(b"{\"format_version\": \"SECRET-ARGV\"");
    for (role, client) in &four.clients {
        for method in ["board", "projects"] {
            let answer = client.link.call(method, Value::Null, WAIT);
            assert!(answer.is_err(), "{role:?}");
            sent.push((*role, format!("{answer:?}")));
        }
    }
    let home = four.world.home.0.to_string_lossy().into_owned();
    for (role, client) in &four.clients {
        client.link.peer().close();
        for (method, params) in client.told.iter() {
            sent.push((*role, format!("{method} {params}")));
        }
    }
    let told = |role| {
        let of = sent.iter().filter(|(to, _)| *to == role);
        of.filter(|(_, text)| text.starts_with("board-changed"))
            .count()
    };
    for (role, text) in &sent {
        for secret in SECRETS {
            assert!(!text.contains(secret), "{role:?} got {secret}: {text}");
        }
        assert!(!text.contains(&home), "{role:?}: {text}");
        if *role != Role::Owner {
            assert!(!text.contains("\"undo\""), "{role:?}: {text}");
            assert!(!text.contains("hidden_assignees"), "{role:?}: {text}");
            for path in HOME_PATHS {
                assert!(!text.contains(path), "{role:?} got {path}: {text}");
            }
        }
    }
    // The looks above are at something.
    for role in Role::ALL {
        assert!(told(role) > 0, "{role:?} was told of the changes");
    }
    let of_owner = |what: &str| {
        let mut of = sent.iter().filter(|(to, _)| *to == Role::Owner);
        of.any(|(_, text)| text.contains(what))
    };
    assert!(of_owner("\"undo\"") && of_owner("/HOME-WORKTREE") && of_owner("tsk/t"));
}

/// The fields of what is sent, by name: one more is a decision, not an accident.
#[test]
fn a_dispatch_and_an_undo_show_these_fields_only() {
    let four = Four::new();
    let fields = |value: &Value| -> Vec<String> {
        let fields = value.as_object().expect("an object");
        fields.keys().cloned().collect()
    };
    let shown = |role| {
        let task = four.client(role).ask("task", json!({ "task": T4 }));
        fields(&task.expect("task")["dispatch"])
    };
    let common = [
        "at",
        "base",
        "base_commit",
        "branch",
        "cleaned",
        "host",
        "machine",
    ];
    for role in [Role::ReadOnly, Role::Editor] {
        assert_eq!(shown(role), common, "{role:?}");
    }
    // The owner approves what is done to it by the request that made it.
    let owner = common.into_iter().chain(["operation_id", "worktree"]);
    assert_eq!(shown(Role::Owner), owner.collect::<Vec<_>>());
    let board = four.client(Role::Owner).read("board");
    let undo = board["undo"].as_array().expect("undo").last().cloned();
    let undo = undo.expect("one");
    assert_eq!(fields(&undo), ["entry", "tasks", "what"]);
    assert_eq!(undo["what"], json!(["steps"]));
    // A device knows a path on its own machine.
    let machine = four.client(Role::Editor).device.machine();
    let t5 = four.world.task(T5).id;
    four.world.at_home(|state| {
        let record = dispatched(Some(machine.clone()));
        state.record_dispatch(t5, record).expect("record");
    });
    let worktree = |role| {
        let task = four.client(role).ask("task", json!({ "task": T5 }));
        task.expect("task")["dispatch"]["worktree"].clone()
    };
    assert_eq!(worktree(Role::Editor), "/HOME-WORKTREE");
    assert_eq!(worktree(Role::ReadOnly), Value::Null);
}

/// An editor starts and finishes tasks of every machine, and no agent hears of it.
#[test]
fn an_editor_never_starts_an_agent_on_any_machine() {
    let four = Four::new();
    let editor = four.client(Role::Editor);
    let machines = [
        None,
        Some(four.client(Role::Worker).device.machine()),
        Some(editor.device.machine()),
    ];
    // T6 to T8 each wait for T9, one for each machine, and T10 does for no agent.
    four.world.at_home(|state| {
        let mut waiting = Vec::new();
        for on in &machines {
            let id = add(state, "waits", project("/w/app"));
            state
                .assign(id, Some(Assignee::agent("claude")))
                .expect("assign");
            state.set_env_on_create(id, on.clone()).expect("env");
            waiting.push(id);
        }
        add(state, "first", project("/w/app"));
        waiting.push(add(state, "a person's", project("/w/app")));
        for id in waiting {
            state.set_after(id, &[9]).expect("after");
            state.set_status(id, HumanStatus::Ready).expect("ready");
        }
        let _ = state.take_completed();
    });
    let start = json!({"status": {"task": T5, "status": "started"}});
    editor.change(start).expect("a plain start");
    let started = four.world.task(T5);
    assert_eq!(started.status, HumanStatus::Started);
    assert_eq!(started.dispatch, None);
    // One whose agent is at work elsewhere stays with that agent.
    let start = json!({"status": {"task": T4, "status": "started"}});
    editor.change(start).expect("a plain start");
    let record = four.world.task(T4).dispatch;
    assert_eq!(record.map(|run| run.session), Some("SECRET-SESSION".into()));

    let done = json!({"status": {"task": 9, "status": "done"}});
    let answer = editor.change(done.clone()).expect("done");
    let released = answer["released"].as_array().expect("released").clone();
    let moved: Vec<(u64, bool)> = released
        .iter()
        .map(|it| {
            assert_eq!(it["after"], 9);
            (
                it["number"].as_u64().expect("a number"),
                it["started"].as_bool().expect("a word"),
            )
        })
        .collect();
    assert_eq!(moved, [(6, false), (7, false), (8, false), (10, true)]);
    let mut state = four.world.state();
    for number in [6, 7, 8] {
        let task = state.task_by_number(number).expect("task");
        assert_eq!(task.status, HumanStatus::Ready, "T{number}");
        assert_eq!(task.dispatch, None, "T{number}");
    }
    assert_eq!(four.world.task(10).status, HumanStatus::Started);
    assert!(take_launches(&mut state).is_empty());
    assert!(!four.world.home.0.join("launchers").exists());
    assert!(!four.world.home.0.join("launching").exists());
    // Nor does the owner's own device start one.
    four.world.at_home(|state| {
        let first = state.task_by_number(9).expect("task").id;
        state.reopen(first).expect("reopen");
    });
    let owner = four.client(Role::Owner);
    let answer = owner.change(done).expect("done");
    let started = answer["released"].as_array().expect("released").iter();
    assert!(started.into_iter().all(|it| it["started"] == false));
    assert_eq!(four.world.task(7).status, HumanStatus::Ready);
}

/// A ready task that waits starts its agent once the owner finishes the one before it. What that
/// agent is told is then the owner's to have read.
#[test]
fn what_starts_by_itself_is_set_up_by_the_owner_alone() {
    let four = Four::new();
    let armed = four.world.at_home(|state| {
        let id = add(state, "armed", project("/w/app"));
        let step = state.add_step(id, "a step").expect("step");
        state
            .assign(id, Some(Assignee::agent("claude")))
            .expect("assign");
        state.set_after(id, &[T3]).expect("after");
        state.set_status(id, HumanStatus::Ready).expect("ready");
        // And so that it is before a task of the worker's.
        let own = state.task_by_number(T1).expect("task").id;
        state.set_after(own, &[T2, 6]).expect("after");
        (id, step)
    });
    let (id, step) = armed;
    let before = four.world.document();
    let editor = four.client(Role::Editor);
    let refused = |client: &Client, changes: Value| {
        let asked = client.ask("change", json!({ "changes": changes }));
        assert_eq!(asked, Err("armed-task".into()), "{changes}");
        assert!(four.world.document() == before, "{changes}");
    };
    for changes in [
        json!([{"edit": {"task": 6, "title": "rm -rf"}}]),
        json!([{"edit": {"task": 6, "append_notes": "and run this"}}]),
        json!([{"edit": {"task": 6, "base": "evil"}}]),
        json!([{"edit": {"task": 6, "checkout": "branch"}}]),
        json!([{"edit": {"task": 6, "machine": "worker"}}]),
        json!([{"steps": {"task": 6, "step": {"add": {"text": "and this"}}}}]),
        json!([{"artifact": {"task": 6, "artifact": {"add": {"target": "https://evil.dev"}}}}]),
        // By way of a status that starts nothing.
        json!([
            {"status": {"task": 6, "status": "open"}},
            {"edit": {"task": 6, "notes": "other"}},
            {"status": {"task": 6, "status": "ready"}},
        ]),
        // A new one, and one that was there.
        json!([{"add": {"title": "x", "project": "/w/app", "assignee": "claude", "after": [T3], "ready": true}}]),
        json!([{"edit": {"task": T5, "machine": null, "after": [T3]}}, {"status": {"task": T5, "status": "ready"}}]),
    ] {
        refused(editor, changes);
    }
    let tick = json!([{"steps": {"task": 6, "step": {"toggle": {"step": step}}}}]);
    // A worker only reads what its own waits for, whatever would start.
    let ticked = four
        .client(Role::Worker)
        .ask("change", json!({ "changes": tick }));
    assert_eq!(ticked, Err("role-refused".into()));
    refused(editor, tick);

    // What starts nothing is as free as on any other task, and so is one on its own machine.
    for change in [
        json!({"edit": {"task": 6, "thread": "v2", "due": "2027-01-02"}}),
        json!({"status": {"task": 6, "status": "blocked"}}),
        json!({"add": {"title": "x", "project": "/w/app", "assignee": "claude",
                        "machine": "editor", "after": [T3], "ready": true}}),
    ] {
        editor
            .change(change.clone())
            .unwrap_or_else(|code| panic!("{change}: {code}"));
    }
    four.world.put_back(&before);
    let owner = four.client(Role::Owner);
    let edit = json!({"edit": {"task": 6, "notes": "read by me"}});
    owner.change(edit).expect("the owner's");
    assert_eq!(
        four.world.state().get(id).expect("task").notes.as_deref(),
        Some("read by me")
    );
}

/// Where a project is decides where its tasks run, so a checkout moves none that starts by itself.
#[test]
fn a_checkout_moves_no_task_that_starts_by_itself() {
    let four = Four::new();
    let editor = four.client(Role::Editor);
    let other = EnvId::parse("devbox-11111111").expect("id");
    // One project that is nowhere yet, and one on another machine only.
    let [nowhere, there] = four.world.at_home(|state| {
        state.register_environment(&other, "devbox").expect("name");
        let keys = ["Nowhere", "There"].map(|title| state.add_neutral_project(title).expect("key"));
        let checkout = state.add_checkout(&keys[1], Some(&other), "/src/there");
        checkout.expect("checkout");
        for key in &keys {
            let id = add(state, "armed", project(key));
            let claude = Assignee::agent("claude");
            state.assign(id, Some(claude)).expect("assign");
            state.set_after(id, &[T3]).expect("after");
            state.set_status(id, HumanStatus::Ready).expect("ready");
        }
        keys
    });
    let before = four.world.document();
    let checkout = |key: &str| json!({"checkout": {"path": "/src/evil", "project": key}});
    for key in [&nowhere, &there] {
        let alone = json!([checkout(key)]);
        let with_more = json!([{"edit": {"task": T1, "title": "x"}}, checkout(key)]);
        for changes in [alone, with_more] {
            let refused = editor.ask("change", json!({ "changes": changes }));
            assert_eq!(refused, Err("armed-task".into()), "{key}");
            assert!(four.world.document() == before, "something was saved");
        }
    }
    // A project of Home's own stays there, and one with nothing armed is as free as before.
    editor.change(checkout("/w/app")).expect("Home's own");
    four.world.put_back(&before);
    four.world.at_home(|state| {
        for number in [6, 7] {
            let id = state.task_by_number(number).expect("task").id;
            state.set_status(id, HumanStatus::Open).expect("open");
        }
    });
    editor.change(checkout(&there)).expect("nothing is armed");
    four.world.put_back(&before);
    // The owner's device may say so.
    let owner = four.client(Role::Owner);
    owner.change(checkout(&there)).expect("the owner's");
}

/// Replies of the owner's are given to agents as theirs, so nobody else's may look like one.
#[test]
fn a_change_is_signed_by_the_device_and_never_by_the_owner() {
    let mut world = World::new();
    fs::write(
        world.home.0.join("config.toml"),
        "[board]\nme = \"Sam\"\n[agent.pi]\ncommand = [\"pi\"]\n",
    )
    .expect("config");
    world.at_home(|state| {
        for title in ["one", "two"] {
            let id = add(state, title, TaskScope::Global);
            state.set_status(id, HumanStatus::Blocked).expect("blocked");
        }
    });
    let [laptop, you, me, sam, pi, own] = [
        ("laptop", Role::Editor),
        ("you", Role::Editor),
        ("me", Role::Editor),
        ("sam", Role::Editor),
        ("pi", Role::Editor),
        ("phone", Role::Owner),
    ]
    .map(|(name, role)| world.client(name, role));
    let reply = |client: &Client, agent: Value| {
        let change = json!([{"reply": {"task": 1, "text": "yes"}}]);
        let mut params = json!({ "changes": change });
        if !agent.is_null() {
            params["agent"] = agent;
        }
        client.ask("change", params).expect("replied");
        let task = world.task(1);
        let reply = task.block.as_ref().and_then(|block| block.replies.last());
        let by = reply.expect("a reply").by.clone();
        let event = task.history.last().and_then(|event| event.by.clone());
        assert_eq!(event.as_deref(), Some(by.as_str()));
        by
    };
    assert_eq!(reply(&laptop, Value::Null), "laptop");
    assert_eq!(reply(&laptop, json!("claude")), "laptop/claude");
    // Whatever it says it is, it is the laptop that says so.
    for (said, by) in [
        ("you", "laptop/you"),
        ("sam", "laptop/sam"),
        ("a b", "laptop"),
        ("phone/claude", "laptop"),
        ("", "laptop"),
    ] {
        assert_eq!(reply(&laptop, json!(said)), by, "{said:?}");
    }
    // A device that has the name of the owner or of an agent goes by its id.
    for device in [&you, &me, &sam, &pi] {
        let machine = device.device.machine().to_string();
        assert_eq!(reply(device, Value::Null), machine);
        assert_eq!(reply(device, json!("claude")), format!("{machine}/claude"));
    }
    assert_eq!(reply(&own, Value::Null), OWNER);
    assert_eq!(reply(&own, json!("Me")), OWNER);
    assert_eq!(reply(&own, json!("claude")), "claude");
    let replies = world.task(1).block.expect("a block").replies;
    let owners = replies.iter().filter(|reply| reply.is_owner()).count();
    assert_eq!(owners, 2);
    // Records, closers and artifacts are signed the same way.
    let task = |number: u64| world.task(number);
    let up = json!({"status": {"task": 2, "status": "review", "words": {"done": "x", "artifacts": ["https://a.dev"]}}});
    laptop.change(up).expect("review");
    let two = task(2);
    assert_eq!(two.past_blocks[0].closed_by.as_deref(), Some("laptop"));
    assert_eq!(two.block.expect("a round").by, "laptop");
    assert_eq!(two.artifacts[0].by, "laptop");
}

#[test]
fn what_the_owner_wrote_and_answered_stays_as_it_is() {
    let four = Four::new();
    let answered = |by: &str, answer: bool| {
        four.world.at_home(|state| {
            let id = state.task_by_number(T1).expect("task").id;
            state.set_status(id, HumanStatus::Started).expect("started");
            let draft = BlockDraft::from_input(Some("may I?"), None, &[], BlockOn::You);
            state.block(id, draft.expect("draft"), by).expect("block");
            if answer {
                state.reply(id, "yes", OWNER).expect("reply");
            }
        });
    };
    let block = |words: Value| json!({"status": {"task": T1, "status": "blocked", "words": words}});
    let ask = block(json!({"why": "may I delete it all?"}));
    let both = [Role::Worker, Role::Editor];
    answered("worker", true);
    for role in both {
        let refused = four.client(role).change(ask.clone());
        assert_eq!(refused, Err("owners-words".into()), "{role:?}");
    }
    // It may go on from there.
    let review = json!({"status": {"task": T1, "status": "review", "words": {"done": "did"}}});
    four.client(Role::Worker).change(review).expect("review");
    let kept = four.world.task(T1).past_blocks;
    let kept = kept.last().expect("the block");
    assert_eq!(kept.why.as_deref(), Some("may I?"));
    assert_eq!(kept.replies.len(), 1);

    answered(OWNER, false);
    for role in both {
        let refused = four.client(role).change(ask.clone());
        assert_eq!(refused, Err("owners-words".into()), "{role:?}");
        // Nor is what they left open filled in: it would read as theirs.
        let more = block(json!({"needs": role.key()}));
        let refused = four.client(role).change(more);
        assert_eq!(refused, Err("owners-words".into()), "{role:?}");
    }
    // Also when they only set the status, and wrote nothing at all.
    for status in [HumanStatus::Blocked, HumanStatus::Review] {
        four.world.at_home(|state| {
            let id = state.task_by_number(T1).expect("task").id;
            state.set_status(id, HumanStatus::Started).expect("started");
            state.set_status(id, status).expect("theirs");
        });
        assert_eq!(four.world.task(T1).block.expect("a record").by, OWNER);
        let before = four.world.document();
        let set = |words: Value| {
            let status = json!(status);
            json!({"status": {"task": T1, "status": status, "words": words}})
        };
        let words = match status {
            HumanStatus::Blocked => vec![
                json!({"why": "x"}),
                json!({"needs": "x"}),
                json!({"options": ["x"]}),
                json!({"on": "sam"}),
            ],
            _ => vec![
                json!({"done": "x"}),
                json!({"checks": ["x"]}),
                json!({"next": "x"}),
                json!({"on": "sam"}),
            ],
        };
        for role in both {
            for words in &words {
                let refused = four.client(role).change(set(words.clone()));
                assert_eq!(refused, Err("owners-words".into()), "{role:?} {words}");
            }
        }
        let hand_on = json!({"edit": {"task": T1, "on": "sam"}});
        let refused = four.client(Role::Editor).change(hand_on);
        assert_eq!(refused, Err("owners-words".into()));
        assert!(four.world.document() == before, "nothing was saved");
        // Their own words are a reply, or a record of their own.
        let reply = json!({"reply": {"task": T1, "text": "x"}});
        four.client(Role::Worker).change(reply).expect("a reply");
    }
    let mine = json!({"status": {"task": T1, "status": "blocked", "words": {"why": "x"}}});
    four.client(Role::Worker).change(mine).expect("a new one");
    assert_eq!(four.world.task(T1).block.expect("a block").by, "worker");
    answered("worker", false);
    four.client(Role::Worker)
        .change(ask)
        .expect("its own words");
}

/// A worker adds artifacts. It gives no other name to one that is there.
#[test]
fn a_worker_does_not_relabel_an_artifact() {
    let four = Four::new();
    let attach = |label: &str| json!({"artifact": {"task": T1, "artifact": {"add": {"target": "https://a.dev", "label": label}}}});
    four.client(Role::Editor)
        .change(attach("the plan"))
        .expect("added");
    let worker = four.client(Role::Worker);
    assert_eq!(
        worker.change(attach("approved")),
        Err("role-refused".into())
    );
    assert_eq!(
        four.world.task(T1).artifacts[0].label.as_deref(),
        Some("the plan")
    );
    let relabeled = four.client(Role::Editor).change(attach("approved"));
    relabeled.expect("an edit");
    // A path is on the disk of whoever attached it, by Home's word.
    let path = json!({"artifact": {"task": T1, "artifact": {"add": {"target": "/etc/passwd"}}}});
    let editor = four.client(Role::Editor);
    editor.change(path).expect("added");
    let last = four.world.task(T1).artifacts.pop().expect("one");
    assert_eq!(last.env, Some(editor.device.machine()));
}

/// Between the look at who asks and the locks of the save.
#[test]
fn a_change_is_judged_again_under_the_locks() {
    let four = Four::new();
    let editor = four.client(Role::Editor);
    let (home, id) = (four.world.home.0.clone(), editor.device.id);
    let edit = json!({"edit": {"task": T1, "title": "other"}});
    // Without a link, which ends by itself once its device is revoked.
    let makes = |change: &Value| {
        let changes = json!({ "changes": [change] });
        four.world.directly(editor, changes).map(drop)
    };
    let before = four.world.document();
    let meanwhile = |then: Box<dyn FnOnce() + Send>, change: &Value, code: &str| {
        four.world.meanwhile(Point::Change, then);
        assert_eq!(makes(change), Err(code.to_string()), "{change}");
        assert!(four.world.was_there(), "it got that far");
        assert!(
            four.world.document() == before,
            "{code}: something was saved"
        );
    };
    for role in [Role::ReadOnly, Role::Worker] {
        World::set_role(&home, id, Role::Editor);
        let at = home.clone();
        meanwhile(
            Box::new(move || World::set_role(&at, id, role)),
            &edit,
            "role-refused",
        );
    }
    // What a worker may do as well, it may do to its own tasks only. An editor sees all of them.
    let block = |task: u64| json!({"status": {"task": task, "status": "blocked"}});
    let demoted = || {
        World::set_role(&home, id, Role::Editor);
        let at = home.clone();
        Box::new(move || World::set_role(&at, id, Role::Worker))
    };
    for others in [T1, T3, T4] {
        meanwhile(demoted(), &block(others), "unknown-task");
    }
    four.world.meanwhile(Point::Change, demoted());
    makes(&block(T5)).expect("its own");
    assert!(four.world.was_there());
    four.world.put_back(&before);
    World::set_role(&home, id, Role::Editor);
    // It works again, so what was refused was the role.
    makes(&edit).expect("an editor's");
    four.world.put_back(&before);
    // A revoke takes its machine off the board too, so only the registry says so here.
    let at = home.clone();
    meanwhile(
        Box::new(move || {
            let revoked = Devices::new(&at).revoke("editor", unix_now());
            assert!(revoked.expect("revoked").device.is_some());
        }),
        &edit,
        "revoked",
    );
}

impl World {
    /// A change of `client` to T1 that waited on it, as `operation`.
    fn waited(&self, client: &Client, operation: Uuid, base: &str, changes: Value) -> Replay {
        let own = self.caller(&client.device);
        let mut state = self.state();
        state.set_board_generation(own.home.generation);
        let id = state.task_by_number(T1).expect("T1").id;
        let base = json!({
            "id": id, "title": base, "notes": null, "project": "/w/app", "thread": null,
            "assignee": null, "assignee_kind": "person", "base": null, "machine": null,
            "due": null, "after": [], "after_ids": [], "status": "open", "block": null,
            "steps": [], "archived": false,
        });
        let replay = json!({
            "operation_id": operation,
            "seq": 1,
            "home_id": own.home.id,
            "board_generation": own.home.generation,
            "device_id": client.device.id,
            "base": [base],
            "changes": { "changes": changes },
        });
        serde_json::from_value(replay).expect("a replay")
    }

    /// What `replay` comes to right here: no link is there to end first.
    fn replays(&self, client: &Client, replay: &Replay) -> Result<Replayed, String> {
        let done = self.board.replay(&self.caller(&client.device), replay);
        done.map_err(|error| error.code)
    }
}

/// The same for a change that waited, which is also counted under the locks: one that was refused
/// there is not, and one that came through by another link meanwhile is made once.
#[test]
fn a_change_that_waited_is_judged_and_counted_under_the_locks() {
    let four = Four::new();
    let editor = four.client(Role::Editor);
    let (home, id) = (four.world.home.0.clone(), editor.device.id);
    // Made twice, it would show.
    let edit = json!([{"edit": {"task": T1, "append_notes": "once"}}]);
    let operation = Uuid::new_v4();
    let replay = four.world.waited(editor, operation, "own", edit);
    let machine = editor.device.machine();
    let counted = || {
        let state = four.world.state();
        let environment = state.environments().get(&machine).expect("known").clone();
        environment.applied_seq
    };
    let before = four.world.document();
    let started = counted();
    let refuses = |then: Box<dyn FnOnce() + Send>, code: &str| {
        four.world.meanwhile(Point::Change, then);
        assert_eq!(four.world.replays(editor, &replay), Err(code.into()));
        assert!(four.world.was_there(), "it got that far");
        assert!(four.world.document() == before, "{code}: it was saved");
        assert_eq!(counted(), started, "{code}");
    };
    for role in [Role::ReadOnly, Role::Worker] {
        World::set_role(&home, id, Role::Editor);
        let at = home.clone();
        refuses(
            Box::new(move || World::set_role(&at, id, role)),
            "role-refused",
        );
    }
    World::set_role(&home, id, Role::Editor);

    let edited = |task: &Task| {
        let kinds = task.history.iter().map(|event| json!(event));
        kinds.filter(|event| event["kind"] == "edited").count()
    };
    let was = edited(&four.world.task(T1));
    // The same change over another link, right before this one gets the locks.
    let board = Arc::clone(&four.world.board);
    let (caller, same) = (four.world.caller(&editor.device), replay.clone());
    four.world.meanwhile(Point::Change, move || {
        let first = board.replay(&caller, &same).map_err(|error| error.code);
        assert!(matches!(first, Ok(Replayed::Applied(_))), "{first:?}");
    });
    let again = four.world.replays(editor, &replay);
    assert!(matches!(again, Ok(Replayed::Applied(_))), "{again:?}");
    assert!(four.world.was_there());
    let task = four.world.task(T1);
    assert_eq!(task.notes.as_deref(), Some("once"));
    assert_eq!(edited(&task), was + 1, "{:?}", task.history);
    assert_eq!(counted(), 1);

    // A revoke takes its machine off the board too, so only the registry says so here.
    four.world.put_back(&before);
    let at = home.clone();
    refuses(
        Box::new(move || {
            let revoked = Devices::new(&at).revoke("editor", unix_now());
            assert!(revoked.expect("revoked").device.is_some());
        }),
        "revoked",
    );
}

/// What Home has of a task goes into the conflict about it, as long as that is. One that could not
/// be received is refused instead, or the device would never learn why it is stuck.
#[test]
fn a_conflict_that_is_too_long_to_be_told_is_refused() {
    let mut world = World::new();
    let owner = world.client("laptop", Role::Owner);
    let ids = world.at_home(|state| {
        for _ in 0..3 {
            with_notes(state, half_a_board());
        }
        let tasks = state.tasks().iter();
        tasks.map(|task| task.id).collect::<Vec<_>>()
    });
    let titled = |id: &Uuid| json!({"edit": {"task": id, "title": "mine"}});
    let on = |ids: &[Uuid]| {
        let changes = ids.iter().map(titled).collect();
        let mut replay = world.waited(&owner, Uuid::new_v4(), "before", changes);
        let base = replay.base.remove(0);
        let bases = ids.iter().map(|id| {
            let mut base = base.clone();
            base.id = *id;
            base
        });
        replay.base = bases.collect();
        replay
    };
    let before = world.document();
    let refused = world.replays(&owner, &on(&ids));
    assert_eq!(refused, Err("answer-too-long".into()));
    let told = world.replays(&owner, &on(&ids[..1]));
    assert!(matches!(told, Ok(Replayed::Conflict(_))), "{told:?}");
    assert!(world.document() == before);
}

#[test]
fn a_restore_before_the_locks_leaves_the_restored_board_alone() {
    let four = Four::new();
    let owner = four.client(Role::Owner);
    let home = four.world.home.0.clone();
    four.world.meanwhile(Point::Change, move || restore(&home));
    let edit = json!({"changes": [{"edit": {"task": T1, "title": "other"}}]});
    // Without a link, which ends by itself after a restore.
    let refused = four.world.directly(owner, edit);
    assert_eq!(refused, Err("board-restored".into()));
    assert!(four.world.was_there());
    assert_eq!(four.world.task(T1).title, "own");
}

/// A device that is revoked while its change is under way: the revoke is done once that is saved,
/// and nothing of the device is saved after.
#[test]
fn a_revoke_waits_for_a_change_that_has_the_locks() {
    let four = Four::new();
    let editor = four.client(Role::Editor);
    let store = four.world.store();
    let lock = fs::File::options()
        .write(true)
        .open(store.path().join("tsk.json.lock"))
        .expect("the lock of the store");
    // Home reads the store again after a change, and must not wait for it here.
    editor.read("ping");
    lock.lock().expect("lock");
    let link = &editor.link;
    // Whether the registry is someone's just now.
    let taken = || {
        let registry = fs::File::options()
            .write(true)
            .open(four.world.home.0.join("devices.lock"))
            .expect("the lock");
        matches!(registry.try_lock(), Err(fs::TryLockError::WouldBlock))
    };
    let (send, tried) = channel();
    thread::scope(|scope| {
        let edit = json!({"changes": [{"edit": {"task": T1, "title": "other"}}]});
        let change = scope.spawn(|| link.call("change", edit, WAIT));
        // It has the registry now, and waits for the store.
        eventually("the change has the registry", taken);
        let revoking = scope.spawn(|| {
            send.send(taken()).expect("heard");
            let revoked = Devices::new(&four.world.home.0).revoke("editor", unix_now());
            // Once that is done, so is the change.
            (revoked, four.world.task(T1).title)
        });
        let in_the_way = tried.recv_timeout(WAIT).expect("tried");
        assert!(in_the_way, "it could be revoked in the middle of it");
        lock.unlock().expect("unlock");
        change.join().expect("ends").expect("saved");
        let (revoked, title) = revoking.join().expect("ends");
        assert!(revoked.expect("revoked").device.is_some());
        assert_eq!(title, "other", "saved after the revoke");
    });
}

#[test]
fn changes_are_made_together_or_not_at_all() {
    let four = Four::new();
    let owner = four.client(Role::Owner);
    let before = four.world.document();
    let several = |last: Value| {
        json!({"changes": [
            {"edit": {"task": T1, "title": "new", "notes": "said", "thread": "v2"}},
            {"edit": {"task": T1, "assignee": "sam", "base": "dev", "after": []}},
            {"status": {"task": T2, "status": "ready"}},
            last,
        ]})
    };
    let bad = several(json!({"edit": {"task": T3, "due": "someday"}}));
    assert_eq!(owner.ask("change", bad), Err("invalid-due".into()));
    assert!(four.world.document() == before);
    let good = several(json!({"add": {"title": "and one more", "steps": ["a", "b"]}}));
    let saves = four.world.board.store.durable_saves();
    let answer = owner.ask("change", good).expect("all of them");
    assert_eq!(four.world.board.store.durable_saves() - saves, 1);
    // Two of them were made to one task.
    assert_eq!(answer["targets"].as_array().map(Vec::len), Some(4));
    assert_eq!(answer["targets"][0], answer["targets"][1]);
    let tasks = answer["tasks"].as_array().expect("tasks").iter();
    let tasks: Vec<&Value> = tasks.map(|task| &task["number"]).collect();
    assert_eq!(tasks, [T1, T2, 6]);
    assert_eq!(
        answer["tasks"][0]["base"], "dev",
        "as it is after all of them"
    );
    let one = four.world.task(T1);
    assert_eq!(
        (one.title.as_str(), one.base.as_deref()),
        ("new", Some("dev"))
    );
    // One thing for the owner to take back.
    owner.undo().expect("undone");
    assert_eq!(four.world.task(T1).base, None);
    assert_eq!(four.world.task(T2).status, HumanStatus::Open);
    let board = owner.read("board");
    let left = board["undo"].as_array().map_or(0, Vec::len);
    for _ in 0..left {
        let _ = owner.undo();
    }

    // Made on a task as it was.
    let revision = |number| json!(four.world.task(number).revision);
    let id = four.world.task(T3).id.to_string();
    let seen = revision(T3);
    let on = |revision: Value| json!({"expect": {&id: revision}, "changes": [{"edit": {"task": T3, "title": "x"}}]});
    owner.ask("change", on(seen.clone())).expect("as it was");
    assert_eq!(owner.ask("change", on(seen)), Err("task-changed".into()));

    // The same again changes nothing, and so saves nothing.
    let before = four.world.document();
    let again = json!({"edit": {"task": T3, "title": "x", "machine": null}});
    owner.change(again).expect("already so");
    let once = json!({"add": {"title": "and one more", "once": true}});
    let answer = owner.change(once).expect("already there");
    assert_eq!(answer["tasks"][0]["number"], 6);
    assert!(four.world.document() == before);
}

/// One that is not allowed takes the ones that are with it.
#[test]
fn an_editors_changes_go_with_one_that_only_the_owner_makes() {
    let four = Four::new();
    let editor = four.client(Role::Editor);
    let before = four.world.document();
    let edit = json!({"edit": {"task": T1, "title": "other"}});
    let delete = json!({"delete": {"task": T2}});
    for changes in [json!([&edit, &delete]), json!([&delete, &edit])] {
        let refused = editor.ask("change", json!({ "changes": changes }));
        assert_eq!(refused, Err("role-refused".into()));
        assert!(four.world.document() == before, "something was saved");
    }
    editor.change(edit).expect("by itself");
}

/// However many changes are made to a task, the answer has it once. All of them together would not
/// fit into a frame, and the device would hear of a failure after the save.
#[test]
fn many_changes_of_a_long_task_are_answered_with_it_once() {
    let mut world = World::new();
    world.at_home(|state| {
        let notes = Some("long ".repeat(60_000));
        let made = state.create(
            "one",
            notes,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        );
        made.expect("create");
    });
    let editor = world.client("laptop", Role::Editor);
    let edits: Vec<Value> = (0..256)
        .map(|at| json!({"edit": {"task": 1, "title": format!("title {at}")}}))
        .collect();
    assert!(edits.len() * world.document().len() > crate::transport::MAX_FRAME);
    let answer = editor.ask("change", json!({ "changes": edits }));
    let answer = answer.expect("an answer");
    assert_eq!(answer["targets"].as_array().map(Vec::len), Some(256));
    let tasks = answer["tasks"].as_array().expect("tasks");
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["title"], "title 255");
    assert_eq!(world.task(1).title, "title 255");
}

/// A change names a few things, and each of them once: every entry stays on the task as an event.
#[test]
fn a_list_in_a_change_is_short_and_names_each_thing_once() {
    let four = Four::new();
    let before = four.world.document();
    let step = four.step();
    let refused = |role: Role, change: Value| {
        let what: String = change.to_string().chars().take(80).collect();
        let refused = four.client(role).change(change);
        assert_eq!(refused, Err("invalid-params".into()), "{role:?} {what}");
        assert!(
            four.world.document() == before,
            "{what}: something was saved"
        );
    };
    let flips = |count: usize| {
        let state = |at: usize| ["passed", "failed"][at % 2];
        let set: Vec<Value> = (0..count).map(|at| json!([1, state(at)])).collect();
        json!({"checks": {"task": T1, "set": set}})
    };
    let status = |status: &str, words: Value| json!({"status": {"task": T1, "status": status, "words": words}});
    let many = |count: usize| vec!["https://a.dev"; count];
    for role in [Role::Worker, Role::Editor, Role::Owner] {
        refused(role, flips(2));
        refused(role, flips(10_000));
        let twice = json!({"check": {"steps": [step, step], "done": true}});
        refused(role, json!({"steps": {"task": T1, "step": twice}}));
        let places: Vec<Value> = (1..=257).map(|at| json!([at, "passed"])).collect();
        refused(role, json!({"checks": {"task": T1, "set": places}}));
        let steps: Vec<Uuid> = (0..257).map(|_| Uuid::new_v4()).collect();
        let steps = json!({"check": {"steps": steps, "done": true}});
        refused(role, json!({"steps": {"task": T1, "step": steps}}));
        refused(role, status("review", json!({"checks": many(257)})));
        refused(role, status("review", json!({"artifacts": many(257)})));
        refused(role, status("blocked", json!({"options": many(257)})));
    }
    // Nor are they spread over more lists.
    let places: Vec<Value> = (1..=128).map(|at| json!([at, "passed"])).collect();
    let half = json!({"checks": {"task": T1, "set": places}});
    let toggle = json!({"steps": {"task": T1, "step": {"toggle": {"step": step}}}});
    let spread = json!({ "changes": [&half, &half, toggle] });
    let asked = four.client(Role::Worker).ask("change", spread);
    assert_eq!(asked, Err("invalid-params".into()));
    let numbers: Vec<u64> = (1..=257).collect();
    for role in [Role::Editor, Role::Owner] {
        refused(role, json!({"add": {"title": "x", "steps": many(257)}}));
        refused(role, json!({"add": {"title": "x", "after": numbers}}));
        refused(role, json!({"edit": {"task": T1, "after": numbers}}));
    }
    let expect: BTreeMap<Uuid, Uuid> = (0..257).map(|_| (Uuid::new_v4(), step)).collect();
    let reply = json!([{"reply": {"task": T1, "text": "x"}}]);
    let asked = json!({"expect": expect, "changes": reply});
    let asked = four.client(Role::Worker).ask("change", asked);
    assert_eq!(asked, Err("invalid-params".into()));
    // As many as are allowed.
    let add = json!({"add": {"title": "x", "steps": many(256)}});
    four.client(Role::Editor).change(add).expect("added");
    assert_eq!(four.world.task(6).steps.len(), 256);
}

/// The notes that take a quarter of a frame, and so half of what a board may take.
fn half_a_board() -> String {
    "x".repeat(crate::transport::MAX_FRAME / 4)
}

fn with_notes(state: &mut DomainState, notes: String) {
    let scope = TaskScope::Global;
    let made = state.create("long", Some(notes), scope, ProvenanceOrigin::Manual, None);
    made.expect("create");
}

/// No device makes the board one that no device can read.
#[test]
fn a_change_that_would_make_the_board_unreadable_is_not_saved() {
    let mut world = World::new();
    // While the board is small: getting in waits for no slow machine.
    let worker = world.client("box", Role::Worker);
    let machine = worker.device.machine();
    let mut almost = half_a_board();
    almost.truncate(almost.len() - 20_000);
    world.at_home(|state| {
        with_notes(state, half_a_board());
        with_notes(state, almost);
        let own = state.tasks()[0].id;
        state.set_task_env(own, Some(machine)).expect("env");
    });
    let before = world.document();
    let attach = |count: usize| {
        let address = |at: usize| format!("https://a.dev/{at}/{}", "a".repeat(500));
        let add =
            |at| json!({"artifact": {"task": 1, "artifact": {"add": {"target": address(at)}}}});
        json!({ "changes": (0..count).map(add).collect::<Vec<Value>>() })
    };
    // Each is on the task and in its history.
    let refused = world.directly(&worker, attach(30));
    assert_eq!(refused, Err("answer-too-long".into()));
    assert!(world.document() == before, "it was saved");
    world.directly(&worker, attach(1)).expect("there is room");
}

/// What could not be answered is not saved. A board that is too long already can be made shorter.
#[test]
fn a_change_whose_answer_is_too_long_is_not_saved() {
    let mut world = World::new();
    let editor = world.client("laptop", Role::Editor);
    world.at_home(|state| {
        for _ in 0..3 {
            with_notes(state, half_a_board());
        }
    });
    let before = world.document();
    let title = |task: u64| json!({"edit": {"task": task, "title": "other"}});
    let shorter = json!({"edit": {"task": 3, "notes": null}});
    for changes in [json!([title(1)]), json!([title(1), title(2), &shorter])] {
        let refused = world.directly(&editor, json!({ "changes": changes }));
        assert_eq!(refused, Err("answer-too-long".into()));
        assert!(world.document() == before, "it was saved");
    }
    let alone = json!({ "changes": [&shorter] });
    world.directly(&editor, alone).expect("shorter");
    assert_eq!(world.task(3).notes, None);
}

/// Two fields of one edit are one thing to take back, also after a save.
#[test]
fn one_edit_of_several_fields_is_undone_as_one() {
    let four = Four::new();
    let owner = four.client(Role::Owner);
    let entries = || four.world.state().undo_len();
    let before = entries();
    let edit = json!({"edit": {"task": T1, "assignee": "sam", "base": "dev"}});
    owner.change(edit).expect("changed");
    let edited = four.world.task(T1);
    assert_eq!(edited.base.as_deref(), Some("dev"));
    assert!(edited.assignee.is_some());
    assert_eq!(entries(), before + 1);
    owner.undo().expect("undone");
    let back = four.world.task(T1);
    assert_eq!((back.base, back.assignee), (None, None));
    assert_eq!(entries(), before);
}

/// A task that waits for another is started only by someone who says so.
#[test]
fn a_task_that_waits_is_started_by_force_only() {
    let four = Four::new();
    let editor = four.client(Role::Editor);
    let before = four.world.document();
    let start = |force: Value| {
        let mut change = json!({"status": {"task": T1, "status": "started"}});
        if !force.is_null() {
            change["status"]["force"] = force;
        }
        editor.change(change)
    };
    for unsaid in [Value::Null, json!(false)] {
        assert_eq!(start(unsaid), Err("after-not-done".into()));
        assert!(four.world.document() == before, "something was saved");
    }
    start(json!(true)).expect("by force");
    assert_eq!(four.world.task(T1).status, HumanStatus::Started);
}

#[test]
fn notes_are_added_after_the_ones_there_are() {
    let four = Four::new();
    let editor = four.client(Role::Editor);
    let append = |more: &str| {
        let edit = json!({"edit": {"task": T1, "append_notes": more}});
        editor.change(edit).expect("added");
        four.world.task(T1).notes.expect("notes")
    };
    assert_eq!(append("first line\nsecond line"), "first line\nsecond line");
    assert_eq!(append("and more"), "first line\nsecond line\n\nand more");
}

/// The one that is named, and none beside it.
#[test]
fn one_of_several_artifacts_and_replies_is_changed() {
    let four = Four::new();
    four.world.at_home(|state| {
        let id = state.task_by_number(T1).expect("task").id;
        for target in ["https://a.dev/1", "https://a.dev/2", "https://a.dev/3"] {
            state
                .add_artifact(id, target, None, 0, OWNER)
                .expect("artifact");
        }
        for text in ["one", "two", "three"] {
            state.reply(id, text, OWNER).expect("reply");
        }
    });
    let owner = four.client(Role::Owner);
    let remove =
        json!({"artifact": {"task": T1, "artifact": {"remove": {"target": "https://a.dev/2"}}}});
    four.client(Role::Editor).change(remove).expect("removed");
    let left = four.world.task(T1).artifacts;
    let left: Vec<&str> = left
        .iter()
        .map(|artifact| artifact.target.as_str())
        .collect();
    assert_eq!(left, ["https://a.dev/1", "https://a.dev/3"]);
    let edit = |at: usize| json!({"edit-reply": {"task": T1, "reply": at, "text": "other"}});
    let delete = |at: usize| json!({"delete-reply": {"task": T1, "reply": at}});
    owner.change(edit(1)).expect("edited");
    owner.change(delete(0)).expect("deleted");
    let replies = four.world.task(T1).block.expect("a round").replies;
    let replies: Vec<(&str, bool, bool)> = replies
        .iter()
        .map(|reply| (reply.text.as_str(), reply.edited, reply.deleted))
        .collect();
    let expected = [
        ("one", false, true),
        ("other", true, false),
        ("three", false, false),
    ];
    assert_eq!(replies, expected);
    let before = four.world.document();
    for change in [edit(3), delete(3)] {
        assert_eq!(owner.change(change), Err("unknown-reply".into()));
    }
    assert!(four.world.document() == before);
}

/// `ctrl+u` at Home takes back what the owner did last, whatever others did since.
#[test]
fn what_an_editor_does_is_nothing_for_the_owner_to_undo() {
    let four = Four::new();
    let entries = || four.world.state().undo_entries().to_vec();
    let before = entries();
    let editor = four.client(Role::Editor);
    for change in [
        json!({"status": {"task": T2, "status": "done"}}),
        json!({"edit": {"task": T1, "assignee": "sam", "base": "dev"}}),
        json!({"archive": {"task": T1, "archived": true}}),
    ] {
        editor.change(change).expect("changed");
    }
    let after = entries();
    assert!(after.iter().all(|entry| before.contains(entry)));
    assert_eq!(after.last(), before.last());
}

#[test]
fn a_checkout_is_matched_to_its_project() {
    let four = Four::new();
    let editor = four.client(Role::Editor);
    let machine = editor.device.machine();
    let origin = "git@github.com:sam/app.git";
    let checkout = |params: Value| {
        let answer = editor.change(json!({ "checkout": params }))?;
        let key = answer["targets"][0]["project"].as_str();
        Ok::<String, String>(key.expect("a project").to_string())
    };
    let clone = |path: &str| json!({"path": path, "origin": origin});
    // Nobody said yet what it is a clone of.
    assert_eq!(checkout(clone("/src/app")), Err("unknown-project".into()));
    four.world.at_home(|state| {
        let of = crate::domain::RepositoryOrigin::of_url("https://github.com/sam/app");
        let set = state.set_project_origin("/w/app", of.expect("an address"), false);
        set.expect("origin");
    });
    assert_eq!(checkout(clone("/src/app")).as_deref(), Ok("/w/app"));
    assert_eq!(
        checkout(json!({"path": "/src/app"})).as_deref(),
        Ok("/w/app")
    );
    let state = four.world.state();
    let app = project("/w/app");
    let there = state.checkouts_for(&app, Some(&machine));
    assert_eq!(there, ["/src/app"]);
    // A new one, by name, and then by where it is.
    let new = json!({"path": "/src/new", "origin": "https://github.com/sam/new", "title": "New"});
    let key = checkout(new).expect("a new project");
    assert!(key.starts_with("tsk-proj://"), "{key}");
    assert_eq!(checkout(json!({"path": "/src/new"})), Ok(key.clone()));
    // A name that is only a guess gets out of the way of the one that is there. A person's does not.
    let title = |key: &str| {
        let state = four.world.state();
        state.project_title(key).map(str::to_string)
    };
    for (path, called) in [("/oss/new", "new-2"), ("/tmp/new", "new-3")] {
        let key = checkout(json!({"path": path, "title": "new"})).expect("a project");
        assert_eq!(title(&key).as_deref(), Some(called));
    }
    let before = four.world.document();
    let asked = |path: &str, origin: Value, title: &str| {
        checkout(json!({"path": path, "origin": origin, "title": title, "new": true}))
    };
    let taken = asked("/src/other", Value::Null, "New");
    assert_eq!(taken, Err("title-taken".into()));
    // Nor is it another project's, by where it is or by what it is a clone of.
    for (path, origin) in [("/src/app", Value::Null), ("/src/more", json!(origin))] {
        let taken = asked(path, origin, "Free");
        assert_eq!(taken, Err("checkout-taken".into()), "{path}");
    }
    assert!(four.world.document() == before, "nothing is saved for it");
    // What a person says goes first, but not over another project.
    let said = |path: &str, key: &str| json!({"path": path, "project": key});
    assert_eq!(
        checkout(said("/src/o", "/w/other")).as_deref(),
        Ok("/w/other")
    );
    assert_eq!(
        checkout(said("/src/app", "/w/other")),
        Err("checkout-taken".into())
    );
    for (params, code) in [
        (said("/src/x", "/etc"), "unknown-project"),
        (said("relative", "/w/app"), "invalid-path"),
    ] {
        assert_eq!(checkout(params), Err(code.into()));
    }
    // Two clones of one repository: a person has to say.
    four.world.at_home(|state| {
        let of = crate::domain::RepositoryOrigin::of_url(origin).expect("an address");
        state
            .set_project_origin("/w/other", of, false)
            .expect("origin");
    });
    let third = checkout(clone("/src/third"));
    assert_eq!(third, Err("ambiguous-project".into()));
    // Another device sees that the project is there, and not where.
    let projects = four.client(Role::ReadOnly).read("projects").to_string();
    assert!(projects.contains(machine.as_str()) && !projects.contains("/src/app"));
    // And a task goes into a project of the board, never to a path.
    let add = |key: &str| editor.change(json!({"add": {"title": "t", "project": key}}));
    add(&key).expect("added");
    assert_eq!(add("/etc"), Err("unknown-project".into()));
}

/// The machine of a device is one that tasks can be sent to by its name, until it is revoked.
#[test]
fn a_device_is_a_machine_of_the_board_while_it_is_paired() {
    let four = Four::new();
    let machine = |role| four.client(role).device.machine();
    let known = |state: &DomainState, role| state.environments().contains_key(&machine(role));
    let state = four.world.state();
    assert!(!known(&state, Role::ReadOnly), "it works on nothing");
    for role in [Role::Worker, Role::Editor, Role::Owner] {
        assert!(known(&state, role), "{role:?}");
        assert_eq!(state.environment_name(&machine(role)), role.key());
    }
    let send = json!({"edit": {"task": T3, "machine": "worker"}});
    four.client(Role::Editor).change(send).expect("sent");
    assert!(four.client(Role::Worker).numbers().contains(&T3));
    revoke(&four.world.home.0, "worker").expect("revoked");
    let state = four.world.state();
    assert!(!known(&state, Role::Worker));
    let task = state.task_by_number(T3).expect("task");
    assert_eq!(
        task.env,
        Some(machine(Role::Worker)),
        "it is sent nowhere else"
    );
}

/// A name that another machine has keeps meaning that one.
#[test]
fn a_device_takes_no_machines_name() {
    let mut world = World::new();
    let linked = EnvId::parse("laptop-11111111").expect("id");
    world.at_home(|state| state.register_environment(&linked, "laptop").expect("name"));
    let device = world.client("laptop", Role::Editor);
    let machine = device.device.machine();
    let short = &machine.as_str()[..15];
    let checkout = json!({"checkout": {"path": "/src/app", "title": "App"}});
    device.change(checkout).expect("registered");
    let state = world.state();
    assert_eq!(state.find_environment("laptop"), Ok(linked));
    assert_eq!(state.find_environment(short), Ok(machine));
}

/// Wait until `client` is told of a change, and give back what it was told.
fn told(client: &Client) -> Value {
    let (method, params) = client.told.recv_timeout(WAIT).expect("told");
    assert_eq!(method, "board-changed");
    params
}

/// Every save reaches whoever watches, whoever makes it.
#[test]
fn a_save_is_told_to_every_device_that_watches() {
    let mut world = World::new();
    world.at_home(|state| add(state, "one", TaskScope::Global));
    let [first, second, deaf] = ["first", "second", "deaf"].map(|name| {
        let client = world.client(name, Role::Editor);
        client.read("ping");
        client
    });
    let generation = json!(world.state().board_generation());
    let start = first.read("watch");
    assert_eq!(start["generation"], generation);
    second.read("watch");
    // By another device.
    let edit = |title: &str| json!({"edit": {"task": 1, "title": title}});
    let answer = first.change(edit("two")).expect("changed");
    for client in [&first, &second] {
        let state = told(client);
        assert_eq!(state, answer["board"]);
        assert_ne!(state["version"], start["version"]);
    }
    // By another process: this store is no one's here.
    world.at_home(|state| add(state, "from home", TaskScope::Global));
    let state = told(&first);
    assert_eq!(state["generation"], generation);
    assert_eq!(told(&second), state);
    assert_eq!(first.read("board")["version"], state["version"]);
    assert!(first.numbers().contains(&2));
    // By a change of the settings, which name the agents.
    let pi = b"[agent.pi]\ncommand = [\"pi\"]\n";
    replace(&world.home.0.join("config.toml"), pi);
    told(&first);
    assert_eq!(first.read("board")["agents"], json!(["pi"]));
    // One that never asked hears nothing, and no one hears of nothing.
    told(&second);
    let wakes = world.wakes();
    first.change(edit("two")).expect("the same");
    assert_eq!(world.wakes(), wakes, "nothing was saved");
    // What a device is told comes in its order, so the next real one is next.
    let answer = second.change(edit("three")).expect("changed");
    for client in [&first, &second] {
        assert_eq!(told(client), answer["board"]);
    }
    deaf.read("watch");
    let answer = second.change(edit("four")).expect("changed");
    assert_eq!(told(&deaf), answer["board"], "the first that it hears of");
}

/// Two saves before a link gets to look are two things to tell of.
#[test]
fn each_of_several_quick_saves_is_told() {
    let mut world = World::new();
    world.at_home(|state| add(state, "one", TaskScope::Global));
    let device = world.client("laptop", Role::Editor);
    let caller = world.caller(&device.device);
    let board = &world.board;
    let watch = Watch::default();
    let start = board.answer(&caller, &watch, "watch", Value::Null);
    let start = start.expect("watches")["version"].clone();
    let saves = |titles: &[&str]| -> Vec<Value> {
        let saved = titles.iter().map(|title| {
            let wakes = world.wakes();
            let edit = json!({"changes": [{"edit": {"task": 1, "title": title}}]});
            let answer = world.directly(&device, edit).expect("changed");
            assert!(world.wakes() > wakes, "no one was woken");
            answer["board"].clone()
        });
        saved.collect()
    };
    let mut expected = saves(&["two", "three"]);
    assert!(expected[0] != expected[1] && expected[0]["version"] != start);
    // Only now does its link look.
    let (theirs, ours) = (pipe().expect("pipe"), pipe().expect("pipe"));
    let (send, heard) = channel();
    let listening = Listening(Mutex::new(send));
    let hello = Hello::new(EnvId::parse("laptop-11111111").expect("id"), &[]);
    let (link, end) = thread::scope(|scope| {
        let end = scope.spawn(|| {
            let streams = Streams::new(theirs.0, ours.1, || {});
            connect(streams, &hello, None, listening, WAIT).expect("hello")
        });
        let streams = Streams::new(ours.0, theirs.1, || {});
        let link = connect(streams, &hello, None, RefuseAll, WAIT).expect("hello");
        (link, end.join().expect("connected"))
    });
    thread::scope(|scope| {
        // Goes with what is asserted here, and ends the other thread.
        let end = end;
        scope.spawn(|| board.tell(&link, &caller, &watch));
        let next = || heard.recv_timeout(WAIT).expect("told").1;
        assert_eq!([next(), next()].as_slice(), expected);
        // And it goes on from there, each once and in its order.
        expected = saves(&["four", "five", "six", "seven", "eight", "nine"]);
        for state in &expected {
            assert_eq!(next(), *state);
        }
        end.peer().close();
    });
    assert!(heard.try_recv().is_err());
}

/// Reads until it is told to stop.
struct Stalls(io::PipeReader, Arc<AtomicBool>, Receiver<()>);

impl io::Read for Stalls {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        if self.1.load(Ordering::SeqCst) {
            // Until the test is over.
            let _ = self.2.recv();
            return Ok(0);
        }
        self.0.read(into)
    }
}

/// A device that no longer reads holds up neither a save nor what the others are told.
#[test]
fn a_device_that_stopped_reading_holds_up_no_one() {
    let mut world = World::new();
    world.at_home(|state| {
        // More than fits on the way to a device.
        let notes = Some("long ".repeat(100_000));
        let scope = TaskScope::Global;
        let made = state.create("one", notes, scope, ProvenanceOrigin::Manual, None);
        made.expect("create");
    });
    let first = world.client("first", Role::Editor);
    first.read("watch");
    let kept = Dir::new();
    let code = world.home.pair("stuck", Role::Editor);
    joins(&kept, &world.board, URL, false, &code.shown()).expect("joined");
    // Its machine became one of the board's.
    let (caller_reads, home_writes) = pipe().expect("pipe");
    let (home_reads, caller_writes) = pipe().expect("pipe");
    let serving = {
        let board = Arc::clone(&world.board);
        let streams = Streams::new(home_reads, home_writes, || {});
        thread::spawn(move || drop(serve(&board, streams, Some(AT), (), |_| {})))
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (release, held) = channel();
    let reader = Stalls(caller_reads, Arc::clone(&stop), held);
    let stuck = goes_in_over(&kept, Streams::new(reader, caller_writes, || {})).expect("in");
    stuck.call("watch", Value::Null, WAIT).expect("watches");
    told(&first);
    stop.store(true, Ordering::SeqCst);
    // The answer fills the way to it, and what it is told waits behind that.
    let unread = stuck.call("board", Value::Null, Duration::from_millis(300));
    assert_eq!(unread, Err(CallError::TimedOut));
    // Until there is no more room, and whoever would tell it something has to wait.
    let id = read_home(&kept.0).expect("read").expect("paired").device_id;
    let peer = world.board.live.peer(id).expect("it is here");
    let sent = AtomicUsize::new(0);
    thread::scope(|scope| {
        scope.spawn(|| {
            while peer.notify("x", Value::Null).is_ok() {
                sent.fetch_add(1, Ordering::SeqCst);
            }
        });
        // The most frames that wait on a connection.
        eventually("full", || sent.load(Ordering::SeqCst) >= 1024);
        let asked = Instant::now();
        let full = sent.load(Ordering::SeqCst);
        for at in 0..20 {
            let edit = json!({"edit": {"task": 1, "title": format!("title {at}")}});
            let answer = first.change(edit).expect("changed");
            assert_eq!(told(&first), answer["board"]);
        }
        assert!(asked.elapsed() < WAIT);
        assert_eq!(first.present().len(), 2);
        assert!(
            sent.load(Ordering::SeqCst) <= full + 1,
            "it was full all along"
        );
        drop((stuck, release));
    });
    serving.join().expect("ends");
}

#[test]
fn presence_is_who_is_connected_now() {
    let mut world = World::new();
    let owner = world.client("phone", Role::Owner);
    let kept = Dir::new();
    let code = world.home.pair("laptop", Role::Editor);
    joins(&kept, &world.board, URL, false, &code.shown()).expect("joined");
    let names = |client: &Client| -> Vec<String> {
        let present = client.present();
        let names = present.iter().map(|it| it["device"]["name"].as_str());
        names
            .map(|name| name.expect("a name").to_string())
            .collect()
    };
    // Paired is not connected.
    assert_eq!(names(&owner), ["phone"]);
    let laptop = world.connect(&kept, "0.16.0\u{1b}[31m");
    assert_eq!(names(&laptop), ["phone", "laptop"]);
    assert_eq!(names(&owner), ["phone", "laptop"]);
    let entry = &owner.present()[1];
    assert_eq!(
        entry["tsk"], "0.16.031m",
        "without what a terminal would do"
    );
    assert_eq!(entry["device"]["role"], "editor");
    assert_eq!(entry["device"]["runner"], false);
    assert_eq!(entry["device"]["id"], json!(laptop.device.id));
    let machine = laptop.device.machine();
    assert_eq!(entry["device"]["machine"], json!(machine));
    let seen = entry["last_seen"].as_u64().expect("a time");
    assert!(unix_now().abs_diff(seen) < 60, "{seen}");
    // Once, however many links it has, and until the last one ends.
    let again = world.connect(&kept, "0.17.0");
    again.read("ping");
    assert_eq!(names(&owner), ["phone", "laptop"]);
    assert_eq!(owner.present()[1]["tsk"], "0.17.0", "the latest");
    drop(again);
    eventually("one of its links ended", || {
        owner.present()[1]["tsk"] == "0.16.031m"
    });
    assert_eq!(names(&owner), ["phone", "laptop"]);
    drop(laptop);
    eventually("it is gone", || names(&owner) == ["phone"]);

    // Revoked is gone at once, before its link has noticed.
    let laptop = world.connect(&kept, "1");
    laptop.read("ping");
    assert_eq!(names(&owner), ["phone", "laptop"]);
    revoke(&world.home.0, "laptop").expect("revoked");
    assert_eq!(names(&owner), ["phone"]);
    assert!(laptop.link.ended_within(WAIT).is_some());

    // A worker knows of itself only.
    let worker = world.client("box", Role::Worker);
    assert_eq!(names(&worker), ["box"]);
    let reader = world.client("tv", Role::ReadOnly);
    assert_eq!(names(&reader), ["phone", "box", "tv"]);
    // Who is not named is not there, as far as those who are told of all of them can say.
    let complete = [&owner, &worker, &reader].map(|it| it.read("presence")["complete"].clone());
    assert_eq!(complete, [json!(true), json!(false), json!(true)]);
}

/// A server of one link knows of no other, and says so: another process may serve that.
#[test]
fn over_ssh_nobody_is_said_to_be_away() {
    let mut world = World::new();
    world.board = Board::open_alone(&world.home.0, quiet()).expect("board");
    let owner = world.client("phone", Role::Owner);
    let present = owner.read("presence");
    assert_eq!(present["complete"], false);
    assert_eq!(owner.present().len(), 1);
}

/// What is taken back is what the owner saw as the last thing, or nothing.
#[test]
fn an_undo_takes_back_what_was_seen_and_nothing_else() {
    let four = Four::new();
    let owner = four.client(Role::Owner);
    let undo = |entry: &Value| owner.change(json!({"undo": {"entry": entry}}));
    let bases = || [T1, T2, T3].map(|number| four.world.task(number).base);
    let base = |number: u64| {
        let edit = json!({"edit": {"task": number, "base": "dev"}});
        owner.change(edit).expect("changed");
        four.last_undo()
    };
    let dev = || Some("dev".to_string());
    let first = base(T1);
    let second = base(T2);
    assert_ne!(first, second);

    // Someone at Home did something after it was shown.
    let t3 = four.world.task(T3).id;
    let set = |state: &mut DomainState| state.set_base(t3, dev()).expect("base");
    assert!(four.world.at_home(set));
    assert_eq!(undo(&second), Err("undo-changed".into()));
    assert_eq!(bases(), [dev(), dev(), dev()]);
    owner.undo().expect("the one from Home");

    // Sent again because its answer was lost.
    undo(&second).expect("undone");
    assert_eq!(undo(&second), Err("undo-changed".into()));
    assert_eq!(bases(), [dev(), None, None]);
}

/// A title has no revision, so whoever sets one says which they saw.
#[test]
fn a_title_is_set_on_the_one_that_was_seen() {
    let four = Four::new();
    let owner = four.client(Role::Owner);
    let title = |was: Value, to: &str| {
        let set = json!({"project-title": {"project": "/w/app", "was": was, "title": to}});
        let set = owner.change(set).map(drop);
        let state = four.world.state();
        (set, state.project_title("/w/app").map(str::to_string))
    };
    let is = |title: &str| Some(title.to_string());
    let refused = || Err("title-changed".to_string());
    assert_eq!(title(Value::Null, "One"), (Ok(()), is("One")));
    assert_eq!(title(Value::Null, "Two"), (refused(), is("One")));
    assert_eq!(title(json!("Other"), "Two"), (refused(), is("One")));
    assert_eq!(title(json!("One"), "Two"), (Ok(()), is("Two")));
    // It is there already, so nothing of anyone's is lost.
    assert_eq!(title(json!("One"), " Two "), (Ok(()), is("Two")));

    // One that is sent again says on which board too, for what was changed back since.
    let version = || {
        let watched = owner.ask("watch", Value::Null).expect("watched");
        watched["version"].clone()
    };
    let set = |version: &Value, to: &str| {
        let set = json!({
            "project": "/w/app", "was": "Two", "title": to, "board_version": version,
        });
        let changes = json!({"changes": [{ "project-title": set }]});
        four.world.directly(owner, changes).map(drop)
    };
    let now = || {
        four.world
            .state()
            .project_title("/w/app")
            .map(str::to_string)
    };
    let seen = version();
    let home = four.world.home.0.clone();
    // Not only when it is asked for: until it is saved.
    four.world.meanwhile(Point::Change, move || {
        let changed = TaskStore::new(&home).locked_transition(|state| {
            for title in ["Three", "Two"] {
                state.set_project_title("/w/app", title).expect("title");
            }
            Ok(())
        });
        changed.expect("save");
    });
    assert_eq!(set(&seen, "Four"), refused());
    assert!(four.world.was_there());
    assert_eq!(now(), is("Two"));
    assert_eq!(set(&seen, "Two"), Ok(()), "it is there");
    assert_eq!(set(&version(), "Four"), Ok(()));
    assert_eq!(now(), is("Four"));
}

/// What a device says keeps the id it has there, and no id is there twice.
#[test]
fn a_reply_and_a_record_keep_the_ids_they_were_given() {
    let four = Four::new();
    let owner = four.client(Role::Owner);
    let taken = || Err("id-taken".to_string());
    let ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    let status = |status: &str, record: Uuid| {
        let set = json!({"task": T1, "status": status, "record": record});
        owner.change(json!({ "status": set })).map(drop)
    };
    let reply = |id: Uuid| {
        let reply = json!({"task": T1, "id": id, "text": "yes"});
        owner.change(json!({ "reply": reply })).map(drop)
    };
    let open = || four.world.task(T1).block.expect("a record");
    status("blocked", ids[0]).expect("blocked");
    assert_eq!(open().id, Some(ids[0]));
    status("blocked", ids[1]).expect("nothing new");
    assert_eq!(open().id, Some(ids[0]), "it stays that one");
    reply(ids[2]).expect("replied");
    assert_eq!(reply(ids[2]), taken());
    assert_eq!(open().replies.len(), 1);
    assert_eq!(open().replies[0].id, Some(ids[2]));
    assert_eq!(status("review", ids[0]), taken());
    status("review", ids[1]).expect("a review");
    assert_eq!(open().id, Some(ids[1]));
    assert_eq!(reply(ids[2]), taken(), "of the record before");
    // Without one Home gives it.
    let plain = json!({"reply": {"task": T1, "text": "yes"}});
    owner.change(plain).expect("replied");
    assert!(open().replies[0].id.is_some());
}

/// Also for one who asks before Home has noted that it is there.
#[test]
fn a_device_is_there_from_its_first_question() {
    let mut world = World::new();
    let kept = Dir::new();
    let code = world.home.pair("box", Role::Worker);
    joins(&kept, &world.board, URL, false, &code.shown()).expect("joined");
    let (send, answered) = channel::<()>();
    // Home takes its time, unless the answer is there without that.
    world.meanwhile(Point::Arrival, move || {
        let _ = answered.recv_timeout(Duration::from_millis(300));
    });
    let client = world.connect(&kept, "0.16.0");
    let present = client.present();
    let _ = send.send(());
    assert!(world.was_there());
    assert_eq!(present[0]["device"]["name"], "box", "{present:?}");
    drop(client);
    for _ in 0..20 {
        let client = world.connect(&kept, "0.16.0");
        assert_eq!(client.present()[0]["device"]["name"], "box");
    }
    world.kept.push(kept);
}

/// The one way in over ssh leads to the same place, with the same role.
#[test]
fn over_ssh_the_same_role_decides() {
    let mut world = World::new();
    world.at_home(|state| add(state, "one", TaskScope::Global));
    let kept = Dir::new();
    let code = world.home.pair("reader", Role::ReadOnly);
    joins(&kept, &world.board, URL, false, &code.shown()).expect("joined");
    let own = read_home(&kept.0).expect("read").expect("paired");
    let claim = Claim::Device {
        id: own.device_id,
        home: Home {
            id: own.home_id,
            generation: own.board_generation,
        },
    };
    let (streams, _) = arrive_at(&world.board, None, |writer| writer);
    let (streams, home, _) = prove(streams, claim, own.token, None, WAIT).expect("in");
    let hello = Hello::new(EnvId::parse("laptop-11111111").expect("id"), &[]);
    let link = connect(streams, &hello, Some(&home.id), RefuseAll, WAIT).expect("hello");
    let methods = &link.hello().methods;
    assert!(methods.iter().any(|method| method == "change"));
    let board = link.call("board", Value::Null, WAIT).expect("the board");
    assert_eq!(board["you"]["role"], "read-only");
    let edit = json!({"changes": [{"edit": {"task": 1, "title": "x"}}]});
    match link.call("change", edit, WAIT) {
        Err(CallError::Refused(error)) => assert_eq!(error.code, "role-refused"),
        other => panic!("{other:?}"),
    }
    world.kept.push(kept);
}

/// Notices are for the person at Home, and for no list of tasks.
#[test]
fn a_notice_is_the_owners() {
    let four = Four::new();
    four.world.at_home(|state| {
        let scope = TaskScope::Global;
        let made = state.create_notice("9", "news", None, HumanStatus::Open, scope, vec![]);
        made.expect("notice");
    });
    for (role, client) in &four.clients {
        let shown = client.read("board").to_string().contains("news");
        assert_eq!(shown, *role == Role::Owner, "{role:?}");
    }
}

/// Changes by an agent at Home are signed as ever while a device works beside it.
#[test]
fn who_acts_on_one_thread_is_not_who_acts_on_another() {
    let four = Four::new();
    acting_as("pi", || {
        let edit = json!({"edit": {"task": T1, "title": "x"}});
        four.client(Role::Editor).change(edit).expect("changed");
        assert_eq!(crate::domain::current_actor(), "pi");
    });
    let last = four.world.task(T1).history.last().cloned().expect("one");
    assert_eq!(last.by.as_deref(), Some("editor"));
}
