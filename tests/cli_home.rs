//! The board verbs on a machine that joined a Home, end to end: the real binary there, and the real
//! `tsk serve --stdio` behind a stand-in `ssh`. What counts is what Home's own `tsk.json` says.

use std::io::Write;
use std::path::Path;
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use tsk_tui::domain::{DomainState, HumanStatus, Task, TaskScope};

use crate::cli_serve::Homes;
use crate::machines::{add, eventually, project, refused, said, text, WAIT};
use crate::pty::{scratch_root, Session};

/// What the clone on the laptop is a clone of, and how Home's own clone spells it.
const HERE: &str = "https://github.com/acme/app.git";
const AT_HOME: &str = "git@github.com:acme/app.git";

/// A Home with the project `atlas`, and a laptop at work in a linked worktree of its clone.
struct Joined {
    homes: Homes,
    /// The project's key at Home, a directory there.
    atlas: String,
    clone: String,
    worktree: String,
}

impl Joined {
    fn new(role: &str) -> Self {
        let homes = Homes::new();
        let atlas = homes.0.repository("board", "app", Some(AT_HOME));
        homes.0.change("board", |state| {
            add(state, "first", project(&atlas));
            add(state, "on the desk", TaskScope::Global);
            state.set_project_title(&atlas, "atlas").expect("title");
        });
        homes.paired(role);
        // An agent's worktrees are often in a hidden directory.
        let clone = homes.0.repository("laptop", "app-clone", Some(HERE));
        let worktree = homes.0 .0.join("laptop/home/.worktrees/t1");
        let worktree = worktree.to_str().expect("utf-8").to_string();
        let add = ["worktree", "add", "-q", "-b", "t1", &worktree];
        homes.0.git("laptop", &clone, &add);
        Self {
            homes,
            atlas,
            clone,
            worktree,
        }
    }

    fn at(&self, directory: &str, args: &[&str]) -> Output {
        let mut command = self.homes.0.ready("laptop", args);
        command.current_dir(directory).output().expect("run tsk")
    }

    /// Run in the worktree, which must succeed, and give back stdout.
    fn ok(&self, args: &[&str]) -> String {
        said(&self.at(&self.worktree, args), args)
    }

    fn json(&self, args: &[&str]) -> Value {
        let args = [args, &["--json"]].concat();
        serde_json::from_str(&self.ok(&args)).expect("one JSON value")
    }

    fn refused(&self, args: &[&str], code: &str) -> String {
        refused(&self.at(&self.worktree, args), code)
    }

    fn home(&self) -> DomainState {
        self.homes.0.load("board")
    }

    fn task(&self, number: u64) -> Task {
        let home = self.home();
        let task = home.tasks().iter().find(|task| task.number == Some(number));
        Task::clone(task.unwrap_or_else(|| panic!("no T{number}")))
    }

    fn checkouts(&self) -> Vec<(String, String)> {
        let home = self.home();
        let noted = home.projects().iter().flat_map(|(key, record)| {
            let there = record.checkouts.iter();
            there.flat_map(move |(_, there)| {
                let paths = there.iter().map(|checkout| checkout.path.clone());
                paths.map(move |path| (key.clone(), path))
            })
        });
        noted.collect()
    }

    /// No store is kept on the laptop, and nothing else but what it needs without its Home.
    fn no_store_here(&self) {
        let state = self.homes.0.state("laptop");
        let files = std::fs::read_dir(state).expect("state");
        let mut files: Vec<_> = files
            .map(|file| {
                file.expect("file")
                    .file_name()
                    .into_string()
                    .expect("utf-8")
            })
            .filter(|name| !name.ends_with(".lock"))
            .collect();
        assert!(files.contains(&"home.json".to_string()), "{files:?}");
        files.retain(|name| {
            !["home.json", "mirror.json", "outbox.jsonl", "aliases.json"].contains(&&**name)
        });
        assert_eq!(files, [""; 0]);
    }
}

#[test]
fn an_editor_in_a_worktree_works_on_the_board_of_home() {
    let joined = Joined::new("editor");
    let listed = joined.ok(&["list"]);
    assert!(
        listed.contains("first") && !listed.contains("on the desk"),
        "{listed}"
    );
    assert_eq!(joined.checkouts(), [], "looking notes nothing");

    let added = joined.ok(&[
        "add",
        "-t",
        "from the laptop",
        "--step",
        "one",
        "--step",
        "two",
    ]);
    assert_eq!(added, "added from the laptop\n");
    let task = joined.task(3);
    assert_eq!(task.title, "from the laptop");
    assert_eq!(task.scope, project(&joined.atlas), "its clone's project");
    assert_eq!(task.env, None, "where it was made is not where it runs");
    // The clone, and not the worktree that an agent will remove.
    let noted = [(joined.atlas.clone(), joined.clone.clone())];
    assert_eq!(joined.checkouts(), noted);

    joined.ok(&["edit", "T3", "-t", "a better title", "-n", "why\nand how"]);
    joined.ok(&["status", "T3", "started"]);
    let task = joined.task(3);
    assert_eq!(task.title, "a better title");
    assert_eq!(task.notes.as_deref(), Some("why\nand how"));
    assert_eq!(task.status, HumanStatus::Started);
    let first = joined.task(3).steps[0].id.to_string();
    joined.ok(&["steps", "T3", "check", &first[..8]]);
    joined.ok(&["steps", "T3", "add", "three"]);
    let shown = joined.json(&["list", "T3"]);
    assert_eq!(shown[0]["title"], "a better title", "{shown}");
    let task = joined.task(3);
    let steps: Vec<_> = task
        .steps
        .iter()
        .map(|step| (&*step.text, step.done))
        .collect();
    assert_eq!(steps, [("one", true), ("two", false), ("three", false)]);
    joined.ok(&["status", "T3", "done"]);
    assert_eq!(joined.task(3).status, HumanStatus::Done);

    joined.ok(&["add", "-t", "again"]);
    assert_eq!(joined.task(4).scope, project(&joined.atlas));
    assert_eq!(joined.checkouts(), noted, "noted once");
    joined.no_store_here();
    let signed = joined.task(4).history;
    let by = signed.iter().filter_map(|event| event.by.clone());
    assert!(
        by.clone().all(|by| by.starts_with("laptop")),
        "{:?}",
        by.collect::<Vec<_>>()
    );
}

#[test]
fn an_agents_whole_day_goes_through_home() {
    let joined = Joined::new("editor");
    for args in [
        &["add", "-t", "work"][..],
        &["status", "T3", "started"],
        &[
            "status",
            "T3",
            "blocked",
            "--why",
            "which way?",
            "--on",
            "you",
        ],
        &["status", "T3", "started"],
        &[
            "status", "T3", "review", "--done", "it", "--check", "try it",
        ],
        &["checks", "T3", "set", "1", "passed"],
        &[
            "artifacts",
            "T3",
            "add",
            "https://github.com/acme/app/pull/42",
        ],
        &["archive", "T3"],
        &["unarchive", "T3"],
    ] {
        joined.ok(args);
    }
    let task = joined.task(3);
    assert_eq!(task.status, HumanStatus::Review);
    assert_eq!(task.artifacts.len(), 1);
    assert!(!task.archived);
}

