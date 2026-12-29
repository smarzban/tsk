//! Which Homes a machine has, and that nothing of one is lost or mixed up on the way to a name.

use std::collections::BTreeMap;
use std::sync::mpsc::channel;
use std::thread;

use serde_json::{json, Value};

use super::*;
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
    let (dir, home, had) = one_home();
    let slot = Uuid::new_v4();
    let root = ClientRoot::new(&dir.0);
    let staged = locked(&dir, |homes| {
        homes.note(slot, true)?;
        let to = homes.make_slot(slot)?;
        write_home(&to, &home)?;
        fs::write(to.join("outbox.jsonl"), "half")?;
        Ok(to)
    });
    let staged = staged.expect("stage");
    enqueue_one(&dir.0, &home, "made after the crash").expect("write");
    let found = root.resolve(None).expect("read").expect("a Home");
    assert_eq!((found.name, found.home_dir), (None, dir.0.clone()));
    assert!(!staged.exists() && !dir.0.join(HOMES_DIR).exists());
    let now = files(&dir.0);
    assert!(had.iter().all(|(file, was)| now[file].starts_with(was)
        || file == "outbox.jsonl"
        || file == "aliases.json"));

    // After it, the copy is, and what is left beside it goes.
    let (dir, home, had) = one_home();
    let root = ClientRoot::new(&dir.0);
    locked(&dir, |homes| {
        let left = files(&dir.0);
        homes.name(&name("personal"))?;
        let Paired::Named(registry) = homes.paired()? else {
            panic!("it has a name");
        };
        homes.note(registry.homes[0].slot, true)?;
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
        homes.note(slot, false)?;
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

/// A directory that takes no files: the Home stays where it was, and gets its name once it can.
#[cfg(unix)]
#[test]
fn a_conversion_that_cannot_write_loses_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, home, had) = one_home();
    let homes_dir = dir.0.join(HOMES_DIR);
    fs::create_dir(&homes_dir).expect("homes");
    fs::set_permissions(&homes_dir, fs::Permissions::from_mode(0o500)).expect("mode");
    let named = locked(&dir, |homes| homes.name(&name("personal")));
    assert!(matches!(named, Err(HomesError::Io(_))), "{named:?}");
    fs::set_permissions(&homes_dir, fs::Permissions::from_mode(0o700)).expect("mode");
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
    thread::scope(|scope| {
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
        hears.recv().expect("one was queued");
        locked(&dir, |homes| homes.name(&name("personal"))).expect("name");
    });
    let found = ClientRoot::new(&dir.0).resolve(None).expect("read");
    let spool = read_spool(&found.expect("a Home").home_dir).expect("read");
    let spool = spool.expect("a link");
    let kept: Vec<_> = spool.outbox.undelivered().collect();
    for text in hears.iter() {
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
    let edits: [fn(&mut Value); 5] = [
        |list| list["homes"] = json!([]),
        |list| list["homes"][0]["name"] = json!("work"),
        |list| list["homes"][0]["slot"] = list["homes"][1]["slot"].clone(),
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
