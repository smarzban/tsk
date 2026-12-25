//! Dispatches on a linked machine, end to end: the real binary on both sides, real git, and the
//! real launcher starting the agent. Only `ssh`, Herdr, gh and the agent are stand-ins.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use serde_json::Value;
use tsk_tui::domain::{Dispatch, DomainState, EnvId, HumanStatus, Task};

use crate::cli_env::over_ssh::{appears, dispatch};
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

/// `git` there: `$HOME/on-git`, when a test left one, runs before each call.
const GIT: &str = r#"#!/bin/sh
if [ -e "$HOME/on-git" ]; then . "$HOME/on-git"; fi
exec /usr/bin/git "$@"
"#;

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
        let herdr = include_str!("support/herdr-machine.sh");
        for (name, script) in [("herdr", herdr), ("git", GIT), ("gh", GH), ("pi", AGENT)] {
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

    /// Each time the agent started, the environment it said it had.
    fn starts(&self) -> Vec<String> {
        let log = std::fs::read_to_string(self.there("home/agent-starts")).unwrap_or_default();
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

    /// The launches under way or cut off, on either machine.
    fn notes(&self, machine: &str) -> usize {
        std::fs::read_dir(self.state(machine).join("launching"))
            .into_iter()
            .flatten()
            .filter(|note| {
                let path = note.as_ref().expect("note").path();
                path.extension()
                    .is_some_and(|extension| extension == "jsonl")
                    && std::fs::metadata(path).expect("note").len() > 0
            })
            .count()
    }

    /// The board on a terminal, outside every host.
    fn open_board(&self) -> pty::Session {
        let path = format!("{}:/usr/bin:/bin", self.0.join("bin").display());
        let root = self.0.join("board");
        let home = root.join("home");
        pty::Session::spawn(root, &home, &[], &[("PATH", path.as_ref())], 30, 100)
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
    eventually("the agent is named", || {
        world.there("home/herdr/w1/name").exists()
    });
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

/// The network goes, and both sides go on. The machine there finishes what it was asked, or never
/// heard of it.
#[test]
fn a_link_that_breaks_during_a_launch_starts_one_agent() {
    let cut = "rm \"$HOME/on-$EVENT\"; kill -9 $(cat \"$HOME/../pipes\"); sleep 0.2\n";
    let before_launch = "n=$(cat \"$HOME/n\" 2>/dev/null || echo 0)\n\
                         echo $((n + 1)) >\"$HOME/n\"\n\
                         if [ $n -eq 1 ]; then $CUT fi\n";
    for (event, script) in [
        ("git", before_launch.replace("$CUT", cut)),
        ("worktree", cut.to_string()),
        ("agent", cut.to_string()),
    ] {
        let (world, _) = World::with_atlas_there();
        world.add_there("Ship it");
        std::fs::write(world.there("pipes"), "").expect("pipes");
        world.on_event(event, &script.replace("$EVENT", event));
        world.refused(&["dispatch", "T1"], "unreachable");
        assert_eq!(world.board_task(1).dispatch, None, "{event}");
        // Refused for as long as the first is under way there.
        eventually(event, || {
            let again = world.tsk(&["dispatch", "T1"]);
            assert!(world.starts().len() <= 1, "{event}: {}", stderr(&again));
            again.status.success()
        });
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
    let mut board = world.open_board();
    board.output_until("projects");
    board.send(b"3");
    board.output_until("PROJECT");
    board.send(b"j\r");
    board.output_until("Quartz");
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

/// With the machine off, `ctrl+d` only completes the task: its worktree and its record stay for
/// later. Undone, it is cleaned up once the machine is back. No link was open before either.
#[test]
fn the_board_cleans_up_there_over_a_link_of_its_own() {
    let (world, _) = World::with_atlas_there();
    world.add_there("Quartz");
    world.ok(&["dispatch", "T1"]);
    let record = world.record(1);
    world.off();
    let mut board = world.open_board();
    board.output_until("projects");
    board.send(b"3");
    board.output_until("PROJECT");
    board.send(b"j\r");
    board.output_until("Quartz");
    board.send(b"\x04");
    shown(&mut board, "it is done", || {
        world.board_task(1).status == HumanStatus::Done
    });
    assert_eq!(world.record(1), record);
    board.send(b"\x15");
    shown(&mut board, "it is undone", || {
        world.board_task(1).status == HumanStatus::Started
    });
    world.back();
    // For a few seconds the machine is taken to be away still.
    std::thread::sleep(Duration::from_secs(6));
    board.send(b"\x04");
    board.output_until("Merged into main");
    board.send(b"y");
    shown(&mut board, "it is cleaned up", || world.record(1).cleaned);
    assert!(!Path::new(&record.worktree).exists());
}
