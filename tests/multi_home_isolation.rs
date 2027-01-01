//! Personal and Work on one laptop, end to end, with everything alike that can be: the real binary on
//! every machine, a real `tsk serve --stdio` for each Home, a runner of the same name for each, and a
//! stand-in `ssh` that notes every word sent to either.
//!
//! Each case ends with [`Isles::sealed`]. It looks for what is only Work's in all that Personal was
//! sent, in all that Personal has on its disk and in its Git backup, and the other way round. It also
//! finds in each of those places what does belong there, or finding nothing would say nothing.

use std::path::{Path, PathBuf};
use std::process::{Child, Output, Stdio};

use serde_json::{json, Value};
use tsk_tui::domain::{HumanStatus, ProvenanceOrigin, Task, TaskScope};
use tsk_tui::signing::{verify, OwnerKey};

use crate::cli_home_names::tree;
use crate::cli_home_routing::{on_a_terminal, quit};
use crate::cli_serve::Homes;
use crate::machines::{add, eventually, project, refused, said, text, World, WAIT};
use crate::pty::{run_with_tty_stdin_and_piped_output, Session};

/// A Home, and a word that is on everything of it that a person wrote.
#[derive(Debug, Clone, Copy)]
struct Side {
    /// The machine that has the board.
    machine: &'static str,
    /// What the laptop calls it.
    name: &'static str,
    /// What a leak calls it here: two Homes may have had one name.
    title: &'static str,
    /// In no text, path or key of anybody else. Letters and digits alone, so that nothing escapes it.
    canary: &'static str,
    /// The machine that runs its agents.
    runner: &'static str,
}

const PERSONAL: Side = Side {
    machine: "board",
    name: "personal",
    title: "personal",
    canary: "heronp7q2",
    runner: "board-runner",
};
const WORK: Side = Side {
    machine: "office",
    name: "work",
    title: "work",
    canary: "ospreyw8k3",
    runner: "office-runner",
};
const SIDES: [Side; 2] = [PERSONAL, WORK];

/// On what neither Home is ever to hear of.
const NOBODYS: &str = "kestreln5d1";

/// Both Homes have a project `app` that is a clone of this, and the laptop has a clone for each.
const ORIGIN: &str = "https://github.com/acme/app.git";

/// Both have it as T12, with one id.
const TWIN: &str = "Fix login timeout";

struct Isles {
    homes: Homes,
    /// Every Home that the laptop ever joined.
    joined: Vec<Joined>,
}

struct Joined {
    side: Side,
    id: String,
    /// What nobody else may have.
    marks: Vec<String>,
}

impl Side {
    fn other(self) -> Side {
        SIDES[1 - self.at()]
    }

    fn at(self) -> usize {
        usize::from(self.name == WORK.name)
    }

    /// Something that a person says to this Home alone.
    fn says(self, words: &str) -> String {
        format!("{} {words}", self.canary)
    }

    /// `task` of this Home, as a command on the laptop calls it.
    fn task(self, task: &str) -> String {
        format!("{}:{task}", self.name)
    }
}

impl Isles {
    fn new() -> Self {
        let homes = Homes::new();
        let mut isles = Self {
            homes,
            joined: Vec::new(),
        };
        isles.boards();
        for side in SIDES {
            isles.world().listen_to(side.machine);
            isles.pair(side);
        }
        for side in SIDES {
            let checkout = isles.checkout(side);
            isles.world().repository("laptop", &app(side), Some(ORIGIN));
            // Both have a project of that origin, so a person has to say whose clone it is.
            let link = ["project", "link", "app", &checkout, "--home", side.name];
            isles.ok(&link);
        }
        isles
    }

    /// Two boards that are one to the letter, but for the words of [`Side::canary`] and the directory
    /// of the project.
    fn boards(&self) {
        let world = self.world();
        for side in SIDES {
            world.repository(side.machine, &app(side), Some(ORIGIN));
            let settings =
                "[board]\nme = \"sam\"\n\n[agent.claude]\ncommand = [\"never-on-home\"]\n";
            std::fs::create_dir_all(world.state(side.machine)).expect("state");
            std::fs::write(world.state(side.machine).join("config.toml"), settings).expect("write");
        }
        let there = self.path(PERSONAL.machine, &app(PERSONAL));
        world.change(PERSONAL.machine, |state| {
            for number in 1..=11 {
                let title = PERSONAL.says(&format!("errand {number}"));
                add(state, &title, TaskScope::Global);
            }
            let (notes, origin) = (Some(PERSONAL.says("only")), ProvenanceOrigin::Manual);
            let twin = state.create(TWIN, notes, project(&there), origin, None);
            twin.expect("T12");
            state.assign_numbers_for_persistence();
            state.set_project_title(&there, "app").expect("title");
        });
        self.same_board_at(WORK);
        let ids = SIDES.map(|side| self.task(side, 12).id);
        assert_eq!(ids[0], ids[1]);
    }

    /// Give `side` the board that Personal has now, in its own words and with its own directory.
    fn same_board_at(&self, side: Side) {
        let world = self.world();
        let board = world.state(PERSONAL.machine).join("tsk.json");
        let board = std::fs::read_to_string(board).expect("a board");
        let there = |side: Side| self.path(side.machine, &app(side));
        let board = board
            .replace(&there(PERSONAL), &there(side))
            .replace(PERSONAL.canary, side.canary);
        std::fs::create_dir_all(world.state(side.machine)).expect("state");
        let store = world.state(side.machine).join("tsk.json");
        std::fs::write(store, board).expect("the same board");
    }

    /// The owner's laptop joins the Home of `side`.
    fn pair(&mut self, side: Side) {
        let code = self.homes.code_at(side.machine, "laptop", "owner");
        let args = ["join", "--ssh", side.machine, "--home", side.name];
        said(&self.typing("laptop", &args, &code), &args);
        self.knows(side);
    }

    /// From now on `side` is one that nothing may get to, nor anything of it to another.
    fn knows(&mut self, side: Side) {
        let slot = self.slot(side);
        let marks = vec![
            side.canary.to_string(),
            format!("{}/", self.root(side.machine)),
            format!("{}/", self.root(side.runner)),
            self.home_id(side),
            slot.file_name().expect("a slot").to_string_lossy().into(),
        ];
        let id = self.home_id(side);
        self.joined.push(Joined { side, id, marks });
    }

    fn world(&self) -> &World {
        &self.homes.0
    }

    fn root(&self, machine: &str) -> String {
        let root = self.world().0.join(machine);
        root.to_str().expect("utf-8").into()
    }

    fn path(&self, machine: &str, repository: &str) -> String {
        format!("{}/code/{repository}", self.root(machine))
    }

    /// The clone of the laptop that is `side`'s.
    fn checkout(&self, side: Side) -> String {
        self.path("laptop", &app(side))
    }

    /// The laptop's home directory, which is in no repository.
    fn outside(&self) -> String {
        let home = self.path("laptop", "").replace("/code/", "/home");
        std::fs::create_dir_all(&home).expect("home");
        home
    }

    /// Run `tsk` on `machine` with `typed` on its stdin.
    fn typing(&self, machine: &str, args: &[&str], typed: &str) -> Output {
        use std::io::Write;
        let mut command = self.world().ready(machine, args);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("run tsk");
        // One that refuses early does not read it.
        let _ = writeln!(child.stdin.take().expect("stdin"), "{typed}");
        child.wait_with_output().expect("end")
    }

    /// Run on the laptop in `directory`.
    fn at(&self, directory: &str, args: &[&str]) -> Output {
        let mut command = self.world().ready("laptop", args);
        command.current_dir(directory).stdin(Stdio::null());
        command.output().expect("run tsk")
    }

    fn ok_at(&self, directory: &str, args: &[&str]) -> String {
        said(&self.at(directory, args), args)
    }

    /// Run on the laptop outside of every repository.
    fn ok(&self, args: &[&str]) -> String {
        self.ok_at(&self.outside(), args)
    }

    fn json(&self, args: &[&str]) -> Value {
        let args = [args, &["--json"]].concat();
        serde_json::from_str(&self.ok(&args)).expect("one JSON value")
    }

    /// What `tsk list` says with `args` in the clone of `side`, which is nothing of the other Home.
    fn reads_own(&self, side: Side, args: &[&str]) -> Value {
        let args = [&["list"], args, &["--json"]].concat();
        let read = self.ok_at(&self.checkout(side), &args);
        assert!(!read.contains(side.other().canary), "{args:?}: {read}");
        serde_json::from_str(&read).expect("one JSON value")
    }

    /// The clone of `side` leads to its T12. That has one title in both, so its notes and the directory
    /// of its project tell which it is.
    fn leads_to_its_twin(&self, side: Side) {
        let shown = self.reads_own(side, &["T12"]);
        assert_eq!(shown[0]["title"], TWIN);
        assert_eq!(shown[0]["notes"], json!(side.says("only")));
        let listed = self.reads_own(side, &[]);
        let there = json!(self.path(side.machine, &app(side)));
        assert_eq!(listed[0]["number"], 12);
        assert_eq!(listed[0]["project"], there);
        let desk = self.reads_own(side, &["--desk"]);
        assert_eq!(desk[0]["title"], json!(side.says("errand 1")));
    }

