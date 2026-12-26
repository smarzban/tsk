//! `tsk` with no arguments on another machine than its board: the real program on a terminal
//! there, through the server a hub's link keeps open, or over ssh with `[master]`.

use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};
use tsk_tui::domain::{EnvId, HumanStatus, TaskScope};
use tsk_tui::transport::{CallError, Connection};

use crate::cli_env::{add, text, World, WAIT};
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

    fn document(&self, machine: &str) -> Vec<u8> {
        std::fs::read(self.state(machine).join("tsk.json")).expect("store")
    }

    fn scope(&self, number: u64) -> TaskScope {
        self.task("board", number).scope
    }
}

const ENTER: &[u8] = b"\r";
const SHIFT_ENTER: &[u8] = b"\x1b[13;2u";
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
    let before = world.document("board");
    // Keys are taken in order: once the line shows, the start before it was refused.
    board.send(CTRL_S);
    board.send(b"+pangolin");
    board.output_until("pangolin");
    assert_eq!(world.document("board"), before);
    world.has_no_store("box");
    let _hub = world.hub();
    world.ok(&["edit", "T3", "-t", "ibex"]);
    board.output_until("ibex");
    assert_eq!(world.task("board", 3).status, HumanStatus::Open);
    assert_eq!(world.title(4), None);
    board.send(ENTER);
    meanwhile(&mut board, "it takes changes again", || {
        world.title(4).is_some()
    });
    ends_well(board);
    world.has_no_store("box");
}

/// The board's own machine, with the real hub beside it: what it holds a link to shows as it
/// comes and goes, also when the hub is killed and leaves its file.
#[test]
fn the_board_shows_what_its_hub_is_connected_to() {
    let world = World::with_ssh();
    let env = world.link("box");
    // The server there says its process id, so the test can end it.
    world.on_login("box", "echo $$ >\"$HOME/pid\"\n");
    world.change("board", |state| {
        let there = add(state, "zebra", TaskScope::Global);
        state
            .set_env_on_create(there, Some(env.clone()))
            .expect("env");
    });
    let mut board = world.opens("board", &[], &world.0);
    let screen = board.output_until("zebra");
    assert!(!screen.contains("connected"), "{screen}");

    let hub = world.hub();
    board.output_until("1/1 connected");
    // The machine goes away under the hub, and comes back.
    let off = world.0.join("box-is-off");
    std::fs::write(&off, "").expect("off");
    let pid = std::fs::read_to_string(world.0.join("box/home/pid")).expect("pid");
    let ended = std::process::Command::new("/bin/kill")
        .args(["-TERM", pid.trim()])
        .status();
    assert!(ended.expect("kill").success());
    board.output_until("offline");
    // The rest of that frame may still be on its way.
    eventually("no link is counted", || {
        board.shown().contains("0/1 connected")
    });
    std::fs::remove_file(&off).expect("on");
    board.output_until("1/1 connected");
    eventually("nothing is offline any more", || {
        !board.shown().contains("offline")
    });

    let status = world.state("board").join("env-hub-status.json");
    hub.stop();
    assert!(status.exists(), "killed, so nothing cleaned up");
    eventually("the board stops counting its links", || {
        !board.shown().contains("connected")
    });
    // Nothing is said to be offline for it, nor on the next frame.
    let screen = board.shown();
    assert!(!screen.contains("offline"), "{screen}");
    board.send(b"/zebra\r");
    board.output_until("/zebra");
    let screen = board.shown();
    assert!(screen.contains("zebra"), "{screen}");
    for word in ["connected", "offline"] {
        assert!(!screen.contains(word), "{word}: {screen}");
    }
    ends_well(board);
}

