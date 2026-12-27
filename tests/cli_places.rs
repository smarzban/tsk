//! Where a task is and where it runs, on one machine with a store of its own: the real binary in
//! real repositories and worktrees, and tasks that name other machines.

use std::path::Path;
use std::process::Output;

use serde_json::{json, Value};
use tsk_tui::domain::{AgentHost, Dispatch, EnvId, HumanStatus, TaskScope};

use crate::cli_serve::Homes;
use crate::machines::{add, project, refused, said, World, WAIT};
use crate::pty::{scratch_root, Session};

const ORIGIN: &str = "git@github.com:acme/app.git";

fn at(world: &World, directory: &str, args: &[&str]) -> Output {
    let mut command = world.ready("board", args);
    command.current_dir(directory).output().expect("run tsk")
}

/// An agent's worktree is in a hidden directory, and its work belongs to the repository.
#[test]
fn a_command_in_a_hidden_worktree_is_in_the_project_of_its_repository() {
    let world = World::new();
    let app = world.repository("board", "repo", Some(ORIGIN));
    let other = world.repository("board", "other", None);
    let worktree = world.0.join("board/home/.t3/worktrees/repo/wt");
    let inside = worktree.join("src/deep");
    let worktree = worktree.to_str().expect("utf-8");
    world.git(
        "board",
        &app,
        &["worktree", "add", "-q", "-b", "wt", worktree],
    );
    std::fs::create_dir_all(&inside).expect("directory");
    let inside = inside.to_str().expect("utf-8");
    for (directory, title) in [(&*app, "from the clone"), (&*other, "elsewhere")] {
        let args = ["add", "-t", title];
        said(&at(&world, directory, &args), &args);
    }

    for (number, directory) in [(3, worktree), (4, inside)] {
        let listed = said(&at(&world, directory, &["list"]), &["list"]);
        assert!(
            listed.contains("from the clone") && !listed.contains("elsewhere"),
            "{directory}: {listed}"
        );
        let title = format!("task {number}");
        let args = ["add", "-t", &title];
        said(&at(&world, directory, &args), &args);
        let board = world.load("board");
        let task = board.task_by_number(number).expect("task");
        assert_eq!((&*task.title, &task.scope), (&*title, &project(&app)));
    }

    let state = world.state("board");
    let mut capture = Session::spawn(
        scratch_root("places"),
        Path::new(worktree),
        &["capture"],
        &[("TSK_STATE_DIR", state.as_os_str())],
        30,
        100,
    );
    capture.output_until("cancel");
    capture.send(b"captured there");
    capture.output_until("captured there");
    capture.send(b"\x1b[13;2u");
    assert!(capture.wait_exit(WAIT).success());
    let board = world.load("board");
    let task = board.task_by_number(5).expect("task");
    assert_eq!(task.title, "captured there");
    assert_eq!(task.scope, project(&app));
    let scopes = board.tasks().iter().map(|task| match &task.scope {
        TaskScope::Project { path } => path.as_str(),
        TaskScope::Global => "desk",
    });
    let scopes: std::collections::BTreeSet<&str> = scopes.collect();
    assert_eq!(scopes, [&*app, &*other].into(), "no project of its own");
}

/// A project can be told which directories here are it, and a new one be made of a directory.
#[test]
fn a_directory_is_linked_to_a_project_and_made_one() {
    let world = World::new();
    let app = world.repository("board", "app", None);
    let clone = world.repository("board", "app-clone", Some(ORIGIN));
    let new = world.repository("board", "new", Some("https://example.com/acme/new.git"));
    let args = ["add", "-t", "first"];
    said(&at(&world, &app, &args), &args);

    let args = ["project", "link", "app"];
    said(&at(&world, &clone, &args), &args);
    let checkouts = |key: &str| {
        let board = world.load("board");
        let record = board.projects().get(key).cloned().expect("a record");
        let here = record.local_checkouts.iter().map(|it| it.path.clone());
        let origin = record.origin.map(|origin| origin.repository.to_string());
        (here.collect::<Vec<_>>(), origin)
    };
    let origin = |it: &str| Some(it.to_string());
    let (there, of) = checkouts(&app);
    assert!(there.contains(&clone), "{there:?}");
    assert_eq!(of, origin("github.com/acme/app"));
    let args = ["add", "-t", "from the other clone"];
    said(&at(&world, &clone, &args), &args);
    let scope = |number: u64| {
        let board = world.load("board");
        board.task_by_number(number).expect("task").scope.clone()
    };
    assert_eq!(scope(2), project(&app));

    let said_so = world.ok(&["project", "add", "Fresh", &new]);
    assert!(said_so.contains("Fresh"), "{said_so}");
    let board = world.load("board");
    let fresh = board.project_with_title("Fresh", None).expect("a project");
    assert!(fresh.starts_with("tsk-proj://"), "{fresh}");
    let kept = (vec![new.clone()], origin("example.com/acme/new"));
    assert_eq!(checkouts(fresh), kept);
    let args = ["add", "-t", "in the new one"];
    said(&at(&world, &new, &args), &args);
    assert_eq!(scope(3), project(fresh));

    let before = world.load("board");
    for (args, code) in [
        (&["project", "add", "Again", &new][..], "checkout-taken"),
        (&["project", "add", "Again", &clone], "checkout-taken"),
        (&["project", "link", "app", &new], "checkout-taken"),
        (&["project", "link", "nothing", &new], "unknown-project"),
        (
            &["project", "link", "app", "/no/such/place"],
            "invalid-path",
        ),
    ] {
        world.refused(args, code);
    }
    let after = world.load("board");
    assert_eq!(after.projects(), before.projects());
}

fn machine(id: &str) -> EnvId {
    EnvId::parse(id).expect("id")
}

