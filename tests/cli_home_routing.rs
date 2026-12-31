//! Which of several Homes a command goes to, end to end: the real binary on the laptop, a real
//! `tsk serve --stdio` for each Home, and a stand-in `ssh` that notes every word sent to either.

use std::ffi::OsStr;
use std::process::{Output, Stdio};

use serde_json::{json, Value};
use tsk_tui::domain::{HumanStatus, TaskScope};

use crate::cli_home_names::{tree, Two};
use crate::machines::{add, eventually, project, refused, said, text, World, WAIT};
use crate::pty::{scratch_root, Session};

/// What the office's project is a clone of there, and how the laptop's clone spells it.
const AT_OFFICE: &str = "git@github.com:acme/ledger.git";
const HERE: &str = "https://github.com/acme/ledger.git";
const NOBODYS: &str = "https://github.com/acme/canary.git";

/// The laptop with `personal` and `work`. The office has the project `ledger`, of which the laptop
/// has a clone, and the laptop has one more repository that neither Home has heard of.
struct Routes {
    two: Two,
    ledger: String,
    canary: String,
}

impl Routes {
    fn new() -> Self {
        let two = Two::new();
        let world = &two.homes.0;
        let there = world.repository("office", "ledger", Some(AT_OFFICE));
        world.change("office", |state| {
            add(state, "close the books", project(&there));
            state.set_project_title(&there, "ledger").expect("title");
        });
        let ledger = world.repository("laptop", "ledger-clone", Some(HERE));
        let canary = world.repository("laptop", "canary", Some(NOBODYS));
        two.homes.paired("owner");
        two.ok(&["home", "name", "personal"]);
        two.pair_office("work");
        Self {
            two,
            ledger,
            canary,
        }
    }

    fn world(&self) -> &World {
        &self.two.homes.0
    }

    fn at(&self, directory: &str, args: &[&str]) -> Output {
        let mut command = self.world().ready("laptop", args);
        command.current_dir(directory).stdin(Stdio::null());
        command.output().expect("run tsk")
    }

    fn ok(&self, directory: &str, args: &[&str]) -> String {
        said(&self.at(directory, args), args)
    }

    fn json(&self, directory: &str, args: &[&str]) -> Value {
        let args = [args, &["--json"]].concat();
        serde_json::from_str(&self.ok(directory, &args)).expect("one JSON value")
    }

    /// The laptop's home directory, which is in no repository.
    fn outside(&self) -> String {
        let home = self.world().0.join("laptop/home");
        std::fs::create_dir_all(&home).expect("home");
        home.to_str().expect("utf-8").into()
    }

    fn reachable(&self, reachable: bool) {
        for machine in ["board", "office"] {
            self.world().reachable_at(machine, reachable);
        }
    }

    /// Note what either Home is sent from now on.
    fn listen(&self) {
        for machine in ["board", "office"] {
            self.world().listen_to(machine);
        }
        let _ = std::fs::remove_file(self.world().0.join("ssh-words"));
    }

    /// Nobody was dialled since [`Self::listen`], not even to say hello.
    fn nobody_was_called(&self, what: &dyn std::fmt::Debug) {
        let dialled = self.world().0.join("ssh-words").exists();
        assert!(!dialled, "{what:?}");
        for machine in ["board", "office"] {
            assert_eq!(self.world().words_to(machine), "", "{what:?}");
        }
    }

    /// `tsk` with `args` on a terminal of the laptop, in `directory`.
    fn on_a_terminal(&self, directory: &str, args: &[&str], more: &[(&str, &str)]) -> Session {
        on_a_terminal(self.world(), directory, args, more)
    }

    /// The scope of the task at `machine` that is called `title`.
    fn scope(&self, machine: &str, title: &str) -> TaskScope {
        let board = self.world().load(machine);
        let mut tasks = board.tasks().iter();
        let task = tasks.find(|task| task.title == title);
        task.unwrap_or_else(|| panic!("no {title} at {machine}"))
            .scope
            .clone()
    }
}

/// `tsk` with `args` on a terminal of the laptop in `world`, in `directory`.
pub(crate) fn on_a_terminal(
    world: &World,
    directory: &str,
    args: &[&str],
    more: &[(&str, &str)],
) -> Session {
    let there = world.0.join("laptop");
    let (home, state) = (there.join("home"), there.join("state"));
    std::fs::create_dir_all(&home).expect("home");
    let path = format!("{}:/usr/bin:/bin", world.0.join("bin").display());
    let mut envs: Vec<(&str, &OsStr)> = vec![
        ("HOME", home.as_os_str()),
        ("TSK_STATE_DIR", state.as_os_str()),
        ("PATH", path.as_ref()),
    ];
    envs.extend(more.iter().map(|(name, value)| (*name, OsStr::new(*value))));
    let root = scratch_root("routing");
    Session::spawn(root, directory.as_ref(), args, &envs, 30, 100)
}

pub(crate) fn quit(mut board: Session) {
    board.send(b"\x11");
    assert!(board.wait_exit(WAIT).success());
}

