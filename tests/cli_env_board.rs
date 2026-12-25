//! `tsk` with no arguments on another machine than its board: the real program on a terminal
//! there, through the server a hub's link keeps open, or over ssh with `[master]`.

use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};
use tsk_tui::domain::{EnvId, HumanStatus, TaskScope};
use tsk_tui::transport::{CallError, Connection};

use crate::cli_env::{add, World, WAIT};
use crate::cli_env_relay::eventually;
use crate::pty::{scratch_root, Session};

const OFFLINE: &str = "read-only · master";

impl World {
    /// `tsk <args>` on a terminal of `machine`, started in `cwd` there.
    fn opens(&self, machine: &str, args: &[&str], cwd: &Path) -> Session {
        let bin = self.0.join("bin");
        let path = OsString::from(format!("{}:/usr/bin:/bin", bin.display()));
        let (state, home) = (self.state(machine), self.0.join(machine).join("home"));
        std::fs::create_dir_all(&home).expect("home");
        let envs = [
            ("PATH", path.as_os_str()),
            ("HOME", home.as_os_str()),
            ("TSK_STATE_DIR", state.as_os_str()),
        ];
        Session::spawn(scratch_root("remote-board"), cwd, args, &envs, 30, 100)
    }

    fn title(&self, number: u64) -> Option<String> {
        let state = self.load("board");
        state.task_by_number(number).map(|task| task.title.clone())
    }

    fn scope(&self, number: u64) -> TaskScope {
        self.task("board", number).scope
    }
}

const ENTER: &[u8] = b"\r";
const CTRL_S: &[u8] = b"\x13";
const CTRL_C: &[u8] = b"\x03";

/// Wait for `done`, reading the terminal: a board waits for one that nobody reads.
fn meanwhile(board: &mut Session, what: &str, done: impl Fn() -> bool) {
    eventually(what, || {
        board.drain();
        done()
    });
}

/// What `board` paints while nobody touches it.
fn quiet_for(board: &mut Session, time: Duration) -> String {
    let asked = std::time::Instant::now();
    let mut painted = String::new();
    while asked.elapsed() < time {
        painted += &board.painted();
        std::thread::sleep(Duration::from_millis(20));
    }
    painted
}

fn ends_well(mut board: Session) {
    board.send(CTRL_C);
    let ended = board.wait_exit(Duration::from_secs(20));
    assert!(ended.success(), "{ended}");
}

/// The laptop has the board and dials out. The other machine shows it, and nothing listens on
/// the laptop.
#[test]
fn a_linked_machine_shows_and_changes_the_board_through_its_link() {
    let world = World::with_ssh();
    let env = world.link("box");
    let code = world.repository("box", "app", "git@example.com:sam/app.git");
    // On the board's own machine that very path is a project too, and another one.
    world.change("board", |state| {
        let app = TaskScope::Project {
            path: "/w/app".into(),
        };
        add(state, "zebra", app);
        add(state, "decoy", TaskScope::Project { path: code.clone() });
        let checkout = state.register_checkout("/w/app", &env, &code);
        checkout.expect("checkout");
    });
    let hub = world.hub_with(&["env", "bridge"]);

    let mut board = world.opens("box", &[], Path::new(&code));
    let screen = board.output_until("zebra");
    assert!(!screen.contains("decoy"), "another machine's: {screen}");
    board.send(CTRL_S);
    meanwhile(&mut board, "it is started on the board", || {
        world.task("board", 1).status == HumanStatus::Started
    });
    let by = world
        .task("board", 1)
        .history
        .last()
        .expect("event")
        .clone();
    assert_eq!(by.by.as_deref(), Some("box"), "never signed as the owner");

    // A change on the board shows there while a line is being written.
    board.send(b"+quokka");
    // Each letter is painted on its own.
    board.output_until("q");
    world.ok(&["edit", "T1", "-t", "mocking"]);
    board.output_until("mocking");
    board.send(ENTER);
    meanwhile(&mut board, "the line is a task", || {
        world.title(3).is_some()
    });
    assert_eq!(world.title(3).as_deref(), Some("quokka"));
    let app = TaskScope::Project {
        path: "/w/app".into(),
    };
    assert_eq!(world.scope(3), app, "of the project checked out there");
    world.has_no_store("box");

    // Longer than the wait between two looks at whether the link is still up.
    let quiet = quiet_for(&mut board, Duration::from_secs(7));
    assert!(!quiet.contains(OFFLINE), "{quiet}");

    // The laptop goes away and comes back.
    hub.stop();
    board.output_until(OFFLINE);
    board.send(CTRL_S);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(world.task("board", 3).status, HumanStatus::Open);
    world.has_no_store("box");
    let _hub = world.hub();
    world.ok(&["edit", "T3", "-t", "ibex"]);
    board.output_until("ibex");
    board.send(b"+pangolin\r");
    meanwhile(&mut board, "it takes changes again", || {
        world.title(4).is_some()
    });
    ends_well(board);
    world.has_no_store("box");
}

#[test]
fn a_board_opened_with_nobody_to_ask_is_only_to_look_at() {
    let (world, _) = World::at_work();
    drop(world.hub());
    let home = world.0.join("box/home");
    let mut board = world.opens("box", &[], &home);
    board.output_until(OFFLINE);
    board.send(CTRL_S);
    board.send(b"+quokka\r");
    std::thread::sleep(Duration::from_millis(500));
    world.has_no_store("box");
    assert_eq!(world.title(3), None);

    let _hub = world.hub();
    // The line was kept, and is saved once there is a board to save it on.
    eventually("the board takes it", || {
        board.send(ENTER);
        board.drain();
        std::thread::sleep(Duration::from_millis(200));
        world.title(3).is_some()
    });
    assert_eq!(world.title(3).as_deref(), Some("quokka"));
    world.has_no_store("box");
}

