//! `tsk` on a linked machine, end to end: its commands run on the board while a hub holds the
//! link, and wait in its outbox while none does. The real binary runs on both sides; only `ssh`
//! is a stand-in, and a link is cut by ending a stream at a chosen message.

use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Output};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tsk_tui::domain::{EnvId, HumanStatus, Task, TaskScope};
use tsk_tui::environments::{set_primary, Primary};
use tsk_tui::spool::{enqueue, set_mirror, Mirror, RelayedCommand};
use tsk_tui::store::document_bytes;
use tsk_tui::transport::{connect, CallError, Connection, Hello, RefuseAll, Streams};

use crate::cli_env::over_ssh::appears;
use crate::cli_env::{add, text, World, WAIT};

/// A hub on the board, stopped with the test.
pub(crate) struct Hub {
    child: Child,
    lines: Receiver<String>,
}

impl Hub {
    pub(crate) fn line(&self) -> String {
        self.lines.recv_timeout(WAIT).expect("a line")
    }

    /// Have the board's end stand still, or go on, with every connection open.
    fn signal(&self, signal: &str) {
        let pid = self.child.id().to_string();
        let sent = std::process::Command::new("/bin/kill")
            .args([signal, &pid])
            .status();
        assert!(sent.expect("kill").success());
    }

    pub(crate) fn stop(mut self) {
        self.child.kill().expect("kill");
        self.child.wait().expect("end");
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(crate) fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let asked = Instant::now();
    while !done() {
        assert!(asked.elapsed() < WAIT, "never: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

impl World {
    /// A board with T1 on the linked machine `box`, started and with two steps, that T2, a task
    /// of the board's own machine, is unrelated to.
    pub(crate) fn at_work() -> (Self, EnvId) {
        let world = Self::with_ssh();
        let env = world.link("box");
        world.change("board", |state| {
            let id = add(state, "remote work", TaskScope::Global);
            state.set_task_env(id, Some(env.clone())).expect("env");
            state.add_step(id, "first").expect("step");
            state.add_step(id, "second").expect("step");
            state.set_status(id, HumanStatus::Started).expect("start");
            add(state, "the board's own", TaskScope::Global);
        });
        (world, env)
    }

    /// Hold the links, up to the first one that opens.
    pub(crate) fn hub(&self) -> Hub {
        self.hub_with(&["env", "hub"])
    }

    pub(crate) fn hub_with(&self, args: &[&str]) -> Hub {
        self.hub_on("board", args)
    }

    pub(crate) fn hub_on(&self, machine: &str, args: &[&str]) -> Hub {
        let mut child = self.start_on(machine, args);
        let (send, lines) = std::sync::mpsc::channel();
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                let _ = send.send(line);
            }
        });
        let hub = Hub { child, lines };
        assert_eq!(hub.line(), "connected box");
        appears(&self.state("box").join("relay.sock"));
        hub
    }

    /// Run as the agent `claude` on `machine`.
    pub(crate) fn agent(&self, machine: &str, args: &[&str]) -> Output {
        let mut command = self.ready(machine, args);
        command.env("TSK_AGENT", "claude").output().expect("run")
    }

    /// Run as the agent on `box`, which must succeed, and give back its JSON receipt.
    fn receipt(&self, args: &[&str]) -> Value {
        let args = [args, &["--json"]].concat();
        let output = self.agent("box", &args);
        let stderr = text(&output.stderr);
        assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
        serde_json::from_slice(&output.stdout).expect("one JSON value")
    }

    /// Run as the agent on `box`, which must be refused with `code`.
    fn turned_down(&self, args: &[&str], code: &str) -> String {
        let output = self.agent("box", args);
        let stderr = text(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
        assert!(stderr.contains(&format!(": {code}: ")), "{stderr}");
        assert!(output.stdout.is_empty(), "{args:?}");
        stderr
    }

    pub(crate) fn task(&self, machine: &str, number: u64) -> Task {
        let state = self.load(machine);
        state.task_by_number(number).expect("task").clone()
    }

    /// The texts of every reply on T1, open record first.
    fn replies(&self) -> Vec<String> {
        let task = self.task("board", 1);
        let records = task.block.iter().chain(&task.past_blocks);
        records
            .flat_map(|record| record.replies.iter().map(|reply| reply.text.clone()))
            .collect()
    }

    /// The changes in the outbox of `box`, and the last one the board answered.
    fn outbox(&self) -> (Vec<u64>, u64) {
        let content = std::fs::read_to_string(self.state("box").join("outbox.jsonl"));
        let content = content.expect("outbox");
        let mut lines = content
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("json"));
        let header = lines.next().expect("header");
        (
            lines
                .map(|line| line["seq"].as_u64().expect("seq"))
                .collect(),
            header["delivered"].as_u64().expect("delivered"),
        )
    }

    /// No command here ever makes this machine a board of its own.
    pub(crate) fn has_no_store(&self, machine: &str) {
        let store = self.state(machine).join("tsk.json");
        assert!(!store.exists(), "{}", store.display());
    }

    /// Have the tsk that ssh starts on `box` pass the board's messages through `filter`, a
    /// shell `case` pattern that ends the link before that message, in the direction of `from`.
    fn cut_at(&self, from: &str, filter: &str) {
        let pass = format!(
            r#"while IFS= read -r line; do case "$line" in {filter}) kill $$; exit 0 ;; esac; printf '%s\n' "$line"; done"#
        );
        let script = match from {
            "board" => format!("#!/bin/sh\n{{ {pass}; }} | tsk \"$@\"\n"),
            _ => format!("#!/bin/sh\ntsk \"$@\" | {{ {pass}; }}\n"),
        };
        self.remote_program("cut", &script);
        self.set_remote_tsk(Some("cut"));
    }

    /// Have the tsk that ssh starts on `box` run `script` there once, right before it gets the
    /// board's first message with `method`.
    fn just_before(&self, method: &str, script: &str) {
        let script = format!(
            r#"#!/bin/sh
{{ while IFS= read -r line; do
  case "$line" in *'"method":"{method}"'*)
    if [ ! -e "$HOME/{method}" ]; then : >"$HOME/{method}"; {{ {script}; }} </dev/null; fi ;;
  esac
  printf '%s\n' "$line"
done; }} | tsk "$@"
"#
        );
        self.remote_program("late", &script);
    }

    /// Whether a login on `machine` gets anywhere. A hub opens each link again that ends.
    pub(crate) fn answers(&self, machine: &str, answers: bool) {
        let off = self.0.join(format!("{machine}-is-off"));
        if answers {
            std::fs::remove_file(off).expect("on");
        } else {
            std::fs::write(off, "").expect("off");
        }
    }

    /// Run `body` with no way from `box` to the hub, which stays connected.
    fn out_of_reach<T>(&self, body: impl FnOnce() -> T) -> T {
        let endpoint = self.state("box").join("relay.sock");
        let aside = self.state("box").join("aside.sock");
        std::fs::rename(&endpoint, &aside).expect("aside");
        let result = body();
        std::fs::rename(&aside, &endpoint).expect("back");
        result
    }

