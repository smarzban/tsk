use super::git::{
    git_command, git_failure, remote_command, repos_dir, Login, Remote, REPOS_DIR, STALE_LOCK_AGE,
    TEST_GIT,
};
use super::machine::{
    backup_log, is_machine_id, machine_id_with, machine_label, new_machine_id, MACHINE_ID_FILE,
};
use super::redact::target_error;
use super::schedule::{
    load_status, open_lock, save_status, trigger_flag, StatusFile, PENDING_LOCK_FILE,
    PROBE_FILE_PREFIX, REPACK_EVERY, RUN_LOCK_FILE, STATUS_FILE,
};
use super::*;
use crate::git_fixture::Fixture;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "tsk-backup-{label}-{}-{}-{}",
            std::process::id(),
            now_nanos(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("temp dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const DAY: u64 = DAY_SECS;
const HOUR: u64 = 3_600;

fn at(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

fn git_in(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// An empty bare repository under `root`.
fn bare_repo(root: &Path) -> PathBuf {
    static BUILT: OnceLock<Fixture> = OnceLock::new();
    let built = BUILT.get_or_init(|| {
        Fixture::build(|root, git| {
            let remote = root.join("remote.git");
            fs::create_dir_all(&remote).expect("remote");
            // Not `main`: the first push must follow the remote's own default branch, as on
            // Git for Windows, whose `init` still defaults to `master`.
            git.run(
                &remote,
                &["init", "--quiet", "--bare", "--initial-branch=trunk"],
            );
        })
    });
    built.write_to(root);
    root.join("remote.git")
}

/// A state dir under `root` whose one target is `remote`, plus `extra` entry keys.
fn state_with_target(root: &Path, remote: &Path, extra: &str) -> PathBuf {
    let state = root.join("state");
    fs::create_dir_all(&state).expect("state");
    fs::write(
        state.join("config.toml"),
        format!(
            "[[backup]]\nurl = {:?}\n{extra}",
            remote.display().to_string()
        ),
    )
    .expect("config");
    state
}

/// Commits on every branch of `remote`.
fn commits(remote: &Path) -> usize {
    git_in(remote, &["rev-list", "--count", "--all"])
        .trim()
        .parse()
        .unwrap_or(0)
}

/// Write a valid store holding one task titled `title`; returns its bytes.
fn write_store(dir: &Path, title: &str) -> Vec<u8> {
    let mut state = crate::domain::DomainState::new();
    state
        .create(
            title,
            None,
            crate::domain::TaskScope::Global,
            crate::domain::ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    let bytes = serde_json::to_vec_pretty(&state).expect("json");
    fs::write(dir.join("tsk.json"), &bytes).expect("store");
    bytes
}

#[test]
fn stamps_and_human_times_read_in_utc() {
    assert_eq!(utc_stamp(at(951_782_400)), "20000229T000000Z");
    assert_eq!(utc_stamp(at(1_792_135_428)), "20261016T072348Z");
    assert_eq!(human_time(1_792_135_428), "2026-10-16 07:23 UTC");
    assert!(utc_stamp(at(100)) < utc_stamp(at(1_000_000)));
}

#[test]
fn due_follows_each_frequency() {
    let never = TargetStatus::default();
    let now = 10 * DAY;
    assert!(is_due(Every::Save, Trigger::Save, &never, now));
    assert!(!is_due(Every::Save, Trigger::Open, &never, now));
    for trigger in [Trigger::Save, Trigger::Open] {
        assert!(
            is_due(Every::Daily, trigger, &never, now),
            "never backed up"
        );
    }
    let recent = |ago: u64| TargetStatus {
        last_success: Some(now - ago),
        last_attempt: Some(now - ago),
        ..TargetStatus::default()
    };
    assert!(!is_due(
        Every::Daily,
        Trigger::Save,
        &recent(23 * HOUR),
        now
    ));
    assert!(is_due(Every::Daily, Trigger::Save, &recent(24 * HOUR), now));
    assert!(is_due(Every::Daily, Trigger::Open, &recent(24 * HOUR), now));
    let failed = |ago: u64| TargetStatus {
        last_success: Some(now - 2 * DAY),
        last_attempt: Some(now - ago),
        last_error: Some("offline".into()),
        ..TargetStatus::default()
    };
    assert!(
        !is_due(Every::Daily, Trigger::Save, &failed(60), now),
        "retry backs off"
    );
    assert!(is_due(Every::Daily, Trigger::Save, &failed(11 * 60), now));
}

#[test]
fn targets_parse_with_defaults_and_refuse_bad_entries() {
    let targets = parse_targets(
        r#"
[agent.claude]
command = ["claude"]

[[backup]]
url = "git@github.com:me/tsk-backup.git"

[[backup]]
kind = "git"
url = "/srv/tsk.git"
every = "daily"
"#,
    )
    .expect("parses");
    assert_eq!(targets.len(), 2);
    assert_eq!(
        (targets[0].kind, targets[0].every),
        (Kind::Git, Every::Save)
    );
    assert_eq!(
        (targets[1].kind, targets[1].every),
        (Kind::Git, Every::Daily)
    );
    let inline = parse_targets(r#"backup = [{ url = "/x.git", every = "daily" }]"#)
        .expect("inline list parses");
    assert_eq!(inline[0].every, Every::Daily);
    for gone in ["open", "twice-daily"] {
        let error = parse_targets(&format!("[[backup]]\nurl = \"/x\"\nevery = \"{gone}\""))
            .expect_err(gone);
        assert!(error.contains("not save or daily"), "{error}");
    }
    for (bad, why) in [
        ("[[backup]]\nevery = \"save\"", "url is required"),
        (
            "[[backup]]\nkind = \"folder\"\nurl = \"/x\"",
            "kind \"folder\" is not git",
        ),
        (
            "[[backup]]\nurl = \"/x\"\npath = \"/y\"",
            "unknown key \"path\"",
        ),
        (
            "[[backup]]\nurl = \"/x\"\nkeep_last = 2",
            "unknown key \"keep_last\"",
        ),
        (
            "[[backup]]\nurl = \"/x\"\nevery = \"hourly\"",
            "not save or daily",
        ),
        ("backup = 3", "list of [[backup]]"),
    ] {
        let error = parse_targets(bad).expect_err(bad);
        assert!(error.contains(why), "{bad}: {error}");
    }
}

#[test]
fn starter_backup_example_parses_once_uncommented() {
    let starter = crate::agents::STARTER_CONFIG;
    assert!(parse_targets(starter).expect("starter parses").is_empty());
    let mut in_block = false;
    let uncommented = starter
        .lines()
        .map(|line| {
            in_block = line == "# [[backup]]" || (in_block && !line.is_empty());
            if in_block {
                line.strip_prefix("# ").unwrap_or(line)
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let targets = parse_targets(&uncommented).expect("example parses");
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].every, Every::Save);
    assert!(targets[0].location.contains("github.com"));
}

#[test]
fn other_config_readers_ignore_backup_tables() {
    let content = "[[backup]]\nurl = \"/x.git\"\n\n[agent.a]\ncommand = [\"a\"]\n";
    let dir = TempDir::new("readers");
    fs::write(dir.0.join("config.toml"), content).expect("write");
    assert!(crate::agents::AgentProfiles::load(&dir.0)
        .expect("profiles load")
        .get("a")
        .is_some());
    crate::agents::BoardDefaults::load(&dir.0).expect("board defaults load");
    crate::agents::MergeMethod::load(&dir.0).expect("merge method loads");
}

#[test]
fn add_and_remove_keep_the_rest_of_config_toml() {
    let dir = TempDir::new("config");
    let original = "# my notes\n[agent.a]\ncommand = [\"a\"] # keep me\n";
    fs::write(dir.0.join("config.toml"), original).expect("write");
    let (target, outcome) = add_target(&dir.0, "git@h:me/one.git", None).expect("add");
    assert_eq!((outcome, target.every), (AddOutcome::Added, Every::Save));
    let (_, outcome) = add_target(&dir.0, "/r.git", Some(Every::Daily)).expect("second");
    assert_eq!(outcome, AddOutcome::Added);
    let (_, again) = add_target(&dir.0, "git@h:me/one.git", None).expect("again");
    assert_eq!(again, AddOutcome::Unchanged);
    let (updated, outcome) =
        add_target(&dir.0, "git@h:me/one.git", Some(Every::Daily)).expect("update");
    assert_eq!(
        (outcome, updated.every),
        (AddOutcome::Updated, Every::Daily)
    );
    let content = fs::read_to_string(dir.0.join("config.toml")).expect("read");
    assert!(content.starts_with(original), "{content}");
    assert!(
        !content.contains("kind"),
        "a git entry needs no kind: {content}"
    );
    let targets = load_targets(&dir.0).expect("load");
    assert_eq!(targets.len(), 2);
    assert_eq!(targets[0].every, Every::Daily);

    assert_eq!(
        remove_target(&dir.0, "2").expect("by number").location,
        "/r.git"
    );
    assert_eq!(
        remove_target(&dir.0, "git@h:me/one.git")
            .expect("by url")
            .location,
        "git@h:me/one.git"
    );
    assert!(remove_target(&dir.0, "git@h:me/one.git").is_err());
    assert_eq!(
        fs::read_to_string(dir.0.join("config.toml")).expect("read"),
        original,
        "the last remove drops the empty table"
    );
}

#[test]
fn add_creates_config_toml_in_a_fresh_state_dir() {
    let dir = TempDir::new("fresh");
    add_target(&dir.0, "file:///r.git", None).expect("add");
    assert_eq!(load_targets(&dir.0).expect("load")[0].every, Every::Save);
}

#[test]
fn machine_id_is_generated_once() {
    let dir = TempDir::new("machine");
    let first = machine_id(&dir.0).expect("id");
    assert_eq!(machine_id(&dir.0).expect("again"), first);
    assert!(is_machine_id(&first), "{first}");
    let host = hostname();
    assert!(host
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
}

fn is_readable_id(id: &str, host: &str) -> bool {
    id.strip_prefix(host)
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|random| {
            random.len() == 8
                && random
                    .chars()
                    .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
        })
}

#[test]
fn a_new_machine_id_names_the_host_and_survives_a_rename() {
    let dir = TempDir::new("readable-machine");
    let first = machine_id_with(&dir.0, "devbox").expect("id");
    assert!(is_readable_id(&first, "devbox"), "{first}");
    assert!(is_machine_id(&first), "{first}");
    assert_eq!(machine_id_with(&dir.0, "laptop").expect("renamed"), first);
    let other = TempDir::new("readable-machine");
    let second = machine_id_with(&other.0, "devbox").expect("id");
    assert_ne!(second, first, "two machines with one host name stay apart");
}

#[test]
fn an_old_hex_machine_id_is_kept() {
    let dir = TempDir::new("old-machine");
    let old = "664a1c4ad56949789cfd7fad8a698b90";
    fs::write(dir.0.join(MACHINE_ID_FILE), format!("{old}\n")).expect("write");
    assert_eq!(machine_id_with(&dir.0, "devbox").expect("id"), old);
}

#[test]
fn any_host_name_makes_a_valid_machine_id() {
    for (host, label) in [
        ("my--box", "my-box"),
        ("a---b-", "a-b"),
        ("-x", "x"),
        ("", "machine"),
        ("---", "machine"),
        (&"h".repeat(40), &"h".repeat(32)),
    ] {
        let id = new_machine_id(host);
        assert!(is_machine_id(&id), "{host:?} -> {id}");
        assert!(is_readable_id(&id, label), "{host:?} -> {id}");
    }
}

#[test]
fn machine_ids_are_lowercase_words_joined_by_single_hyphens() {
    for id in [
        "664a1c4ad56949789cfd7fad8a698b90",
        "devbox-664a1c4a",
        "my-mac-mini-0123abcd",
        &"a".repeat(64),
    ] {
        assert!(is_machine_id(id), "{id}");
    }
    for id in [
        "-devbox1",
        "devbox1-",
        "dev--box1",
        "Devbox-664a1c4a",
        "../machine",
        "dev box-1234",
        "abc1234",
        &"a".repeat(65),
    ] {
        assert!(!is_machine_id(id), "{id}");
    }
    assert_eq!(
        machine_label("664a1c4ad56949789cfd7fad8a698b90"),
        "664a1c4a"
    );
    assert_eq!(machine_label("devbox-664a1c4a"), "devbox-664a1c4a");
}

#[test]
fn counts_tasks_without_notices_or_deleted() {
    let document = br#"{"format_version":6,"tasks":[{"title":"a"},{"title":"n","notice":{"kind":"x"}},{"title":"d","soft_deleted":true},{"title":"b","notice":null}]}"#;
    assert_eq!(count_tasks(document), Some(2));
    assert_eq!(count_tasks(b"nope"), None);
}

#[test]
fn a_run_follows_its_trigger_and_skips_an_unchanged_store() {
    let root = TempDir::new("run");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "");
    let now = 400 * DAY;
    assert_eq!(
        run(&state, RunMode::Due(Trigger::Save), at(now)).expect("run")[0].1,
        Ok(RunOutcome::NoStore)
    );
    let mut last = Vec::new();
    for (index, title) in ["a1", "a2"].iter().enumerate() {
        last = write_store(&state, title);
        let results =
            run(&state, RunMode::Due(Trigger::Save), at(now + index as u64)).expect("run");
        assert!(
            matches!(results[0].1, Ok(RunOutcome::Written(_))),
            "{results:?}"
        );
    }
    assert_eq!(commits(&remote), 2, "one commit per backup");
    let results = run(&state, RunMode::Due(Trigger::Save), at(now + 10)).expect("run");
    assert_eq!(
        results[0].1,
        Ok(RunOutcome::UpToDate),
        "same bytes are not pushed twice"
    );
    let results = run(&state, RunMode::Due(Trigger::Open), at(now + 11)).expect("run");
    assert_eq!(results[0].1, Ok(RunOutcome::NotDue));
    let machine = machine_id(&state).expect("machine");
    let (versions, failures) = list_versions(&state, false).expect("versions");
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(versions.len(), 2);
    assert_eq!(read_version(&versions[0]).expect("read"), last);
    // Keyed by machine id, listed by host name and task count from the commit message.
    assert_eq!(versions[0].machine_id, machine);
    assert_eq!(versions[0].machine, hostname());
    assert_eq!(versions[0].tasks, Some(1));
    let machine_toml = git_in(
        &remote,
        &["show", &format!("HEAD:machines/{machine}/machine.toml")],
    );
    assert!(
        machine_toml.contains(&format!("hostname = {:?}", hostname())),
        "{machine_toml}"
    );
    let message = git_in(&remote, &["log", "-1", "--format=%B"]);
    for line in [
        format!("machine: {machine}"),
        "tasks: 1".to_string(),
        format!("format: {}", crate::domain::STORE_FORMAT_VERSION),
        format!("tsk: {}", env!("CARGO_PKG_VERSION")),
    ] {
        assert!(message.contains(&line), "{line} in {message}");
    }
}

#[test]
fn versions_made_in_one_second_list_newest_first() {
    let root = TempDir::new("same-second");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "");
    let mut written = Vec::new();
    for n in 0..3 {
        written.push(write_store(&state, &format!("n{n}")));
        run(&state, RunMode::Now, at(DAY)).expect("run");
    }
    let (versions, _) = list_versions(&state, false).expect("versions");
    let bodies: Vec<Vec<u8>> = versions
        .iter()
        .map(|version| read_version(version).expect("read"))
        .collect();
    written.reverse();
    assert_eq!(bodies, written);
}

#[test]
fn a_failing_target_shows_on_every_board_open_until_it_succeeds() {
    let root = TempDir::new("fail");
    let missing = root.0.join("no-such-repo.git");
    let state = state_with_target(&root.0, &missing, "");
    write_store(&state, "x");
    let results = run(&state, RunMode::Now, at(DAY)).expect("run");
    assert!(results[0]
        .1
        .as_ref()
        .is_err_and(|e| e.contains("git clone failed")));
    let listed = statuses(&state).expect("statuses");
    assert!(listed[0].1.last_error.is_some());
    for open in 0..3 {
        let message = failure_message(&state).expect("every open shows it");
        assert!(
            message.starts_with("backup failed: git clone failed"),
            "open {open}: {message}"
        );
    }
    fs::create_dir_all(&missing).expect("repo");
    git_in(&missing, &["init", "--quiet", "--bare"]);
    let results = run(&state, RunMode::Now, at(DAY + 1)).expect("run");
    assert!(results[0].1.is_ok(), "{results:?}");
    assert_eq!(failure_message(&state), None, "gone once it succeeds");
}

#[test]
fn a_broken_backup_config_shows_on_every_board_open_with_or_without_a_status_file() {
    let root = TempDir::new("broken-config");
    let state = state_with_target(&root.0, &root.0.join("r.git"), "every = \"Daily\"\n");
    let expected = "backup off: config.toml: [[backup]] 1: every \"Daily\" is not save or daily";
    assert!(!state.join(STATUS_FILE).exists());
    assert_eq!(failure_message(&state).as_deref(), Some(expected));
    save_status(&state, &StatusFile::default()).expect("status");
    assert_eq!(failure_message(&state).as_deref(), Some(expected));
    assert!(!any_due(&state, Trigger::Open, DAY), "still runs nothing");
}

#[test]
fn a_config_without_targets_shows_nothing() {
    let root = TempDir::new("no-targets");
    fs::write(root.0.join("config.toml"), "[board]\n").expect("config");
    assert_eq!(failure_message(&root.0), None);
    save_status(&root.0, &StatusFile::default()).expect("status");
    assert_eq!(failure_message(&root.0), None);
}

#[test]
fn a_broken_backup_config_message_never_holds_a_token() {
    let root = TempDir::new("broken-token");
    let state = state_with_target(
        &root.0,
        &root.0.join("r.git"),
        "every = \"https://me:S3CRET@h/x.git\"\n",
    );
    let message = failure_message(&state).expect("shown");
    assert!(message.starts_with("backup off: "), "{message}");
    assert!(!message.contains("S3CRET"), "{message}");
    assert!(message.contains("***@h"), "{message}");
}

#[test]
fn an_escape_glued_to_a_scheme_never_shows_a_token() {
    let root = TempDir::new("broken-escape");
    for extra in [
        "every = \"\\nhttps://TOKEN@h/x.git\"\n",
        "kind = \"\\nhttps://TOKEN@h/x.git\"\n",
        "\"\\nhttps://TOKEN@h/x.git\" = 1\n",
    ] {
        let state = state_with_target(&root.0, &root.0.join("r.git"), extra);
        let message = failure_message(&state).expect("shown");
        assert!(!message.contains("TOKEN"), "{extra}: {message}");
        assert!(message.contains("https://***@h"), "{extra}: {message}");
    }
}

#[test]
fn a_run_that_loses_the_waiter_slot_leaves_its_trigger_to_the_waiter() {
    let root = TempDir::new("union");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "every = \"save\"\n");
    write_store(&state, "a1");
    // A waiter holds the slot when a save's run arrives: that run exits at once.
    let slot = open_lock(&state, PENDING_LOCK_FILE).expect("slot");
    slot.try_lock().expect("take the slot");
    assert!(run(&state, RunMode::Due(Trigger::Save), at(DAY))
        .expect("save run")
        .is_empty());
    // Unlock, as `LockGuard` does: closing alone leaves the lock with any child a parallel
    // test is spawning at that moment, which shares the open file until it execs.
    slot.unlock().expect("release the slot");
    // The waiter was started by a board open; it still backs up for the save.
    let results = run(&state, RunMode::Due(Trigger::Open), at(DAY + 1)).expect("waiter");
    assert!(
        matches!(results[0].1, Ok(RunOutcome::Written(_))),
        "{results:?}"
    );
    write_store(&state, "a2");
    let results = run(&state, RunMode::Due(Trigger::Open), at(DAY + 2)).expect("next");
    assert_eq!(results[0].1, Ok(RunOutcome::NotDue), "the flag is used up");
}

#[test]
fn a_waiting_run_never_pushes_to_a_target_removed_meanwhile() {
    let root = TempDir::new("removed");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "");
    write_store(&state, "a1");
    // A run is pushing (it holds the run lock) when a save starts the waiter.
    let running = open_lock(&state, RUN_LOCK_FILE).expect("lock");
    running.lock().expect("hold the run lock");
    let waiter = {
        let state = state.clone();
        std::thread::spawn(move || run(&state, RunMode::Due(Trigger::Save), at(DAY)))
    };
    // It records its trigger just before it queues on the run lock.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !trigger_flag(&state, Trigger::Save).exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the waiter never queued"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(300));
    // Meanwhile the user removes the target (as `tsk backup remove` writes it).
    fs::write(state.join("config.toml"), "").expect("config");
    running.unlock().expect("release");
    let results = waiter.join().expect("waiter").expect("run");
    assert!(results.is_empty(), "{results:?}");
    assert_eq!(commits(&remote), 0);
    assert!(
        load_status(&state).targets.is_empty(),
        "no status resurrected"
    );
}

#[test]
fn remove_waits_for_a_running_backup() {
    let root = TempDir::new("remove-lock");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "");
    let running = open_lock(&state, RUN_LOCK_FILE).expect("lock");
    running.lock().expect("hold the run lock");
    let remover = {
        let state = state.clone();
        std::thread::spawn(move || remove_target(&state, "1"))
    };
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        load_targets(&state).expect("targets").len(),
        1,
        "config.toml untouched while a run holds the lock"
    );
    running.unlock().expect("release");
    remover.join().expect("remover").expect("removed");
    assert!(load_targets(&state).expect("targets").is_empty());
}

#[test]
fn add_waits_for_a_running_backup() {
    let root = TempDir::new("add-lock");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "");
    let running = open_lock(&state, RUN_LOCK_FILE).expect("lock");
    running.lock().expect("hold the run lock");
    let adder = {
        let state = state.clone();
        std::thread::spawn(move || add_target(&state, "/srv/other.git", None))
    };
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        load_targets(&state).expect("targets").len(),
        1,
        "config.toml untouched while a run holds the lock"
    );
    running.unlock().expect("release");
    adder.join().expect("adder").expect("added");
    assert_eq!(load_targets(&state).expect("targets").len(), 2);
}