#[test]
fn naming_the_first_home_keeps_known_checkouts_and_asks_about_new_ones() {
    let one = Two::joined();
    let world = &one.homes.0;
    let first = world.repository("laptop", "first", None);
    let next = world.repository("laptop", "next", None);
    let add = |directory: &str, title: &str| {
        let args = ["add", "-t", title];
        world
            .ready("laptop", &args)
            .current_dir(directory)
            .stdin(Stdio::null())
            .output()
            .expect("run tsk")
    };
    let scope = |title: &str| {
        let state = world.load("board");
        let task = state.tasks().iter().find(|task| task.title == title);
        task.expect(title).scope.clone()
    };

    // An unnamed Home still takes the first task from any repository.
    said(&add(&first, "before naming"), &["add"]);
    assert_ne!(scope("before naming"), TaskScope::Global);
    one.ok(&["home", "name", "personal"]);
    said(&add(&first, "known"), &["add"]);
    assert_eq!(scope("known"), scope("before naming"));
    refused(&add(&next, "unknown"), "unknown-home");

    let mirror = one.slot("personal").join("mirror.json");
    let old = std::fs::read(&mirror).expect("a copy");
    let mut capture = on_a_terminal(world, &next, &["capture"], &[]);
    capture.read_until_shown(&["Which Home is this for?", "▸ personal"]);
    capture.send(b"\r");
    capture.output_until("cancel");
    capture.send(b"confirmed\x1b[13;2u");
    assert!(capture.wait_exit(WAIT).success());
    assert_ne!(scope("confirmed"), TaskScope::Global);

    // The live board knows this checkout even if the kept copy predates the capture.
    std::fs::write(mirror, old).expect("stale copy");
    let mut board = on_a_terminal(world, &next, &[], &[]);
    board.read_until_shown(&["confirmed"]);
    board.send(b"+");
    board.output_until("add to");
    board.send(b"live checkout\r");
    eventually("saved", || {
        one.titles("board").contains(&"live checkout".into())
    });
    quit(board);
    assert_eq!(scope("live checkout"), scope("confirmed"));
    one.no_store_here();
}

/// Each step of the order, first with neither Home in reach, by what `tsk join` left here alone.
#[test]
fn a_command_finds_its_home_with_and_without_a_network() {
    let routes = Routes::new();
    let outside = routes.outside();
    routes.two.ok(&["home", "default", "personal"]);
    routes.reachable(false);
    for round in ["offline", "online"] {
        let title = |what: &str| format!("{what} {round}");
        // A clone of what the office has.
        let listed = routes.ok(&routes.ledger, &["list"]);
        assert!(listed.contains("close the books"), "{round}: {listed}");
        routes.ok(&routes.ledger, &["add", "-t", &title("by origin")]);
        // Outside of repositories, the default one.
        assert!(routes.ok(&outside, &["list"]).contains("at home"));
        routes.ok(&outside, &["add", "-t", &title("by default")]);
        // A named one, and a named task, wherever that is said.
        routes.ok(
            &outside,
            &["add", "--home", "work", "-t", &title("by flag")],
        );
        let shown = routes.ok(&routes.canary, &["list", "work:T1"]);
        assert!(shown.contains("at work"), "{shown}");
        // One that nobody has goes to no Home, the default one included.
        let lost = routes.at(&routes.canary, &["add", "-t", "canary"]);
        assert!(refused(&lost, "unknown-home").contains("--home <name>"));
        if round == "offline" {
            assert_eq!(routes.two.titles("board"), ["at home"]);
            routes.reachable(true);
            let synced = routes.ok(&routes.canary, &["sync", "--all-homes"]);
            assert!(synced.contains("personal:\nsent 1 change "), "{synced}");
            assert!(synced.contains("work:\nsent 2 changes "), "{synced}");
        }
    }
    assert_eq!(
        routes.two.titles("board"),
        ["at home", "by default offline", "by default online"]
    );
    let ledger = routes.scope("office", "close the books");
    for round in ["offline", "online"] {
        let by_origin = routes.scope("office", &format!("by origin {round}"));
        assert_eq!(by_origin, ledger);
        let by_flag = routes.scope("office", &format!("by flag {round}"));
        assert_eq!(by_flag, TaskScope::Global);
    }

    // Named once, that Home has the repository, and the next command finds it there.
    let first = ["add", "--home", "personal", "-t", "first there"];
    routes.ok(&routes.canary, &first);
    routes.ok(&routes.canary, &["add", "-t", "second there"]);
    let there = routes.scope("board", "first there");
    assert_eq!(routes.scope("board", "second there"), there);
    assert_ne!(there, TaskScope::Global);
    routes.two.no_store_here();
}

