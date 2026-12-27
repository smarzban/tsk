use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "tsk-devices-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        let made = TaskStore::new(&dir).locked_transition(|state| {
            state.set_board_generation(BOARD);
            Ok(())
        });
        made.expect("a board");
        Self(dir)
    }

    fn devices(&self) -> Devices {
        Devices::new(&self.0)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn secret(byte: u8) -> Secret {
    Secret::new([byte; 32])
}

const NOW: u64 = 1_800_000_000;

/// The history of the board that everyone pairs with here.
const BOARD: Uuid = Uuid::from_u128(1);

impl Entered {
    /// The device that is in, if any is.
    fn device(self) -> Option<Device> {
        match self {
            Self::Device(device) => Some(device),
            Self::Unknown | Self::Restored => None,
        }
    }
}

fn paired(devices: &Devices, name: &str) -> Device {
    let opened = devices.open_pairing(name, Role::Editor, secret(1), NOW);
    assert!(opened.expect("open"), "{name}");
    let pairing = devices
        .attempt_pairing(|| NOW)
        .expect("read")
        .expect("open");
    let device = devices.complete_pairing(pairing.id, secret(2), BOARD, || NOW, || true);
    device.expect("write").device().expect("paired")
}

fn credentials() -> HomeCredentials {
    HomeCredentials {
        version: HomeCredentials::VERSION,
        home_id: EnvId::parse("mac-664a1c4a").expect("id"),
        board_generation: Uuid::from_u128(1),
        device_id: Uuid::from_u128(2),
        name: "laptop".into(),
        urls: vec!["https://mac.example.ts.net:18443".into()],
        ssh: None,
        token: secret(3),
    }
}

#[test]
fn a_code_lets_in_one_device_with_what_home_decided() {
    let dir = Dir::new();
    let devices = dir.devices();
    assert_eq!(devices.all().expect("none yet"), []);
    assert_eq!(devices.attempt_pairing(|| NOW).expect("read"), None);
    let device = paired(&devices, "laptop");
    assert_eq!(
        (device.name.as_str(), device.role),
        ("laptop", Role::Editor)
    );
    assert_eq!((device.runner, device.revoked), (false, None));
    assert_eq!(device.generation, BOARD);
    assert_eq!(devices.all().expect("read"), std::slice::from_ref(&device));

    // Used, whatever is tried with it.
    assert_eq!(devices.attempt_pairing(|| NOW).expect("read"), None);
    assert!(!dir.0.join(PAIRING_FILE).exists());
    // The name is taken for as long as the device is in.
    let again = |role| devices.open_pairing("laptop", role, secret(4), NOW);
    assert!(!again(Role::Owner).expect("read"));
    let revoked = devices.revoke("laptop", NOW + 5).expect("revoke");
    assert_eq!(revoked.device.map(|device| device.id), Some(device.id));
    assert!(again(Role::ReadOnly).expect("free again"));
}

#[test]
fn two_that_prove_one_code_make_one_device() {
    let dir = Dir::new();
    let devices = dir.devices();
    let opened = devices.open_pairing("laptop", Role::Worker, secret(1), NOW);
    assert!(opened.expect("open"));
    let attempts: Vec<Pairing> = (0..2)
        .map(|_| {
            devices
                .attempt_pairing(|| NOW)
                .expect("read")
                .expect("open")
        })
        .collect();
    let completed: Vec<Option<Device>> = std::thread::scope(|scope| {
        let running: Vec<_> = attempts
            .iter()
            .map(|pairing| {
                scope.spawn(|| {
                    devices.complete_pairing(pairing.id, secret(2), BOARD, || NOW, || true)
                })
            })
            .collect();
        let done = running.into_iter().map(|one| one.join().expect("thread"));
        done.map(|one| one.expect("written").device()).collect()
    });
    assert_eq!(completed.iter().flatten().count(), 1);
    assert_eq!(devices.all().expect("read").len(), 1);
}

#[test]
fn a_code_ends_after_ten_minutes_also_for_an_attempt_under_way() {
    let dir = Dir::new();
    let devices = dir.devices();
    let end = NOW + 600;
    let open = || devices.open_pairing("laptop", Role::Editor, secret(1), NOW);
    assert!(open().expect("open"));
    let pairing = devices.attempt_pairing(|| end - 1).expect("read");
    let pairing = pairing.expect("still open");
    let late = devices.complete_pairing(pairing.id, secret(2), BOARD, || end, || true);
    assert_eq!(late.expect("read"), Entered::Unknown);
    assert!(open().expect("open"));
    assert_eq!(devices.attempt_pairing(|| end).expect("read"), None);
    assert!(!dir.0.join(PAIRING_FILE).exists(), "gone from the disk");
    assert_eq!(devices.all().expect("read"), []);
}

#[test]
fn a_code_takes_five_attempts_from_everyone_together() {
    let dir = Dir::new();
    let devices = dir.devices();
    let open = || devices.open_pairing("laptop", Role::Editor, secret(1), NOW);
    assert!(open().expect("open"));
    // All at once, as someone would who counts on being counted late.
    let attempts = std::thread::scope(|scope| {
        let guesses: Vec<_> = (0..20)
            .map(|_| scope.spawn(|| devices.attempt_pairing(|| NOW).expect("read")))
            .collect();
        let made = guesses
            .into_iter()
            .map(|guess| guess.join().expect("guess"));
        made.flatten().collect::<Vec<_>>()
    });
    assert_eq!(attempts.len(), PAIRING_ATTEMPTS as usize);
    assert_eq!(devices.attempt_pairing(|| NOW).expect("read"), None, "void");
    // The next code starts anew, and an attempt at the old one does nothing to it.
    assert!(open().expect("open"));
    let old = devices.complete_pairing(attempts[0].id, secret(2), BOARD, || NOW, || true);
    assert_eq!(old.expect("read"), Entered::Unknown);
    for _ in 1..PAIRING_ATTEMPTS {
        assert!(devices.attempt_pairing(|| NOW).expect("read").is_some());
    }
    let fifth = devices
        .attempt_pairing(|| NOW)
        .expect("read")
        .expect("fifth");
    let device = devices.complete_pairing(fifth.id, secret(2), BOARD, || NOW, || true);
    let device = device.expect("write").device();
    assert!(device.is_some(), "the fifth may be right");
}

/// Do `body` while someone else holds the lock file `name`. They let go after ten seconds, so that
/// one who waits for them without end fails the test and does not hang it.
fn while_held(dir: &Dir, name: &str, body: impl FnOnce()) {
    let lock = crate::fsperm::open_lock_file(&dir.0.join(name)).expect("lock file");
    lock.lock().expect("lock");
    let (done, waits) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _ = waits.recv_timeout(Duration::from_secs(10));
        drop(lock);
    });
    body();
    drop(done);
    holder.join().expect("holder");
}