#[test]
fn only_machine_id_directories_are_listed() {
    let root = TempDir::new("hostile-machine");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "");
    write_store(&state, "mine");
    run(&state, RunMode::Now, at(DAY)).expect("run");
    // Another writer to a shared repository adds a directory whose name is a command.
    let work = root.0.join("work");
    git_in(
        &root.0,
        &["clone", "--quiet", remote.to_str().expect("utf-8"), "work"],
    );
    let hostile = work.join("machines").join("x$(touch pwned)");
    fs::create_dir_all(&hostile).expect("dir");
    fs::write(hostile.join("tsk.json"), "{}").expect("file");
    git_in(&work, &["add", "-A"]);
    git_in(
        &work,
        &["commit", "--quiet", "-m", "tsk backup\n\nhostname: evil"],
    );
    git_in(&work, &["push", "--quiet", "origin", "HEAD"]);
    let (versions, failures) = list_versions(&state, true).expect("list");
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(versions.len(), 1, "{versions:?}");
    assert!(versions.iter().all(|v| is_machine_id(&v.machine_id)));
}

#[test]
fn a_repository_with_old_and_new_machine_folders_lists_and_restores_both() {
    let root = TempDir::new("mixed-machines");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "");
    let mine = write_store(&state, "mine");
    run(&state, RunMode::Now, at(DAY)).expect("run");
    let new = machine_id(&state).expect("machine");
    assert!(new.contains('-'), "{new}");
    // A machine still on an old 32-hex id, backing up without a host name.
    let old = "664a1c4ad56949789cfd7fad8a698b90";
    let work = root.0.join("work");
    git_in(
        &root.0,
        &["clone", "--quiet", remote.to_str().expect("utf-8"), "work"],
    );
    let folder = work.join("machines").join(old);
    fs::create_dir_all(&folder).expect("dir");
    fs::write(folder.join("tsk.json"), "{\"tasks\":[]}").expect("file");
    git_in(&work, &["add", "-A"]);
    git_in(&work, &["commit", "--quiet", "-m", "tsk backup"]);
    git_in(&work, &["push", "--quiet", "origin", "HEAD"]);
    let (versions, failures) = list_versions(&state, true).expect("list");
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(versions.len(), 2, "{versions:?}");
    let by_id = |id: &str| {
        versions
            .iter()
            .find(|v| v.machine_id == id)
            .unwrap_or_else(|| panic!("{id} in {versions:?}"))
    };
    assert_eq!(by_id(old).machine, "664a1c4a");
    assert_eq!(read_version(by_id(old)).expect("old"), b"{\"tasks\":[]}");
    assert_eq!(by_id(&new).machine, hostname());
    assert_eq!(read_version(by_id(&new)).expect("new"), mine);
    let listed = git_in(&remote, &["ls-tree", "-r", "--name-only", "HEAD"]);
    assert!(
        listed.contains(&format!("machines/{new}/tsk.json")),
        "{listed}"
    );
    assert!(
        listed.contains(&format!("machines/{old}/tsk.json")),
        "{listed}"
    );
}