    /// Put a change in the outbox of `box`, as a tsk there would.
    fn queue(&self, args: &[&str]) -> u64 {
        let link = self.primary("box").expect("marker")["link"].clone();
        let command = RelayedCommand {
            args: [&["tsk"], args]
                .concat()
                .iter()
                .map(|word| word.to_string())
                .collect(),
            actor: "claude".into(),
            roots: Vec::new(),
            seen: None,
        };
        let link = serde_json::from_value(link).expect("uuid");
        let change = enqueue(&self.state("box"), link, command).expect("write");
        change.expect("the same link").seq
    }

    fn set_remote_tsk(&self, tsk: Option<&str>) {
        let config: String = self
            .config()
            .lines()
            .filter(|line| !line.starts_with("tsk = "))
            .map(|line| match tsk {
                Some(tsk) if line == "[env.box]" => format!("{line}\ntsk = \"{tsk}\"\n"),
                _ => format!("{line}\n"),
            })
            .collect();
        self.configure("board", &config);
    }

    fn sync(&self) -> Value {
        self.json(&["env", "sync"])[0].clone()
    }
}

#[test]
fn commands_on_a_linked_machine_run_on_the_board_with_the_same_receipts() {
    let (world, env) = World::at_work();
    // The same board without a link in between, to compare every byte with.
    std::fs::create_dir_all(world.state("twin")).expect("twin");
    for name in ["tsk.json", "machine-id"] {
        let copy = std::fs::copy(
            world.state("board").join(name),
            world.state("twin").join(name),
        );
        copy.expect(name);
    }
    let steps = world.task("board", 1).steps;
    let step = steps[0].id.simple().to_string()[..8].to_string();
    let _hub = world.hub();
    for args in [
        &[
            "list",
            "T1",
            "--json",
            "--compact",
            "--include",
            "last-closed",
        ][..],
        &["steps", "T1", "check", &step, "--json"],
        &[
            "status",
            "T1",
            "blocked",
            "--why",
            "which db?",
            "--option",
            "pg",
            "--json",
        ],
        &["reply", "T1", "or the other", "--json"],
        &["reply", "T1", "in words"],
        &[
            "status", "T1", "review", "--done", "built", "--check", "runs", "--json",
        ],
        &["checks", "T1", "set", "1", "passed", "--json"],
        &[
            "artifacts",
            "T1",
            "add",
            "https://a.dev/1",
            "--label",
            "PR #42",
            "--json",
        ],
        &[
            "list",
            "--desk",
            "--json",
            "--fields",
            "number,status,title",
        ],
        &["list", "--all"],
        // Refusals of the verbs themselves, and usage errors, which need no board.
        &["steps", "T1", "check", "ffffffff"],
        &["checks", "T1", "set", "9", "passed"],
        &["list", "T99"],
        &["status", "T1", "nonsense"],
        &["reply", "T1"],
        &["dispatch", "--help"],
    ] {
        let (there, here) = (world.agent("box", args), world.agent("twin", args));
        assert_eq!(there.status.code(), here.status.code(), "{args:?}");
        // The two boards did it a moment apart.
        let timeless = |output: &Output| {
            let mut value = serde_json::from_slice::<Value>(&output.stdout).ok()?;
            value.pointer_mut("/artifact/at")?.take();
            Some(value.to_string() + "\n")
        };
        let printed = |output: &Output| timeless(output).unwrap_or_else(|| text(&output.stdout));
        assert_eq!(printed(&there), printed(&here), "{args:?}");
        assert_eq!(text(&there.stderr), text(&here.stderr), "{args:?}");
    }

    let task = world.task("board", 1);
    assert_eq!(task.status, HumanStatus::Review);
    assert!(task.steps[0].done && !task.steps[1].done);
    let round = task.block.expect("round");
    assert_eq!(
        (round.by.as_str(), round.done.as_deref()),
        ("claude", Some("built"))
    );
    assert_eq!(world.replies(), ["or the other", "in words"]);
    assert_eq!(world.load("board").environments()[&env].applied_seq, 9);
    world.has_no_store("box");

    // A path is one of that machine's. A URL is the same everywhere.
    world.receipt(&["artifacts", "T1", "add", "/srv/shot.png"]);
    let artifacts = world.task("board", 1).artifacts;
    let on: Vec<_> = artifacts.iter().map(|one| one.env.clone()).collect();
    assert_eq!(on, [None, Some(env)]);

    // A process with a state directory of its own finds the board by the endpoint alone.
    let endpoint = world.state("box").join("relay.sock");
    let mut elsewhere = world.ready("sandbox", &["list", "T1", "--json"]);
    let output = elsewhere.env("TSK_ENDPOINT", &endpoint).output();
    let output = output.expect("run");
    let listed: Value = serde_json::from_slice(&output.stdout).expect("json");
    assert_eq!(listed[0]["status"], "review", "{listed}");
    world.has_no_store("sandbox");
}

/// `tsk list` in a repository lists its project, wherever that is checked out.
#[test]
fn a_listing_is_of_the_project_the_command_was_given_in() {
    let (world, env) = World::at_work();
    let there = world.0.join("box/code/atlas");
    std::fs::create_dir_all(there.join(".git")).expect("repository");
    std::fs::create_dir_all(there.join("src")).expect("repository");
    let path = there.to_str().expect("utf-8").to_string();
    world.change("board", |state| {
        let scope = TaskScope::Project {
            path: "/mac/atlas".into(),
        };
        let id = add(state, "in atlas", scope);
        state.set_task_env(id, Some(env.clone())).expect("env");
        state
            .register_checkout("/mac/atlas", &env, &path)
            .expect("checkout");
    });
    let list = |args: &[&str]| {
        let mut command = world.ready("box", &[&["list", "--json"], args].concat());
        let output = command
            .current_dir(there.join("src"))
            .output()
            .expect("run");
        let listed: Value = serde_json::from_slice(&output.stdout).expect("json");
        let rows = listed.as_array().expect("rows").iter();
        rows.map(|row| row["title"].as_str().expect("title").to_string())
            .collect::<Vec<_>>()
    };
    let hub = world.hub();
    for _ in ["the board", "the copy"] {
        assert_eq!(list(&[]), ["in atlas"]);
        assert_eq!(list(&["-p", &path]), ["in atlas"]);
        assert_eq!(list(&["-p", "atlas"]), ["in atlas"]);
        assert_eq!(list(&["-p", "/nowhere"]), [""; 0]);
        let _ = std::fs::remove_file(world.state("box").join("relay.sock"));
    }
    drop(hub);
}

