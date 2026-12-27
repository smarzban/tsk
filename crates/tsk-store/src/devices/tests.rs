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

fn paired(devices: &Devices, name: &str) -> Device {
    let opened = devices.open_pairing(name, Role::Editor, secret(1), NOW);
    assert!(opened.expect("open"), "{name}");
    let pairing = devices
        .attempt_pairing(|| NOW)
        .expect("read")
        .expect("open");
    let device = devices.complete_pairing(pairing.id, secret(2), BOARD, || NOW, || true);
    device.expect("write").expect("paired")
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
        done.map(|one| one.expect("written")).collect()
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
    assert_eq!(late.expect("read"), None);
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
    assert_eq!(old.expect("read"), None);
    for _ in 1..PAIRING_ATTEMPTS {
        assert!(devices.attempt_pairing(|| NOW).expect("read").is_some());
    }
    let fifth = devices
        .attempt_pairing(|| NOW)
        .expect("read")
        .expect("fifth");
    let device = devices.complete_pairing(fifth.id, secret(2), BOARD, || NOW, || true);
    assert!(device.expect("write").is_some(), "the fifth may be right");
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

    // Another process has the registry, and does not let go.
    let lock = crate::fsperm::open_lock_file(&dir.0.join(DEVICES_LOCK)).expect("lock file");
    lock.lock().expect("lock");
    let started = Instant::now();
    late(
        soon().attempt_pairing(|| NOW).map(|x| x.is_some()),
        "attempt",
    );
    let complete = |devices: Devices, still: fn() -> bool| {
        let made = devices.complete_pairing(pairing.id, secret(2), BOARD, || NOW, still);
        made.map(|device| device.is_some())
    };
    late(complete(soon(), || true), "complete");
    let seen = |devices: Devices, still: fn() -> bool| {
        let seen = devices.seen(known.id, || NOW + 9, still);
        seen.map(|device| device.is_some())
    };
    late(seen(soon(), || true), "seen");
    assert!(started.elapsed() < Duration::from_secs(10));
    lock.unlock().expect("unlock");

    // It let go in time, and then something else took the rest.
    let slow = || {
        std::thread::sleep(Duration::from_millis(100));
        true
    };
    late(complete(soon(), slow), "complete, slowly");
    late(seen(soon(), slow), "seen, slowly");
    // Too late from the start, with the lock free.
    late(complete(devices.until(started), || true), "complete, late");

    let in_time = || devices.until(Instant::now() + Duration::from_secs(20));
    assert!(
        !complete(in_time(), || false).expect("read"),
        "another board"
    );
    assert!(!seen(in_time(), || false).expect("read"), "another board");
    assert_eq!(before(), files);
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
    let clock = AtomicUsize::new(NOW as usize);
    let now = || clock.load(Ordering::SeqCst) as u64;
    let expires = || {
        clock.store(NOW as usize + 600, Ordering::SeqCst);
        true
    };
    let id = pairing.expect("open").id;
    let late = devices.complete_pairing(id, secret(2), BOARD, now, expires);
    assert_eq!(late.expect("read"), None);
}

#[test]
fn a_revoked_device_is_never_seen_again() {
    let dir = Dir::new();
    let devices = dir.devices();
    let device = paired(&devices, "laptop");
    let other = paired(&devices, "phone");
    let seen = devices.seen(device.id, || NOW + 9, || true).expect("write");
    assert_eq!(seen.and_then(|device| device.last_seen), Some(NOW + 9));
    assert!(!devices.revoke("laptop", NOW + 10).expect("revoke").code);
    assert_eq!(
        devices.seen(device.id, || NOW + 11, || true).expect("read"),
        None
    );
    let kept = devices.get(device.id).expect("read").expect("kept");
    assert_eq!(
        (kept.last_seen, kept.revoked),
        (Some(NOW + 9), Some(NOW + 10))
    );
    let again = devices.revoke("laptop", NOW + 12).expect("read");
    assert_eq!(again, Revoked::default());
    assert!(devices
        .seen(other.id, || NOW, || true)
        .expect("write")
        .is_some());

    // A code that is still open goes too, and so does an attempt at it.
    let opened = devices.open_pairing("laptop", Role::Editor, secret(1), NOW);
    assert!(opened.expect("open"));
    let pairing = devices
        .attempt_pairing(|| NOW)
        .expect("read")
        .expect("open");
    assert!(devices.revoke("laptop", NOW).expect("revoke").code);
    let late = devices.complete_pairing(pairing.id, secret(2), BOARD, || NOW, || true);
    assert_eq!(late.expect("read"), None);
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
