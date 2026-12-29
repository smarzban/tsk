//! Which Homes a machine has, and that nothing of one is lost or mixed up on the way to a name.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::mpsc::channel;
use std::thread;

use serde_json::{json, Value};

use super::*;
use crate::agents::CONFIG_TEMP_PREFIX;
use crate::domain::DomainState;
use crate::runner::tests::TempDir;
use crate::signing::OwnerKey;
use crate::spool::{enqueue, read_all_waiting, read_spool, Link, NewChange};
use crate::store::StoreError;

fn credentials(host: &str) -> HomeCredentials {
    let home = json!({
        "version": VERSION,
        "home_id": format!("{host}-1a2b3c4d"),
        "board_generation": Uuid::new_v4(),
        "device_id": Uuid::new_v4(),
        "name": "laptop",
        "urls": [format!("https://{host}.example.ts.net:18443")],
        "ssh": null,
        "token": "ab".repeat(32),
    });
    serde_json::from_value(home).expect("credentials")
}

fn name(text: &str) -> HomeName {
    HomeName::parse(text).expect("a name")
}

fn code<T: std::fmt::Debug>(result: Result<T, HomesError>) -> &'static str {
    match result.expect_err("refused") {
        HomesError::Refused { code, .. } => code,
        HomesError::HasBoard => "has-a-board",
        HomesError::Io(error) => panic!("{error}"),
    }
}

fn locked<T>(
    dir: &TempDir,
    body: impl FnOnce(&LockedRoot<'_>) -> Result<T, HomesError>,
) -> Result<T, HomesError> {
    ClientRoot::new(&dir.0).locked(body)
}

fn join(dir: &TempDir, called: &str, home: &HomeCredentials) -> Option<HomeName> {
    locked(dir, |homes| homes.keep(&Target::New(name(called)), home)).expect("join")
}

fn enqueue_one(dir: &Path, home: &HomeCredentials, text: &str) -> io::Result<Option<()>> {
    let made = enqueue(dir, &Link::of(home), |_| {
        let change = NewChange {
            change: json!({ "reply": text }),
            base: Vec::new(),
            tasks: Vec::new(),
            names: vec![("L-a3f2".into(), Uuid::nil())],
        };
        Ok::<_, ()>(((), Some(change)))
    });
    Ok(made?.map(|made| made.expect("made")))
}

/// Everything in `dir` but the locks, by name.
fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let files = fs::read_dir(dir).expect("directory").map(|file| {
        let file = file.expect("file");
        (file.file_name().to_string_lossy().into_owned(), file.path())
    });
    files
        .filter(|(name, path)| !name.ends_with(".lock") && path.is_file())
        .map(|(name, path)| (name, fs::read(path).expect("read")))
        .collect()
}

/// A machine with one Home that has no name, and with everything that a Home can leave there.
fn one_home() -> (TempDir, HomeCredentials, BTreeMap<String, Vec<u8>>) {
    let dir = TempDir::new("homes");
    let before = credentials("old");
    write_home(&dir.0, &before).expect("write");
    enqueue_one(&dir.0, &before, "from before").expect("write");
    let home = credentials("devbox");
    write_home(&dir.0, &home).expect("write");
    // The outbox of the one before is set aside.
    enqueue_one(&dir.0, &home, "waits").expect("write");
    OwnerKey::read_or_make(&dir.0).expect("key");
    for file in ["mirror.json", "refusal.json", "retry.json"] {
        // Whatever is in there moves as it is, also what no tsk can read.
        fs::write(dir.0.join(file), [b"{ \xff ", file.as_bytes()].concat()).expect("write");
    }
    let mut had = files(&dir.0);
    assert_eq!(had.len(), 8, "{:?}", had.keys());
    fs::write(dir.0.join("config.toml"), "[board]\n").expect("write");
    fs::write(dir.0.join("update.json"), "{}").expect("write");
    had.remove(HOME_FILE);
    (dir, home, had)
}

fn is_moved(dir: &TempDir, called: &str, home: &HomeCredentials, had: &BTreeMap<String, Vec<u8>>) {
    let root = ClientRoot::new(&dir.0);
    let found = root.resolve(Some(called)).expect("read").expect("a Home");
    assert_eq!(&found.credentials, home);
    let mut there = files(&found.home_dir);
    assert!(there.remove(HOME_FILE).is_some());
    assert_eq!(&there, had);
    let left: Vec<_> = files(&dir.0).into_keys().collect();
    assert_eq!(left, ["config.toml", HOME_FILE, "update.json"]);
    assert!(!dir.0.join(HOMES_DIR).join(PENDING_FILE).exists());
}

#[test]
fn a_name_is_a_short_word_that_means_nothing_else() {
    for good in [
        "a",
        "work",
        "personal-2",
        "abcdefghijklmnop",
        "com",
        "com10",
        "lpt0",
    ] {
        assert_eq!(name(good).as_str(), good);
    }
    let reserved = ["all", "local", "task", "agent", "other", "you"];
    let devices = ["con", "prn", "aux", "nul", "com1", "com9", "lpt1", "lpt9"];
    let shapes = [
        "",
        "2nd",
        "-a",
        "Work",
        "a b",
        "a/b",
        "..",
        "wörk",
        "abcdefghijklmnopq",
    ];
    for bad in reserved.iter().chain(&devices).chain(&shapes) {
        assert!(HomeName::parse(bad).is_err(), "{bad}");
        let stored = serde_json::from_value::<HomeName>(json!(bad));
        assert!(stored.is_err(), "{bad}");
    }
}

#[test]
fn a_home_without_a_name_is_called_after_its_host() {
    let called = |host: &str, taken: &[&HomeName]| {
        HomeName::of_host(&credentials(host).home_id, taken).to_string()
    };
    assert_eq!(called("devbox", &[]), "devbox");
    assert_eq!(called("2nd-floor", &[]), "nd-floor");
    assert_eq!(
        called("a-very-long-host-name-here", &[]),
        "a-very-long-host"
    );
    assert_eq!(called("9", &[]), "home");
    assert_eq!(called("local", &[]), "home");
    assert_eq!(called("devbox", &[&name("devbox")]), "home");
    assert_eq!(called("home", &[&name("home")]), "home-2");
}