/// A command that is refused was heard by nobody and left nothing.
#[test]
fn what_is_refused_reaches_no_home() {
    let routes = Routes::new();
    let outside = routes.outside();
    let plan = routes.world().0.join("plan.json");
    let steps = json!([
        { "title": "canary one", "after": ["personal:T1"] },
        { "title": "canary two", "after": ["work:T1"] },
    ]);
    std::fs::write(&plan, steps.to_string()).expect("plan");
    let plan = plan.to_str().expect("utf-8");
    let garden = routes.world().repository("laptop", "garden", None);
    let garden = garden.as_str();
    let mine = ["project", "add", "Garden", garden, "--home", "personal"];
    routes.ok(&outside, &mine);
    let before = tree(&routes.two.state());
    routes.listen();
    let is_refused = |directory: &str, args: &[&str], code: &str| {
        refused(&routes.at(directory, args), code);
        routes.nobody_was_called(&args);
    };
    let (ledger, canary) = (routes.ledger.as_str(), routes.canary.as_str());
    is_refused(canary, &["add", "-t", "canary"], "unknown-home");
    is_refused(canary, &["list"], "unknown-home");
    is_refused(&outside, &["add", "-t", "canary"], "home-required");
    is_refused(
        ledger,
        &["status", "work:T1", "done", "--home", "personal"],
        "home-mismatch",
    );
    is_refused(ledger, &["list", "wrok:T1"], "unknown-home");
    let other = "other-home";
    is_refused(ledger, &["archive", "personal:T1", "work:T1"], other);
    let mixed = ["personal:T1", "work:T1"];
    is_refused(
        ledger,
        &[&["status"], &mixed[..], &["done"]].concat(),
        other,
    );
    is_refused(
        ledger,
        &[&["edit"], &mixed[..], &["--unassign"]].concat(),
        other,
    );
    // Where it is run is no path that a person typed, whichever claim the other Home has to it.
    for args in [&["project", "add", "X"][..], &["project", "link", "ledger"]] {
        is_refused(ledger, &[args, &["--home", "personal"]].concat(), other);
        is_refused(garden, &[args, &["--home", "work"]].concat(), other);
    }
    let after = ["--after", "work:T1"];
    let added = [&["add", "-t", "canary", "--home", "personal"], &after[..]].concat();
    is_refused(ledger, &added, other);
    is_refused(ledger, &["add", "--file", plan, "--home", "work"], other);
    for args in [
        &["approve", "T1"][..],
        &["approve", "--key"],
        &["sync", "resolve", "1", "--drop"],
    ] {
        is_refused(ledger, args, "home-required");
    }
    is_refused(&outside, &["sync"], "home-required");
    let pinned = |args: &[&str]| {
        let mut command = routes.world().ready("laptop", args);
        command.current_dir(ledger).env("TSK_HOME", "personal");
        refused(&command.output().expect("run tsk"), "home-pinned");
        routes.nobody_was_called(&args);
    };
    pinned(&["list", "--home", "work"]);
    pinned(&["status", "work:T1", "done"]);
    pinned(&["list", "--all-homes"]);
    // A quick capture has nobody to ask here.
    let capture = routes.at(canary, &["capture"]);
    assert_eq!(capture.status.code(), Some(1));
    assert!(text(&capture.stderr).contains("no Home here has"));
    routes.nobody_was_called(&"capture");

    assert_eq!(tree(&routes.two.state()), before);
    // They are heard when they are called.
    routes.ok(ledger, &["list"]);
    assert_ne!(routes.world().words_to("office"), "");
    assert_eq!(routes.world().words_to("board"), "");
}

/// A Home that is named for something else is not told where that was said.
#[test]
fn a_home_hears_of_no_directory_of_another_one() {
    let routes = Routes::new();
    routes.listen();
    let ledger = routes.ledger.as_str();
    let desk = ["add", "--home", "personal", "-t", "buy milk"];
    let added = routes.at(ledger, &desk);
    said(&added, &desk);
    let beside = text(&added.stderr);
    assert!(
        beside.contains(ledger) && beside.contains("a project of work"),
        "{beside}"
    );
    assert_eq!(routes.scope("board", "buy milk"), TaskScope::Global);
    // Said outright, it is refused.
    let there = ["add", "--home", "personal", "-t", "lost", "-p", ledger];
    refused(&routes.at(&routes.outside(), &there), "other-home");
    // The board does the same, opened there for the Home that does not have it.
    let mut board = routes.on_a_terminal(ledger, &[], &[("TSK_HOME", "personal")]);
    board.output_until("a project of work");
    board.send(b"+");
    board.output_until("add to");
    board.send(b"call the plumber\r");
    let saved = |title: &str| routes.two.titles("board").contains(&title.to_string());
    eventually("saved", || saved("call the plumber"));
    board.send(b"\x11");
    assert!(board.wait_exit(WAIT).success());
    let mut capture = routes.on_a_terminal(ledger, &["capture", "--home", "personal"], &[]);
    capture.output_until("cancel");
    capture.send(b"feed the cat\x1b[13;2u");
    assert!(capture.wait_exit(WAIT).success());
    assert!(saved("feed the cat"));
    // A popup is told where the pane is, and is started elsewhere.
    let outside = routes.outside();
    let pane = json!({ "focused_pane_cwd": ledger }).to_string();
    let pane = [("HERDR_PLUGIN_CONTEXT_JSON", &*pane)];
    let popup = ["capture", "--home", "personal"];
    let mut capture = routes.on_a_terminal(&outside, &popup, &pane);
    capture.output_until("cancel");
    capture.send(b"walk the dog\x1b[13;2u");
    assert!(capture.wait_exit(WAIT).success());
    assert!(saved("walk the dog"));
    // Every Home is asked its own.
    routes.ok(ledger, &["list", "--all-homes"]);
    routes.ok(ledger, &["sync", "--all-homes"]);

    let heard = routes.world().words_to("board");
    assert!(heard.contains("buy milk") && heard.contains("feed the cat"));
    for word in [ledger, "ledger", "acme"] {
        assert!(!heard.contains(word), "{word}: {heard}");
    }
    let heard = routes.world().words_to("office");
    assert!(heard.contains("\"method\"") && !heard.contains(HERE));
    assert!(!heard.contains(ledger), "{heard}");

    // The words would be there: a Home that is told of a repository hears just these.
    let canary = routes.canary.as_str();
    routes.ok(canary, &["add", "--home", "work", "-t", "for the office"]);
    let heard = routes.world().words_to("office");
    assert!(
        heard.contains(canary) && heard.contains("acme/canary"),
        "{heard}"
    );
    assert!(!routes.world().words_to("board").contains("canary"));
}