    /// Refused with `code`, and nobody was dialled, not even to say hello.
    fn refused_unheard(&self, directory: &str, args: &[&str], code: &str) -> String {
        let dialled = self.world().0.join("ssh-words");
        let _ = std::fs::remove_file(&dialled);
        let why = refused(&self.at(directory, args), code);
        assert!(!dialled.exists(), "{args:?} called somebody");
        why
    }

    /// Run on the machine that has the board of `side`.
    fn there(&self, side: Side, args: &[&str]) -> String {
        let output = self.world().ready(side.machine, args).output();
        said(&output.expect("run tsk"), args)
    }

    fn reachable(&self, reachable: bool) {
        for side in SIDES {
            self.world().reachable_at(side.machine, reachable);
        }
    }

    fn task(&self, side: Side, number: u64) -> Task {
        let board = self.world().load(side.machine);
        board.task_by_number(number).expect("a task").clone()
    }

    fn status(&self, side: Side, number: u64) -> HumanStatus {
        self.task(side, number).status
    }

    fn titles(&self, side: Side) -> Vec<String> {
        let board = self.world().load(side.machine);
        board.tasks().iter().map(|it| it.title.clone()).collect()
    }

    fn has(&self, side: Side, title: &str) -> bool {
        self.titles(side).iter().any(|it| it == title)
    }

    /// The scope of the task of `side` that is called `title`.
    fn scope(&self, side: Side, title: &str) -> TaskScope {
        let board = self.world().load(side.machine);
        let mut tasks = board.tasks().iter();
        let task = tasks.find(|task| task.title == title);
        task.unwrap_or_else(|| panic!("no {title} at {}", side.name))
            .scope
            .clone()
    }

    fn state(&self) -> PathBuf {
        self.world().state("laptop")
    }

    fn listed(&self, side: Side) -> Value {
        let homes = self.json(&["home", "list"]);
        let mut homes = homes.as_array().expect("Homes").iter();
        let home = homes.find(|home| home["name"] == side.name);
        home.expect(side.name).clone()
    }

    fn home_id(&self, side: Side) -> String {
        self.listed(side)["home"].as_str().expect("an id").into()
    }

    /// Where the laptop keeps what it has of `side`.
    fn slot(&self, side: Side) -> PathBuf {
        let list = std::fs::read(self.state().join("home.json")).expect("a list");
        let list: Value = serde_json::from_slice(&list).expect("JSON");
        let homes = list["homes"].as_array().expect("Homes");
        let home = homes.iter().find(|home| home["name"] == side.name);
        let slot = home.expect(side.name)["slot"].as_str().expect("a slot");
        self.state().join("homes").join(slot)
    }

    fn on_a_terminal(&self, directory: &str, args: &[&str]) -> Session {
        on_a_terminal(self.world(), directory, args, &[])
    }

    /// The notice and the destination of a quick-add agree.
    fn opens_on_personals_desk(&self, directory: &str, label: &str) {
        let mut board = self.on_a_terminal(directory, &[]);
        board.read_until_shown(&["personal is not told of this directory; this is the desk"]);
        board.send(b"+");
        board.output_until("add to");
        let title = PERSONAL.says(&format!("desk in {label}"));
        board.send(format!("{title}\r").as_bytes());
        board.read_until("on the desk", || self.has(PERSONAL, &title));
        quit(board);
        assert_eq!(self.scope(PERSONAL, &title), TaskScope::Global);
    }

    fn backup(&self) -> PathBuf {
        self.world().0.join("backup.git")
    }

    /// Personal makes a Git backup, on the machine that has its board. Gives back the repository.
    fn backs_up(&self) -> PathBuf {
        let backup = self.backup();
        let repository = backup.to_str().expect("utf-8");
        if backup.exists() {
            self.there(PERSONAL, &["backup"]);
        } else {
            std::fs::create_dir_all(&backup).expect("a directory");
            let bare = ["init", "--quiet", "--bare", "--initial-branch=trunk"];
            self.world().git(PERSONAL.machine, repository, &bare);
            // Not with every save: each would start one of its own beside this test.
            let add = ["backup", "add", repository, "--every", "daily"];
            self.there(PERSONAL, &add);
        }
        backup
    }

    /// Nothing of either Home got to the other one: not on its way there, not on its disk, not on what
    /// the laptop keeps for it, and not into the Git backup that Personal makes now.
    fn sealed(&self) {
        self.backs_up();
        let leaks = self.leaks();
        assert!(leaks.is_empty(), "{leaks:#?}");
    }

    /// Each word that is where it does not belong, and each place where nothing was found to look at.
    fn leaks(&self) -> Vec<String> {
        let world = self.world();
        let mut leaks = Vec::new();
        for home in &self.joined {
            let (side, title) = (home.side, home.side.title);
            let mut places = vec![
                ("wire", world.words_to(side.machine).into_bytes()),
                ("disk", everything(&world.state(side.machine))),
            ];
            if side.machine == PERSONAL.machine {
                places.push(("backup", self.history(&self.backup())));
                let clones = world.state(side.machine).join("backup-repos");
                let clones = std::fs::read_dir(clones).expect("clones").flatten();
                let mut clones = clones.filter(|clone| clone.path().join(".git").exists());
                let clone = clones.next().expect("a clone").path();
                places.push(("clone of the backup", self.history(&clone)));
            }
            for (place, found) in &places {
                if !has(found, side.canary) {
                    leaks.push(format!("the {place} of {title} says nothing"));
                }
            }
            // They need not be there any more, or yet.
            let runner = world.0.join(side.runner);
            if runner.is_dir() {
                places.push(("runner", everything(&runner)));
            }
            if let Some(slot) = self.slot_of(&home.id) {
                places.push(("slot", everything(&slot)));
            }
            let others = self.joined.iter().filter(|other| other.id != home.id);
            let theirs: Vec<_> = others.flat_map(|other| &other.marks).collect();
            for (place, found) in &places {
                for word in theirs.iter().map(|word| word.as_str()).chain([NOBODYS]) {
                    if has(found, word) {
                        leaks.push(format!("the {place} of {title} has {word}"));
                    }
                }
            }
        }
        // What the laptop keeps beside its Homes is of none, and is no board.
        let is_beside = |path: &Path| path.file_name() != Some("homes".as_ref());
        let beside = tree_of(&self.state(), &is_beside);
        let canaries = self.joined.iter().map(|home| home.side.canary);
        for word in canaries.chain([NOBODYS]) {
            if has(&beside, word) {
                leaks.push(format!("the laptop has {word} beside its Homes"));
            }
        }
        for (path, _) in tree(&self.state()) {
            let name = path.file_name().expect("a name").to_string_lossy();
            if name.starts_with("tsk.json") && name != "tsk.json.lock" {
                leaks.push(format!("the laptop has a board: {path:?}"));
            }
        }
        leaks
    }

    /// Where the laptop keeps what it has of the Home `id`, whatever that is called by now.
    fn slot_of(&self, id: &str) -> Option<PathBuf> {
        let list = std::fs::read(self.state().join("home.json")).ok()?;
        let list: Value = serde_json::from_slice(&list).expect("JSON");
        let mut homes = list["homes"].as_array().expect("Homes").iter();
        let home = homes.find(|home| home["home_id"] == id)?;
        let slot = home["slot"].as_str().expect("a slot");
        Some(self.state().join("homes").join(slot))
    }

    /// Every commit, tree and file that was ever in the repository at `path`, and its refs.
    fn history(&self, path: &Path) -> Vec<u8> {
        let mut all = Vec::new();
        for args in [
            &["cat-file", "--batch-all-objects", "--batch"][..],
            &["for-each-ref"],
        ] {
            let mut git = self.world().command(PERSONAL.machine, "git");
            let output = git.arg("-C").arg(path).args(args).output().expect("git");
            assert!(output.status.success(), "{}", text(&output.stderr));
            assert!(!output.stdout.is_empty(), "{args:?} says nothing");
            all.extend(output.stdout);
        }
        all
    }
}

/// `tsk runner start`, stopped with the test.
struct Runner(Child);

