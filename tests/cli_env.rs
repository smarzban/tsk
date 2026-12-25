//! `tsk env` and everything that names an environment, end to end: the real binary on both
//! sides, each with a home and a state directory of its own. Only `ssh` is a stand-in, which
//! does what sshd does: hand the command line to a login shell on "the other machine".

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{json, Value};
use tsk_tui::domain::{DomainState, EnvId, ProvenanceOrigin, TaskScope};
use tsk_tui::store::TaskStore;
use tsk_tui::transport::{connect_command, CallError, ConnectError, Hello, RefuseAll};

const TSK: &str = env!("CARGO_BIN_EXE_tsk");
const WAIT: Duration = Duration::from_secs(30);

/// A temp directory holding every machine of one test.
struct World(PathBuf);

impl World {
    fn new() -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "tsk-cli-env-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("root");
        // macOS reaches its temp directory through a link. Windows would get a `\\?\` path,
        // which no process can start in.
        Self(if cfg!(unix) {
            root.canonicalize().expect("root")
        } else {
            root
        })
    }

    /// The state directory of `machine`.
    fn state(&self, machine: &str) -> PathBuf {
        self.0.join(machine).join("state")
    }

    /// A bare environment for `machine`: nothing of the person running the tests reaches it.
    fn command(&self, machine: &str, program: &str) -> Command {
        let home = self.0.join(machine).join("home");
        std::fs::create_dir_all(&home).expect("home");
        let mut command = Command::new(program);
        for (name, _) in std::env::vars_os() {
            let text = name.to_string_lossy();
            let foreign = ["TSK_", "HERDR_", "REX_", "GIT_"];
            if text != "TSK_TEST_NO_FSYNC" && foreign.iter().any(|name| text.starts_with(name)) {
                command.env_remove(&name);
            }
        }
        command
            .current_dir(&home)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("TSK_STATE_DIR", self.state(machine));
        command
    }

    fn change<T>(&self, machine: &str, change: impl FnOnce(&mut DomainState) -> T) -> T {
        TaskStore::new(self.state(machine))
            .locked_transition(|state| Ok(change(state)))
            .expect("save")
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn add(state: &mut DomainState, title: &str, scope: TaskScope) -> uuid::Uuid {
    let id = state
        .create(title, None, scope, ProvenanceOrigin::Manual, None)
        .expect("create");
    state.assign_numbers_for_persistence();
    id
}

/// The server on every platform, spoken to over its own stdio with no ssh between.
#[test]
fn serve_answers_over_stdio_and_only_as_the_machine_it_is() {
    let world = World::new();
    world.change("box", |state| add(state, "there", TaskScope::Global));
    let serve = || {
        let mut command = world.command("box", TSK);
        command.args(["env", "serve", "--stdio"]);
        command
    };
    let board = Hello::new(EnvId::parse("board-11111111").expect("id"), &[]);
    let connection = connect_command(&mut serve(), &board, None, RefuseAll, WAIT).expect("connect");
    let id = connection.hello().machine_id.clone();
    let written = std::fs::read_to_string(world.state("box").join("machine-id")).expect("id");
    assert_eq!(id.as_str(), written.trim());
    assert!(connection
        .hello()
        .methods
        .contains(&"capabilities".to_string()));

    let ask = |method: &str, params: Value| connection.call(method, params, WAIT);
    assert_eq!(ask("ping", Value::Null), Ok(Value::Null));
    let capabilities = ask("capabilities", Value::Null).expect("capabilities");
    assert_eq!(capabilities["tasks"], 1);
    assert_eq!(capabilities["primary"], Value::Null);
    let dump = ask("import-dump", Value::Null).expect("dump");
    let document: Value =
        serde_json::from_str(dump["document"].as_str().expect("text")).expect("a store");
    assert_eq!(document["tasks"][0]["title"], "there");
    for (method, params, code) in [
        ("run-anything", Value::Null, "unknown-method"),
        ("mark-primary", json!({"id": "Not An Id"}), "invalid-params"),
    ] {
        assert!(
            matches!(ask(method, params), Err(CallError::Refused(error)) if error.code == code),
            "{method}"
        );
    }
    drop(connection);

    let other = EnvId::parse("other-22222222").expect("id");
    let refused = connect_command(&mut serve(), &board, Some(&other), RefuseAll, WAIT)
        .expect_err("another machine");
    assert_eq!(
        refused.error,
        ConnectError::WrongMachine {
            expected: other,
            found: id
        }
    );
}

#[test]
fn usage_errors_change_nothing_and_exit_2() {
    let world = World::new();
    for args in [
        &["env"][..],
        &["env", "link", "box"],
        &["env", "link", "box", "--ssh=-oProxyCommand=id"],
        &["env", "serve"],
        &["env", "list", "--compact"],
        &["project", "link", "atlas", "--env", "box"],
        &["project", "title", "atlas", "Atlas", "--env", "box"],
        &["edit", "T1", "--env", "a", "--clear-env"],
        &["add", "-t", "x", "--env", "a", "--clear-env"],
        &["list", "T1", "--env", "a"],
    ] {
        let output = world
            .command("board", TSK)
            .args(args)
            .output()
            .expect("run");
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(text(&output.stderr).contains("usage: tsk "), "{args:?}");
    }
    assert!(!world.state("board").exists());
}

#[cfg(unix)]
mod over_ssh {
    use std::io::{BufRead, BufReader, Read};
    use std::process::{Output, Stdio};
    use std::time::SystemTime;

    use tsk_tui::domain::{AgentHost, CleanupOutcome, Dispatch};

    use super::*;

    fn project(path: &str) -> TaskScope {
        TaskScope::Project { path: path.into() }
    }

    fn dispatch(env: Option<EnvId>) -> Dispatch {
        Dispatch {
            argv: vec!["claude".into()],
            worktree: "/srv/w/t1".into(),
            branch: "tsk/t1".into(),
            base: None,
            base_ref: None,
            base_commit: None,
            base_remote: None,
            host: AgentHost::Herdr,
            session: "w1".into(),
            at: SystemTime::now(),
            cleaned: false,
            env,
            operation_id: None,
        }
    }

    impl World {
        /// A world whose `ssh <machine>` reaches a directory of that name, when it exists. `tsk`
        /// there is on the login `PATH`.
        fn with_ssh() -> Self {
            let world = Self::new();
            let (bin, remote_bin) = (world.0.join("bin"), world.0.join("remote-bin"));
            std::fs::create_dir_all(&bin).expect("bin");
            std::fs::create_dir_all(&remote_bin).expect("remote bin");
            std::os::unix::fs::symlink(TSK, remote_bin.join("tsk")).expect("tsk there");
            let script = format!(
                r#"#!/bin/sh
root='{root}'
for word in "$@"; do printf '%s\n' "$word"; done >"$root/ssh-words"
while [ "$1" != -- ]; do shift; done
machine=$2
shift 2
if [ ! -d "$root/$machine" ]; then
  echo "ssh: Could not resolve hostname $machine" >&2
  exit 255
fi
export HOME="$root/$machine/home" TSK_STATE_DIR="$root/$machine/state"
export PATH="$root/remote-bin:/usr/bin:/bin"
mkdir -p "$HOME"
cd "$HOME"
if [ -f .profile ]; then . ./.profile; fi
exec /bin/sh -c "exec $*"
"#,
                root = world.0.display()
            );
            crate::stub::write_stub(&bin.join("ssh"), script, 0o755);
            world
        }

        fn load(&self, machine: &str) -> DomainState {
            TaskStore::new(self.state(machine)).load().expect("load")
        }

        fn machine(&self, name: &str) {
            std::fs::create_dir_all(self.state(name)).expect("machine");
        }

        fn tsk(&self, args: &[&str]) -> Output {
            self.on("board", args)
        }

        fn on(&self, machine: &str, args: &[&str]) -> Output {
            self.ready(machine, args).output().expect("run tsk")
        }

        fn ready(&self, machine: &str, args: &[&str]) -> Command {
            let path = format!("{}:/usr/bin:/bin", self.0.join("bin").display());
            let mut command = self.command(machine, TSK);
            command.args(args).env("PATH", path);
            command
        }

        /// Run on the board, which must succeed, and give back stdout.
        fn ok(&self, args: &[&str]) -> String {
            let output = self.tsk(args);
            assert_eq!(
                output.status.code(),
                Some(0),
                "{args:?}: {}",
                text(&output.stderr)
            );
            text(&output.stdout)
        }

        fn json(&self, args: &[&str]) -> Value {
            let args = [args, &["--json"]].concat();
            serde_json::from_str(&self.ok(&args)).expect("one JSON value")
        }

        /// Run on the board, which must refuse with `code`, and give back stderr.
        fn refused(&self, args: &[&str], code: &str) -> String {
            let output = self.tsk(args);
            let stderr = text(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
            assert!(
                stderr.contains(&format!(": {code}: ")),
                "{args:?}: {stderr}"
            );
            assert!(output.stdout.is_empty(), "{args:?}");
            stderr
        }

        fn link(&self, name: &str) -> EnvId {
            self.machine(name);
            let linked = self.json(&["env", "link", name, "--ssh", name]);
            EnvId::parse(linked["id"].as_str().expect("id")).expect("id")
        }

        fn config(&self) -> String {
            std::fs::read_to_string(self.state("board").join("config.toml")).unwrap_or_default()
        }

        fn primary(&self, machine: &str) -> Option<Value> {
            let marker = std::fs::read(self.state(machine).join("primary.json")).ok()?;
            Some(serde_json::from_slice(&marker).expect("marker"))
        }

        /// A git repository on `machine` with this origin.
        fn repository(&self, machine: &str, name: &str, origin: &str) -> String {
            let path = self.0.join(machine).join("code").join(name);
            std::fs::create_dir_all(&path).expect("repository");
            for args in [
                &["init", "--quiet"][..],
                &["remote", "add", "origin", origin],
            ] {
                let status = self
                    .command(machine, "git")
                    .arg("-C")
                    .arg(&path)
                    .args(args)
                    .status();
                assert!(status.expect("git").success());
            }
            path.to_str().expect("utf-8").to_string()
        }
    }

    #[test]
    fn a_machine_is_linked_listed_inspected_and_unlinked() {
        let world = World::with_ssh();
        world.machine("box");
        std::fs::create_dir_all(world.state("board")).expect("state");
        std::fs::write(
            world.state("board").join("config.toml"),
            "# mine\n[agent.pi]\ncommand = [\"pi\"]\n",
        )
        .expect("config");
        assert_eq!(world.ok(&["env", "list"]), "no environments\n");

        let linked = world.json(&["env", "link", "DevBox", "--ssh", "box"]);
        assert_eq!(linked["name"], "devbox");
        let id = linked["id"].as_str().expect("id").to_string();
        let there = std::fs::read_to_string(world.state("box").join("machine-id")).expect("id");
        assert_eq!(id, there.trim());
        assert_eq!(
            std::fs::read_to_string(world.0.join("ssh-words")).expect("words"),
            "-T\n-o\nBatchMode=yes\n--\nbox\ntsk env serve --stdio\n"
        );

        // Both halves of the link: the board's store and settings, and the marker there.
        let board = world.load("board");
        assert_eq!(
            board.environments()[&EnvId::parse(&id).expect("id")].name,
            "devbox"
        );
        let config = world.config();
        assert!(config.starts_with("# mine\n[agent.pi]"), "{config}");
        for line in ["[env.devbox]", "ssh = \"box\"", &format!("id = \"{id}\"")] {
            assert!(config.contains(line), "{config}");
        }
        let own = std::fs::read_to_string(world.state("board").join("machine-id")).expect("own");
        let marker = world.primary("box").expect("marker");
        assert_eq!(marker["id"], own.trim());
        assert_eq!(marker["env"], "devbox");

        let listed = world.json(&["env", "list"]);
        assert_eq!(listed[0]["id"], id.as_str());
        assert_eq!(listed[0]["problem"], Value::Null);
        assert!(world.ok(&["env", "list"]).starts_with("devbox · box · "));
        let inspected = world.json(&["env", "inspect", "devbox"]);
        assert_eq!(inspected["primary"]["id"], own.trim());
        assert_eq!(inspected["protocol"], 1);

        // Again, over another address: the settings change and nothing else does.
        std::os::unix::fs::symlink(world.0.join("box"), world.0.join("box.lan")).expect("alias");
        world.ok(&["env", "link", "devbox", "--ssh", "box.lan"]);
        assert!(world.config().contains("ssh = \"box.lan\""));
        assert_eq!(world.load("board").environments().len(), 1);

        assert_eq!(
            world.ok(&["env", "unlink", "devbox"]),
            format!("unlinked devbox ({id})\n")
        );
        assert_eq!(
            world.config().trim_end(),
            "# mine\n[agent.pi]\ncommand = [\"pi\"]"
        );
        assert_eq!(world.primary("box"), None);
        assert!(world.load("board").environments().is_empty());
        world.refused(&["env", "inspect", "devbox"], "unknown-environment");
        world.refused(&["env", "unlink", "devbox"], "unknown-environment");
    }

    /// The remote shell splits the command line, so a wrong quote would show here.
    #[test]
    fn a_tsk_path_with_spaces_and_quotes_reaches_the_other_machine_as_one_word() {
        let world = World::with_ssh();
        world.machine("box");
        let odd = "it's; touch pwned $(touch pwned)";
        let bin = world.0.join("box/home").join(odd);
        std::fs::create_dir_all(&bin).expect("bin");
        std::os::unix::fs::symlink(TSK, bin.join("tsk")).expect("tsk");
        let tsk = format!("~/{odd}/tsk");
        world.ok(&["env", "link", "box", "--ssh", "box", "--tsk", &tsk]);
        world.ok(&["env", "inspect", "box"]);
        assert!(!world.0.join("box/home/pwned").exists());
    }

    #[test]
    fn a_link_that_cannot_be_right_refuses_and_leaves_no_trace() {
        let world = World::with_ssh();
        let link = |name: &str, ssh: &str| ["env", "link", name, "--ssh", ssh].map(String::from);
        let refused = |name: &str, ssh: &str, code: &str| {
            let args = link(name, ssh);
            world.refused(&args.each_ref().map(String::as_str), code)
        };
        let stderr = refused("gone", "nowhere", "unreachable");
        assert!(
            stderr.contains("Could not resolve hostname nowhere"),
            "{stderr}"
        );
        refused("self", "board", "same-machine");

        // A login script that prints would end up inside the messages.
        world.machine("loud");
        std::fs::create_dir_all(world.0.join("loud/home")).expect("home");
        std::fs::write(world.0.join("loud/home/.profile"), "echo Welcome\n").expect("profile");
        let stderr = refused("loud", "loud", "unreachable");
        assert!(stderr.contains("Welcome"), "{stderr}");

        world.machine("box");
        let missing = world.tsk(&["env", "link", "box", "--ssh", "box", "--tsk", "/no/tsk"]);
        assert_eq!(missing.status.code(), Some(1));
        assert!(text(&missing.stderr).contains("/no/tsk"));

        // Another board has it: neither side changes.
        let theirs = world.on("rival", &["env", "link", "server", "--ssh", "box"]);
        assert!(theirs.status.success(), "{}", text(&theirs.stderr));
        let marker = world.primary("box");
        let stderr = refused("box", "box", "remote-refused");
        assert!(stderr.contains("other-primary"), "{stderr}");
        assert_eq!(world.primary("box"), marker);

        assert_eq!(world.config(), "");
        assert!(world.load("board").environments().is_empty());
        assert_eq!(world.json(&["env", "list"]), json!([]));
    }

    #[test]
    fn one_name_is_one_machine_and_an_address_that_moved_is_noticed() {
        let world = World::with_ssh();
        world.link("box");
        world.machine("other");
        let stderr = world.refused(
            &["env", "link", "box", "--ssh", "other"],
            "machine-mismatch",
        );
        assert!(stderr.contains("unlink box first"), "{stderr}");
        world.refused(&["env", "link", "again", "--ssh", "box"], "already-linked");
        assert_eq!(world.primary("other"), None);

        // The same address now leads to another state directory, so to another machine id.
        std::fs::rename(world.0.join("box"), world.0.join("old")).expect("move");
        std::fs::rename(world.0.join("other"), world.0.join("box")).expect("swap");
        for args in [
            &["env", "inspect", "box"][..],
            &["env", "import", "box"],
            &["env", "sync", "box"],
        ] {
            let output = world.tsk(args);
            assert_eq!(output.status.code(), Some(1), "{args:?}");
            assert!(
                text(&output.stderr).contains("machine-mismatch: "),
                "{args:?}: {}",
                text(&output.stderr)
            );
        }
        assert_eq!(world.primary("box"), None, "nothing was written there");
    }

    #[test]
    fn unlinking_waits_for_dispatches_there_and_works_when_the_machine_is_gone() {
        let world = World::with_ssh();
        let id = world.link("box");
        world.change("board", |state| {
            let here = add(state, "here", TaskScope::Global);
            state
                .record_dispatch(here, dispatch(None))
                .expect("dispatch");
            let there = add(state, "there", TaskScope::Global);
            let record = dispatch(Some(id.clone()));
            state.record_dispatch(there, record).expect("dispatch");
            state.set_task_env(there, Some(id.clone())).expect("env");
        });
        let stderr = world.refused(&["env", "unlink", "box"], "live-dispatch");
        assert!(stderr.contains("T2 ") && !stderr.contains("T1"), "{stderr}");
        assert_eq!(world.load("board").environments().len(), 1);
        assert!(world.primary("box").is_some());

        std::fs::rename(world.0.join("box"), world.0.join("off")).expect("off");
        let output = world.tsk(&["env", "unlink", "box", "--force", "--json"]);
        assert_eq!(output.status.code(), Some(0));
        let receipt: Value = serde_json::from_slice(&output.stdout).expect("receipt");
        assert_eq!(receipt["left_dispatches"], json!([2]));
        assert!(text(&output.stderr).contains("warning: delete primary.json"));
        assert!(!world.config().contains("env.box"));

        // Its task still means that machine, and linking it again names it as before.
        let task = || world.json(&["list", "T2"])[0]["env"].clone();
        assert_eq!(task(), id.as_str());
        std::fs::rename(world.0.join("off"), world.0.join("box")).expect("on");
        assert_eq!(world.link("box"), id);
        assert_eq!(task(), "box");
    }

    #[test]
    fn projects_and_tasks_name_an_environment() {
        let world = World::with_ssh();
        world.machine("box");
        let origin = "git@example.com:sam/atlas.git";
        let atlas = world.repository("board", "atlas", origin);
        let cloned = world.repository("box", "atlas-clone", "https://t0ken@example.com/Sam/Atlas");
        let tools = world.repository("box", "tools", "https://example.com/sam/tools");
        std::fs::write(
            world.state("box").join("config.toml"),
            format!(
                "[serve]\nallowed_roots = [\"{}/box/code\"]\n",
                world.0.display()
            ),
        )
        .expect("config there");
        world.ok(&["add", "-t", "local", "-p", &atlas]);

        // A clone is only ever suggested.
        let linked = world.json(&["env", "link", "box", "--ssh", "box"]);
        assert_eq!(
            linked["suggestions"],
            json!([{"project": atlas, "path": cloned, "remote": "example.com/sam/atlas"}])
        );
        assert!(!linked.to_string().contains("t0ken"));
        assert_eq!(linked["projects"].as_array().expect("projects").len(), 2);
        assert_eq!(linked["projects"][0]["project"], Value::Null);
        assert_eq!(linked["projects"][0]["allowed"], true);

        fn link<'a>(project: &'a str, path: &'a str) -> [&'a str; 7] {
            ["project", "link", project, "--env", "box", "--path", path]
        }
        assert_eq!(
            world.ok(&link("atlas", &cloned)),
            format!("linked project atlas ({cloned} on box)\n")
        );
        world.ok(&link("atlas", &cloned));
        world.refused(&link("nope", &cloned), "unknown-project");
        world.refused(&link("atlas", "code/atlas"), "invalid-path");
        let inspected = world.json(&["env", "inspect", "box"]);
        assert_eq!(inspected["suggestions"], json!([]));
        assert_eq!(inspected["projects"][0]["project"], atlas.as_str());

        let add_project = ["project", "add", "Tools", "--env", "box", "--path", &tools];
        assert_eq!(
            world.ok(&add_project),
            format!("added project Tools ({tools} on box)\n")
        );
        world.ok(&add_project);
        let mut again = add_project;
        again[2] = "Other";
        world.refused(&again, "checkout-taken");
        again[4] = "nowhere";
        world.refused(&again, "unknown-environment");

        // T1 stays local, T2 is sent there, T3 follows its project.
        let added = world.json(&["add", "-t", "remote", "-p", "atlas", "--env", "box"]);
        assert_eq!(
            (&added["number"], &added["env"]),
            (&json!(2), &json!("box"))
        );
        let again = world.json(&["add", "-t", "remote", "-p", "atlas", "--env", "box"]);
        assert_eq!(again["outcome"], "existing");
        let there = world.json(&["add", "-t", "only there", "-p", "tools"]);
        assert_eq!(
            (&there["number"], &there["env"]),
            (&json!(3), &json!("box"))
        );
        world.refused(
            &["add", "-t", "x", "--desk", "--env", "nowhere"],
            "unknown-environment",
        );
        let base = ["add", "-t", "x", "-p", "Tools", "--base", "main"];
        assert!(world
            .refused(&base, "unknown-base")
            .contains("another machine"));

        let numbers = |args: &[&str]| -> Vec<u64> {
            let rows = world.json(&[&["list", "--all"], args].concat());
            let rows = rows.as_array().expect("rows").iter();
            let mut numbers: Vec<u64> = rows.map(|row| row["number"].as_u64().unwrap()).collect();
            numbers.sort_unstable();
            numbers
        };
        assert_eq!(numbers(&["--env", "box"]), [2, 3]);
        assert!(numbers(&["--env=box", "--status", "done"]).is_empty());
        world.refused(
            &["list", "--all", "--env", "nowhere"],
            "unknown-environment",
        );
        let rows = world.json(&["list", "--all", "--fields", "number,env"]);
        assert!(rows
            .as_array()
            .expect("rows")
            .contains(&json!({"number": 1})));
        assert!(world.ok(&["list", "--all"]).contains("remote env box"));
        assert!(world.ok(&["list", "T2"]).contains("  env box\n"));

        let edited = world.json(&["edit", "T2", "--clear-env"]);
        assert_eq!(edited["updated"], json!(["env"]));
        assert_eq!(edited["env"], Value::Null);
        assert_eq!(
            world.load("board").undo_len(),
            0,
            "an edit of one task is no undo step"
        );
        assert_eq!(numbers(&["--env", "box"]), [3]);
        world.ok(&["edit", "T1", "T2", "--env", "box"]);
        assert_eq!(numbers(&["--env", "box"]), [1, 2, 3]);
        world.refused(&["edit", "T1", "--env", "nowhere"], "unknown-environment");
        let mut board = world.load("board");
        board.undo().expect("one undo for the set");
        assert!(board.tasks().iter().all(|task| task.env.is_none()));
        assert_eq!(world.json(&["env", "list"])[0]["tasks"], 3);
    }

    #[test]
    fn an_import_renumbers_relinks_and_repeats_without_copies() {
        let world = World::with_ssh();
        world.machine("box");
        for title in ["own 1", "own 2", "own 3"] {
            world.ok(&["add", "-t", title, "--desk"]);
        }
        // There: T1 -> T3, T2 deleted, T3 -> T4 and done, T4 dispatched and still running.
        let ids = world.change("box", |state| {
            let ids: Vec<_> = (1..=4)
                .map(|n| add(state, &format!("there {n}"), project("/srv/api")))
                .collect();
            state.set_after(ids[2], &[4]).expect("after");
            state.set_after(ids[0], &[3]).expect("after");
            state.soft_delete(ids[1]).expect("delete");
            state.complete(ids[2]).expect("done");
            state
                .record_dispatch(ids[3], dispatch(None))
                .expect("dispatch");
            ids
        });
        let linked = world.ok(&["env", "link", "box", "--ssh", "box"]);
        assert!(
            linked.contains("3 tasks in its own store: tsk env import box"),
            "{linked}"
        );

        let before = std::fs::read(world.state("board").join("tsk.json")).expect("store");
        let stderr = world.refused(&["env", "import", "box"], "live-dispatch");
        assert!(stderr.contains("T4 on box"), "{stderr}");
        assert_eq!(
            std::fs::read(world.state("board").join("tsk.json")).expect("store"),
            before
        );

        world.change("box", |state| {
            state
                .record_dispatch_cleaned(ids[3], CleanupOutcome::Removed)
                .expect("cleaned")
        });
        let there = || std::fs::read(world.state("box").join("tsk.json")).expect("store there");
        let untouched = there();
        assert_eq!(
            world.ok(&["env", "import", "box"]),
            "T4 was T1: there 1\nT5 was T3: there 3\nT6 was T4: there 4\nimported 3 tasks from box\n"
        );
        assert_eq!(there(), untouched, "that store is only read");
        let task = |number: u32| world.json(&["list", &format!("T{number}")])[0].clone();
        assert_eq!(task(4)["after"], json!([{"task": 5, "done": true}]));
        assert_eq!(task(5)["after"], json!([{"task": 6, "done": false}]));
        assert_eq!(task(6)["before"], json!([5]));
        assert_eq!(task(1)["title"], "own 1");
        assert_eq!(task(6)["env"], "box");
        let board = world.load("board");
        let env = board.environment_named("box").expect("env").clone();
        assert_eq!(
            board.get(ids[3]).expect("task").scope,
            project(&format!("tsk-env://{env}/srv/api"))
        );
        assert_eq!(world.ok(&["add", "-t", "next", "--desk"]), "added next\n");
        assert_eq!(task(7)["title"], "next");

        // A repeat adds only what is new there, linked to what already came.
        world.change("box", |state| {
            let new = add(state, "there 5", TaskScope::Global);
            state.set_after(new, &[4]).expect("after");
        });
        let again = world.json(&["env", "import", "box"]);
        assert_eq!(again["skipped"], 3);
        assert_eq!(again["imported"][0]["from"], 5);
        assert_eq!(again["imported"][0]["number"], 8);
        assert_eq!(task(8)["after"], json!([{"task": 6, "done": false}]));
    }

    #[test]
    fn an_import_from_a_newer_tsk_refuses() {
        let world = World::with_ssh();
        world.link("box");
        // A tsk there that answers like ours but writes a later store format.
        let serve = r#"#!/bin/sh
printf '{"tsk_hello":{"protocol":{"min":1,"max":3},"tsk":"9.0.0","machine_id":"%s","methods":[]}}\n' "$(cat "$TSK_STATE_DIR/machine-id")"
read hello
read request
printf '%s\n' '{"id":1,"result":{"document":"{\"format_version\":999}"}}'
read end
"#;
        crate::stub::write_stub(&world.0.join("remote-bin/later"), serve, 0o755);
        let config = world
            .config()
            .replace("[env.box]\n", "[env.box]\ntsk = \"later\"\n");
        std::fs::write(world.state("board").join("config.toml"), config).expect("config");
        let stderr = world.refused(&["env", "import", "box"], "unsupported-format");
        assert!(stderr.contains("999"), "{stderr}");
    }

    #[test]
    fn a_sync_reaches_each_machine_on_its_own_and_restores_a_lost_marker() {
        let world = World::with_ssh();
        assert_eq!(world.ok(&["env", "sync"]), "no environments\n");
        world.link("one");
        world.link("two");
        std::fs::remove_file(world.state("one").join("primary.json")).expect("lose it");
        std::fs::rename(world.0.join("two"), world.0.join("off")).expect("off");
        let output = world.tsk(&["env", "sync"]);
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(text(&output.stdout), "one: nothing to sync\n");
        assert!(text(&output.stderr).starts_with("tsk env: unreachable: two: "));
        assert!(world.primary("one").is_some());
    }

    #[test]
    fn a_hub_holds_every_link_and_says_when_one_ends() {
        let world = World::with_ssh();
        world.refused(&["env", "hub"], "unknown-environment");
        world.link("box");
        // The server there says its process id, so the test can end it.
        std::fs::write(
            world.0.join("box/home/.profile"),
            "echo $$ >\"$HOME/pid\"\n",
        )
        .expect("profile");
        let mut hub = world
            .ready("board", &["env", "hub"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("hub");
        // Read on a thread, so a hub that says nothing fails the test instead of holding it.
        let (send, lines) = std::sync::mpsc::channel();
        let stdout = BufReader::new(hub.stdout.take().expect("stdout"));
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                let _ = send.send(line);
            }
        });
        assert_eq!(lines.recv_timeout(WAIT).expect("a line"), "connected box");
        assert_eq!(hub.try_wait().expect("running"), None);
        let pid = std::fs::read_to_string(world.0.join("box/home/pid")).expect("pid");
        let killed = Command::new("kill").arg(pid.trim()).status().expect("kill");
        assert!(killed.success());
        let lost = lines.recv_timeout(WAIT).expect("a line");
        assert!(lost.starts_with("lost box: "), "{lost}");
        assert_eq!(hub.wait().expect("end").code(), Some(1));
        let mut stderr = String::new();
        let mut pipe = hub.stderr.take().expect("stderr");
        pipe.read_to_string(&mut stderr).expect("stderr");
        assert_eq!(stderr, "tsk env: unreachable: every link ended\n");
    }

    /// The board's own files say nothing new until a machine is linked.
    #[test]
    fn a_board_without_environments_gets_no_machine_id_from_looking() {
        let world = World::with_ssh();
        world.ok(&["add", "-t", "local", "--desk"]);
        world.ok(&["env", "list"]);
        world.ok(&["env", "sync"]);
        world.refused(&["list", "--all", "--env", "box"], "unknown-environment");
        assert!(!world.state("board").join("machine-id").exists());
        assert!(world.json(&["list", "T1"])[0].get("env").is_none());
    }
}