#[test]
fn every_home_is_listed_and_synced_and_each_failure_is_said() {
    let routes = Routes::new();
    let canary = routes.canary.as_str();
    let listed = routes.ok(canary, &["list", "--all-homes"]);
    for line in ["personal:T1", "work:T1", "work:T2", "close the books"] {
        assert!(listed.contains(line), "{line}: {listed}");
    }
    let listed = routes.json(canary, &["list", "--all-homes"]);
    let homes = listed.as_array().expect("one for each Home");
    assert_eq!(homes.len(), 2, "{listed}");
    assert_eq!(
        (&homes[0]["home"], &homes[1]["home"]),
        (&json!("personal"), &json!("work"))
    );
    assert_eq!(homes[0]["result"][0]["title"], "at home", "{listed}");
    assert_eq!(homes[1]["result"].as_array().map(Vec::len), Some(2));

    // Something waits for each of them, and one is not to be reached.
    routes.reachable(false);
    routes.ok(canary, &["edit", "personal:T1", "-t", "mine"]);
    routes.ok(canary, &["edit", "work:T1", "-t", "filed here"]);
    let waits = routes.json(canary, &["sync", "status", "--all-homes"]);
    let waiting = waits.as_array().expect("Homes").iter().map(|home| {
        let waiting = home["result"]["waiting"].as_array().expect("changes");
        let titles = waiting.iter().map(|it| &it["tasks"][0]["mine"]["title"]);
        (home["home"].clone(), titles.cloned().collect::<Vec<_>>())
    });
    let waiting: Vec<_> = waiting.collect();
    let mine = |home: &str, title: &str| (json!(home), vec![json!(title)]);
    assert_eq!(
        waiting,
        [mine("personal", "mine"), mine("work", "filed here")]
    );
    routes.world().reachable_at("office", true);
    let synced = routes.at(canary, &["sync", "--all-homes", "--json"]);
    assert_eq!(synced.status.code(), Some(1));
    let answers: Value = serde_json::from_slice(&synced.stdout).expect("JSON");
    assert_eq!(answers[1]["result"]["sent"], 1, "{answers}");
    assert_eq!(answers[0]["result"]["sent"], 0, "{answers}");
    assert_eq!(routes.two.titles("office")[0], "filed here");
    assert_eq!(routes.two.titles("board")[0], "at home");
    let synced = routes.at(canary, &["sync", "--all-homes"]);
    assert_eq!(synced.status.code(), Some(1));
    let beside = text(&synced.stderr);
    assert!(
        beside.contains("tsk sync: personal: home-unreachable: "),
        "{beside}"
    );

    // What was changed on both sides is settled at the Home that is named.
    routes.world().ok(&["edit", "T1", "-t", "changed at Home"]);
    routes.world().reachable_at("board", true);
    let stuck = routes.at(canary, &["sync", "--home", "personal"]);
    assert_eq!(stuck.status.code(), Some(1));
    let settle = ["sync", "resolve", "1", "--keep-mine"];
    refused(&routes.at(canary, &settle), "home-required");
    routes.ok(canary, &[&settle[..], &["--home", "personal"]].concat());
    assert_eq!(routes.two.titles("board")[0], "mine");

    // A Home that lets this machine in no more is no empty board.
    routes.world().ok(&["serve", "revoke", "laptop"]);
    let listed = routes.at(canary, &["list", "--all-homes", "--json"]);
    assert_eq!(listed.status.code(), Some(1));
    let answers: Value = serde_json::from_slice(&listed.stdout).expect("JSON");
    assert_eq!(answers[0]["error"]["code"], "revoked", "{answers}");
    assert!(answers[0].get("result").is_none(), "{answers}");
    assert_eq!(answers[1]["result"].as_array().map(Vec::len), Some(2));
}

#[test]
fn capture_warns_before_sharing_a_repository_when_the_copy_is_missing() {
    let routes = Routes::new();
    let mirror = routes.two.slot("personal").join("mirror.json");
    std::fs::remove_file(mirror).expect("remove the copy");
    routes.listen();
    let check = |directory: &str, warns: bool| {
        let mut capture = routes.on_a_terminal(directory, &["capture"], &[]);
        capture.read_until_shown(&["has no copy of its board here yet", "Esc discards"]);
        let warning = "The one you choose hears of this directory once you save.";
        assert_eq!(capture.shows(warning), warns, "{directory}");
        capture.send(b"\x1b");
        assert!(capture.wait_exit(WAIT).success());
        routes.nobody_was_called(&"discarded");
    };
    check(&routes.outside(), false);
    routes.two.ok(&["home", "forget", "work"]);
    check(&routes.canary, true);
}

#[test]
fn a_quick_capture_goes_where_its_directory_belongs_or_asks() {
    let routes = Routes::new();
    let (ledger, canary) = (routes.ledger.as_str(), routes.canary.as_str());
    routes.listen();
    // Discarded, no Home has heard of it.
    let mut asks = routes.on_a_terminal(canary, &["capture"], &[]);
    let shown = asks.output_until("Esc discards");
    for word in [
        "Which Home is this for?",
        "/code/canary",
        "personal",
        "work",
    ] {
        assert!(shown.contains(word), "{word}: {shown}");
    }
    asks.send(b"\x1b");
    assert!(asks.wait_exit(WAIT).success());
    routes.nobody_was_called(&"discarded");

    let mut asks = routes.on_a_terminal(canary, &["capture"], &[]);
    asks.output_until("Esc discards");
    asks.send(b"\x1b[B\r");
    asks.output_until("cancel");
    asks.send(b"captured there\x1b[13;2u");
    assert!(asks.wait_exit(WAIT).success());
    assert_ne!(routes.scope("office", "captured there"), TaskScope::Global);
    assert_eq!(routes.world().words_to("board"), "");

    // In a clone of what one of them has, nobody is asked. It has the last one as well by now.
    for (directory, title) in [(ledger, "the ledger"), (canary, "the canary")] {
        let mut capture = routes.on_a_terminal(directory, &["capture"], &[]);
        let shown = capture.output_until("cancel");
        assert!(!shown.contains("Which Home"), "{shown}");
        capture.send(format!("{title}\x1b[13;2u").as_bytes());
        assert!(capture.wait_exit(WAIT).success());
    }
    let pane = json!({ "focused_pane_cwd": ledger }).to_string();
    let pane = [("HERDR_PLUGIN_CONTEXT_JSON", &*pane)];
    let mut popup = routes.on_a_terminal(&routes.outside(), &["capture"], &pane);
    popup.output_until("cancel");
    popup.send(b"the popup\x1b[13;2u");
    assert!(popup.wait_exit(WAIT).success());
    let at_office = |title: &str| routes.scope("office", title);
    assert_eq!(at_office("the popup"), at_office("close the books"));
    assert_eq!(at_office("the ledger"), at_office("close the books"));
    assert_eq!(at_office("the canary"), at_office("captured there"));
    assert_eq!(routes.two.titles("board"), ["at home"]);
    routes.two.no_store_here();
}