impl Drop for Runner {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Agents of either Home, on a machine of its own that both call `devbox`.
impl Isles {
    /// All that a person does before `devbox` runs agents for `side`, up to `tsk runner start`.
    fn enrolls(&self, side: Side) {
        let (world, machine) = (self.world(), side.runner);
        let herdr = include_str!("support/herdr-machine.sh");
        crate::stub::write_stub(&world.0.join("bin").join("herdr"), herdr, 0o755);
        let agent = "echo \"$TSK_AGENT\" >>\"$HOME/starts\"\nfor last; do :; done\n\
                     printf '%s' \"$last\" >\"$HOME/prompt\"\n";
        std::fs::write(world.0.join("agent"), agent).expect("agent");
        let repository = world.repository(machine, &app(side), Some(ORIGIN));
        world.git(machine, &repository, &["branch", "trunk"]);

        let code = self.homes.code_at(side.machine, "devbox", "worker");
        let join = ["join", "--ssh", side.machine];
        said(&self.typing(machine, &join, &code), &join);
        let run = |args: &[&str]| {
            let output = world.ready(machine, args).output();
            said(&output.expect("run tsk"), args)
        };
        // Its Home knows it by name once it looked at the board.
        run(&["list"]);
        let agent = ["--assignee", "claude", "--env", "devbox", "--base", "trunk"];
        self.there(side, &[&["edit", "T12"], &agent[..]].concat());
        self.there(side, &["status", "T12", "ready"]);

        let args = ["serve", "pair", "--name", "devbox", "--runner"];
        let root = world.0.join(side.machine);
        let shown = run_with_tty_stdin_and_piped_output(&root, &root, &args, 24, 80);
        let shown = said(&shown, &args);
        let code = shown.lines().find(|line| line.starts_with("  "));
        let enroll = ["runner", "enroll"];
        said(
            &self.typing(machine, &enroll, code.expect("a code").trim()),
            &enroll,
        );
        let key = self.ok(&["approve", "--key", "--home", side.name]);
        run(&["runner", "trust", key.trim()]);
        run(&["runner", "project", "app", &repository]);
        let settings = format!(
            "[runner]\nenabled = true\nconfirm = false\n[serve]\nallowed_roots = [\"{}\"]\n\
             [agent.claude]\ncommand = [\"/bin/sh\", \"{}\"]\n",
            self.root(machine),
            world.0.join("agent").display()
        );
        std::fs::write(world.state(machine).join("config.toml"), settings).expect("config");
    }

    fn runs_agents(&self, side: Side) -> Runner {
        let args = ["runner", "start", "--host", "herdr"];
        let mut command = self.world().ready(side.runner, &args);
        command.env("SHELL", "/bin/sh").stdin(Stdio::null());
        command.stdout(Stdio::null()).stderr(Stdio::null());
        let runner = Runner(command.spawn().expect("start"));
        eventually("the runner is connected", || {
            let state = std::fs::read_dir(self.world().state(side.machine));
            let mut files = state.expect("state").flatten();
            files.any(|file| {
                file.file_name()
                    .to_string_lossy()
                    .starts_with("runner-door-")
            })
        });
        runner
    }

    /// What the agents of `side` left in the home directory of `devbox`.
    fn left(&self, side: Side, file: &str) -> String {
        let path = self.world().0.join(side.runner).join("home").join(file);
        std::fs::read_to_string(path).unwrap_or_default()
    }

    /// What `tsk approve` shows of T12 where nobody can answer, and the digest it asks for.
    fn reads(&self, side: Side) -> (String, String) {
        let args = ["approve", &side.task("T12")];
        let shown = refused(&self.at(&self.outside(), &args), "needs-terminal");
        let digest = shown.lines().find_map(|line| line.strip_prefix("Digest: "));
        let digest = digest.unwrap_or_else(|| panic!("{shown}")).to_string();
        (shown, digest)
    }
}

/// Have the list of all Homes show T12 of `side` alone, with the cursor on it, and see that it does.
fn finds_the_twin_of(all: &mut Session, side: Side) {
    all.send(format!("/T12 {}\r", side.canary).as_bytes());
    let row = format!("T12 {TWIN}  app \u{b7} {}", side.name);
    all.read_until_screen("one of the two", |rows| {
        is_filtered(rows)
            && rows.iter().filter(|it| it.contains(TWIN)).count() == 1
            && rows.iter().any(|it| it.contains(&row))
    });
}

/// Back to every row, from a screen that was seen without them: else those would still be the ones of
/// before the search, and what is typed next would be one key with the escape.
fn ends_the_search(all: &mut Session) {
    all.read_until_screen("a search", is_filtered);
    all.send(b"\x1b");
    all.read_until_screen("both desks and no search", |rows| {
        let has = |text: &str| rows.iter().any(|row| row.contains(text));
        BOTH_DESKS.iter().all(|row| has(row)) && !has("/T12 ")
    });
}

/// Neither desk shows, though both have more than what was looked for.
fn is_filtered(rows: &[String]) -> bool {
    let has = |text: &str| rows.iter().any(|row| row.contains(text));
    !BOTH_DESKS.iter().any(|desk| has(desk))
}

/// The first row of either desk on the list of all Homes, as it ends.
const BOTH_DESKS: [&str; 2] = ["errand 1  \u{b7} personal", "errand 1  \u{b7} work"];

/// The clone of [`ORIGIN`] that is of `side`, under the `code` of a machine.
fn app(side: Side) -> String {
    format!("{}/app", side.canary)
}

/// Whether `word` is in there, in any case: names and paths may be folded.
fn has(found: &[u8], word: &str) -> bool {
    let word = word.to_lowercase();
    let mut windows = found.windows(word.len());
    windows.any(|it| it.eq_ignore_ascii_case(word.as_bytes()))
}

/// The name and the bytes of every file under `dir`.
fn everything(dir: &Path) -> Vec<u8> {
    tree_of(dir, &|_| true)
}

fn tree_of(dir: &Path, takes: &dyn Fn(&Path) -> bool) -> Vec<u8> {
    let mut all = Vec::new();
    for file in std::fs::read_dir(dir).expect("read").flatten() {
        let path = file.path();
        if !takes(&path) {
            continue;
        }
        let name = path.strip_prefix(dir).expect("below").as_os_str();
        all.extend(name.as_encoded_bytes());
        all.push(b'\n');
        let is_link = path.is_symlink();
        match path.is_dir() && !is_link {
            true => all.extend(tree_of(&path, takes)),
            false => match std::fs::read(&path) {
                Ok(bytes) => all.extend(bytes),
                // A link that leads nowhere has said its name, and a server that ends takes files along.
                Err(error) => {
                    let is_gone = error.kind() == std::io::ErrorKind::NotFound;
                    assert!(is_link || is_gone, "{path:?}: {error}");
                }
            },
        }
        all.push(b'\n');
    }
    all
}

/// The search of [`Isles::sealed`] finds a word wherever it could get to, and a place that nobody looked
/// into. Else the cases below would prove nothing.
#[test]
fn a_word_that_got_to_the_other_home_is_found() {
    use std::io::Write;
    let isles = Isles::new();
    isles.sealed();
    let world = isles.world();
    let append = |path: &Path, words: &str| {
        let file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path);
        file.expect("open")
            .write_all(words.as_bytes())
            .expect("write");
    };
    let mut known = Vec::new();
    let mut is_found = |leak: String| {
        let leaks = isles.leaks();
        let new: Vec<_> = leaks.iter().filter(|it| !known.contains(*it)).collect();
        assert_eq!(new, [&leak], "{leaks:#?}");
        known = leaks;
    };
    for side in SIDES {
        let (name, word) = (side.name, side.other().canary);
        let heard = world.0.join(format!("{}-heard", side.machine));
        append(&heard, &word.to_uppercase());
        is_found(format!("the wire of {name} has {word}"));
        append(&world.state(side.machine).join("note"), word);
        is_found(format!("the disk of {name} has {word}"));
        append(&isles.slot(side).join("note"), &isles.home_id(side.other()));
        is_found(format!(
            "the slot of {name} has {}",
            isles.home_id(side.other())
        ));
    }
    // Compressed, in no commit, and not to be found by looking at the files.
    let note = world.0.join("note");
    append(&note, WORK.canary);
    let (backup, note) = (isles.backup(), note.to_str().expect("utf-8").to_string());
    let git = ["hash-object", "-w", &note];
    world.git(PERSONAL.machine, backup.to_str().expect("utf-8"), &git);
    assert!(!has(&everything(&backup), WORK.canary));
    is_found(format!("the backup of personal has {}", WORK.canary));
    append(&isles.state().join("note"), NOBODYS);
    is_found(format!("the laptop has {NOBODYS} beside its Homes"));
    std::fs::remove_file(world.0.join("office-heard")).expect("a wire");
    let leaks = isles.leaks();
    assert!(leaks.contains(&"the wire of work says nothing".to_string()));
}

/// Case 1. In a clone of one Home a command is for that one, though the other has a project of the same
/// name and origin.
#[test]
fn case_01_online_each_checkout_leads_to_its_own_home() {
    let isles = Isles::new();
    for side in SIDES {
        let checkout = isles.checkout(side);
        isles.leads_to_its_twin(side);
        let title = side.says("by checkout");
        let mut added = isles.world().ready("laptop", &["add", "-t", &title]);
        let added = added.current_dir(&checkout).output().expect("run tsk");
        assert_eq!(text(&added.stdout).lines().count(), 1, "{added:?}");
        assert!(isles.has(side, &title) && !isles.has(side.other(), &title));
        assert_eq!(isles.scope(side, &title), isles.scope(side, TWIN));
        // What a person reads there has it as well.
        let listed = isles.ok_at(&checkout, &["list"]);
        assert!(listed.contains(TWIN) && listed.contains(&title), "{listed}");
        assert!(!listed.contains(side.other().canary), "{listed}");
        // In a directory below it too.
        let below = format!("{checkout}/src");
        std::fs::create_dir_all(&below).expect("directory");
        let title = side.says("from below");
        isles.ok_at(&below, &["add", "-t", &title]);
        assert_eq!(isles.scope(side, &title), isles.scope(side, TWIN));
    }
    isles.sealed();
}