/// What came before the change is read again, and the change is made on that.
#[test]
fn many_at_once_lose_nothing() {
    let joined = Joined::new("editor");
    joined.ok(&["add", "-t", "warm"]);
    std::thread::scope(|scope| {
        for at in 0..4 {
            let joined = &joined;
            scope.spawn(move || {
                joined.ok(&["add", "-t", &format!("task {at}")]);
                joined.ok(&["steps", "T1", "add", &format!("step {at}")]);
            });
        }
    });
    let home = joined.home();
    let mut numbers: Vec<_> = home.tasks().iter().filter_map(|task| task.number).collect();
    numbers.sort_unstable();
    assert_eq!(numbers, (1..=7).collect::<Vec<_>>());
    assert_eq!(joined.task(1).steps.len(), 4);
}

/// A clone whose address says nothing: an alias of this machine's ssh config, or none at all.
#[test]
fn a_person_can_say_which_project_a_directory_is() {
    let joined = Joined::new("editor");
    let alias = joined
        .homes
        .0
        .repository("laptop", "alias", Some("work-gh:acme/app.git"));
    let plain = joined.homes.0 .0.join("laptop/notes");
    std::fs::create_dir_all(&plain).expect("notes");
    let plain = plain.to_str().expect("utf-8").to_string();

    // Linked from where one stands, and by a path.
    let args = ["project", "link", "atlas"];
    said(&joined.at(&alias, &args), &args);
    joined.ok(&["project", "link", "atlas", &plain]);
    for (directory, number) in [(&alias, 3), (&plain, 4)] {
        // The same title again would be the task that is there already.
        let args = ["add", "-t", &format!("task {number}")];
        said(&joined.at(directory, &args), &args);
        assert_eq!(joined.task(number).scope, project(&joined.atlas));
    }

    // A project that Home has nothing of.
    let other = joined.homes.0.repository("laptop", "other", None);
    let args = ["project", "add", "Beta"];
    said(&joined.at(&other, &args), &args);
    let args = ["add", "-t", "new work"];
    said(&joined.at(&other, &args), &args);
    let TaskScope::Project { path } = joined.task(5).scope else {
        panic!("a project");
    };
    assert!(path.starts_with("tsk-proj://"), "{path}");
    let home = joined.home();
    assert_eq!(home.projects()[&path].title.as_deref(), Some("Beta"));
    joined.no_store_here();
}

#[test]
fn a_directory_of_no_project_is_the_desk() {
    let joined = Joined::new("editor");
    let home = joined.homes.0 .0.join("laptop/home");
    let args = ["add", "-t", "a thought"];
    said(&joined.at(home.to_str().expect("utf-8"), &args), &args);
    assert_eq!(joined.task(3).scope, TaskScope::Global);
    assert_eq!(joined.checkouts(), []);
}

#[test]
fn what_only_home_can_do_is_refused_by_name() {
    let joined = Joined::new("owner");
    for args in [
        &["dispatch", "T1"][..],
        &["clean", "T1"],
        &["focus", "T1"],
        &["trash", "list"],
        // Not an empty list: Home has some, and does not tell.
        &["list", "--deleted"],
        &["list", "--all", "--deleted", "--json"],
        &["backup"],
        &["restore"],
        &["status", "T1", "done", "--clean"],
        &["status", "T1", "started", "--again"],
    ] {
        joined.refused(args, "home-only");
    }
    assert_eq!(joined.task(1).status, HumanStatus::Open);
}