/// Both have a change #1 that is stopped. One choice is for one of them.
#[test]
fn a_conflict_is_settled_for_the_home_that_is_named_and_for_no_other() {
    let routes = Routes::new();
    let outside = routes.outside();
    let world = routes.world();
    routes.reachable(false);
    routes.ok(&outside, &["edit", "personal:T1", "-t", "mine"]);
    routes.ok(&outside, &["edit", "work:T1", "-t", "filed here"]);
    for machine in ["board", "office"] {
        let edit = ["edit", "T1", "-t", "changed there"];
        said(
            &world.ready(machine, &edit).output().expect("run tsk"),
            &edit,
        );
    }
    routes.reachable(true);
    let stuck = routes.at(&outside, &["sync", "--all-homes"]);
    assert_eq!(stuck.status.code(), Some(1));
    let states = || {
        let status = routes.json(&outside, &["sync", "status", "--all-homes"]);
        [0, 1].map(|home| status[home]["result"]["waiting"][0]["state"].clone())
    };
    assert_eq!(states(), [json!("conflict"), json!("conflict")]);

    let before = tree(&routes.two.state());
    routes.listen();
    let all = routes.at(&outside, &["sync", "resolve", "1", "--drop", "--all-homes"]);
    assert_eq!(all.status.code(), Some(2), "{}", text(&all.stderr));
    refused(
        &routes.at(&outside, &["sync", "resolve", "1", "--drop"]),
        "home-required",
    );
    routes.nobody_was_called(&"resolve");
    assert_eq!(tree(&routes.two.state()), before);

    let work = ["sync", "resolve", "1", "--drop", "--home", "work"];
    routes.ok(&outside, &work);
    assert_eq!(states(), [json!("conflict"), Value::Null]);
    assert_eq!(world.words_to("board"), "");
}

/// It sends what waits for the Home of this repository, and not for the default one.
#[test]
fn a_plain_sync_is_for_the_home_of_its_directory() {
    let routes = Routes::new();
    routes.two.ok(&["home", "default", "personal"]);
    routes.reachable(false);
    routes.ok(&routes.ledger, &["add", "-t", "made on a train"]);
    routes.ok(&routes.outside(), &["add", "-t", "waits on"]);
    routes.reachable(true);
    routes.ok(&routes.ledger, &["sync"]);
    let office = routes.two.titles("office");
    assert!(
        office.contains(&"made on a train".to_string()),
        "{office:?}"
    );
    assert_eq!(routes.two.titles("board"), ["at home"]);
}

/// A path that begins where the command is run is the same directory as a whole one.
#[test]
fn a_directory_nearby_is_looked_up_like_any_other() {
    let routes = Routes::new();
    let outside = routes.outside();
    routes.two.ok(&["home", "default", "personal"]);
    let add = |path: &str| {
        let args = ["add", "-t", "canary", "-p", path];
        routes.at(&outside, &args)
    };
    routes.listen();
    for unknown in ["../code/canary", "./../code/canary/", "../code/gone"] {
        refused(&add(unknown), "unknown-home");
        routes.nobody_was_called(&unknown);
    }
    said(&add("../code/ledger-clone"), &["add"]);
    let ledger = routes.scope("office", "close the books");
    assert_eq!(routes.scope("office", "canary"), ledger);
    assert_eq!(routes.world().words_to("board"), "");
}

/// What lies about where a command is run makes no directory of a name. tsk gives no project a title
/// with a `/`, and one that is in the file all the same is found.
#[test]
fn a_title_with_a_slash_is_no_directory() {
    let routes = Routes::new();
    let outside = routes.outside();
    routes.world().change("board", |state| {
        state.add_neutral_project("CI|CD").expect("a project");
    });
    let store = routes.world().state("board").join("tsk.json");
    let titled = std::fs::read_to_string(&store).expect("a store");
    std::fs::write(&store, titled.replace("CI|CD", "CI/CD")).expect("write");
    routes.two.ok(&["list", "--desk", "--home", "personal"]);
    let beside = std::path::Path::new(&outside).join("CI/CD");
    std::fs::create_dir_all(&beside).expect("directory");
    let beside = beside.to_str().expect("utf-8");
    let given = ["project", "add", "Pipes", beside, "--home", "work"];
    routes.ok(&outside, &given);
    routes.listen();
    routes.ok(&outside, &["add", "-t", "by title", "-p", "CI/CD"]);
    assert_eq!(routes.world().words_to("office"), "");
    assert_ne!(routes.scope("board", "by title"), TaskScope::Global);
    let heard = routes.world().words_to("board");
    routes.ok(&outside, &["add", "-t", "by path", "-p", "./CI/CD"]);
    assert_eq!(routes.world().words_to("board"), heard);
    assert_ne!(routes.scope("office", "by path"), TaskScope::Global);
    // Nor is it one where no project is called that.
    std::fs::create_dir_all(format!("{outside}/sub/dir")).expect("directory");
    let bare = ["add", "-t", "x", "-p", "sub/dir"];
    refused(&routes.at(&outside, &bare), "unknown-home");
}