#[test]
fn credentials_in_backup_urls_are_never_pushed() {
    let pushed = sanitized_config(
        "[[backup]]\nurl = \"https://me:ghp_s3cret@github.com/me/b.git\" # mine\n\n[[backup]]\nurl = \"ssh://git:pw@host/x.git\"\n\n[[backup]]\nurl = \"git@github.com:me/b.git\"\n",
    )
    .expect("parses");
    assert!(
        !pushed.contains("s3cret") && !pushed.contains(":pw@"),
        "{pushed}"
    );
    assert!(
        pushed.contains("url = \"https://github.com/me/b.git\"\n"),
        "{pushed}"
    );
    assert!(pushed.contains("ssh://git@host/x.git"), "{pushed}");
    assert!(pushed.contains("git@github.com:me/b.git"), "{pushed}");
    assert_eq!(
        without_credentials("https://TOKEN@github.com/a.git").as_deref(),
        Some("https://github.com/a.git")
    );
    assert_eq!(without_credentials("ssh://git@host/a.git"), None);
    assert_eq!(without_credentials("https://github.com/a@b.git"), None);
}

#[test]
fn environment_master_and_serve_secrets_are_never_pushed() {
    let config = r#"
[env]
TOKEN = "s3cret-01"

[env.linux] # s3cret-02
ssh = "sam:s3cret-03@linux"
tsk = "/home/sam/bin/tsk"
host = "herdr"
id = "linux-664a1c4a"
password = "s3cret-04"
env = { KEY = "s3cret-05" }

[env.uri]
ssh = "ssh://sam:s3cret-06@linux:22"
tsk = ["s3cret-07", { a = "s3cret-08" }]

[env.odd]
ssh = "ssh://sam:s3cret/09@linux"
host = "sam:s3cret-15@linux"

[master]
ssh = "sam@mac"
url = "https://sam:s3cret-10@mac.example/board?token=s3cret-11#s3cret-12"
token = "s3cret-13"

[serve]
allowed_roots = ["/home/sam/code", "~/work"]
secret = ["s3cret-14"]

[agent.pi]
command = ["pi"]
"#;
    let pushed = sanitized_config(config).expect("parses");
    assert!(!pushed.contains("s3cret"), "{pushed}");
    let after: toml_edit::DocumentMut = pushed.parse().expect("pushed config parses");
    let linux = &after["env"]["linux"];
    assert_eq!(linux["ssh"].as_str(), Some("sam@linux"));
    assert_eq!(linux["tsk"].as_str(), Some("/home/sam/bin/tsk"));
    assert_eq!(linux["host"].as_str(), Some("herdr"));
    assert_eq!(linux["id"].as_str(), Some("linux-664a1c4a"));
    for left_out in [
        &after["env"]["TOKEN"],
        &linux["password"],
        &linux["env"],
        &after["env"]["uri"]["tsk"],
        &after["env"]["odd"]["ssh"],
        &after["env"]["odd"]["host"],
        &after["master"]["token"],
        &after["serve"]["secret"],
    ] {
        assert_eq!(left_out.as_str(), Some(ENV_PLACEHOLDER), "{pushed}");
    }
    assert_eq!(
        after["env"]["uri"]["ssh"].as_str(),
        Some("ssh://sam@linux:22")
    );
    assert_eq!(after["master"]["ssh"].as_str(), Some("sam@mac"));
    assert_eq!(
        after["master"]["url"].as_str(),
        Some("https://mac.example/board")
    );
    let roots = after["serve"]["allowed_roots"].as_array().expect("roots");
    assert_eq!(roots.len(), 2);
    assert!(crate::agents::AgentProfiles::parse_for_tests(&pushed));

    // A bare user name is a token in a URL of any scheme, and an `@` in a path is only an `@`.
    for (url, left) in [
        ("wss://s3cret@mac/board", "wss://mac/board"),
        ("s3cret@mac:7788", "mac:7788"),
        ("http://127.0.0.1:7788", "http://127.0.0.1:7788"),
        ("ws://sam:s3cret/x@mac", ENV_PLACEHOLDER),
        // A `://` inside a query is not the address's own scheme.
        (
            "board:7788?token=s3cret&next=https://example.org",
            "board:7788",
        ),
        (
            "mac:7788/board?token=s3cret&next=https://example.org",
            "mac:7788/board",
        ),
        ("mac#s3cret://x", "mac"),
        (
            "http://mac/board?next=https://s3cret.example",
            "http://mac/board",
        ),
        // Not clearly one address: left out whole.
        ("sam:s3cret://mac", ENV_PLACEHOLDER),
        ("mac/s3cret=https://example.org", ENV_PLACEHOLDER),
        ("7s3cret://mac", ENV_PLACEHOLDER),
        ("mac token=s3cret", ENV_PLACEHOLDER),
    ] {
        let pushed = sanitized_config(&format!("[master]\nurl = \"{url}\"\n")).expect(url);
        let after: toml_edit::DocumentMut = pushed.parse().expect("parses");
        assert_eq!(after["master"]["url"].as_str(), Some(left), "{url}");
    }
    let paths =
        "[env.win]\ntsk = 'C:\\tools\\tsk@0.16\\tsk.exe'\n[serve]\nallowed_roots = ['D:\\a@b#c']\n";
    let after: toml_edit::DocumentMut = sanitized_config(paths)
        .expect("parses")
        .parse()
        .expect("pushed config parses");
    assert_eq!(
        after["env"]["win"]["tsk"].as_str(),
        Some(r"C:\tools\tsk@0.16\tsk.exe")
    );
    assert_eq!(
        after["serve"]["allowed_roots"][0].as_str(),
        Some(r"D:\a@b#c")
    );

    // Every other shape TOML allows for the same tables.
    for config in [
        "env = \"s3cret\"\nmaster = \"s3cret\"\nserve = [\"s3cret\"]\n",
        "[[env]]\na = \"s3cret\"\n[[master]]\nurl = \"s3cret\"\n[[serve]]\nx = \"s3cret\"\n",
        "[[env.linux]]\nssh = \"s3cret\"\n",
        "env = { linux = { ssh = \"sam:s3cret@linux\", key = \"s3cret\" } }\nmaster = { url = \"http://s3cret@mac\", k = \"s3cret\" }\n",
        "env.linux.key = \"s3cret\"\nmaster.key.deep = \"s3cret\"\n",
        "[env.linux.ssh]\nkey = \"s3cret\"\n[master.url]\nkey = \"s3cret\"\n",
    ] {
        let pushed = sanitized_config(config).expect(config);
        assert!(!pushed.contains("s3cret"), "{pushed}");
        assert!(pushed.parse::<toml_edit::DocumentMut>().is_ok(), "{pushed}");
    }
}

/// A list where one string belongs may be a command line: no word of it is pushed, and neither
/// is a string that is no value of that setting.
#[test]
fn a_wrong_shaped_environment_value_is_left_out_whole() {
    let command = r#"["sshpass", "-p", "s3cret", "ssh", "sam@box"]"#;
    for (table, key) in [
        ("env.box", "ssh"),
        ("env.box", "tsk"),
        ("env.box", "host"),
        ("env.box", "id"),
        ("master", "ssh"),
        ("master", "tsk"),
        ("master", "url"),
    ] {
        let mut wrong = vec![command, "[]", "7", "{ a = \"s3cret\" }"];
        match key {
            "ssh" => wrong.extend([
                "\"sshpass -p s3cret ssh sam@box\"",
                "\"-oProxyCommand=s3cret\"",
            ]),
            "host" => wrong.extend(["\"s3cret\"", "\"sam@s3cret\"", "\"Herdr\""]),
            "id" => wrong.extend(["\"S3cret-s3cret\""]),
            _ => {}
        }
        for value in wrong {
            let pushed = sanitized_config(&format!("[{table}]\n{key} = {value}\n")).expect(value);
            assert!(!pushed.contains("s3cret"), "{pushed}");
            assert!(
                pushed.contains(&format!("{key} = \"{ENV_PLACEHOLDER}\"")),
                "{pushed}"
            );
        }
    }
    let pushed = sanitized_config("[serve]\nallowed_roots = \"s3cret\"\n").expect("parses");
    assert!(!pushed.contains("s3cret"), "{pushed}");
    for host in ["herdr", "rex"] {
        let kept = format!("[env.box]\nhost = \"{host}\"\n");
        assert!(sanitized_config(&kept).expect("parses").contains(&kept));
    }
}

#[test]
fn asking_for_the_environment_id_never_creates_one() {
    let dir = TempDir::new("known-env");
    assert_eq!(known_env_id(&dir.0), None);
    assert!(!dir.0.join(MACHINE_ID_FILE).exists());
    let id = machine_id_with(&dir.0, "devbox").expect("id");
    assert_eq!(known_env_id(&dir.0).expect("known").as_str(), id);
}