/// Whoever waited for that long has gone, and must not have become a device.
#[test]
fn a_change_that_comes_too_late_is_not_made() {
    let dir = Dir::new();
    let devices = dir.devices();
    let known = paired(&devices, "phone");
    let opened = devices.open_pairing("laptop", Role::Editor, secret(1), NOW);
    assert!(opened.expect("open"));
    let pairing = devices.attempt_pairing(|| NOW).expect("read");
    let pairing = pairing.expect("open");
    let before = || [DEVICES_FILE, PAIRING_FILE].map(|name| fs::read(dir.0.join(name)).ok());
    let files = before();
    let late = |result: io::Result<bool>, what: &str| {
        let error = result.expect_err(what);
        assert_eq!(error.kind(), io::ErrorKind::TimedOut, "{what}");
        assert_eq!(before(), files, "{what}");
    };
    let soon = || devices.until(Instant::now() + Duration::from_millis(50));

    let started = Instant::now();
    let complete = |devices: Devices, commit: fn() -> bool| {
        let made = devices.complete_pairing(pairing.id, secret(2), BOARD, || NOW, commit);
        made.map(|entered| entered.device().is_some())
    };
    let seen = |devices: Devices, commit: fn() -> bool| {
        let seen = devices.seen(known.id, BOARD, || NOW + 9, commit);
        seen.map(|entered| entered.device().is_some())
    };
    // Another process has the registry, and does not let go.
    while_held(&dir, DEVICES_LOCK, || {
        let attempt = soon().attempt_pairing(|| NOW);
        late(attempt.map(|pairing| pairing.is_some()), "attempt");
        late(complete(soon(), || true), "complete");
        late(seen(soon(), || true), "seen");
    });
    // The registry is free, but a save of the board goes on.
    while_held(&dir, "tsk.json.lock", || {
        late(complete(soon(), || true), "complete, with the board held");
        late(seen(soon(), || true), "seen, with the board held");
    });

    // Too late from the start, with both free.
    late(complete(devices.until(started), || true), "complete, late");

    let in_time = || devices.until(Instant::now() + Duration::from_secs(20));
    // Whoever waited gave up at the last moment.
    late(complete(in_time(), || false), "complete, for nobody");
    late(seen(in_time(), || false), "seen, for nobody");
    let made = complete(in_time(), || true);
    assert!(made.expect("write"), "the code is good yet");
}