/// The copy of `work` here is older than its checkout, and `personal` has a project with the same
/// origin. Once `work` says itself that it has this one, it is no secret to it.
#[test]
fn a_home_that_got_the_checkout_since_has_it_through_every_door() {
    let routes = Routes::new();
    let canary = routes.canary.as_str();
    let there = routes.world().repository("board", "canary", Some(NOBODYS));
    routes.world().change("board", |state| {
        add(state, "a clone of it", project(&there));
    });
    routes.ok(canary, &["list", "--desk", "--home", "personal"]);
    routes.ok(canary, &["list", "--desk", "--home", "work"]);
    let mirror = routes.two.slot("work").join("mirror.json");
    let old = std::fs::read(&mirror).expect("a copy");
    let given = ["project", "add", "Canary", canary, "--home", "work"];
    routes.ok(canary, &given);
    let stale = || std::fs::write(&mirror, &old).expect("write");

    stale();
    routes.ok(canary, &["add", "--home", "work", "-t", "by command"]);
    let by_command = routes.scope("office", "by command");
    assert_ne!(by_command, TaskScope::Global);

    stale();
    let mut capture = routes.on_a_terminal(canary, &["capture", "--home", "work"], &[]);
    capture.output_until("cancel");
    capture.send(b"by capture\x1b[13;2u");
    assert!(capture.wait_exit(WAIT).success());
    assert_eq!(routes.scope("office", "by capture"), by_command);

    stale();
    let mut board = routes.on_a_terminal(canary, &[], &[("TSK_HOME", "work")]);
    board.output_until("Canary");
    board.send(b"+");
    board.output_until("add to");
    board.send(b"by board\r");
    let saved = || {
        routes
            .two
            .titles("office")
            .contains(&"by board".to_string())
    };
    eventually("saved", saved);
    board.send(b"\x11");
    assert!(board.wait_exit(WAIT).success());
    assert_eq!(routes.scope("office", "by board"), by_command);

    // While nobody says so, it is told nothing.
    stale();
    routes.reachable(false);
    let added = routes.at(canary, &["add", "--home", "work", "-t", "offline"]);
    assert!(
        text(&added.stderr).contains("work is not told of it"),
        "{added:?}"
    );
}

/// While somebody looks at the names, one of them became another Home's.
#[test]
fn a_quick_capture_opens_the_home_that_was_shown() {
    let routes = Routes::new();
    let mut asks = routes.on_a_terminal(&routes.canary, &["capture"], &[]);
    asks.output_until("Esc discards");
    for (from, to) in [("work", "acme"), ("personal", "work")] {
        routes.two.ok(&["home", "rename", from, to]);
    }
    routes.listen();
    asks.send(b"\x1b[B\r");
    let shown = asks.rest();
    assert!(shown.contains("were changed meanwhile"), "{shown}");
    assert!(!asks.wait_exit(WAIT).success());
    routes.nobody_was_called(&"capture");
}

/// The board of every Home in one terminal, by the real binary: which one shows first, how to get to
/// the others, and that a directory of one stays with it.
#[test]
fn one_terminal_has_the_board_of_every_home() {
    let routes = Routes::new();
    let (ledger, outside) = (routes.ledger.as_str(), routes.outside());
    routes.listen();
    let mut board = routes.on_a_terminal(ledger, &[], &[]);
    let shown = board.output_until("close the books");
    assert!(shown.contains(" work \u{25be}"), "{shown}");
    board.send(b"H");
    board.output_until("personal \u{b7} online");
    board.send(b"personal\r");
    board.output_until("at home");
    board.send(b"+");
    board.output_until("add to desk");
    board.send(b"buy milk\r");
    eventually("saved", || {
        routes.two.titles("board").contains(&"buy milk".to_string())
    });
    // A line that is not saved holds the end and the switch.
    board.send(b"+");
    board.output_until("add to desk");
    board.send(b"half a line");
    board.output_until("half a line");
    board.send(b"\x11");
    board.send(b"\x1b");
    board.output_until(": commands");
    board.send(b":switch home\r");
    board.output_until("work \u{b7} online");
    board.send(b"work\r");
    board.output_until("close the books");
    board.send(b"\x11");
    assert!(board.wait_exit(WAIT).success());
    assert!(!routes
        .two
        .titles("board")
        .contains(&"half a line".to_string()));
    let heard = routes.world().words_to("board");
    assert!(
        heard.contains("buy milk") && !heard.contains("ledger"),
        "{heard}"
    );

    // One of them is gone, and there is no copy of it: the other one is as it was.
    let slot = routes.two.slot("personal");
    std::fs::remove_file(slot.join("mirror.json")).expect("a copy");
    routes.world().reachable_at("board", false);
    let mut board = routes.on_a_terminal(&outside, &["--home", "personal"], &[]);
    board.output_until("no board to show here");
    board.send(b"Hwork\r");
    board.output_until("at work");
    board.send(b"\x11");
    assert!(board.wait_exit(WAIT).success());
    routes.world().reachable_at("board", true);

    // `TSK_HOME` is a fence here too: that board is alone, and says nothing of another one.
    let pinned = [("TSK_HOME", "work")];
    let mut board = routes.on_a_terminal(&outside, &[], &pinned);
    let shown = board.output_until("at work");
    assert!(!shown.contains("work \u{25be}"), "{shown}");
    board.send(b"H?");
    board.output_until("help");
    board.send(b"switch home");
    board.output_until("no shortcuts match");
    board.send(b"\x11");
    assert!(board.wait_exit(WAIT).success());
    for args in [&["--home", "personal"][..], &["--home=all"]] {
        let mut command = routes.world().ready("laptop", args);
        command.current_dir(&outside).env("TSK_HOME", "work");
        let refused = command.stdin(Stdio::null()).output().expect("run tsk");
        assert_eq!(refused.status.code(), Some(1), "{args:?}");
        assert!(
            text(&refused.stderr).contains("TSK_HOME is work"),
            "{refused:?}"
        );
    }
    let wrong = routes.at(&outside, &["--home", "wrok"]);
    assert!(text(&wrong.stderr).contains("no Home here is called wrok"));
    let before_a_command = routes.at(&outside, &["--home", "work", "list"]);
    assert_eq!(before_a_command.status.code(), Some(2));
    assert!(text(&before_a_command.stderr).contains("tsk list --home work"));
    routes.two.no_store_here();
}

