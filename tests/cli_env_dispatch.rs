//! Dispatches on a linked machine, end to end: the real binary on both sides, real git, and the
//! real launcher starting the agent. Only `ssh`, Herdr, gh and the agent are stand-ins.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use serde_json::Value;
use tsk_tui::domain::{Dispatch, DomainState, EnvId, HumanStatus, Task};

use crate::cli_env::over_ssh::{appears, dispatch, git};
use crate::cli_env::{text, World, WAIT};
use crate::pty;

/// The remote agent: notes that it started, in what environment and with which prompt.
const AGENT: &str = r#"#!/bin/sh
{
  echo "agent=$TSK_AGENT"
  echo "state=$TSK_STATE_DIR"
  echo "endpoint=$TSK_ENDPOINT"
  echo "cwd=$(pwd -P)"
} >>"$HOME/agent-starts"
printf '%s\n' "$@" >"$HOME/agent-args"
if [ -e "$HOME/agent-does" ]; then . "$HOME/agent-does"; fi
"#;

/// `git` there: `$HOME/on-git`, when a test left one, runs before each call. `$GIT` is the one
/// these tests run with.
const GIT: &str = r#"#!/bin/sh
if [ -e "$HOME/on-git" ]; then . "$HOME/on-git"; fi
exec '$GIT' "$@"
"#;

const HERDR: &str = include_str!("support/herdr-machine.sh");

/// gh there: one pull request of the branch asked for, which `gh pr merge` merges.
const GH: &str = r#"#!/bin/sh
echo "$*" >>"$HOME/gh-calls"
case "$1 $2" in
"pr view")
  state=OPEN
  if [ -e "$HOME/merged" ]; then state=MERGED; fi
  printf '{"number":42,"url":"https://example.com/sam/atlas/pull/42","state":"%s","headRefOid":"%s","baseRefName":"main"}\n' \
    "$state" "$(git rev-parse "refs/heads/$3")"
  ;;
"pr merge") touch "$HOME/merged" ;;
*) echo '{}' ;;
esac
"#;

/// Ends `tsk env serve` where it stands, as a reboot there would.
const KILL: &str = "rm \"$HOME/on-$KILLED\"\nkill -9 $PPID\n";

impl World {
    /// A board with the project Atlas, whose only checkout is on the linked machine `box`: Herdr,
    /// an `[agent.pi]` of its own and the repository are there, and none of it here. The board's
    /// own config names the agent too, with a command and a secret nobody may see there.
    fn with_atlas_there() -> (Self, EnvId) {
        let world = Self::with_ssh();
        let git = GIT.replace("$GIT", git().to_str().expect("utf-8"));
        for (name, script) in [("herdr", HERDR), ("git", &git), ("gh", GH), ("pi", AGENT)] {
            world.remote_program(name, script);
        }
        world.configure(
            "board",
            "[agent.pi]\ncommand = [\"the-boards-pi\"]\nenv = { TOKEN = \"boards-secret\" }\n",
        );
        world.configure(
            "box",
            &format!(
                "[serve]\nallowed_roots = [\"{}\"]\n\n[agent.pi]\ncommand = [\"pi\", \"--here\"]\nprompt = \"T{{number}} on {{branch}}\"\n",
                world.there("code").display()
            ),
        );
        world.clone_there("atlas");
        let env = world.link("box");
        let path = world.there("code/atlas");
        let path = path.to_str().expect("utf-8");
        world.ok(&["project", "add", "Atlas", "--env", "box", "--path", path]);
        (world, env)
    }

    /// A clone with one commit on `main`, and its origin beside it.
    fn clone_there(&self, name: &str) {
        let origin = self.there(&format!("origins/{name}"));
        let clone = self.there(&format!("code/{name}"));
        for path in [&origin, &clone] {
            std::fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        }
        let (from, to) = (
            origin.to_str().expect("utf-8"),
            clone.to_str().expect("utf-8"),
        );
        self.git_there(&["init", "--quiet", "-b", "main", from]);
        self.git_there(&[
            "-C",
            from,
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "first",
        ]);
        self.git_there(&["clone", "--quiet", from, to]);
    }

    /// [`Self::with_atlas_there`], with the task T1 of a project that is on both machines and a
    /// Herdr and an agent here too.
    fn with_mapper_on_both() -> Self {
        let (world, _) = Self::with_atlas_there();
        world.clone_there("mapper");
        let (there, here) = (world.there("code/mapper"), world.here("code/mapper"));
        std::fs::create_dir_all(here.parent().expect("parent")).expect("directory");
        let [there, here] = [&there, &here].map(|path| path.to_str().expect("utf-8"));
        world.git_there(&["clone", "--quiet", there, here]);
        for (name, script) in [("herdr", HERDR), ("pi", AGENT)] {
            crate::stub::write_stub(&world.0.join("bin").join(name), script, 0o755);
        }
        world.configure("board", &world.config().replace("the-boards-pi", "pi"));
        world.ok(&["add", "-t", "Ship it", "-p", here, "--assignee", "pi"]);
        world.ok(&["project", "link", here, "--env", "box", "--path", there]);
        world
    }

    /// [`Self::with_mapper_on_both`], where `event` of T1's first launch, here, was the last
    /// thing tsk saw. T1 is sent to `box` since.
    fn cut_off_here_then_sent_there(event: &str) -> Self {
        let world = Self::with_mapper_on_both();
        let kill = KILL.replace("$KILLED", event);
        std::fs::create_dir_all(world.here("home")).expect("home");
        std::fs::write(world.here(&format!("home/on-{event}")), kill).expect("hook");
        let cut = world.in_herdr(&["dispatch", "T1"]);
        assert_eq!(cut.status.code(), None, "killed: {}", stderr(&cut));
        assert_eq!(world.notes("board"), 1);
        world.ok(&["edit", "T1", "--env", "box"]);
        world
    }

    /// Run on the board, inside its own Herdr.
    fn in_herdr(&self, args: &[&str]) -> Output {
        let mut command = self.ready("board", args);
        command
            .env("HERDR_ENV", "1")
            .env("HERDR_WORKSPACE_ID", "w9");
        command.output().expect("run tsk")
    }

    fn here(&self, path: &str) -> PathBuf {
        self.0.join("board").join(path)
    }

    /// Wait until the agent there has its name, and its pane the label that goes with it: a
    /// process of its own does that, after the launch.
    fn named(&self) {
        eventually("the agent is named", || {
            self.there("home/herdr/w1/label").exists()
        });
    }