/// An always-on machine has the board, and this one logs in there.
#[test]
fn a_machine_with_a_master_opens_its_board_over_ssh() {
    let world = World::with_ssh();
    std::fs::create_dir_all(world.state("server")).expect("server");
    world.change("server", |state| {
        add(state, "zebra", TaskScope::Global);
    });
    world.configure("laptop", "[master]\nssh = \"sam@server\"\n");
    // The stand-in for ssh knows machines by their directory.
    std::os::unix::fs::symlink(world.0.join("server"), world.0.join("sam@server")).expect("name");
    let home = world.0.join("laptop/home");
    let mut board = world.opens("laptop", &[], &home);
    board.output_until("zebra");
    board.send(CTRL_S);
    let status = || world.task("server", 1).status;
    meanwhile(&mut board, "it is started there", || {
        status() == HumanStatus::Started
    });
    let event = world
        .task("server", 1)
        .history
        .last()
        .expect("event")
        .clone();
    assert_eq!(
        event.by.as_deref(),
        Some("you"),
        "whoever logs in there is the owner"
    );
    // What changes there shows here at once, and the link outlives the look it takes every few
    // seconds at whether the server is still there.
    let edit = world.on("server", &["edit", "T1", "-t", "mocking"]);
    assert!(edit.status.success());
    board.output_until("mocking");
    let quiet = quiet_for(&mut board, Duration::from_secs(7));
    assert!(!quiet.contains(OFFLINE), "{quiet}");
    ends_well(board);
    world.has_no_store("laptop");

    // What it showed last is there to look at when the server is not.
    std::fs::write(world.0.join("sam@server-is-off"), "").expect("off");
    let mut board = world.opens("laptop", &[], &home);
    let screen = board.output_until("read-only · master server offline");
    assert!(screen.contains("mocking"), "{screen}");
    ends_well(board);
    world.has_no_store("laptop");
}

/// `method` asked of the board through the server on `box`, by a program that is no tsk.
fn ask(relay: &Connection, method: &str, params: Value) -> Result<Value, String> {
    match relay.call(method, params, WAIT) {
        Ok(answer) => Ok(answer),
        Err(CallError::Refused(refusal)) => Err(refusal.code),
        Err(error) => panic!("{method}: {error}"),
    }
}

/// Whatever runs on a linked machine can speak to the server there, and send what it likes.
#[test]
fn nothing_on_a_linked_machine_can_have_the_board_run_anything() {
    let (world, env): (World, EnvId) = World::at_work();
    let _hub = world.hub();
    let link = world.primary("box").expect("marker")["link"].clone();
    let relay = world.speak_to_the_relay(&env);
    let loaded = ask(&relay, "board-load", json!({ "link": link })).expect("the board");
    let board: Value =
        serde_json::from_str(loaded["board"]["document"].as_str().expect("document"))
            .expect("json");
    let task = board["tasks"][0].clone();
    assert_eq!(task["number"], 1);
    let before = std::fs::read(world.state("board").join("tsk.json")).expect("store");

    let save = |change: &dyn Fn(&mut Value)| {
        let mut task = task.clone();
        task["merge_base_revision"] = task["revision"].clone();
        task["revision"] = json!(uuid::Uuid::new_v4());
        change(&mut task);
        let format = &board["format_version"];
        let changes = json!({ "format": format, "tasks": [task], "undo": [] });
        ask(
            &relay,
            "board-save",
            json!({ "link": link, "changes": changes }),
        )
    };
    let dispatch = json!({
        "argv": ["sh", "-c", "touch pwned"], "worktree": "/", "branch": "b",
        "host": "herdr", "session": "w1", "at": 0,
    });
    let at = task["created_at"].clone();
    for (what, field, value) in [
        ("a dispatch record", "dispatch", {
            let mut dispatch = dispatch.clone();
            dispatch["at"] = at.clone();
            dispatch
        }),
        (
            "a file to open",
            "artifacts",
            json!([{ "target": "/bin/sh", "by": "you", "at": at }]),
        ),
        ("another machine to run on", "env", json!("mac-11111111")),
        (
            "a directory",
            "scope",
            json!({ "project": { "path": "/etc" } }),
        ),
        ("a number", "number", json!(7)),
    ] {
        let refused = save(&|task| task[field] = value.clone()).expect_err(what);
        assert_eq!(refused, "change-refused", "{what}");
    }
    // Nor does the server pass on anything else the two machines say to each other.
    let links = [
        "import-dump",
        "mark-primary",
        "clear-primary",
        "mirror",
        "outbox",
    ];
    for method in links.iter().chain(&tsk_tui::dispatch::exec::METHODS) {
        assert_eq!(ask(&relay, method, json!({})), Err("unknown-method".into()));
    }
    let after = std::fs::read(world.state("board").join("tsk.json")).expect("store");
    assert_eq!(before, after, "nothing changed");

    let titled = save(&|task| task["title"] = json!("a new title")).expect("a title changes");
    assert!(titled["note"].is_null());
    assert_eq!(world.title(1).as_deref(), Some("a new title"));

    // A link that is over, or none, asks for nothing.
    for link in [json!(uuid::Uuid::new_v4()), Value::Null] {
        let refused = ask(&relay, "board-load", json!({ "link": link }));
        assert_eq!(refused, Err("stale-link".into()));
    }
}