/// A board of this machine is no Home, and has no name that one could be meant by.
#[test]
fn a_machine_that_joined_none_takes_no_home() {
    let two = Two::new();
    two.ok(&["add", "-t", "mine", "--desk"]);
    let before = tree(&two.state());
    for args in [
        &["list", "--home", "work"][..],
        &["add", "-t", "lost", "--home", "work"],
        &["status", "work:T1", "done"],
        &["edit", "T1", "--after", "work:T1"],
        &["approve", "work:T1"],
    ] {
        two.refused(args, "unknown-home");
    }
    two.refused(&["list", "--all-homes"], "not-joined");
    assert_eq!(tree(&two.state()), before);
}

/// `work` was named for a repository that nobody had, and is told of it with the first task there. By
/// then `personal` has it, by another terminal.
#[test]
fn an_open_board_does_not_tell_of_a_repository_that_another_home_got_meanwhile() {
    let routes = Routes::new();
    let canary = routes.canary.as_str();
    routes.listen();
    let mut board = routes.on_a_terminal(canary, &["--home", "work"], &[]);
    board.output_until("canary");
    routes.ok(canary, &["add", "--home", "personal", "-t", "first there"]);
    board.send(b"+");
    board.output_until("add to");
    board.send(b"lost\r");
    // The reason begins with the directory, which is longer than the row.
    board.output_until("save failed: ");
    board.send(b"c");
    board.output_until("add to canary");
    board.send(b"\x1b");
    board.output_until(": commands");
    quit(board);
    let heard = routes.world().words_to("office");
    assert!(heard.contains("\"method\""), "it is on the line");
    for word in [canary, "acme/canary", "lost"] {
        assert!(!heard.contains(word), "{word}: {heard}");
    }
    assert!(!routes.two.titles("office").contains(&"lost".to_string()));
    assert!(routes.world().words_to("board").contains(canary));
}

/// What is selected in a pane of one Home is a title for that one alone. A person who says for which
/// Home a quick capture is, or who has only one, gets it there.
#[test]
fn a_selection_is_offered_only_where_the_pane_belongs() {
    let routes = Routes::new();
    let ledger = routes.ledger.as_str();
    let pane = json!({ "focused_pane_cwd": ledger, "selected_text": "canary audit" }).to_string();
    let pane = ("HERDR_PLUGIN_CONTEXT_JSON", &*pane);
    routes.listen();
    let mut board = routes.on_a_terminal(ledger, &[], &[pane]);
    board.output_until("close the books");
    board.send(b"+");
    board.output_until("canary audit");
    board.send(b"\x1b");
    board.output_until(": commands");
    board.send(b"Hpersonal\r");
    board.output_until("at home");
    board.send(b"+");
    let line = board.output_until("add to desk");
    assert!(!line.contains("canary"), "{line}");
    board.send(b"buy milk\r");
    let saved = |title: &str| routes.two.titles("board").contains(&title.to_string());
    eventually("saved", || saved("buy milk"));
    quit(board);
    // Nor on that board alone, where the directory is the other one's.
    let alone = [pane, ("TSK_HOME", "personal")];
    let mut board = routes.on_a_terminal(ledger, &[], &alone);
    board.output_until("a project of work");
    board.send(b"+");
    board.output_until("add to");
    board.send(b"feed the cat\r");
    eventually("saved", || saved("feed the cat"));
    quit(board);
    assert!(!routes.world().words_to("board").contains("canary"));

    // On the list of all it is for the Home that has the directory too, and in a repository of nobody
    // for none, also not for the one that a person then says.
    let mut all = routes.on_a_terminal(ledger, &["--home", "all"], &[pane]);
    all.read_until_shown(&["all \u{25be}", "all desks"]);
    all.send(b"+");
    all.output_until("canary audit");
    all.send(b"\x1b");
    all.output_until(": commands");
    quit(all);
    let canary = routes.canary.as_str();
    let there = json!({ "focused_pane_cwd": canary, "selected_text": "canary audit" }).to_string();
    let there = [("HERDR_PLUGIN_CONTEXT_JSON", &*there)];
    let mut all = routes.on_a_terminal(canary, &[], &there);
    all.read_until_shown(&["all \u{25be}", "all desks"]);
    all.send(b"+");
    all.output_until("add to");
    all.send(b"personal\r");
    let line = all.output_until("personal \u{b7} desk");
    assert!(!line.contains("canary"), "{line}");
    all.send(b"water it\r");
    all.read_until("saved", || saved("water it"));
    quit(all);
    assert!(!routes.world().words_to("board").contains("canary"));

    let capture = ["capture", "--home", "personal"];
    let mut capture = routes.on_a_terminal(ledger, &capture, &[pane]);
    capture.output_until("canary audit");
    capture.send(b"\x1b");
    assert!(capture.wait_exit(WAIT).success());

    let one = Two::joined();
    let world = &one.homes.0;
    let garden = world.repository("laptop", "garden", None);
    let mut board = on_a_terminal(world, &garden, &[], &[pane]);
    board.output_until("add task");
    board.send(b"+");
    board.output_until("canary audit");
    board.send(b"\x1b");
    board.output_until(": commands");
    quit(board);
}