/// Case 2. The same with neither in reach, by what is kept here. Each gets its own once it is back.
#[test]
fn case_02_offline_each_checkout_leads_to_its_own_home() {
    let isles = Isles::new();
    isles.reachable(false);
    let heard = SIDES.map(|side| isles.world().words_to(side.machine));
    for side in SIDES {
        let checkout = isles.checkout(side);
        isles.leads_to_its_twin(side);
        let title = side.says("on a train");
        let added = isles.ok_at(&checkout, &["add", "-t", &title]);
        assert!(added.contains("added L-"), "{added}");
        isles.ok_at(&checkout, &["edit", "T12", "--notes", &side.says("noted")]);
        assert_eq!(isles.listed(side)["waiting"], 2);
    }
    assert_eq!(
        heard,
        SIDES.map(|side| isles.world().words_to(side.machine))
    );

    // Only one is back. The other's changes wait on.
    isles.world().reachable_at(WORK.machine, true);
    isles.ok_at(&isles.checkout(WORK), &["sync"]);
    let waits = SIDES.map(|side| isles.listed(side)["waiting"].clone());
    assert_eq!(waits, [json!(2), json!(0)]);
    assert_eq!(isles.titles(PERSONAL).len(), 12);
    isles.world().reachable_at(PERSONAL.machine, true);
    isles.ok_at(&isles.checkout(PERSONAL), &["sync"]);
    for side in SIDES {
        let title = side.says("on a train");
        assert_eq!(isles.scope(side, &title), isles.scope(side, TWIN));
        assert_eq!(isles.task(side, 12).notes, Some(side.says("noted")));
        assert_eq!(isles.titles(side).len(), 13);
    }
    isles.sealed();
}

/// Case 3. A repository of nobody goes to no Home, the default one included, and nor does one more clone
/// of what both have.
#[test]
fn case_03_a_repository_of_nobody_is_told_to_nobody() {
    let isles = Isles::new();
    isles.ok(&["home", "default", PERSONAL.name]);
    let world = isles.world();
    let origin = format!("https://github.com/acme/{NOBODYS}.git");
    let unknown = world.repository("laptop", NOBODYS, Some(&origin));
    let both = world.repository("laptop", &format!("{NOBODYS}-too/app"), Some(ORIGIN));
    for reachable in [true, false] {
        if !reachable {
            isles.reachable(false);
        }
        for (directory, code) in [(&unknown, "unknown-home"), (&both, "ambiguous-home")] {
            for args in [&["add", "-t", NOBODYS][..], &["list"], &["capture"]] {
                let dialled = world.0.join("ssh-words");
                let _ = std::fs::remove_file(&dialled);
                let output = isles.at(directory, args);
                assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
                assert!(!dialled.exists(), "{args:?} called somebody");
                if args[0] != "capture" {
                    refused(&output, code);
                }
            }
        }
    }
    isles.reachable(true);
    // Outside of repositories the default one stands in.
    let title = PERSONAL.says("by default");
    isles.ok(&["add", "-t", &title]);
    assert!(isles.has(PERSONAL, &title) && !isles.has(WORK, &title));
    // One that is named has it on its desk, and is not told of a clone that the other one has.
    let title = PERSONAL.says("from there");
    let args = ["add", "--home", PERSONAL.name, "-t", &title];
    isles.ok_at(&isles.checkout(WORK), &args);
    isles.sealed();
    assert_eq!(isles.scope(PERSONAL, &title), TaskScope::Global);
}

/// Case 4. `work:T12` is Work's, whatever the directory, and one command is for one Home.
#[test]
fn case_04_a_task_with_its_home_is_that_one() {
    let isles = Isles::new();
    // Each is said where the other one's clone is.
    let (mine, theirs) = (PERSONAL.task("T12"), WORK.task("T12"));
    let status = || SIDES.map(|side| isles.status(side, 12));
    isles.ok_at(&isles.checkout(PERSONAL), &["status", &theirs, "ready"]);
    assert_eq!(status(), [HumanStatus::Open, HumanStatus::Ready]);
    isles.ok_at(&isles.checkout(WORK), &["status", &mine, "started"]);
    assert_eq!(status(), [HumanStatus::Started, HumanStatus::Ready]);
    for side in SIDES {
        let (there, step) = (isles.checkout(side.other()), side.says("step"));
        isles.ok_at(&there, &["steps", &side.task("T12"), "add", &step]);
        let shown = isles.ok_at(&there, &["list", &side.task("T12")]);
        assert!(shown.contains(&step) && !shown.contains(side.other().canary));
        assert_eq!(isles.task(side, 12).steps.len(), 1);
    }

    let boards =
        || SIDES.map(|side| std::fs::read(isles.world().state(side.machine).join("tsk.json")));
    let before = boards().map(|board| board.expect("a board"));
    let outside = isles.outside();
    let is_refused = |args: &[&str], code: &str| {
        isles.refused_unheard(&outside, args, code);
    };
    is_refused(&["status", "T12", "done"], "home-required");
    is_refused(&["status", &mine, &theirs, "done"], "other-home");
    is_refused(&["edit", &mine, "--after", &WORK.task("T1")], "other-home");
    let mismatch = ["status", &mine, "done", "--home", WORK.name];
    is_refused(&mismatch, "home-mismatch");
    is_refused(&["status", "wrok:T12", "done"], "unknown-home");
    assert!(before == boards().map(|board| board.expect("a board")));
    isles.sealed();
}

/// Case 5. All are listed and synced side by side. Both have a T12 of one id, and none stands in for the
/// other, also not while one of them is away.
#[test]
fn case_05_all_homes_are_asked_each_for_itself() {
    let isles = Isles::new();
    // In a clone of Work, which Personal is not told of.
    let there = isles.checkout(WORK);
    let listed = isles.ok_at(&there, &["list", "--all-homes", "--all"]);
    for side in SIDES {
        assert!(listed.contains(&side.task("T12")), "{listed}");
    }
    let of = |answers: &Value, side: Side| {
        let mut homes = answers.as_array().expect("Homes").iter();
        let home = homes.find(|home| home["home"] == side.name);
        home.expect(side.name).clone()
    };
    let listed = isles.json(&["list", "T12", "--home", PERSONAL.name]);
    let id = listed[0]["id"].clone();
    let listed = isles.json(&["list", "--all-homes", "--all"]);
    for side in SIDES {
        let home = of(&listed, side);
        let tasks = home["result"].as_array().expect("tasks");
        let twin = tasks.iter().find(|task| task["number"] == 12);
        assert_eq!(twin.expect("T12")["id"], id, "one id");
        assert!(!home.to_string().contains(side.other().canary), "{home}");
    }

    isles.reachable(false);
    for side in SIDES {
        let title = side.says("renamed offline");
        isles.ok_at(&there, &["edit", &side.task("T12"), "-t", &title]);
    }
    let waits = isles.json(&["sync", "status", "--all-homes"]);
    for side in SIDES {
        let waiting = of(&waits, side)["result"]["waiting"].to_string();
        assert!(waiting.contains(side.canary), "{waiting}");
        assert!(!waiting.contains(side.other().canary), "{waiting}");
    }
    isles.world().reachable_at(WORK.machine, true);
    let synced = isles.at(&there, &["sync", "--all-homes", "--json"]);
    assert_eq!(synced.status.code(), Some(1), "one is away");
    let synced: Value = serde_json::from_slice(&synced.stdout).expect("JSON");
    assert_eq!(of(&synced, WORK)["result"]["sent"], 1);
    assert_eq!(of(&synced, PERSONAL)["result"]["sent"], 0);
    assert_eq!(isles.task(PERSONAL, 12).title, TWIN);
    isles.world().reachable_at(PERSONAL.machine, true);
    let synced = isles.ok_at(&there, &["sync", "--all-homes"]);
    assert!(synced.contains("personal: sent 1 change "), "{synced}");
    for side in SIDES {
        assert_eq!(isles.task(side, 12).title, side.says("renamed offline"));
    }
    isles.sealed();
}

