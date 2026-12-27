//! Agents on another machine end to end: the real binary on Home and on the runner, each with a
//! home and a state directory of its own. `ssh` and `herdr` are stand-ins; git, the launchers, the
//! signatures and the agent are real.

use std::process::{Child, Output, Stdio};

use serde_json::json;
use tsk_tui::domain::HumanStatus;

use crate::cli_serve::Homes;
use crate::machines::{eventually, refused, said, text};
use crate::pty::run_with_tty_stdin_and_piped_output;

/// Home is `board`. `laptop` is an editor's machine that runs agents for it.
struct Rig {
    homes: Homes,
    /// Where the laptop has the project.
    repo: String,
}

/// `tsk runner start`, stopped with the test.
struct Runner(Child);

impl Drop for Runner {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Rig {
    fn new() -> Self {
        Self::with("editor")
    }

    fn with(role: &str) -> Self {
        let homes = Homes::new();
        let world = &homes.0;
        // A test may have it take its time.
        let slow = "#!/bin/sh\nwhile [ -e \"$HOME/holds\" ]; do sleep 0.02; done\n";
        let herdr = [slow, include_str!("support/herdr-machine.sh")].concat();
        crate::stub::write_stub(&world.0.join("bin").join("herdr"), &herdr, 0o755);
        let agent = "echo \"$TSK_AGENT\" >>\"$HOME/starts\"\nfor last; do :; done\n\
                     printf '%s' \"$last\" >\"$HOME/prompt\"\n";
        std::fs::write(world.0.join("agent"), agent).expect("agent");
        let app = world.repository("board", "app", None);
        let repo = world.repository("laptop", "app", None);
        world.git("laptop", &repo, &["branch", "trunk"]);
        homes.paired(role);
        for title in ["first", "second", "third"] {
            world.ok(&["add", "-p", &app, "-t", title]);
        }
        let agent = ["--assignee", "claude", "--env", "laptop", "--base", "trunk"];
        let config = "[agent.claude]\ncommand = [\"never-on-home\"]\n";
        std::fs::write(world.state("board").join("config.toml"), config).expect("config");
        // Home knows the laptop once it looked at the board.
        said(&homes_on_laptop(&homes, &["list"]), &["list"]);
        for task in ["T2", "T3"] {
            world.ok(&[&["edit", task], &agent[..]].concat());
            world.ok(&["edit", task, "--after", "T1"]);
            world.ok(&["status", task, "ready"]);
        }
        Self { homes, repo }
    }

    fn laptop(&self, args: &[&str]) -> Output {
        homes_on_laptop(&self.homes, args)
    }

    fn laptop_ok(&self, args: &[&str]) -> String {
        said(&self.laptop(args), args)
    }

    fn settings(&self, runner: &str) {
        let world = &self.homes.0;
        let config = format!(
            "[runner]\n{runner}\n[serve]\nallowed_roots = [\"{}\"]\n\
             [agent.claude]\ncommand = [\"/bin/sh\", \"{}\"]\n",
            world.0.join("laptop").display(),
            world.0.join("agent").display()
        );
        std::fs::write(world.state("laptop").join("config.toml"), config).expect("config");
    }

    /// A code that has the laptop run agents, made at a terminal of Home.
    fn runner_code(&self) -> String {
        let args = ["serve", "pair", "--name", "laptop", "--runner"];
        let root = self.homes.0 .0.join("board");
        let output = run_with_tty_stdin_and_piped_output(&root, &root, &args, 24, 80);
        let shown = said(&output, &args);
        let code = shown.lines().find(|line| line.starts_with("  "));
        code.unwrap_or_else(|| panic!("{shown}")).trim().to_string()
    }

    fn typing(&self, args: &[&str], typed: &str) -> Output {
        use std::io::Write;
        let mut command = self.homes.0.ready("laptop", args);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("run tsk");
        let _ = writeln!(child.stdin.take().expect("stdin"), "{typed}");
        child.wait_with_output().expect("end")
    }