/// Waiting for the registry takes time as well, and the code goes on ageing.
#[test]
fn a_codes_age_is_that_when_the_registry_is_free() {
    let dir = Dir::new();
    let devices = dir.devices();
    let opened = devices.open_pairing("laptop", Role::Editor, secret(1), NOW);
    assert!(opened.expect("open"));
    let pairing = devices.attempt_pairing(|| NOW).expect("read");
    let id = pairing.expect("open").id;
    let clock = AtomicUsize::new(NOW as usize);
    let now = || clock.load(Ordering::SeqCst) as u64;
    let lock = crate::fsperm::open_lock_file(&dir.0.join(DEVICES_LOCK)).expect("lock file");
    lock.lock().expect("lock");
    let late = std::thread::scope(|scope| {
        let waiting = scope.spawn(|| devices.complete_pairing(id, secret(2), BOARD, now, || true));
        std::thread::sleep(Duration::from_millis(200));
        clock.store(NOW as usize + 600, Ordering::SeqCst);
        lock.unlock().expect("unlock");
        waiting.join().expect("thread")
    });
    assert_eq!(late.expect("read"), Entered::Unknown);
}

/// A restore of the board as it is, which gives it another history.
fn restore(dir: &Path) {
    let store = TaskStore::new(dir);
    let document = fs::read(store.state_file()).expect("read");
    let restored = store.restore_document(&document, std::time::SystemTime::now());
    restored.expect("restore");
}

/// What a device proved holds for one history of the board. A restore waits until it is in, or
/// comes first, and then it is not let in.
#[test]
fn no_restore_comes_between_the_last_look_at_the_board_and_the_change() {
    let dir = Dir::new();
    let devices = dir.devices();
    let open = |name| {
        let opened = devices.open_pairing(name, Role::Editor, secret(1), NOW);
        assert!(opened.expect("open"));
        let attempt = devices.attempt_pairing(|| NOW).expect("read");
        attempt.expect("open").id
    };
    let phone = paired(&devices, "phone");
    let laptop = open("laptop");
    // The registry as the restore found it when it was through.
    let (send, restored) = std::sync::mpsc::channel();
    let registry = || fs::read(dir.0.join(DEVICES_FILE)).expect("read");
    let restores = || {
        let (send, dir, path) = (send.clone(), dir.0.clone(), dir.0.join(DEVICES_FILE));
        std::thread::spawn(move || {
            restore(&dir);
            send.send(fs::read(path).expect("read")).expect("the test");
        });
        // It has every chance to come in between.
        let early = restored.recv_timeout(Duration::from_millis(400));
        assert!(early.is_err(), "it did not wait");
        true
    };
    let entered = devices.complete_pairing(laptop, secret(2), BOARD, || NOW, restores);
    assert!(entered.expect("write").device().is_some());
    let found = restored.recv_timeout(Duration::from_secs(20));
    assert_eq!(found.expect("restored"), registry(), "after the change");

    // From here on the board is another one, whoever says what.
    let tablet = open("tablet");
    let files = || [DEVICES_FILE, PAIRING_FILE].map(|name| fs::read(dir.0.join(name)).ok());
    let before = files();
    let never = || -> bool { panic!("asked to write") };
    let refused = devices.complete_pairing(tablet, secret(2), BOARD, || NOW, never);
    assert_eq!(refused.expect("read"), Entered::Restored);
    let refused = devices.seen(phone.id, BOARD, || NOW, never);
    assert_eq!(refused.expect("read"), Entered::Restored);
    let now = TaskStore::new(&dir.0).ensure_board_generation();
    let now = now.expect("a generation");
    let refused = devices.seen(phone.id, now, || NOW, never);
    assert_eq!(refused.expect("read"), Entered::Restored, "paired before");
    assert_eq!(files(), before);
    let entered = devices.complete_pairing(tablet, secret(2), now, || NOW, || true);
    assert!(entered.expect("write").device().is_some(), "for this board");
}