    /// Every program of the machine there that can change something from now on leaves a mark,
    /// which `quiet` looks for.
    fn watch_there(&self) {
        self.on_event("git", "echo \"git $*\" >>\"$HOME/touched\"\n");
        for log in ["gh-calls", "herdr/calls"] {
            let _ = std::fs::remove_file(self.there("home").join(log));
        }
    }

    fn quiet(&self, after: &str) {
        for log in ["touched", "gh-calls", "herdr/calls"] {
            let calls = std::fs::read_to_string(self.there("home").join(log));
            assert!(calls.is_err(), "{after}: {log}: {calls:?}");
        }
    }

    fn there(&self, path: &str) -> PathBuf {
        self.0.join("box").join(path)
    }

    fn git_there(&self, args: &[&str]) -> String {
        let output = self
            .command("box", "git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "{args:?}: {}",
            text(&output.stderr)
        );
        text(&output.stdout)
    }

    /// Branches of the repository there, but `main`.
    fn branches_there(&self) -> Vec<String> {
        let atlas = self.there("code/atlas");
        let atlas = atlas.to_str().expect("utf-8");
        self.git_there(&["-C", atlas, "branch", "--format=%(refname:short)"])
            .lines()
            .filter(|branch| *branch != "main")
            .map(str::to_string)
            .collect()
    }

    fn add_there(&self, title: &str) {
        self.ok(&["add", "-t", title, "-p", "Atlas", "--assignee", "pi"]);
    }

    /// Run `script` there at `event`: `git` before each call, `worktree`, `agent` or `prompt`
    /// after Herdr did that.
    fn on_event(&self, event: &str, script: &str) {
        std::fs::write(self.there("home").join(format!("on-{event}")), script).expect("hook");
    }

    /// Each time the agent started there, the environment it said it had.
    fn starts(&self) -> Vec<String> {
        self.starts_on("box")
    }

    fn starts_on(&self, machine: &str) -> Vec<String> {
        let log = self.0.join(machine).join("home/agent-starts");
        let log = std::fs::read_to_string(log).unwrap_or_default();
        log.split_inclusive("cwd=")
            .filter(|start| start.contains("agent="))
            .map(str::to_string)
            .collect()
    }

    fn herdr_calls(&self, verb: &str) -> usize {
        let log = std::fs::read_to_string(self.there("home/herdr/calls")).unwrap_or_default();
        log.lines().filter(|call| call.starts_with(verb)).count()
    }

    fn board_task(&self, number: u64) -> Task {
        let board = self.load("board");
        let tasks = board.tasks();
        let task = tasks.iter().find(|task| task.number == Some(number));
        Task::clone(task.expect("task"))
    }

    fn record(&self, number: u64) -> Dispatch {
        self.board_task(number).dispatch.expect("dispatched")
    }

    /// The launches under way or cut off, on either machine. A machine may let go of one while
    /// this looks.
    fn notes(&self, machine: &str) -> usize {
        let directory = self.state(machine).join("launching");
        let there = |found: std::io::Result<_>| match found {
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            found => Some(found.expect("read the notes")),
        };
        let Some(entries) = there(std::fs::read_dir(directory).map(Some)).flatten() else {
            return 0;
        };
        entries
            .map(|entry| entry.expect("read the notes").path())
            .filter(|path| path.extension().is_some_and(|kind| kind == "jsonl"))
            .filter(|path| {
                let size = std::fs::metadata(path).map(|note| note.len());
                match size {
                    Err(error) if error.kind() == ErrorKind::NotFound => false,
                    size => size.expect("read a note") > 0,
                }
            })
            .count()
    }

    /// The board on a terminal, outside every host.
    fn open_board(&self) -> pty::Session {
        let path = format!("{}:/usr/bin:/bin", self.0.join("bin").display());
        let (home, state) = (self.0.join("board/home"), self.state("board"));
        let envs = [
            ("PATH", path.as_ref()),
            ("HOME", home.as_os_str()),
            ("TSK_STATE_DIR", state.as_os_str()),
            (tsk_tui::git_base::STRETCH_DEADLINES_ENV, "1".as_ref()),
        ];
        // The session removes its root when it ends, and a test may open the board again.
        let root = self.0.join("terminal");
        std::fs::create_dir_all(&root).expect("terminal");
        pty::Session::spawn(root, &home, &[], &envs, 30, 100)
    }

    /// The board, on the task `Quartz` in the project Atlas.
    fn board_on_quartz(&self) -> pty::Session {
        let mut board = self.open_board();
        board.output_until("projects");
        board.send(b"3");
        board.output_until("PROJECT");
        board.send(b"j\r");
        board.output_until("Quartz");
        board
    }

    /// How many servers started over a link a test may cut still run there.
    fn serving(&self) -> usize {
        let names: Vec<_> = std::fs::read_dir(self.0.join("box"))
            .expect("box")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        let lines = |end: &str| {
            let ends = |name: &&std::ffi::OsString| name.to_string_lossy().ends_with(end);
            names.iter().filter(ends).count()
        };
        lines("-in") - lines("-over")
    }

    /// Nobody reaches the machine there, though what runs on it goes on.
    fn off(&self) {
        std::fs::write(self.0.join("box-is-off"), "").expect("off");
    }

    fn back(&self) {
        std::fs::remove_file(self.0.join("box-is-off")).expect("back");
    }
}

fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let asked = Instant::now();
    while !done() {
        assert!(asked.elapsed() < WAIT, "never: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// [`eventually`], while `board` goes on painting.
fn shown(board: &mut pty::Session, what: &str, mut done: impl FnMut() -> bool) {
    eventually(what, || {
        board.drain();
        done()
    });
}

fn stderr(output: &Output) -> String {
    text(&output.stderr)
}

/// The board is in no terminal host, has no such repository, and knows another command for the
/// agent. A login shell there sets a state directory of its own.
#[test]
fn a_task_there_is_dispatched_answered_merged_and_cleaned_up_there() {
    let (world, env) = World::with_atlas_there();
    world.on_login(
        "box",
        "[ -z \"$IN_PANE\" ] || export TSK_STATE_DIR=/nowhere TSK_AGENT=nobody TSK_ENDPOINT=/no\n",
    );
    world.add_there("Ship it");
    let dispatched = world.json(&["dispatch", "T1"]);
    assert_eq!(dispatched["number"], 1);

    let record = world.record(1);
    assert_eq!(record.env, Some(env));
    assert!(record.operation_id.is_some());
    assert_eq!(record.branch, "tsk/t1-ship-it");
    assert_eq!(record.argv, ["pi", "--here", "T1 on tsk/t1-ship-it"]);
    let worktree = world.there("state/worktrees/atlas/tsk-t1-ship-it");
    assert_eq!(Path::new(&record.worktree), worktree);
    assert_eq!(world.board_task(1).status, HumanStatus::Started);
    let state = world.state("box");
    assert_eq!(
        std::fs::read_to_string(world.there("home/agent-starts")).expect("started"),
        format!(
            "agent=pi\nstate={}\nendpoint={}\ncwd={}\n",
            state.display(),
            state.join("relay.sock").display(),
            worktree.display()
        )
    );
    let args = std::fs::read_to_string(world.there("home/agent-args")).expect("args");
    assert_eq!(args, "--here\nT1 on tsk/t1-ship-it\n");
    for file in ["state", "home"] {
        let secret = Command::new("grep")
            .args(["-rl", "boards-secret\\|the-boards-pi"])
            .arg(world.there(file))
            .output()
            .expect("grep");
        assert_eq!(text(&secret.stdout), "", "the board's profile stays there");
    }
    world.named();
    eventually("both machines let go of the launch", || {
        (world.notes("board"), world.notes("box")) == (0, 0)
    });
    // It runs, so a start changes nothing, and a second dispatch is refused.
    world.refused(&["dispatch", "T1"], "already-dispatched");
    world.ok(&["status", "T1", "ready"]);
    world.ok(&["status", "T1", "started"]);
    assert_eq!(world.starts().len(), 1);

    // Its question is answered, wherever the task is sent by then.
    let why = [
        "status",
        "T1",
        "blocked",
        "--why",
        "Which one?",
        "--on",
        "you",
    ];
    world.ok(&why);
    world.ok(&["edit", "T1", "--clear-env"]);
    let sent = world.json(&["reply", "T1", "The first", "--send"]);
    assert_eq!(sent["sent"], true, "{sent}");
    let prompts = || std::fs::read_to_string(world.there("home/herdr/prompts")).expect("prompts");
    assert_eq!(prompts(), "[tsk T1 reply] The first\n");
    world.ok(&["status", "T1", "started"]);
    assert!(prompts().contains("[tsk T1 unblocked]"), "{}", prompts());

    // Uncommitted work there is never thrown away.
    let work = worktree.join("work");
    std::fs::write(&work, "half done").expect("work");
    world.refused(&["clean", "T1"], "dirty-worktree");
    let at = worktree.to_str().expect("utf-8");
    world.git_there(&["-C", at, "add", "work"]);
    world.git_there(&["-C", at, "commit", "--quiet", "-m", "work"]);

    let done = world.ok(&["status", "T1", "done", "--merge"]);
    assert!(done.contains("pull request #42"), "{done}");
    let gh = std::fs::read_to_string(world.there("home/gh-calls")).expect("gh");
    assert!(gh.contains("pr merge tsk/t1-ship-it --merge"), "{gh}");
    assert!(!worktree.exists());
    assert!(!world.there("home/herdr/w1").exists());
    assert!(
        world.branches_there().is_empty(),
        "merged, so its branch went"
    );
    let task = world.board_task(1);
    assert_eq!(task.status, HumanStatus::Done);
    assert!(task.dispatch.expect("kept").cleaned);
}

/// The launcher gives the agent's own `tsk` its way to the board, past a login shell that sets
/// another store for it.
#[test]
fn an_agent_there_hands_its_task_back_to_the_board() {
    let (world, _) = World::with_atlas_there();
    world.on_login(
        "box",
        "[ -z \"$IN_PANE\" ] || export TSK_STATE_DIR=\"$HOME/other\"\n",
    );
    let hand_back = "tsk status 1 review --on you --done 'Opened it' >\"$HOME/handed\" 2>&1\n";
    std::fs::write(world.there("home/agent-does"), hand_back).expect("script");
    let _hub = world.hub();
    world.add_there("Ship it");
    world.ok(&["dispatch", "T1"]);
    let handed = std::fs::read_to_string(world.there("home/handed")).expect("it ran");
    // It is quicker than the launch it is part of, which then leaves its status alone.
    let task = world.board_task(1);
    assert_eq!(task.status, HumanStatus::Review, "{handed}");
    assert!(task.dispatch.is_some());
    let by = task.block.expect("a round").by;
    assert_eq!(by, "pi", "{handed}");
    assert!(!world.there("home/other").exists());
}

#[test]
fn a_gone_agent_there_is_relaunched_in_its_worktree() {
    let (world, _) = World::with_atlas_there();
    world.add_there("Ship it");
    world.ok(&["status", "T1", "started"]);
    let first = world.record(1);
    std::fs::remove_file(world.there("home/herdr/w1/agent")).expect("the agent ends");
    world.ok(&["status", "T1", "ready"]);
    world.refused(&["status", "T1", "started"], "agent-gone");
    world.ok(&["status", "T1", "started", "--again"]);
    let second = world.record(1);
    assert_eq!(
        (&second.worktree, &second.branch, &second.env),
        (&first.worktree, &first.branch, &first.env)
    );
    assert_ne!(second.operation_id, first.operation_id);
    assert_eq!(world.starts().len(), 2);
    assert_eq!(world.herdr_calls("worktree create"), 1);

    // Once cleaned up nothing is left to go back to: the branch is, for a new worktree.
    world.ok(&["clean", "T1"]);
    assert!(world.record(1).cleaned);
    world.refused(&["clean", "T1"], "already-cleaned");
    world.ok(&["dispatch", "T1", "--again"]);
    assert_eq!(world.starts().len(), 3);
    assert!(!world.record(1).cleaned);
}

/// The repository there has them, this machine has none.
#[test]
fn a_base_is_a_branch_of_the_repository_there() {
    let (world, _) = World::with_atlas_there();
    let atlas = world.there("code/atlas");
    let origin = world.there("origins/atlas");
    let at = |path: &Path| path.to_str().expect("utf-8").to_string();
    world.git_there(&["-C", &at(&origin), "checkout", "--quiet", "-b", "release"]);
    let commit = ["commit", "--quiet", "--allow-empty", "-m", "release"];
    world.git_there(&[&["-C", &at(&origin)][..], &commit].concat());
    // Pushed since, so only a fetch there finds it.
    let add = [
        "add",
        "-t",
        "Patch",
        "-p",
        "Atlas",
        "--assignee",
        "pi",
        "--base",
    ];
    world.ok(&[&add[..], &["origin/release"]].concat());
    let refused = world.refused(&["edit", "T1", "--base", "nope"], "unknown-base");
    assert!(refused.contains("unknown base branch nope"), "{refused}");
    let plan = r#"[{"title":"Planned","project":"Atlas","base":"nope"},{"title":"Fine","project":"Atlas","base":"main"}]"#;
    std::fs::write(world.0.join("plan.json"), plan).expect("plan");
    let file = at(&world.0.join("plan.json"));
    let planned = world.tsk(&["add", "--file", &file, "--json"]);
    let planned: Value = serde_json::from_slice(&planned.stdout).expect("result");
    assert_eq!(planned["failed"][0]["code"], "unknown-base", "{planned}");
    assert_eq!(planned["created"][0]["title"], "Fine", "{planned}");

    world.ok(&["dispatch", "T1"]);
    let record = world.record(1);
    let tip = world.git_there(&["-C", &at(&atlas), "rev-parse", "origin/release"]);
    assert_eq!(record.base_commit.as_deref(), Some(tip.trim()));

    world.off();
    let refused = world.refused(&["edit", "T1", "--base", "main"], "unknown-base");
    assert!(refused.contains("Could not resolve hostname"), "{refused}");
    world.back();
}

/// One machine is off. Nothing about its dispatch is known, so nothing about it changes.
#[test]
fn a_dispatch_on_a_machine_that_is_off_stays_as_it_is() {
    let (world, _) = World::with_atlas_there();
    world.add_there("Ship it");
    world.ok(&["dispatch", "T1"]);
    world.ok(&[
        "status",
        "T1",
        "blocked",
        "--why",
        "Which one?",
        "--on",
        "you",
    ]);
    let record = world.record(1);
    world.off();
    let reply = world.json(&["reply", "T1", "The first", "--send"]);
    assert_eq!(reply["sent"], false, "{reply}");
    // Neither gone nor relaunched: a plain start.
    world.ok(&["status", "T1", "started", "--again"]);
    assert_eq!(world.board_task(1).status, HumanStatus::Started);
    let clean = world.tsk(&["clean", "T1"]);
    assert_eq!(clean.status.code(), Some(1));
    assert!(
        stderr(&clean).contains("Could not resolve hostname"),
        "{}",
        stderr(&clean)
    );
    let merge = world.tsk(&["status", "T1", "done", "--merge"]);
    assert_eq!(merge.status.code(), Some(1), "{}", stderr(&merge));
    assert_eq!(world.board_task(1).status, HumanStatus::Started);
    assert_eq!(world.record(1), record);
    world.back();
    assert_eq!(world.starts().len(), 1);
    assert_eq!(world.herdr_calls("worktree create"), 1);
}

/// The server there dies at each stage of a launch. Asking again finds out what became of it:
/// whatever happened, one agent runs, in one worktree.
#[test]
fn a_launch_cut_off_at_any_stage_starts_one_agent() {
    // `git` is first asked before the launch is, and again as it begins.
    let before_launch = "n=$(cat \"$HOME/n\" 2>/dev/null || echo 0)\n\
                         echo $((n + 1)) >\"$HOME/n\"\n\
                         if [ $n -eq 1 ]; then rm \"$HOME/on-git\"; kill -9 $PPID; fi\n";
    for (stage, event, script, started) in [
        ("before the launch", "git", before_launch.to_string(), 0),
        (
            "after the worktree",
            "worktree",
            KILL.replace("$KILLED", "worktree"),
            0,
        ),
        (
            "after the agent",
            "agent",
            KILL.replace("$KILLED", "agent"),
            1,
        ),
    ] {
        let (world, _) = World::with_atlas_there();
        world.add_there("Ship it");
        world.on_event(event, &script);
        let cut = world.refused(&["dispatch", "T1"], "unreachable");
        assert!(cut.contains("dispatch again to find out"), "{stage}: {cut}");
        assert_eq!(world.starts().len(), started, "{stage}");
        assert_eq!(world.board_task(1).dispatch, None, "{stage}");
        assert_eq!(world.board_task(1).status, HumanStatus::Open, "{stage}");
        assert_eq!(world.notes("board"), 1, "{stage}: the request is kept");

        // Away, it cannot be asked, and nothing starts anywhere else.
        world.off();
        world.refused(&["dispatch", "T1"], "unreachable");
        assert_eq!(world.notes("board"), 1, "{stage}");
        world.back();

        let again = world.tsk(&["dispatch", "T1"]);
        assert_eq!(again.status.code(), Some(0), "{stage}: {}", stderr(&again));
        let warning = text(&again.stdout) + &stderr(&again);
        assert_eq!(
            warning.contains("launched nothing new"),
            started == 1,
            "{stage}: {warning}"
        );
        assert_eq!(world.starts().len(), 1, "{stage}");
        assert_eq!(world.herdr_calls("worktree create"), 1, "{stage}");
        assert_eq!(world.branches_there(), ["tsk/t1-ship-it"], "{stage}");
        let record = world.record(1);
        assert!(Path::new(&record.worktree).exists(), "{stage}");
        assert_eq!(record.session, "w1", "{stage}");
        assert_eq!(world.board_task(1).status, HumanStatus::Started, "{stage}");
        eventually(stage, || {
            (world.notes("board"), world.notes("box")) == (0, 0)
        });
        world.refused(&["dispatch", "T1"], "already-dispatched");
    }
}

/// The network goes, and both sides go on. The machine there finishes what it was asked.
#[test]
fn a_link_that_breaks_during_a_launch_starts_one_agent() {
    let cut = "rm \"$HOME/on-$EVENT\"; kill -9 $(cat \"$HOME/../pipes\");";
    // The server stands still there until the test lets it go on.
    let held = format!("{cut} while [ ! -e \"$HOME/go\" ]; do sleep 0.02; done\n");
    let before_launch = "n=$(cat \"$HOME/n\" 2>/dev/null || echo 0)\n\
                         echo $((n + 1)) >\"$HOME/n\"\n\
                         if [ $n -eq 1 ]; then $CUT fi\n";
    for (event, script) in [
        ("git", before_launch.replace("$CUT", cut)),
        ("worktree", held.clone()),
        ("agent", held.clone()),
    ] {
        let (world, _) = World::with_atlas_there();
        world.add_there("Ship it");
        std::fs::write(world.there("pipes"), "").expect("pipes");
        world.on_event(event, &script.replace("$EVENT", event));
        world.refused(&["dispatch", "T1"], "unreachable");
        assert_eq!(world.board_task(1).dispatch, None, "{event}");
        if event != "git" {
            // Refused for as long as the first is under way there.
            let started = world.starts().len();
            for _ in 0..2 {
                world.refused(&["dispatch", "T1"], "already-dispatched");
            }
            assert_eq!(world.starts().len(), started, "{event}");
            assert_eq!(world.notes("board"), 1, "{event}: the request is kept");
            std::fs::write(world.there("home/go"), "").expect("go");
        }
        eventually("the first one ends", || world.serving() == 0);
        assert_eq!(world.starts().len(), 1, "{event}: with nobody to tell");
        world.ok(&["dispatch", "T1"]);
        assert_eq!(world.starts().len(), 1, "{event}");
        assert_eq!(world.herdr_calls("worktree create"), 1, "{event}");
        assert_eq!(world.board_task(1).status, HumanStatus::Started, "{event}");
        eventually(event, || {
            (world.notes("board"), world.notes("box")) == (0, 0)
        });
    }
}

/// The word that a launch is recorded is lost, so the machine there keeps its note of it.
#[test]
fn a_launch_whose_receipt_was_lost_is_not_taken_up_again() {
    let (world, _) = World::with_atlas_there();
    world.add_there("Ship it");
    world.on_event(
        "agent",
        "cp -R \"$TSK_STATE_DIR/launching\" \"$HOME/kept\"\n",
    );
    world.ok(&["dispatch", "T1"]);
    eventually("both machines let go of the launch", || {
        (world.notes("board"), world.notes("box")) == (0, 0)
    });
    let launching = world.there("state/launching");
    std::fs::remove_dir_all(&launching).expect("forget it");
    std::fs::rename(world.there("home/kept"), &launching).expect("the note stays");
    std::fs::remove_file(world.there("home/on-agent")).expect("hook");
    assert_eq!(world.notes("box"), 1);

    std::fs::remove_file(world.there("home/herdr/w1/agent")).expect("the agent ends");
    world.ok(&["dispatch", "T1", "--again"]);
    assert_eq!(world.starts().len(), 2, "a relaunch, not the old launch");
    assert_eq!(world.herdr_calls("worktree create"), 1);
    world.ok(&["clean", "T1"]);
    assert!(world.record(1).cleaned);
}

/// Only the board dies, and the machine goes on to the end with nobody to tell.
#[test]
fn a_launch_that_outlived_its_board_is_recorded_not_repeated() {
    let (world, _) = World::with_atlas_there();
    world.add_there("Ship it");
    world.on_event(
        "worktree",
        "echo >\"$HOME/reached\"\nwhile [ ! -e \"$HOME/go\" ]; do sleep 0.02; done\n",
    );
    let mut board = world.start(&["dispatch", "T1"]);
    appears(&world.there("home/reached"));
    // Under way there, whoever asks.
    board.kill().expect("kill");
    board.wait().expect("end");
    world.refused(&["dispatch", "T1"], "already-dispatched");
    std::fs::write(world.there("home/go"), "").expect("go");
    eventually("the agent starts", || world.starts().len() == 1);
    // The board first hears of it here, by the way it cleans up.
    let mut cleaned = world.tsk(&["clean", "T1"]);
    eventually("the server there lets go", || {
        if cleaned.status.success() {
            return true;
        }
        cleaned = world.tsk(&["clean", "T1"]);
        false
    });
    assert_eq!(world.starts().len(), 1);
    assert!(world.record(1).cleaned);
    assert!(world.branches_there().is_empty() || world.branches_there() == ["tsk/t1-ship-it"]);
}

/// The task got another dispatch while its launch ran, so the board has no place for this one.
#[test]
fn a_launch_the_board_cannot_record_is_taken_back_there() {
    let (world, _) = World::with_atlas_there();
    world.add_there("Ship it");
    world.on_event(
        "agent",
        "echo >\"$HOME/reached\"\nwhile [ ! -e \"$HOME/go\" ]; do sleep 0.02; done\n",
    );
    let running = world.start(&["dispatch", "T1"]);
    appears(&world.there("home/reached"));
    world.change("board", |state| {
        let id = state.tasks()[0].id;
        state.record_dispatch(id, dispatch(None)).expect("record");
    });
    std::fs::write(world.there("home/go"), "").expect("go");
    let output = running.wait_with_output().expect("end");
    assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("launch undone"),
        "{}",
        stderr(&output)
    );
    assert_eq!(world.starts().len(), 1);
    assert!(!world.there("home/herdr/w1").exists());
    assert!(world.branches_there().is_empty());
    assert!(!world.there("state/worktrees/atlas/tsk-t1-ship-it").exists());
    assert_eq!((world.notes("board"), world.notes("box")), (0, 0));
    assert_eq!(world.record(1).env, None, "the other one stays");
}

/// The same for a relaunch, whose agent runs in a pane that was there before: there is nothing to
/// close it with, so nobody says that it is gone.
#[test]
fn a_relaunch_the_board_cannot_record_is_not_called_undone() {
    let (world, _) = World::with_atlas_there();
    world.add_there("Ship it");
    world.ok(&["dispatch", "T1"]);
    eventually("the machine there lets go of the launch", || {
        world.notes("box") == 0
    });
    std::fs::remove_file(world.there("home/herdr/w1/agent")).expect("the agent ends");
    world.on_event(
        "agent",
        "echo >\"$HOME/reached\"\nwhile [ ! -e \"$HOME/go\" ]; do sleep 0.02; done\n",
    );
    let running = world.start(&["dispatch", "T1", "--again"]);
    appears(&world.there("home/reached"));
    world.change("board", |state| {
        let id = state.tasks()[0].id;
        state.record_dispatch(id, dispatch(None)).expect("record");
    });
    std::fs::write(world.there("home/go"), "").expect("go");
    let output = running.wait_with_output().expect("end");
    let said = stderr(&output);
    assert_eq!(output.status.code(), Some(3), "{said}");
    assert!(!said.contains("undone"), "{said}");
    assert!(said.contains("the agent may still run"), "{said}");
    assert_eq!(world.starts().len(), 2);
    assert!(world.there("home/herdr/w1/agent").exists());
    assert_eq!(world.notes("box"), 1, "it is still found by its request");
}

/// The server there dies with the worktree made and no agent in it. Cleaning the task up is
/// enough to be rid of it.
#[test]
fn a_worktree_a_launch_left_there_is_cleaned_up_without_another_launch() {
    let (world, env) = World::with_atlas_there();
    world.add_there("Ship it");
    world.on_event("worktree", &KILL.replace("$KILLED", "worktree"));
    world.refused(&["dispatch", "T1"], "unreachable");
    let worktree = world.there("state/worktrees/atlas/tsk-t1-ship-it");
    assert!(worktree.exists());

    // What someone put there meanwhile is never thrown away, and the task then says where it is.
    std::fs::write(worktree.join("work"), "half done").expect("work");
    world.refused(&["clean", "T1"], "dirty-worktree");
    assert_eq!(world.record(1).env, Some(env));
    assert_eq!(Path::new(&world.record(1).worktree), worktree);
    std::fs::remove_file(worktree.join("work")).expect("work");
    world.ok(&["clean", "T1"]);
    assert!(world.record(1).cleaned);
    assert!(!worktree.exists());
    assert!(!world.there("home/herdr/w1").exists());
    assert!(world.branches_there().is_empty());
    assert!(world.starts().is_empty());
    eventually("both machines let go of the launch", || {
        (world.notes("board"), world.notes("box")) == (0, 0)
    });
}

/// The first launch was here, and its agent runs. Sent to the other machine since, the task gets
/// no second one.
#[test]
fn an_agent_a_cut_off_launch_left_here_is_recorded_before_one_starts_there() {
    let world = World::cut_off_here_then_sent_there("agent");
    assert_eq!(world.starts_on("board").len(), 1);
    // Only its own Herdr can say whether it runs.
    world.refused(&["dispatch", "T1"], "other-host");
    assert_eq!(world.notes("board"), 1);

    let again = world.in_herdr(&["dispatch", "T1"]);
    let said = text(&again.stdout) + &stderr(&again);
    assert_eq!(again.status.code(), Some(0), "{said}");
    assert!(said.contains("launched nothing new"), "{said}");
    let record = world.record(1);
    assert_eq!(record.env, None);
    assert_eq!(Path::new(&record.worktree), {
        world.here("state/worktrees/mapper/tsk-t1-ship-it")
    });
    assert_eq!(
        (world.starts_on("board").len(), world.starts().len()),
        (1, 0)
    );
    assert_eq!((world.notes("board"), world.notes("box")), (0, 0));
}

/// It got as far as a worktree here, where no agent ran. That goes first, unless it holds work.
#[test]
fn a_worktree_a_cut_off_launch_left_here_goes_before_an_agent_starts_there() {
    let world = World::cut_off_here_then_sent_there("worktree");
    let worktree = world.here("state/worktrees/mapper/tsk-t1-ship-it");
    std::fs::write(worktree.join("work"), "half done").expect("work");
    let kept = world.in_herdr(&["dispatch", "T1"]);
    assert_eq!(kept.status.code(), Some(1));
    assert!(
        stderr(&kept).contains("tsk clean T1 takes that away first"),
        "{}",
        stderr(&kept)
    );
    assert!(worktree.join("work").exists());
    assert_eq!((world.notes("board"), world.starts().len()), (1, 0));

    std::fs::remove_file(worktree.join("work")).expect("work");
    let there = world.in_herdr(&["dispatch", "T1"]);
    assert_eq!(there.status.code(), Some(0), "{}", stderr(&there));
    assert!(!worktree.exists());
    let here = world.here("code/mapper");
    let branches = [
        "-C",
        here.to_str().expect("utf-8"),
        "branch",
        "--list",
        "tsk/*",
    ];
    assert_eq!(world.git_there(&branches), "", "nothing was on its branch");
    assert!(world.record(1).env.is_some());
    assert_eq!(
        (world.starts_on("board").len(), world.starts().len()),
        (0, 1)
    );
    eventually("both machines let go of the launch", || {
        (world.notes("board"), world.notes("box")) == (0, 0)
    });
}

/// The other way round: the launch was cut off there, and the task is this machine's since.
#[test]
fn what_a_cut_off_launch_left_there_is_settled_before_an_agent_starts_here() {
    for event in ["worktree", "agent"] {
        let world = World::with_mapper_on_both();
        world.ok(&["edit", "T1", "--env", "box"]);
        world.on_event(event, &KILL.replace("$KILLED", event));
        world.refused(&["dispatch", "T1"], "unreachable");
        world.ok(&["edit", "T1", "--clear-env"]);
        let worktree = world.there("state/worktrees/mapper/tsk-t1-ship-it");
        assert!(worktree.exists(), "{event}");
        if event == "worktree" {
            std::fs::write(worktree.join("work"), "half done").expect("work");
            let kept = stderr(&world.in_herdr(&["dispatch", "T1"]));
            assert!(kept.contains("tsk clean T1 takes that away"), "{kept}");
            assert!(world.starts_on("board").is_empty());
            std::fs::remove_file(worktree.join("work")).expect("work");
        }
        let again = world.in_herdr(&["dispatch", "T1"]);
        assert_eq!(again.status.code(), Some(0), "{event}: {}", stderr(&again));
        let ran_there = event == "agent";
        assert_eq!(worktree.exists(), ran_there, "{event}");
        assert_eq!(world.record(1).env.is_some(), ran_there, "{event}");
        let starts = (world.starts_on("board").len(), world.starts().len());
        assert_eq!(starts, if ran_there { (0, 1) } else { (1, 0) }, "{event}");
        eventually("both machines let go of the launch", || {
            (world.notes("board"), world.notes("box")) == (0, 0)
        });
    }
}

/// The task is in another project since. What its launch left is not that project's, so it is
/// named and nothing about it is recorded or removed.
#[test]
fn what_a_cut_off_launch_left_in_another_project_there_is_only_named() {
    let world = World::with_mapper_on_both();
    world.ok(&["edit", "T1", "--env", "box"]);
    world.on_event("worktree", &KILL.replace("$KILLED", "worktree"));
    world.refused(&["dispatch", "T1"], "unreachable");
    world.add_there("In Atlas");
    let atlas = world.board_task(2).scope;
    let id = world.board_task(1).id;
    world.change("board", |state| {
        state.edit(id, "Ship it", None, atlas, None).expect("move")
    });
    let refused = world.refused(&["clean", "T1"], "host-failed");
    assert!(refused.contains("the task's project then"), "{refused}");
    let worktree = world.there("state/worktrees/mapper/tsk-t1-ship-it");
    assert!(refused.contains(worktree.to_str().expect("utf-8")));
    assert!(worktree.exists());
    assert_eq!(world.board_task(1).dispatch, None);
}

/// The machine there belongs to another board since. Nothing this one asks is done.
#[test]
fn a_machine_linked_to_another_board_does_nothing_for_this_one() {
    let (world, _) = World::with_atlas_there();
    world.add_there("Ship it");
    world.add_there("Next");
    world.ok(&["dispatch", "T1"]);
    world.named();
    let why = ["status", "T1", "blocked", "--why", "Which?", "--on", "you"];
    world.ok(&why);
    let mut marker = world.primary("box").expect("marker");
    marker["id"] = "other-33333333".into();
    std::fs::write(world.there("state/primary.json"), marker.to_string()).expect("marker");
    world.watch_there();
    let reply = world.json(&["reply", "T1", "The first", "--send"]);
    assert_eq!(reply["sent"], false, "{reply}");
    world.refused(&["dispatch", "T2"], "not-linked");
    for args in [&["clean", "T1"][..], &["status", "T1", "done", "--merge"]] {
        let refused = world.tsk(args);
        assert_eq!(refused.status.code(), Some(1), "{args:?}");
        let said = stderr(&refused);
        assert!(
            said.contains("not linked to that board"),
            "{args:?}: {said}"
        );
        world.quiet(args[0]);
    }
    assert!(!world.record(1).cleaned);
    assert_eq!(world.board_task(2).dispatch, None);
}

/// The person there took the repository back out of `allowed_roots`.
#[test]
fn a_repository_that_is_not_allowed_any_more_is_left_alone() {
    let (world, _) = World::with_atlas_there();
    world.add_there("Ship it");
    world.ok(&["dispatch", "T1"]);
    world.named();
    let config = "[serve]\nallowed_roots = []\n\n[agent.pi]\ncommand = [\"pi\"]\n";
    world.configure("box", config);
    world.watch_there();
    for args in [&["clean", "T1"][..], &["status", "T1", "done", "--merge"]] {
        let refused = world.tsk(args);
        assert_eq!(refused.status.code(), Some(1), "{args:?}");
        let said = stderr(&refused);
        assert!(said.contains("allowed_roots"), "{args:?}: {said}");
        world.quiet(args[0]);
    }
    world.refused(&["dispatch", "T1", "--again"], "not-allowed");
    world.quiet("dispatch");
    assert!(Path::new(&world.record(1).worktree).exists());
    assert_eq!(world.starts().len(), 1);
}

/// What a done releases is decided and saved, as one undo step, before anything is asked of
/// another machine.
#[test]
fn a_done_here_releases_a_task_there() {
    let (world, env) = World::with_atlas_there();
    world.ok(&["add", "-t", "First", "--desk"]);
    world.add_there("Second");
    world.ok(&["edit", "T2", "--after", "T1"]);
    world.ok(&["status", "T2", "ready"]);
    world.ok(&["add", "-t", "Third", "--desk"]);
    // The login there waits, so the board is caught in the act of connecting.
    world.on_login(
        "box",
        "echo >\"$HOME/reached\"\nwhile [ ! -e \"$HOME/go\" ]; do sleep 0.02; done\n",
    );
    let before = world.load("board").undo_len();
    let running = world.start(&["status", "T1", "T3", "done"]);
    appears(&world.there("home/reached"));
    // The lock is free, and both changes are saved.
    let asked = Instant::now();
    let (mut saved, undone) = world.change("board", |state| (state.clone(), state.undo_len()));
    let statuses = |state: &DomainState| -> Vec<HumanStatus> {
        state.tasks().iter().map(|task| task.status).collect()
    };
    let (done, started) = (HumanStatus::Done, HumanStatus::Started);
    assert_eq!(statuses(&saved), [done, started, done]);
    assert_eq!(undone, before + 1);
    saved.undo().expect("undo");
    let open = HumanStatus::Open;
    assert_eq!(statuses(&saved), [open, HumanStatus::Ready, open]);
    assert!(
        asked.elapsed() < Duration::from_secs(5),
        "the lock was held"
    );
    std::fs::write(world.there("home/go"), "").expect("go");
    let output = running.wait_with_output().expect("end");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(world.record(2).env, Some(env));
    assert_eq!(world.starts().len(), 1);
}

/// The done is taken back while the machine there is still logging tsk in. What it released is
/// ready again, and no agent starts for it.
#[test]
fn a_release_taken_back_while_connecting_launches_nothing() {
    let (world, _) = World::with_atlas_there();
    world.ok(&["add", "-t", "First", "--desk"]);
    world.add_there("Second");
    world.ok(&["edit", "T2", "--after", "T1"]);
    world.ok(&["status", "T2", "ready"]);
    world.ok(&["add", "-t", "Third", "--desk"]);
    world.on_login(
        "box",
        "echo >\"$HOME/reached\"\nwhile [ ! -e \"$HOME/go\" ]; do sleep 0.02; done\n",
    );
    let running = world.start(&["status", "T1", "T3", "done"]);
    appears(&world.there("home/reached"));
    world.change("board", |state| state.undo().map(drop).expect("undo"));
    assert_eq!(world.board_task(2).status, HumanStatus::Ready);
    std::fs::write(world.there("home/go"), "").expect("go");
    let output = running.wait_with_output().expect("end");
    let said = text(&output.stdout) + &stderr(&output);
    assert!(said.contains("was given a status"), "{said}");
    assert!(world.starts().is_empty());
    assert_eq!(world.herdr_calls("worktree create"), 0);
    let status = |number| world.board_task(number).status;
    assert_eq!(
        (status(1), status(2)),
        (HumanStatus::Open, HumanStatus::Ready)
    );
    assert_eq!(world.board_task(2).dispatch, None);
    assert_eq!((world.notes("board"), world.notes("box")), (0, 0));
}

#[test]
fn a_released_task_goes_back_to_ready_when_its_machine_is_off() {
    let (world, _) = World::with_atlas_there();
    world.ok(&["add", "-t", "First", "--desk"]);
    world.add_there("Second");
    world.ok(&["edit", "T2", "--after", "T1"]);
    world.ok(&["status", "T2", "ready"]);
    world.off();
    let output = world.tsk(&["status", "T1", "done"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(world.board_task(1).status, HumanStatus::Done);
    assert_eq!(world.board_task(2).status, HumanStatus::Ready);
    assert_eq!(world.board_task(2).dispatch, None);
    world.back();
    world.ok(&["status", "T2", "started"]);
    assert_eq!(world.starts().len(), 1);
}

/// The same from the board itself, off its event loop, and taken back with one `ctrl+u`.
#[test]
fn the_board_releases_a_task_there_and_undoes_it_in_one_step() {
    let (world, env) = World::with_atlas_there();
    world.ok(&["add", "-t", "Quartz", "--desk"]);
    world.add_there("Second");
    world.ok(&["edit", "T2", "--after", "T1"]);
    world.ok(&["status", "T2", "ready"]);
    world.on_login(
        "box",
        "echo >\"$HOME/reached\"\nwhile [ ! -e \"$HOME/go\" ]; do sleep 0.02; done\n",
    );
    let mut board = world.open_board();
    board.output_until("Quartz");
    board.send(b"/Quartz\r");
    board.output_until(" · /Quartz");
    board.send(b"\x04");
    appears(&world.there("home/reached"));
    // Painting goes on while the machine there makes up its mind.
    board.output_until("dispatching to @pi");
    let state = world.load("board");
    let status = |number| world.board_task(number).status;
    assert_eq!(
        (status(1), status(2)),
        (HumanStatus::Done, HumanStatus::Started)
    );
    assert_eq!(state.undo_len(), 1);
    std::fs::write(world.there("home/go"), "").expect("go");
    shown(&mut board, "the launch lands", || {
        world.board_task(2).dispatch.is_some()
    });
    assert_eq!(world.record(2).env, Some(env));
    shown(&mut board, "both machines let go of the launch", || {
        (world.notes("board"), world.notes("box")) == (0, 0)
    });
    board.send(b"\x15");
    shown(&mut board, "undone", || status(1) != HumanStatus::Done);
    assert_eq!(status(2), HumanStatus::Ready);
    assert!(world.board_task(2).dispatch.is_some(), "the agent goes on");
    assert_eq!(world.starts().len(), 1);
}

/// The same task from the board: its base from the branches there, its agent, and its cleanup.
#[test]
fn the_board_sets_a_base_starts_and_cleans_up_a_task_there() {
    let (world, _) = World::with_atlas_there();
    let atlas = world.there("code/atlas");
    let atlas = atlas.to_str().expect("utf-8");
    world.git_there(&["-C", atlas, "branch", "release"]);
    world.add_there("Quartz");
    let mut board = world.board_on_quartz();
    board.send(b":");
    board.output_until("command");
    board.send(b"set base\r");
    board.output_until("release");
    board.send(b"rel\r");
    shown(&mut board, "the base is saved", || {
        world.board_task(1).base.as_deref() == Some("release")
    });

    board.send(b"\x13");
    shown(&mut board, "the agent starts", || {
        world.board_task(1).dispatch.is_some()
    });
    let record = world.record(1);
    assert_eq!(record.base.as_deref(), Some("release"));
    assert_eq!(world.starts().len(), 1);
    shown(&mut board, "both machines let go of the launch", || {
        (world.notes("board"), world.notes("box")) == (0, 0)
    });

    board.send(b"\x04");
    board.output_until("Merged into release");
    board.send(b"y");
    shown(&mut board, "it is cleaned up", || world.record(1).cleaned);
    assert_eq!(world.board_task(1).status, HumanStatus::Done);
    assert!(!Path::new(&record.worktree).exists());
    assert!(world.branches_there() == ["release"], "merged, so it went");
}

/// The board has no link open when the reply is written. The start is saved at once, and the reply
/// goes out once the machine there let it in.
#[test]
fn the_first_reply_from_the_board_opens_the_link_it_needs() {
    let (world, _) = World::with_atlas_there();
    world.add_there("Quartz");
    world.ok(&["dispatch", "T1"]);
    world.named();
    let why = ["status", "T1", "blocked", "--why", "Which?", "--on", "you"];
    world.ok(&why);
    world.on_login(
        "box",
        "echo >\"$HOME/reached\"\nwhile [ ! -e \"$HOME/go\" ]; do sleep 0.02; done\n",
    );
    let prompts = || std::fs::read_to_string(world.there("home/herdr/prompts"));
    let mut board = world.board_on_quartz();
    board.send(b"r");
    board.output_until("reply");
    board.send(b"The first\x13");
    shown(&mut board, "it is started", || {
        world.board_task(1).status == HumanStatus::Started
    });
    shown(&mut board, "the link is being opened", || {
        world.there("home/reached").exists()
    });
    assert!(prompts().is_err(), "nothing was sent yet");
    std::fs::write(world.there("home/go"), "").expect("go");
    board.output_until("reply sent to @pi");
    let sent = prompts().expect("prompts");
    assert_eq!(sent, "[tsk T1 unblocked] The first\n");
    assert_eq!(world.starts().len(), 1);
}

/// With the machine off, `ctrl+d` only completes the task: its worktree and its record stay for
/// later. Undone, it is cleaned up once the machine is back. No link was open before either.
#[test]
fn the_board_cleans_up_there_over_a_link_of_its_own() {
    let (world, _) = World::with_atlas_there();
    world.add_there("Quartz");
    world.ok(&["dispatch", "T1"]);
    let record = world.record(1);
    world.off();
    let mut board = world.board_on_quartz();
    board.send(b"\x04");
    shown(&mut board, "it is done", || {
        world.board_task(1).status == HumanStatus::Done
    });
    assert_eq!(world.record(1), record);
    board.send(b"\x15");
    shown(&mut board, "it is undone", || {
        world.board_task(1).status == HumanStatus::Started
    });
    drop(board);
    world.back();
    let mut board = world.board_on_quartz();
    board.send(b"\x04");
    board.output_until("Merged into main");
    board.send(b"y");
    shown(&mut board, "it is cleaned up", || world.record(1).cleaned);
    assert!(!Path::new(&record.worktree).exists());
}