#[test]
fn one_home_without_a_name_stays_where_it_is() {
    let (dir, home, had) = one_home();
    let root = ClientRoot::new(&dir.0);
    let found = root.resolve(None).expect("read").expect("a Home");
    assert_eq!((found.name, found.credentials), (None, home));
    assert_eq!((&found.home_dir, &found.machine_dir), (&dir.0, &dir.0));
    assert!(files(&dir.0).len() > had.len());
    assert!(!dir.0.join(HOMES_DIR).exists());
    // One that is asked for by name is not taken for it.
    assert_eq!(code(root.resolve(Some("work"))), "unknown-home");
}

#[test]
fn a_name_takes_everything_of_the_home_along_and_nothing_of_the_machine() {
    let (dir, home, had) = one_home();
    locked(&dir, |homes| homes.name(&name("personal"))).expect("name");
    is_moved(&dir, "personal", &home, &had);
    let only = ClientRoot::new(&dir.0).resolve(None).expect("read");
    let only = only.expect("the only one is found without its name");
    assert_eq!(only.machine_dir, dir.0);
    assert_eq!(
        code(locked(&dir, |homes| homes.name(&name("again")))),
        "has-a-name"
    );
}

/// What a crash leaves at each point, as the files say it.
#[test]
fn a_change_that_was_cut_short_is_finished_or_taken_back() {
    // Before `home.json` lists the copy, the files in the state directory are what counts.
    let (dir, home, _) = one_home();
    let slot = Uuid::new_v4();
    let root = ClientRoot::new(&dir.0);
    let staged = locked(&dir, |homes| {
        homes.note(Change::Name { slot })?;
        let to = homes.make_slot(slot)?;
        write_home(&to, &home)?;
        fs::write(to.join("outbox.jsonl"), "half")?;
        Ok(to)
    });
    let staged = staged.expect("stage");
    let made = enqueue_one(&dir.0, &home, "made after the crash").expect("write");
    assert_eq!(made, Some(()));
    let had = files(&dir.0);
    let found = root.resolve(None).expect("read").expect("a Home");
    assert_eq!((found.name, found.home_dir), (None, dir.0.clone()));
    assert!(!staged.exists() && !dir.0.join(HOMES_DIR).exists());
    assert!(had.contains_key("outbox.jsonl") && had.contains_key("aliases.json"));
    assert_eq!(files(&dir.0), had);

    // After it, the copy is, and what is left beside it goes.
    let (dir, home, had) = one_home();
    let root = ClientRoot::new(&dir.0);
    locked(&dir, |homes| {
        let left = files(&dir.0);
        homes.name(&name("personal"))?;
        let Paired::Named(registry) = homes.paired()? else {
            panic!("it has a name");
        };
        let slot = registry.homes[0].slot;
        homes.note(Change::Name { slot })?;
        for (file, was) in left.iter().filter(|(file, _)| had.contains_key(*file)) {
            fs::write(dir.0.join(file), was)?;
        }
        Ok(())
    })
    .expect("name");
    assert!(dir.0.join(OWNER_KEY_FILE).exists());
    root.paired().expect("read");
    is_moved(&dir, "personal", &home, &had);

    // A new Home that never got into the list is gone, and the others are not.
    let slot = Uuid::new_v4();
    let staged = locked(&dir, |homes| {
        homes.note(Change::Join { slot })?;
        let to = homes.make_slot(slot)?;
        write_home(&to, &credentials("office"))?;
        Ok(to)
    });
    root.paired().expect("read");
    assert!(!staged.expect("stage").exists());
    is_moved(&dir, "personal", &home, &had);
}

/// A write that was killed leaves the file it began. That is no Home, and it goes with the next change.
#[test]
fn a_file_that_was_never_finished_is_no_home() {
    let dir = TempDir::new("temp");
    let homes = dir.0.join(HOMES_DIR);
    fs::create_dir(&homes).expect("homes");
    let left = homes.join(format!("{CONFIG_TEMP_PREFIX}1.2.3"));
    fs::write(&left, "{").expect("write");
    let root = ClientRoot::new(&dir.0);
    assert_eq!(root.paired().expect("read"), Paired::No);
    join(&dir, "work", &credentials("office"));
    assert!(!left.exists());
    fs::write(&left, "{").expect("write");
    locked(&dir, |homes| homes.forget("work")).expect("forget");
    assert!(!homes.exists());
    TaskStore::new(&dir.0)
        .save(&DomainState::new())
        .expect("a board");
}

/// A file is where the directory should be: the Home stays where it was, and gets its name once it can.
#[test]
fn a_conversion_that_cannot_write_loses_nothing() {
    let (dir, home, had) = one_home();
    let before = files(&dir.0);
    let obstacle = dir.0.join(HOMES_DIR);
    fs::write(&obstacle, "in the way").expect("write");
    let named = locked(&dir, |homes| homes.name(&name("personal")));
    assert!(matches!(named, Err(HomesError::Io(_))), "{named:?}");
    fs::remove_file(&obstacle).expect("remove");
    assert_eq!(files(&dir.0), before);
    let root = ClientRoot::new(&dir.0);
    let found = root.resolve(None).expect("read").expect("a Home");
    assert_eq!((found.name, found.home_dir), (None, dir.0.clone()));
    locked(&dir, |homes| homes.name(&name("personal"))).expect("name");
    is_moved(&dir, "personal", &home, &had);
}

/// Whoever queues a change either is in the copy, or is told that the Home moved.
#[test]
fn a_change_queued_during_the_conversion_is_never_lost() {
    let (dir, home, _) = one_home();
    let (told, hears) = channel();
    let first = thread::scope(|scope| {
        for writer in 0..4 {
            let (told, home, dir) = (told.clone(), &home, &dir.0);
            scope.spawn(move || {
                for n in 0..50 {
                    let text = format!("{writer}-{n}");
                    match enqueue_one(dir, home, &text) {
                        Ok(made) => made.expect("the Home it has"),
                        Err(error) => {
                            assert!(error.to_string().contains("have names now"), "{error}");
                            return;
                        }
                    }
                    told.send(text).expect("send");
                }
            });
        }
        drop(told);
        let first = hears.recv().expect("one was queued");
        locked(&dir, |homes| homes.name(&name("personal"))).expect("name");
        first
    });
    let found = ClientRoot::new(&dir.0).resolve(None).expect("read");
    let spool = read_spool(&found.expect("a Home").home_dir).expect("read");
    let spool = spool.expect("a link");
    let kept: Vec<_> = spool.outbox.undelivered().collect();
    for text in [first].into_iter().chain(hears) {
        let is_it = |change: &&&spool::QueuedChange| change.change["reply"] == json!(text);
        assert_eq!(kept.iter().filter(is_it).count(), 1, "{text}");
    }
    assert!(!dir.0.join("outbox.jsonl").exists());
}