/// The other way round: the restore has the board, and whoever is on the way in waits for it.
#[test]
fn a_restore_under_way_is_waited_for() {
    let dir = Dir::new();
    let devices = dir.devices();
    let opened = devices.open_pairing("laptop", Role::Editor, secret(1), NOW);
    assert!(opened.expect("open"));
    let pairing = devices.attempt_pairing(|| NOW).expect("read");
    let id = pairing.expect("open").id;
    let (holds, held) = std::sync::mpsc::channel();
    let entered = std::thread::scope(|scope| {
        scope.spawn(|| {
            let changed = TaskStore::new(&dir.0).locked_transition(|state| {
                holds.send(()).expect("the test");
                std::thread::sleep(Duration::from_millis(300));
                state.set_board_generation(Uuid::from_u128(2));
                Ok(())
            });
            changed.expect("save");
        });
        held.recv().expect("the lock");
        let in_time = devices.until(Instant::now() + Duration::from_secs(20));
        in_time.complete_pairing(id, secret(2), BOARD, || NOW, || panic!("asked to write"))
    });
    assert_eq!(entered.expect("read"), Entered::Restored);
    assert!(devices.all().expect("read").is_empty());
    let again = devices.attempt_pairing(|| NOW).expect("read");
    assert_eq!(again.map(|pairing| pairing.id), Some(id), "not used up");
}

#[test]
fn a_revoked_device_is_never_seen_again() {
    let dir = Dir::new();
    let devices = dir.devices();
    let device = paired(&devices, "laptop");
    let other = paired(&devices, "phone");
    let seen = |device: &Device, now| devices.seen(device.id, BOARD, || now, || true);
    let first = seen(&device, NOW + 9).expect("write").device();
    assert_eq!(first.and_then(|device| device.last_seen), Some(NOW + 9));
    assert!(!devices.revoke("laptop", NOW + 10).expect("revoke").code);
    let late = seen(&device, NOW + 11).expect("read");
    assert_eq!(late, Entered::Unknown);
    let kept = devices.get(device.id).expect("read").expect("kept");
    assert_eq!(
        (kept.last_seen, kept.revoked),
        (Some(NOW + 9), Some(NOW + 10))
    );
    let again = devices.revoke("laptop", NOW + 12).expect("read");
    assert_eq!(again, Revoked::default());
    assert!(seen(&other, NOW).expect("write").device().is_some());

    // A code that is still open goes too, and so does an attempt at it.
    let opened = devices.open_pairing("laptop", Role::Editor, secret(1), NOW);
    assert!(opened.expect("open"));
    let pairing = devices
        .attempt_pairing(|| NOW)
        .expect("read")
        .expect("open");
    assert!(devices.revoke("laptop", NOW).expect("revoke").code);
    let late = devices.complete_pairing(pairing.id, secret(2), BOARD, || NOW, || true);
    assert_eq!(late.expect("read"), Entered::Unknown);
}

#[test]
fn a_device_keeps_its_home_and_one_joins_at_a_time() {
    let dir = Dir::new();
    assert_eq!(read_home(&dir.0).expect("none"), None);
    let second = with_join_lock(&dir.0, || {
        write_home(&dir.0, &credentials()).expect("write");
        with_join_lock(&dir.0, || ()).map_err(|error| error.kind())
    });
    assert_eq!(second.expect("lock"), Err(io::ErrorKind::WouldBlock));
    assert_eq!(read_home(&dir.0).expect("read"), Some(credentials()));
}

#[test]
fn no_error_and_no_debug_text_holds_a_secret() {
    let dir = Dir::new();
    let devices = dir.devices();
    let device = paired(&devices, "laptop");
    let open = devices.open_pairing("phone", Role::Editor, secret(1), NOW);
    assert!(open.expect("open"));
    write_home(&dir.0, &credentials()).expect("write");
    let pairing = devices.attempt_pairing(|| NOW).expect("read");
    let shown = format!("{device:?} {pairing:?} {:?}", credentials());
    let mut said = vec![shown];
    for name in [DEVICES_FILE, PAIRING_FILE, HOME_FILE] {
        let path = dir.0.join(name);
        let good = fs::read_to_string(&path).expect("read");
        // Edited by hand: a secret where something else belongs, and one with a typo.
        let first = good.find("\": \"").expect("a value") + 4;
        let hex = [1, 2, 3].map(|byte| secret(byte).to_hex());
        let used = hex.iter().find(|hex| good.contains(*hex)).expect("one");
        for bad in [
            good.replace("\"version\": 1", &format!("\"version\": \"{used}\"")),
            good.replace(used, &format!("{used}0")),
            good.replace("\"name\"", &format!("\"{used}\"")),
            good[..good.find(used).expect("one") + 60].to_string(),
            format!("{}{used}", &good[..first]),
        ] {
            assert_ne!(bad, good);
            fs::write(&path, bad).expect("write");
            let error = match name {
                DEVICES_FILE => devices.all().err(),
                PAIRING_FILE => devices.attempt_pairing(|| NOW).err(),
                _ => read_home(&dir.0).err(),
            };
            let error = error.unwrap_or_else(|| panic!("{name}"));
            assert!(error.to_string().starts_with(name), "{error}");
            said.push(format!("{error} {error:?}"));
        }
        fs::write(&path, good).expect("write");
    }
    for said in said {
        for byte in 1..=3 {
            assert!(!said.contains(&secret(byte).to_hex()[..16]), "{said}");
        }
    }
}