#[test]
fn a_prefixed_bare_https_token_is_not_pushed() {
    let cases = [
        (
            " https://dummy-token@example.test/repo.git",
            " https://example.test/repo.git",
            " https://***@example.test/repo.git",
        ),
        (
            "\nhttps://dummy-token@example.test/repo.git",
            "\nhttps://example.test/repo.git",
            "\nhttps://***@example.test/repo.git",
        ),
        (
            " https://me:pw@example.test/repo.git",
            " https://example.test/repo.git",
            " https://***@example.test/repo.git",
        ),
    ];
    for (url, stripped, shown) in cases {
        assert_eq!(
            without_credentials(url).as_deref(),
            Some(stripped),
            "{url:?}"
        );
        assert_eq!(shown_location(url), shown, "{url:?}");
        assert!(
            !shown.contains("dummy-token") && !shown.contains("pw@"),
            "{shown}"
        );
    }
    assert_eq!(without_credentials(" ssh://git@host/a.git"), None);
    assert_eq!(
        shown_location(" ssh://git@host/a.git"),
        " ssh://git@host/a.git"
    );
    let pushed = sanitized_config(
        "[[backup]]\nurl = \" https://dummy-token@example.test/repo.git\"\n\n[[backup]]\nurl = \"\\nhttps://dummy-token@example.test/repo.git\"\n",
    )
    .expect("parses");
    assert!(!pushed.contains("dummy-token"), "{pushed}");
    let targets = parse_targets(&pushed).expect("targets");
    assert_eq!(targets[0].location, " https://example.test/repo.git");
    assert_eq!(targets[1].location, "\nhttps://example.test/repo.git");
}

#[test]
fn credentials_in_an_inline_backup_list_are_never_pushed() {
    let config = "backup = [{ url = \"https://me:ghp_s3cret@github.com/me/b.git\" }, { url = \"ssh://git:pw@host/x.git\", every = \"daily\" }]\n";
    assert_eq!(parse_targets(config).expect("parses").len(), 2);
    let pushed = sanitized_config(config).expect("parses");
    assert!(
        !pushed.contains("s3cret") && !pushed.contains(":pw@"),
        "{pushed}"
    );
    assert!(pushed.contains("https://github.com/me/b.git"), "{pushed}");
    assert!(pushed.contains("ssh://git@host/x.git"), "{pushed}");
}

#[test]
fn a_password_holding_any_sub_delimiter_is_hidden_whole() {
    for c in "!$&'()*+,;=".chars() {
        let url = format!("https://me:sec{c}ret@host/x.git");
        assert_eq!(shown_location(&url), "https://***@host/x.git", "{c}");
        assert_eq!(
            redacted(&format!("fatal: '{url}' failed")),
            "fatal: 'https://***@host/x.git' failed",
            "{c}"
        );
    }
}

#[test]
fn redacting_never_splits_a_character() {
    assert_eq!(redacted("remote: é://x"), "remote: é://x");
    assert_eq!(redacted("é://me:pw@h/x"), "é://me:***@h/x");
    assert_eq!(redacted("日本https://t@h/x"), "日本https://***@h/x");
    assert_eq!(
        redacted("https://t@hé/x 😀://a:b@c"),
        "https://***@hé/x 😀://a:***@c"
    );
    let pieces = [
        "://", "@", ":", "é", "日", "'", "/", " ", "a", "https", "-", "+", "😀", "?", "#",
    ];
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    for _ in 0..5_000 {
        let mut text = String::new();
        for _ in 0..12 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            text.push_str(pieces[(seed % pieces.len() as u64) as usize]);
        }
        let once = redacted(&text);
        if !text.contains("://") {
            assert_eq!(once, text);
        }
    }
}

#[test]
fn a_shown_location_naming_two_targets_removes_neither() {
    let root = TempDir::new("remove-ambiguous");
    let state = root.0.join("state");
    fs::create_dir_all(&state).expect("state");
    fs::write(
        state.join("config.toml"),
        "[[backup]]\nurl = \"https://a:one@h/x.git\"\n\n[[backup]]\nurl = \"https://b:two@h/x.git\"\n",
    )
    .expect("config");
    let error = remove_target(&state, "https://***@h/x.git").expect_err("ambiguous");
    assert!(error.contains("names 2 targets"), "{error}");
    assert!(
        !error.contains(":one@") && !error.contains(":two@"),
        "{error}"
    );
    assert_eq!(load_targets(&state).expect("targets").len(), 2);
    let removed = remove_target(&state, "https://b:two@h/x.git").expect("full URL");
    assert_eq!(removed.location, "https://b:two@h/x.git");
    // One left: its shown form names it.
    remove_target(&state, "https://***@h/x.git").expect("shown form");
    assert!(load_targets(&state).expect("targets").is_empty());
}

#[test]
fn a_stored_error_never_holds_a_token() {
    // git would quote the token outside a URL here, had it been handed the token.
    let root = TempDir::new("stored-error");
    let url = "git://me:S3CRET@127.0.0.1:9/x.git";
    let state = state_with_target(&root.0, Path::new(url), "");
    write_store(&state, "a1");
    let results = run(&state, RunMode::Now, at(DAY)).expect("run");
    let returned = results[0].1.clone().expect_err("unreachable");
    let stored = load_status(&state)
        .targets
        .values()
        .find_map(|record| record.last_error.clone())
        .expect("an error is recorded");
    for error in [returned, stored, failure_message(&state).expect("shown")] {
        assert!(!error.contains("S3CRET"), "{error}");
        assert!(error.contains("me@127.0.0.1"), "{error}");
    }
}

#[test]
fn a_target_error_never_holds_a_token_inside_a_url() {
    // git strips userinfo from the http(s) URLs it quotes, and Git for Windows rewrites a
    // `file://` path through its shell, so no real run is portable here: this is the
    // message git prints for `file:///nope/https://me:S3CRET@h/x.git` on Unix.
    let target = Target::new("file:///nope/https://me:S3CRET@h/x.git".to_string());
    let error = target_error(
        &target,
        "git clone failed: fatal: '/nope/https://me:S3CRET@h/x.git' does not appear to be a \
         git repository"
            .to_string(),
    );
    assert!(!error.contains("S3CRET"), "{error}");
    assert!(error.contains("'/nope/https://***@h/x.git'"), "{error}");
}

#[test]
fn a_url_that_looks_like_an_option_is_only_a_url_for_an_existing_clone() {
    let root = TempDir::new("dash-set-url");
    let marker = root.0.join("ran");
    let url = format!("--upload-pack=touch {}", marker.display());
    let state = state_with_target(&root.0, Path::new(&url), "");
    write_store(&state, "a1");
    // A clone for this target already exists, so the run goes through `set-url`.
    let dir = repos_dir(&state).join(Target::new(url.clone()).id());
    fs::create_dir_all(&dir).expect("clone dir");
    git_in(&dir, &["init", "--quiet"]);
    git_in(&dir, &["remote", "add", "origin", "/nowhere.git"]);
    let results = run(&state, RunMode::Now, at(DAY)).expect("run");
    let error = results[0].1.clone().expect_err("no such repository");
    // set-url stored it as the URL, and fetch refused it as a path: no option was taken.
    assert_eq!(git_in(&dir, &["remote", "get-url", "origin"]).trim(), url);
    assert!(!error.contains("unknown option"), "{error}");
    assert!(error.contains("'--upload-pack=touch"), "{error}");
    assert!(!marker.exists());
}

#[test]
fn a_url_that_looks_like_an_option_is_only_a_repository() {
    let root = TempDir::new("dash-url");
    let marker = root.0.join("ran");
    let url = format!("--upload-pack=touch {}", marker.display());
    let state = state_with_target(&root.0, Path::new(&url), "");
    write_store(&state, "a1");
    let results = run(&state, RunMode::Now, at(DAY)).expect("run");
    let error = results[0].1.clone().expect_err("no such repository");
    assert!(error.contains("'--upload-pack=touch"), "{error}");
    assert!(!marker.exists());
}

#[test]
fn shown_locations_and_messages_hide_credentials() {
    assert_eq!(
        shown_location("https://me:ghp_s3cret@github.com/me/b.git"),
        "https://***@github.com/me/b.git"
    );
    assert_eq!(
        shown_location("https://TOKEN@github.com/a.git"),
        "https://***@github.com/a.git"
    );
    assert_eq!(
        shown_location("ssh://git:pw@host/x.git"),
        "ssh://git:***@host/x.git"
    );
    for plain in [
        "ssh://git@host/a.git",
        "git@github.com:me/b.git",
        "/srv/tsk.git",
        "https://github.com/a@b.git",
    ] {
        assert_eq!(shown_location(plain), plain);
    }
    assert_eq!(
        redacted("fatal: unable to access 'https://me:s3cret@example.invalid/b.git/': Could not resolve host"),
        "fatal: unable to access 'https://***@example.invalid/b.git/': Could not resolve host"
    );
    assert_eq!(
        redacted("ssh://git:pw@a/x and https://t@b/y"),
        "ssh://git:***@a/x and https://***@b/y"
    );
    assert_eq!(redacted("no url here"), "no url here");
}

#[test]
fn a_store_that_does_not_parse_is_never_pushed() {
    let root = TempDir::new("damaged");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "");
    fs::write(
        state.join("tsk.json"),
        b"{\"format_version\":6,\"tasks\":7}",
    )
    .expect("store");
    let results = run(&state, RunMode::Now, at(DAY)).expect("run");
    let error = results[0].1.clone().expect_err("refused");
    assert!(
        error.starts_with("store does not parse, not backed up"),
        "{error}"
    );
    assert_eq!(commits(&remote), 0);
    assert_eq!(
        statuses(&state).expect("status")[0].1.last_error,
        Some(error)
    );
}

#[test]
fn a_backup_carries_config_toml() {
    let root = TempDir::new("git-config");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "");
    let config = fs::read_to_string(state.join("config.toml")).expect("config");
    let config = sanitized_config(&config).expect("sanitized");
    write_store(&state, "with config");
    let results = run(&state, RunMode::Now, at(DAY)).expect("run");
    assert!(
        matches!(results[0].1, Ok(RunOutcome::Written(_))),
        "{results:?}"
    );
    let machine = machine_id(&state).expect("machine");
    let shown = git_in(
        &remote,
        &["show", &format!("HEAD:machines/{machine}/config.toml")],
    );
    assert_eq!(shown, config);
    let (versions, _) = list_versions(&state, false).expect("versions");
    assert!(version_config(&versions[0])
        .is_some_and(|hint| hint.contains(&format!("machines/{machine}/config.toml"))));
}

