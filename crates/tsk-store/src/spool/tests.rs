use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::devices::{write_home, HomeCredentials, HOME_FILE};
use crate::domain::EnvId;
use serde_json::json;

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "tsk-spool-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        Self(dir)
    }

    /// Join it to a board, as a new device of it.
    fn link(&self) -> Link {
        let link = link_to("mac-11111111", Uuid::nil());
        self.join(&link);
        link
    }

    fn join(&self, link: &Link) {
        let home = json!({
            "version": HomeCredentials::VERSION,
            "home_id": link.home_id,
            "board_generation": link.board_generation,
            "device_id": link.device_id,
            "name": "devbox",
            "urls": [],
            "ssh": null,
            "token": "ab".repeat(32),
        });
        let home = serde_json::from_value(home).expect("credentials");
        write_home(&self.0, &home).expect("write");
    }

    fn add(&self, link: &Link, text: &str) -> Option<u64> {
        self.add_named(link, text, Vec::new())
    }

    fn add_named(&self, link: &Link, text: &str, names: Vec<(String, Uuid)>) -> Option<u64> {
        let made = enqueue(&self.0, link, |_| {
            let change = NewChange {
                change: json!({ "reply": text }),
                base: Vec::new(),
                tasks: Vec::new(),
                names,
            };
            Ok::<_, ()>(((), Some(change)))
        });
        made.expect("write")?.expect("made");
        let spool = self.spool();
        let last = spool.outbox.after(0).last();
        Some(last.expect("an entry").seq)
    }

    fn deliver(&self, link: &Link, seq: u64) {
        delivered(&self.0, link, seq, &BTreeMap::new(), |_| {}).expect("write");
    }

    fn spool(&self) -> Spool {
        read_spool(&self.0).expect("read").expect("joined")
    }

    fn waiting(&self) -> Vec<u64> {
        let spool = self.spool();
        spool.outbox.undelivered().map(|entry| entry.seq).collect()
    }

    /// The changes a reader lays over the mirror.
    fn unshown(&self) -> Vec<u64> {
        let spool = self.spool();
        spool
            .outbox
            .after(spool.shown())
            .map(|entry| entry.seq)
            .collect()
    }

    /// Bring the first copy that shows the changes up to `applied_seq`.
    fn mirror(&self, link: &Link, applied_seq: u64) -> bool {
        self.copy(link, applied_seq * 10 + 1, applied_seq, "{}")
    }

    fn copy(&self, link: &Link, revision: u64, applied_seq: u64, document: &str) -> bool {
        let mirror = Mirror {
            link: link.clone(),
            revision,
            applied_seq,
            at: None,
            document: document.into(),
        };
        set_mirror(&self.0, &mirror).expect("write")
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn link_to(home: &str, board_generation: Uuid) -> Link {
    Link {
        home_id: EnvId::parse(home).expect("id"),
        board_generation,
        device_id: Uuid::new_v4(),
    }
}

#[test]
fn a_change_waits_until_it_is_answered_and_shows_until_the_mirror_has_it() {
    let dir = Dir::new();
    assert_eq!(read_spool(&dir.0).expect("read"), None);
    assert_eq!(read_spool(&dir.0.join("nowhere")).expect("read"), None);
    assert_eq!(fs::read_dir(&dir.0).expect("dir").count(), 0);
    let link = dir.link();
    assert!(dir.mirror(&link, 0));
    for (seq, text) in [(1, "a\nb"), (2, "two"), (3, "three")] {
        assert_eq!(dir.add(&link, text), Some(seq));
    }
    assert_eq!(dir.waiting(), [1, 2, 3]);
    let first = dir.spool().outbox.undelivered().next().cloned();
    let first = first.expect("an entry");
    assert_eq!(first.change, json!({ "reply": "a\nb" }));

    // Answered, and still laid over the mirror that does not show it.
    dir.deliver(&link, 1);
    assert_eq!((dir.waiting(), dir.unshown()), (vec![2, 3], vec![1, 2, 3]));
    dir.deliver(&link, 2);
    assert!(dir.mirror(&link, 2));
    assert_eq!((dir.waiting(), dir.unshown()), (vec![3], vec![3]));
    // An older copy that arrives late takes nothing back.
    let known = dir.spool().mirror;
    assert_eq!(known.as_ref().map(|mirror| mirror.applied_seq), Some(2));
    assert!(dir.mirror(&link, 1));
    assert_eq!((dir.unshown(), dir.spool().mirror), (vec![3], known));
    assert!(dir.mirror(&link, 3));
    assert_eq!((dir.waiting(), dir.unshown()), (vec![], vec![]));
    assert_eq!(dir.add(&link, "four"), Some(4), "an empty outbox counts on");
}

#[test]
fn a_later_link_starts_empty_and_never_reuses_a_number() {
    let dir = Dir::new();
    let first = dir.link();
    assert!(dir.mirror(&first, 0));
    dir.add(&first, "one");
    dir.add(&first, "two");

    // It has no Home for a moment. Its changes are not lost by that.
    fs::remove_file(dir.0.join(HOME_FILE)).expect("lose it");
    assert_eq!(read_spool(&dir.0).expect("read"), None);
    assert_eq!(dir.add(&first, "to nobody"), None);
    dir.join(&first);
    assert_eq!(dir.waiting(), [1, 2]);
    assert!(dir.spool().mirror.is_some());
    let kept = fs::read(dir.0.join(OUTBOX_FILE)).expect("outbox");

    let second = dir.link();
    assert!(dir.waiting().is_empty());
    assert_eq!(dir.add(&first, "late"), None, "the first link is over");
    assert!(!dir.mirror(&first, 9), "and so is its copy");
    assert_eq!(dir.add(&second, "new"), Some(3));
    // What the first one never got to send is still there for a person to look at.
    let aside = format!("{SET_ASIDE_PREFIX}{}.jsonl", first.device_id);
    assert!(is_private_state_name(&aside));
    assert_eq!(fs::read(dir.0.join(aside)).expect("set aside"), kept);
}

/// Each of the three makes it another link, and a copy of another one says so: it is not the same
/// as none.
#[test]
fn a_copy_is_of_one_home_one_history_and_one_device() {
    let dir = Dir::new();
    let link = dir.link();
    assert!(!dir.spool().mirror_of_another, "there is none at all");
    assert!(dir.copy(&link, 9, 0, "{}"));
    assert!(dir.spool().mirror.is_some());
    let others = [
        Link {
            home_id: EnvId::parse("box-22222222").expect("id"),
            ..link.clone()
        },
        Link {
            board_generation: Uuid::new_v4(),
            ..link.clone()
        },
        Link {
            device_id: Uuid::new_v4(),
            ..link.clone()
        },
    ];
    for other in others {
        dir.join(&other);
        let spool = dir.spool();
        assert_eq!((spool.mirror, spool.mirror_of_another), (None, true));
        assert!(!dir.copy(&link, 10, 0, "{}"), "{other:?}");
        // One of this link takes its place, whatever number that one had.
        assert!(dir.copy(&other, 1, 0, "{}"));
        assert_eq!(dir.spool().mirror.expect("a copy").link, other);
        dir.join(&link);
        assert!(dir.copy(&link, 9, 0, "{}"));
    }
}

/// A name that was given stays, and Home's number goes beside it.
#[test]
fn names_last_for_one_history_of_a_board_and_get_their_numbers() {
    let dir = Dir::new();
    let link = dir.link();
    let [one, two] = [(); 2].map(|()| Uuid::new_v4());
    dir.add_named(&link, "one", vec![("L-a3f2".into(), one)]);
    dir.add_named(&link, "two", vec![("L-a3f2c".into(), two)]);
    delivered(&dir.0, &link, 1, &[(one, 7)].into(), |_| {}).expect("write");
    assert!(dir.mirror(&link, 1));
    let names = |dir: &Dir| dir.spool().aliases;
    let of = |id, number| Alias { id, number };
    let expected = [("L-a3f2", of(one, Some(7))), ("L-a3f2c", of(two, None))];
    let expected = expected.map(|(name, alias)| (name.to_string(), alias));
    assert_eq!(names(&dir), expected.clone().into());
    // Another device of the same board has the same tasks.
    dir.join(&Link {
        device_id: Uuid::new_v4(),
        ..link.clone()
    });
    assert_eq!(names(&dir), expected.into());
    // One thing alone is enough to make it another board.
    let restored = Link {
        board_generation: Uuid::new_v4(),
        ..link.clone()
    };
    let elsewhere = Link {
        home_id: EnvId::parse("another-home").expect("id"),
        ..link.clone()
    };
    for other in [restored, elsewhere] {
        dir.join(&other);
        assert_eq!(names(&dir), BTreeMap::new(), "{other:?}");
    }
    dir.join(&link);
    assert_eq!(names(&dir).len(), 2, "back at the first");
}

/// Nobody can say whether it is the newer one, so what is kept stays, and nothing is kept of it
/// where there was no copy.
#[test]
fn a_copy_without_a_number_is_never_kept() {
    let dir = Dir::new();
    let link = dir.link();
    let unnumbered = Mirror {
        link: link.clone(),
        revision: 0,
        applied_seq: 0,
        at: None,
        document: "unnumbered".into(),
    };
    set_mirror(&dir.0, &unnumbered).expect_err("without a number");
    assert_eq!(dir.spool().mirror, None);
    assert!(dir.copy(&link, 7, 0, "numbered"));
    set_mirror(&dir.0, &unnumbered).expect_err("without a number");
    let kept = dir.spool().mirror.expect("a copy");
    assert_eq!((kept.revision, &*kept.document), (7, "numbered"));
}

/// A change is sent again under the name that it got here, whoever reads it.
#[test]
fn a_change_keeps_its_name() {
    let dir = Dir::new();
    let link = dir.link();
    for text in ["one", "two"] {
        dir.add(&link, text);
    }
    let names = || -> Vec<Uuid> {
        let spool = dir.spool();
        spool
            .outbox
            .undelivered()
            .map(|it| it.operation_id)
            .collect()
    };
    let before = names();
    assert!(before[0] != before[1] && !before.iter().any(Uuid::is_nil));
    dir.deliver(&link, 1);
    assert_eq!(names(), before[1..]);

    // One that an earlier tsk kept has none, and gets the same one each time.
    let path = dir.0.join(OUTBOX_FILE);
    let kept = fs::read_to_string(&path).expect("read");
    let without: Vec<String> = kept
        .lines()
        .map(|line| {
            let mut line: Value = serde_json::from_str(line).expect("json");
            line.as_object_mut().expect("fields").remove("operation_id");
            line.to_string()
        })
        .collect();
    fs::write(&path, without.join("\n")).expect("write");
    let given = names();
    assert!(!given[0].is_nil());
    assert_eq!(names(), given);
}

/// A refusal that stays the same is no news: whoever watches the files would send it all again.
#[test]
fn the_same_refusal_is_written_once() {
    let dir = Dir::new();
    let link = dir.link();
    dir.add(&link, "one");
    let stopped = |message: &str| Stopped {
        code: "sync-conflict".into(),
        message: message.into(),
        conflict: Some(json!({ "why": message })),
    };
    let note = |message: &str| {
        note_stopped(&dir.0, &link, 1, stopped(message)).expect("write");
        spool_stamp(&dir.0)
    };
    let before = spool_stamp(&dir.0);
    let first = note("both sides");
    assert_ne!(first, before);
    assert_eq!(note("both sides"), first);
    assert_ne!(note("another one"), first);
    let spool = dir.spool();
    let entry = spool.outbox.undelivered().next().expect("it waits");
    assert_eq!(entry.stopped, Some(stopped("another one")));
}

/// The outbox was lost, and Home counted on: what waits gets numbers that Home takes.
#[test]
fn changes_are_numbered_past_what_home_counted() {
    let dir = Dir::new();
    let link = dir.link();
    for text in ["one", "two", "three"] {
        dir.add(&link, text);
    }
    dir.deliver(&link, 1);
    number_past(&dir.0, &link, 57).expect("write");
    assert_eq!(dir.waiting(), [58, 59]);
    let spool = dir.spool();
    let texts: Vec<_> = spool.outbox.undelivered().map(|it| &it.change).collect();
    assert_eq!(
        texts,
        [&json!({"reply": "two"}), &json!({"reply": "three"})]
    );
    assert_eq!(dir.add(&link, "four"), Some(60));
}

/// The same device may leave changes behind more than once, when an earlier `home.json` was put
/// back. None of them takes the place of others, and all can be looked at.
#[test]
fn what_was_set_aside_is_never_written_over() {
    let dir = Dir::new();
    let first = dir.link();
    dir.add(&first, "one");
    let other = link_to("box-22222222", Uuid::nil());
    dir.join(&other);
    let aside = || {
        let (_, aside) = read_all_waiting(&dir.0).expect("read").expect("joined");
        let texts = |changes: Vec<QueuedChange>| -> Vec<Value> {
            changes
                .into_iter()
                .map(|it| it.change["reply"].clone())
                .collect()
        };
        let aside = aside.into_iter().map(|it| {
            let (link, changes) = it.changes.expect("readable");
            (it.file, link, texts(changes))
        });
        aside.collect::<Vec<_>>()
    };
    // Before anything is added here, it is where it was.
    let expected = (OUTBOX_FILE.to_string(), first.clone(), vec![json!("one")]);
    assert_eq!(aside(), [expected]);
    dir.add(&other, "two");
    dir.join(&first);
    dir.add(&first, "three");
    dir.join(&other);
    dir.add(&other, "four");

    let all = aside();
    let mut texts: Vec<_> = all
        .iter()
        .map(|(_, link, texts)| (link, texts.clone()))
        .collect();
    texts.sort_by_key(|(_, texts)| texts[0].to_string());
    let expected = [(&first, "one"), (&first, "three"), (&other, "two")];
    assert_eq!(
        texts,
        expected.map(|(link, text)| (link, vec![json!(text)]))
    );
    assert!(
        all.iter().all(|(file, ..)| is_private_state_name(file)),
        "{all:?}"
    );

    fs::write(dir.0.join(&all[0].0), "{").expect("write");
    let (_, aside) = read_all_waiting(&dir.0).expect("read").expect("joined");
    let broken = aside[0].changes.as_ref().expect_err("broken");
    assert!(broken.contains(&aside[0].file), "{broken}");
}

/// What Home called a task and which revision it has is known only once it answered.
#[test]
fn an_answer_makes_good_the_changes_from_there_on() {
    let dir = Dir::new();
    let link = dir.link();
    for text in ["one", "two", "three"] {
        dir.add(&link, text);
    }
    let rewrite = |entries: &mut [QueuedChange]| {
        assert_eq!(entries.iter().map(|it| it.seq).collect::<Vec<_>>(), [2, 3]);
        for entry in entries {
            entry.change = json!("known");
        }
    };
    dir.deliver(&link, 1);
    delivered(&dir.0, &link, 2, &BTreeMap::new(), rewrite).expect("write");
    let spool = dir.spool();
    let changes: Vec<_> = spool.outbox.after(0).map(|entry| &entry.change).collect();
    assert_eq!(
        changes,
        [&json!({"reply": "one"}), &json!("known"), &json!("known")]
    );
    assert_eq!(dir.waiting(), [3]);
}

/// Two at once would each be made on a state without the other.
#[test]
fn a_change_is_made_while_nobody_else_makes_one() {
    let dir = Dir::new();
    let link = dir.link();
    let made = enqueue(&dir.0, &link, |spool| {
        let lock = fs::File::open(dir.0.join(SPOOL_LOCK_FILE)).expect("lock");
        assert!(lock.try_lock().is_err());
        assert_eq!(spool.outbox.undelivered().count(), 0);
        Ok::<_, ()>(("nothing is different", None))
    });
    let made = made.expect("read").expect("joined");
    assert_eq!(made, Ok("nothing is different"));
    let refused = enqueue(&dir.0, &link, |_| Err::<((), _), _>("no"));
    assert_eq!(refused.expect("read").expect("joined"), Err("no"));
    assert!(!dir.0.join(OUTBOX_FILE).exists());
}

#[test]
fn nobody_else_can_open_what_is_kept() {
    let dir = Dir::new();
    let link = dir.link();
    dir.add_named(&link, "one", vec![("L-a3f2".into(), Uuid::new_v4())]);
    assert!(dir.mirror(&link, 0));
    for name in [MIRROR_FILE, OUTBOX_FILE, ALIASES_FILE] {
        let path = dir.0.join(name);
        assert!(path.exists(), "{name}");
        assert!(is_private_state_name(name));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("file").permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{name}");
        }
        #[cfg(windows)]
        {
            let who = crate::fsperm::owner_only::who_may_open(&path).expect("access list");
            assert_eq!(who, (true, true, vec![true]), "{name}");
        }
    }
}