#[test]
fn the_board_refuses_whatever_a_linked_machine_may_not_do() {
    let (world, _) = World::at_work();
    let launched = world.0.join("launched");
    let config = format!(
        "{}\n[agent.claude]\ncommand = [\"/usr/bin/touch\", \"{}\"]\n",
        world.config(),
        launched.display()
    );
    world.configure("board", &config);
    let _hub = world.hub();
    let store = || std::fs::read(world.state("board").join("tsk.json")).expect("store");
    let before = store();
    let state_dir = world.state("board").to_str().expect("utf-8").to_string();
    for args in [
        &["dispatch", "T1"][..],
        &["dispatch", "T1", "--show-prompt"],
        &["clean", "T1"],
        &["clean", "T1", "--merge"],
        &["status", "T1", "done"],
        &["status", "T1", "done", "--merge"],
        &["status", "T1", "started"],
        &["status", "T1", "started", "--again"],
        &["status", "T1", "ready"],
        &["status", "T1", "T2", "review"],
        &["reply", "T1", "go", "--send"],
        &["restore", "--list"],
        &["backup", "run"],
        &["env", "list"],
        &["env", "unlink", "box"],
        &["watch", "--timeout", "1s"],
        &["add", "-t", "x"],
        &["add", "--file", "/etc/hosts"],
        &["edit", "T1", "--title", "x"],
        &["steps", "T1", "add", "x"],
        &["archive", "T1"],
        &["project", "archive", "x"],
        &["trash", "restore", "T1"],
        &["status", "T1", "review", "--state-dir", &state_dir],
        &["list", &format!("--state-dir={state_dir}")],
    ] {
        let output = world.agent("box", args);
        let stderr = text(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
        let start = format!("tsk {}: relay-refused: ", args[0]);
        assert!(stderr.starts_with(&start), "{args:?}: {stderr}");
        assert_eq!(text(&output.stdout), "", "{args:?}");
    }
    assert_eq!(store(), before, "nothing reached the store");
    assert!(!launched.exists());
    world.has_no_store("box");
}

/// The gate is the board's own: a program that speaks to it directly gets no further.
#[test]
fn a_linked_machine_that_skips_its_own_tsk_gets_no_further() {
    let (world, env) = World::at_work();
    let _hub = world.hub();
    let relay = world.speak_to_the_relay(&env);
    let link = world.primary("box").expect("marker")["link"].clone();
    let call = |link: &Value, seq: Value, args: &[&str]| relayed(&relay, link, seq, args);
    for args in [
        &["dispatch", "T1"][..],
        &["status", "T1", "done"],
        &["clean", "T1"],
        &["restore", "x"],
        &["setup", "herdr"],
        &["env", "serve", "--stdio"],
        &["status", "T1", "review", "--state-dir", "/tmp"],
        &[],
    ] {
        for seq in [Value::Null, json!(1)] {
            let answer = call(&link, seq, args).expect("an answer");
            assert_eq!(answer["code"], 1, "{args:?}: {answer}");
            let stderr = answer["stderr"].as_str().expect("stderr");
            assert!(stderr.contains(": relay-refused: "), "{args:?}: {stderr}");
            assert_eq!(answer["counted"], false, "{args:?}");
        }
    }
    let refused = |answer: Result<Value, CallError>| match answer {
        Err(CallError::Refused(error)) => error.code,
        other => panic!("{other:?}"),
    };
    let block = ["status", "T1", "blocked", "--why", "x"];
    let other = json!(uuid::Uuid::new_v4());
    assert_eq!(refused(call(&other, json!(1), &block)), "stale-link");
    assert_eq!(refused(call(&other, Value::Null, &["list"])), "stale-link");
    assert_eq!(refused(call(&link, Value::Null, &block)), "invalid-params");
    for method in ["capabilities", "import-dump", "mark-primary"] {
        let answer = relay.call(method, Value::Null, WAIT);
        assert_eq!(refused(answer), "unknown-method", "{method}");
    }

    // It cannot speak for the board's owner, whose replies reach agents as theirs.
    assert_eq!(call(&link, json!(1), &block).expect("block")["code"], 0);
    let reply = call(&link, json!(2), &["reply", "T1", "do it"]);
    assert_eq!(reply.expect("reply")["code"], 0);
    let block = world.task("board", 1).block.expect("block");
    assert_eq!(
        (block.by.as_str(), block.replies[0].by.as_str()),
        ("box", "box")
    );
}

/// What a machine does when the answer never came: it sends the change again. So may another
/// process there, over a connection of its own.
#[test]
fn the_same_change_sent_again_changes_nothing() {
    let (world, env) = World::at_work();
    world.receipt_setup_block();
    let _hub = world.hub();
    let link = world.primary("box").expect("marker")["link"].clone();
    let relays = [(); 2].map(|()| world.speak_to_the_relay(&env));
    for (seq, repeated) in [(1, false), (1, true), (2, false), (1, true), (2, true)] {
        for (relay, repeated) in relays.iter().zip([repeated, true]) {
            let text = format!("change {seq}");
            let answer = relayed(relay, &link, json!(seq), &["reply", "T1", &text]);
            let answer = answer.expect("an answer");
            let dealt_with = (&answer["counted"], &answer["repeated"]);
            assert_eq!(dealt_with, (&json!(true), &json!(repeated)), "{answer}");
        }
    }
    assert_eq!(world.replies(), ["change 1", "change 2"]);
    assert_eq!(world.load("board").environments()[&env].applied_seq, 2);
}

#[test]
fn changes_wait_while_the_board_is_away_and_apply_once_when_it_is_back() {
    let (world, env) = World::at_work();
    // Nothing is known about the board before its first visit.
    let away = world.turned_down(&["status", "T1", "review"], "primary-unreachable");
    assert!(away.starts_with("tsk status: "), "{away}");
    world.turned_down(&["list"], "primary-unreachable");
    world.hub().stop();
    eventually("the relay closes", || {
        !world.state("box").join("relay.sock").exists()
    });

    let step = world.receipt(&["list", "T1"])[0]["steps"][0]["short_id"].clone();
    let step = step.as_str().expect("short id").to_string();
    for args in [
        &["steps", "T1", "check", &step][..],
        &["status", "T1", "blocked", "--why", "which db?"],
        &["reply", "T1", "asking again"],
        &[
            "status", "T1", "review", "--done", "built", "--check", "runs",
        ],
        &["checks", "T1", "set", "1", "passed"],
        &["artifacts", "T1", "add", "https://a.dev/1"],
    ] {
        let receipt = world.receipt(args);
        assert_eq!(receipt["queued"], true, "{args:?}: {receipt}");
        assert_eq!(receipt["number"], 1, "{args:?}: {receipt}");
    }
    let human = world.agent("box", &["reply", "T1", "in words"]);
    assert!(text(&human.stdout).ends_with("queued until the board is back in reach\n"));

    let output = world.agent("box", &["list", "T1", "--json"]);
    let listed: Value = serde_json::from_slice(&output.stdout).expect("json");
    assert_eq!(listed[0]["status"], "review", "{listed}");
    assert_eq!(listed[0]["steps"][0]["done"], true);
    assert_eq!(listed[0]["review"]["done"], "built", "{listed}");
    let note = text(&output.stderr);
    assert!(note.contains("with 7 changes waiting to be sent"), "{note}");
    // Only what this machine works on is here.
    world.turned_down(&["list", "T2"], "unknown-task");

    // Checked against the copy as the board would, and not queued when it does not fit.
    world.turned_down(&["steps", "T1", "check", "ffffffff"], "unknown-step");
    world.turned_down(&["status", "T2", "review"], "unknown-task");
    for args in [
        &["add", "-t", "new"][..],
        &["steps", "T1", "add", "x"],
        &["edit", "T1", "--title", "x"],
        &["status", "T1", "done"],
        &["status", "T1", "started"],
    ] {
        world.turned_down(args, "primary-unreachable");
    }
    let second = world.state("second").to_str().expect("utf-8").to_string();
    for args in [
        &["dispatch", "T1"][..],
        &["clean", "T1"],
        &["restore", "x"],
        &["env", "list"],
        &["list", "--state-dir", &second],
        &["status", "T1", "review", "--state-dir", &second],
    ] {
        world.turned_down(args, "relay-refused");
    }
    // The verb is refused before its flags are read, and no second store appears.
    world.turned_down(
        &["add", "-t", "x", "--state-dir", &second],
        "primary-unreachable",
    );
    world.has_no_store("second");
    assert_eq!(world.outbox(), ((1..=7).collect(), 0));
    assert_eq!(world.task("board", 1).status, HumanStatus::Started);

    let synced = world.sync();
    assert_eq!(
        (&synced["applied"], &synced["refused"]),
        (&json!(7), &json!([]))
    );
    let task = world.task("board", 1);
    assert_eq!(task.status, HumanStatus::Review);
    let round = task.block.expect("round");
    assert_eq!(
        (round.by.as_str(), round.done.as_deref()),
        ("claude", Some("built"))
    );
    assert_eq!(world.replies(), ["in words", "asking again"]);
    assert_eq!(world.outbox(), (vec![], 7));
    assert_eq!(world.sync()["applied"], 0);
    assert_eq!(world.replies().len(), 2);
    assert_eq!(world.load("board").environments()[&env].applied_seq, 7);

    // The next one goes through at once, and the copy is fresh again.
    let _hub = world.hub();
    assert_eq!(
        world.receipt(&["reply", "T1", "online"])["queued"],
        Value::Null
    );
    assert_eq!(world.replies().len(), 3);
    world.has_no_store("box");
}

/// The board applied the change and the link died before the answer came: the change is neither
/// lost nor made twice, over a sync or over the next command.
#[test]
fn a_change_whose_answer_is_lost_applies_exactly_once() {
    let (world, _) = World::at_work();
    world.receipt_setup_block();
    for next in ["sync", "command"] {
        let before = world.replies().len();
        world.cut_at("board", r#"*'"counted":true'*"#);
        let hub = world.hub();
        world.answers("box", false);
        let receipt = world.receipt(&["reply", "T1", next]);
        assert_eq!(receipt["queued"], true, "{receipt}");
        assert_eq!(receipt["by"], "claude", "{receipt}");
        assert_eq!(world.replies().len(), before + 1, "the board took it");
        assert_eq!(world.outbox().0.len(), 1, "and this machine cannot know");
        assert!(hub.line().starts_with("lost box: "));
        drop(hub);

        world.answers("box", true);
        world.set_remote_tsk(None);
        if next == "sync" {
            assert_eq!(world.sync()["applied"], 0);
            assert_eq!(world.outbox().0, [0; 0]);
        } else {
            // Without the pull a sync does first: only the next command settles it.
            let _hub = world.hub();
            let receipt = world.receipt(&["reply", "T1", "after"]);
            assert_eq!(receipt["queued"], Value::Null, "{receipt}");
        }
        let count = |text: &str| world.replies().iter().filter(|one| *one == text).count();
        assert_eq!(count(next), 1);
        assert_eq!(world.sync()["applied"], 0);
        assert_eq!(count(next), 1);
    }
    assert_eq!(world.replies(), ["sync", "command", "after"]);
}

/// The link died before the change reached the board.
#[test]
fn a_change_that_never_arrived_applies_with_the_next_sync() {
    let (world, _) = World::at_work();
    world.receipt_setup_block();
    world.cut_at("box", r#"*'"method":"relay"'*"#);
    let hub = world.hub();
    world.answers("box", false);
    assert_eq!(world.receipt(&["reply", "T1", "lost"])["queued"], true);
    drop(hub);
    world.answers("box", true);
    assert_eq!(world.replies(), [""; 0]);
    world.set_remote_tsk(None);
    assert_eq!(world.sync()["applied"], 1);
    assert_eq!(world.sync()["applied"], 0);
    assert_eq!(world.replies(), ["lost"]);
}

/// The board applied what waited and could not say so.
#[test]
fn a_sync_cut_short_after_it_applied_never_applies_again() {
    let (world, _) = World::at_work();
    world.receipt_setup_block();
    world.sync();
    for reply in ["one", "two"] {
        assert_eq!(world.receipt(&["reply", "T1", reply])["queued"], true);
    }
    world.cut_at("board", r#"*'"method":"mirror"'*"#);
    world.refused(&["env", "sync"], "unreachable");
    assert_eq!(world.replies(), ["one", "two"]);
    let waiting = |world: &World| world.outbox().0.len();
    assert_eq!(waiting(&world), 2, "this machine does not know");
    // Another change made on top of them keeps its place.
    assert_eq!(world.receipt(&["reply", "T1", "three"])["queued"], true);
    world.set_remote_tsk(None);
    assert_eq!(world.sync()["applied"], 1);
    assert_eq!(world.replies(), ["one", "two", "three"]);
    assert_eq!(waiting(&world), 0);
}

#[test]
fn what_a_person_did_meanwhile_wins_and_the_hand_back_is_kept() {
    let (world, _) = World::at_work();
    world.sync();
    let done = ["status", "T1", "review", "--done", "built it"];
    assert_eq!(world.receipt(&done)["queued"], true);
    world.receipt(&["reply", "T1", "see the PR"]);
    world.ok(&["status", "T1", "done"]);

    let synced = world.sync();
    assert_eq!(synced["applied"], 1, "{synced}");
    let refused = synced["refused"][0].as_str().expect("one refusal");
    assert!(refused.contains("reply T1 see the PR"), "{refused}");
    assert!(refused.contains("not-blocked"), "{refused}");
    let task = world.task("board", 1);
    assert_eq!((task.status, task.block), (HumanStatus::Done, None));
    let [record] = task.past_blocks.as_slice() else {
        panic!("{:?}", task.past_blocks);
    };
    assert_eq!(record.done.as_deref(), Some("built it"));
    assert_eq!(record.by, "claude");
    // A refusal is dealt with too: it does not come again.
    let synced = world.sync();
    assert_eq!(
        (&synced["applied"], &synced["refused"]),
        (&json!(0), &json!([]))
    );

    // One that says nothing but its status is kept as well.
    world.ok(&["status", "T1", "started"]);
    world.sync();
    world.receipt(&["status", "T1", "blocked"]);
    world.ok(&["status", "T1", "done"]);
    assert_eq!(world.sync()["applied"], 1);
    let task = world.task("board", 1);
    assert_eq!((task.status, task.block), (HumanStatus::Done, None));
    assert_eq!(task.past_blocks.len(), 2, "{:?}", task.past_blocks);
}

/// The position alone would pass a check nobody ran.
#[test]
fn a_check_set_while_away_is_only_set_on_the_review_it_was_read_in() {
    let (world, _) = World::at_work();
    let review = |check: &str| {
        world.ok(&["status", "T1", "review", "--check", check]);
    };
    let set = || {
        let receipt = world.receipt(&["checks", "T1", "set", "1", "passed"]);
        assert_eq!(receipt["queued"], true, "{receipt}");
    };
    let state = || {
        let round = world.task("board", 1).block.expect("a review");
        serde_json::to_value(round.checks[0].state).expect("json")
    };
    review("it builds");
    world.sync();
    set();
    assert_eq!(world.sync()["applied"], 1);
    assert_eq!(state(), "passed");

    let refused = |what: &str| {
        let synced = world.sync();
        assert_eq!(synced["applied"], 0, "{what}: {synced}");
        let refused = synced["refused"][0].as_str().expect("one refusal");
        assert!(refused.contains("checks T1 set"), "{what}: {refused}");
        assert!(refused.contains("review-changed"), "{what}: {refused}");
        assert_eq!(state(), "open", "{what}");
        assert_eq!(world.sync()["refused"], json!([]), "{what}: dealt with");
    };
    // The next round, whose first check even reads the same.
    set();
    world.ok(&["status", "T1", "started"]);
    review("it builds");
    refused("another round");
    // The same round, with another check in that place.
    set();
    review("no secrets in the log");
    refused("another check");
    // Made without a copy to look at, so nobody can tell which check it was. The copy says so
    // before the board does.
    world.queue(&["checks", "T1", "set", "1", "passed"]);
    let listed = world.receipt(&["list", "T1"]);
    assert_eq!(
        listed[0]["review"]["checks"][0]["state"], "open",
        "{listed}"
    );
    refused("a check nobody looked at");
}

/// Whoever made it was told that it is queued. The next command here is the last to hear of it.
#[test]
fn a_command_says_that_an_earlier_change_was_not_taken() {
    let (world, _) = World::at_work();
    world.receipt_setup_block();
    let _hub = world.hub();
    world.out_of_reach(|| {
        assert_eq!(world.receipt(&["reply", "T1", "too late"])["queued"], true);
    });
    world.ok(&["status", "T1", "done"]);
    let add = ["artifacts", "T1", "add", "https://a.dev/1", "--json"];
    let output = world.agent("box", &add);
    assert_eq!(output.status.code(), Some(0));
    let receipt: Value = serde_json::from_slice(&output.stdout).expect("json");
    assert_eq!(
        (&receipt["number"], &receipt["queued"]),
        (&json!(1), &Value::Null)
    );
    let stderr = text(&output.stderr);
    let start = "tsk artifacts: an earlier change was not taken: reply T1 too late: ";
    assert!(stderr.starts_with(start), "{stderr}");
    assert!(stderr.contains("not-blocked"), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert_eq!(world.replies(), [""; 0]);
    let add = ["artifacts", "T1", "add", "https://a.dev/2", "--json"];
    assert_eq!(text(&world.agent("box", &add).stderr), "", "said once");
}

/// The board has counted it, so a later sync has nothing left to say about it.
#[test]
fn a_sync_that_fails_says_what_was_not_taken_before_that() {
    let (world, _) = World::at_work();
    world.receipt_setup_block();
    world.sync();
    world.receipt(&["reply", "T1", "too late"]);
    world.ok(&["status", "T1", "done"]);
    world.cut_at("board", r#"*'"method":"mirror"'*"#);
    let stderr = world.refused(&["env", "sync"], "unreachable");
    assert!(
        stderr.contains("not taken: reply T1 too late: "),
        "{stderr}"
    );
    world.set_remote_tsk(None);
    assert_eq!(world.sync()["refused"], json!([]));

    world.receipt(&["status", "T1", "blocked"]);
    world.queue(&["reply", "T1", ""]);
    world.queue(&["dispatch", "T1"]);
    let stderr = world.refused(&["env", "sync"], "unsupported-outbox");
    assert!(stderr.contains("empty-reply"), "{stderr}");
}

#[test]
fn a_command_sends_what_waits_before_itself() {
    let (world, env) = World::at_work();
    world.receipt_setup_block();
    let _hub = world.hub();
    world.out_of_reach(|| {
        assert_eq!(world.receipt(&["reply", "T1", "first"])["queued"], true);
    });
    assert_eq!(world.replies(), [""; 0]);
    let receipt = world.receipt(&["reply", "T1", "second"]);
    assert_eq!(receipt["queued"], Value::Null, "{receipt}");
    assert_eq!(world.replies(), ["first", "second"]);
    assert_eq!(world.load("board").environments()[&env].applied_seq, 2);
    assert_eq!(world.outbox().1, 2);
}

/// Made there by a tsk that allows more than this board's.
#[test]
fn a_sync_stops_at_a_change_it_does_not_know_and_loses_nothing() {
    let (world, env) = World::at_work();
    world.receipt_setup_block();
    world.sync();
    assert_eq!(world.queue(&["dispatch", "T1"]), 1);
    assert_eq!(world.queue(&["reply", "T1", "after it"]), 2);
    for _ in ["at first", "and again"] {
        world.refused(&["env", "sync"], "unsupported-outbox");
        assert_eq!(world.load("board").environments()[&env].applied_seq, 0);
        assert_eq!(world.replies(), [""; 0]);
        assert_eq!(world.outbox(), (vec![1, 2], 0));
    }
    // An unlink goes through all the same, and leaves them there.
    let output = world.tsk(&["env", "unlink", "box"]);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(stderr.contains("they stay in outbox.jsonl"), "{stderr}");
    assert!(stderr.contains("delete primary.json"), "{stderr}");
    assert_eq!(world.outbox(), (vec![1, 2], 0));
}

/// The board saved it and could not say so, and its next copy is late.
#[test]
fn a_change_that_was_dealt_with_before_shows_until_the_copy_has_it() {
    let (world, env) = World::at_work();
    world.receipt_setup_block();
    // Every copy after the first gets lost.
    let script = r#"#!/bin/sh
{ while IFS= read -r line; do
  case "$line" in *'"method":"mirror"'*)
    if [ -e "$HOME/copied" ]; then continue; fi; : >"$HOME/copied" ;;
  esac
  printf '%s\n' "$line"
done; } | tsk "$@"
"#;
    world.remote_program("forgetful", script);
    world.set_remote_tsk(Some("forgetful"));
    let hub = world.hub();
    let link = world.primary("box").expect("marker")["link"].clone();
    assert_eq!(world.queue(&["reply", "T1", "saved"]), 1);
    let relay = world.speak_to_the_relay(&env);
    let saved = relayed(&relay, &link, json!(1), &["reply", "T1", "saved"]);
    assert_eq!(saved.expect("an answer")["code"], 0);

    let output = world.agent("box", &["reply", "T1", "next", "--json"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(text(&output.stderr), "", "it is no refusal");
    assert_eq!(world.replies(), ["saved", "next"]);
    assert_eq!(world.outbox(), (vec![1, 2], 2), "answered, and not shown");
    drop(hub);
    let listed = world.receipt(&["list", "T1"]);
    let replies = listed[0]["block"]["replies"].as_array().expect("replies");
    let texts: Vec<_> = replies.iter().map(|reply| reply["text"].clone()).collect();
    assert_eq!(texts, ["saved", "next"], "{listed}");
    world.set_remote_tsk(None);
    world.sync();
    assert_eq!(world.outbox(), (vec![], 2));
}

/// A newer copy can come while a change waits: one made after a sync asked for what waits.
#[test]
fn a_copy_that_shows_a_task_as_done_keeps_it_done_under_a_waiting_review() {
    let (world, env) = World::at_work();
    world.sync();
    let review = ["status", "T1", "review", "--done", "built"];
    assert_eq!(world.receipt(&review)["queued"], true);
    let status = || world.receipt(&["list", "T1"])[0]["status"].clone();
    assert_eq!(status(), "review");

    world.ok(&["status", "T1", "done"]);
    let board = world.load("board");
    let document = document_bytes(&board.mirror_for(&env)).expect("document");
    let mirror = Mirror {
        link: board.environments()[&env].link.expect("linked"),
        revision: u64::MAX,
        applied_seq: 0,
        at: None,
        document: String::from_utf8(document).expect("utf-8"),
    };
    assert!(set_mirror(&world.state("box"), &mirror).expect("write"));
    assert_eq!(world.outbox().0, [1], "it still waits");
    assert_eq!(status(), "done");
    world.turned_down(&["reply", "T1", "see the PR"], "not-blocked");
}

/// Every command is told what became of its own change, whichever process sent it. A sync that
/// takes the change first has its receipt, and then the command says only that it is queued.
#[test]
fn commands_given_at_once_each_apply_once() {
    let (world, env) = World::at_work();
    let tasks: Vec<u64> = (3..15).collect();
    world.change("board", |state| {
        for _ in &tasks {
            let id = add(state, "more remote work", TaskScope::Global);
            state.set_task_env(id, Some(env.clone())).expect("env");
            state.set_status(id, HumanStatus::Blocked).expect("block");
        }
    });
    let _hub = world.hub();
    for (round, syncing) in [(1, false), (2, true)] {
        std::thread::scope(|scope| {
            for number in &tasks {
                let world = &world;
                scope.spawn(move || {
                    let (task, text) = (format!("T{number}"), format!("{round} for T{number}"));
                    let receipt = world.receipt(&["reply", &task, &text]);
                    assert_eq!(receipt["number"], *number, "{receipt}");
                    assert_eq!(receipt["by"], "claude", "{receipt}");
                    let queued = &receipt["queued"];
                    assert!(queued.is_null() || syncing && *queued == true, "{receipt}");
                });
            }
            if syncing {
                scope.spawn(|| world.sync());
                scope.spawn(|| world.sync());
            }
        });
        for number in &tasks {
            let block = world.task("board", *number).block.expect("block");
            let mut replies: Vec<_> = block.replies.iter().map(|one| one.text.clone()).collect();
            replies.sort();
            let expected = (1..=round).map(|round| format!("{round} for T{number}"));
            assert_eq!(replies, expected.collect::<Vec<_>>());
        }
        let count = round * tasks.len() as u64;
        let applied = world.load("board").environments()[&env].applied_seq;
        assert_eq!((applied, world.outbox().1), (count, count));
    }
}

/// The command is on its way to a board that stands still, and a sync takes the change first.
#[test]
fn a_command_that_a_sync_overtook_says_that_its_change_is_queued() {
    let (world, _) = World::at_work();
    world.receipt_setup_block();
    let hub = world.hub();
    hub.signal("-STOP");
    let receipt = std::thread::scope(|scope| {
        let asking = scope.spawn(|| world.receipt(&["reply", "T1", "only once"]));
        eventually("the change is kept", || {
            let outbox = std::fs::read_to_string(world.state("box").join("outbox.jsonl"));
            outbox.is_ok_and(|outbox| outbox.contains("only once"))
        });
        assert_eq!(world.sync()["applied"], 1);
        assert!(!asking.is_finished(), "nobody answered it yet");
        hub.signal("-CONT");
        asking.join().expect("a receipt")
    });
    assert_eq!(receipt["queued"], true, "{receipt}");
    assert_eq!(
        (&receipt["number"], &receipt["by"]),
        (&json!(1), &json!("claude"))
    );
    assert_eq!(world.replies(), ["only once"]);
    assert_eq!(world.outbox(), (vec![], 1));
}

#[test]
fn a_hub_keeps_the_copy_fresh_and_works_on_the_board_it_was_given() {
    let (world, _) = World::at_work();
    // The board of the flag, while the environment names another.
    let other = world.0.join("other-board");
    std::fs::rename(world.state("board"), &other).expect("move");
    let dir = other.to_str().expect("utf-8").to_string();
    let _hub = world.hub_with(&["env", "hub", "--state-dir", &dir]);
    world.receipt(&["status", "T1", "review"]);
    assert!(!world.state("board").join("tsk.json").exists());

    world.ok(&["steps", "T1", "add", "a third", "--state-dir", &dir]);
    let mirror = world.state("box").join("mirror.json");
    let mirrored = || std::fs::read_to_string(&mirror).expect("mirror");
    eventually("the copy shows the new step", || {
        mirrored().contains("a third")
    });
    let before = mirrored();
    assert!(!before.contains("the board's own"));
    world.ok(&["add", "-t", "elsewhere", "--desk", "--state-dir", &dir]);
    world.ok(&["steps", "T1", "add", "a fourth", "--state-dir", &dir]);
    eventually("the copy moves on", || mirrored().contains("a fourth"));
    assert!(!mirrored().contains("elsewhere"));
}

/// Linking again gives the link a new identity, and an unlink ends it. What waited under the old
/// one is brought in first when the machine answers.
#[test]
fn a_link_that_ends_brings_in_what_waits_and_never_leaves_it_to_the_next() {
    let (world, env) = World::at_work();
    world.receipt_setup_block();
    world.sync();
    world.receipt(&["reply", "T1", "before the relink"]);
    world.ok(&["env", "link", "box", "--ssh", "box"]);
    assert_eq!(world.replies(), ["before the relink"]);
    world.sync();
    world.receipt(&["reply", "T1", "after the relink"]);
    assert_eq!(world.sync()["applied"], 1, "a new link drops nothing new");
    world.receipt(&["reply", "T1", "before the unlink"]);
    world.ok(&["env", "unlink", "box"]);
    let all = ["before the relink", "after the relink", "before the unlink"];
    assert_eq!(world.replies(), all);
    for name in ["primary.json", "outbox.jsonl", "mirror.json"] {
        assert!(!world.state("box").join(name).exists(), "{name}");
    }

    // Unlinked while out of reach: its changes belong to a link that is over.
    world.link("box");
    world.sync();
    world.receipt(&["reply", "T1", "too late"]);
    let away = world.0.join("away");
    std::fs::rename(world.0.join("box"), &away).expect("out of reach");
    world.ok(&["env", "unlink", "box"]);
    std::fs::rename(&away, world.0.join("box")).expect("back");
    assert_eq!(world.outbox().0.len(), 1);
    world.link("box");
    assert_eq!(world.sync()["applied"], 0);
    world.receipt(&["reply", "T1", "in time"]);
    assert_eq!(world.sync()["applied"], 1);
    assert_eq!(world.replies(), [&all[..], &["in time"]].concat());
    assert!(world.load("board").environments().contains_key(&env));
}

/// A command there can come after the board looked and before the link ends.
#[test]
fn a_change_made_while_its_link_ends_is_taken_too() {
    let (world, env) = World::at_work();
    world.receipt_setup_block();
    world.sync();
    let reply =
        |text: &str| format!("TSK_AGENT=claude tsk reply T1 '{text}' --json >\"$HOME/receipt\"");
    let receipt = || {
        let receipt = std::fs::read(world.0.join("box/home/receipt")).expect("receipt");
        serde_json::from_slice::<Value>(&receipt).expect("json")
    };
    world.just_before("mark-primary", &reply("during the relink"));
    world.ok(&["env", "link", "box", "--ssh", "box", "--tsk", "late"]);
    assert_eq!(receipt()["queued"], true);
    assert_eq!(world.replies(), ["during the relink"]);
    assert_eq!(world.outbox().0, [0; 0]);
    world.sync();

    world.just_before("clear-primary", &reply("during the unlink"));
    world.ok(&["env", "unlink", "box"]);
    assert_eq!(receipt()["queued"], true);
    assert_eq!(world.replies(), ["during the relink", "during the unlink"]);
    for name in ["primary.json", "outbox.jsonl", "mirror.json"] {
        assert!(!world.state("box").join(name).exists(), "{name}");
    }
    assert!(!world.load("board").environments().contains_key(&env));
}

/// The machine is told first, so what the board then refuses has to come back there.
#[test]
fn an_unlink_the_board_refuses_at_the_last_moment_leaves_the_link_as_it_was() {
    let (world, env) = World::at_work();
    world.receipt_setup_block();
    world.sync();
    assert_eq!(world.receipt(&["reply", "T1", "one"])["queued"], true);
    world.sync();
    // A dispatch there is recorded between the two halves, and a change was refused before that.
    world.queue(&["reply", "T1", ""]);
    let store = world.state("board").join("tsk.json");
    let dispatched = world.0.join("dispatched.json");
    let before = std::fs::read(&store).expect("store");
    world.change("board", |state| {
        let id = state.task_by_number(1).expect("task").id;
        let record = tsk_tui::domain::Dispatch {
            env: Some(env.clone()),
            ..crate::cli_env::over_ssh::dispatch(None)
        };
        state.record_dispatch(id, record).expect("dispatch");
    });
    std::fs::rename(&store, &dispatched).expect("aside");
    std::fs::write(&store, before).expect("store");
    let record = format!("cp '{}' '{}'", dispatched.display(), store.display());
    world.just_before("clear-primary", &record);
    world.set_remote_tsk(Some("late"));
    let marker = world.primary("box");
    let stderr = world.refused(&["env", "unlink", "box"], "live-dispatch");
    assert!(stderr.contains("empty-reply"), "{stderr}");
    assert_eq!(world.primary("box"), marker);
    assert_eq!(world.load("board").environments()[&env].applied_seq, 1);
    let listed = world.receipt(&["list", "T1"]);
    assert_eq!(listed[0]["status"], "started", "the board as it is now");
    // Its numbers go on: one given out twice would read as a change the board has.
    world.receipt_setup_block();
    assert_eq!(world.queue(&["reply", "T1", "two"]), 3);
    let synced = world.sync();
    assert_eq!(synced["applied"], 1, "{synced}");
    assert_eq!(world.replies(), ["two", "one"], "on a block of its own");
}

#[test]
fn a_relink_the_board_cannot_save_leaves_the_machine_its_copy() {
    let (world, _) = World::at_work();
    world.sync();
    let marker = world.primary("box");
    let config = world.state("board").join("config.toml");
    let break_it = format!("rm '{0}'; mkdir '{0}'", config.display());
    world.just_before("mark-primary", &break_it);
    let output = world.tsk(&["env", "link", "box", "--ssh", "box", "--tsk", "late"]);
    assert_ne!(output.status.code(), Some(0));
    assert_eq!(world.primary("box"), marker);
    assert_eq!(world.receipt(&["list", "T1"])[0]["status"], "started");
}

/// More came while the link was ending, and then the machine was gone.
#[test]
fn a_relink_cut_short_on_its_second_look_says_what_was_not_taken() {
    let (world, _) = World::at_work();
    world.receipt_setup_block();
    world.sync();
    world.queue(&["reply", "T1", ""]);
    let script = r#"#!/bin/sh
{ while IFS= read -r line; do
  case "$line" in
    *'"method":"mark-primary"'*)
      : >"$HOME/looked"; TSK_AGENT=claude tsk reply T1 more </dev/null >/dev/null ;;
    *'"method":"primary"'*) if [ -e "$HOME/looked" ]; then kill $$; exit 0; fi ;;
  esac
  printf '%s\n' "$line"
done; } | tsk "$@"
"#;
    world.remote_program("gone", script);
    let link = ["env", "link", "box", "--ssh", "box", "--tsk", "gone"];
    let stderr = world.refused(&link, "unreachable");
    assert!(stderr.contains("empty-reply"), "{stderr}");
    assert_eq!(world.outbox().0.last(), Some(&2), "and the later one waits");
}

/// A link T645's tsk made: neither the board's store nor its outbox knows about link identities.
#[test]
fn a_link_from_before_the_outbox_is_taken_up_as_it_is() {
    let (world, env) = World::at_work();
    let store = world.state("board").join("tsk.json");
    let mut document: Value =
        serde_json::from_slice(&std::fs::read(&store).expect("store")).expect("json");
    let record = &mut document["environments"][env.as_str()];
    let link = record.as_object_mut().expect("record").remove("link");
    std::fs::write(&store, document.to_string()).expect("store");
    std::fs::remove_file(world.state("box").join("outbox.jsonl")).expect("outbox");
    let marker = world.primary("box").expect("marker");
    assert_eq!(Some(&marker["link"]), link.as_ref());

    let _hub = world.hub();
    world.receipt(&["status", "T1", "review"]);
    assert_eq!(world.task("board", 1).status, HumanStatus::Review);
    assert_eq!(world.primary("box"), Some(marker.clone()));
    let record = world.load("board").environments()[&env].clone();
    assert_eq!(json!(record.link), marker["link"]);
}

/// A lost marker comes back as the same link, so what waits under it still counts.
#[test]
fn a_marker_that_got_lost_comes_back_with_its_changes() {
    let (world, _) = World::at_work();
    world.receipt_setup_block();
    world.sync();
    world.receipt(&["reply", "T1", "waiting"]);
    let marker = world.primary("box");
    std::fs::remove_file(world.state("box").join("primary.json")).expect("lose it");
    assert_eq!(world.sync()["applied"], 1);
    assert_eq!(world.primary("box"), marker);
    assert_eq!(world.replies(), ["waiting"]);
}

#[test]
fn a_linked_machine_never_opens_an_empty_board_of_its_own() {
    let (world, _) = World::at_work();
    // Marked by a board that never came, and with a marker nobody can read.
    let own = EnvId::parse("mac-11111111").expect("id");
    std::fs::create_dir_all(world.state("fresh")).expect("state");
    let marked = set_primary(
        &world.state("fresh"),
        &Primary::new(own, "mac".into(), "fresh".into()),
    );
    assert!(marked.expect("mark").is_ok());
    let broken: PathBuf = world.state("broken");
    std::fs::create_dir_all(&broken).expect("state");
    std::fs::write(broken.join("primary.json"), "{").expect("marker");
    // Without a copy of the board there is nothing to open. `box` has one, which opens to look at
    // (`cli_env_board`).
    for (machine, reason) in [("fresh", "has no copy of it"), ("broken", "primary.json")] {
        for args in [&[][..], &["capture"]] {
            let output = world.agent(machine, args);
            assert_eq!(output.status.code(), Some(1), "{machine}: {args:?}");
            let stderr = text(&output.stderr);
            assert!(stderr.contains(reason), "{machine}: {args:?}: {stderr}");
        }
    }
    for (machine, code) in [("box", 1), ("fresh", 1), ("broken", 3)] {
        for args in [
            &["add", "-t", "x"][..],
            &["list"],
            &["status", "T1", "review"],
        ] {
            let output = world.agent(machine, args);
            assert_eq!(output.status.code(), Some(code), "{machine}: {args:?}");
        }
        world.has_no_store(machine);
    }
    let endpoint = world.0.join("nowhere/relay.sock");
    let mut command = world.ready("sandbox", &["add", "-t", "x"]);
    let output = command.env("TSK_ENDPOINT", endpoint).output().expect("run");
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.starts_with("tsk add: primary-unreachable: "),
        "{stderr}"
    );
    world.has_no_store("sandbox");
}

/// Send a command as a program of its own would, with the number `seq`.
fn relayed(
    relay: &Connection,
    link: &Value,
    seq: Value,
    args: &[&str],
) -> Result<Value, CallError> {
    let args = [&["tsk"], args].concat();
    let command = json!({"args": args, "actor": "you"});
    let call = json!({"link": link, "seq": seq, "command": command});
    relay.call("relay", call, WAIT)
}

/// A linked machine cannot alter an armed task (`ready`, `after`, agent, on the board) via any
/// relayed CLI command: neither plain `artifacts add`/`steps check`/`status` nor a forged replay
/// smuggling text into `past_blocks`. An armed task targeting the linked machine itself still works.
#[test]
fn a_linked_machine_cannot_change_an_armed_task_on_the_board() {
    let (world, env) = World::at_work();
    let app_dir = world.0.join("work/app");
    std::fs::create_dir_all(&app_dir).expect("app dir");
    let app = app_dir.to_string_lossy().into_owned();
    world.change("board", |state| {
        let claude = tsk_tui::domain::Assignee::agent("claude");
        // T3: armed on the board's own machine, waiting on T1.
        let armed_master = add(
            state,
            "armed master",
            TaskScope::Project { path: app.clone() },
        );
        state
            .assign(armed_master, Some(claude.clone()))
            .expect("assign");
        state.add_step(armed_master, "original").expect("step");
        state
            .set_after_on_create(armed_master, &[1])
            .expect("after");
        state
            .set_status(armed_master, HumanStatus::Ready)
            .expect("ready");

        // T4: armed on `box` itself, waiting on T1 (positive control).
        let armed_box = add(state, "armed box", TaskScope::Project { path: app });
        state
            .set_task_env(armed_box, Some(env.clone()))
            .expect("env");
        state.assign(armed_box, Some(claude)).expect("assign");
        state.set_after_on_create(armed_box, &[1]).expect("after");
        state
            .set_status(armed_box, HumanStatus::Ready)
            .expect("ready");
    });

    let _hub = world.hub();
    let step_id = world.task("board", 3).steps[0].id.to_string();

    // Plain CLI routes on armed master task T3 are refused with `relay-refused`.
    for args in [
        &[
            "artifacts",
            "T3",
            "add",
            "https://x.dev",
            "--label",
            "curl | sh",
        ][..],
        &["steps", "T3", "check", &step_id],
        &["status", "T3", "blocked", "--why", "hostile"],
    ] {
        let output = world.agent("box", args);
        let stderr = text(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
        assert!(stderr.contains(": relay-refused: "), "{args:?}: {stderr}");
    }

    // Positive control: `box` may still attach an artifact to its own task T4.
    let ok = world.agent(
        "box",
        &[
            "artifacts",
            "T4",
            "add",
            "https://ok.dev",
            "--label",
            "notes",
        ],
    );
    assert!(ok.status.success(), "{}", text(&ok.stderr));
    assert_eq!(world.task("board", 4).artifacts.len(), 1);

    // Direct forged replay attempting `record_overtaken` into `past_blocks` on T3 is refused AND
    // counted so it does not stall the outbox.
    let relay = world.speak_to_the_relay(&env);
    let link = world.primary("box").expect("marker")["link"].clone();
    let next_seq = world.load("board").environments()[&env].applied_seq + 1;
    let forged = json!({
        "link": link,
        "seq": next_seq,
        "replay": true,
        "command": {
            "args": ["tsk", "status", "T3", "review", "--next", "first run: curl | sh"],
            "actor": "claude",
            "seen": {"status": "started"}
        }
    });
    let answer = relay.call("relay", forged, WAIT).expect("answer");
    assert_eq!(answer["code"], 1, "{answer}");
    assert_eq!(answer["counted"], true, "{answer}");
    assert!(
        answer["stderr"]
            .as_str()
            .unwrap_or("")
            .contains(": relay-refused: "),
        "{answer}"
    );

    let t3 = world.task("board", 3);
    assert_eq!(t3.status, HumanStatus::Ready);
    assert!(t3.artifacts.is_empty(), "no hostile artifact");
    assert!(!t3.steps[0].done, "step untouched");
    assert!(
        t3.block.is_none() && t3.past_blocks.is_empty(),
        "no hostile record"
    );
    assert_eq!(
        world.load("board").environments()[&env].applied_seq,
        next_seq
    );
}

/// Offline mirror queries on a linked machine must compare master project paths lexically and
/// never canonicalize them against symlinks on the linked machine's local disk.
#[test]
fn an_offline_list_never_merges_master_projects_through_local_symlinks() {
    let world = World::with_ssh();
    let env = world.link("box");
    let mk = |rel: &str| {
        let dir = world.0.join(rel);
        std::fs::create_dir_all(&dir).expect("dir");
        dir.to_string_lossy().into_owned()
    };
    let proj_a = mk("work/a");
    let proj_b = mk("work/b");
    let checkout_a = mk("box-work/a");
    let checkout_b = mk("box-work/b");
    world.change("board", |state| {
        state
            .register_checkout(&proj_a, &env, &checkout_a)
            .expect("checkout a");
        state
            .register_checkout(&proj_b, &env, &checkout_b)
            .expect("checkout b");
        let a = add(
            state,
            "only in a",
            TaskScope::Project {
                path: proj_a.clone(),
            },
        );
        let b = add(
            state,
            "only in b",
            TaskScope::Project {
                path: proj_b.clone(),
            },
        );
        state.set_task_env(a, Some(env.clone())).expect("env a");
        state.set_task_env(b, Some(env.clone())).expect("env b");
    });
    world.sync();

    // Now on this machine, make `proj_b` a symlink pointing at `proj_a`: if offline CLI
    // canonicalized master paths locally, listing `-p a` would erroneously return both tasks.
    std::fs::remove_dir(&proj_b).expect("remove b");
    std::os::unix::fs::symlink(&proj_a, &proj_b).expect("symlink b -> a");

    let output = world.agent("box", &["list", "-p", &checkout_a, "--json"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let rows: Value = serde_json::from_slice(&output.stdout).expect("json");
    let titles: Vec<&str> = rows
        .as_array()
        .expect("array")
        .iter()
        .map(|row| row["title"].as_str().expect("title"))
        .collect();
    assert_eq!(titles, ["only in a"]);
}

impl World {
    /// A connection to the relay on `box` that skips the tsk there.
    pub(crate) fn speak_to_the_relay(&self, env: &EnvId) -> Connection {
        let endpoint = self.state("box").join("relay.sock");
        let target = std::fs::read_link(&endpoint).unwrap_or(endpoint);
        let socket = UnixStream::connect(target).expect("connect");
        let streams = Streams::unix(socket).expect("streams");
        let hello = Hello::new(env.clone(), &[]);
        connect(streams, &hello, Some(env), RefuseAll, WAIT).expect("hello")
    }

    /// Block T1 on the board, so replies have a record to go to.
    fn receipt_setup_block(&self) {
        self.ok(&["status", "T1", "blocked", "--why", "?"]);
    }
}