/// Whoever has the backups must not get in as a device, or pass as Home.
#[test]
fn paired_devices_and_credentials_never_leave_the_machine() {
    use crate::device::{Role, Secret};
    use crate::devices::{write_home, Devices, Entered, HomeCredentials, DEVICES_FILE, HOME_FILE};
    use uuid::Uuid;

    let root = TempDir::new("devices");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "");
    write_store(&state, "a task");
    let secret = |byte| Secret::new([byte; 32]);
    let devices = Devices::new(&state);
    let open = |name| {
        let opened = devices.open_pairing(name, Role::Editor, secret(0xa1), 1);
        assert!(opened.expect("open"));
    };
    open("laptop");
    let pairing = devices.attempt_pairing(|| 1).expect("read").expect("open");
    let generation = crate::store::TaskStore::new(&state).ensure_board_generation();
    let generation = generation.expect("a generation");
    let device = devices.complete_pairing(pairing.id, secret(0xa2), generation, || 1, || true);
    let Entered::Device(device) = device.expect("write") else {
        panic!("not paired");
    };
    open("phone");
    let home = HomeCredentials {
        version: HomeCredentials::VERSION,
        home_id: crate::domain::EnvId::parse("mac-664a1c4a").expect("id"),
        board_generation: Uuid::from_u128(1),
        device_id: device.id,
        name: "laptop".into(),
        urls: vec!["https://mac.example.ts.net".into()],
        ssh: None,
        token: secret(0xa3),
    };
    write_home(&state, &home).expect("write");

    run(&state, RunMode::Now, at(1_000)).expect("run");
    let tree = git_in(&remote, &["ls-tree", "-r", "--name-only", "HEAD"]);
    let names: Vec<&str> = tree
        .lines()
        .map(|path| path.rsplit('/').next().expect("a name"))
        .collect();
    assert_eq!(names, ["config.toml", "machine.toml", "tsk.json"]);
    // Every version of every file that was ever pushed.
    let pushed = git_in(&remote, &["log", "--all", "-p"]);
    assert!(pushed.contains("a task"));
    for secret in [secret(0xa1), secret(0xa2), secret(0xa3)] {
        assert!(!pushed.contains(&secret.to_hex()));
    }
    assert!(!pushed.contains(&device.id.to_string()));
    for name in [DEVICES_FILE, HOME_FILE] {
        assert!(state.join(name).exists() && !pushed.contains(name));
    }
}

#[test]
fn the_first_backup_nudge_shows_once_past_ten_tasks_and_never_with_a_target() {
    let state = TempDir::new("nudge");
    assert_eq!(take_backup_nudge(&state.0, NUDGE_AFTER_TASKS - 1), None);
    let message = take_backup_nudge(&state.0, NUDGE_AFTER_TASKS).expect("shown");
    assert!(message.contains("tsk backup setup"), "{message}");
    assert_eq!(take_backup_nudge(&state.0, 50), None, "only once ever");

    let root = TempDir::new("nudge-configured");
    let configured = state_with_target(&root.0, &root.0.join("r.git"), "");
    assert_eq!(take_backup_nudge(&configured, 50), None);
}

/// A backup remote whose `machines/<machine>/tsk.json`, or that machine's directory, is a
/// link out of the clone must never get the store written through it.
#[cfg(unix)]
#[test]
fn a_hostile_remote_cannot_redirect_a_git_backup_through_a_link() {
    for planted_dir in [false, true] {
        let root = TempDir::new("hostile");
        let remote = bare_repo(&root.0);
        let state = state_with_target(&root.0, &remote, "");
        let machine = machine_id(&state).expect("machine");
        let victim_dir = root.0.join("victim");
        fs::create_dir_all(&victim_dir).expect("victim dir");
        let victim = victim_dir.join("tsk.json");
        fs::write(&victim, b"precious").expect("victim");

        let work = root.0.join("work");
        fs::create_dir_all(work.join("machines")).expect("work");
        git_in(&work, &["init", "--quiet"]);
        let (link, link_target) = if planted_dir {
            (work.join("machines").join(&machine), victim_dir.clone())
        } else {
            fs::create_dir_all(work.join("machines").join(&machine)).expect("machine dir");
            (
                work.join("machines").join(&machine).join("tsk.json"),
                victim.clone(),
            )
        };
        std::os::unix::fs::symlink(&link_target, &link).expect("plant link");
        git_in(&work, &["add", "-A"]);
        git_in(&work, &["commit", "--quiet", "-m", "plant"]);
        git_in(
            &work,
            &[
                "push",
                "--quiet",
                remote.to_str().expect("utf-8"),
                "HEAD:refs/heads/main",
            ],
        );
        git_in(&remote, &["symbolic-ref", "HEAD", "refs/heads/main"]);

        write_store(&state, "store");
        let _ = run(&state, RunMode::Now, at(DAY)).expect("run");
        assert_eq!(
            fs::read(&victim).expect("victim"),
            b"precious",
            "planted_dir={planted_dir}"
        );
        let stray: Vec<_> = fs::read_dir(&victim_dir)
            .expect("victim dir")
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(
            stray.len(),
            1,
            "nothing written beside the victim: {stray:?}"
        );
    }
}

#[test]
fn verbatim_windows_paths_read_as_plain_paths() {
    assert_eq!(
        plain_path(r"\\?\C:\Users\me\remote.git"),
        r"C:\Users\me\remote.git"
    );
    assert_eq!(plain_path(r"\\?\D:"), r"D:");
    assert_eq!(
        plain_path(r"\\?\UNC\server\share\tsk"),
        r"\\server\share\tsk"
    );
    for unchanged in [
        r"\\?\Volume{0a1b}\tsk",
        r"\\?\C:relative",
        r"C:\Users\me",
        r"\\server\share",
        "/Users/me/repo.git",
    ] {
        assert_eq!(plain_path(unchanged), unchanged);
    }
}

#[test]
fn a_git_failure_keeps_the_whole_message() {
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;
    #[cfg(windows)]
    use std::os::windows::process::ExitStatusExt;
    let output = std::process::Output {
        status: std::process::ExitStatus::from_raw(1),
        stdout: Vec::new(),
        stderr: b"fatal: destination path 'x' already exists\n  and the repository exists.\n\n"
            .to_vec(),
    };
    assert_eq!(
        git_failure("clone", &output),
        "git clone failed: fatal: destination path 'x' already exists / and the repository exists."
    );
}

#[test]
fn env_values_never_leave_the_machine() {
    let root = TempDir::new("secrets");
    let remote = bare_repo(&root.0);
    let state = state_with_target(
        &root.0,
        &remote,
        "\n[agent.claude]\ncommand = [\"claude\"]\n[agent.claude.env]\nAPI_TOKEN = \"s3cret-token\" # mine\n\n[agent.pi]\ncommand = [\"pi\"]\nenv = { OTHER = \"inline-s3cret\" }\n",
    );
    write_store(&state, "x");
    let results = run(&state, RunMode::Now, at(DAY)).expect("run");
    assert!(
        matches!(results[0].1, Ok(RunOutcome::Written(_))),
        "{results:?}"
    );
    let machine = machine_id(&state).expect("machine");
    let pushed = git_in(
        &remote,
        &["show", &format!("HEAD:machines/{machine}/config.toml")],
    );
    assert!(!pushed.contains("s3cret"), "{pushed}");
    assert!(
        pushed.contains("API_TOKEN") && pushed.contains("OTHER"),
        "{pushed}"
    );
    assert!(pushed.contains(ENV_PLACEHOLDER), "{pushed}");
    assert!(pushed.starts_with("# Backed up by tsk."), "{pushed}");
    let parsed = crate::agents::AgentProfiles::parse_for_tests(&pushed);
    assert!(parsed, "the pushed file still parses as profiles");
    assert_eq!(
        sanitized_config("not = [toml"),
        None,
        "a broken file is not pushed"
    );
}

/// A secret is as readable in a comment as in a value: a key commented out to disable it, an
/// old token noted beside the new one.
#[test]
fn comments_never_leave_the_machine() {
    let config = r#"# s3cret-01 before everything
[agent.claude] # s3cret-02 beside a header
command = [ # s3cret-03 inside an array
    "claude", # s3cret-04 after an item
    # s3cret-05 before an item
    "--verbose",
    # s3cret-06 after the last item
] # s3cret-07 after an array
# prompt = "s3cret-08"
prompt = "Fix #12 # not a comment" # s3cret-09 after a string

[agent.claude.env]
API_TOKEN = "s3cret-10" # was s3cret-11
# OLD_TOKEN = "s3cret-12"

# [agent.pi]
# env = { KEY = "s3cret-13" }

[project."~/code/#app"] # s3cret-14
worktrees = "~/code/app-worktrees"

[board]
groups.default = "status" # s3cret-15 beside a dotted key

[[backup]] # s3cret-16
url = "https://me:s3cret-17@example.invalid/me/b.git" # s3cret-18
every = "daily"
# [[backup]]
# url = "https://me:s3cret-19@example.invalid/me/b.git"

[[backup]]
url = "/srv/backup.git"
# s3cret-20 after everything
"#;
    let pushed = sanitized_config(config).expect("sanitized");
    assert!(!pushed.contains("s3cret"), "{pushed}");

    // Everything else reads the same.
    let before: toml_edit::DocumentMut = config.parse().expect("config");
    let after: toml_edit::DocumentMut = pushed.parse().expect("pushed config parses");
    let claude = &after["agent"]["claude"];
    let command: Vec<_> = claude["command"]
        .as_array()
        .expect("command")
        .iter()
        .filter_map(|word| word.as_str())
        .collect();
    assert_eq!(command, ["claude", "--verbose"]);
    assert_eq!(claude["prompt"].as_str(), Some("Fix #12 # not a comment"));
    assert_eq!(claude["env"]["API_TOKEN"].as_str(), Some(ENV_PLACEHOLDER));
    assert_eq!(
        after["project"]["~/code/#app"]["worktrees"].as_str(),
        Some("~/code/app-worktrees")
    );
    assert_eq!(
        after["board"]["groups"]["default"].as_str(),
        before["board"]["groups"]["default"].as_str()
    );
    let targets = parse_targets(&pushed).expect("targets");
    assert_eq!(
        targets
            .iter()
            .map(|target| (target.location.as_str(), target.every))
            .collect::<Vec<_>>(),
        [
            ("https://example.invalid/me/b.git", Every::Daily),
            ("/srv/backup.git", Every::Save)
        ]
    );
}

/// The one clone under `state`'s backup directory.
fn only_clone(state: &Path) -> PathBuf {
    fs::read_dir(state.join(REPOS_DIR))
        .expect("repos")
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.join(".git").is_dir())
        .expect("a clone")
}

/// The capture limit bounds a runaway child, not the store: it grows with every task.
#[test]
fn a_store_past_the_capture_limit_restores() {
    let root = TempDir::new("large");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "");
    // A few long notes: the limit counts bytes, and thousands of tasks only cost time.
    let notes = "n".repeat(64 * 1024);
    let mut domain = crate::domain::DomainState::new();
    for n in 0..9 * 16 {
        domain
            .create(
                format!("task {n}"),
                Some(notes.clone()),
                crate::domain::TaskScope::Global,
                crate::domain::ProvenanceOrigin::Manual,
                None,
            )
            .expect("task");
    }
    crate::store::TaskStore::new(&state)
        .save(&domain)
        .expect("save");
    let live = fs::read(state.join("tsk.json")).expect("live");
    assert!(live.len() > crate::process::OUTPUT_LIMIT);

    run(&state, RunMode::Now, at(DAY)).expect("run");
    let (versions, failures) = list_versions(&state, false).expect("versions");
    assert!(failures.is_empty(), "{failures:?}");
    assert!(
        read_version(&versions[0]).expect("read") == live,
        "byte for byte"
    );
}

