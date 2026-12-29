//! Several machines in one temp directory, each with a home and a state directory of its own, and
//! the real binary on all of them. Only `ssh` is a stand-in, which does what sshd does: hand the
//! command line to a login shell on "the other machine".

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;
use tsk_tui::domain::{DomainState, ProvenanceOrigin, TaskScope};
use tsk_tui::store::TaskStore;

pub(crate) const TSK: &str = env!("CARGO_BIN_EXE_tsk");
pub(crate) const WAIT: Duration = Duration::from_secs(30);

/// A temp directory holding every machine of one test.
pub(crate) struct World(pub(crate) PathBuf);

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

pub(crate) fn project(path: &str) -> TaskScope {
    TaskScope::Project { path: path.into() }
}

pub(crate) fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let asked = Instant::now();
    while !done() {
        assert!(asked.elapsed() < WAIT, "never: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Wait for `path`, which another process writes.
pub(crate) fn appears(path: &Path) {
    eventually(&path.display().to_string(), || path.exists());
}

/// The `git` on this process's `PATH`, wherever a package manager put it.
fn git() -> PathBuf {
    let path = std::env::var_os("PATH").expect("PATH");
    std::env::split_paths(&path)
        .map(|directory| directory.join("git"))
        .find(|git| git.is_file())
        .expect("git is on PATH")
}

impl World {
    /// A world whose `ssh <machine>` reaches a directory of that name, when it exists and there is
    /// no `<machine>-is-off`. `tsk` there is on the login `PATH`.
    pub(crate) fn new() -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "tsk-machines-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("root");
        // macOS reaches its temp directory through a link.
        let world = Self(root.canonicalize().expect("root"));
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
if [ -e "$root/$machine-last-link" ]; then mv "$root/$machine-last-link" "$root/$machine-is-off"; fi
echo $$ >"$root/$machine-serves"
if [ -e "$root/$machine-is-heard" ]; then
  while IFS= read -r line; do
    printf '%s\n' "$line" >>"$root/$machine-heard"
    while held=$(cat "$root/$machine-holds" 2>/dev/null); do
      case $line in *"\"method\":\"$held\""*) sleep 0.05 ;; *) break ;; esac
    done
    printf '%s\n' "$line"
  done | /bin/sh -c "echo \$\$ >>'$root/$machine-serves'; exec $*"
  exit
fi
if [ -e "$root/$machine-outlives-ssh" ]; then
  exec 3<&0
  /bin/sh -c "exec $*" <&3 3<&- &
  echo $! >"$root/$machine-outlived"
  wait $!
  exit
fi
exec /bin/sh -c "exec $*"
"#,
            root = world.0.display()
        );
        crate::stub::write_stub(&bin.join("ssh"), script, 0o755);
        world
    }

    /// Have what runs on the board's machine go on when the `ssh` that started it is killed, as it
    /// does with a real one.
    pub(crate) fn outlives_ssh(&self) {
        std::fs::write(self.flag("outlives-ssh"), "").expect("flag");
    }

    fn flag(&self, name: &str) -> PathBuf {
        self.flag_of("board", name)
    }

    fn flag_of(&self, machine: &str, name: &str) -> PathBuf {
        self.0.join(format!("{machine}-{name}"))
    }

    /// Whether the board's machine can be reached.
    pub(crate) fn reachable(&self, reachable: bool) {
        self.reachable_at("board", reachable);
    }

    pub(crate) fn reachable_at(&self, machine: &str, reachable: bool) {
        let off = self.flag_of(machine, "is-off");
        match reachable {
            true => std::fs::remove_file(off).expect("on"),
            false => std::fs::write(off, "").expect("off"),
        }
    }

    /// Have `machine` out of reach once one more link was opened there.
    pub(crate) fn last_link_to(&self, machine: &str) {
        std::fs::write(self.flag_of(machine, "last-link"), "").expect("flag");
    }

    /// End the link to the board that was opened last, as a network does.
    pub(crate) fn cut(&self) {
        let server = std::fs::read_to_string(self.flag("serves")).expect("a link");
        let mut kill = Command::new("/bin/kill");
        let kill = kill.args(server.split_whitespace());
        assert!(kill.status().expect("kill").success());
    }

    /// Note what the links to the board ask from now on, for [`Self::heard`].
    pub(crate) fn listen(&self) {
        self.listen_to("board");
    }

    pub(crate) fn listen_to(&self, machine: &str) {
        std::fs::write(self.flag_of(machine, "is-heard"), "").expect("listen");
    }

    /// Every word that `machine` was sent since [`Self::listen_to`].
    pub(crate) fn words_to(&self, machine: &str) -> String {
        std::fs::read_to_string(self.flag_of(machine, "heard")).unwrap_or_default()
    }

    /// The methods that were asked for since [`Self::listen`].
    pub(crate) fn heard(&self) -> Vec<String> {
        let heard = self.words_to("board");
        let whole = heard.rsplit_once('\n').map_or("", |(whole, _)| whole);
        let asked = whole.lines().filter_map(|line| {
            let line: Value = serde_json::from_str(line).ok()?;
            Some(line["method"].as_str()?.to_string())
        });
        asked.collect()
    }

    /// Let no request for `method` through to the board for now, on the links that are heard.
    pub(crate) fn hold(&self, method: &str) {
        let beside = self.flag("holds.new");
        std::fs::write(&beside, method).expect("write");
        std::fs::rename(&beside, self.flag("holds")).expect("hold");
    }

    pub(crate) fn let_go(&self) {
        std::fs::remove_file(self.flag("holds")).expect("let go");
    }

    /// The state directory of `machine`.
    pub(crate) fn state(&self, machine: &str) -> PathBuf {
        self.0.join(machine).join("state")
    }

    pub(crate) fn load(&self, machine: &str) -> DomainState {
        TaskStore::new(self.state(machine)).load().expect("load")
    }

    pub(crate) fn change<T>(&self, machine: &str, change: impl FnOnce(&mut DomainState) -> T) -> T {
        TaskStore::new(self.state(machine))
            .locked_transition(|state| Ok(change(state)))
            .expect("save")
    }

    /// `program` on `machine`, in its home directory. Nothing of the person running the tests
    /// reaches it.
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
            // The other machine's tsk inherits it: a loaded runner is slow with git there too.
            .env(tsk_tui::git_base::STRETCH_DEADLINES_ENV, "1")
            .env("TSK_STATE_DIR", self.state(machine));
        command
    }

    pub(crate) fn ready(&self, machine: &str, args: &[&str]) -> Command {
        let path = format!("{}:/usr/bin:/bin", self.0.join("bin").display());
        let mut command = self.command(machine, TSK);
        command.args(args).env("PATH", path);
        command
    }

    pub(crate) fn start_on(&self, machine: &str, args: &[&str]) -> Child {
        self.ready(machine, args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start tsk")
    }

    pub(crate) fn tsk(&self, args: &[&str]) -> Output {
        self.ready("board", args).output().expect("run tsk")
    }

    /// Run on the board, which must succeed, and give back stdout.
    pub(crate) fn ok(&self, args: &[&str]) -> String {
        said(&self.tsk(args), args)
    }

    pub(crate) fn json(&self, args: &[&str]) -> Value {
        let args = [args, &["--json"]].concat();
        serde_json::from_str(&self.ok(&args)).expect("one JSON value")
    }

    /// Run on the board, which must refuse with `code`.
    pub(crate) fn refused(&self, args: &[&str], code: &str) {
        refused(&self.tsk(args), code);
    }

    /// A git repository on `machine` with this origin and one commit.
    pub(crate) fn repository(&self, machine: &str, name: &str, origin: Option<&str>) -> String {
        let path = self.0.join(machine).join("code").join(name);
        std::fs::create_dir_all(&path).expect("repository");
        let path = path.to_str().expect("utf-8").to_string();
        self.git(machine, &path, &["init", "--quiet"]);
        if let Some(origin) = origin {
            self.git(machine, &path, &["remote", "add", "origin", origin]);
        }
        let commit = "-c user.name=t -c user.email=t@example.com commit -q --allow-empty -m one";
        self.git(machine, &path, &commit.split(' ').collect::<Vec<_>>());
        path
    }

    pub(crate) fn git(&self, machine: &str, directory: &str, args: &[&str]) {
        let mut git = self.command(machine, "git");
        let status = git.arg("-C").arg(directory).args(args).status();
        assert!(status.expect("git").success(), "git {args:?}");
    }
}

/// The stdout of what must have succeeded.
pub(crate) fn said(output: &Output, args: &[&str]) -> String {
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
    text(&output.stdout)
}

/// It refused with `code`, on stderr alone.
pub(crate) fn refused(output: &Output, code: &str) -> String {
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains(&format!(": {code}: ")), "{stderr}");
    assert!(output.stdout.is_empty());
    stderr
}