#[test]
fn a_file_of_a_later_tsk_is_left_alone() {
    let dir = Dir::new();
    paired(&dir.devices(), "laptop");
    let path = dir.0.join(DEVICES_FILE);
    let later = fs::read_to_string(&path).expect("read");
    let later = later.replace("\"version\": 1", "\"version\": 2");
    fs::write(&path, &later).expect("write");
    let devices = dir.devices();
    assert!(devices.all().is_err() && devices.revoke("laptop", NOW).is_err());
    assert_eq!(fs::read_to_string(&path).expect("read"), later);
}

/// All three files, made in every way they are made.
fn private_files(dir: &Dir) -> [PathBuf; 3] {
    let devices = dir.devices();
    paired(&devices, "laptop");
    let opened = devices.open_pairing("phone", Role::Editor, secret(1), NOW);
    assert!(opened.expect("open"));
    write_home(&dir.0, &credentials()).expect("write");
    // Again over what is there.
    write_home(&dir.0, &credentials()).expect("write");
    [DEVICES_FILE, PAIRING_FILE, HOME_FILE].map(|name| dir.0.join(name))
}

#[cfg(unix)]
#[test]
fn only_the_owner_can_read_what_holds_a_secret() {
    use std::os::unix::fs::PermissionsExt;

    let dir = Dir::new();
    let files = private_files(&dir);
    let mode = |path: &Path| {
        let metadata = fs::metadata(path).expect("metadata");
        metadata.permissions().mode() & 0o777
    };
    assert_eq!(mode(&dir.0), 0o700);
    for file in &files {
        assert_eq!(mode(file), 0o600, "{}", file.display());
    }
    // One that was loosened is closed again by the next look at it.
    fs::set_permissions(&files[2], fs::Permissions::from_mode(0o644)).expect("chmod");
    read_home(&dir.0).expect("read");
    assert_eq!(mode(&files[2]), 0o600);
}

#[cfg(windows)]
#[test]
fn only_the_owner_can_read_what_holds_a_secret() {
    use crate::fsperm::owner_only::who_may_open;

    let dir = Dir::new();
    for file in private_files(&dir) {
        let who = who_may_open(&file).expect("access list");
        // Nothing from the directory, owned by this user, and this user alone is let in.
        assert_eq!(who, (true, true, vec![true]), "{}", file.display());
    }
    // What makes the difference: any other file here takes over the directory's list.
    let usual = dir.0.join("usual");
    drop(crate::fsperm::create_new_private_file(&usual).expect("create"));
    let (own_list, ..) = who_may_open(&usual).expect("access list");
    assert!(!own_list);
}