#[test]
fn a_worker_changes_only_what_is_its_own() {
    let joined = Joined::new("worker");
    let machine = joined.homes.credentials().machine();
    joined.homes.0.change("board", |state| {
        let id = add(state, "for the laptop", project("/HOME/app"));
        state
            .register_environment(&machine, "laptop")
            .expect("name");
        state.set_task_env(id, Some(machine)).expect("env");
    });
    joined.ok(&["status", "T3", "review", "--done", "all of it"]);
    assert_eq!(joined.task(3).status, HumanStatus::Review);
    let output = joined.at(&joined.worktree, &["status", "T1", "started"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(joined.task(1).status, HumanStatus::Open);
    let output = joined.at(&joined.worktree, &["add", "-t", "mine"]);
    assert_eq!(output.status.code(), Some(1), "{}", text(&output.stderr));
    assert_eq!(joined.home().tasks().len(), 3);
}

/// With one Home a directory nearby is what its whole path is, and a name is what is on the board.
#[test]
fn a_project_is_named_by_a_directory_nearby() {
    let joined = Joined::new("editor");
    let near =
        |path: &str, args: &[&str]| joined.at(&joined.clone, &[args, &["-p", path]].concat());
    let add = ["add", "-t", "from nearby"];
    for path in ["../nobodys", "nobodys", "CI/CD"] {
        refused(&near(path, &add), "unknown-project");
    }
    said(&near(".", &add), &add);
    said(&near("../app-clone", &["list"]), &["list"]);
    let home = joined.home();
    let added = home.tasks().last().expect("a task");
    assert_eq!(added.title, "from nearby");
    assert_eq!(added.scope, project(&joined.atlas));
}

/// A machine without a copy of the board has nothing to show, and nothing to make a change on.
#[test]
fn a_home_that_was_never_reached_is_said_and_nothing_is_saved() {
    let joined = Joined::new("editor");
    // The copy that `tsk join` brought is gone.
    std::fs::remove_file(joined.homes.0.state("laptop").join("mirror.json")).expect("a copy");
    joined.homes.0.reachable(false);
    for args in [
        &["list"][..],
        &["add", "-t", "lost"],
        &["status", "T1", "done"],
    ] {
        let said = joined.refused(args, "home-unreachable");
        assert!(said.contains("Could not resolve hostname"), "{said}");
    }
    joined.no_store_here();
    assert_eq!(joined.home().tasks().len(), 2);
    joined.homes.0.ok(&["serve", "revoke", "laptop"]);
    joined.homes.0.reachable(true);
    joined.refused(&["list"], "revoked");
}

/// Start a watch in `directory`, and come back once Home is to tell it of changes and it has its
/// first copy of the board.
fn watches(joined: &Joined, directory: &str, args: &[&str]) -> std::process::Child {
    joined.homes.0.listen();
    let before = joined.homes.0.heard().len();
    let mut watch = joined.homes.0.ready("laptop", args);
    let watch = watch
        .current_dir(directory)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("watch");
    eventually("it watches", || {
        // The board once more, after it was told that it will hear of changes.
        let heard = joined.homes.0.heard().split_off(before);
        let told = heard.iter().position(|method| method == "watch");
        told.is_some_and(|told| heard[told..].iter().any(|method| method == "board"))
    });
    watch
}

#[test]
fn a_watch_hears_of_a_change_made_at_home() {
    let joined = Joined::new("editor");
    let args = ["watch", "--once", "T1", "--json", "--timeout", "60"];
    let mut watch = watches(&joined, &joined.worktree, &args);
    assert_eq!(watch.try_wait().expect("running"), None, "it waits");
    joined.homes.0.ok(&["status", "T1", "started"]);
    let output = watch.wait_with_output().expect("output");
    let event: Value = serde_json::from_str(&said(&output, &args)).expect("one JSON value");
    assert_eq!(event["event"], "changed", "{event}");
    let tasks = event["tasks"].as_array().expect("tasks");
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["change"], "changed");
    assert_eq!(tasks[0]["number"], 1);
    assert_eq!(tasks[0]["status"], "started");
}

/// No task can be in a project before there is one.
#[test]
fn a_watch_in_a_new_repository_sees_its_first_task() {
    let joined = Joined::new("editor");
    let new = joined.homes.0.repository("laptop", "new", None);
    let args = ["watch", "--once", "--json", "--timeout", "60"];
    let watch = watches(&joined, &new, &args);
    // Somewhere else, which it does not wait for.
    joined.ok(&["add", "-t", "not here"]);
    let add = ["add", "-t", "the very first"];
    said(&joined.at(&new, &add), &add);
    let output = watch.wait_with_output().expect("output");
    let event: Value = serde_json::from_str(&said(&output, &args)).expect("one JSON value");
    assert_eq!(event["event"], "changed", "{event}");
    let tasks = event["tasks"].as_array().expect("tasks");
    assert_eq!(tasks.len(), 1, "{event}");
    assert_eq!(tasks[0]["change"], "added");
    assert_eq!(tasks[0]["title"], "the very first");
}

/// However much else happens on the board meanwhile.
#[test]
fn a_watch_ends_when_its_time_is_up() {
    let joined = Joined::new("editor");
    let args = ["watch", "--once", "T1", "--json", "--timeout", "2"];
    let started = Instant::now();
    let mut watch = watches(&joined, &joined.worktree, &args);
    let mut others = 0;
    while watch.try_wait().expect("running").is_none() {
        assert!(started.elapsed() < WAIT, "it never ends");
        others += 1;
        joined.homes.0.change("board", |state| {
            add(state, &format!("other {others}"), TaskScope::Global);
        });
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = watch.wait_with_output().expect("output");
    let event: Value = serde_json::from_str(&said(&output, &args)).expect("one JSON value");
    assert_eq!(event["event"], "timeout", "{event}");
    assert!(others > 1, "the board did change");
}

/// Nor does one question that Home takes its time for make it any longer.
#[test]
fn a_watch_whose_home_is_slow_ends_when_its_time_is_up() {
    let joined = Joined::new("editor");
    let args = ["watch", "--once", "T1", "--json", "--timeout", "3"];
    let started = Instant::now();
    let watch = watches(&joined, &joined.worktree, &args);
    joined.homes.0.hold("board");
    joined.homes.0.ok(&["status", "T2", "started"]);
    let output = watch.wait_with_output().expect("output");
    // One answer alone may take a minute otherwise.
    assert!(started.elapsed() < WAIT, "{:?}", started.elapsed());
    let event: Value = serde_json::from_str(&said(&output, &args)).expect("one JSON value");
    assert_eq!(event["event"], "timeout", "{event}");
    joined.homes.0.let_go();
}

/// Nor when it is not even told that it will hear of changes.
#[test]
fn a_watch_that_home_never_takes_ends_when_its_time_is_up() {
    let joined = Joined::new("editor");
    joined.homes.0.listen();
    joined.homes.0.hold("watch");
    let args = ["watch", "--once", "T1", "--json", "--timeout", "2"];
    let started = Instant::now();
    let event = joined.ok(&args);
    assert!(started.elapsed() < WAIT, "{:?}", started.elapsed());
    let event: Value = serde_json::from_str(&event).expect("one JSON value");
    assert_eq!(event["event"], "timeout", "{event}");
    assert!(joined.homes.0.heard().contains(&"watch".to_string()));
    joined.homes.0.let_go();
}

/// Nobody can say that nothing changed when Home is gone and stays away.
#[test]
fn a_watch_whose_home_stays_away_fails_when_its_time_is_up() {
    let joined = Joined::new("editor");
    let args = ["watch", "--once", "T1", "--json", "--timeout", "3"];
    let started = Instant::now();
    let mut watch = watches(&joined, &joined.worktree, &args);
    joined.homes.0.reachable(false);
    joined.homes.0.cut();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(watch.try_wait().expect("running"), None, "it looks for it");
    let output = watch.wait_with_output().expect("output");
    assert!(started.elapsed() < WAIT, "{:?}", started.elapsed());
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let event = String::from_utf8_lossy(&output.stdout);
    assert!(!event.contains("timeout"), "{event}");
}

/// Two boards on one machine would each show half of its tasks.
#[test]
fn a_machine_with_a_board_of_its_own_does_not_join() {
    let homes = Homes::new();
    homes
        .0
        .change("laptop", |state| add(state, "mine", TaskScope::Global));
    let code = homes.code("laptop", "editor");
    let output = homes.join(&["--ssh", "board"], &code);
    refused(&output, "has-a-board");
    assert!(!Path::new(&homes.0.state("laptop").join("home.json")).exists());
    assert_eq!(homes.0.load("laptop").tasks().len(), 1);
}

/// `tsk` in a terminal of the laptop, in the worktree there.
fn in_a_terminal(joined: &Joined, args: &[&str]) -> Session {
    let there = joined.homes.0 .0.join("laptop");
    let (home, state) = (there.join("home"), there.join("state"));
    let path = format!("{}:/usr/bin:/bin", joined.homes.0 .0.join("bin").display());
    let envs = [
        ("HOME", home.as_os_str()),
        ("TSK_STATE_DIR", state.as_os_str()),
        ("PATH", path.as_ref()),
    ];
    let root = scratch_root("joined");
    Session::spawn(root, Path::new(&joined.worktree), args, &envs, 30, 100)
}

/// The board itself, as a person has it: the real binary in a terminal of the laptop.
#[test]
fn the_board_in_a_terminal_of_a_joined_machine_is_the_one_of_home() {
    let joined = Joined::new("editor");
    let mut board = in_a_terminal(&joined, &[]);
    board.output_until("first");
    // Made at Home by another process, and here without a key.
    joined
        .homes
        .0
        .ok(&["add", "-t", "straight from home", "-p", &joined.atlas]);
    board.output_until("straight from home");

    // One more, from here.
    board.send(b"+");
    board.output_until("add to");
    board.send(b"typed on the laptop\r");
    let made = |home: &DomainState| {
        let task = home.tasks().iter();
        let task = task
            .clone()
            .find(|task| task.title == "typed on the laptop");
        task.map(|task| (task.scope.clone(), task.env.clone()))
    };
    eventually("saved at Home", || made(&joined.home()).is_some());
    let atlas = Some((project(&joined.atlas), None));
    assert_eq!(made(&joined.home()), atlas, "in the project of the clone");
    board.send(b"\x11");
    assert!(board.wait_exit(WAIT).success());
    joined.no_store_here();
}

/// Nothing is left to change the second time, and that is no refusal.
#[test]
fn a_command_given_again_succeeds_and_changes_nothing() {
    let joined = Joined::new("owner");
    joined.ok(&["add", "-t", "work", "--step", "one"]);
    joined.ok(&[
        "status", "T3", "review", "--done", "it", "--check", "try it",
    ]);
    let step = joined.task(3).steps[0].id.to_string();
    let url = "https://github.com/acme/app/pull/42";
    for args in [
        &["edit", "T3", "--title", "works"][..],
        &["edit", "T3", "--thread", "ship", "--due", "2027-01-02"],
        &["edit", "T3", "--assignee", "dana"],
        &["edit", "T3", "--after", "T1"],
        &["steps", "T3", "check", &step],
        &["checks", "T3", "set", "1", "passed"],
        &["artifacts", "T3", "add", url],
        &["status", "T3", "review", "--done", "it all"],
        &["project", "title", "atlas", "atlas"],
        &["archive", "T3"],
        &["unarchive", "T3"],
        &["project", "archive", "atlas"],
        &["project", "unarchive", "atlas"],
    ] {
        joined.ok(args);
        let once = joined.home();
        joined.ok(args);
        let again = joined.home();
        assert_eq!(again.tasks(), once.tasks(), "{args:?}");
        assert_eq!(again.projects(), once.projects(), "{args:?}");
    }
}

/// The popup takes what is typed while Home is away, and Home gets it once.
#[test]
fn a_capture_on_a_joined_machine_does_not_wait_for_its_home() {
    let joined = Joined::new("editor");
    let titles = || -> Vec<String> {
        let home = joined.home();
        let titles = home.tasks().iter().map(|task| task.title.clone());
        titles.collect()
    };
    let save = b"\x1b[13;2u";
    let mut capture = in_a_terminal(&joined, &["capture"]);
    capture.output_until("cancel");
    capture.send(b"straight");
    capture.output_until("straight");
    capture.send(save);
    assert!(capture.wait_exit(WAIT).success());
    assert_eq!(titles(), ["first", "on the desk", "straight"]);
    assert_eq!(joined.task(3).scope, project(&joined.atlas));
    joined.no_store_here();

    let mut capture = in_a_terminal(&joined, &["capture"]);
    capture.output_until("cancel");
    capture.send(b"a long thought");
    capture.output_until("a long thought");
    joined.homes.0.reachable(false);
    joined.homes.0.cut();
    capture.output_until("offline");
    capture.send(save);
    assert!(capture.wait_exit(WAIT).success());
    assert_eq!(titles().len(), 3);
    let listed = joined.ok(&["list"]);
    assert!(listed.contains("a long thought"), "{listed}");
    joined.no_store_here();

    joined.homes.0.reachable(true);
    joined.ok(&["list"]);
    joined.ok(&["list"]);
    assert_eq!(titles().last().map(String::as_str), Some("a long thought"));
    assert_eq!(titles().len(), 4, "once");
    joined.no_store_here();
}

/// Home knows which machine it was. Which agent, only that machine can say.
#[test]
fn an_agents_words_are_signed_by_the_machine_and_the_agent() {
    let joined = Joined::new("editor");
    let agent = |args: &[&str]| {
        let mut command = joined.homes.0.ready("laptop", args);
        command.env("TSK_AGENT", "claude");
        let output = command.current_dir(&joined.worktree).output();
        said(&output.expect("run tsk"), args);
    };
    agent(&["status", "T1", "blocked", "--why", "which one?"]);
    agent(&["reply", "T1", "the left one"]);
    let block = joined.task(1).block.expect("a block");
    let by = Some("laptop/claude".to_string());
    assert_eq!(Some(block.by), by);
    let replies: Vec<_> = block
        .replies
        .iter()
        .map(|it| (&*it.by, &*it.text))
        .collect();
    assert_eq!(replies, [("laptop/claude", "the left one")]);
    agent(&["status", "T1", "review", "--done", "it"]);
    let task = joined.task(1);
    assert_eq!(Some(task.block.expect("a review").by), by);
    assert_eq!(task.past_blocks[0].closed_by, by);
}

/// A path is one of the machine it was given on, and an address is the same everywhere.
#[test]
fn a_file_is_attached_with_the_machine_it_is_on() {
    let joined = Joined::new("editor");
    let file = joined.homes.0 .0.join("laptop/shot.png");
    let file = file.to_str().expect("utf-8");
    let url = "https://github.com/acme/app/pull/42";
    joined.ok(&["artifacts", "T1", "add", file, "--label", "the screen"]);
    joined.ok(&["artifacts", "T1", "add", url]);
    let machine = joined.homes.credentials().machine();
    let task = joined.task(1);
    let there: Vec<_> = task
        .artifacts
        .iter()
        .map(|it| (&*it.target, it.label.as_deref(), it.env.clone()))
        .collect();
    let expected = [(file, Some("the screen"), Some(machine)), (url, None, None)];
    assert_eq!(there, expected);
}

/// What is left of a store there, whatever it is, is not looked at and stays as it is.
#[test]
fn a_store_beside_the_way_to_home_is_never_opened() {
    let joined = Joined::new("editor");
    let left = joined.homes.0.state("laptop").join("tsk.json");
    std::fs::write(&left, "{ not a store").expect("write");
    let listed = joined.ok(&["list"]);
    assert!(listed.contains("first"), "{listed}");
    joined.ok(&["add", "-t", "added"]);
    joined.ok(&["edit", "T3", "--title", "edited"]);
    joined.ok(&["status", "T3", "started"]);
    let task = joined.task(3);
    assert_eq!(
        (&*task.title, task.status),
        ("edited", HumanStatus::Started)
    );
    let now = std::fs::read_to_string(&left).expect("read");
    assert_eq!(now, "{ not a store");
}

/// `tsk add` with `plan` on its stdin, or whatever `args` say.
fn plans(joined: &Joined, args: &[&str]) -> std::process::Child {
    let mut command = joined.homes.0.ready("laptop", args);
    command
        .current_dir(&joined.worktree)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command.spawn().expect("run tsk")
}

const PLAN: &str = r#"[
  {"title": "build it", "ref": "build"},
  {"title": "ship it", "after": ["@build"]}
]"#;

/// It is read once, and all of it is added again on the board as it is by then.
#[test]
fn a_piped_plan_survives_a_change_that_comes_first() {
    let joined = Joined::new("editor");
    joined.ok(&["add", "-t", "warm"]);
    joined.homes.0.listen();
    joined.homes.0.hold("change");
    let mut child = plans(&joined, &["add"]);
    let mut stdin = child.stdin.take().expect("stdin");
    stdin.write_all(PLAN.as_bytes()).expect("write");
    drop(stdin);
    let changes = || {
        let heard = joined.homes.0.heard();
        heard.iter().filter(|method| *method == "change").count()
    };
    eventually("it sends the plan", || changes() == 1);
    // The numbers it counted on go to someone else.
    joined.homes.0.ok(&["add", "-t", "in between", "--desk"]);
    joined.homes.0.let_go();
    let output = child.wait_with_output().expect("output");
    let told: Value = serde_json::from_str(&said(&output, &["add"])).expect("one JSON value");
    assert_eq!(changes(), 2, "refused once");
    let home = joined.home();
    let titles: Vec<_> = home.tasks().iter().map(|task| &*task.title).collect();
    let expected = [
        "first",
        "on the desk",
        "warm",
        "in between",
        "build it",
        "ship it",
    ];
    assert_eq!(titles, expected);
    assert_eq!(joined.task(5).title, "build it");
    assert_eq!(joined.task(6).after, [5]);
    let told = told.to_string();
    assert!(told.contains("5") && told.contains("6"), "{told}");
}

/// Whoever started it may keep its stdin open for as long as they like.
#[test]
fn a_plan_in_a_file_never_waits_for_stdin() {
    let joined = Joined::new("editor");
    let file = joined.homes.0 .0.join("plan.json");
    std::fs::write(&file, PLAN).expect("plan");
    let args = ["add", "--file", file.to_str().expect("utf-8")];
    let mut child = plans(&joined, &args);
    let stdin = child.stdin.take().expect("stdin");
    eventually("it ends", || child.try_wait().expect("running").is_some());
    drop(stdin);
    said(&child.wait_with_output().expect("output"), &args);
    assert_eq!(joined.home().tasks().len(), 4);

    let args = ["add", "--file", "-"];
    let mut child = plans(&joined, &args);
    let mut stdin = child.stdin.take().expect("stdin");
    let plan = PLAN.replace(" it", " that");
    stdin.write_all(plan.as_bytes()).expect("write");
    drop(stdin);
    said(&child.wait_with_output().expect("output"), &args);
    assert_eq!(joined.task(5).title, "build that");
    assert_eq!(joined.task(6).after, [5]);
}

/// Two repositories may well have the same name, and neither is in the way of the other.
#[test]
fn two_new_repositories_of_one_name_are_two_projects() {
    let joined = Joined::new("editor");
    for (at, directory) in ["work/api", "oss/api"].into_iter().enumerate() {
        let repository = joined.homes.0.repository("laptop", directory, None);
        let title = format!("in {directory}");
        let args = ["add", "-t", &title];
        said(&joined.at(&repository, &args), &args);
        let listed = said(&joined.at(&repository, &["list"]), &["list"]);
        assert!(listed.contains(&title), "{listed}");
        assert_eq!(joined.task(3 + at as u64).title, title);
    }
    let home = joined.home();
    let title = |number| {
        let task = home.task_by_number(number).expect("task");
        let TaskScope::Project { path } = &task.scope else {
            panic!("T{number} is on the desk");
        };
        home.project_title(path).map(str::to_string)
    };
    assert_eq!(
        [3, 4].map(title),
        ["api", "api-2"].map(|it| Some(it.into()))
    );
}

#[test]
fn a_directory_that_has_its_project_is_no_new_one() {
    let joined = Joined::new("editor");
    // Home looks what its own clone is a clone of when a device comes.
    joined.ok(&["list"]);
    let before = joined.home();
    let same = || {
        let now = joined.home();
        assert_eq!(now.projects(), before.projects());
    };
    // By what it is a clone of, and then by where it is.
    let said = joined.refused(&["project", "add", "Beta"], "checkout-taken");
    assert!(said.contains("atlas"), "{said}");
    same();
    joined.ok(&["project", "link", "atlas"]);
    let before = joined.home();
    let said = joined.refused(&["project", "add", "Beta"], "checkout-taken");
    assert!(said.contains("atlas"), "{said}");
    assert_eq!(joined.home().projects(), before.projects());
}

#[test]
fn a_status_verb_does_all_that_it_does_at_home() {
    let joined = Joined::new("editor");
    joined.ok(&["status", "T1", "T2", "done"]);
    assert_eq!(
        [1, 2].map(|it| joined.task(it).status),
        [HumanStatus::Done; 2]
    );

    joined.ok(&["add", "-t", "asks"]);
    joined.ok(&["add", "-t", "waits", "--after", "T3"]);
    joined.ok(&["status", "T3", "blocked", "--why", "which one?"]);
    joined.ok(&["status", "T3", "started", "--reply", "the left one"]);
    let task = joined.task(3);
    assert_eq!(task.status, HumanStatus::Started);
    let block = &task.past_blocks[0];
    assert_eq!(block.replies[0].text, "the left one");
    assert!(!block.replies[0].sent);

    let before = joined.task(4);
    joined.refused(&["status", "T4", "started"], "after-not-done");
    assert_eq!(joined.task(4), before);
    joined.ok(&["status", "T4", "started", "--force"]);
    assert_eq!(joined.task(4).status, HumanStatus::Started);
}

/// Each way that is known is tried, the addresses first.
#[test]
fn a_home_that_is_not_at_its_address_is_reached_over_ssh() {
    let joined = Joined::new("editor");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listen");
    let port = listener.local_addr().expect("address").port();
    listener.set_nonblocking(true).expect("listen");
    let over = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ends = std::sync::Arc::clone(&over);
    // Whoever comes is let in and sent away, until the command is over.
    let callers = std::thread::spawn(move || {
        let mut callers = 0;
        loop {
            let last = ends.load(std::sync::atomic::Ordering::SeqCst);
            match listener.accept() {
                Ok(_) => callers += 1,
                Err(_) if last => return callers,
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    });
    let file = joined.homes.0.state("laptop").join("home.json");
    let kept = std::fs::read(&file).expect("read");
    let mut kept: Value = serde_json::from_slice(&kept).expect("json");
    assert!(kept["ssh"].is_object(), "{kept}");
    kept["urls"] = serde_json::json!([format!("https://localhost:{port}")]);
    std::fs::write(&file, kept.to_string()).expect("write");
    let listed = joined.at(&joined.worktree, &["list"]);
    over.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(
        callers.join().expect("listener") > 0,
        "the address is tried"
    );
    let listed = said(&listed, &["list"]);
    assert!(listed.contains("first"), "{listed}");
}

impl Joined {
    /// [`Self::json`], with what is said beside it.
    fn told(&self, args: &[&str]) -> (Value, String) {
        let args = [args, &["--json"]].concat();
        let output = self.at(&self.worktree, &args);
        let said = said(&output, &args);
        let json = serde_json::from_str(&said).expect("one JSON value");
        (json, text(&output.stderr))
    }

    /// Add a task while Home is away, and give back what it is called.
    fn add_offline(&self, args: &[&str]) -> String {
        let (added, beside) = self.told(&[&["add"], args].concat());
        assert!(beside.contains("cannot be reached"), "{beside}");
        assert_eq!(added["number"], Value::Null, "{added}");
        added["handle"].as_str().expect("a handle").to_string()
    }

    fn kept(&self, name: &str) -> String {
        std::fs::read_to_string(self.homes.0.state("laptop").join(name)).expect(name)
    }
}

/// An agent's whole piece of work without its Home: new tasks, one after the other, each changed
/// in every way there is. Home then has all of it, and what the tasks were called here still leads
/// to them.
#[test]
fn work_without_home_gets_there_and_keeps_its_names() {
    let joined = Joined::new("editor");
    joined.ok(&["list"]);
    joined.homes.0.reachable(false);

    let first = joined.add_offline(&["-t", "dig", "--step", "one", "--step", "two"]);
    let second = joined.add_offline(&["-t", "plant", "--after", &first]);
    assert!(first.starts_with("L-") && first.len() >= 6, "{first}");
    assert_ne!(first, second);
    // Another command reads what the first ones kept.
    let shown = joined.json(&["list", &second]);
    let waits = serde_json::json!([
        {"task": null, "handle": first, "done": false, "pending": true}
    ]);
    assert_eq!(shown[0]["after"], waits, "{shown}");
    assert_eq!(shown[0]["status"], "open", "{shown}");
    joined.ok(&["edit", &second, "--clear-after"]);
    let shown = joined.json(&["list", &second]);
    assert_eq!(shown[0]["after"], serde_json::json!([]), "{shown}");
    joined.ok(&["edit", &second, "--after", &first]);
    // Said by name, everywhere that a number is taken.
    joined.ok(&["edit", &first, "-n", "deep", "--thread", "garden"]);
    joined.ok(&["status", &first, "started"]);
    let shown = joined.json(&["list", &first]);
    let step = shown[0]["steps"][0]["id"].as_str().expect("a step")[..8].to_string();
    joined.ok(&["steps", &first, "check", &step]);
    joined.ok(&["steps", &first, "add", "three"]);
    joined.ok(&[
        "artifacts",
        &first,
        "add",
        "https://github.com/acme/app/pull/42",
    ]);
    joined.ok(&[
        "status", &first, "review", "--done", "dug", "--check", "look",
    ]);
    joined.ok(&["checks", &first, "set", "1", "passed"]);
    joined.ok(&["reply", &first, "and wide"]);
    joined.ok(&["status", &second, "ready"]);
    let listed = joined.ok(&["list"]);
    assert!(
        listed.contains(&format!("after {first} (pending)")),
        "why {second} is not started: {listed}"
    );
    // A task of Home's is changed as well, and is there under its number.
    joined.ok(&["edit", "T1", "-t", "the very first"]);
    // The last thing the second waited for: it starts here, as it will at Home.
    joined.ok(&["status", &first, "done"]);
    let shown = joined.json(&["list", &second]);
    assert_eq!(shown[0]["status"], "started", "{shown}");
    joined.ok(&["edit", &second, "-n", "in rows"]);
    joined.ok(&["archive", &first]);
    assert_eq!(joined.home().tasks().len(), 2, "Home heard nothing yet");

    joined.homes.0.reachable(true);
    let (_, beside) = joined.told(&["list"]);
    assert!(beside.contains(&format!("{first} is T3")), "{beside}");
    assert!(beside.contains(&format!("{second} is T4")), "{beside}");
    let [dig, plant] = [3, 4].map(|number| joined.task(number));
    assert_eq!((&*dig.title, dig.notes.as_deref()), ("dig", Some("deep")));
    assert_eq!(dig.thread.as_deref(), Some("garden"));
    assert_eq!((dig.status, dig.archived), (HumanStatus::Done, true));
    assert_eq!(dig.scope, project(&joined.atlas), "its clone's project");
    let steps = dig.steps.iter().map(|step| (&*step.text, step.done));
    let steps: Vec<_> = steps.collect();
    assert_eq!(steps, [("one", true), ("two", false), ("three", false)]);
    assert_eq!(dig.artifacts.len(), 1);
    assert_eq!(dig.past_blocks[0].replies[0].text, "and wide");
    assert_eq!((plant.after, plant.after_ids), (vec![3], vec![]));
    assert_eq!(plant.status, HumanStatus::Started);
    assert_eq!(plant.notes.as_deref(), Some("in rows"));
    assert_eq!(joined.task(1).title, "the very first");

    // Someone wrote the old name down. With Home and without, it is that task's.
    joined.ok(&["edit", &second, "-t", "plant it"]);
    assert_eq!(joined.task(4).title, "plant it");
    joined.homes.0.reachable(false);
    let shown = joined.json(&["list", &second]);
    assert_eq!(shown[0]["number"], 4, "{shown}");
    assert_eq!(shown[0]["title"], "plant it");
    joined.no_store_here();
}

/// What someone changed at Home meanwhile is not written over, and what was made here is not lost.
#[test]
fn a_change_that_home_does_not_take_waits_and_is_told() {
    let joined = Joined::new("editor");
    joined.ok(&["list"]);
    joined.homes.0.reachable(false);
    joined.ok(&["edit", "T1", "-t", "from here"]);
    let later = joined.add_offline(&["-t", "behind it"]);
    joined.homes.0.ok(&["edit", "T1", "-t", "from Home"]);

    joined.homes.0.reachable(true);
    for _ in 0..2 {
        let (_, beside) = joined.told(&["list"]);
        assert!(
            beside.contains("2 changes made here still to be sent"),
            "{beside}"
        );
        assert!(
            beside.contains("T1 was changed on both sides: title; tsk sync status shows it"),
            "{beside}"
        );
    }
    assert_eq!(joined.task(1).title, "from Home");
    assert_eq!(joined.home().tasks().len(), 2);
    // With Home there, its board is the one that is worked on.
    joined.ok(&["add", "-t", "with Home"]);
    assert_eq!(joined.task(3).title, "with Home");
    joined.homes.0.reachable(false);
    let shown = joined.json(&["list", "--all"]);
    let titles = shown.as_array().expect("a list").iter();
    let titles: Vec<_> = titles.filter_map(|task| task["title"].as_str()).collect();
    for title in ["from here", "behind it", "with Home"] {
        assert!(titles.contains(&title), "{later}: {titles:?}");
    }
}

/// The whole of it with the real commands: what both sides changed is shown with both texts, a
/// person decides, and what waited behind goes on.
#[test]
fn a_conflict_is_settled_by_hand() {
    let joined = Joined::new("editor");
    joined.ok(&["list"]);
    joined.homes.0.reachable(false);
    joined.ok(&[
        "edit",
        "T1",
        "-t",
        "from here",
        "-n",
        "a thought\nof two lines",
    ]);
    joined.ok(&["edit", "T2", "--due", "2027-01-31"]);
    joined.add_offline(&["-t", "behind it"]);
    let unsent = joined.at(&joined.worktree, &["sync"]);
    let beside = text(&unsent.stderr);
    assert_eq!(unsent.status.code(), Some(1), "{beside}");
    assert!(beside.contains("home-unreachable"), "{beside}");
    assert!(text(&unsent.stdout).contains("3 changes for"));
    joined.homes.0.ok(&["edit", "T1", "-t", "from Home"]);
    joined.homes.0.ok(&["edit", "T2", "-t", "on the desk too"]);

    joined.homes.0.reachable(true);
    let stuck = joined.at(&joined.worktree, &["sync"]);
    assert_eq!(stuck.status.code(), Some(1), "{}", text(&stuck.stderr));
    let shown = joined.ok(&["sync", "status"]);
    for line in [
        "#1 conflict: T1 was changed on both sides: title",
        "mine: from here",
        "Home: from Home",
        "notes: a thought",
        "of two lines",
        "tsk sync resolve 1 --keep-mine or --keep-home",
        "#3 waits",
    ] {
        assert!(shown.contains(line), "{line}: {shown}");
    }
    let status = joined.json(&["sync", "status"]);
    let states = status["waiting"].as_array().expect("a list").iter();
    let states: Vec<_> = states.filter_map(|it| it["state"].as_str()).collect();
    assert_eq!(states, ["conflict", "waiting", "waiting"], "{status}");
    joined.refused(&["sync", "resolve", "2", "--drop"], "not-stopped");
    joined.refused(&["sync", "resolve", "9", "--drop"], "unknown-change");

    let sent = joined.json(&["sync", "resolve", "1", "--keep-mine"]);
    assert_eq!(sent["sent"], 3, "{sent}");
    assert_eq!(sent["waiting"], serde_json::json!([]), "{sent}");
    assert_eq!(sent["named"][0]["number"], 3, "{sent}");
    let task = joined.task(1);
    assert_eq!(task.title, "from here");
    assert_eq!(task.notes.as_deref(), Some("a thought\nof two lines"));
    // Each side changed another part of this one, and nobody was asked.
    let task = joined.task(2);
    assert_eq!(
        (&*task.title, task.due.as_deref()),
        ("on the desk too", Some("2027-01-31"))
    );
    assert!(joined.ok(&["sync"]).starts_with("nothing waits for "));
    joined.no_store_here();
}

/// A new task after one that is done by now: that is said, and only what works is offered.
#[test]
fn a_new_task_that_home_cannot_add_is_only_dropped() {
    let joined = Joined::new("editor");
    joined.ok(&["list"]);
    joined.homes.0.reachable(false);
    joined.add_offline(&["-t", "then this", "--after", "T1"]);
    joined.homes.0.ok(&["status", "T1", "done"]);
    joined.homes.0.reachable(true);
    let stuck = joined.at(&joined.worktree, &["sync"]);
    assert_eq!(stuck.status.code(), Some(1), "{}", text(&stuck.stderr));
    let shown = text(&stuck.stdout);
    assert!(shown.contains("#1 conflict: "), "{shown}");
    assert!(shown.contains("after: T1"), "{shown}");
    assert!(shown.contains("tsk sync resolve 1 --drop\n"), "{shown}");
    assert!(!shown.contains("--keep-mine"), "{shown}");
    let status = joined.json(&["sync", "status"]);
    let first = &status["waiting"][0];
    assert_eq!(first["can_keep_mine"], false, "{status}");
    let about = &first["tasks"][0]["conflicts"][0];
    assert_eq!(about["field"], "after", "{status}");
    joined.refused(&["sync", "resolve", "1", "--keep-mine"], "cannot-keep-mine");
    joined.ok(&["sync", "resolve", "1", "--drop"]);
    assert_eq!(joined.home().tasks().len(), 2);
}

/// What another role was given for is not sent in the new one, and is still there to read.
#[test]
fn what_waited_before_a_new_pairing_is_shown_and_never_sent() {
    let joined = Joined::new("editor");
    joined.ok(&["list"]);
    joined.homes.0.reachable(false);
    joined.ok(&["edit", "T1", "-t", "from here"]);
    joined.homes.0.ok(&["edit", "T1", "-t", "from Home"]);
    joined.homes.0.reachable(true);
    let stuck = joined.at(&joined.worktree, &["sync"]);
    assert!(text(&stuck.stdout).contains("tsk sync resolve 1"));

    joined.homes.0.ok(&["serve", "revoke", "laptop"]);
    let shut_out = joined.at(&joined.worktree, &["sync"]);
    assert_eq!(shut_out.status.code(), Some(1));
    assert!(text(&shut_out.stderr).contains("revoked"));
    assert!(text(&shut_out.stdout).contains("from here"));

    let code = joined.homes.code("laptop", "read-only");
    let again = joined.homes.join(&["--ssh", "board", "--replace"], &code);
    assert_eq!(again.status.code(), Some(0), "{}", text(&again.stderr));
    let shown = joined.ok(&["sync"]);
    assert!(shown.contains("1 change from before this machine was paired again; never sent"));
    assert!(shown.contains("from here"), "{shown}");
    // It is not in the outbox, so there is nothing to settle.
    assert!(!shown.contains("tsk sync resolve"), "{shown}");
    let status = joined.json(&["sync", "status"]);
    assert_eq!(status["waiting"], serde_json::json!([]), "{status}");
    assert_eq!(joined.task(1).title, "from Home");
}

/// Deleted at Home, it stays deleted, and the text is printed as it goes.
#[test]
fn a_task_that_was_deleted_at_home_stays_deleted() {
    let joined = Joined::new("editor");
    joined.ok(&["list"]);
    joined.homes.0.reachable(false);
    joined.ok(&["edit", "T1", "-n", "do not lose this"]);
    joined.homes.0.change("board", |state| {
        let id = state.task_by_number(1).expect("T1").id;
        state.soft_delete(id).expect("delete");
    });
    joined.homes.0.reachable(true);
    let stuck = joined.at(&joined.worktree, &["sync"]);
    let shown = text(&stuck.stdout);
    assert_eq!(stuck.status.code(), Some(1), "{shown}");
    assert!(
        shown.contains("do not lose this") && !shown.contains("--keep-mine"),
        "{shown}"
    );
    joined.refused(&["sync", "resolve", "1", "--keep-mine"], "task-deleted");
    let dropped = joined.ok(&["sync", "resolve", "1", "--drop"]);
    assert!(dropped.contains("do not lose this"), "{dropped}");
    let home = joined.home();
    let task = home.tasks().iter().find(|task| task.title == "first");
    assert!(task.is_none_or(|task| task.soft_deleted));
}

/// Paired as an editor, it worked without Home, and is revoked before it is back. Nothing of it gets
/// there, all of it can still be read, and a machine with a board of its own has nothing to sync.
#[test]
fn a_revoked_machine_can_read_what_it_never_got_to_send() {
    let joined = Joined::new("editor");
    joined.ok(&["list"]);
    joined.homes.0.reachable(false);
    joined.ok(&["edit", "T1", "-t", "from here"]);
    joined.homes.0.ok(&["serve", "revoke", "laptop"]);
    joined.homes.0.reachable(true);
    joined.refused(&["list"], "revoked");
    let refused = joined.at(&joined.worktree, &["sync"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(text(&refused.stderr).contains("revoked"));
    let status = joined.json(&["sync", "status"]);
    assert_eq!(status["error"]["code"], "revoked", "{status}");
    assert_eq!(
        status["waiting"][0]["tasks"][0]["mine"]["title"],
        "from here"
    );
    assert_eq!(joined.task(1).title, "first");
    let own = joined.homes.0.tsk(&["sync"]);
    crate::machines::refused(&own, "not-joined");
}

/// The addresses are tried, then ssh, and then it is the board that is kept here.
#[test]
fn a_laptop_on_a_train_has_its_board() {
    let joined = Joined::new("editor");
    joined.ok(&["list"]);
    let path = joined.homes.0.state("laptop").join("home.json");
    let mut home: Value = serde_json::from_str(&joined.kept("home.json")).expect("json");
    // Names that are never given to anyone.
    home["urls"] = serde_json::json!(["https://one.invalid", "https://two.invalid"]);
    std::fs::write(&path, home.to_string()).expect("write");
    joined.homes.0.reachable(false);
    let made = joined.add_offline(&["-t", "from the train"]);
    let shown = joined.json(&["list", "--all"]);
    let titles = shown.as_array().expect("a list").iter();
    let titles: Vec<_> = titles.filter_map(|task| task["title"].as_str()).collect();
    assert_eq!(titles.len(), 3, "{titles:?}");
    assert!(titles.contains(&"from the train"), "{made}: {titles:?}");
}

/// Its number at Home is not known here, whether the task itself is or not.
#[test]
fn what_waits_for_a_task_without_a_number_says_that_it_is_pending() {
    let joined = Joined::new("editor");
    let unarrived = uuid::Uuid::parse_str("a3f20000-0000-4000-8000-000000000001").expect("id");
    joined.homes.0.change("board", |state| {
        let first = state.task_by_number(1).expect("T1").id;
        state.add_after_id(first, unarrived).expect("link");
    });
    let of = |shown: &Value| shown[0]["after"][0].clone();
    let expected = |handle: &str| serde_json::json!({"task": null, "handle": handle, "done": false, "pending": true});
    // At Home, on the device, and on the device without Home.
    let far = of(&joined.homes.0.json(&["list", "T1"]));
    let handle = far["handle"].as_str().expect("a handle").to_string();
    assert!(handle.starts_with("L-a3f2"), "{handle}");
    assert_eq!(far, expected(&handle));
    let told = format!("after {handle} (pending)");
    let listed = joined.homes.0.ok(&["list", "--all"]);
    assert!(listed.contains(&told), "{listed}");
    for reachable in [true, false] {
        if !reachable {
            joined.homes.0.reachable(false);
        }
        assert_eq!(of(&joined.json(&["list", "T1"])), expected(&handle));
        let listed = joined.ok(&["list", "--all"]);
        assert!(listed.contains(&told), "{listed}");
    }

    let first = joined.add_offline(&["-t", "dig"]);
    let second = joined.add_offline(&["-t", "plant", "--after", &first]);
    assert_eq!(of(&joined.json(&["list", &second])), expected(&first));
    let listed = joined.ok(&["list"]);
    let told = format!("after {first} (pending)");
    assert!(listed.contains(&told), "{listed}");
}

/// What is waited for is named as it was here, also once it is done and numbered at Home.
#[test]
fn a_done_prerequisite_keeps_its_place_when_another_one_joins_it() {
    let joined = Joined::new("editor");
    joined.ok(&["list"]);
    joined.homes.0.reachable(false);
    let first = joined.add_offline(&["-t", "dig"]);
    let second = joined.add_offline(&["-t", "plant", "--after", &first]);
    joined.ok(&["status", &first, "done"]);
    joined.ok(&["edit", &second, "--after", &first, "--after", "T1"]);
    joined.homes.0.reachable(true);
    let (_, beside) = joined.told(&["list"]);
    assert!(!beside.contains("still to be sent"), "{beside}");
    let mut after = joined.task(4).after;
    after.sort();
    assert_eq!(after, [1, 3]);
}

/// Someone gave a worker's task to another machine while the worker was away. What it made on the
/// task still waits, and the task itself is no longer its to see.
#[test]
fn a_worker_sees_no_task_again_that_went_to_another_machine() {
    let joined = Joined::new("worker");
    let machine = joined.homes.credentials().machine();
    let own = joined.homes.0.change("board", |state| {
        let own = add(state, "for the laptop", project("/HOME/app"));
        let named = state.register_environment(&machine, "laptop");
        named.expect("name");
        state.set_task_env(own, Some(machine)).expect("env");
        own
    });
    joined.ok(&["list", "--all"]);
    joined.homes.0.reachable(false);
    joined.ok(&["status", "T3", "review", "--done", "all of it"]);
    let shown = joined.json(&["list", "--all"]);
    assert_eq!(shown[0]["status"], "review", "{shown}");

    joined.homes.0.change("board", |state| {
        state.set_task_env(own, None).expect("env");
    });
    joined.homes.0.reachable(true);
    let (shown, beside) = joined.told(&["list", "--all"]);
    assert_eq!(shown, serde_json::json!([]), "{shown}");
    assert!(
        beside.contains("1 change made here still to be sent"),
        "{beside}"
    );
    joined.homes.0.reachable(false);
    let (shown, beside) = joined.told(&["list", "--all"]);
    assert_eq!(shown, serde_json::json!([]), "{shown}");
    assert!(beside.contains("1 change to be sent"), "{beside}");
    let output = joined.at(&joined.worktree, &["reply", "T3", "more"]);
    assert_eq!(output.status.code(), Some(1));
}

/// The machine at Home's address has another key than the one that `ssh` knows. The kept board would
/// hide that.
#[test]
fn a_changed_host_key_never_opens_the_board_that_is_kept() {
    let joined = Joined::new("editor");
    joined.ok(&["list"]);
    let ssh = joined.homes.0 .0.join("bin/ssh");
    let changed = "#!/bin/sh\necho '@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @' >&2\n\
                   echo 'Host key verification failed.' >&2\nexit 255\n";
    crate::stub::write_stub(&ssh, changed, 0o755);
    let why = joined.refused(&["list"], "not-secure");
    assert!(why.contains("Host key verification failed"), "{why}");
}

/// The rules are Home's here too, and what needs Home says so.
#[test]
fn what_cannot_wait_for_home_is_refused_without_it() {
    let joined = Joined::new("editor");
    joined.ok(&["list"]);
    let new = joined.homes.0.repository("laptop", "unheard-of", None);
    joined.homes.0.reachable(false);
    for args in [
        &["project", "title", "atlas", "new"][..],
        &["project", "archive", "atlas"],
        &["watch", "--once", "--timeout", "1"],
    ] {
        joined.refused(args, "home-unreachable");
    }
    let output = joined.at(&new, &["add", "-t", "its first"]);
    refused(&output, "home-unreachable");
    for args in [
        &["edit", "L-beef", "-t", "x"][..],
        &["edit", "T9", "-t", "x"],
        &["edit", "T1", "--after", "L-beef"],
    ] {
        let output = joined.at(&joined.worktree, args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
    }
    joined.homes.0.reachable(true);
    let (_, beside) = joined.told(&["list"]);
    assert_eq!(beside, "", "nothing waited");
}

/// Two commands at once make two changes, and Home gets both, once each.
#[test]
fn many_at_once_without_home_lose_nothing() {
    let joined = Joined::new("editor");
    joined.ok(&["list"]);
    joined.homes.0.reachable(false);
    let started: Vec<_> = (0..6)
        .map(|at| {
            let mut add = joined
                .homes
                .0
                .ready("laptop", &["add", "-t", &format!("n{at}")]);
            add.current_dir(&joined.worktree).stdout(Stdio::null());
            add.stderr(Stdio::null()).spawn().expect("start")
        })
        .collect();
    for mut add in started {
        assert!(add.wait().expect("end").success());
    }
    joined.homes.0.reachable(true);
    let both: Vec<_> = (0..2)
        .map(|_| {
            let mut list = joined.homes.0.ready("laptop", &["list"]);
            list.current_dir(&joined.worktree).stdout(Stdio::null());
            list.stderr(Stdio::null()).spawn().expect("start")
        })
        .collect();
    for mut list in both {
        assert!(list.wait().expect("end").success());
    }
    let home = joined.home();
    let mut titles: Vec<_> = home.tasks().iter().map(|it| it.title.clone()).collect();
    titles.sort();
    let new = ["n0", "n1", "n2", "n3", "n4", "n5"];
    assert_eq!(titles, [&["first"][..], &new, &["on the desk"]].concat());
}

/// What a worker may not see is not on its disk either, whatever its commands show.
#[test]
fn a_worker_keeps_only_its_own_tasks_and_what_they_wait_for() {
    let joined = Joined::new("worker");
    let machine = joined.homes.credentials().machine();
    let secret = "/HOME/secret";
    joined.homes.0.change("board", |state| {
        let own = add(state, "for the laptop", project("/HOME/app"));
        add(state, "what it waits for", project("/HOME/app"));
        add(state, "a hidden plan", project(secret));
        state
            .register_environment(&machine, "laptop")
            .expect("name");
        state.set_task_env(own, Some(machine)).expect("env");
        state.set_after(own, &[4]).expect("after");
    });
    joined.ok(&["list", "--all"]);
    let mirror = joined.kept("mirror.json");
    for seen in ["for the laptop", "what it waits for"] {
        assert!(mirror.contains(seen), "{seen}: {mirror}");
    }
    for hidden in ["first", "on the desk", "a hidden plan", secret] {
        assert!(!mirror.contains(hidden), "{hidden}: {mirror}");
    }
    // Without Home it is told no more, and may do no more.
    joined.homes.0.reachable(false);
    joined.ok(&["status", "T3", "review", "--done", "all of it"]);
    for args in [&["add", "-t", "mine"][..], &["edit", "T4", "-t", "theirs"]] {
        let output = joined.at(&joined.worktree, args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
    }
    let kept = [joined.kept("mirror.json"), joined.kept("outbox.jsonl")].concat();
    assert!(!kept.contains("a hidden plan"), "{kept}");
    joined.homes.0.reachable(true);
    joined.ok(&["list"]);
    assert_eq!(joined.task(3).status, HumanStatus::Review);
}