    /// Everything a person says on the laptop before it runs agents.
    fn set_up(&self) {
        let enroll = ["runner", "enroll"];
        said(&self.typing(&enroll, &self.runner_code()), &enroll);
        let key = self.homes.0.ok(&["approve", "--key"]);
        self.laptop_ok(&["runner", "trust", key.trim()]);
        let place = self.laptop_ok(&["runner", "project", "app", &self.repo]);
        assert!(place.contains(&self.repo), "{place}");
        self.settings("enabled = true\nconfirm = false");
    }

    fn start(&self) -> Runner {
        let mut command = self
            .homes
            .0
            .ready("laptop", &["runner", "start", "--host", "herdr"]);
        command
            .env("SHELL", "/bin/sh")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let runner = Runner(command.spawn().expect("start"));
        let state = self.homes.0.state("board");
        eventually("the runner is connected", || {
            std::fs::read_dir(&state)
                .expect("state")
                .flatten()
                .any(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with("runner-door-")
                })
        });
        runner
    }

    fn at_home(&self, file: &str) -> String {
        let path = self.homes.0 .0.join("laptop/home").join(file);
        std::fs::read_to_string(path).unwrap_or_default()
    }

    fn starts(&self) -> usize {
        self.at_home("starts").lines().count()
    }

    fn status(&self, number: u64) -> HumanStatus {
        let board = self.homes.0.load("board");
        board.task_by_number(number).expect("task").status
    }

    fn approval(&self, task: &str) -> serde_json::Value {
        let list = self.homes.0.json(&["list", task]);
        list[0].get("approval").cloned().unwrap_or(json!(null))
    }
}

fn homes_on_laptop(homes: &Homes, args: &[&str]) -> Output {
    homes.0.ready("laptop", args).output().expect("run tsk")
}

/// An editor finishes what two tasks wait for. The one that the owner approved is launched on the
/// laptop right then, by the laptop's own profile. The other stays ready until it is approved too.
#[test]
fn an_editor_moves_on_only_what_the_owner_approved_for_another_machine() {
    let rig = Rig::new();
    rig.set_up();
    let _runner = rig.start();
    let world = &rig.homes.0;
    assert_eq!(rig.approval("T2"), json!("needed"));
    let said = world.ok(&["approve", "T2"]);
    assert!(said.contains("approved T2 for laptop"), "{said}");
    // Edited since, so that word is about another task.
    world.ok(&["edit", "T2", "--notes", "Greet everyone"]);
    assert_eq!(rig.approval("T2"), json!("needed"));
    world.ok(&["approve", "T2"]);
    assert_eq!(rig.approval("T2"), json!("approved"));
    assert_eq!((rig.starts(), rig.status(2)), (0, HumanStatus::Ready));

    // The launch goes on after the command that caused it.
    world.outlives_ssh();
    let done = rig.laptop_ok(&["status", "T1", "done"]);
    assert!(done.contains("T3 left ready"), "{done}");
    eventually("T2 runs on the laptop", || {
        let board = world.load("board");
        let task = board.task_by_number(2).expect("task");
        task.dispatch.as_ref().is_some_and(|run| run.env.is_some())
    });
    assert_eq!((rig.starts(), rig.status(2)), (1, HumanStatus::Started));
    let prompt = rig.at_home("prompt");
    assert!(prompt.contains("The owner approved T2"), "{prompt}");
    assert!(prompt.contains("Greet everyone"), "{prompt}");
    assert_eq!(rig.at_home("starts"), "claude\n");
    assert_eq!(rig.status(3), HumanStatus::Ready);

    // The editor cannot give the word, nor can an agent on Home.
    refused(&rig.laptop(&["approve", "T3"]), "no-key");
    let mut agent = world.ready("board", &["approve", "T3"]);
    refused(
        &agent.env("TSK_AGENT", "claude").output().expect("run"),
        "owner-only",
    );
    assert_eq!((rig.starts(), rig.status(3)), (1, HumanStatus::Ready));

    let said = world.ok(&["approve", "T3"]);
    assert!(said.contains("T3 dispatched to @claude"), "{said}");
    assert_eq!((rig.starts(), rig.status(3)), (2, HumanStatus::Started));

    // The worktree is there, and goes there.
    let worktree = world
        .load("board")
        .task_by_number(3)
        .expect("task")
        .dispatch
        .clone();
    let worktree = worktree.expect("dispatched").worktree;
    assert!(std::path::Path::new(&worktree).exists());
    world.ok(&["clean", "T3"]);
    assert!(!std::path::Path::new(&worktree).exists());
}

