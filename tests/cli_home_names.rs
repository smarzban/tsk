//! A machine with several Homes, end to end: the real binary there, and a real `tsk serve --stdio`
//! for each Home behind a stand-in `ssh`. What counts is what each Home's own `tsk.json` says, and
//! what is in the files of the machine that joined them.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use serde_json::{json, Value};
use tsk_tui::domain::TaskScope;

use crate::cli_serve::Homes;
use crate::machines::{add, eventually, refused, said, text, WAIT};
use crate::pty::{scratch_root, Session};

/// A laptop, the Home `board` with the task `at home`, and the Home `office` with `at work`.
struct Two {
    homes: Homes,
}

impl Two {
    fn new() -> Self {
        let homes = Homes::new();
        std::fs::create_dir_all(homes.0 .0.join("office")).expect("office");
        for (machine, title) in [("board", "at home"), ("office", "at work")] {
            homes
                .0
                .change(machine, |state| add(state, title, TaskScope::Global));
        }
        Self { homes }
    }

    /// The laptop with `board` as its one Home, without a name.
    fn joined() -> Self {
        let two = Self::new();
        two.homes.paired("owner");
        two
    }

    /// The laptop with both: `board` is called `personal`, `office` is `work`.
    fn both() -> Self {
        let two = Self::joined();
        two.ok(&["home", "name", "personal"]);
        two.pair_office("work");
        two
    }

    fn pair_office(&self, name: &str) -> String {
        let code = self.homes.code_at("office", "laptop", "owner");
        let args = ["--ssh", "office", "--home", name];
        said(&self.homes.join(&args, &code), &args)
    }

    /// Run on the laptop, with `TSK_HOME` when `home` has a name for it.
    fn at(&self, home: Option<&str>, args: &[&str]) -> Output {
        let mut command = self.homes.0.ready("laptop", args);
        if let Some(home) = home {
            command.env("TSK_HOME", home);
        }
        command.stdin(Stdio::null()).output().expect("run tsk")
    }

    fn ok(&self, args: &[&str]) -> String {
        said(&self.at(None, args), args)
    }

    fn ok_at(&self, home: &str, args: &[&str]) -> String {
        said(&self.at(Some(home), args), args)
    }

    fn refused(&self, args: &[&str], code: &str) -> String {
        refused(&self.at(None, args), code)
    }

    fn state(&self) -> PathBuf {
        self.homes.0.state("laptop")
    }

    fn listed(&self) -> Vec<Value> {
        let listed = self.ok(&["home", "list", "--json"]);
        serde_json::from_str(&listed).expect("a JSON array")
    }

    /// Where the Home called `name` is on the laptop.
    fn slot(&self, name: &str) -> PathBuf {
        let list = std::fs::read(self.state().join("home.json")).expect("a list");
        let list: Value = serde_json::from_slice(&list).expect("JSON");
        let homes = list["homes"].as_array().expect("Homes");
        let home = homes.iter().find(|home| home["name"] == name);
        let slot = home.expect(name)["slot"].as_str().expect("a slot");
        self.state().join("homes").join(slot)
    }

    fn titles(&self, machine: &str) -> Vec<String> {
        let board = self.homes.0.load(machine);
        board.tasks().iter().map(|it| it.title.clone()).collect()
    }

    /// The laptop has no store, whatever was asked of it.
    fn no_store_here(&self) {
        for (path, _) in tree(&self.state()) {
            let name = path.file_name().expect("a name").to_string_lossy();
            assert!(
                !name.starts_with("tsk.json") || name == "tsk.json.lock",
                "{path:?}"
            );
        }
    }
}

/// Every file under `dir` and what is in it.
fn tree(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    for file in std::fs::read_dir(dir).expect("read") {
        let path = file.expect("file").path();
        match path.is_dir() {
            true => found.extend(tree(&path)),
            false => {
                found.insert(path.clone(), std::fs::read(&path).expect("read"));
            }
        }
    }
    found
}

/// The files in `dir` that say something: no locks.
fn names(dir: &Path) -> Vec<String> {
    let files = std::fs::read_dir(dir).expect("read").map(|file| {
        let file = file.expect("file").file_name();
        file.into_string().expect("utf-8")
    });
    let mut files: Vec<_> = files.filter(|name| !name.ends_with(".lock")).collect();
    files.sort();
    files
}