/// Commit `messages` to `remote`'s trunk, oldest first, each changing one machine's store.
fn import_history(remote: &Path, machine: &str, messages: &[String]) {
    let mut stream = String::new();
    for (n, message) in messages.iter().enumerate() {
        let store = format!("store {n}");
        stream.push_str(&format!(
            "commit refs/heads/trunk\ncommitter t <t@t> {} +0000\ndata {}\n{message}\nM 100644 inline machines/{machine}/tsk.json\ndata {}\n{store}\n",
            1_700_000_000 + n,
            message.len(),
            store.len(),
        ));
    }
    let mut import = Command::new("git")
        .arg("-C")
        .arg(remote)
        .args(["fast-import", "--quiet"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("fast-import");
    import
        .stdin
        .take()
        .expect("stdin")
        .write_all(stream.as_bytes())
        .expect("stream");
    assert!(import.wait().expect("import").success());
}

#[test]
fn a_history_past_the_capture_limit_still_lists() {
    let root = TempDir::new("long-log");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "");
    // The size of tens of thousands of backups, in a few long messages.
    let padding = "p".repeat(200 * 1024);
    let messages: Vec<String> = (0..45)
        .map(|n| format!("backup {n}\n\nhostname: devbox\ntasks: {n}\n\n{padding}\n"))
        .collect();
    assert!(messages.iter().map(String::len).sum::<usize>() > crate::process::OUTPUT_LIMIT);
    import_history(&remote, "devbox-664a1c4a", &messages);

    let (versions, failures) = list_versions(&state, true).expect("versions");
    assert!(failures.is_empty(), "{failures:?}");
    let tasks: Vec<_> = versions
        .iter()
        .filter_map(|version| version.tasks)
        .collect();
    assert_eq!(tasks, (0..45).rev().collect::<Vec<_>>(), "newest first");
}

#[test]
fn a_history_reads_the_same_in_pages_of_any_size() {
    let root = TempDir::new("pages");
    let remote = bare_repo(&root.0);
    let messages: Vec<String> = (0..7).map(|n| format!("backup {n}\n")).collect();
    import_history(&remote, "devbox-664a1c4a", &messages);
    let log = |page: usize| {
        let mut records = Vec::new();
        backup_log(&remote, "trunk", page, |record| {
            records.push(record.trim().to_string())
        })
        .expect("log");
        records
    };
    let whole = log(100);
    assert_eq!(whole.len(), 7);
    assert!(whole[0].contains("backup 6") && whole[6].contains("backup 0"));
    // A last page that is full, short, or empty.
    for page in [1, 2, 3, 6, 7, 8] {
        assert_eq!(log(page), whole, "{page} a page");
    }
}

/// The day a restore is needed can be a day without a network.
#[test]
fn a_target_out_of_reach_still_lists_and_reads_what_was_fetched() {
    let root = TempDir::new("offline");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "");
    let first = write_store(&state, "first");
    run(&state, RunMode::Now, at(DAY)).expect("run");
    fs::rename(&remote, root.0.join("gone.git")).expect("unplug");

    let (versions, failures) = list_versions(&state, false).expect("versions");
    assert_eq!(versions.len(), 1);
    assert_eq!(read_version(&versions[0]).expect("read"), first);
    assert_eq!(failures.len(), 1, "and it says the target was not reached");
    assert!(
        failures[0].1.contains("using the versions fetched before"),
        "{failures:?}"
    );

    // With nothing fetched there is nothing to offer: the target only fails.
    fs::remove_dir_all(state.join(REPOS_DIR)).expect("no clone");
    let (versions, failures) = list_versions(&state, false).expect("versions");
    assert!(versions.is_empty());
    assert!(
        failures[0].1.contains("clone failed") && !failures[0].1.contains("fetched before"),
        "{failures:?}"
    );
}

/// A git stopped at its deadline, or by a crash, leaves its lock file. Nothing else clears it.
#[test]
fn a_lock_a_stopped_git_left_never_stops_later_backups() {
    let root = TempDir::new("stale-lock");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "");
    write_store(&state, "first");
    run(&state, RunMode::Now, at(DAY)).expect("run");
    let git_dir = only_clone(&state).join(".git");
    let locks =
        ["config.lock", "index.lock", "refs/heads/trunk.lock"].map(|lock| git_dir.join(lock));
    let leave = |age: Duration| {
        for lock in &locks {
            let file = fs::File::create(lock).expect("lock");
            file.set_modified(SystemTime::now() - age).expect("age");
        }
    };

    // One this young may belong to a git still at work: the backup fails, the lock stays.
    leave(Duration::from_secs(5));
    write_store(&state, "second");
    let results = run(&state, RunMode::Now, at(2 * DAY)).expect("run");
    assert!(results[0].1.is_err(), "{results:?}");
    assert!(locks.iter().all(|lock| lock.exists()));

    leave(STALE_LOCK_AGE + Duration::from_secs(60));
    let results = run(&state, RunMode::Now, at(3 * DAY)).expect("run");
    assert!(
        matches!(results[0].1, Ok(RunOutcome::Written(_))),
        "{results:?}"
    );
    assert!(!locks.iter().any(|lock| lock.exists()));
    assert_eq!(commits(&remote), 2);
}

#[test]
fn two_machines_pushing_at_once_both_land() {
    let root = TempDir::new("race");
    let remote = bare_repo(&root.0);
    let states: Vec<PathBuf> = (0..2)
        .map(|n| {
            let dir = root.0.join(format!("machine{n}"));
            fs::create_dir_all(&dir).expect("dir");
            state_with_target(&dir, &remote, "")
        })
        .collect();
    for round in 0..3 {
        let handles: Vec<_> = states
            .iter()
            .cloned()
            .map(|state| {
                std::thread::spawn(move || {
                    write_store(&state, &format!("round {round}"));
                    run(&state, RunMode::Now, at(DAY + round)).expect("run")
                })
            })
            .collect();
        for handle in handles {
            let results = handle.join().expect("thread");
            assert!(
                matches!(results[0].1, Ok(RunOutcome::Written(_))),
                "{results:?}"
            );
        }
    }
    assert_eq!(
        commits(&remote),
        6,
        "every backup from both machines landed"
    );
}

#[test]
fn a_background_run_never_repacks_the_clone() {
    let root = TempDir::new("no-gc");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "");
    write_store(&state, "first");
    run(&state, RunMode::Now, at(DAY)).expect("run");
    let clone = fs::read_dir(state.join(REPOS_DIR))
        .expect("repos")
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.join(".git").is_dir())
        .expect("a clone");
    // Enough loose objects that git's own fetch or commit would start `gc --auto`: it counts
    // `objects/17` alone and multiplies by 256, so these are the blobs whose hash starts `17`.
    const COUNTED: [u32; 11] = [
        134, 331, 1030, 1099, 1122, 1130, 1363, 1418, 1559, 1636, 1891,
    ];
    let blobs = root.0.join("blobs");
    fs::create_dir_all(&blobs).expect("blobs");
    let mut paths = Vec::new();
    for n in COUNTED {
        let path = blobs.join(n.to_string());
        fs::write(&path, format!("loose {n}")).expect("blob");
        paths.push(path.display().to_string());
    }
    let mut hash = Command::new("git")
        .arg("-C")
        .arg(&clone)
        .args(["hash-object", "-w", "--stdin-paths"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("git hash-object");
    hash.stdin
        .take()
        .expect("stdin")
        .write_all(format!("{}\n", paths.join("\n")).as_bytes())
        .expect("paths");
    assert!(hash.wait().expect("hash-object").success());
    let counted = fs::read_dir(clone.join(".git/objects/17")).expect("counted objects");
    assert!(counted.count() >= COUNTED.len());
    git_in(&clone, &["config", "gc.auto", "10"]);
    git_in(&clone, &["config", "gc.autoDetach", "false"]);
    let packs = || {
        git_in(&clone, &["count-objects", "-v"])
            .lines()
            .find_map(|line| line.strip_prefix("packs: ").map(str::to_string))
            .expect("packs line")
    };
    let before = packs();
    write_store(&state, "second");
    let results = run(&state, RunMode::Due(Trigger::Save), at(2 * DAY)).expect("run");
    assert!(
        matches!(results[0].1, Ok(RunOutcome::Written(_))),
        "{results:?}"
    );
    assert_eq!(packs(), before, "no repack in a background run");
}

#[test]
fn every_500th_background_backup_packs_the_loose_objects() {
    let root = TempDir::new("due-repack");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "");
    write_store(&state, "first");
    run(&state, RunMode::Now, at(DAY)).expect("run");
    let clone = fs::read_dir(state.join(REPOS_DIR))
        .expect("repos")
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.join(".git").is_dir())
        .expect("a clone");
    let counter = |state: &Path| -> Vec<u32> {
        load_status(state)
            .targets
            .values()
            .map(|record| record.commits_since_gc)
            .collect()
    };
    assert_eq!(counter(&state), [0], "a foreground run tidies and resets");
    let loose = || {
        git_in(&clone, &["count-objects", "-v"])
            .lines()
            .find_map(|line| line.strip_prefix("count: ").map(str::to_string))
            .expect("count line")
    };

    write_store(&state, "second");
    run(&state, RunMode::Due(Trigger::Save), at(2 * DAY)).expect("run");
    assert_eq!(counter(&state), [1]);
    assert_ne!(loose(), "0", "a background backup leaves its objects loose");

    let mut status = load_status(&state);
    for record in status.targets.values_mut() {
        record.commits_since_gc = REPACK_EVERY - 1;
    }
    save_status(&state, &status).expect("status");
    write_store(&state, "third");
    let results = run(&state, RunMode::Due(Trigger::Save), at(3 * DAY)).expect("run");
    assert!(
        matches!(results[0].1, Ok(RunOutcome::Written(_))),
        "{results:?}"
    );
    assert_eq!(
        loose(),
        "0",
        "the 500th background backup packs loose objects"
    );
    assert_eq!(counter(&state), [0]);
}

/// Every file under `dir` that holds `needle`.
fn files_holding(dir: &Path, needle: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).expect("dir").flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_holding(&path, needle));
        } else if fs::read(&path).is_ok_and(|bytes| {
            bytes
                .windows(needle.len())
                .any(|window| window == needle.as_bytes())
        }) {
            found.push(path);
        }
    }
    found
}

/// Runs `body` with git's calls on this thread recorded and `config` added to each,
/// returning every call's arguments.
fn recording_git(config: Vec<String>, body: impl FnOnce()) -> Vec<Vec<String>> {
    TEST_GIT.with(|test| *test.borrow_mut() = Some((config, Vec::new())));
    body();
    TEST_GIT
        .with(|test| test.borrow_mut().take())
        .map(|(_, calls)| calls)
        .unwrap_or_default()
}

#[test]
fn a_remote_keeps_its_login_out_of_the_url() {
    let login = |host: &str, username: &str, password: &str| {
        Some(Login {
            host: host.into(),
            username: username.into(),
            password: password.into(),
        })
    };
    assert_eq!(
        Remote::of("https://me:s3cr%40et%2F@github.com:8443/me/b.git").expect("login"),
        Remote {
            url: "https://github.com:8443/me/b.git".into(),
            login: login("github.com:8443", "me", "s3cr@et/"),
        }
    );
    assert_eq!(
        Remote::of("https://ghp_TOKEN@github.com/me/b.git").expect("login"),
        Remote {
            url: "https://github.com/me/b.git".into(),
            login: login("github.com", "ghp_TOKEN", ""),
        }
    );
    assert_eq!(
        Remote::of(" https://ghp_TOKEN@github.com/me/b.git").expect("login"),
        Remote {
            url: " https://github.com/me/b.git".into(),
            login: login("github.com", "ghp_TOKEN", ""),
        }
    );
    assert_eq!(
        Remote::of("ssh://git:pw@host/x.git").expect("ssh"),
        Remote {
            url: "ssh://git@host/x.git".into(),
            login: None,
        }
    );
    for plain in [
        "https://github.com/me/b.git",
        "git@github.com:me/b.git",
        "/srv/b.git",
    ] {
        assert_eq!(
            Remote::of(plain).expect("plain"),
            Remote {
                url: plain.into(),
                login: None,
            }
        );
    }
}