/// Nothing comes or goes once the link is open: the hub itself tries again.
#[test]
fn a_hub_that_could_not_write_its_status_writes_it_later() {
    let world = World::with_ssh();
    let env = world.link("box");
    let status = world.state("board").join("env-hub-status.json");
    std::fs::create_dir(&status).expect("in the way");
    let _hub = world.hub();
    assert!(status.is_dir());
    std::fs::remove_dir(&status).expect("out of the way");
    let expected = format!("[\"{env}\"]");
    eventually("the status is written", || {
        std::fs::read_to_string(&status).is_ok_and(|status| status == expected)
    });
}

/// The real binary in a terminal: `e` and `!e` send tasks to a linked machine, and `ctrl+u`
/// takes one back.
#[test]
fn the_board_sends_tasks_to_a_linked_machine() {
    let world = World::with_ssh();
    let env = world.link("box");
    world.change("board", |state| {
        let zebra = add(state, "zebra", TaskScope::Global);
        state
            .set_status(zebra, HumanStatus::Started)
            .expect("start");
    });
    let sent = |title: &str| {
        let state = world.load("board");
        let task = state.tasks().iter().find(|task| task.title == title);
        task.and_then(|task| task.env.clone())
    };
    let mut board = world.opens("board", &[], &world.0);
    board.output_until("zebra");
    // Past the starter tasks, which run nowhere.
    board.send(b"/zebra\r");
    board.output_until("/zebra");
    board.send(b"e");
    board.output_until("run on");
    board.send(b"box\r");
    board.output_until("T1 runs on box");
    assert_eq!(sent("zebra"), Some(env.clone()));
    board.send(b"\x15");
    meanwhile(&mut board, "it is taken back", || sent("zebra").is_none());

    board.send(b"+okapi !e BOX");
    board.output_until("add to desk · box");
    board.send(b"\r");
    meanwhile(&mut board, "it is added", || sent("okapi").is_some());
    assert_eq!(sent("okapi"), Some(env.clone()));
    ends_well(board);

    // The popup opens on the whole draft: its footer has the field, six steps back from the
    // title past project, thread, after, due and base.
    let mut capture = world.opens("board", &["capture"], &world.0);
    capture.output_until("runs on local");
    capture.send(b"quagga");
    capture.send(&b"\x1b[Z".repeat(6));
    capture.send(b"\r");
    capture.output_until("run on");
    capture.send(b"box\r");
    capture.output_until("runs on box");
    capture.send(SHIFT_ENTER);
    let ended = capture.wait_exit(Duration::from_secs(20));
    assert!(ended.success(), "{ended:?}");
    assert_eq!(sent("quagga"), Some(env));
}

#[test]
fn a_board_opened_with_nobody_to_ask_is_only_to_look_at() {
    let (world, _) = World::at_work();
    drop(world.hub());
    let home = world.0.join("box/home");
    let mut board = world.opens("box", &[], &home);
    board.output_until(OFFLINE);
    let before = world.document("board");
    board.send(CTRL_S);
    // The letter after `Enter` shows that the line was refused and kept.
    board.send(b"+quok\rka");
    board.output_until("quokka");
    world.has_no_store("box");
    assert_eq!(world.document("board"), before);

    let _hub = world.hub();
    world.ok(&["edit", "T1", "-t", "ibex"]);
    board.output_until("ibex");
    assert_eq!(world.title(3), None, "nothing is sent by itself");
    board.send(ENTER);
    meanwhile(&mut board, "the board takes the line", || {
        world.title(3).is_some()
    });
    assert_eq!(world.title(3).as_deref(), Some("quokka"));
    world.has_no_store("box");
}

/// The popup has nothing else to keep the line in: it stays open, and says why.
#[test]
fn a_capture_with_nobody_to_ask_keeps_its_line_until_the_board_is_back() {
    let (world, _) = World::at_work();
    drop(world.hub());
    assert!(world.state("box").join("mirror.json").exists());
    let home = world.0.join("box/home");
    let mut capture = world.opens("box", &["capture"], &home);
    capture.output_until(OFFLINE);
    let before = world.document("board");
    // The letters after the save show that the line was refused and kept.
    capture.send(b"quok");
    capture.send(SHIFT_ENTER);
    capture.send(b"ka");
    capture.output_until("quokka");
    world.has_no_store("box");
    assert_eq!(world.document("board"), before);

    let _hub = world.hub();
    // In the place of why it was read-only.
    capture.output_until("editing…");
    assert_eq!(world.title(3), None, "nothing is sent by itself");
    capture.send(SHIFT_ENTER);
    let ended = capture.wait_exit(Duration::from_secs(20));
    assert!(ended.success(), "{ended}");
    assert_eq!(world.title(3).as_deref(), Some("quokka"));
    world.has_no_store("box");
}