/// Case 6. Both boards in one list: T12 is there twice, and a key is for the one under the cursor.
#[test]
fn case_06_the_list_of_all_homes_has_both_and_changes_one() {
    let isles = Isles::new();
    for side in SIDES {
        isles.there(side, &["status", "T12", "started"]);
    }
    let status = || SIDES.map(|side| isles.status(side, 12));
    let (started, ready) = (HumanStatus::Started, HumanStatus::Ready);
    let mut all = isles.on_a_terminal(&isles.outside(), &[]);
    let rows = [
        "all \u{25be}",
        TWIN,
        "app \u{b7} personal",
        "app \u{b7} work",
    ];
    all.read_until_shown(&rows);
    finds_the_twin_of(&mut all, WORK);
    all.send(b"\x0e");
    all.read_until("ready at work", || status() == [started, ready]);
    ends_the_search(&mut all);
    finds_the_twin_of(&mut all, PERSONAL);
    all.send(b"\x0e");
    all.read_until("ready at home", || status() == [ready, ready]);

    // The same on the page of one, which covers the list.
    let status = || SIDES.map(|side| isles.status(side, 9));
    let (open, mut there) = (HumanStatus::Open, [HumanStatus::Open; 2]);
    assert_eq!(status(), [open, open]);
    ends_the_search(&mut all);
    for side in [WORK, PERSONAL] {
        all.send(format!("/T9 {}\r\r", side.canary).as_bytes());
        all.read_until_shown(&["+ step"]);
        all.send(b"\x13");
        there[side.at()] = started;
        all.read_until("started on its page", || status() == there);
        // One for the search below the page, and one for the page.
        all.send(b"\x1b[27u\x1b[27u");
        all.read_until_shown(&BOTH_DESKS);
    }

    // Nothing says whose a new task is, so a person does, before a word of it is typed.
    all.send(b"+");
    all.output_until("add to");
    all.send(b"work\r");
    all.output_until("work \u{b7} desk");
    let title = WORK.says("from the list");
    all.send(format!("{title}\r").as_bytes());
    all.read_until("saved", || isles.has(WORK, &title));
    assert!(!isles.has(PERSONAL, &title));

    // The projects are two as well, by one name.
    all.send(b"3");
    all.read_until_screen("the projects of each Home", |rows| {
        let rows: Vec<_> = rows
            .iter()
            .map(|row| row.trim_matches([' ', '\u{25b8}']))
            .collect();
        let has_its_app = |home: &str| {
            let at = rows.iter().position(|row| *row == home);
            at.is_some_and(|at| rows[at + 1].starts_with("app "))
        };
        let is_a_task = |row: &&str| row.contains(" errand ") || row.contains(TWIN);
        rows.iter().any(|row| row.starts_with("PROJECT "))
            && !rows.iter().any(is_a_task)
            && SIDES.iter().all(|side| has_its_app(side.name))
    });
    quit(all);
    isles.sealed();
}

/// Case 7. One window with the board of each, opened in Personal's clone. Work's is not told of it.
#[test]
fn case_07_the_switch_takes_nothing_along() {
    let isles = Isles::new();
    let mut board = isles.on_a_terminal(&isles.checkout(PERSONAL), &[]);
    board.read_until_shown(&["personal \u{25be}", TWIN]);
    let mut adds = |to: Side, place: &str, words: &str| {
        let title = to.says(words);
        board.send(b"+");
        board.output_until(place);
        board.send(format!("{title}\r").as_bytes());
        board.read_until("saved", || isles.has(to, &title));
        assert!(!isles.has(to.other(), &title));
        let next = to.other();
        board.send(b"H");
        board.output_until(&format!("{} \u{b7} online", next.name));
        board.send(format!("{}\r", next.name).as_bytes());
        board.read_until_shown(&[&format!("{} \u{25be}", next.name)]);
    };
    adds(PERSONAL, "add to app", "first");
    adds(WORK, "add to desk", "second");
    adds(PERSONAL, "add to app", "third");
    quit(board);
    let twin = isles.scope(PERSONAL, TWIN);
    assert_eq!(isles.scope(PERSONAL, &PERSONAL.says("first")), twin);
    assert_eq!(isles.scope(PERSONAL, &PERSONAL.says("third")), twin);
    assert_eq!(isles.scope(WORK, &WORK.says("second")), TaskScope::Global);
    isles.sealed();
}

/// Case 8. A quick capture goes where its directory belongs. Elsewhere it asks, and one that is given up
/// was heard by nobody.
#[test]
fn case_08_a_quick_capture_is_for_one_home() {
    let isles = Isles::new();
    let save = |mut capture: Session, title: &str| {
        capture.output_until("cancel");
        capture.send(format!("{title}\x1b[13;2u").as_bytes());
        assert!(capture.wait_exit(WAIT).success());
    };
    for side in SIDES {
        let title = side.says("captured");
        let capture = isles.on_a_terminal(&isles.checkout(side), &["capture"]);
        save(capture, &title);
        assert_eq!(isles.scope(side, &title), isles.scope(side, TWIN));
        assert!(!isles.has(side.other(), &title));
    }
    let world = isles.world();
    let unknown = world.repository("laptop", NOBODYS, None);
    let both = world.repository("laptop", &format!("{NOBODYS}-too/app"), Some(ORIGIN));
    let dialled = world.0.join("ssh-words");
    for directory in [&unknown, &both] {
        let _ = std::fs::remove_file(&dialled);
        let mut asks = isles.on_a_terminal(directory, &["capture"]);
        let shown = asks.output_until("Esc discards");
        assert!(shown.contains("Which Home is this for?"), "{shown}");
        asks.send(b"\x1b");
        assert!(asks.wait_exit(WAIT).success());
        assert!(!dialled.exists(), "somebody was called");
    }
    for (side, choice) in [(PERSONAL, "\r"), (WORK, "\x1b[B\r")] {
        let mut asks = isles.on_a_terminal(&isles.outside(), &["capture"]);
        asks.output_until("Esc discards");
        asks.send(choice.as_bytes());
        let title = side.says("chosen");
        save(asks, &title);
        assert_eq!(isles.scope(side, &title), TaskScope::Global);
        assert!(!isles.has(side.other(), &title));
    }
    isles.sealed();
}

/// Case 9. T12 says the same in both, for an agent of one name on machines of one name. A yes to one is
/// none to the other: another key, another text, another digest.
#[test]
fn case_09_an_approval_is_for_one_home_and_its_runner() {
    let isles = Isles::new();
    let runners = SIDES.map(|side| {
        isles.enrolls(side);
        isles.there(side, &["edit", "T12", "--notes", "the same"]);
        isles.runs_agents(side)
    });
    // Not even in the clone of one of them.
    isles.refused_unheard(&isles.checkout(WORK), &["approve", "T12"], "home-required");
    let read = SIDES.map(|side| isles.reads(side));
    for side in SIDES {
        let (shown, _) = &read[side.at()];
        let home = shown.lines().find(|line| line.starts_with("Home: "));
        assert!(
            home.expect("a Home").contains(&isles.home_id(side)),
            "{shown}"
        );
        let digest = &read[side.other().at()].1;
        let args = ["approve", &side.task("T12"), "--confirm", digest];
        refused(&isles.at(&isles.outside(), &args), "task-changed");
        assert_eq!(isles.task(side, 12).approval, None);
    }
    assert_ne!(read[0].1, read[1].1);

    let keys = SIDES.map(|side| {
        let key = OwnerKey::read(&isles.slot(side)).expect("read");
        key.expect("a key").public()
    });
    for side in SIDES {
        isles.there(side, &["edit", "T12", "--notes", &side.says("secret")]);
        let (_, digest) = isles.reads(side);
        isles.ok(&["approve", &side.task("T12"), "--confirm", &digest]);
        let approval = isles.task(side, 12).approval.expect("approved");
        let [own, other] = [side, side.other()].map(|side| keys[side.at()].clone());
        verify(&approval, &[own]).expect("signed for this one");
        verify(&approval, &[other]).expect_err("and for no other");
    }
    for side in SIDES {
        let before = isles.left(side.other(), "starts");
        isles.there(side, &["dispatch", "T12"]);
        assert_eq!(isles.left(side, "starts"), "claude\n");
        assert_eq!(isles.left(side.other(), "starts"), before);
        let prompt = isles.left(side, "prompt");
        assert!(prompt.contains(&side.says("secret")), "{prompt}");
        assert_eq!(isles.status(side, 12), HumanStatus::Started);
    }
    drop(runners);
    isles.sealed();
}