/// Both copies show the same changes from here: only the board's own differ.
#[test]
fn a_copy_of_an_older_board_never_replaces_a_newer_one() {
    let dir = Dir::new();
    let link = dir.link();
    let shown = || dir.spool().mirror.expect("a copy").document;
    assert!(dir.copy(&link, 7, 0, "with a step"));
    assert!(dir.copy(&link, 6, 0, "without it"));
    assert_eq!(shown(), "with a step");
    assert!(dir.copy(&link, 8, 0, "with another"));
    assert_eq!(shown(), "with another");
}

/// The board's clock may be anywhere.
#[test]
fn a_copy_is_as_old_as_this_machine_has_it() {
    let dir = Dir::new();
    let before = SystemTime::now();
    let mirror = Mirror {
        link: dir.link(),
        revision: 1,
        applied_seq: 0,
        at: Some(before + std::time::Duration::from_secs(3600)),
        document: "{}".into(),
    };
    assert!(set_mirror(&dir.0, &mirror).expect("write"));
    let at = dir.spool().mirror.expect("a copy").at.expect("a time");
    assert!((before..=SystemTime::now()).contains(&at), "{at:?}");
}

#[test]
fn copies_are_numbered_in_the_order_the_board_was_read() {
    let dir = Dir::new();
    let [one, other] = ["box-11111111", "mac-22222222"].map(|id| EnvId::parse(id).expect("id"));
    let number = |env: &EnvId| {
        let numbered = number_copy(&dir.0, env, |last| Ok::<_, ()>(Some(last)));
        numbered.expect("write").expect("read").expect("a copy")
    };
    let (first, last) = number(&one);
    assert_eq!(last, 0);
    assert_eq!(number(&other).1, 0, "each machine has its own");
    // Asked for within one millisecond, or with the clock set back.
    let ahead = first + 1_000_000;
    let content = format!(r#"{{"{one}":{ahead}}}"#);
    fs::write(dir.0.join(REVISIONS_FILE), content).expect("write");
    assert_eq!(number(&one), (ahead + 1, ahead));
    let none = number_copy(&dir.0, &one, |_| Ok::<Option<()>, ()>(None));
    assert_eq!(none.expect("read"), Ok(None));
    assert_eq!(number(&one), (ahead + 2, ahead + 1), "no copy, no number");
    // Lost, it goes on from the clock, not from nothing.
    fs::remove_file(dir.0.join(REVISIONS_FILE)).expect("lose it");
    assert!(number(&one).0 >= first);

    // Nobody reads the board for a copy while another process does.
    let reading = number_copy(&dir.0, &one, |_| {
        let lock = fs::File::open(dir.0.join(REVISIONS_LOCK_FILE)).expect("lock");
        Err::<Option<()>, _>(lock.try_lock().is_err())
    });
    assert_eq!(reading.expect("read"), Err(true));
}

#[test]
fn a_lost_outbox_never_gives_out_a_number_the_copy_shows() {
    let dir = Dir::new();
    let link = dir.link();
    assert!(dir.mirror(&link, 40));
    fs::remove_file(dir.0.join(OUTBOX_FILE)).expect("lose it");
    assert_eq!(dir.add(&link, "new"), Some(41));
    // One that cannot be read refuses, where an empty one would drop what waits in it.
    fs::write(dir.0.join(OUTBOX_FILE), "{").expect("break it");
    assert!(enqueue(&dir.0, &link, |_| Ok::<_, ()>(((), None))).is_err());
    assert_eq!(fs::read(dir.0.join(OUTBOX_FILE)).expect("kept"), b"{");
}

/// What is kept is the board's, and an error goes to a terminal or into a report.
#[test]
fn no_error_quotes_what_is_kept() {
    let dir = Dir::new();
    let link = dir.link();
    dir.add_named(&link, "one", vec![("L-a3f2".into(), Uuid::new_v4())]);
    let path = |name: &str| dir.0.join(name);
    let outbox = fs::read_to_string(path(OUTBOX_FILE)).expect("read");
    let header = outbox.lines().next().expect("a header");
    // serde quotes each of these: a wrong type, and a field that it does not know.
    let broken = [
        format!("{header}\n\"a-secret\"\n"),
        format!("{header}\n{{\"seq\": \"a-secret\"}}\n"),
        "\"a-secret\"\n".to_string(),
    ];
    for (content, line) in broken.iter().zip([2, 2, 1]) {
        fs::write(path(OUTBOX_FILE), content).expect("write");
        let error = read_spool(&dir.0).expect_err("malformed").to_string();
        assert!(!error.contains("a-secret"), "{error}");
        let place = format!("outbox.jsonl is malformed at line {line}, column ");
        assert!(error.starts_with(&place), "{error}");
    }
    fs::write(path(OUTBOX_FILE), outbox).expect("write");
    for content in ["{\"a-secret\": 1}", "\"a-secret\""] {
        fs::write(path(ALIASES_FILE), content).expect("write");
        let spool = dir.spool();
        let error = spool.aliases_broken.expect("malformed");
        assert!(!error.contains("a-secret"), "{error}");
        let place = "aliases.json is malformed at line 1, column ";
        assert!(error.starts_with(place), "{error}");
        assert_eq!(spool.outbox.undelivered().count(), 1, "it can be sent");
    }
    delivered(&dir.0, &link, 1, &BTreeMap::new(), |_| {}).expect("sent");
    assert_eq!(dir.spool().aliases_broken, None, "whole again");
}

/// It is of one device of one Home, and one that cannot be read refuses as well.
#[test]
fn a_refusal_is_of_one_link_and_stays_until_it_is_let_in() {
    let dir = Dir::new();
    let link = dir.link();
    let refused = |dir: &Dir| dir.spool().refusal.map(|it| (it.code, it.message));
    assert_eq!(refused(&dir), None);
    let before = spool_stamp(&dir.0);
    note_entry(&dir.0, &link, Some(("revoked", "out"))).expect("write");
    assert_ne!(spool_stamp(&dir.0), before);
    assert_eq!(refused(&dir), Some(("revoked".into(), "out".into())));
    let other = Link {
        device_id: Uuid::new_v4(),
        ..link.clone()
    };
    note_entry(&dir.0, &other, None).expect("not its own");
    assert!(refused(&dir).is_some());
    dir.join(&other);
    assert_eq!(refused(&dir), None, "another device");
    dir.join(&link);
    fs::write(dir.0.join(REFUSAL_FILE), "{").expect("write");
    assert_eq!(refused(&dir).expect("refused").0, "revoked");
    note_entry(&dir.0, &link, None).expect("let in");
    assert_eq!(refused(&dir), None);
    assert!(is_private_state_name(REFUSAL_FILE));
}

/// The short name was given to a task that has its number by now, and somebody may have written it
/// down. Names that are made again leave it alone, wherever that task is still known from.
#[test]
fn names_made_again_never_take_the_one_of_another_task() {
    let id = |text: &str| Uuid::parse_str(text).expect("id");
    let first = id("a3f20000-0000-4000-8000-000000000001");
    let later = id("a3f2c000-0000-4000-8000-000000000001");
    let numbered = json!({"id": first, "number": 1});
    let board = json!({ "tasks": [numbered] }).to_string();
    for (document, in_outbox) in [(&*board, vec![]), ("{}", vec![numbered.clone()])] {
        let dir = Dir::new();
        let link = dir.link();
        assert!(dir.copy(&link, 1, 0, document));
        let made = enqueue(&dir.0, &link, |_| {
            let change = NewChange {
                change: json!("a new one"),
                base: Vec::new(),
                tasks: [in_outbox, vec![json!({"id": later, "number": null})]].concat(),
                names: vec![("L-a3f2c".into(), later)],
            };
            Ok::<_, ()>(((), Some(change)))
        });
        made.expect("write").expect("its link").expect("made");
        let given = dir.spool().aliases;
        fs::write(dir.0.join(ALIASES_FILE), "{").expect("write");
        let spool = dir.spool();
        assert!(spool.aliases_broken.is_some());
        assert_eq!(spool.aliases, given);
        assert_eq!(spool.aliases.get("L-a3f2c").map(|it| it.id), Some(later));
        assert!(!spool.aliases.contains_key("L-a3f2"));
    }
}