/// A board that knows the machines `box` and `gpu`.
fn with_machines() -> World {
    let world = World::new();
    world.change("board", |state| {
        for (id, name) in [("box-1", "box"), ("gpu-2", "gpu")] {
            let known = state.register_environment(&machine(id), name);
            known.expect("name");
        }
    });
    world
}

/// The numbers of the tasks that a list with `args` has.
fn numbers(world: &World, args: &[&str]) -> Vec<u64> {
    let rows = world.json(&[&["list", "--all"], args].concat());
    let rows = rows.as_array().expect("rows").iter();
    let mut numbers: Vec<u64> = rows
        .map(|row| row["number"].as_u64().expect("number"))
        .collect();
    numbers.sort_unstable();
    numbers
}

#[test]
fn one_title_here_and_there_is_two_tasks() {
    let world = with_machines();
    let here = ["add", "-t", "Fix it", "--desk"];
    let there = [&here[..], &["--env", "box"]].concat();
    for outcome in ["created", "existing"] {
        for (args, number, env) in [(&here[..], 1, Value::Null), (&there, 2, json!("box"))] {
            let added = world.json(args);
            assert_eq!(added["outcome"], outcome, "{args:?}");
            assert_eq!((&added["number"], &added["env"]), (&json!(number), &env));
        }
    }
    let nowhere = ["add", "-t", "x", "--desk", "--env", "nowhere"];
    world.refused(&nowhere, "unknown-environment");
    assert_eq!(world.load("board").tasks().len(), 2);
}

#[test]
fn where_a_task_runs_is_set_cleared_and_listed() {
    let world = with_machines();
    world.change("board", |state| {
        for title in ["one", "two", "three"] {
            add(state, title, TaskScope::Global);
        }
    });
    world.ok(&["edit", "T1", "T2", "--env", "box"]);
    world.ok(&["edit", "T3", "--env", "gpu"]);
    assert_eq!(numbers(&world, &["--env", "box"]), [1, 2]);
    assert_eq!(numbers(&world, &["--env=gpu"]), [3]);
    assert!(numbers(&world, &["--env", "gpu", "--status", "done"]).is_empty());
    assert_eq!(numbers(&world, &["--env", "box-1"]), [1, 2], "by its id");
    assert!(world.ok(&["list", "T2"]).contains("env box"));

    let cleared = world.json(&["edit", "T2", "--clear-env"]);
    assert_eq!(cleared["updated"], json!(["env"]));
    assert_eq!(cleared["env"], Value::Null);
    let before = world.load("board");
    world.ok(&["edit", "T2", "--clear-env"]);
    world.ok(&["edit", "T1", "--env", "box"]);
    let after = world.load("board");
    assert_eq!(after.tasks(), before.tasks(), "it was so already");
    assert_eq!(numbers(&world, &["--env", "box"]), [1]);

    world.refused(&["edit", "T1", "--env", "nowhere"], "unknown-environment");
    let nowhere = ["list", "--all", "--env", "nowhere"];
    world.refused(&nowhere, "unknown-environment");
    assert_eq!(world.load("board").tasks(), before.tasks());
}

/// Its tasks stay its own when a machine is no device any more.
#[test]
fn the_tasks_of_a_revoked_device_are_listed_by_its_id() {
    let homes = Homes::new();
    homes.0.change("board", |state| {
        add(state, "here", TaskScope::Global);
        add(state, "there", TaskScope::Global);
    });
    let own = homes.paired("worker").machine();
    // It is known once it came by.
    let args = ["list", "--all"];
    let mut laptop = homes.0.ready("laptop", &args);
    said(&laptop.output().expect("run tsk"), &args);
    homes.0.ok(&["edit", "T2", "--env", "laptop"]);
    assert_eq!(numbers(&homes.0, &["--env", "laptop"]), [2]);
    homes.0.ok(&["serve", "revoke", "laptop"]);
    let gone = homes.0.tsk(&["list", "--all", "--env", "laptop"]);
    refused(&gone, "unknown-environment");
    assert_eq!(numbers(&homes.0, &["--env", own.as_str()]), [2]);
}

/// Where a task runs stays with its dispatch until that is cleaned up. A set is refused whole.
#[test]
fn a_dispatched_task_stays_on_its_machine_until_it_is_cleaned_up() {
    let world = with_machines();
    world.change("board", |state| {
        let busy = add(state, "busy", TaskScope::Global);
        let record = Dispatch {
            argv: vec!["claude".into()],
            worktree: "/wt".into(),
            branch: "tsk/t1".into(),
            base: None,
            base_ref: None,
            base_commit: None,
            base_remote: None,
            host: AgentHost::Herdr,
            session: "w1".into(),
            at: std::time::SystemTime::now(),
            cleaned: false,
            env: None,
            operation_id: None,
        };
        state.record_dispatch(busy, record).expect("dispatch");
        add(state, "free", TaskScope::Global);
    });
    let before = world.load("board");
    for args in [
        &["edit", "T1", "--env", "box"][..],
        &["edit", "T2", "T1", "--env", "box"],
    ] {
        let said = refused(&world.tsk(args), "active-dispatch");
        assert!(said.contains("T1: clean up the active dispatch"), "{said}");
        let now = world.load("board");
        assert_eq!(now.tasks(), before.tasks(), "{args:?} changed nothing");
    }
    world.change("board", |state| {
        let busy = state.task_by_number(1).expect("T1").id;
        let cleaned = tsk_tui::domain::CleanupOutcome::Removed;
        state.record_dispatch_cleaned(busy, cleaned).expect("clean");
        state.set_status(busy, HumanStatus::Open).expect("open");
    });
    world.ok(&["edit", "T2", "T1", "--env", "box"]);
    assert_eq!(numbers(&world, &["--env", "box"]), [1, 2]);
}