/// Case 10. Both have a change #5 that is stopped, about the same field of a task with the same id.
#[test]
fn case_10_conflict_5_is_settled_in_one_home() {
    let isles = Isles::new();
    let outside = isles.outside();
    isles.reachable(false);
    for side in SIDES {
        for number in 1..=4 {
            let (task, title) = (format!("T{number}"), side.says(&format!("done {number}")));
            isles.ok(&["edit", &side.task(&task), "-t", &title]);
        }
        isles.ok(&["edit", &side.task("T12"), "-t", &side.says("mine")]);
        isles.there(side, &["edit", "T12", "-t", &side.says("theirs")]);
    }
    isles.reachable(true);
    let synced = isles.at(&outside, &["sync", "--all-homes"]);
    assert_eq!(synced.status.code(), Some(1), "{synced:?}");
    let waits = |side: Side| {
        let status = isles.json(&["sync", "status", "--home", side.name]);
        let waiting = status["waiting"].as_array().expect("changes").clone();
        waiting
            .iter()
            .map(|it| (it["seq"].clone(), it["state"].clone()))
            .collect::<Vec<_>>()
    };
    let conflict = vec![(json!(5), json!("conflict"))];
    assert_eq!(SIDES.map(waits), [conflict.clone(), conflict.clone()]);

    let settle = ["sync", "resolve", "5", "--keep-mine"];
    isles.refused_unheard(&outside, &settle, "home-required");
    // Not even in the clone of one of them.
    isles.refused_unheard(&isles.checkout(WORK), &settle, "home-required");
    let heard = isles.world().words_to(PERSONAL.machine);
    isles.ok(&[&settle[..], &["--home", WORK.name]].concat());
    assert_eq!(isles.world().words_to(PERSONAL.machine), heard);
    assert_eq!(isles.task(WORK, 12).title, WORK.says("mine"));
    assert_eq!(isles.task(PERSONAL, 12).title, PERSONAL.says("theirs"));
    assert_eq!(SIDES.map(waits), [conflict, vec![]]);

    let drop = ["sync", "resolve", "5", "--drop", "--home", PERSONAL.name];
    let dropped = isles.ok(&drop);
    assert!(dropped.contains(&PERSONAL.says("mine")), "{dropped}");
    assert!(!dropped.contains(WORK.canary), "{dropped}");
    assert_eq!(isles.task(PERSONAL, 12).title, PERSONAL.says("theirs"));
    assert_eq!(isles.task(WORK, 12).title, WORK.says("mine"));
    isles.sealed();
}

/// Case 11. A delete is offered back, and `ctrl+u` goes to the Home where this window did something last,
/// never to the task of the same id beside it.
#[test]
fn case_11_undo_is_for_the_home_of_the_last_change() {
    let isles = Isles::new();
    for side in SIDES {
        isles.there(side, &["status", "T12", "started"]);
    }
    // One that is deleted may be in the trash already.
    let there = || {
        SIDES.map(|side| {
            let board = isles.world().load(side.machine);
            let twin = board.task_by_number(12);
            twin.filter(|task| !task.soft_deleted)
                .map(|task| task.status)
        })
    };
    let (started, ready) = (Some(HumanStatus::Started), Some(HumanStatus::Ready));
    let mut all = isles.on_a_terminal(&isles.outside(), &[]);
    all.read_until_shown(&["app \u{b7} personal", "app \u{b7} work"]);
    finds_the_twin_of(&mut all, WORK);
    all.send(b"\x18\x18");
    all.read_until_shown(&["Deleted work:T12", "ctrl+u undo"]);
    assert_eq!(there(), [started, None]);
    all.send(b"\x15");
    all.output_until("work \u{b7} undone");
    all.read_until("work has it again", || there() == [started, started]);

    ends_the_search(&mut all);
    finds_the_twin_of(&mut all, PERSONAL);
    all.send(b"\x18\x18");
    all.read_until("deleted at home", || there() == [None, started]);
    ends_the_search(&mut all);
    finds_the_twin_of(&mut all, WORK);
    all.send(b"\x0e");
    all.read_until("ready at work", || there() == [None, ready]);
    all.send(b"\x15");
    all.read_until("undone at work", || there() == [None, started]);
    all.send(b"\x15");
    all.output_until("personal \u{b7} undone");
    all.read_until("undone at home", || there() == [started, started]);
    // There is nothing more that this window did.
    all.send(b"\x15");
    quit(all);
    assert_eq!(there(), [started, started]);
    isles.sealed();
}

/// Case 12. Personal lets the laptop in no more. Its board is gone from the screen and stays closed
/// without a network too. Work's goes on.
#[test]
fn case_12_a_revoked_home_closes_alone() {
    let isles = Isles::new();
    let mut all = isles.on_a_terminal(&isles.outside(), &[]);
    all.read_until_shown(&BOTH_DESKS);
    isles.there(PERSONAL, &["serve", "revoke", "laptop"]);
    all.read_until_shown(&["all (1/2) \u{25be}", "personal closed", BOTH_DESKS[1]]);
    assert!(!all.shows(PERSONAL.canary));
    all.send(format!("/T11 {}\r\x13", WORK.canary).as_bytes());
    let started = HumanStatus::Started;
    all.read_until("started at work", || isles.status(WORK, 11) == started);
    assert_eq!(isles.status(PERSONAL, 11), HumanStatus::Open);
    quit(all);

    let list = ["list", "--home", PERSONAL.name];
    for is_online in [true, false] {
        if !is_online {
            isles.reachable(false);
        }
        let why = refused(&isles.at(&isles.outside(), &list), "revoked");
        assert!(!why.contains(PERSONAL.canary), "{why}");
        let title = WORK.says(&format!("goes on, online: {is_online}"));
        isles.ok_at(&isles.checkout(WORK), &["add", "-t", &title]);
        let both = ["list", "--all-homes", "--all", "--json"];
        let listed = isles.at(&isles.outside(), &both);
        assert_eq!(listed.status.code(), Some(1));
        let listed: Value = serde_json::from_slice(&listed.stdout).expect("JSON");
        assert_eq!(listed[0]["error"]["code"], "revoked", "{listed}");
        assert!(!listed.to_string().contains(PERSONAL.canary), "{listed}");
        assert!(listed[1].to_string().contains(&title), "{listed}");
    }
    isles.reachable(true);
    isles.ok(&["sync", "--home", WORK.name]);
    assert!(isles.has(WORK, &WORK.says("goes on, online: false")));
    isles.sealed();
}

/// Case 13. Another Home takes the name `work`. It gets nothing of the one before, and Personal keeps
/// what it had.
#[test]
fn case_13_a_home_in_the_place_of_another_gets_nothing_of_it() {
    let mut isles = Isles::new();
    let annex = Side {
        machine: "annex",
        title: "the annex",
        canary: "wrenz6v4",
        runner: "annex-runner",
        ..WORK
    };
    let world = isles.world();
    world.repository(annex.machine, &app(annex), Some(ORIGIN));
    isles.same_board_at(annex);
    world.listen_to(annex.machine);
    let old = isles.slot(WORK);
    let keys = SIDES.map(|side| isles.ok(&["approve", "--key", "--home", side.name]));
    isles.reachable(false);
    for side in SIDES {
        isles.ok(&["edit", &side.task("T12"), "-t", &side.says("on a train")]);
    }
    let join = ["--ssh", annex.machine, "--home", "work", "--replace"];
    let code = || isles.homes.code_at(annex.machine, "laptop", "owner");
    let kept = || {
        let mut files = tree(&old);
        files.retain(|path, _| path.extension() != Some("lock".as_ref()));
        files
    };
    let before = kept();
    // Which Home answers there shows only once that one let the laptop in.
    let why = refused(&isles.homes.join(&join, &code()), "changes-waiting");
    assert!(why.contains("tsk serve revoke laptop"), "{why}");
    assert!(kept() == before, "it is as it was");
    isles.there(annex, &["serve", "revoke", "laptop"]);
    world.reachable_at(WORK.machine, true);
    isles.ok(&["sync", "--home", WORK.name]);
    said(&isles.homes.join(&join, &code()), &join);

    // From here on the search knows three Homes.
    isles.knows(annex);
    let world = isles.world();
    let new = isles.slot(annex);
    assert!(new != old && !old.exists());
    // Already now, as the next command gets its board again: its copy is here and of it alone. It was
    // told of nothing so far, its own words included.
    assert!(has(&everything(&new), annex.canary), "there is no copy");
    isles.backs_up();
    assert_eq!(isles.leaks(), ["the wire of the annex says nothing"]);
    assert!(!new.join("owner-key.json").exists());
    assert_ne!(isles.ok(&["approve", "--key", "--home", "work"]), keys[1]);
    assert_eq!(
        isles.ok(&["approve", "--key", "--home", "personal"]),
        keys[0]
    );
    assert!(isles.ok(&["list", "work:T12"]).contains(annex.canary));
    let title = annex.says("for the new one");
    isles.ok(&["add", "--home", "work", "-t", &title]);
    assert!(isles.has(annex, &title) && !isles.has(WORK, &title));
    // Where Work's clone is, this one has no more of a claim than Personal has.
    let there = isles.checkout(WORK);
    isles.refused_unheard(&there, &["add", "-t", NOBODYS], "ambiguous-home");
    // What waited for Personal is still there, and for Personal.
    assert_eq!(isles.listed(PERSONAL)["waiting"], 1);
    world.reachable_at(PERSONAL.machine, true);
    isles.ok(&["sync", "--home", PERSONAL.name]);
    let title = PERSONAL.says("on a train");
    assert_eq!(isles.task(PERSONAL, 12).title, title);
    isles.sealed();

    // It would have been found, in the backup too, and what is Personal's at the new one.
    isles.there(PERSONAL, &["add", "--desk", "-t", annex.canary]);
    isles.there(annex, &["add", "--desk", "-t", PERSONAL.canary]);
    isles.backs_up();
    let places = ["disk", "backup", "clone of the backup"];
    let told = places.map(|place| format!("the {place} of personal has {}", annex.canary));
    let back = format!("the disk of the annex has {}", PERSONAL.canary);
    assert_eq!(isles.leaks(), [&told[..], &[back]].concat());
}

