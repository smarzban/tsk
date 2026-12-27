//! The board verbs on a machine that joined a Home, end to end: the real binary there, and the real
//! `tsk serve --stdio` behind a stand-in `ssh`. What counts is what Home's own `tsk.json` says.

use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;

use serde_json::Value;
use tsk_tui::domain::{DomainState, HumanStatus, Task, TaskScope};

use crate::cli_serve::Homes;
use crate::machines::{add, project, refused, said, text, WAIT};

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

    /// Nothing of the board is kept on the laptop.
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
        files.sort();
        assert_eq!(files, ["home.json"]);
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
        &["trash", "list"],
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

/// Nothing is kept for later, and nothing is made up from an older copy.
#[test]
fn a_home_out_of_reach_is_said_and_nothing_is_saved() {
    let joined = Joined::new("editor");
    std::fs::write(joined.homes.0 .0.join("board-is-off"), "").expect("off");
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
    std::fs::remove_file(joined.homes.0 .0.join("board-is-off")).expect("on");
    joined.refused(&["list"], "revoked");
}

#[test]
fn a_watch_hears_of_a_change_made_at_home() {
    let joined = Joined::new("editor");
    let mut watch = joined.homes.0.ready("laptop", &["watch", "--once", "T1"]);
    let mut watch = watch
        .current_dir(&joined.worktree)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("watch");
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(watch.try_wait().expect("running"), None, "it waits");
    // What was changed before it had looked is no news to it. A loaded machine may take longer
    // than that to start it, so there is another change until it ends.
    let mut statuses = ["started", "ready"].into_iter().cycle();
    crate::machines::eventually("the watch ends", || {
        let status = statuses.next().expect("one of two");
        joined.homes.0.ok(&["status", "T1", status]);
        std::thread::sleep(Duration::from_millis(300));
        watch.try_wait().expect("running").is_some()
    });
    let output = watch.wait_with_output().expect("output");
    assert!(said(&output, &["watch"]).contains("T1"));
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

/// The board itself, as a person has it: the real binary in a terminal of the laptop.
#[test]
fn the_board_in_a_terminal_of_a_joined_machine_is_the_one_of_home() {
    use crate::pty::{scratch_root, Session};
    let joined = Joined::new("editor");
    let there = joined.homes.0 .0.join("laptop");
    let (home, state) = (there.join("home"), there.join("state"));
    let path = format!("{}:/usr/bin:/bin", joined.homes.0 .0.join("bin").display());
    let envs = [
        ("HOME", home.as_os_str()),
        ("TSK_STATE_DIR", state.as_os_str()),
        ("PATH", path.as_ref()),
    ];
    let mut board = Session::spawn(
        scratch_root("joined"),
        Path::new(&joined.worktree),
        &[],
        &envs,
        30,
        100,
    );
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
    crate::machines::eventually("saved at Home", || made(&joined.home()).is_some());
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