/// Its file here cannot be read, and its copy could be. The other Home is as it was.
#[test]
fn a_home_whose_file_is_damaged_shows_why_and_nothing_of_its_copy() {
    let routes = Routes::new();
    let outside = routes.outside();
    let slot = routes.two.slot("personal");
    assert!(std::fs::read_to_string(slot.join("mirror.json"))
        .expect("a copy")
        .contains("at home"));
    std::fs::write(slot.join("home.json"), "{ \"version\": 1, ").expect("damage");
    let mut board = routes.on_a_terminal(&outside, &["--home", "personal"], &[]);
    let mut shown = board.output_until("no board to show here");
    board.send(b"H");
    shown.push_str(&board.output_until("personal \u{b7} closed"));
    board.send(b"work\r");
    shown.push_str(&board.output_until("at work"));
    assert!(shown.contains("home.json is malformed"), "{shown}");
    assert!(!shown.contains("at home"), "{shown}");
    board.send(b"+");
    board.output_until("add to desk");
    board.send(b"still here\r");
    eventually("saved", || {
        let titles = routes.two.titles("office");
        titles.contains(&"still here".to_string())
    });
    quit(board);
    assert_eq!(routes.two.titles("board"), ["at home"]);
}

/// Every Home is one, or none: that board opens as it always does. `TSK_HOME` is a fence for one too.
#[test]
fn all_homes_of_a_machine_with_one_or_none_are_that_board() {
    let none = Two::new();
    none.ok(&["add", "-t", "mine", "--desk"]);
    let world = &none.homes.0;
    let outside = world.0.join("laptop/home");
    let outside = outside.to_str().expect("utf-8");
    let mut board = on_a_terminal(world, outside, &["--home", "all"], &[]);
    board.output_until("mine");
    quit(board);

    let one = Two::joined();
    let world = &one.homes.0;
    let outside = world.0.join("laptop/home");
    let outside = outside.to_str().expect("utf-8");
    let shows = |args: &[&str]| {
        let mut board = on_a_terminal(world, outside, args, &[]);
        let shown = board.output_until("at home");
        assert!(!shown.contains('\u{25be}') || !shown.contains("personal"));
        quit(board);
    };
    shows(&["--home", "all"]);
    one.ok(&["home", "name", "work"]);
    shows(&["--home=all"]);
    for (pin, told) in [
        ("work", "TSK_HOME is work"),
        ("wo\u{1b}]0;rk", "TSK_HOME is wo"),
    ] {
        let mut command = world.ready("laptop", &["--home", "all"]);
        command.current_dir(outside).env("TSK_HOME", pin);
        let refused = command.stdin(Stdio::null()).output().expect("run tsk");
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        let said = text(&refused.stderr);
        assert!(said.contains(told) && !said.contains('\u{1b}'), "{said:?}");
    }
    one.no_store_here();
}

/// The boards of both Homes in one list, on a terminal. Both have a `T1`: what is done to one is done to
/// that one, and is taken back there. A Home that lets this machine in no more is off the list at once.
#[test]
fn the_list_of_all_homes_works_on_a_terminal() {
    let routes = Routes::new();
    let outside = routes.outside();
    let status = |machine: &str| {
        let board = routes.world().load(machine);
        board.task_by_number(1).expect("T1").status
    };
    let (open, started) = (HumanStatus::Open, HumanStatus::Started);
    assert_eq!([status("board"), status("office")], [open, open]);

    let mut all = routes.on_a_terminal(&outside, &[], &[]);
    // It counts the Homes until all are there.
    all.read_until_shown(&["all ▾", "all desks", "at home", "at work"]);
    let find = |all: &mut Session, title: &str| all.send(format!("/{title}\r").as_bytes());
    find(&mut all, "at work");
    all.send(b"\x13");
    all.read_until("started at work", || status("office") == started);
    all.send(b"\x1b");
    all.output_until("at home");
    find(&mut all, "at home");
    all.send(b"\x13");
    all.read_until("started at home", || status("board") == started);
    all.send(b"\x1b");
    all.output_until("at work");
    // The last one goes first, wherever the cursor is.
    find(&mut all, "at work");
    all.send(b"\x15");
    all.output_until("personal · undone");
    all.read_until("taken back", || status("board") == open);
    assert_eq!(status("office"), started);
    all.send(b"\x15");
    all.output_until("work · undone");
    all.read_until("taken back", || status("office") == open);
    all.send(b"\x1b");
    all.output_until("at home");

    routes.world().ok(&["serve", "revoke", "laptop"]);
    all.read_until_shown(&["all (1/2) ▾", "personal closed", "at work"]);
    quit(all);

    // In a directory of one Home it is that one's board, and the list where it is asked for.
    let mut one = routes.on_a_terminal(&routes.ledger, &[], &[]);
    let shown = one.output_until(": commands");
    assert!(shown.contains("work ▾"), "{shown}");
    assert!(!shown.contains("all desks"), "{shown}");
    quit(one);
    let mut all = routes.on_a_terminal(&routes.ledger, &["--home", "all"], &[]);
    all.output_until("all (1/2) ▾");
    quit(all);
    // A machine that is kept to one Home has no list of all.
    let mut command = routes.world().ready("laptop", &["--home", "all"]);
    command.current_dir(&outside).env("TSK_HOME", "work");
    let pinned = command.stdin(Stdio::null()).output().expect("run tsk");
    assert!(!pinned.status.success());
    assert!(text(&pinned.stderr).contains("TSK_HOME is work"));
    routes.two.no_store_here();
}