/// The one that is second to a lock makes no key of its own where its Home was.
#[test]
fn no_key_is_made_where_a_named_home_was() {
    let (dir, ..) = one_home();
    locked(&dir, |homes| homes.name(&name("personal"))).expect("name");
    assert!(OwnerKey::read_or_make(&dir.0).is_err());
    assert!(!dir.0.join(OWNER_KEY_FILE).exists());
}

#[test]
fn two_homes_share_nothing_and_neither_is_guessed() {
    let (dir, old, had) = one_home();
    let office = credentials("office");
    assert_eq!(join(&dir, "work", &office), Some(name("devbox")));
    is_moved(&dir, "devbox", &old, &had);
    let root = ClientRoot::new(&dir.0);
    let work = root.resolve(Some("work")).expect("read").expect("a Home");
    assert_eq!(work.credentials, office);
    assert_eq!(
        files(&work.home_dir).into_keys().collect::<Vec<_>>(),
        [HOME_FILE]
    );
    let key = |home: &str| {
        let home = root.resolve(Some(home)).expect("read").expect("a Home");
        OwnerKey::read_or_make(&home.home_dir)
            .expect("key")
            .public()
    };
    assert_ne!(key("work"), key("devbox"));
    enqueue_one(&work.home_dir, &office, "for work").expect("write");
    let personal = root.resolve(Some("devbox")).expect("read").expect("a Home");
    let spool = read_spool(&personal.home_dir)
        .expect("read")
        .expect("joined");
    assert_eq!(spool.outbox.undelivered().count(), 1);

    assert_eq!(code(root.resolve(None)), "home-required");
    assert_eq!(code(root.resolve(Some("home"))), "unknown-home");
    // Nor does one become the default by itself, or stand in for the one that has to be named.
    let default = || match root.paired().expect("read") {
        Paired::Named(registry) => registry.default,
        other => panic!("{other:?}"),
    };
    assert_eq!(default(), None);
    locked(&dir, |homes| homes.set_default(Some("work"))).expect("default");
    assert_eq!(default(), Some(name("work")));
    assert_eq!(code(root.resolve(None)), "home-required");
}

#[test]
fn no_name_and_no_home_is_there_twice() {
    let dir = TempDir::new("twice");
    let (office, attic) = (credentials("office"), credentials("attic"));
    assert_eq!(join(&dir, "work", &office), None);
    let keep = |target: Target, home: &HomeCredentials| {
        locked(&dir, |homes| homes.keep(&target, home).map(drop))
    };
    assert_eq!(code(keep(Target::New(name("work")), &attic)), "home-exists");
    assert_eq!(
        code(keep(Target::New(name("other-one")), &office)),
        "home-exists"
    );
    join(&dir, "attic", &attic);
    let rename = |old: &str, new: &str| locked(&dir, |homes| homes.rename(old, &name(new)));
    assert_eq!(code(rename("attic", "work")), "home-exists");
    assert_eq!(code(rename("cellar", "loft")), "unknown-home");
    locked(&dir, |homes| homes.set_default(Some("attic"))).expect("default");
    let root = ClientRoot::new(&dir.0);
    let before = root.resolve(Some("attic")).expect("read").expect("a Home");
    rename("attic", "loft").expect("rename");
    let after = root.resolve(Some("loft")).expect("read").expect("a Home");
    assert_eq!(after.home_dir, before.home_dir, "a name moves no files");
    let Paired::Named(registry) = root.paired().expect("read") else {
        panic!("they have names");
    };
    assert_eq!(registry.default, Some(name("loft")));
    // Pairing one anew does not make it the same as another.
    let work = registry.find("work").expect("work").clone();
    assert_eq!(
        code(keep(Target::Named(work.clone()), &attic)),
        "home-exists"
    );
    let moved = credentials("new-office");
    keep(Target::Named(work), &moved).expect("replace");
    let Paired::Named(registry) = root.paired().expect("read") else {
        panic!("they have names");
    };
    assert_eq!(registry.find("work").expect("work").home_id, moved.home_id);
}

#[test]
fn a_home_is_forgotten_only_when_nothing_is_lost_with_it() {
    let (dir, home, _) = one_home();
    join(&dir, "work", &credentials("office"));
    let forget = |home: &str| locked(&dir, |homes| homes.forget(home));
    let root = ClientRoot::new(&dir.0);
    let found = root.resolve(Some("devbox")).expect("read").expect("a Home");
    let slot = found.home_dir;
    assert_eq!(code(forget("cellar")), "unknown-home");
    assert_eq!(code(forget("devbox")), "changes-waiting");
    spool::delivered(&slot, &Link::of(&home), 2, &BTreeMap::new(), |_| {}).expect("write");
    // What an earlier pairing left counts too, and so does one that nobody can read.
    let (_, aside) = read_all_waiting(&slot).expect("read").expect("joined");
    assert_eq!(aside.len(), 1);
    assert_eq!(code(forget("devbox")), "changes-waiting");
    fs::write(slot.join(&aside[0].file), "{ damaged").expect("write");
    assert_eq!(code(forget("devbox")), "changes-waiting");
    fs::remove_file(slot.join(&aside[0].file)).expect("remove");
    locked(&dir, |homes| homes.set_default(Some("devbox"))).expect("default");
    assert_eq!(forget("devbox").expect("forget"), Some("laptop".into()));
    assert!(!slot.exists());
    let Paired::Named(registry) = root.paired().expect("read") else {
        panic!("one is left");
    };
    assert_eq!((registry.default, registry.homes.len()), (None, 1));

    // With the last one the machine has joined nothing, and may have a board.
    forget("work").expect("forget");
    assert_eq!(root.paired().expect("read"), Paired::No);
    assert!(!dir.0.join(HOMES_DIR).exists());
    TaskStore::new(&dir.0)
        .save(&DomainState::new())
        .expect("a board");
}