/// Case 14. A Home that is forgotten leaves nothing on the laptop, and what waits for it is not lost.
#[test]
fn case_14_a_forgotten_home_leaves_nothing_behind() {
    let isles = Isles::new();
    isles.ok(&["approve", "--key", "--home", WORK.name]);
    isles.reachable(false);
    isles.ok(&["edit", "work:T12", "-t", &WORK.says("on a train")]);
    let forget = ["home", "forget", WORK.name];
    isles.refused_unheard(&isles.outside(), &forget, "changes-waiting");
    isles.reachable(true);
    isles.ok(&["sync", "--home", WORK.name]);
    let personal = isles.slot(PERSONAL);
    let before = everything(&personal);
    isles.ok(&forget);
    let kept = everything(&isles.state());
    for word in &isles.joined[WORK.at()].marks {
        assert!(!has(&kept, word), "{word} is still on the laptop");
    }
    assert_eq!(everything(&personal), before);
    let task = ["list", "work:T12"];
    isles.refused_unheard(&isles.outside(), &task, "unknown-home");
    assert_eq!(isles.task(WORK, 12).title, WORK.says("on a train"));
    // Outside Git and in its own checkout the one that is left needs no name.
    let title = PERSONAL.says("goes on");
    isles.ok(&["add", "-t", &title]);
    assert!(isles.has(PERSONAL, &title) && !isles.has(WORK, &title));
    isles.ok(&["list"]);
    isles.ok(&["sync"]);
    isles.ok(&["status", "T12", "ready"]);
    let own = PERSONAL.says("at home");
    isles.ok_at(&isles.checkout(PERSONAL), &["add", "-t", &own]);
    assert_eq!(isles.scope(PERSONAL, &own), isles.scope(PERSONAL, TWIN));

    // Both clones have the same origin. Nothing of Work's reaches Personal without a choice.
    let former = isles.checkout(WORK);
    let title = PERSONAL.says("in the clone that was Work's");
    let before = tree(&isles.state());
    let why = isles.refused_unheard(&former, &["add", "-t", &title], "unknown-home");
    assert!(why.contains("--home personal"), "{why}");
    assert_eq!(tree(&isles.state()), before);
    isles.sealed();

    // Confirming tells Personal where the clone is, and it recognises it from then on.
    isles.ok_at(&former, &["add", "-t", &title, "--home", PERSONAL.name]);
    isles.ok_at(&former, &["list"]);
    assert_eq!(isles.scope(PERSONAL, &title), isles.scope(PERSONAL, TWIN));
    let told = ["wire", "disk", "slot"];
    let told = told.map(|place| format!("the {place} of personal has {}", WORK.canary));
    assert_eq!(isles.leaks(), told);
}

/// A single named Home opens on the desk until the person chooses to share a checkout.
#[test]
fn one_named_home_asks_before_it_hears_of_a_repository() {
    let isles = Isles::new();
    isles.ok(&["home", "forget", WORK.name]);
    let world = isles.world();
    let unknown = world.repository("laptop", NOBODYS, None);
    let plan = world.0.join("plan.json");
    let dialled = world.0.join("ssh-words");
    for (directory, label) in [(&unknown, "new"), (&isles.checkout(WORK), "clone")] {
        let items = json!([{"title": "on the desk", "project": null},
                           {"title": NOBODYS, "project": directory}]);
        std::fs::write(&plan, items.to_string()).expect("plan");
        let outside = isles.outside();
        for args in [
            &["add", "-t", NOBODYS, "-p", directory][..],
            &["list", "-p", directory],
            &["add", "--file", plan.to_str().expect("utf-8")],
        ] {
            isles.refused_unheard(&outside, args, "unknown-home");
        }
        isles.refused_unheard(directory, &["add", "-t", NOBODYS], "unknown-home");
        isles.refused_unheard(directory, &["list"], "unknown-home");
        let mut asks = isles.on_a_terminal(directory, &["capture"]);
        asks.read_until_shown(&[
            "Which Home is this for?",
            "The one you choose hears of this directory once you save.",
            "▸ personal",
            "Esc discards",
        ]);
        asks.send(b"\x1b");
        assert!(asks.wait_exit(WAIT).success());
        assert!(!dialled.exists(), "a cancelled capture called somebody");

        isles.opens_on_personals_desk(directory, label);
    }
    isles.sealed();
}

#[test]
fn one_named_home_checks_every_checkout_before_sending_a_plan() {
    let isles = Isles::new();
    isles.ok(&["home", "forget", WORK.name]);
    let world = isles.world();
    let known = isles.checkout(PERSONAL);
    let unknown = world.repository("laptop", "zzzz-unknown", None);
    assert!(known < unknown, "plans check paths in sorted order");
    isles.ok(&["list", "-p", &known]);
    let items = json!([{"title": "first", "project": known},
                       {"title": NOBODYS, "project": unknown}]);
    let plan = world.0.join("plan.json");
    std::fs::write(&plan, items.to_string()).expect("plan");
    let laptop = tree(&isles.state());
    let home = tree(&world.state(PERSONAL.machine));
    let args = ["add", "--file", plan.to_str().expect("utf-8")];
    isles.refused_unheard(&isles.outside(), &args, "unknown-home");
    assert_eq!(tree(&isles.state()), laptop);
    assert_eq!(tree(&world.state(PERSONAL.machine)), home);
    isles.sealed();
}

#[test]
fn one_named_home_keeps_a_broken_checkout_on_the_desk() {
    let isles = Isles::new();
    isles.ok(&["home", "forget", WORK.name]);
    let known = isles.checkout(PERSONAL);
    isles.ok_at(&known, &["list"]);
    let git = Path::new(&known).join(".git");
    std::fs::rename(&git, git.with_extension("saved")).expect("move Git metadata aside");
    std::fs::create_dir(git).expect("broken repository");
    isles.refused_unheard(&known, &["list"], "unknown-home");
    isles.opens_on_personals_desk(&known, "broken checkout");
    isles.sealed();
}

#[test]
fn one_named_home_opens_on_the_desk_without_a_copy() {
    let isles = Isles::new();
    isles.ok(&["home", "forget", WORK.name]);
    let unknown = isles.world().repository("laptop", NOBODYS, None);
    std::fs::remove_file(isles.slot(PERSONAL).join("mirror.json")).expect("remove copy");
    isles.refused_unheard(&unknown, &["list"], "home-unreadable");
    isles.opens_on_personals_desk(&unknown, "unknown checkout");
    isles.sealed();
}

/// Case 15. A machine with named Homes runs no agents, and one that runs agents gets no second Home.
#[test]
fn case_15_a_machine_with_named_homes_is_no_runner() {
    let isles = Isles::new();
    let before = tree(&isles.state());
    for args in [
        &["runner", "enroll"][..],
        &["runner", "start"],
        &["runner", "status"],
        &["runner", "project", "app"],
    ] {
        for side in SIDES {
            isles.refused_unheard(&isles.checkout(side), args, "named-homes");
        }
    }
    assert_eq!(tree(&isles.state()), before);

    isles.enrolls(PERSONAL);
    let runner = isles.world().state(PERSONAL.runner);
    let before = tree(&runner);
    let heard = isles.world().words_to(WORK.machine);
    let join = ["join", "--ssh", WORK.machine, "--home", WORK.name];
    refused(&isles.typing(PERSONAL.runner, &join, ""), "runner-enrolled");
    let name = ["home", "name", PERSONAL.name];
    refused(&isles.typing(PERSONAL.runner, &name, ""), "runner-enrolled");
    assert_eq!(tree(&runner), before);
    assert_eq!(isles.world().words_to(WORK.machine), heard);
    isles.sealed();
}