/// The process on Home that launches for an editor ends in the middle of it, as when that
/// machine is turned off. One agent runs in the end, and only once somebody asks for it again.
#[test]
fn a_launch_that_home_did_not_see_the_end_of_is_picked_up_once() {
    let rig = Rig::new();
    rig.set_up();
    let _runner = rig.start();
    let world = &rig.homes.0;
    world.ok(&["approve", "T2"]);
    let holds = world.0.join("laptop/home/holds");
    std::fs::write(&holds, "").expect("hold");
    rig.laptop_ok(&["status", "T1", "done"]);
    // It ended with the `ssh` of that command. Whatever is left of it ends here.
    let server = std::fs::read_to_string(world.0.join("board-serves")).expect("a server");
    let mut kill = std::process::Command::new("/bin/kill");
    let _ = kill
        .args(["-KILL", server.trim()])
        .stderr(Stdio::null())
        .status();
    std::fs::remove_file(holds).expect("go on");
    let record = || {
        let board = world.load("board");
        board.task_by_number(2).expect("task").dispatch.clone()
    };
    eventually("the laptop finishes the launch", || rig.starts() == 1);
    assert_eq!((record(), rig.status(2)), (None, HumanStatus::Started));

    // Refused for as long as the laptop is at it, and then it is the launch of before.
    eventually("the launch is found", || {
        world.tsk(&["dispatch", "T2"]).status.success()
    });
    let run = record().expect("on record");
    assert!(std::path::Path::new(&run.worktree).exists());
    assert_eq!((rig.starts(), rig.status(2)), (1, HumanStatus::Started));
}

/// The owner signs on a device of theirs. Home has no key, passes on what was signed, and launches it.
#[test]
fn the_owner_approves_on_a_device_and_home_never_has_the_key() {
    let rig = Rig::with("owner");
    rig.set_up();
    let world = &rig.homes.0;
    // One that was made here, in place of the one on Home.
    refused(&rig.laptop(&["approve", "T2"]), "no-key");
    let key = rig.laptop_ok(&["approve", "--key"]);
    rig.laptop_ok(&["runner", "trust", key.trim()]);
    std::fs::remove_file(world.state("board").join("owner-key.json")).expect("no key on Home");
    world.ok(&["edit", "T2", "--clear-after"]);
    let _runner = rig.start();
    // Nobody can sign it on Home, and an approval does not wait for Home.
    let output = world.tsk(&["dispatch", "T2"]);
    refused(&output, "not-approved");
    world.reachable(false);
    refused(&rig.laptop(&["approve", "T2"]), "home-unreachable");
    world.reachable(true);
    assert_eq!((rig.starts(), rig.approval("T2")), (0, json!("needed")));

    let said = rig.laptop_ok(&["approve", "T2"]);
    assert!(said.contains("approved T2 for laptop"), "{said}");
    // It waited for nothing, so its start is a word of its own.
    assert_eq!((rig.starts(), rig.status(2)), (0, HumanStatus::Ready));
    world.ok(&["dispatch", "T2"]);
    assert_eq!((rig.starts(), rig.status(2)), (1, HumanStatus::Started));
    let shown = world.json(&["list", "T2"]);
    assert_eq!(shown[0].get("approval"), None, "used up");
}