#[test]
fn no_board_is_made_on_a_joined_machine() {
    let refused = |dir: &Path, why: &str| {
        let store = TaskStore::new(dir);
        let is_joined = |error: &StoreError| matches!(error, StoreError::Joined { .. });
        let saved = store.save(&DomainState::new());
        assert!(saved.as_ref().is_err_and(is_joined), "{why}: {saved:?}");
        let merged = store.reload_merge_save(&mut DomainState::new());
        assert!(merged.as_ref().is_err_and(is_joined), "{why}: {merged:?}");
        assert!(store.ensure_board_generation().is_err(), "{why}");
        let document = crate::store::document_bytes(&DomainState::new()).expect("document");
        let restored = store.restore_document(&document, std::time::SystemTime::now());
        assert!(restored.is_err(), "{why}");
        assert!(!store.has_board(), "{why}");
    };
    let (dir, ..) = one_home();
    refused(&dir.0, "one Home");
    locked(&dir, |homes| homes.name(&name("personal"))).expect("name");
    refused(&dir.0, "a list");
    let root = ClientRoot::new(&dir.0);
    let slot = root.resolve(None).expect("read").expect("a Home").home_dir;
    refused(&slot, "a directory of a Home");
    // Without the list nobody knows which they are, and they are still there.
    fs::remove_file(dir.0.join(HOME_FILE)).expect("remove");
    refused(&dir.0, "homes/ alone");
    assert!(root.resolve(None).is_err() && root.is_joined().is_err());
}

/// Whichever gets the lock first, there is never a board beside a Home.
#[test]
fn joining_and_making_a_board_exclude_each_other() {
    for round in 0..40 {
        let dir = TempDir::new("race");
        let path = &dir.0;
        let (joined, saved) = thread::scope(|scope| {
            let joins = scope.spawn(|| {
                let office = credentials("office");
                locked(&dir, |homes| {
                    homes.keep(&Target::New(name("work")), &office)
                })
            });
            let saves = scope.spawn(|| {
                if round % 2 == 0 {
                    thread::yield_now();
                }
                TaskStore::new(path).save(&DomainState::new())
            });
            (joins.join().expect("join"), saves.join().expect("save"))
        });
        assert_ne!(joined.is_ok(), saved.is_ok(), "{joined:?} {saved:?}");
        assert_eq!(TaskStore::new(path).has_board(), saved.is_ok());
        let paired = ClientRoot::new(path).is_joined().expect("read");
        assert_eq!(paired, joined.is_ok());
    }
}

#[test]
fn a_machine_with_a_board_or_a_runner_gets_no_named_home() {
    let dir = TempDir::new("board");
    TaskStore::new(&dir.0)
        .save(&DomainState::new())
        .expect("a board");
    let work = |dir: &TempDir| {
        locked(dir, |homes| {
            homes.keep(&Target::New(name("work")), &credentials("office"))
        })
    };
    assert_eq!(code(work(&dir)), "has-a-board");
    assert!(!dir.0.join(HOME_FILE).exists() && !dir.0.join(HOMES_DIR).exists());

    let (dir, ..) = one_home();
    fs::write(dir.0.join(RUNNER_FILE), "{}").expect("write");
    let before = files(&dir.0);
    assert_eq!(code(work(&dir)), "runner-enrolled");
    let named = locked(&dir, |homes| homes.name(&name("personal")));
    assert_eq!(code(named), "runner-enrolled");
    assert_eq!(files(&dir.0), before);
}

/// An older tsk reads `home.json` as one Home's credentials. It has to fail, and not find none.
#[test]
fn an_older_tsk_refuses_the_list() {
    let (dir, ..) = one_home();
    join(&dir, "work", &credentials("office"));
    let list = fs::read(dir.0.join(HOME_FILE)).expect("read");
    assert!(serde_json::from_slice::<HomeCredentials>(&list).is_err());
    assert!(read_home(&dir.0).is_err());
    let list: Value = serde_json::from_slice(&list).expect("json");
    let keys: Vec<_> = list.as_object().expect("an object").keys().collect();
    assert_eq!(keys, ["default", "homes", "version"]);
    assert_eq!(
        (&list["version"], &list["default"]),
        (&json!(2), &Value::Null)
    );
    let keys: Vec<_> = list["homes"][0]
        .as_object()
        .expect("a Home")
        .keys()
        .collect();
    assert_eq!(keys, ["home_id", "name", "slot"]);
}