#[test]
fn a_backup_never_puts_the_token_in_git_arguments_or_the_clone() {
    let root = TempDir::new("token");
    let remote = bare_repo(&root.0);
    let url = "https://me:s3cr%40et@127.0.0.1:1/b.git";
    let state = root.0.join("state");
    fs::create_dir_all(&state).expect("state");
    fs::write(
        state.join("config.toml"),
        format!("[[backup]]\nurl = {url:?}\n"),
    )
    .expect("config");
    // The remote is served from disk under both spellings of its URL, so a build that
    // still passes the token reaches it too and fails only on the token checks.
    let config = ["https://127.0.0.1:1/b.git", url]
        .iter()
        .map(|https| format!("url.{}.insteadOf={https}", remote.display()))
        .collect();
    let mut versions = Vec::new();
    let calls = recording_git(config, || {
        assert_eq!(
            run(&state, RunMode::One(0), at(DAY)).expect("run")[0].1,
            Ok(RunOutcome::NoStore)
        );
        write_store(&state, "a1");
        let results = run(&state, RunMode::Now, at(DAY + 1)).expect("run");
        assert!(
            matches!(results[0].1, Ok(RunOutcome::Written(_))),
            "{results:?}"
        );
        let (listed, failures) = list_versions(&state, false).expect("versions");
        assert!(failures.is_empty(), "{failures:?}");
        versions = listed;
    });
    assert!(
        calls
            .iter()
            .any(|args| args.iter().any(|arg| arg == "clone"))
            && calls
                .iter()
                .any(|args| args.iter().any(|arg| arg == "push")),
        "{calls:?}"
    );
    for args in &calls {
        assert!(
            !args
                .iter()
                .any(|arg| arg.contains("s3cr") && !arg.starts_with("url.")),
            "token in git's arguments: {args:?}"
        );
    }
    assert_eq!(versions.len(), 1);
    let repos = state.join(REPOS_DIR);
    assert_eq!(files_holding(&repos, "s3cr"), Vec::<PathBuf>::new());
    let clone = repos.join(Target::new(url.into()).id());
    assert_eq!(
        git_in(&clone, &["remote", "get-url", "origin"]).trim(),
        "https://127.0.0.1:1/b.git"
    );
}

#[test]
fn an_old_clone_holding_the_token_is_rewritten_on_next_use() {
    let root = TempDir::new("old-clone");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "");
    run(&state, RunMode::One(0), at(DAY)).expect("run");
    // As a clone made before the fix: the target's URL with its token in `.git/config`.
    let url = "https://me:s3cret@127.0.0.1:1/b.git";
    let clone = state
        .join(REPOS_DIR)
        .join(Target::new(remote.display().to_string()).id());
    let moved = state.join(REPOS_DIR).join(Target::new(url.into()).id());
    fs::rename(&clone, &moved).expect("move");
    git_in(&moved, &["remote", "set-url", "origin", url]);
    fs::write(
        state.join("config.toml"),
        format!("[[backup]]\nurl = {url:?}\n"),
    )
    .expect("config");
    // Nothing listens on port 1: the fetch fails, after the remote was rewritten.
    let results = run(&state, RunMode::One(0), at(DAY + 1)).expect("run");
    assert!(results[0].1.is_err(), "{results:?}");
    let config = fs::read_to_string(moved.join(".git/config")).expect("config");
    assert!(!config.contains("s3cret"), "{config}");
    assert!(
        config.contains("url = https://127.0.0.1:1/b.git"),
        "{config}"
    );
}

#[test]
fn the_credential_helper_gives_the_login_to_its_host_only() {
    let root = TempDir::new("helper");
    let remote = Remote::of("https://me:s3cr%40et@example.com:8443/b.git").expect("login");
    let fill = |host: &str| {
        let mut command = remote_command(&root.0, &remote);
        command
            .args(["credential", "fill"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        let mut child = command.spawn().expect("git");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(format!("protocol=https\nhost={host}\n\n").as_bytes())
            .expect("write");
        let output = child.wait_with_output().expect("git");
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
        )
    };
    let (filled, answer) = fill("example.com:8443");
    assert!(filled, "{answer}");
    assert!(
        answer.contains("username=me\npassword=s3cr@et\n"),
        "{answer}"
    );
    let (filled, answer) = fill("elsewhere.example:8443");
    assert!(!filled && !answer.contains("s3cr"), "{answer}");
}

#[test]
fn the_users_own_helpers_answer_only_for_a_url_without_a_login() {
    let root = TempDir::new("own-helper");
    let fill = |location: &str| {
        let remote = Remote::of(location).expect("remote");
        let mut command = remote_command(&root.0, &remote);
        command
            .args(["credential", "fill"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        let mut child = command.spawn().expect("git");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(b"protocol=https\nhost=example.com\n\n")
            .expect("write");
        String::from_utf8_lossy(&child.wait_with_output().expect("git").stdout).into_owned()
    };
    // The user's helpers, as their global config would set them: one for every URL and
    // one for this host only.
    for helper in ["credential.helper", "credential.https://example.com.helper"] {
        let config = vec![format!(
            "{helper}=!f() {{ echo username=mine; echo password=kept; }}; f"
        )];
        let (plain, tokened, user_only) = (
            std::cell::RefCell::new(String::new()),
            std::cell::RefCell::new(String::new()),
            std::cell::RefCell::new(String::new()),
        );
        recording_git(config, || {
            *plain.borrow_mut() = fill("https://example.com/b.git");
            *tokened.borrow_mut() = fill("https://me:s3cret@example.com/b.git");
            *user_only.borrow_mut() = fill("https://alice@example.com/b.git");
        });
        let (plain, tokened, user_only) = (
            plain.into_inner(),
            tokened.into_inner(),
            user_only.into_inner(),
        );
        // A user name alone is a login too (often a token): the user's helpers are never
        // asked for its password.
        assert!(
            user_only.contains("username=alice\npassword=\n") && !user_only.contains("mine"),
            "{helper}: {user_only}"
        );
        assert!(
            plain.contains("username=mine\npassword=kept\n"),
            "{helper}: {plain}"
        );
        assert!(
            tokened.contains("username=me\npassword=s3cret\n") && !tokened.contains("mine"),
            "{helper}: {tokened}"
        );
    }
}

/// A smart-http git server on 127.0.0.1 for the repositories under `root`, answering 401
/// to any request without `user`:`password`, as a hosted remote does. Returns its port
/// and a `<method> <path> <authorized>` line per request.
fn http_remote(
    root: &Path,
    user: &str,
    password: &str,
) -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use std::io::{BufRead, BufReader, Read};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listen");
    let port = listener.local_addr().expect("addr").port();
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let expected = format!("Basic {}", STANDARD.encode(format!("{user}:{password}")));
    let (root, served) = (root.to_path_buf(), log.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().expect("stream"));
            let mut stream = stream;
            let mut request = String::new();
            if reader.read_line(&mut request).is_err() {
                continue;
            }
            let mut headers = std::collections::HashMap::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
                if let Some((key, value)) = line.trim_end().split_once(": ") {
                    headers.insert(key.to_ascii_lowercase(), value.to_string());
                }
            }
            let header = |key: &str| headers.get(key).cloned().unwrap_or_default();
            let mut parts = request.split_whitespace();
            let (method, target) = (
                parts.next().unwrap_or("").to_string(),
                parts.next().unwrap_or("").to_string(),
            );
            let authorized = header("authorization") == expected;
            served
                .lock()
                .expect("log")
                .push(format!("{method} {target} {authorized}"));
            if header("expect").eq_ignore_ascii_case("100-continue") {
                let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
            }
            let mut body = Vec::new();
            if header("transfer-encoding").eq_ignore_ascii_case("chunked") {
                loop {
                    let mut size = String::new();
                    let _ = reader.read_line(&mut size);
                    let size = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
                    let mut chunk = vec![0; size + 2];
                    let _ = reader.read_exact(&mut chunk);
                    if size == 0 {
                        break;
                    }
                    body.extend_from_slice(&chunk[..size]);
                }
            } else {
                let length = header("content-length").parse().unwrap_or(0);
                body.resize(length, 0);
                let _ = reader.read_exact(&mut body);
            }
            if !authorized {
                let _ = stream.write_all(
                    b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"t\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                continue;
            }
            let (path, query) = target.split_once('?').unwrap_or((&target, ""));
            let mut backend = Command::new("git")
                .arg("http-backend")
                .env("GIT_PROJECT_ROOT", &root)
                .env("GIT_HTTP_EXPORT_ALL", "1")
                .env("PATH_INFO", path)
                .env("QUERY_STRING", query)
                .env("REQUEST_METHOD", &method)
                .env("CONTENT_TYPE", header("content-type"))
                .env("CONTENT_LENGTH", body.len().to_string())
                .env("HTTP_CONTENT_ENCODING", header("content-encoding"))
                .env("GIT_PROTOCOL", header("git-protocol"))
                .env("REMOTE_USER", "me")
                .env("REMOTE_ADDR", "127.0.0.1")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .expect("git http-backend");
            let mut stdin = backend.stdin.take().expect("stdin");
            let writer = std::thread::spawn(move || stdin.write_all(&body));
            let output = backend.wait_with_output().expect("http-backend");
            let _ = writer.join();
            let split = output
                .stdout
                .windows(4)
                .position(|window| window == b"\r\n\r\n")
                .unwrap_or(output.stdout.len());
            let (cgi, content) = output.stdout.split_at(split);
            let content = content.get(4..).unwrap_or_default();
            let mut status = "200 OK".to_string();
            let mut response = String::new();
            for line in String::from_utf8_lossy(cgi).split("\r\n") {
                match line.split_once(": ") {
                    Some((key, value)) if key.eq_ignore_ascii_case("status") => {
                        status = value.to_string()
                    }
                    Some(_) => response.push_str(&format!("{line}\r\n")),
                    None => {}
                }
            }
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 {status}\r\n{response}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    content.len()
                )
                .as_bytes(),
            );
            let _ = stream.write_all(content);
        }
    });
    (port, log)
}