/// Case 16. The laptop has both boards and backs up neither. The machine with Personal's board pushes
/// that one, after all that went on beside it, and never a word of Work's.
#[test]
fn case_16_the_backup_of_personal_has_nothing_of_work() {
    let isles = Isles::new();
    // It is there and takes a push, so that only the laptop can be why it stays empty.
    let target = isles.world().0.join("laptop.git");
    std::fs::create_dir_all(&target).expect("a directory");
    let bare = ["init", "--quiet", "--bare", "--initial-branch=trunk"];
    let world = isles.world();
    world.git("laptop", target.to_str().expect("utf-8"), &bare);
    let got_nothing = || {
        for args in [
            &["rev-list", "--all"][..],
            &["for-each-ref"],
            &["cat-file", "--batch-all-objects", "--batch-check"],
        ] {
            let mut git = world.command("laptop", "git");
            let output = git.arg("-C").arg(&target).args(args).output().expect("git");
            assert!(output.status.success(), "{}", text(&output.stderr));
            assert_eq!(text(&output.stdout), "", "the laptop made a backup");
        }
    };
    let settings = format!("[[backup]]\nurl = {:?}\nevery = \"save\"\n", target);
    std::fs::write(isles.state().join("config.toml"), settings).expect("write");
    for side in SIDES {
        for args in [
            &["backup"][..],
            &["backup", "run", "--on", "save"],
            &["restore"],
        ] {
            let named = |home: &str| {
                let mut command = isles.world().ready("laptop", args);
                let output = command.env("TSK_HOME", home).output();
                got_nothing();
                refused(&output.expect("run tsk"), "home-only");
            };
            named(side.name);
            isles.refused_unheard(&isles.checkout(side), args, "home-only");
        }
    }
    let backup = isles.backs_up();

    // Everything at once: with and without a network, in both clones, a conflict, a window with both.
    for side in SIDES {
        let checkout = isles.checkout(side);
        isles.ok_at(&checkout, &["add", "-t", &side.says("online")]);
    }
    isles.reachable(false);
    for side in SIDES {
        let there = isles.checkout(side.other());
        isles.ok_at(
            &there,
            &["edit", &side.task("T12"), "-t", &side.says("mine")],
        );
        isles.there(side, &["edit", "T12", "-t", &side.says("theirs")]);
        isles.ok_at(&isles.checkout(side), &["add", "-t", &side.says("offline")]);
    }
    isles.reachable(true);
    let synced = isles.at(&isles.outside(), &["sync", "--all-homes"]);
    assert_eq!(synced.status.code(), Some(1), "{synced:?}");
    for side in SIDES {
        isles.ok(&["sync", "resolve", "1", "--keep-mine", "--home", side.name]);
        assert_eq!(isles.task(side, 12).title, side.says("mine"));
    }
    let mut all = isles.on_a_terminal(&isles.outside(), &["--home", "all"]);
    all.read_until_shown(&BOTH_DESKS);
    all.send(format!("/T11 {}\r\x13", WORK.canary).as_bytes());
    let started = HumanStatus::Started;
    all.read_until("started at work", || isles.status(WORK, 11) == started);
    quit(all);
    isles.sealed();

    got_nothing();
    let pushed = text(&isles.history(&backup));
    let commits = pushed
        .lines()
        .filter(|line| line.starts_with("tree "))
        .count();
    assert!(commits >= 2, "one before and one after: {commits}");
    for words in ["online", "offline", "mine", "theirs"] {
        // What was there only for a while need not be in a backup.
        let is_there = pushed.contains(&PERSONAL.says(words));
        assert_eq!(is_there, words != "theirs", "{words}");
    }
}

/// Case 17. Quick-add name completion stays strictly inside one Home (directly and from `All`),
/// hides `!b` on paired devices, makes zero ssh dials, and keeps `shift+H` switch-locked while
/// quick-add and its list are open.
#[test]
fn case_17_quick_add_name_list_stays_within_one_home() {
    let isles = Isles::new();
    for side in SIDES {
        let project_dir =
            isles
                .world()
                .repository(side.machine, &format!("{}-proj", side.canary), None);
        isles.there(
            side,
            &[
                "add",
                "-t",
                &side.says("completable"),
                "-p",
                &project_dir,
                "--thread",
                &format!("{}-thr", side.canary),
                "--assignee",
                &format!("{}-dev", side.canary),
            ],
        );
    }

    // Align wire marks to complete newline boundaries so a concurrent write cannot split a line.
    let wire_mark = |machine: &str| {
        let content = isles.world().words_to(machine);
        content
            .rsplit_once('\n')
            .map_or(0, |(whole, _)| whole.len() + 1)
    };

    // Every frame appended on an existing Home pipe during completion may only be a background
    // `watch` or `presence` heartbeat — never `branches`, `snapshot`, `add`, `list`, or `run`.
    let assert_only_heartbeats = |machine: &str, before_len: usize, forbid_canaries: bool| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let all = loop {
            let content = isles.world().words_to(machine);
            if content.len() >= before_len
                && (content.len() == before_len || content.ends_with('\n'))
            {
                break content;
            }
            if std::time::Instant::now() >= deadline {
                break content;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert!(
            all.len() >= before_len,
            "wire log for {machine} shrank below saved mark ({} < {before_len})",
            all.len()
        );
        let full_tail = &all[before_len..];
        for line in full_tail.lines().filter(|line| !line.trim().is_empty()) {
            let frame: Value = serde_json::from_str(line).unwrap_or_else(|err| {
                panic!("unexpected non-JSON wire line on {machine}: {line:?}: {err}")
            });
            let method = frame.get("method").and_then(Value::as_str);
            assert!(
                matches!(method, Some("watch" | "presence")),
                "unexpected RPC during completion on {machine}: {line}"
            );
        }
        if forbid_canaries {
            assert!(
                !full_tail.contains(PERSONAL.canary) && !full_tail.contains(WORK.canary),
                "unexpected canary on {machine} wire during completion: {full_tail}"
            );
        }
    };

    // 1) Directly on Personal: `!` hides `!b`, each token lists only Personal's names, `shift+H`
    // types into the draft instead of switching Homes, and zero new ssh dials run while completing.
    let mut board = isles.on_a_terminal(&isles.outside(), &["--home", PERSONAL.name]);
    board.read_until_shown(&["personal \u{25be}", &PERSONAL.says("errand 1")]);
    let dialled = isles.world().0.join("ssh-words");
    let work_wire_len = wire_mark(WORK.machine);
    let personal_wire_len = wire_mark(PERSONAL.machine);
    let _ = std::fs::remove_file(&dialled);

    board.send(b"+!");
    board.read_until_screen("lone ! token list hides !b", |rows| {
        let joined = rows.join("\n");
        joined.contains("!p project") && joined.contains("tab complete")
    });
    assert!(
        !board.shows("!b base branch"),
        "paired device must hide !b from the token menu"
    );
    // Press shift+H while quick-add completion is open: must stay on Personal, not open switcher.
    board.send(b"H");
    board.read_until_screen("shift+H typed into line", |rows| {
        let joined = rows.join("\n");
        joined.contains("!H") && joined.contains("personal \u{25be}")
    });
    // Backspace `!H` and check `!p `, `!t `, `!a `, `!w ` never show Work's canary.
    board.send(b"\x7f\x7f");
    for (token, expected) in [
        ("!p ", format!("{}-proj", PERSONAL.canary)),
        ("!t ", format!("{}-thr", PERSONAL.canary)),
        ("!a ", format!("{}-dev", PERSONAL.canary)),
        ("!w comp", PERSONAL.says("completable")),
    ] {
        board.send(token.as_bytes());
        board.read_until_screen(&format!("{token} lists personal only"), |rows| {
            let joined = rows.join("\n");
            joined.contains(&expected) && joined.contains("tab complete")
        });
        assert!(
            !board.shows(WORK.canary),
            "{token} leaked work canary onto personal completion"
        );
        // Clear the line (`ctrl+u`) for the next token.
        board.send(b"\x15");
    }
    assert!(
        !dialled.exists(),
        "autocompleting must make zero new ssh dials"
    );
    assert_only_heartbeats(WORK.machine, work_wire_len, true);
    assert_only_heartbeats(PERSONAL.machine, personal_wire_len, false);
    board.send(b"\x1b\x1b");
    quit(board);

    // 2) From All view after picking Personal: Work's names never open completion, Personal's do.
    let mut all = isles.on_a_terminal(&isles.outside(), &["--home", "all"]);
    all.read_until_shown(&[PERSONAL.name, WORK.name, &PERSONAL.says("errand 1")]);
    all.send(b"+");
    all.output_until("personal \u{b7} online");
    all.send(b"\r");
    all.output_until("add to personal");
    let work_wire_all = wire_mark(WORK.machine);
    let personal_wire_all = wire_mark(PERSONAL.machine);
    let _ = std::fs::remove_file(&dialled);

    for token in ["!p ", "!t ", "!a ", "!w "] {
        all.send(format!("{token}{}", WORK.canary).as_bytes());
        all.read_until_screen("work query typed", |rows| {
            rows.join("\n").contains(&format!("{token}{}", WORK.canary))
        });
        assert!(
            !all.shows("tab complete"),
            "All view quick-add for personal must not complete work's names for {token}"
        );
        all.send(b"\x15");

        all.send(format!("{token}{}", PERSONAL.canary).as_bytes());
        all.read_until_screen("personal query completes", |rows| {
            rows.join("\n").contains("tab complete")
        });
        all.send(b"\x15");
    }
    assert!(
        !dialled.exists(),
        "All view autocompleting must make zero new ssh dials"
    );
    assert_only_heartbeats(WORK.machine, work_wire_all, true);
    assert_only_heartbeats(PERSONAL.machine, personal_wire_all, false);
    all.send(b"\x1b\x1b");
    quit(all);
    isles.sealed();
}