/// A runner is the device it was, with a second secret that opens no board.
#[test]
fn a_paired_device_becomes_a_runner_and_its_connections_are_numbered() {
    let dir = Dir::new();
    let devices = dir.devices();
    let open = |digest| {
        devices
            .open_runner_pairing("laptop", digest, NOW)
            .expect("open")
    };
    assert!(!open(secret(5)), "no such device yet");
    let laptop = paired(&devices, "laptop");
    assert!(!laptop.runner);
    let come = |id| {
        devices
            .seen_runner(id, &secret(6), BOARD, || NOW, || true)
            .expect("seen")
    };
    assert_eq!(come(laptop.id), Entered::Unknown, "it is no runner");

    assert!(open(secret(5)));
    let pairing = devices
        .attempt_pairing(|| NOW)
        .expect("attempt")
        .expect("open");
    let made = devices.complete_pairing(pairing.id, secret(6), BOARD, || NOW, || true);
    let Entered::Device(runner) = made.expect("complete") else {
        panic!("not made a runner");
    };
    assert_eq!((runner.id, runner.runner), (laptop.id, true));
    assert_eq!(
        runner.digest, laptop.digest,
        "its way to the board is the same"
    );
    assert_eq!(runner.runner_digest, Some(secret(6)));
    assert_eq!(devices.all().expect("all").len(), 1);

    let link = |entered| match entered {
        Entered::Device(device) => device.runner_link,
        other => panic!("{other:?}"),
    };
    assert_eq!([link(come(laptop.id)), link(come(laptop.id))], [2, 3]);
    let seen = devices
        .seen(laptop.id, BOARD, || NOW, || true)
        .expect("seen");
    assert_eq!(link(seen), 3, "the board's own link is another thing");

    assert!(devices.end_runner("laptop").expect("end"));
    assert!(!devices.end_runner("laptop").expect("ended"));
    assert_eq!(come(laptop.id), Entered::Unknown);
    let device = devices
        .get(laptop.id)
        .expect("read")
        .expect("still a device");
    assert_eq!((device.runner, device.runner_digest), (false, None));
    // Numbers go on where they were.
    assert_eq!(device.runner_link, 3);
}

/// Make the device `name` a runner with the token behind `digest`.
fn runs_agents(devices: &Devices, name: &str, digest: Secret) {
    let opened = devices.open_runner_pairing(name, secret(1), NOW);
    assert!(opened.expect("open"));
    let pairing = devices.attempt_pairing(|| NOW).expect("attempt");
    let id = pairing.expect("open").id;
    let made = devices.complete_pairing(id, digest, BOARD, || NOW, || true);
    assert!(matches!(made, Ok(Entered::Device(_))), "{made:?}");
}

/// It proved the token of before, and another took its place before it was let in.
#[test]
fn a_token_that_was_replaced_while_its_runner_came_in_lets_nobody_in() {
    let dir = Dir::new();
    let devices = dir.devices();
    let laptop = paired(&devices, "laptop");
    runs_agents(&devices, "laptop", secret(6));
    let challenged = devices.get(laptop.id).expect("read").expect("there");
    let proven = challenged.runner_digest.expect("a runner");
    runs_agents(&devices, "laptop", secret(7));
    let before = devices.all().expect("read");
    let come = |digest| devices.seen_runner(laptop.id, digest, BOARD, || NOW, || true);
    assert_eq!(come(&proven).expect("seen"), Entered::Unknown);
    assert_eq!(
        devices.all().expect("read"),
        before,
        "no connection of it counts"
    );
    let Entered::Device(device) = come(&secret(7)).expect("seen") else {
        panic!("not let in");
    };
    assert_eq!(device.runner_link, before[0].runner_link + 1);
}

/// Whoever ends a runner means the code for it too, which would make it one again.
#[test]
fn ending_a_runner_ends_the_code_that_is_open_for_it() {
    let dir = Dir::new();
    let devices = dir.devices();
    paired(&devices, "laptop");
    let phone = paired(&devices, "phone");
    let open = |name| {
        let opened = devices.open_runner_pairing(name, secret(5), NOW);
        assert!(opened.expect("open"));
    };
    let is_open = || devices.attempt_pairing(|| NOW).expect("attempt");
    // A device that is none yet, and then one that is.
    open("phone");
    let pairing = is_open().expect("open").id;
    assert!(devices.end_runner("phone").expect("end"), "it had a code");
    assert_eq!(is_open(), None);
    let late = devices.complete_pairing(pairing, secret(6), BOARD, || NOW, || true);
    assert_eq!(late.expect("late"), Entered::Unknown);
    assert!(
        !devices.end_runner("phone").expect("end"),
        "nothing is left"
    );
    runs_agents(&devices, "phone", secret(6));
    open("phone");
    assert!(devices.end_runner("phone").expect("end"));
    assert_eq!(is_open(), None);
    let device = devices.get(phone.id).expect("read").expect("there");
    assert!(!device.runner && device.revoked.is_none());
    // The code of another device, and one for a new device, stay.
    open("laptop");
    assert!(!devices.end_runner("phone").expect("end"));
    assert!(is_open().is_some());
    let opened = devices.open_pairing("tablet", Role::Editor, secret(5), NOW);
    assert!(opened.expect("open"));
    assert!(!devices.end_runner("laptop").expect("end"));
    assert!(is_open().is_some());
}