/// Nothing runs before a person on the laptop said all of it, and each step names the next.
#[test]
fn a_machine_runs_no_agents_before_its_person_turned_that_on() {
    let rig = Rig::new();
    let start = ["runner", "start"];
    refused(&rig.laptop(&start), "not-enrolled");
    // A code for a new device is none for this, and the other way round.
    let output = rig.typing(&["runner", "enroll"], &rig.homes.code("other", "worker"));
    refused(&output, "other-code");
    let output = rig
        .homes
        .join(&["--ssh", "board", "--replace"], &rig.runner_code());
    refused(&output, "runner-code");
    let shown = rig.typing(&["runner", "enroll"], &rig.runner_code());
    let shown = said(&shown, &["runner", "enroll"]);
    for next in [
        "tsk runner trust",
        "tsk runner project",
        "allowed_roots",
        "enabled = true",
    ] {
        assert!(shown.contains(next), "{next}: {shown}");
    }
    refused(&rig.laptop(&start), "runner-off");
    rig.settings("enabled = true");
    // It asks by itself, and there is no terminal here.
    refused(&rig.laptop(&start), "needs-terminal");
    let standing = rig.laptop_ok(&["runner", "status", "--json"]);
    let standing: serde_json::Value = serde_json::from_str(&standing).expect("json");
    assert_eq!(standing["enrolled"], true);
    assert_eq!(standing["confirm"], true);
    assert_eq!(standing["keys"], json!([]));

    rig.homes.0.ok(&["serve", "revoke", "laptop", "--runner"]);
    rig.settings("enabled = true\nconfirm = false");
    refused(&rig.laptop(&start), "no-runner");
    // It is still a device of the board.
    rig.laptop_ok(&["list"]);
}

/// The branches are on the laptop, and only it can tell: to Home, and to itself through Home.
#[test]
fn a_base_is_looked_up_on_the_runner_and_taken_without_it() {
    let rig = Rig::new();
    rig.set_up();
    let world = &rig.homes.0;
    let base = |of: u64| {
        world
            .load("board")
            .task_by_number(of)
            .expect("task")
            .base
            .clone()
    };
    world.ok(&["edit", "T2", "--base", "later"]);
    rig.laptop_ok(&["edit", "T3", "--base", "later"]);
    assert_eq!(
        (base(2), base(3)),
        (Some("later".into()), Some("later".into()))
    );

    let _runner = rig.start();
    let edit = |task: &'static str, base: &'static str| ["edit", task, "--base", base];
    for (output, who) in [
        (world.tsk(&edit("T2", "nope")), "Home"),
        (rig.laptop(&edit("T3", "nope")), "the laptop"),
    ] {
        let why = refused(&output, "unknown-base");
        assert!(
            why.contains("laptop: unknown base branch nope"),
            "{who}: {why}"
        );
    }
    world.ok(&edit("T2", "trunk"));
    rig.laptop_ok(&edit("T3", "trunk"));
    assert_eq!(
        (base(2), base(3)),
        (Some("trunk".into()), Some("trunk".into()))
    );
}

/// Without the runner nothing is launched, and nothing is kept for when it is back.
#[test]
fn a_dispatch_to_a_runner_that_is_away_is_refused_and_forgotten() {
    let rig = Rig::new();
    rig.set_up();
    let world = &rig.homes.0;
    world.ok(&["edit", "T2", "--clear-after"]);
    let away = refused(&world.tsk(&["dispatch", "T2"]), "unreachable");
    assert!(away.contains("tsk runner start"), "{away}");
    let runner = rig.start();
    world.ok(&["list"]);
    assert_eq!((rig.starts(), rig.status(2)), (0, HumanStatus::Ready));
    world.ok(&["dispatch", "T2"]);
    assert_eq!(rig.starts(), 1);
    drop(runner);
    eventually("Home sees that it is gone", || {
        let again = world.tsk(&["dispatch", "T2", "--again"]);
        text(&again.stderr).contains("unreachable")
    });
    assert_eq!(rig.starts(), 1);
}