/// A list that someone edited says nothing rather than something wrong.
#[test]
fn a_list_that_is_ambiguous_is_refused() {
    let (dir, ..) = one_home();
    join(&dir, "work", &credentials("office"));
    let path = dir.0.join(HOME_FILE);
    let list: Value = serde_json::from_slice(&fs::read(&path).expect("read")).expect("json");
    let edits: [fn(&mut Value); 6] = [
        |list| list["homes"] = json!([]),
        |list| list["homes"][0]["name"] = json!("work"),
        |list| list["homes"][0]["slot"] = list["homes"][1]["slot"].clone(),
        |list| list["homes"][0]["home_id"] = list["homes"][1]["home_id"].clone(),
        |list| list["default"] = json!("cellar"),
        |list| list["homes"][0]["slot"] = json!("../../elsewhere"),
    ];
    for edit in edits {
        let mut list = list.clone();
        edit(&mut list);
        fs::write(&path, list.to_string()).expect("write");
        let paired = ClientRoot::new(&dir.0).paired();
        assert!(
            matches!(paired, Err(HomesError::Io(_))),
            "{list}: {paired:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn nobody_else_can_read_what_is_kept_of_a_home() {
    use std::os::unix::fs::PermissionsExt;
    fn check(path: &Path) {
        let mode = fs::metadata(path).expect("metadata").permissions().mode();
        assert_eq!(mode & 0o077, 0, "{}: {mode:o}", path.display());
        if path.is_dir() {
            for file in fs::read_dir(path).expect("read") {
                check(&file.expect("file").path());
            }
        }
    }
    let (dir, ..) = one_home();
    join(&dir, "work", &credentials("office"));
    check(&dir.0.join(HOMES_DIR));
    check(&dir.0.join(HOME_FILE));
}

type Hook = Box<dyn FnMut(&'static str) -> io::Result<()>>;

thread_local! {
    static AT: RefCell<Option<Hook>> = const { RefCell::new(None) };
    /// The steps of a change, and the directories that were synced between them.
    static DONE: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// What [`super::step`] is in tests: the hook of this thread may end the change there.
pub(super) fn step(at: &'static str) -> io::Result<()> {
    DONE.with_borrow_mut(|done| done.push(at.into()));
    // Out of its place meanwhile: a hook may come by another step.
    let Some(mut hook) = AT.take() else {
        return Ok(());
    };
    let done = hook(at);
    AT.set(Some(hook));
    done
}

pub(super) fn synced(dir: &Path) {
    let name = dir.file_name().expect("a name").to_string_lossy();
    DONE.with_borrow_mut(|done| done.push(format!("synced {name}")));
}

/// Run `body` with `hook` at each of its steps.
fn with_hook<T>(
    hook: impl FnMut(&'static str) -> io::Result<()> + 'static,
    body: impl FnOnce() -> T,
) -> T {
    AT.set(Some(Box::new(hook)));
    let done = body();
    AT.set(None);
    done
}

/// Run `body`, cut off after its step `last`, counted from none. The step it was, unless it had fewer.
fn cut_after<T>(last: usize, body: impl FnOnce() -> T) -> (Option<&'static str>, T) {
    let cut = Rc::new(Cell::new(None));
    let (at_cut, mut steps) = (cut.clone(), 0);
    let hook = move |at| {
        steps += 1;
        if steps <= last {
            return Ok(());
        }
        // Nothing runs after a crash, also no step that would come later.
        at_cut.set(at_cut.get().or(Some(at)));
        Err(io::Error::other("cut off"))
    };
    let done = with_hook(hook, body);
    (cut.get(), done)
}

fn copy_all(from: &Path, to: &Path) {
    for file in fs::read_dir(from).expect("read") {
        let file = file.expect("file");
        let to = to.join(file.file_name());
        match file.path().is_dir() {
            true => {
                fs::create_dir(&to).expect("directory");
                copy_all(&file.path(), &to);
            }
            false => drop(fs::copy(file.path(), to).expect("copy")),
        }
    }
}

type Kept = BTreeMap<Option<String>, BTreeMap<String, Vec<u8>>>;

/// What is kept of each Home, by its name. Checks that nothing else is there.
fn kept(dir: &TempDir) -> Kept {
    let root = ClientRoot::new(&dir.0);
    let homes = match root.paired().expect("read") {
        Paired::No => Vec::new(),
        Paired::Unnamed(_) => vec![(None, dir.0.clone())],
        Paired::Named(registry) => {
            let homes = registry.homes.iter().map(|home| {
                let found = root.at(home).expect("a whole Home");
                (Some(home.name.to_string()), found.home_dir)
            });
            homes.collect()
        }
    };
    let homes_dir = dir.0.join(HOMES_DIR);
    let mut left: Vec<_> = fs::read_dir(&homes_dir).into_iter().flatten().collect();
    left.retain(|file| {
        let path = file.as_ref().expect("file").path();
        !homes.iter().any(|(_, dir)| *dir == path)
    });
    assert!(left.is_empty(), "{left:?}");
    if homes.iter().all(|(name, _)| name.is_some()) {
        assert!(!files(&dir.0)
            .keys()
            .any(|name| spool::is_kept_of_a_home(name)));
        assert!(!dir.0.join(OWNER_KEY_FILE).exists());
    }
    homes
        .into_iter()
        .map(|(name, dir)| (name, files(&dir)))
        .collect()
}

fn slot_of(dir: &TempDir, called: &str) -> HomeSlot {
    let Paired::Named(registry) = ClientRoot::new(&dir.0).paired().expect("read") else {
        panic!("they have names");
    };
    registry.find(called).expect(called).clone()
}

/// `devbox` with nothing that waits, and `work` with a key of its own.
fn two_homes() -> (TempDir, HomeCredentials, HomeCredentials) {
    let (dir, home, _) = one_home();
    let office = credentials("office");
    join(&dir, "work", &office);
    let work = ClientRoot::new(&dir.0).slot_dir(slot_of(&dir, "work").slot);
    OwnerKey::read_or_make(&work).expect("key");
    (dir, home, office)
}

/// Every change is cut off at every step it has. What is there then is all of what was before, or all
/// of what should be, and nothing beside it.
#[test]
fn a_change_that_is_cut_off_anywhere_is_whole_or_was_never_made() {
    let unnamed = one_home().0;
    let named = two_homes().0;
    let last = TempDir::new("last");
    join(&last, "work", &credentials("office"));
    let (attic, cellar) = (credentials("attic"), credentials("cellar"));
    let change = |dir: &TempDir, op: &str| {
        let work = (op == "replace").then(|| slot_of(dir, "work"));
        locked(dir, |homes| match op {
            "name" => homes.name(&name("personal")),
            "join" => homes.keep(&Target::New(name("attic")), &attic).map(drop),
            "replace" => homes
                .keep(&Target::Named(work.expect("work")), &cellar)
                .map(drop),
            _ => homes.forget("work").map(drop),
        })
    };
    let changes = [
        ("name", &unnamed),
        ("join", &unnamed),
        ("join", &named),
        ("replace", &named),
        ("forget", &named),
        ("forget", &last),
    ];
    for (op, start) in changes {
        let copy = || {
            let dir = TempDir::new("cut");
            copy_all(&start.0, &dir.0);
            dir
        };
        let (before, whole) = (kept(start), copy());
        change(&whole, op).expect(op);
        let after = kept(&whole);
        // A name for the Home that had none is whole by itself, also when a join gave it.
        let mut halfway = after.clone();
        halfway.remove(&Some("attic".into()));
        let mut cuts = Vec::new();
        loop {
            let dir = copy();
            let (Some(at), done) = cut_after(cuts.len(), || change(&dir, op)) else {
                break;
            };
            assert!(done.is_err(), "{op} went on after {at}");
            let now = kept(&dir);
            let is_whole = now == before || now == after || now == halfway;
            assert!(is_whole, "{op} cut after {at}: {:?}", now.keys());
            assert!(at != "listed" || now != before, "{op} is made by then");
            cuts.push(at);
        }
        assert!(
            cuts.contains(&"noted") && cuts.contains(&"listed"),
            "{op}: {cuts:?}"
        );
    }
}

/// Whoever wanted to keep a change or to make a key as the Home went, is told so or comes in time to
/// hold it back. Neither is there and gone.
#[test]
fn nothing_is_kept_of_a_home_that_is_being_forgotten() {
    type Leave<'a> = &'a dyn Fn(&TempDir) -> Result<Option<String>, HomesError>;
    let forget = |dir: &TempDir| locked(dir, |homes| homes.forget("work"));
    let cellar = credentials("cellar");
    let replace = |dir: &TempDir| {
        let work = slot_of(dir, "work");
        let done = locked(dir, |homes| homes.keep(&Target::Named(work), &cellar));
        done.map(|_| None)
    };
    let ops: [Leave; 2] = [&forget, &replace];
    for run in ops {
        let (dir, _, office) = two_homes();
        let slot = ClientRoot::new(&dir.0).slot_dir(slot_of(&dir, "work").slot);
        fs::remove_file(slot.join(OWNER_KEY_FILE)).expect("remove");
        let (told, hears) = channel();
        let (at, home) = (slot.clone(), office.clone());
        let keeps: [fn(&Path, &HomeCredentials) -> bool; 2] = [
            |dir, home| matches!(enqueue_one(dir, home, "too late"), Ok(Some(()))),
            |dir, home| OwnerKey::read_or_make_of(dir, &home.home_id).is_ok(),
        ];
        let hook = move |step| {
            for keep in keeps {
                match step {
                    // They find the Home, and wait for its locks until those are free.
                    "noted" => {
                        let (told, at, home) = (told.clone(), at.clone(), home.clone());
                        thread::spawn(move || told.send(keep(&at, &home)));
                    }
                    // The files are all still there.
                    "released" => told.send(keep(&at, &home)).expect("send"),
                    _ => {}
                }
            }
            if step == "noted" {
                thread::sleep(Duration::from_millis(200));
            }
            Ok(())
        };
        with_hook(hook, || run(&dir)).expect("done");
        for _ in 0..4 {
            let kept = hears
                .recv_timeout(Duration::from_secs(30))
                .expect("an answer");
            assert!(!kept, "it was kept, and is gone");
        }
        assert!(!slot.join(HOME_FILE).exists() && !slot.join(OWNER_KEY_FILE).exists());
        assert!(!slot.join("outbox.jsonl").exists());
    }

    // One that came right before is seen, and holds it back.
    let (dir, _, office) = two_homes();
    let slot = ClientRoot::new(&dir.0).slot_dir(slot_of(&dir, "work").slot);
    let made = enqueue_one(&slot, &office, "in time").expect("write");
    assert_eq!(made, Some(()));
    assert_eq!(code(forget(&dir)), "changes-waiting");
    assert_eq!(code(replace(&dir)), "changes-waiting");
}

/// A crash right after the note changed nothing: that Home still works, and keeps what is made there.
#[test]
fn a_change_made_after_a_forget_that_never_began_stays() {
    let (dir, _, office) = two_homes();
    let slot = ClientRoot::new(&dir.0).slot_dir(slot_of(&dir, "work").slot);
    let (at, _) = cut_after(0, || locked(&dir, |homes| homes.forget("work")));
    assert_eq!(at, Some("noted"));
    let made = enqueue_one(&slot, &office, "after the crash").expect("write");
    assert_eq!(made, Some(()));
    let had = files(&slot);
    assert_eq!(kept(&dir)[&Some("work".into())], had);
}

#[test]
fn a_key_is_made_only_where_its_home_is() {
    let (dir, _, office) = two_homes();
    let slot = ClientRoot::new(&dir.0).slot_dir(slot_of(&dir, "work").slot);
    let key = OwnerKey::read_or_make_of(&slot, &office.home_id).expect("key");
    let read = OwnerKey::read_of(&slot, &office.home_id).expect("read");
    assert_eq!(read.expect("a key").public(), key.public());
    let other = credentials("attic").home_id;
    assert!(OwnerKey::read_of(&slot, &other).is_err());
    assert!(OwnerKey::read_or_make_of(&slot, &other).is_err());
    locked(&dir, |homes| homes.forget("work")).expect("forget");
    assert!(OwnerKey::read_or_make_of(&slot, &office.home_id).is_err());
    assert!(OwnerKey::read_of(&slot, &office.home_id).is_err());
    assert!(!slot.exists(), "nor is its directory made again");
    kept(&dir);
}

#[test]
fn another_home_by_the_same_name_gets_nothing_of_the_one_before() {
    let (dir, home, office) = two_homes();
    let root = ClientRoot::new(&dir.0);
    let work = slot_of(&dir, "work");
    let replace = |credentials: &HomeCredentials| {
        let work = slot_of(&dir, "work");
        locked(&dir, |homes| {
            homes.keep(&Target::Named(work), credentials).map(drop)
        })
    };
    // Paired anew with the same Home it stays, with its key.
    let had = files(&root.slot_dir(work.slot));
    let again = HomeCredentials {
        device_id: Uuid::new_v4(),
        ..office.clone()
    };
    replace(&again).expect("the same Home");
    assert_eq!(slot_of(&dir, "work"), work);
    let now = files(&root.slot_dir(work.slot));
    assert_eq!(now[OWNER_KEY_FILE], had[OWNER_KEY_FILE]);
    assert_eq!(root.at(&work).expect("read").credentials, again);

    let attic = credentials("attic");
    replace(&attic).expect("another Home");
    let new = slot_of(&dir, "work");
    assert_ne!(new.slot, work.slot);
    assert_eq!(new.home_id, attic.home_id);
    assert!(!root.slot_dir(work.slot).exists());
    let there: Vec<_> = files(&root.slot_dir(new.slot)).into_keys().collect();
    assert_eq!(there, [HOME_FILE]);

    // Without its credentials nobody can tell whose the rest is, so it is not taken for the same.
    OwnerKey::read_or_make(&root.slot_dir(new.slot)).expect("key");
    fs::write(root.slot_dir(new.slot).join(HOME_FILE), "{ damaged").expect("write");
    replace(&attic).expect("anew");
    let anew = slot_of(&dir, "work");
    assert_ne!(anew.slot, new.slot);
    assert!(!root.slot_dir(anew.slot).join(OWNER_KEY_FILE).exists());

    // Changes that wait are lost with neither.
    let devbox = slot_of(&dir, "devbox");
    let may = || locked(&dir, |homes| homes.may_replace(&devbox));
    may().expect("it may be the same Home");
    let cellar = credentials("cellar");
    let replace = |new: &HomeCredentials| {
        locked(&dir, |homes| {
            homes.keep(&Target::Named(devbox.clone()), new).map(drop)
        })
    };
    let had = kept(&dir);
    assert_eq!(code(replace(&cellar)), "changes-waiting");
    assert_eq!(kept(&dir), had);
    fs::write(root.slot_dir(devbox.slot).join(HOME_FILE), "{ damaged").expect("write");
    assert_eq!(code(may()), "changes-waiting");
    assert_eq!(code(replace(&home)), "changes-waiting");
    assert_eq!(slot_of(&dir, "devbox"), devbox);
}

/// Someone copied `home.json` of one Home over that of another.
#[test]
fn credentials_of_another_home_are_not_used_for_the_one_listed() {
    let (dir, ..) = two_homes();
    let root = ClientRoot::new(&dir.0);
    let slot = |called: &str| root.slot_dir(slot_of(&dir, called).slot).join(HOME_FILE);
    fs::copy(slot("devbox"), slot("work")).expect("copy");
    let found = root.resolve(Some("work"));
    let said = match found {
        Err(HomesError::Io(error)) => error.to_string(),
        other => panic!("{other:?}"),
    };
    assert!(said.contains("another Home than the one listed"), "{said}");
    root.resolve(Some("devbox")).expect("read").expect("a Home");
}

#[test]
fn the_directory_of_a_home_is_no_machine_of_its_own() {
    let (dir, ..) = two_homes();
    let slot = ClientRoot::new(&dir.0).slot_dir(slot_of(&dir, "work").slot);
    let before = files(&slot);
    let within = |dir: &Path| ClientRoot::new(dir).locked(|_| Ok::<_, HomesError>(()));
    assert_eq!(code(within(&slot)), "inside-a-home");
    assert_eq!(files(&slot), before);
    #[cfg(unix)]
    {
        let link = dir.0.join("link");
        std::os::unix::fs::symlink(&slot, &link).expect("link");
        assert_eq!(code(within(&link)), "inside-a-home");
    }
    // One that only looks like it is a machine as any other.
    let other = dir
        .0
        .join("elsewhere")
        .join(HOMES_DIR)
        .join(Uuid::new_v4().to_string());
    fs::create_dir_all(&other).expect("directory");
    write_home(&other, &credentials("attic")).expect("write");
    within(&other).expect("a machine");
}

/// The copy may be all there is of that Home: `home.json` was lost after it.
#[test]
fn a_copy_is_never_removed_without_the_list_that_leaves_it_out() {
    let (dir, home, _) = one_home();
    let slot = Uuid::new_v4();
    let staged = locked(&dir, |homes| {
        homes.note(Change::Name { slot })?;
        let to = homes.make_slot(slot)?;
        for file in taken_over(&dir.0)? {
            fs::copy(dir.0.join(&file), to.join(file))?;
        }
        write_home(&to, &home)?;
        Ok(to)
    });
    let staged = staged.expect("stage");
    let had = files(&staged);
    fs::remove_file(dir.0.join(HOME_FILE)).expect("remove");
    let root = ClientRoot::new(&dir.0);
    for _ in 0..2 {
        assert!(root.paired().is_err());
        let settled = locked(&dir, |homes| homes.paired().map(drop));
        assert!(settled.is_err(), "nothing else is done here meanwhile");
        assert_eq!(files(&staged), had);
    }
}

/// The same for a Home that was about to be forgotten, and was not yet.
#[test]
fn a_home_is_never_removed_for_a_forget_that_did_not_begin() {
    let (dir, _, office) = two_homes();
    let root = ClientRoot::new(&dir.0);
    let slot = root.slot_dir(slot_of(&dir, "work").slot);
    cut_after(0, || locked(&dir, |homes| homes.forget("work")))
        .0
        .expect("cut");
    enqueue_one(&slot, &office, "after the crash").expect("write");
    let had = files(&slot);
    let list = fs::read(dir.0.join(HOME_FILE)).expect("read");
    fs::remove_file(dir.0.join(HOME_FILE)).expect("remove");
    for _ in 0..2 {
        assert!(root.paired().is_err());
        assert_eq!(files(&slot), had);
    }
    fs::write(dir.0.join(HOME_FILE), list).expect("write");
    assert_eq!(kept(&dir)[&Some("work".into())], had);
}

/// A note that was damaged, or put back from a backup, names Homes that are on the list.
#[test]
fn a_home_on_the_list_is_never_removed_for_a_replacement() {
    let (dir, ..) = two_homes();
    let root = ClientRoot::new(&dir.0);
    let [devbox, work] = ["devbox", "work"].map(|called| slot_of(&dir, called).slot);
    let slots = [devbox, work].map(|slot| root.slot_dir(slot));
    let had = slots.each_ref().map(|slot| files(slot));
    let gone = Uuid::new_v4();
    for (old, new) in [(devbox, work), (work, devbox), (work, work), (gone, gone)] {
        let note = locked(&dir, |homes| Ok(homes.note(Change::Replace { old, new })?));
        note.expect("write");
        let Paired::Named(registry) = root.paired().expect("read") else {
            panic!("they have names");
        };
        assert_eq!(registry.homes.len(), 2);
        assert_eq!(slots.each_ref().map(|slot| files(slot)), had, "{old} {new}");
    }
    // The next change puts its own note in that place.
    locked(&dir, |homes| homes.forget("work")).expect("forget");
    assert_eq!(
        kept(&dir).into_keys().collect::<Vec<_>>(),
        [Some("devbox".into())]
    );
}

/// A newer tsk may list what this one has not heard of.
#[test]
fn a_list_of_a_newer_tsk_has_nothing_removed() {
    let (dir, ..) = two_homes();
    let slot = slot_of(&dir, "work").slot;
    let homes = LockedRoot(&ClientRoot::new(&dir.0)).0.homes_dir();
    let changes = [
        Change::Name { slot },
        Change::Join { slot },
        Change::Forget { slot },
        Change::Replace {
            old: slot,
            new: Uuid::new_v4(),
        },
    ];
    let newer = json!({ "version": NAMED_VERSION + 1, "homes": [] });
    fs::write(dir.0.join(HOME_FILE), newer.to_string()).expect("write");
    let root = ClientRoot::new(&dir.0);
    let had = files(&root.slot_dir(slot));
    for change in changes {
        let version = VERSION;
        write(&homes, PENDING_FILE, &Pending { version, change }).expect("write");
        assert!(LockedRoot(&root).settle().is_err(), "{change:?}");
        assert!(root.paired().is_err());
        assert_eq!(files(&root.slot_dir(slot)), had, "{change:?}");
        assert!(homes.join(PENDING_FILE).exists());
    }
}

#[test]
fn only_what_a_write_left_long_ago_is_swept_from_the_state_directory() {
    let dir = TempDir::new("sweep");
    let temp = |end: &str| dir.0.join(format!("{CONFIG_TEMP_PREFIX}{end}"));
    let (old, young) = (temp("1.2.3"), temp("4.5.6"));
    let ends = [
        "recovery",
        "1.2",
        "1.2.3.4",
        "1.2.x",
        "1..3",
        "+1.2.3",
        "1.2.3.bak",
    ];
    let mut own: Vec<_> = ends.map(temp).into();
    own.push(dir.0.join("config.toml.old"));
    let long_ago = std::time::SystemTime::now() - STALE_AFTER * 2;
    fs::write(&young, "{").expect("write");
    for path in own.iter().chain([&old]) {
        fs::write(path, "{").expect("write");
        let file = fs::File::options().write(true).open(path).expect("open");
        file.set_modified(long_ago).expect("time");
    }
    locked(&dir, |_| Ok(())).expect("settle");
    assert!(!old.exists());
    assert!(young.exists());
    for path in own {
        assert!(path.exists(), "{} is someone's own", path.display());
    }
}

/// Someone may keep a copy beside the outbox, under a name that only begins like tsk's own.
#[test]
fn only_an_outbox_is_taken_for_one() {
    let (dir, home, had) = one_home();
    let foreign = dir.0.join("outbox-recovery.bak");
    fs::write(&foreign, "mine").expect("write");
    let directory = dir.0.join("outbox-mine.jsonl");
    fs::create_dir(&directory).expect("directory");
    fs::write(directory.join("note"), "mine").expect("write");
    locked(&dir, |homes| homes.name(&name("personal"))).expect("name");
    assert_eq!(fs::read(&foreign).expect("read"), b"mine");
    assert_eq!(fs::read(directory.join("note")).expect("read"), b"mine");
    fs::remove_file(&foreign).expect("remove");
    is_moved(&dir, "personal", &home, &had);

    // Nor do they count as changes that wait.
    let (dir, ..) = two_homes();
    let slot = ClientRoot::new(&dir.0).slot_dir(slot_of(&dir, "work").slot);
    fs::write(slot.join("outbox-recovery.bak"), "mine").expect("write");
    fs::create_dir(slot.join("outbox-mine.jsonl")).expect("directory");
    assert_eq!(spool::unsent(&slot).expect("read"), []);
}

/// The steps of `change`, and what it synced between them.
fn steps_of(change: impl FnOnce()) -> Vec<String> {
    DONE.set(Vec::new());
    change();
    DONE.take()
}

/// What `home.json` lists has to be there after a power cut, too.
fn is_synced_before_it_is_listed(done: &[String], dir: &TempDir) {
    let at = |step: &str| done.iter().position(|it| it == step);
    let root = dir.0.file_name().expect("a name").to_string_lossy();
    for synced in ["synced homes".to_string(), format!("synced {root}")] {
        let synced = at(&synced).unwrap_or_else(|| panic!("{synced}: {done:?}"));
        assert!(synced < at("listed").expect("listed"), "{done:?}");
        assert!(
            at("copied").is_none_or(|copied| copied < synced),
            "{done:?}"
        );
    }
}

#[test]
fn a_directory_is_on_the_disk_before_it_is_listed() {
    let (dir, ..) = one_home();
    let named = steps_of(|| locked(&dir, |homes| homes.name(&name("personal"))).expect("name"));
    is_synced_before_it_is_listed(&named, &dir);
    let joined = steps_of(|| drop(join(&dir, "work", &credentials("office"))));
    is_synced_before_it_is_listed(&joined, &dir);
    let (work, attic) = (Target::Named(slot_of(&dir, "work")), credentials("attic"));
    let replaced = steps_of(|| {
        locked(&dir, |homes| homes.keep(&work, &attic).map(drop)).expect("replace");
    });
    is_synced_before_it_is_listed(&replaced, &dir);
}

/// A Home without credentials was being paired anew, and the new ones were written but not synced yet.
#[test]
fn a_replacement_that_is_finished_later_is_on_the_disk_before_it_is_listed() {
    let (dir, ..) = two_homes();
    let root = ClientRoot::new(&dir.0);
    let (old, new) = (slot_of(&dir, "work").slot, Uuid::new_v4());
    fs::remove_file(root.slot_dir(old).join(HOME_FILE)).expect("remove");
    let attic = credentials("attic");
    let cut = locked(&dir, |homes| {
        homes.note(Change::Replace { old, new })?;
        Ok(write_home(&homes.make_slot(new)?, &attic)?)
    });
    cut.expect("stage");
    let finished = steps_of(|| drop(root.paired().expect("read")));
    is_synced_before_it_is_listed(&finished, &dir);
    let work = slot_of(&dir, "work");
    assert_eq!((work.slot, &work.home_id), (new, &attic.home_id));
    assert_eq!(root.at(&work).expect("a whole Home").credentials, attic);
    assert!(!root.slot_dir(old).exists());
}

#[cfg(windows)]
#[test]
fn nobody_else_is_let_in_to_what_is_kept_of_a_home() {
    use crate::fsperm::owner_only::who_may_open;
    let (dir, ..) = one_home();
    // One that was made before, with the list of the directory above.
    fs::create_dir(dir.0.join(HOMES_DIR)).expect("homes");
    let (own_list, ..) = who_may_open(&dir.0.join(HOMES_DIR)).expect("access list");
    assert!(!own_list);
    join(&dir, "work", &credentials("office"));
    let slot = |called: &str| ClientRoot::new(&dir.0).slot_dir(slot_of(&dir, called).slot);
    let mut paths = vec![
        dir.0.join(HOME_FILE),
        dir.0.join(HOMES_DIR),
        slot("work"),
        slot("work").join(HOME_FILE),
        slot("devbox"),
    ];
    paths.extend(
        files(&slot("devbox"))
            .keys()
            .map(|file| slot("devbox").join(file)),
    );
    assert_eq!(paths.len(), 13);
    for path in paths {
        let who = who_may_open(&path).expect("access list");
        assert_eq!(who, (true, true, vec![true]), "{}", path.display());
    }
    // What tsk makes there without a list of its own has that one too.
    let lock = slot("work").join("later.lock");
    drop(crate::fsperm::create_new_private_file(&lock).expect("create"));
    let (_, _, allows) = who_may_open(&lock).expect("access list");
    assert_eq!(allows, [true]);
}