/// What an agent there did meanwhile waits in the outbox, and shows on the board there.
#[test]
fn a_board_to_look_at_shows_the_changes_that_wait_here() {
    let (world, _) = World::at_work();
    world.hub().stop();
    eventually("the relay closes", || {
        !world.state("box").join("relay.sock").exists()
    });
    let args = ["status", "T1", "blocked", "--why", "quokka or ibex?"];
    let queued = text(&world.agent("box", &args).stdout);
    assert!(queued.contains("queued"), "{queued}");
    assert_eq!(world.task("board", 1).status, HumanStatus::Started);

    let mut board = world.opens("box", &[], &world.0.join("box/home"));
    let screen = board.output_until(OFFLINE);
    assert!(screen.contains("quokka or ibex?"), "{screen}");
    assert_eq!(world.task("board", 1).status, HumanStatus::Started);

    let _hub = world.hub();
    world.ok(&["edit", "T1", "-t", "mocking"]);
    board.output_until("mocking");
    let task = world.task("board", 1);
    assert_eq!(task.status, HumanStatus::Blocked);
    let why = task.block.expect("a question").why;
    assert_eq!(why.as_deref(), Some("quokka or ibex?"));
    assert!(task.past_blocks.is_empty(), "applied once");
    ends_well(board);
    world.has_no_store("box");
}

/// The line was written for the board of the first machine. The second one's is another board.
#[test]
fn a_board_never_goes_on_as_another_one() {
    let (world, _) = World::at_work();
    let hub = world.hub();
    let mut board = world.opens("box", &[], &world.0.join("box/home"));
    board.output_until("remote work");
    board.send(b"+quokka");
    board.output_until("quokka");

    world.ok(&["env", "unlink", "box"]);
    hub.stop();
    world.change("other", |state| add(state, "zebra", TaskScope::Global));
    let linked = world.on("other", &["env", "link", "box", "--ssh", "box"]);
    assert!(linked.status.success(), "{}", text(&linked.stderr));
    let _hub = world.hub_on("other", &["env", "hub"]);
    let machines = ["board", "other"];
    let before = machines.map(|machine| world.document(machine));
    let screen = board.output_until("this machine works for another board now; open tsk again");
    assert!(!screen.contains("zebra"), "{screen}");
    board.send(b"\r!");
    // Refused, and the line is still there to copy.
    board.output_until("quokka!");
    assert_eq!(machines.map(|machine| world.document(machine)), before);

    let mut board = world.opens("box", &[], &world.0.join("box/home"));
    board.output_until("zebra");
    ends_well(board);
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
    let before = world.document("board");

    let save_over = |link: &Value, change: &dyn Fn(&mut Value)| {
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
    let save = |change: &dyn Fn(&mut Value)| save_over(&link, change);
    let titled = |task: &mut Value| task["title"] = json!("a new title");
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
    // A link that is over, or none, asks for nothing and changes nothing.
    for link in [json!(uuid::Uuid::new_v4()), Value::Null] {
        let refused = ask(&relay, "board-load", json!({ "link": link }));
        assert_eq!(refused, Err("stale-link".into()));
        assert_eq!(save_over(&link, &titled), Err("stale-link".into()));
    }
    assert_eq!(before, world.document("board"), "nothing changed");

    let titled = save(&titled).expect("a title changes");
    assert!(titled["note"].is_null());
    assert_eq!(world.title(1).as_deref(), Some("a new title"));
}
