//! `tsk env` and everything that names an environment, end to end: the real binary on both
//! sides, each with a home and a state directory of its own. Only `ssh` is a stand-in, which
//! does what sshd does: hand the command line to a login shell on "the other machine".

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{json, Value};
use tsk_tui::domain::{DomainState, EnvId, ProvenanceOrigin, TaskScope};
use tsk_tui::environments::Primary;
use tsk_tui::store::TaskStore;
use tsk_tui::transport::{connect_command, CallError, ConnectError, Hello, RefuseAll};

pub(crate) const TSK: &str = env!("CARGO_BIN_EXE_tsk");
pub(crate) const WAIT: Duration = Duration::from_secs(30);

/// A temp directory holding every machine of one test.
pub(crate) struct World(pub(crate) PathBuf);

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
    pub(crate) fn state(&self, machine: &str) -> PathBuf {
        self.0.join(machine).join("state")
    }

    /// A bare environment for `machine`: nothing of the person running the tests reaches it.
    pub(crate) fn command(&self, machine: &str, program: &str) -> Command {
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
            // The other machine's tsk inherits it: a loaded runner is slow with git there too.
            .env(tsk_tui::git_base::STRETCH_DEADLINES_ENV, "1")
            .env("TSK_STATE_DIR", self.state(machine));
        command
    }

    pub(crate) fn change<T>(&self, machine: &str, change: impl FnOnce(&mut DomainState) -> T) -> T {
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

pub(crate) fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub(crate) fn add(state: &mut DomainState, title: &str, scope: TaskScope) -> uuid::Uuid {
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

    // A late end of one link leaves the marker of the next, under the same name or another.
    let link = |name: &str| {
        json!(Primary::new(
            board.machine_id.clone(),
            "mac".into(),
            name.into()
        ))
    };
    let mut current = link("box");
    assert_eq!(ask("mark-primary", current.clone()), Ok(Value::Null));
    for name in ["box", "server"] {
        let next = link(name);
        assert_eq!(ask("mark-primary", next.clone()), Ok(current.clone()));
        assert_eq!(ask("clear-primary", current), Ok(json!(false)), "{name}");
        assert_eq!(ask("primary", Value::Null), Ok(next.clone()));
        current = next;
    }
    assert_eq!(ask("clear-primary", current), Ok(json!(true)));
    assert_eq!(ask("primary", Value::Null), Ok(Value::Null));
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

/// Whoever logs in to a linked machine finds no board there: it is on yet another one.
#[test]
fn a_machine_that_works_for_a_board_serves_none_of_its_own() {
    let world = World::new();
    let state = world.state("box");
    std::fs::create_dir_all(&state).expect("state");
    let mut command = world.command("box", TSK);
    command.args(["env", "serve", "--stdio"]);
    let id = |id: &str| EnvId::parse(id).expect("id");
    let hello = Hello::new(id("laptop-11111111"), &[]);
    let connection = connect_command(&mut command, &hello, None, RefuseAll, WAIT).expect("connect");
    // Linked while the connection is open.
    let primary = Primary::new(id("mac-22222222"), "mac".into(), "box".into());
    let marked = tsk_tui::environments::set_primary(&state, &primary);
    assert!(marked.expect("mark").is_ok());
    let mut made = DomainState::new();
    add(&mut made, "a second board", TaskScope::Global);
    let changes = json!(made.changes());
    for (method, params) in [
        ("board-load", json!({})),
        ("board-save", json!({ "changes": changes })),
    ] {
        match connection.call(method, params, WAIT) {
            Err(CallError::Refused(refusal)) => {
                assert_eq!(refusal.code, "other-primary", "{method}");
                assert!(refusal.message.contains("mac"), "{}", refusal.message);
            }
            other => panic!("{method}: {other:?}"),
        }
        assert!(!state.join("tsk.json").exists(), "{method}");
    }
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
pub(crate) mod over_ssh {
    use std::io::{BufRead, BufReader, Read};
    use std::path::Path;
    use std::process::{Child, Output, Stdio};
    use std::time::{Instant, SystemTime};

    use tsk_tui::agents::EnvironmentSettings;
    use tsk_tui::domain::{AgentHost, CleanupOutcome, Dispatch, HumanStatus};
    use tsk_tui::environments::{
        read_primary, remove_environment, set_environment, set_primary, with_link_lock,
    };

    use super::*;

    fn project(path: &str) -> TaskScope {
        TaskScope::Project { path: path.into() }
    }

    pub(crate) fn dispatch(env: Option<EnvId>) -> Dispatch {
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

    /// The hello of a scripted tsk that says it is the machine it runs on.
    const SCRIPTED_HELLO: &str = r#"#!/bin/sh
printf '{"tsk_hello":{"protocol":{"min":1,"max":3},"tsk":"9.0.0","machine_id":"%s","methods":[]}}\n' "$(cat "$TSK_STATE_DIR/machine-id")"
read -r hello
"#;

    /// Wait for `path`, which another process writes.
    pub(crate) fn appears(path: &Path) {
        let asked = Instant::now();
        while !path.exists() {
            assert!(asked.elapsed() < WAIT, "{} never came", path.display());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The `git` on this process's `PATH`, wherever a package manager put it.
    pub(crate) fn git() -> PathBuf {
        let path = std::env::var_os("PATH").expect("PATH");
        std::env::split_paths(&path)
            .map(|directory| directory.join("git"))
            .find(|git| git.is_file())
            .expect("git is on PATH")
    }

    impl World {
        /// A world whose `ssh <machine>` reaches a directory of that name, when it exists. `tsk`
        /// there is on the login `PATH`.
        pub(crate) fn with_ssh() -> Self {
            let world = Self::new();
            let (bin, remote_bin) = (world.0.join("bin"), world.0.join("remote-bin"));
            std::fs::create_dir_all(&bin).expect("bin");
            std::fs::create_dir_all(&remote_bin).expect("remote bin");
            std::os::unix::fs::symlink(TSK, remote_bin.join("tsk")).expect("tsk there");
            let git = format!("#!/bin/sh\nexec '{}' \"$@\"\n", git().display());
            for bin in [&bin, &remote_bin] {
                crate::stub::write_stub(&bin.join("git"), &git, 0o755);
            }
            let script = format!(
                r#"#!/bin/sh
root='{root}'
for word in "$@"; do printf '%s\n' "$word"; done >"$root/ssh-words"
while [ "$1" != -- ]; do shift; done
machine=$2
shift 2
if [ ! -d "$root/$machine" ] || [ -e "$root/$machine-is-off" ]; then
  echo "ssh: Could not resolve hostname $machine" >&2
  exit 255
fi
export HOME="$root/$machine/home" TSK_STATE_DIR="$root/$machine/state"
export PATH="$root/remote-bin:/usr/bin:/bin"
mkdir -p "$HOME"
cd "$HOME"
if [ -f .profile ]; then . ./.profile; fi
if [ ! -e "$root/$machine/pipes" ]; then exec /bin/sh -c "exec $*"; fi
# A test may cut the link with both ends alive: it ends the two processes named in `pipes`.
line="$root/$machine/line-$$"
mkfifo "$line-in" "$line-out"
exec 3<&0
{{ /bin/sh -c "exec $*"; echo >"$line-over"; }} <"$line-in" >"$line-out" 2>/dev/null 3<&- &
cat <&3 >"$line-in" 2>/dev/null &
echo $! $$ >"$root/$machine/pipes"
exec cat <"$line-out" 3<&-
"#,
                root = world.0.display()
            );
            crate::stub::write_stub(&bin.join("ssh"), script, 0o755);
            world
        }

        pub(crate) fn load(&self, machine: &str) -> DomainState {
            TaskStore::new(self.state(machine)).load().expect("load")
        }

        fn machine(&self, name: &str) {
            std::fs::create_dir_all(self.state(name)).expect("machine");
        }

        pub(crate) fn tsk(&self, args: &[&str]) -> Output {
            self.on("board", args)
        }

        pub(crate) fn on(&self, machine: &str, args: &[&str]) -> Output {
            self.ready(machine, args).output().expect("run tsk")
        }

        pub(crate) fn ready(&self, machine: &str, args: &[&str]) -> Command {
            let path = format!("{}:/usr/bin:/bin", self.0.join("bin").display());
            let mut command = self.command(machine, TSK);
            command.args(args).env("PATH", path);
            command
        }

        /// Run on the board, which must succeed, and give back stdout.
        pub(crate) fn ok(&self, args: &[&str]) -> String {
            let output = self.tsk(args);
            assert_eq!(
                output.status.code(),
                Some(0),
                "{args:?}: {}",
                text(&output.stderr)
            );
            text(&output.stdout)
        }

        pub(crate) fn json(&self, args: &[&str]) -> Value {
            let args = [args, &["--json"]].concat();
            serde_json::from_str(&self.ok(&args)).expect("one JSON value")
        }

        /// Run on the board, which must refuse with `code`, and give back stderr.
        pub(crate) fn refused(&self, args: &[&str], code: &str) -> String {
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

        /// Start on the board, without waiting for the end.
        pub(crate) fn start(&self, args: &[&str]) -> Child {
            self.start_on("board", args)
        }

        pub(crate) fn start_on(&self, machine: &str, args: &[&str]) -> Child {
            self.ready(machine, args)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("start tsk")
        }

        /// What a login on `machine` runs before anything else.
        pub(crate) fn on_login(&self, machine: &str, script: &str) {
            let home = self.0.join(machine).join("home");
            std::fs::create_dir_all(&home).expect("home");
            std::fs::write(home.join(".profile"), script).expect("profile");
        }

        /// The program `name` on every other machine's `PATH`.
        pub(crate) fn remote_program(&self, name: &str, script: &str) {
            crate::stub::write_stub(&self.0.join("remote-bin").join(name), script, 0o755);
        }

        pub(crate) fn configure(&self, machine: &str, config: &str) {
            std::fs::create_dir_all(self.state(machine)).expect("state");
            std::fs::write(self.state(machine).join("config.toml"), config).expect("config");
        }

        /// Run `args`, which connects to `machine`, while another process changes the links with
        /// `change`: only once that one is done may the command go on from its connection.
        fn overtaken(&self, args: &[&str], machine: &str, change: impl FnOnce()) -> Output {
            self.on_login(machine, "echo >\"$HOME/reached\"\n");
            let running = with_link_lock(&self.state("board"), || {
                let mut running = self.start(args);
                appears(&self.0.join(machine).join("home/reached"));
                std::thread::sleep(Duration::from_millis(300));
                assert_eq!(running.try_wait().expect("running"), None, "{args:?} waits");
                change();
                running
            });
            running.expect("lock").wait_with_output().expect("end")
        }

        pub(crate) fn link(&self, name: &str) -> EnvId {
            self.machine(name);
            let linked = self.json(&["env", "link", name, "--ssh", name]);
            EnvId::parse(linked["id"].as_str().expect("id")).expect("id")
        }

        pub(crate) fn config(&self) -> String {
            std::fs::read_to_string(self.state("board").join("config.toml")).unwrap_or_default()
        }

        pub(crate) fn primary(&self, machine: &str) -> Option<Value> {
            let marker = std::fs::read(self.state(machine).join("primary.json")).ok()?;
            Some(serde_json::from_slice(&marker).expect("marker"))
        }

        /// A git repository on `machine` with this origin.
        pub(crate) fn repository(&self, machine: &str, name: &str, origin: &str) -> String {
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
        // The one on the PATH there would answer the same, so there is none.
        std::fs::remove_file(world.0.join("remote-bin/tsk")).expect("only the odd one");
        world.ok(&["env", "link", "box", "--ssh", "box", "--tsk", &tsk]);
        world.ok(&["env", "inspect", "box"]);
        assert!(!world.0.join("box/home/pwned").exists());
    }

    #[test]
    fn the_only_host_there_is_chosen_and_a_missing_one_is_only_warned_about() {
        let world = World::with_ssh();
        world.machine("box");
        world.remote_program("rex", "#!/bin/sh\n");
        let link = ["env", "link", "box", "--ssh", "box", "--json"];
        let output = world.tsk(&link);
        let linked: Value = serde_json::from_slice(&output.stdout).expect("receipt");
        assert_eq!(
            (&linked["host"], text(&output.stderr)),
            (&json!("rex"), String::new())
        );
        assert!(world.config().contains("host = \"rex\"\n"));

        let output = world.tsk(&[&link[..], &["--host", "herdr"]].concat());
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(
            text(&output.stderr),
            "tsk env: warning: herdr was not found on the PATH ssh gets there\n"
        );
        assert!(world.config().contains("host = \"herdr\"\n"));
        assert_eq!(world.json(&["env", "list"])[0]["host"], "herdr");
    }

    /// `[env.<name>]` was written by hand, and says something the link must not overrule.
    #[test]
    fn a_table_in_the_config_that_does_not_fit_refuses_before_anything_is_written() {
        let world = World::with_ssh();
        world.machine("box");
        let link = ["env", "link", "box", "--ssh", "box"];

        let broken = "[env.box]\nssh = \"box\"\nport = 2222\n";
        world.configure("board", broken);
        let output = world.tsk(&link);
        assert_eq!(output.status.code(), Some(2));
        assert!(
            text(&output.stderr).contains("port"),
            "{}",
            text(&output.stderr)
        );
        assert!(
            !world.0.join("ssh-words").exists(),
            "nothing was asked there"
        );
        assert_eq!(world.config(), broken);

        let pinned = "[env.box]\nid = \"other-22222222\"\n";
        world.configure("board", pinned);
        let stderr = world.refused(&link, "machine-mismatch");
        assert!(stderr.contains("other-22222222"), "{stderr}");
        assert_eq!(world.config(), pinned);
        assert_eq!(world.primary("box"), None);
        assert!(world.load("board").environments().is_empty());
    }

    /// The board's store breaks right after the other machine was asked for its marker.
    #[test]
    fn a_link_that_cannot_be_saved_leaves_both_machines_as_they_were() {
        let world = World::with_ssh();
        world.machine("box");
        world.ok(&["add", "-t", "own", "--desk"]);
        let store = world.state("board").join("tsk.json");
        world.remote_program(
            "breaking",
            &format!(
                r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in *'"mark-primary"'*) echo broken >'{}' ;; esac
  printf '%s\n' "$line"
done | tsk "$@"
"#,
                store.display()
            ),
        );
        let breaks = |args: &[&str]| {
            let (config, marker) = (world.config(), world.primary("box"));
            let whole = std::fs::read(&store).expect("store");
            let args = [&["env", "link", "box", "--tsk", "breaking"], args].concat();
            let output = world.tsk(&args);
            assert_eq!(output.status.code(), Some(3), "{}", text(&output.stderr));
            assert_eq!(std::fs::read(&store).expect("store"), b"broken\n");
            std::fs::write(&store, whole).expect("repair");
            assert_eq!(world.config(), config);
            assert_eq!(world.primary("box"), marker);
        };
        breaks(&["--ssh", "box"]);
        assert!(world.load("board").environments().is_empty());
        assert_eq!(world.primary("box"), None);

        let id = world.link("box");
        std::os::unix::fs::symlink(world.0.join("box"), world.0.join("box.lan")).expect("alias");
        breaks(&["--ssh", "box.lan", "--host", "rex"]);
        assert!(world.load("board").environments().contains_key(&id));
        assert!(world.primary("box").is_some());
        world.ok(&["env", "inspect", "box"]);
    }

    /// Two links under one name at once: the later one sees what the first one wrote.
    #[test]
    fn a_link_that_was_overtaken_leaves_the_winners_link_alone() {
        let world = World::with_ssh();
        world.machine("late");
        let winner = EnvId::parse("winner-22222222").expect("id");
        let settings = EnvironmentSettings {
            ssh: Some("winner".into()),
            id: Some(winner.clone()),
            ..EnvironmentSettings::default()
        };
        let link = ["env", "link", "box", "--ssh", "late"];
        let output = world.overtaken(&link, "late", || {
            set_environment(&world.state("board"), "box", &settings).expect("settings");
            world.change("board", |state| {
                state.register_environment(&winner, "box").expect("linked")
            });
        });
        assert_eq!(output.status.code(), Some(1));
        let stderr = text(&output.stderr);
        assert!(stderr.contains("machine-mismatch: "), "{stderr}");
        let config = world.config();
        assert!(config.contains("ssh = \"winner\""), "{config}");
        assert!(config.contains("id = \"winner-22222222\""), "{config}");
        assert_eq!(world.primary("late"), None);
        assert_eq!(world.load("board").environments().len(), 1);
    }

    /// The machine was unlinked and linked again, under another name, while a first unlink was
    /// still on its way.
    #[test]
    fn an_unlink_that_was_overtaken_leaves_the_later_link_alone() {
        let world = World::with_ssh();
        let id = world.link("box");
        let own = EnvId::parse(
            world.primary("box").expect("marker")["id"]
                .as_str()
                .expect("id"),
        );
        let later = Primary::new(own.expect("id"), "mac".into(), "server".into());
        let settings = EnvironmentSettings {
            ssh: Some("box".into()),
            id: Some(id.clone()),
            ..EnvironmentSettings::default()
        };
        let output = world.overtaken(&["env", "unlink", "box"], "box", || {
            let board = world.state("board");
            assert_eq!(world.load("board").environments()[&id].name, "box");
            world.change("board", |state| {
                state.unregister_environment(&id);
                state.register_environment(&id, "server").expect("linked");
            });
            remove_environment(&board, "box").expect("unlinked");
            set_environment(&board, "server", &settings).expect("settings");
            set_primary(&world.state("box"), &later)
                .expect("write")
                .expect("ours");
        });
        assert_eq!(output.status.code(), Some(1));
        let stderr = text(&output.stderr);
        assert!(stderr.contains("unknown-environment: "), "{stderr}");
        assert_eq!(
            read_primary(&world.state("box")).expect("marker"),
            Some(later)
        );
        world.ok(&["env", "inspect", "server"]);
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
            // Where a worktree is says its record, not where the task would run next.
            state
                .set_env_on_create(here, Some(id.clone()))
                .expect("env");
            state
                .record_dispatch(here, dispatch(None))
                .expect("dispatch");
            let there = add(state, "there", TaskScope::Global);
            let record = dispatch(Some(id.clone()));
            state.record_dispatch(there, record).expect("dispatch");
            let waiting = add(state, "waiting", TaskScope::Global);
            state
                .set_env_on_create(waiting, Some(id.clone()))
                .expect("env");
        });
        let stderr = world.refused(&["env", "unlink", "box"], "live-dispatch");
        assert!(
            stderr.contains("T2 ") && !stderr.contains("T1") && !stderr.contains("T3"),
            "{stderr}"
        );
        assert_eq!(world.load("board").environments().len(), 1);
        assert!(world.primary("box").is_some());

        std::fs::rename(world.0.join("box"), world.0.join("off")).expect("off");
        let output = world.tsk(&["env", "unlink", "box", "--force", "--json"]);
        assert_eq!(output.status.code(), Some(0));
        let receipt: Value = serde_json::from_slice(&output.stdout).expect("receipt");
        assert_eq!(receipt["left_dispatches"], json!([2]));
        assert!(text(&output.stderr).contains("warning: delete primary.json"));
        assert!(!world.config().contains("env.box"));

        // Unlinked tasks still mean that machine (T2 by live dispatch, T3 by task.env), while T1
        // reports local while its local dispatch is active; relinking names it as before.
        let task_env = |n: &str| world.json(&["list", n])[0]["env"].clone();
        assert_eq!(task_env("T1"), Value::Null);
        assert_eq!(task_env("T2"), id.as_str());
        assert_eq!(task_env("T3"), id.as_str());
        std::fs::rename(world.0.join("off"), world.0.join("box")).expect("on");
        assert_eq!(world.link("box"), id);
        assert_eq!(task_env("T2"), "box");
        assert_eq!(task_env("T3"), "box");
        world.change("board", |state| {
            let t1 = state.task_by_number(1).expect("T1").id;
            state
                .record_dispatch_cleaned(t1, tsk_tui::domain::CleanupOutcome::Removed)
                .expect("cleaned");
        });
        assert_eq!(task_env("T1"), "box");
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
            .contains("unknown base branch main"));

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

    /// Where a task runs stays with its dispatch until that is cleaned up. A set is refused whole.
    #[test]
    fn a_dispatched_task_keeps_its_environment_until_it_is_cleaned_up() {
        let world = World::with_ssh();
        world.link("box");
        world.change("board", |state| {
            let busy = add(state, "busy", TaskScope::Global);
            state
                .record_dispatch(busy, dispatch(None))
                .expect("dispatch");
            add(state, "free", TaskScope::Global);
        });
        let envs = || -> Vec<bool> {
            let board = world.load("board");
            board
                .tasks()
                .iter()
                .map(|task| task.env.is_some())
                .collect()
        };
        for args in [
            &["edit", "T1", "--env", "box"][..],
            &["edit", "T2", "T1", "--env", "box"],
        ] {
            let stderr = world.refused(args, "active-dispatch");
            assert!(
                stderr.contains("T1: clean up the active dispatch"),
                "{stderr}"
            );
            assert_eq!(envs(), [false, false], "{args:?} changed nothing");
        }

        world.change("board", |state| {
            let busy = state.tasks()[0].id;
            state
                .record_dispatch_cleaned(busy, tsk_tui::domain::CleanupOutcome::Removed)
                .expect("cleaned");
        });
        world.ok(&["edit", "T2", "T1", "--env", "box"]);
        assert_eq!(envs(), [true, true]);
        world.ok(&["edit", "T1", "--clear-env"]);
        assert_eq!(envs(), [false, true]);
    }

    /// A link inside an allowed root is no way out of it.
    #[test]
    fn a_directory_behind_a_link_out_of_the_allowed_roots_is_not_allowed() {
        let world = World::with_ssh();
        world.machine("box");
        let origin = "https://example.com/sam/x";
        let secret = world.repository("box", "../elsewhere/secret", origin);
        world.repository("box", "../elsewhere/unknown", origin);
        let code = world.0.join("box/code");
        let link = |to: &Path, name: &str| {
            std::os::unix::fs::symlink(to, code.join(name)).expect("link");
        };
        link(Path::new(&secret), "alias");
        link(&world.0.join("box/elsewhere"), "way");
        world.configure(
            "box",
            &format!("[serve]\nallowed_roots = [\"{}\"]\n", code.display()),
        );
        let alias = code.join("alias").to_str().expect("utf-8").to_string();
        world.change("box", |state| add(state, "there", project(&alias)));
        world.link("box");
        let inspected = world.json(&["env", "inspect", "box"]);
        assert_eq!(
            inspected["projects"],
            json!([{
                "path": alias,
                "remotes": ["example.com/sam/x"],
                "tasks": 1,
                "allowed": false,
                "project": null,
            }])
        );
    }

    /// Where a task runs is part of what it is: a repeated add finds the one it added.
    #[test]
    fn one_title_here_and_there_is_two_tasks() {
        let world = World::with_ssh();
        world.link("box");
        let atlas = world.repository("board", "atlas", "https://example.com/sam/atlas");
        let here = ["add", "-t", "Fix it", "-p", &atlas];
        let there = [&here[..], &["--env", "box"]].concat();
        for outcome in ["created", "existing"] {
            for (args, number, env) in [(&here[..], 1, Value::Null), (&there, 2, json!("box"))] {
                let added = world.json(args);
                assert_eq!(added["outcome"], outcome, "{args:?}");
                assert_eq!((&added["number"], &added["env"]), (&json!(number), &env));
            }
        }
    }

    #[test]
    fn tasks_that_follow_their_project_are_listed_by_the_id_of_an_unlinked_machine() {
        let world = World::with_ssh();
        let id = world.link("box");
        let project = [
            "project",
            "add",
            "Tools",
            "--env",
            "box",
            "--path",
            "/srv/tools",
        ];
        world.ok(&project);
        world.ok(&["add", "-t", "there", "-p", "Tools"]);
        world.ok(&["add", "-t", "here", "--desk"]);
        world.ok(&["env", "unlink", "box"]);
        assert!(world
            .load("board")
            .tasks()
            .iter()
            .all(|task| task.env.is_none()));
        let rows = world.json(&["list", "--all", "--env", id.as_str()]);
        assert_eq!(rows.as_array().expect("rows").len(), 1, "{rows}");
        assert_eq!(rows[0]["title"], "there");
    }

    /// A machine that cannot launch says why, and this one never does it instead.
    #[test]
    fn an_agents_task_on_a_machine_that_cannot_launch_starts_nowhere() {
        let world = World::with_ssh();
        world.configure("board", "[agent.pi]\ncommand = [\"pi\"]\n");
        world.link("box");
        let calls = world.0.join("herdr-calls");
        let herdr = format!("#!/bin/sh\necho \"$@\" >>'{}'\nexit 1\n", calls.display());
        crate::stub::write_stub(&world.0.join("bin/herdr"), herdr, 0o755);
        let atlas = world.repository("board", "atlas", "https://example.com/sam/atlas");
        let tools = world.repository("box", "tools", "https://example.com/sam/tools");
        let add = |project: &[&str], title: &str| {
            world.ok(&[&["add", "-t", title, "--assignee", "pi", "-p"], project].concat());
        };
        world.ok(&["project", "add", "Tools", "--env", "box", "--path", &tools]);
        add(&[&atlas, "--env", "box"], "sent");
        add(&["Tools"], "follows");
        let refused = |code: &str, reason: &str| {
            let task = if code == "other-environment" {
                "T1"
            } else {
                "T2"
            };
            for args in [&["status", task, "started"][..], &["dispatch", task]] {
                let mut command = world.ready("board", args);
                let output = command
                    .env("HERDR_ENV", "1")
                    .env("HERDR_WORKSPACE_ID", "w1")
                    .output()
                    .expect("run tsk");
                let stderr = text(&output.stderr);
                assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
                assert!(
                    stderr.contains(&format!(": {code}: ")),
                    "{args:?}: {stderr}"
                );
                assert!(stderr.contains(reason), "{args:?}: {stderr}");
            }
        };
        refused("other-environment", "its project has no checkout");
        refused("not-allowed", "allowed_roots");
        let roots = world.0.join("box/code");
        let serve = format!("[serve]\nallowed_roots = [\"{}\"]\n", roots.display());
        world.configure("box", &serve);
        refused("no-host", "neither Herdr nor Rex");
        world.remote_program("herdr", "#!/bin/sh\nexit 1\n");
        refused("unknown-agent", "config.toml there has no [agent.pi]");
        std::fs::rename(world.0.join("box"), world.0.join("off")).expect("off");
        refused("unreachable", "Could not resolve hostname box");
        assert!(!calls.exists(), "the Herdr here was asked for nothing");
        let board = world.load("board");
        let open = |task: &tsk_tui::domain::Task| {
            task.status == HumanStatus::Open && task.dispatch.is_none()
        };
        assert!(board.tasks().iter().all(|task| open(task)));

        // The same task without its machine is this one's: its base is a branch here, and the
        // Herdr here is asked for its worktree.
        let git = |args: &[&str]| {
            let who = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
            let mut git = world.command("board", "git");
            let git = git.args(["-C", &atlas]).args(who).args(args);
            let output = git.output().expect("git");
            assert!(output.status.success(), "{}", text(&output.stderr));
            text(&output.stdout).trim().to_string()
        };
        git(&["checkout", "--quiet", "-b", "main"]);
        git(&["commit", "--quiet", "--allow-empty", "-m", "first"]);
        world.ok(&["edit", "T1", "--clear-env", "--base", "main"]);
        let mut start = world.ready("board", &["status", "T1", "started"]);
        start.env("HERDR_ENV", "1").env("HERDR_WORKSPACE_ID", "w1");
        start.output().expect("run tsk");
        let calls = std::fs::read_to_string(&calls).expect("the Herdr here was asked");
        let create = calls
            .lines()
            .find(|call| call.starts_with("worktree create"));
        let create = create.unwrap_or_else(|| panic!("no worktree: {calls}"));
        assert!(create.contains(&format!("--cwd {atlas} ")), "{create}");
        let base = format!("--base {} ", git(&["rev-parse", "main"]));
        assert!(create.contains(&base), "{create}");
    }

    /// Nobody is there to ask, so nothing launches by itself on whichever machine comes first.
    #[test]
    fn an_agents_task_that_may_run_on_two_machines_starts_on_neither() {
        let world = World::with_ssh();
        world.configure("board", "[agent.pi]\ncommand = [\"pi\"]\n");
        let box_id = world.link("box");
        world.change("board", |state| {
            let gpu = EnvId::parse("gpu-2").expect("id");
            state.register_environment(&gpu, "gpu").expect("env");
            let key = "tsk-env://gpu-2/mnt/train";
            for title in ["asked", "released"] {
                let id = add(state, title, project(key));
                let pi = tsk_tui::domain::Assignee::agent("pi");
                state.assign(id, Some(pi)).expect("assign");
            }
            let checkout = state.register_checkout(key, &box_id, "/srv/train");
            checkout.expect("checkout");
        });
        world.ok(&["add", "-t", "first", "--desk"]);
        world.ok(&["edit", "T2", "--after", "T3"]);
        world.ok(&["status", "T2", "ready"]);
        let herdr = |args: &[&str]| {
            let mut command = world.ready("board", args);
            command
                .env("HERDR_ENV", "1")
                .env("HERDR_WORKSPACE_ID", "w1");
            command.output().expect("run tsk")
        };
        let reason = "runs on box or gpu; tsk edit T1 --env <name> chooses";
        for args in [&["dispatch", "T1"][..], &["status", "T1", "started"]] {
            let output = herdr(args);
            let stderr = text(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
            assert!(stderr.contains(": ambiguous-environment: "), "{stderr}");
            assert!(stderr.contains(reason), "{stderr}");
        }
        // The done stands, and what it released waits for somebody to choose.
        let output = herdr(&["status", "T3", "done"]);
        assert!(output.status.success(), "{}", text(&output.stderr));
        let said = text(&output.stdout) + &text(&output.stderr);
        assert!(said.contains("whether T2 runs on box or gpu"), "{said}");
        let board = world.load("board");
        let status = |number| {
            let task = board.task_by_number(number).expect("task");
            assert!(task.dispatch.is_none());
            task.status
        };
        let expected = [HumanStatus::Open, HumanStatus::Ready, HumanStatus::Done];
        assert_eq!([1, 2, 3].map(status), expected);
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

        // Deleted here for good, and a new one there still waits on it.
        world.change("board", |state| state.soft_delete(ids[3]).expect("delete"));
        std::thread::sleep(Duration::from_millis(20));
        world.change("board", |state| {
            let other = state.tasks()[0].id;
            state.complete(other).expect("a later action");
        });
        let trash = TaskStore::new(world.state("board"))
            .load_trash()
            .expect("trash");
        assert_eq!(
            trash.iter().map(|line| line.task.id).collect::<Vec<_>>(),
            [ids[3]]
        );
        assert!(world.load("board").get(ids[3]).is_none());
        world.change("box", |state| {
            let new = add(state, "there 6", TaskScope::Global);
            state.set_after(new, &[1, 4]).expect("after");
        });
        let again = world.json(&["env", "import", "box"]);
        assert_eq!(again["skipped"], 4);
        assert_eq!(again["imported"].as_array().expect("tasks").len(), 1);
        assert_eq!(again["imported"][0]["from"], 6);
        assert_eq!(task(9)["after"], json!([{"task": 4, "done": false}]));
        assert!(
            world.load("board").get(ids[3]).is_none(),
            "it stays in trash"
        );
    }

    /// That machine may know this board as another machine of its own.
    #[test]
    fn a_project_an_import_calls_ours_is_a_local_one() {
        let world = World::with_ssh();
        world.link("box");
        let marker = world.primary("box").expect("marker");
        let ours = format!("tsk-env://{}/work/site", marker["id"].as_str().expect("id"));
        let id = world.change("box", |state| add(state, "back home", project(&ours)));
        world.ok(&["env", "import", "box"]);
        let board = world.load("board");
        let task = board.get(id).expect("imported");
        assert_eq!(task.scope, project("/work/site"));
        assert_eq!(board.env_of(task), None);
        assert!(world.json(&["list", "T1"])[0].get("env").is_none());
    }

    #[test]
    fn an_import_from_a_newer_tsk_refuses() {
        let world = World::with_ssh();
        world.link("box");
        // A tsk there that answers like ours but writes a later store format.
        let serve = r#"read -r request
printf '%s\n' '{"id":1,"result":{"document":"{\"format_version\":999}"}}'
read -r end
"#;
        world.remote_program("later", &format!("{SCRIPTED_HELLO}{serve}"));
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

    /// Changes that wait there are asked for from where this board stopped, and never passed
    /// over in silence.
    #[test]
    fn a_sync_refuses_changes_it_cannot_apply() {
        let world = World::with_ssh();
        world.link("box");
        world.link("plain");
        let serve = r#"n=0
while read -r line; do
  n=$((n + 1))
  printf '%s\n' "$line" >>"$HOME/asked"
  case "$line" in
    *'"outbox"'*) result='{"entries":[{"seq":8},{"seq":9}]}' ;;
    *) result=null ;;
  esac
  printf '{"id":%s,"result":%s}\n' "$n" "$result"
done
"#;
        world.remote_program("later", &format!("{SCRIPTED_HELLO}{serve}"));
        let config = world
            .config()
            .replace("[env.box]\n", "[env.box]\ntsk = \"later\"\n");
        world.configure("board", &config);
        let store = world.state("board").join("tsk.json");
        let mut document: Value =
            serde_json::from_slice(&std::fs::read(&store).expect("store")).expect("json");
        let environments = document["environments"].as_object_mut().expect("map");
        let record = environments
            .values_mut()
            .find(|record| record["name"] == "box");
        record.expect("box")["applied_seq"] = json!(7);
        std::fs::write(&store, document.to_string()).expect("store");

        let output = world.tsk(&["env", "sync"]);
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(text(&output.stdout), "plain: nothing to sync\n");
        let stderr = text(&output.stderr);
        assert!(
            stderr.starts_with("tsk env: unsupported-outbox: box has 2 changes"),
            "{stderr}"
        );
        let asked = std::fs::read_to_string(world.0.join("box/home/asked")).expect("asked");
        let outbox: Value =
            serde_json::from_str(asked.lines().last().expect("a request")).expect("json");
        assert_eq!(outbox["method"], "outbox");
        assert_eq!(outbox["params"], json!({"after": 7}));
    }

    #[test]
    fn a_sync_never_takes_back_a_machine_unlinked_meanwhile() {
        let world = World::with_ssh();
        world.link("one");
        world.link("two");
        world.on_login(
            "one",
            "echo >\"$HOME/reached\"\nwhile [ ! -f \"$HOME/go\" ]; do sleep 0.02; done\n",
        );
        let sync = world.start(&["env", "sync"]);
        appears(&world.0.join("one/home/reached"));
        world.ok(&["env", "unlink", "two"]);
        assert_eq!(world.primary("two"), None);
        std::fs::write(world.0.join("one/home/go"), "").expect("go on");
        let output = sync.wait_with_output().expect("sync");
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(text(&output.stdout), "one: nothing to sync\n");
        assert_eq!(
            text(&output.stderr),
            "tsk env: unknown-environment: two was unlinked meanwhile\n"
        );
        assert_eq!(world.primary("two"), None);
    }

    /// Through every way a link comes and goes while `verb` runs, to the signal that ends it.
    fn holds_every_link(verb: &str, signal: &str) {
        let world = World::with_ssh();
        world.refused(&["env", verb], "unknown-environment");
        // The server there says its process id, so the test can end it.
        let link = |name: &str| {
            world.link(name);
            world.on_login(name, "echo $$ >\"$HOME/pid\"\n");
        };
        let server = |name: &str| {
            let pid = std::fs::read_to_string(world.0.join(name).join("home/pid"));
            pid.expect("pid").trim().to_string()
        };
        let kill = |signal: &str, pid: &str| {
            let status = Command::new("/bin/kill")
                .args([signal, pid])
                .stderr(Stdio::null())
                .status();
            status.expect("kill").success()
        };
        link("one");
        link("two");
        let mut hub = world.start(&["env", verb]);
        // Read on a thread, so a hub that says nothing fails the test instead of holding it.
        let (send, lines) = std::sync::mpsc::channel();
        let stdout = BufReader::new(hub.stdout.take().expect("stdout"));
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                let _ = send.send(line);
            }
        });
        let line = || lines.recv_timeout(WAIT).expect("a line");
        let mut connected = [(); 2].map(|()| line());
        connected.sort();
        assert_eq!(connected, ["connected one", "connected two"]);
        world.refused(&["env", "hub"], "already-running");
        world.refused(&["env", "bridge"], "already-running");

        // One that ends is opened again, and the other one never notices.
        let (first, other) = (server("one"), server("two"));
        assert!(kill("-TERM", &first));
        let lost = line();
        assert!(lost.starts_with("lost one: "), "{lost}");
        assert_eq!(line(), "connected one");
        assert_ne!(server("one"), first);
        assert_eq!(server("two"), other);

        // While it cannot be reached it says so once.
        let off = world.0.join("one-is-off");
        std::fs::write(&off, "").expect("off");
        assert!(kill("-TERM", &server("one")));
        assert!(line().starts_with("lost one: "));
        let lost = line();
        assert!(lost.contains("Could not resolve"), "{lost}");
        let more = lines.recv_timeout(Duration::from_millis(2500));
        assert_eq!(more, Err(std::sync::mpsc::RecvTimeoutError::Timeout));
        std::fs::remove_file(&off).expect("on");
        assert_eq!(line(), "connected one");

        // A machine linked meanwhile is held too.
        link("three");
        assert_eq!(line(), "connected three");

        let endpoints = ["one", "two", "three"].map(|name| world.state(name).join("relay.sock"));
        endpoints.iter().for_each(|endpoint| appears(endpoint));
        let servers = ["one", "two", "three"].map(server);
        assert!(kill(signal, &hub.id().to_string()));
        assert_eq!(hub.wait().expect("end").code(), Some(0));
        let status = world.state("board").join("env-hub-status.json");
        assert!(!status.exists(), "nothing is known of links nobody holds");
        let mut stderr = String::new();
        let mut pipe = hub.stderr.take().expect("stderr");
        pipe.read_to_string(&mut stderr).expect("stderr");
        assert_eq!(stderr, "");
        let asked = std::time::Instant::now();
        let left = || {
            servers.iter().any(|pid| kill("-0", pid)) || endpoints.iter().any(|path| path.exists())
        };
        while left() {
            assert!(asked.elapsed() < WAIT, "a server or its way in is left");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_hub_holds_every_link_until_it_is_stopped() {
        holds_every_link("hub", "-TERM");
    }

    #[test]
    fn a_bridge_holds_every_link_until_it_is_stopped() {
        holds_every_link("bridge", "-INT");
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

    /// CLI `--env` filters, direct JSON `env`, and `tsk env list` task counts agree with
    /// `resolve_target_env`: active remote dispatches follow their dispatch record, and ambiguous
    /// remote projects are counted under neither machine.
    #[test]
    fn cli_environment_filters_and_counts_follow_dispatch_and_omit_ambiguous_tasks() {
        let world = World::with_ssh();
        let box_id = world.link("box");
        let app_dir = world.0.join("work/app");
        std::fs::create_dir_all(&app_dir).expect("app dir");
        let app = app_dir.to_string_lossy().into_owned();
        world.change("board", |state| {
            let gpu = EnvId::parse("gpu-2").expect("id");
            state.register_environment(&gpu, "gpu").expect("env");
            // T1: local project with an active remote dispatch on `box`, task.env cleared.
            let t1 = add(state, "dispatched on box", project(&app));
            state
                .record_dispatch(
                    t1,
                    tsk_tui::domain::Dispatch {
                        argv: vec!["claude".into()],
                        worktree: "/wt".into(),
                        branch: "tsk/t1".into(),
                        base: None,
                        base_ref: None,
                        base_commit: None,
                        base_remote: None,
                        host: tsk_tui::domain::AgentHost::Herdr,
                        session: "w1".into(),
                        at: std::time::SystemTime::now(),
                        cleaned: false,
                        env: Some(box_id.clone()),
                        operation_id: None,
                    },
                )
                .expect("dispatch");
            // T2: ambiguous remote project on both `gpu` and `box` with no default.
            let key = "tsk-env://gpu-2/mnt/train";
            state
                .register_checkout(key, &box_id, "/srv/train")
                .expect("checkout");
            add(state, "ambiguous train", project(key));
        });

        let box_rows = world.json(&["list", "--all", "--env", "box"]);
        let box_nums: Vec<u64> = box_rows
            .as_array()
            .expect("rows")
            .iter()
            .map(|r| r["number"].as_u64().expect("num"))
            .collect();
        assert_eq!(
            box_nums,
            [1],
            "box lists active dispatch only, not ambiguous T2"
        );

        let gpu_rows = world.json(&["list", "--all", "--env", "gpu"]);
        assert_eq!(
            gpu_rows.as_array().expect("rows").len(),
            0,
            "gpu omits ambiguous T2"
        );

        let t1_direct = world.json(&["list", "T1"]);
        assert_eq!(t1_direct[0]["env"], "box");
        let t2_direct = world.json(&["list", "T2"]);
        assert!(
            t2_direct[0].get("env").is_none(),
            "ambiguous T2 has no single env"
        );

        let envs = world.json(&["env", "list"]);
        let count_of = |name: &str| {
            envs.as_array()
                .expect("envs")
                .iter()
                .find(|row| row["name"] == name)
                .expect("env row")["tasks"]
                .as_u64()
                .expect("count")
        };
        assert_eq!(count_of("box"), 1);
        assert_eq!(count_of("gpu"), 0);
    }

    /// Naming a machine after another machine's stable id (linked or unlinked with retained tasks)
    /// is refused on link in either order, and a hand-edited collision refuses rather than guessing.
    #[test]
    fn linking_refuses_a_name_that_shadows_another_machines_id() {
        let world = World::with_ssh();
        // Seed deterministic short machine IDs so long CI hostnames never trip the 32-char name cap.
        for (machine, id) in [("box", "box-12345678"), ("other", "other-87654321")] {
            let dir = world.state(machine);
            std::fs::create_dir_all(&dir).expect("state dir");
            std::fs::write(dir.join("machine-id"), format!("{id}\n")).expect("machine-id");
        }
        let box_id = world.link("box");
        world.machine("other");
        // Linking `other` under `box`'s stable id is refused.
        world.refused(
            &["env", "link", box_id.as_str(), "--ssh", "other"],
            "machine-mismatch",
        );

        // Even after unlinking `box`, while a task still references `box`'s id, another machine
        // cannot take that id as its name.
        world.ok(&["add", "-t", "kept on box", "--desk", "--env", "box"]);
        world.ok(&["env", "unlink", "box"]);
        world.refused(
            &["env", "link", box_id.as_str(), "--ssh", "other"],
            "machine-mismatch",
        );
        // Clear the task's env so `box_id` is no longer referenced, then test reverse link order.
        world.ok(&["edit", "T1", "--clear-env"]);

        let other_id = world.link("other");
        world.ok(&["env", "unlink", "other"]);
        world.link(other_id.as_str());
        world.refused(
            &["env", "link", "other", "--ssh", "other"],
            "machine-mismatch",
        );

        // Hand-edited collisions (both registered-vs-registered and registered-vs-unlinked):
        // every CLI flag refuses rather than guessing one machine.
        let app_dir = world.0.join("work/app");
        std::fs::create_dir_all(&app_dir).expect("app dir");
        let app = app_dir.to_string_lossy().into_owned();
        world.ok(&["add", "-t", "task", "-p", &app]);
        world.change("board", |state| {
            let gpu = EnvId::parse("gpu-12345678").expect("id");
            let shadow = EnvId::parse("other-99999999").expect("id");
            state.register_environment(&gpu, "gpu").expect("gpu");
            state
                .register_environment(&shadow, "gpu-12345678")
                .expect("shadow");
            // Unlinked machine `alpha-11111111` still referenced by a task, shadowed by a
            // hand-edited registered machine named `alpha-11111111`.
            let alpha = EnvId::parse("alpha-11111111").expect("id");
            let beta = EnvId::parse("beta-22222222").expect("id");
            state.register_environment(&alpha, "alpha").expect("alpha");
            let t = add(state, "unlinked alpha", TaskScope::Global);
            state
                .set_env_on_create(t, Some(alpha.clone()))
                .expect("env");
            state.unregister_environment(&alpha);
            state
                .register_environment(&beta, "alpha-11111111")
                .expect("beta");
        });
        for args in [
            &["add", "-t", "x", "--desk", "--env", "gpu-12345678"][..],
            &["edit", "T2", "--env", "gpu-12345678"],
            &["list", "--all", "--env", "gpu-12345678"],
            &["list", "--all", "--env", "alpha-11111111"],
            &[
                "project",
                "link",
                &app,
                "--env",
                "gpu-12345678",
                "--path",
                "/srv/app",
            ],
        ] {
            let stderr = world.refused(args, "unknown-environment");
            assert!(
                stderr.contains("more than one environment matches"),
                "{args:?}: {stderr}"
            );
        }
    }
}