#[test]
fn a_second_home_is_joined_beside_the_first_and_each_keeps_its_own() {
    let two = Two::joined();
    two.ok(&["list"]);
    two.ok(&["approve", "--key"]);
    let before = tree(&two.state());
    let said = two.pair_office("work");
    let lines: Vec<_> = said.lines().collect();
    assert!(
        lines[0].starts_with("joined office-") || lines[0].starts_with("joined "),
        "{said}"
    );
    assert_eq!(lines[1], "this machine calls it work");
    assert!(
        lines[2].starts_with("the Home it had before is called "),
        "{said}"
    );

    // All that the first one had is where it is now, to the byte.
    let homes = two.listed();
    let first = homes.iter().find(|home| home["name"] != "work");
    let first = first.expect("the first")["name"].as_str().expect("a name");
    let slot = two.slot(first);
    let moved = ["home.json", "mirror.json", "owner-key.json"];
    for name in moved {
        let was = &before[&two.state().join(name)];
        assert_eq!(&std::fs::read(slot.join(name)).expect(name), was, "{name}");
    }
    assert_eq!(names(&two.state()), ["home.json", "homes"]);
    two.ok(&["home", "rename", first, "personal"]);
    assert_eq!(two.slot("personal"), slot, "a name moves nothing");

    // Neither is guessed, and what is said to one is said to that one only.
    for args in [
        &["list"][..],
        &["add", "-t", "whose?"],
        &["status", "T1", "started"],
        &["watch", "--once"],
        &["approve", "--key"],
        &["sync"],
        &["sync", "status"],
        &["capture"],
        &[],
    ] {
        let output = two.at(None, args);
        let said = text(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {said}");
        assert!(
            said.contains("this machine has several Homes (personal, work)"),
            "{said}"
        );
    }
    two.refused(&["add", "-t", "whose?"], "home-required");
    two.ok_at("personal", &["add", "-t", "water the plants"]);
    two.ok_at("work", &["add", "-t", "file the report"]);
    assert_eq!(two.titles("board"), ["at home", "water the plants"]);
    assert_eq!(two.titles("office"), ["at work", "file the report"]);
    let listed = two.ok_at("work", &["list"]);
    assert!(
        listed.contains("at work") && !listed.contains("at home"),
        "{listed}"
    );
    let unknown = refused(
        &two.at(Some("wrok"), &["add", "-t", "lost"]),
        "unknown-home",
    );
    assert!(
        unknown.contains("this machine has personal, work"),
        "{unknown}"
    );

    // Each has a key of its own, and the first one's is the one it had.
    let key = |home: &str| two.ok_at(home, &["approve", "--key"]);
    let (personal, work) = (key("personal"), key("work"));
    assert_ne!(personal, work);
    let now = std::fs::read(slot.join("owner-key.json")).expect("key");
    assert_eq!(now, before[&two.state().join("owner-key.json")]);
    assert!(!two.state().join("owner-key.json").exists());
    two.no_store_here();
}

/// The default one is only noted: a command in a repository of the other would tell it of that.
#[test]
fn the_default_home_stands_in_for_none_yet() {
    let two = Two::both();
    let is_default = || {
        let homes = two.listed();
        let mut default = homes.iter().filter(|home| home["default"] == true);
        default.next().map(|home| home["name"].clone())
    };
    assert_eq!(is_default(), None, "no Home becomes it by itself");
    assert_eq!(
        two.ok(&["home", "default", "work"]),
        "work is the default Home\n"
    );
    assert_eq!(is_default(), Some(json!("work")));
    two.refused(&["add", "-t", "whose?"], "home-required");
    two.refused(&["home", "default", "cellar"], "unknown-home");
    two.ok(&["home", "default", "--clear"]);
    assert_eq!(is_default(), None);
}

#[test]
fn what_waited_without_home_gets_there_after_it_got_a_name() {
    let two = Two::joined();
    two.ok(&["list"]);
    two.homes.0.reachable(false);
    let added = two.ok(&["add", "-t", "made on a train", "--json"]);
    let added: Value = serde_json::from_str(&added).expect("JSON");
    let handle = added["handle"].as_str().expect("a handle").to_string();
    two.ok(&["home", "name", "personal"]);
    let homes = two.listed();
    assert_eq!(
        (&homes[0]["name"], &homes[0]["waiting"]),
        (&json!("personal"), &json!(1))
    );
    // It is still there without Home, by the name it was given.
    assert!(two.ok(&["list", &handle]).contains("made on a train"));
    let waits = two.refused(&["home", "forget", "personal"], "changes-waiting");
    assert!(waits.contains("TSK_HOME=personal"), "{waits}");
    two.homes.0.reachable(true);
    let sent = two.ok(&["sync"]);
    assert!(sent.contains(&format!("{handle} is T2")), "{sent}");
    assert_eq!(two.titles("board"), ["at home", "made on a train"]);
    two.no_store_here();
}

#[test]
fn a_home_is_never_here_twice() {
    let two = Two::both();
    let code = || two.homes.code_at("office", "laptop-2", "owner");
    // By the address that leads there already no code is used up.
    let same = two.homes.join(&["--ssh", "office", "--home", "office"], "");
    let said = refused(&same, "home-exists");
    assert!(said.contains("calls it work"), "{said}");
    // By another one only Home can tell that it is the same.
    let tsk = two.homes.0 .0.join("remote-bin/tsk");
    let other_way = ["--ssh", "office", "--tsk", tsk.to_str().expect("utf-8")];
    let again = two
        .homes
        .join(&[&other_way[..], &["--home", "office"]].concat(), &code());
    let said = refused(&again, "home-exists");
    assert!(said.contains("tsk serve revoke laptop-2"), "{said}");
    assert_eq!(two.listed().len(), 2);
    // A name that is here is another way to that Home, if it leads there.
    let added = two
        .homes
        .join(&[&other_way[..], &["--home", "work"]].concat(), "");
    assert!(crate::machines::said(&added, &["join"]).contains("leads to"));
    let taken = two
        .homes
        .join(&["--ssh", "office", "--home", "personal"], "");
    let said = refused(&taken, "home-exists");
    assert!(
        said.contains("the Home called personal here is not the one"),
        "{said}"
    );
    // Without a name it is not guessed which of them it is for.
    refused(&two.homes.join(&["--ssh", "office"], ""), "home-required");
    assert_eq!(two.titles("office"), ["at work"]);
    two.ok_at("work", &["list"]);
}

/// A code that is refused changes nothing: the first Home keeps its place, without a name.
#[test]
fn a_join_that_fails_leaves_the_machine_as_it_was() {
    let two = Two::joined();
    let before = names(&two.state());
    two.homes.code_at("office", "laptop", "owner");
    let wrong = two.homes.join(
        &["--ssh", "office", "--home", "work"],
        "0000-0000-0000-0000-0000-0000-0000",
    );
    assert_eq!(wrong.status.code(), Some(1), "{}", text(&wrong.stderr));
    assert_eq!(names(&two.state()), before);
    assert_eq!(two.listed()[0]["name"], Value::Null);
    two.ok(&["list"]);
}

#[test]
fn a_forgotten_home_leaves_nothing_here() {
    let two = Two::both();
    two.ok_at("work", &["approve", "--key"]);
    let slot = two.slot("work");
    let said = two.ok(&["home", "forget", "work"]);
    assert!(said.contains("tsk serve revoke laptop"), "{said}");
    assert!(!slot.exists());
    // The one that is left is the only one again.
    assert!(two.ok(&["list"]).contains("at home"));
    refused(&two.at(Some("work"), &["list"]), "unknown-home");
    two.ok(&["home", "forget", "personal"]);
    assert_eq!(two.ok(&["home", "list"]), "no Homes\n");
    assert_eq!(names(&two.state()), [""; 0]);
    two.refused(&["home", "forget", "personal"], "not-joined");
}

#[test]
fn what_belongs_to_the_boards_own_machine_is_refused_with_every_home() {
    let two = Two::both();
    let config = "[board]\nme = \"sam\"\n\n[[backup]]\nurl = \"/nowhere/at/all.git\"\n";
    std::fs::write(two.state().join("config.toml"), config).expect("write");
    let before = tree(&two.state());
    for args in [
        &["backup"][..],
        &["backup", "run", "--on", "save"],
        &["restore"],
        &["trash", "restore", "T1"],
        &["dispatch", "T1"],
        &["clean", "T1"],
        &["list", "--deleted"],
    ] {
        two.refused(args, "home-only");
        refused(&two.at(Some("work"), args), "home-only");
    }
    two.refused(&["serve", "devices"], "not-the-home");
    two.refused(&["serve", "--stdio"], "not-the-home");
    for args in [
        &["runner", "enroll"][..],
        &["runner", "start"],
        &["runner", "status"],
    ] {
        two.refused(args, "named-homes");
    }
    assert_eq!(tree(&two.state()), before);

    // Nor does a command write anything of a Home where a backup of this machine would find it.
    two.ok_at("work", &["add", "-t", "file the report"]);
    let now = std::fs::read_to_string(two.state().join("config.toml")).expect("config");
    assert_eq!(now, config);
    two.no_store_here();
}

/// A pin says which Home is meant. Where that one is not, nothing else is.
#[test]
fn a_pinned_command_never_falls_back_to_a_board_of_this_machine() {
    let two = Two::new();
    let add_one = ["add", "-t", "meant for work", "--desk"];
    for args in [
        &add_one[..],
        &["list"],
        &["trash", "restore", "T1"],
        &["sync"],
        &[],
    ] {
        let output = two.at(Some("work"), args);
        let said = text(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {said}");
        assert!(
            said.contains("TSK_HOME is work, and this machine has joined no Home"),
            "{said}"
        );
    }
    assert!(!two.state().join("tsk.json").exists());
    two.ok(&["add", "-t", "mine", "--desk"]);
    refused(&two.at(Some("work"), &add_one), "unknown-home");
    assert_eq!(two.titles("laptop"), ["mine"]);
    // A machine with that board joins nothing, by whatever name.
    let code = two.homes.code_at("office", "laptop", "owner");
    let join = ["--ssh", "office", "--home", "work"];
    refused(&two.homes.join(&join, &code), "has-a-board");
    assert_eq!(two.titles("laptop"), ["mine"]);

    let two = Two::joined();
    let said = refused(&two.at(Some("work"), &["add", "-t", "x"]), "unknown-home");
    assert!(said.contains("tsk home name"), "{said}");
    assert_eq!(two.titles("board"), ["at home"]);
}

#[test]
fn a_machine_that_runs_agents_keeps_its_one_home_without_a_name() {
    let two = Two::joined();
    let args = ["serve", "pair", "--name", "laptop", "--runner"];
    let root = two.homes.0 .0.join("board");
    let shown = crate::pty::run_with_tty_stdin_and_piped_output(&root, &root, &args, 24, 80);
    let shown = said(&shown, &args);
    let code = shown.lines().find(|line| line.starts_with("  "));
    let mut enroll = two.homes.0.ready("laptop", &["runner", "enroll"]);
    let enroll = enroll
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut enroll = enroll.spawn().expect("run tsk");
    let mut stdin = enroll.stdin.take().expect("stdin");
    writeln!(stdin, "{}", code.expect("a code").trim()).expect("type");
    drop(stdin);
    said(
        &enroll.wait_with_output().expect("end"),
        &["runner", "enroll"],
    );

    let before = names(&two.state());
    two.refused(&["home", "name", "personal"], "runner-enrolled");
    let join = ["--ssh", "office", "--home", "work"];
    refused(&two.homes.join(&join, ""), "runner-enrolled");
    assert_eq!(names(&two.state()), before);
    two.ok(&["runner", "status"]);
}

/// The settings of the machine hold for the board of each of its Homes.
#[test]
fn the_board_opens_on_the_home_that_is_named() {
    let two = Two::both();
    let there = two.homes.0 .0.join("laptop");
    let (home, state) = (there.join("home"), there.join("state"));
    std::fs::write(
        state.join("config.toml"),
        "[board]\ncolumns = \"nonsense\"\n",
    )
    .expect("write");
    let path = format!("{}:/usr/bin:/bin", two.homes.0 .0.join("bin").display());
    let envs = [
        ("HOME", home.as_os_str()),
        ("TSK_STATE_DIR", state.as_os_str()),
        ("PATH", path.as_ref()),
        ("TSK_HOME", "work".as_ref()),
    ];
    let mut board = Session::spawn(scratch_root("named"), &home, &[], &envs, 30, 100);
    board.output_until("at work");
    board.send(b"+");
    board.output_until("add to");
    board.send(b"typed at work\r");
    let typed = || two.titles("office").contains(&"typed at work".to_string());
    eventually("saved at the office", typed);
    board.send(b"\x11");
    assert!(board.wait_exit(WAIT).success());
    assert_eq!(two.titles("board"), ["at home"]);
    two.no_store_here();
}