#[test]
fn clone_probe_fetch_and_push_log_in_through_the_helper_alone() {
    let root = TempDir::new("http-login");
    let remote = bare_repo(&root.0);
    git_in(&remote, &["config", "http.receivepack", "true"]);
    let (port, log) = http_remote(&root.0, "me", "s3cr@et");
    let url = format!("http://me:s3cr%40et@127.0.0.1:{port}/remote.git");
    let state = root.0.join("state");
    fs::create_dir_all(&state).expect("state");
    fs::write(
        state.join("config.toml"),
        format!("[[backup]]\nurl = {url:?}\n"),
    )
    .expect("config");
    let calls = recording_git(Vec::new(), || {
        // Clones the empty remote.
        assert_eq!(
            run(&state, RunMode::One(0), at(DAY)).expect("run")[0].1,
            Ok(RunOutcome::NoStore)
        );
        // `backup add`'s detached probe.
        run_probe(&state, "0:1").expect("probe");
        assert_eq!(
            fs::read_to_string(state.join(format!("{PROBE_FILE_PREFIX}1"))).expect("probe"),
            "reached\n"
        );
        // A push, then a fetch of the existing clone and another push.
        for (index, title) in ["a1", "a2"].iter().enumerate() {
            write_store(&state, title);
            let results = run(&state, RunMode::Now, at(DAY + 1 + index as u64)).expect("run");
            assert!(
                matches!(results[0].1, Ok(RunOutcome::Written(_))),
                "{results:?}"
            );
        }
    });
    assert_eq!(commits(&remote), 2);
    let log = log.lock().expect("log").clone();
    for (request, what) in [
        (
            "GET /remote.git/info/refs?service=git-upload-pack",
            "clone and fetch",
        ),
        ("GET /remote.git/info/refs?service=git-receive-pack", "push"),
        ("POST /remote.git/git-receive-pack", "push"),
    ] {
        assert!(
            log.iter()
                .filter(|line| line.starts_with(request) && line.ends_with(" true"))
                .count()
                >= 2,
            "{what} logged in twice: {log:?}"
        );
    }
    assert!(
        calls
            .iter()
            .any(|args| args.iter().any(|arg| arg == "ls-remote")),
        "{calls:?}"
    );
    for args in &calls {
        assert!(
            !args.iter().any(|arg| arg.contains("s3cr")),
            "token in git's arguments: {args:?}"
        );
    }
    assert_eq!(
        files_holding(&state.join(REPOS_DIR), "s3cr"),
        Vec::<PathBuf>::new()
    );
}

#[test]
fn a_login_with_a_line_break_never_reaches_git() {
    for url in [
        "https://me:a%0ATAIL@127.0.0.1:1/b.git",
        "https://me:a%0DTAIL@127.0.0.1:1/b.git",
        "https://me%00TAIL@127.0.0.1:1/b.git",
    ] {
        let root = TempDir::new("line-break");
        let state = root.0.join("state");
        fs::create_dir_all(&state).expect("state");
        fs::write(
            state.join("config.toml"),
            format!("[[backup]]\nurl = {url:?}\n"),
        )
        .expect("config");
        let calls = recording_git(Vec::new(), || {
            let results = run(&state, RunMode::One(0), at(DAY)).expect("run");
            let error = results[0].1.clone().expect_err("refused");
            assert!(error.contains("line break or NUL"), "{error}");
            assert!(!error.contains("TAIL"), "{error}");
            run_probe(&state, "0:1").expect("probe");
            let probe =
                fs::read_to_string(state.join(format!("{PROBE_FILE_PREFIX}1"))).expect("probe");
            assert!(
                probe.contains("line break or NUL") && !probe.contains("TAIL"),
                "{probe}"
            );
        });
        assert_eq!(calls, Vec::<Vec<String>>::new(), "{url}");
    }
}

/// Each recorded git call's verb: its first argument after `-C <dir>` and `-c <setting>`.
fn verbs(calls: &[Vec<String>]) -> Vec<String> {
    calls
        .iter()
        .filter_map(|args| {
            let mut args = args.iter();
            while let Some(arg) = args.next() {
                if arg == "-C" || arg == "-c" {
                    args.next();
                } else {
                    return Some(arg.clone());
                }
            }
            None
        })
        .collect()
}

#[test]
fn the_streamed_hash_is_the_hash_of_the_joined_bytes() {
    let (store, config) = (b"{\"tasks\":[]}".as_slice(), b"[[backup]]\n".as_slice());
    let mut joined = store.to_vec();
    joined.extend_from_slice(b"\0config.toml\0");
    joined.extend_from_slice(config);
    assert_eq!(
        Fnv1a::new()
            .update(store)
            .update(b"\0config.toml\0")
            .update(config)
            .finish(),
        fnv1a(&joined)
    );
    // FNV-1a's published vectors: a `last_hash` an earlier build recorded still matches.
    assert_eq!(fnv1a(b""), 0xcbf29ce484222325);
    assert_eq!(fnv1a(b"a"), 0xaf63dc4c8601ec8c);
}

/// A background run with nothing due touches no git and never works the store out: it
/// does not even create this machine's id.
#[test]
fn a_run_with_nothing_due_runs_no_git_and_never_prepares_the_store() {
    let root = TempDir::new("not-due");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "every = \"save\"\n");
    write_store(&state, "a1");
    let calls = recording_git(Vec::new(), || {
        let results = run(&state, RunMode::Due(Trigger::Open), at(DAY)).expect("run");
        assert_eq!(results[0].1, Ok(RunOutcome::NotDue));
    });
    assert_eq!(calls, Vec::<Vec<String>>::new());
    assert!(!state.join(MACHINE_ID_FILE).exists());
    // Due and unchanged since the last backup: still no git.
    run(&state, RunMode::Due(Trigger::Save), at(DAY + 1)).expect("run");
    let calls = recording_git(Vec::new(), || {
        let results = run(&state, RunMode::Due(Trigger::Save), at(DAY + 2)).expect("run");
        assert_eq!(results[0].1, Ok(RunOutcome::UpToDate));
    });
    assert_eq!(calls, Vec::<Vec<String>>::new());
}

/// A clone that has seen its branch pushes first, without a fetch, and stages every
/// file in one `git add`.
#[test]
fn a_backup_pushes_without_fetching_first() {
    let root = TempDir::new("optimistic");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "");
    write_store(&state, "a1");
    run(&state, RunMode::Now, at(DAY)).expect("run");
    write_store(&state, "a2");
    let calls = recording_git(Vec::new(), || {
        let results = run(&state, RunMode::Due(Trigger::Save), at(DAY + 1)).expect("run");
        assert!(
            matches!(results[0].1, Ok(RunOutcome::Written(_))),
            "{results:?}"
        );
    });
    // `symbolic-ref`: the remote was empty when cloned, so its branch comes from the
    // clone's own HEAD. A clone of a remote with a default branch skips it.
    assert_eq!(
        verbs(&calls),
        [
            "remote",
            "for-each-ref",
            "symbolic-ref",
            "checkout",
            "add",
            "diff",
            "commit",
            "push"
        ],
        "{calls:?}"
    );
    assert_eq!(commits(&remote), 2);
}

/// Two machines on one target: the second's clone is behind, so its optimistic push is
/// rejected; it fetches, rebuilds its commit on the new head and pushes again.
#[test]
fn a_push_another_machine_raced_fetches_and_lands() {
    let root = TempDir::new("raced");
    let remote = bare_repo(&root.0);
    let states: Vec<PathBuf> = (0..2)
        .map(|n| {
            let dir = root.0.join(format!("machine{n}"));
            fs::create_dir_all(&dir).expect("dir");
            state_with_target(&dir, &remote, "")
        })
        .collect();
    for (n, state) in states.iter().enumerate() {
        write_store(state, &format!("first {n}"));
        run(state, RunMode::Now, at(DAY + n as u64)).expect("run");
    }
    // Machine 0 moves the remote on; machine 1 has not fetched since.
    write_store(&states[0], "second 0");
    run(&states[0], RunMode::Now, at(DAY + 2)).expect("run");
    write_store(&states[1], "second 1");
    let calls = recording_git(Vec::new(), || {
        let results = run(&states[1], RunMode::Due(Trigger::Save), at(DAY + 3)).expect("run");
        assert!(
            matches!(results[0].1, Ok(RunOutcome::Written(_))),
            "{results:?}"
        );
    });
    let verbs = verbs(&calls);
    let first_push = verbs.iter().position(|verb| verb == "push").expect("push");
    let fetch = verbs
        .iter()
        .position(|verb| verb == "fetch")
        .expect("fetch");
    assert!(first_push < fetch, "{verbs:?}");
    assert_eq!(
        verbs.iter().filter(|verb| *verb == "push").count(),
        2,
        "{verbs:?}"
    );
    assert_eq!(commits(&remote), 4);
    let tree = git_in(&remote, &["ls-tree", "-r", "--name-only", "HEAD"]);
    assert_eq!(tree.matches("/tsk.json").count(), 2, "{tree}");
}

/// A commit whose push failed is pushed by the next run even when the store has not
/// changed since.
#[cfg(unix)]
#[test]
fn a_failed_push_is_retried_by_the_next_run_of_an_unchanged_store() {
    let root = TempDir::new("failed-push");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "every = \"save\"\n");
    write_store(&state, "a1");
    run(&state, RunMode::Now, at(DAY)).expect("run");
    let hook = remote.join("hooks/pre-receive");
    crate::test_stub::write_stub(&hook, "#!/bin/sh\nexit 1\n", 0o755);
    write_store(&state, "a2");
    let results = run(&state, RunMode::Due(Trigger::Save), at(DAY + 1)).expect("run");
    assert!(results[0].1.is_err(), "{results:?}");
    fs::remove_file(&hook).expect("hook");
    let results = run(&state, RunMode::Due(Trigger::Save), at(DAY + 2 * HOUR)).expect("run");
    assert!(
        matches!(results[0].1, Ok(RunOutcome::Written(_))),
        "{results:?}"
    );
    assert_eq!(commits(&remote), 2);
}

/// `tsk backup now` always reaches the remote: a remote that lost the backup branch gets
/// it back even when the store has not changed.
#[test]
fn a_foreground_run_restores_a_branch_the_remote_lost() {
    let root = TempDir::new("lost-branch");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "");
    write_store(&state, "a1");
    run(&state, RunMode::Now, at(DAY)).expect("run");
    git_in(&remote, &["update-ref", "-d", "refs/heads/trunk"]);
    assert_eq!(commits(&remote), 0);
    let results = run(&state, RunMode::Now, at(DAY + 1)).expect("run");
    assert!(
        matches!(results[0].1, Ok(RunOutcome::Written(_))),
        "{results:?}"
    );
    assert_eq!(commits(&remote), 1);
}

/// After a failed run the next background run fetches first: whatever left the clone
/// stale is not met by the same optimistic push again.
#[test]
fn a_background_run_after_a_failure_fetches_before_it_pushes() {
    let root = TempDir::new("after-failure");
    let remote = bare_repo(&root.0);
    let state = state_with_target(&root.0, &remote, "every = \"save\"\n");
    write_store(&state, "a1");
    run(&state, RunMode::Now, at(DAY)).expect("run");
    // A failure recorded for the target, as an unreachable remote leaves it.
    let mut status = load_status(&state);
    let record = status.targets.values_mut().next().expect("record");
    record.last_error = Some("git push failed: offline".into());
    save_status(&state, &status).expect("status");
    write_store(&state, "a2");
    let calls = recording_git(Vec::new(), || {
        let results = run(&state, RunMode::Due(Trigger::Save), at(DAY + HOUR)).expect("run");
        assert!(
            matches!(results[0].1, Ok(RunOutcome::Written(_))),
            "{results:?}"
        );
    });
    let verbs = verbs(&calls);
    let fetch = verbs.iter().position(|verb| verb == "fetch");
    let push = verbs.iter().position(|verb| verb == "push");
    assert!(fetch.is_some() && fetch < push, "{verbs:?}");
}

#[test]
fn backup_git_runs_untranslated() {
    let root = TempDir::new("locale");
    let command = git_command(&root.0);
    assert!(command
        .get_envs()
        .any(|(key, value)| key == "LC_ALL" && value == Some(std::ffi::OsStr::new("C"))));
}
