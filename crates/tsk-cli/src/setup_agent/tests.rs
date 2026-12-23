use super::probe::{detect_with_search, CliSearchPath};
use super::tx::{normalize_version, run_interactive_batch_with_search};
use super::*;
use crate::cli::guide::{COORDINATOR_MD, SKILL_MD};
use std::env;
use std::fs;
use std::io::Cursor;
use std::sync::{Mutex, OnceLock};

static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn test_root(kind: &str) -> PathBuf {
    let seq = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    env::temp_dir().join(format!(
        "tsk-setup-agent-{kind}-{}-{seq}",
        std::process::id()
    ))
}

fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    ENV_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

struct OmpEnvGuard(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl OmpEnvGuard {
    fn cleared() -> Self {
        let values = [
            "OMP_PROFILE",
            "PI_PROFILE",
            "PI_CONFIG_DIR",
            "PI_CODING_AGENT_DIR",
        ]
        .into_iter()
        .map(|key| {
            let value = env::var_os(key);
            env::remove_var(key);
            (key, value)
        })
        .collect();
        Self(values)
    }
}

impl Drop for OmpEnvGuard {
    fn drop(&mut self) {
        for (key, value) in self.0.drain(..) {
            match value {
                Some(value) => env::set_var(key, value),
                None => env::remove_var(key),
            }
        }
    }
}

/// `install` only rewrites an installed skill when the frontmatter version differs, so
/// the version must move between releases. It moves once per release (AGENTS.md): the
/// first skill edit after a release bumps it one minor above the shipped version, every
/// later edit before the next release keeps it and refreshes only the content hash.
/// Development copies installed at the unreleased version need `tsk setup --force`.
#[test]
fn embedded_skill_declares_semver() {
    let version = embedded_skill_version();
    assert_eq!(version, "1.10.0");
    assert_eq!(frontmatter_version(SKILL_MD).as_deref(), Some("1.10.0"));
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in SKILL_MD.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    assert_eq!(
        hash, 0x2d95_1a77_8f85_4d32,
        "skills/tsk-cli/SKILL.md changed: refresh this hash pin, and bump `version:` only if this is the first skill edit since the last release"
    );
}

fn fnv1a(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// The coordinator skill installs with the tsk skill and shares its version, so the same
/// once-per-release bump covers both files and the installer probe stays one row per agent.
#[test]
fn embedded_coordinator_skill_shares_the_version_and_pins_its_hash() {
    assert_eq!(
        frontmatter_version(COORDINATOR_MD),
        Some(embedded_skill_version())
    );
    assert!(COORDINATOR_MD.contains("\nname: tsk-coordinator\n"));
    assert_eq!(
        fnv1a(COORDINATOR_MD),
        0x5b21_89e5_b3a5_4904,
        "skills/tsk-coordinator/SKILL.md changed: refresh this hash pin, and bump both skills' `version:` only if this is the first skill edit since the last release"
    );
}

#[test]
fn install_writes_only_the_selected_skills() {
    let root = test_root("select-skills");
    let _ = fs::remove_dir_all(&root);
    let target = Target::SkillDir(root.clone());
    let cli = root.join("tsk-cli/SKILL.md");
    let coordinator = root.join("tsk-coordinator/SKILL.md");

    // Nothing installed: --installed has nothing to refresh.
    assert!(matches!(
        install(&target, false, Selection::Installed),
        Err(Error::NotInstalled(_))
    ));
    let outcome = install(&target, false, Selection::Cli).expect("tsk-cli");
    assert_eq!(outcome.kind(), "written");
    assert_eq!(outcome.path(), cli);
    assert_eq!(outcome.written, vec![("tsk-cli", false)]);
    assert!(outcome.lacks_coordinator());
    assert!(!coordinator.exists());
    assert!(matches!(
        install(&target, false, Selection::Cli),
        Err(Error::Exists(_))
    ));
    // A current tsk-cli and no tsk-coordinator: --installed never adds it.
    assert!(matches!(
        install(&target, false, Selection::Installed),
        Err(Error::Exists(_))
    ));
    assert!(!coordinator.exists());

    let outcome = install(&target, false, Selection::Coordinator).expect("coordinator");
    assert_eq!(outcome.written, vec![("tsk-coordinator", false)]);
    assert_eq!(outcome.path(), coordinator);
    assert!(!outcome.lacks_coordinator());
    assert_eq!(
        fs::read_to_string(&coordinator).expect("coordinator"),
        COORDINATOR_MD
    );
    assert!(matches!(
        install(&target, false, Selection::All),
        Err(Error::Exists(_))
    ));

    // An outdated tsk-coordinator alone: --installed refreshes just that one.
    fs::write(
        &coordinator,
        "---\nname: tsk-coordinator\nversion: 1.0.0\n---\n",
    )
    .expect("stale");
    fs::remove_dir_all(root.join("tsk-cli")).expect("remove tsk-cli");
    let outcome = install(&target, false, Selection::Installed).expect("refresh");
    assert_eq!(outcome.kind(), "updated");
    assert_eq!(outcome.written, vec![("tsk-coordinator", true)]);
    assert!(!cli.exists());
    let outcome = install(&target, false, Selection::All).expect("all");
    assert_eq!(outcome.written, vec![("tsk-cli", false)]);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn detect_reports_a_missing_coordinator_as_current_and_an_outdated_one() {
    let _lock = env_lock();
    let _omp_env = OmpEnvGuard::cleared();
    let root = test_root("detect-coordinator");
    let _ = fs::remove_dir_all(&root);
    let skills = root.join("home/.cursor/skills");
    fs::create_dir_all(skills.join("tsk-cli")).expect("tsk-cli");
    fs::write(skills.join("tsk-cli/SKILL.md"), SKILL_MD).expect("tsk-cli skill");
    fs::create_dir_all(root.join("empty-bin")).expect("bin");
    let previous_home = std::env::var_os("HOME");
    std::env::set_var("HOME", root.join("home"));
    let search = CliSearchPath {
        path: Some(root.join("empty-bin").into_os_string()),
        #[cfg(windows)]
        extensions: ".COM;.EXE;.BAT;.CMD".into(),
    };
    let before = detect_with_search(&search);
    fs::create_dir_all(skills.join("tsk-coordinator")).expect("coordinator");
    fs::write(
        skills.join("tsk-coordinator/SKILL.md"),
        "---\nname: tsk-coordinator\nversion: 1.0.0\n---\n",
    )
    .expect("stale skill");
    let stale = detect_with_search(&search);
    fs::remove_dir_all(skills.join("tsk-cli")).expect("remove tsk-cli");
    let coordinator_only = detect_with_search(&search);
    fs::remove_dir_all(skills.join("tsk-coordinator")).expect("remove coordinator");
    let none = detect_with_search(&search);
    match previous_home {
        Some(value) => std::env::set_var("HOME", value),
        None => std::env::remove_var("HOME"),
    }
    // A tsk-coordinator the user left out never makes the agent outdated.
    let before = before.expect("detect");
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].state, SkillState::Current);
    assert_eq!(before[0].installed_version, Some(embedded_skill_version()));
    assert_eq!(before[0].skills[1].state, SkillState::Missing);
    // An installed, outdated one does; the probe row names it.
    let stale = stale.expect("detect");
    assert_eq!(stale[0].state, SkillState::Outdated);
    assert_eq!(stale[0].installed_version.as_deref(), Some("1.0.0"));
    assert!(stale[0].skill_path.ends_with("tsk-coordinator/SKILL.md"));
    let coordinator_only = coordinator_only.expect("detect");
    assert_eq!(coordinator_only[0].state, SkillState::Outdated);
    let none = none.expect("detect");
    assert_eq!(none[0].state, SkillState::Missing);
    assert!(none[0].skill_path.ends_with("tsk-cli/SKILL.md"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn embedded_skill_uses_json_for_agent_list_reads() {
    assert!(SKILL_MD.contains("**Read JSON, not presentation.**"));
    assert!(SKILL_MD.contains("Always add `--json` to `tsk list`."));
    let exit_zero = SKILL_MD
        .lines()
        .find(|line| line.starts_with("| 0 |"))
        .expect("exit-zero contract row");
    assert!(exit_zero.contains("verify") && exit_zero.contains("--json"));
    for line in SKILL_MD
        .lines()
        .filter(|line| line.starts_with("tsk list "))
    {
        assert!(
            line.contains("--json"),
            "agent-facing list example must use JSON: {line}"
        );
    }
}

#[test]
fn normalize_strips_v_prefix() {
    assert_eq!(normalize_version("v1.2.3").as_deref(), Some("1.2.3"));
    assert!(normalize_version("1.2").is_none());
    assert!(normalize_version("1.2.3.4").is_none());
}

#[test]
fn missing_version_parses_as_none() {
    let md = "---\nname: x\n---\n\nbody\n";
    assert_eq!(frontmatter_version(md), None);
}

/// Homebrew, npm, pnpm, bun, mise, volta and nix install an agent CLI as a symlink on
/// PATH. A link to a file is that CLI; a dangling link or a link to a directory is not.
#[cfg(unix)]
#[test]
fn a_symlinked_cli_on_path_is_detected() {
    let root = test_root("search-symlink");
    let bin = root.join("bin");
    let cellar = root.join("cellar");
    fs::create_dir_all(&bin).expect("bin");
    fs::create_dir_all(cellar.join("a-directory")).expect("cellar");
    struct Guard(PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _guard = Guard(root.clone());
    fs::write(cellar.join("claude"), "#!/bin/sh\n").expect("target");
    std::os::unix::fs::symlink(cellar.join("claude"), bin.join("claude")).expect("link");
    std::os::unix::fs::symlink(cellar.join("gone"), bin.join("codex")).expect("dangling");
    std::os::unix::fs::symlink(cellar.join("a-directory"), bin.join("cursor")).expect("dir");
    let search = CliSearchPath {
        path: Some(bin.into_os_string()),
    };
    assert!(search.cli_on_path("claude"), "a link to a file is the CLI");
    assert!(!search.cli_on_path("codex"), "a dangling link is not");
    assert!(
        !search.cli_on_path("cursor"),
        "a link to a directory is not"
    );
}

#[test]
fn injected_search_path_does_not_change_subprocess_path() {
    let root = test_root("search-path");
    fs::create_dir_all(&root).expect("bin");
    struct Guard(PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _guard = Guard(root.clone());
    let original_path = env::var_os("PATH");
    let original_pathext = env::var_os("PATHEXT");
    let name = "tsk-injected-search-probe";
    fs::write(root.join(name), "fixture").expect("marker");
    let search = CliSearchPath {
        path: Some(root.into_os_string()),
        #[cfg(windows)]
        extensions: ".EXE;.CMD".into(),
    };
    assert!(
        search.cli_on_path(name),
        "must search the injected directory"
    );
    assert!(
        !search.cli_on_path("git"),
        "fixture path must hide Git from detection only"
    );
    let missing_path = CliSearchPath {
        path: None,
        #[cfg(windows)]
        extensions: ".EXE;.CMD".into(),
    };
    assert!(!missing_path.cli_on_path(name));
    assert_eq!(env::var_os("PATH"), original_path);
    assert_eq!(env::var_os("PATHEXT"), original_pathext);
    let git = std::process::Command::new("git")
        .arg("--version")
        .output()
        .expect("subprocess still finds Git on the process PATH");
    assert!(git.status.success(), "{git:?}");
}

#[cfg(windows)]
#[test]
fn windows_path_detection_honors_pathext() {
    let _lock = env_lock();
    let root = test_root("pathext");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("bin");
    fs::write(root.join("claude.cmd"), "@exit /b 0\r\n").expect("command");
    let search = CliSearchPath {
        path: Some(root.as_os_str().to_owned()),
        extensions: ".EXE;.CMD".into(),
    };
    assert!(search.cli_on_path("claude"));
    let without_cmd = CliSearchPath {
        path: search.path.clone(),
        extensions: ".EXE".into(),
    };
    assert!(!without_cmd.cli_on_path("claude"));
    let _ = fs::remove_dir_all(root);
}

/// Runs interactive setup for one detected agent (cursor, nothing installed) with
/// `input` as the typed answers. Returns the result, the transcript, and the root.
fn interactive_run(label: &str, input: &[u8]) -> (Result<BatchResult, Error>, String, PathBuf) {
    let _lock = env_lock();
    let _omp_env = OmpEnvGuard::cleared();
    let root = test_root(label);
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("home/.cursor")).expect("cursor");
    fs::create_dir_all(root.join("empty-bin")).expect("bin");
    let previous_home = std::env::var_os("HOME");
    let previous_userprofile = std::env::var_os("USERPROFILE");
    std::env::set_var("HOME", root.join("home"));
    std::env::set_var("USERPROFILE", root.join("home"));
    let search = CliSearchPath {
        path: Some(root.join("empty-bin").into_os_string()),
        #[cfg(windows)]
        extensions: ".COM;.EXE;.BAT;.CMD".into(),
    };
    let mut reader = Cursor::new(input.to_vec());
    let mut writer = Vec::new();
    let result = run_interactive_batch_with_search(&mut reader, &mut writer, true, &search);
    match previous_home {
        Some(value) => std::env::set_var("HOME", value),
        None => std::env::remove_var("HOME"),
    }
    match previous_userprofile {
        Some(value) => std::env::set_var("USERPROFILE", value),
        None => std::env::remove_var("USERPROFILE"),
    }
    (result, String::from_utf8_lossy(&writer).into_owned(), root)
}

#[test]
fn interactive_setup_asks_about_each_skill_independently() {
    for (input, cli, coordinator) in [
        (&b"y\ny\n"[..], true, true),
        (b"y\nn\n", true, false),
        (b"n\ny\n", false, true),
        (b"n\nn\n", false, false),
    ] {
        let label = format!("batch-{}{}", u8::from(cli), u8::from(coordinator));
        let (result, transcript, root) = interactive_run(&label, input);
        let result = result.expect("batch");
        let skills = root.join("home/.cursor/skills");
        assert!(
            transcript.contains("cursor   ")
                && transcript.contains("(tsk-cli not installed, tsk-coordinator not installed)"),
            "{transcript}"
        );
        let first = transcript
            .find("Install or update tsk-cli for cursor? [y/N] ")
            .expect("tsk-cli question");
        let second = transcript
            .find("Install or update tsk-coordinator for cursor? [y/N] ")
            .expect("tsk-coordinator question");
        assert!(first < second, "{transcript}");
        assert_eq!(skills.join("tsk-cli/SKILL.md").exists(), cli, "{label}");
        assert_eq!(
            skills.join("tsk-coordinator/SKILL.md").exists(),
            coordinator,
            "{label}"
        );
        assert_eq!(result.declined, !cli && !coordinator, "{label}");
        assert_eq!(result.applied.len(), usize::from(cli || coordinator));
        if !coordinator {
            assert!(
                transcript.contains(
                    "Skipped tsk-coordinator. Run later:\n  tsk setup agents --yes --coordinator"
                ),
                "{transcript}"
            );
        }
        let _ = fs::remove_dir_all(root);
    }
}

#[test]
fn interactive_setup_end_of_input_writes_nothing() {
    for (label, input) in [("batch-eof-1", &b""[..]), ("batch-eof-2", b"y\n")] {
        let (result, _, root) = interactive_run(label, input);
        assert!(matches!(result, Err(Error::Ended)), "{label}");
        assert!(!root.join("home/.cursor/skills/tsk-cli/SKILL.md").exists());
        let _ = fs::remove_dir_all(root);
    }
}

// Unix only: Win32 rejects control characters such as ESC in directory names.
#[cfg(unix)]
#[test]
fn setup_listing_escapes_control_characters_in_home_derived_paths() {
    let _lock = env_lock();
    let _omp_env = OmpEnvGuard::cleared();
    let root = std::env::temp_dir().join(format!("tsk-setup-agent-escape-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let home = root.join("home\u{1b}]0;x");
    fs::create_dir_all(home.join(".cursor")).expect("cursor");
    fs::create_dir_all(root.join("empty-bin")).expect("bin");
    let previous_home = std::env::var_os("HOME");
    let previous_userprofile = std::env::var_os("USERPROFILE");
    std::env::set_var("HOME", &home);
    std::env::set_var("USERPROFILE", &home);
    // An injected search path: a process-wide empty PATH fails every concurrent test's
    // `git` spawn.
    let search = CliSearchPath {
        path: Some(root.join("empty-bin").into_os_string()),
        #[cfg(windows)]
        extensions: ".COM;.EXE;.BAT;.CMD".into(),
    };
    let listed = list_text();
    let mut reader = Cursor::new(b"n\nn\n".to_vec());
    let mut writer = Vec::new();
    let result = run_interactive_batch_with_search(&mut reader, &mut writer, true, &search);
    match previous_home {
        Some(value) => std::env::set_var("HOME", value),
        None => std::env::remove_var("HOME"),
    }
    match previous_userprofile {
        Some(value) => std::env::set_var("USERPROFILE", value),
        None => std::env::remove_var("USERPROFILE"),
    }
    let result = result.expect("batch");
    assert!(result.declined);
    let transcript = String::from_utf8(writer).expect("utf-8");
    for output in [&listed, &transcript] {
        assert!(
            !output.contains('\u{1b}'),
            "raw ESC in setup output: {output:?}"
        );
        assert!(
            output.contains("\\u{001b}]0;x"),
            "escaped home missing: {output}"
        );
    }
    let _ = fs::remove_dir_all(root);
}

fn agent_with(id: &str, skills: &[(&'static str, SkillState, Option<&str>)]) -> AgentStatus {
    let skills: Vec<SkillFileStatus> = skills
        .iter()
        .map(|(name, state, version)| SkillFileStatus {
            name,
            path: PathBuf::new(),
            installed_version: version.map(str::to_string),
            state: *state,
        })
        .collect();
    AgentStatus {
        id: id.into(),
        skills_root: PathBuf::new(),
        skill_path: PathBuf::new(),
        present: true,
        installed_version: None,
        state: super::probe::agent_state(&skills),
        skills,
    }
}

/// Which installed skills the notice is about: those `tsk setup agents --yes --installed`
/// brings forward.
#[test]
fn the_skill_notice_names_agents_with_an_older_copy() {
    use super::notice::notice_with;

    let root = test_root("skill-notice-names");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("state dir");
    let notice = |agents: Vec<AgentStatus>| {
        let _ = fs::remove_file(root.join("skill-notice"));
        notice_with(&root, "1.10.0", || Ok(agents))
    };
    let old = ("tsk-cli", SkillState::Outdated, Some("1.9.0"));
    let current = ("tsk-cli", SkillState::Current, Some("1.10.0"));
    assert_eq!(
        notice(vec![
            agent_with("claude", &[old]),
            agent_with("codex", &[current]),
            // A copy with no version at all is older than any that has one.
            agent_with(
                "pi",
                &[current, ("tsk-coordinator", SkillState::Outdated, None)]
            ),
        ])
        .as_deref(),
        Some(
            "tsk: the agent skill is out of date for claude, pi. Update it with: \
             tsk setup agents --yes --installed\n"
        )
    );
    let linked = ("tsk-coordinator", SkillState::Blocked, None);
    let newer = ("tsk-coordinator", SkillState::Outdated, Some("1.11.0"));
    for quiet in [
        vec![agent_with("claude", &[current])],
        vec![agent_with(
            "claude",
            &[("tsk-cli", SkillState::Missing, None)],
        )],
        // Setup skips an agent with any skill behind a symlink.
        vec![agent_with("claude", &[old, linked])],
        // An older tsk on the same machine: its command would take the newer skill back.
        vec![agent_with("claude", &[old, newer])],
        vec![agent_with("claude", &[old]), agent_with("codex", &[newer])],
    ] {
        assert_eq!(notice(quiet.clone()), None, "{quiet:?}");
    }
    fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn the_skill_notice_shows_once_per_skill_version() {
    use super::notice::notice_with;

    let root = test_root("skill-notice-once");
    let _ = fs::remove_dir_all(&root);
    let looks = std::cell::Cell::new(0);
    let notice = |embedded: &str| {
        notice_with(&root, embedded, || {
            looks.set(looks.get() + 1);
            Ok(vec![agent_with(
                "claude",
                &[("tsk-cli", SkillState::Outdated, Some("1.2.0"))],
            )])
        })
        .is_some()
    };
    // No state directory: a command that read an empty board leaves none behind.
    assert!(!notice("1.10.0"));
    assert!(!root.exists());
    assert_eq!(looks.get(), 0);

    fs::create_dir_all(&root).expect("state dir");
    assert!(notice("1.10.0"));
    assert!(!notice("1.10.0"), "once per version");
    assert!(!notice("1.9.0"), "an older tsk on the same board");
    assert_eq!(looks.get(), 1, "the agents' folders are read once");
    assert!(notice("1.11.0"), "the next skill version asks again");

    // A record cut short is no record.
    fs::write(root.join("skill-notice"), "1.").expect("torn record");
    assert!(notice("1.11.0"));

    // A failed look, or a record that cannot be written, says nothing.
    let _ = fs::remove_file(root.join("skill-notice"));
    assert_eq!(
        notice_with(&root, "1.11.0", || Err(Error::NotInstalled(root.clone()))),
        None
    );
    assert!(!root.join("skill-notice").exists());
    fs::create_dir(root.join("skill-notice")).expect("a folder in its place");
    assert!(!notice("1.11.0"));
    let left: Vec<_> = fs::read_dir(&root)
        .expect("state dir")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert_eq!(left, ["skill-notice"], "no temporary file is left");
    fs::remove_dir_all(root).expect("cleanup");
}

/// The record is written in a folder that holds the board: a link under its name, or under the
/// temporary one, is replaced and never followed.
#[cfg(unix)]
#[test]
fn the_skill_notice_never_writes_through_a_link() {
    use super::notice::notice_with;

    const BOARD: &str = "{\"tasks\":[]}";
    let temporary = format!(".skill-notice.tmp.{}", std::process::id());
    for link in ["skill-notice", &temporary] {
        let root = test_root("skill-notice-link");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("state dir");
        let board = root.join("tsk.json");
        fs::write(&board, BOARD).expect("board");
        std::os::unix::fs::symlink(&board, root.join(link)).expect("link");
        let current = ("tsk-cli", SkillState::Current, Some("1.10.0"));
        let agents = vec![agent_with("claude", &[current])];
        assert_eq!(notice_with(&root, "1.10.0", || Ok(agents)), None);
        assert_eq!(fs::read_to_string(&board).expect("board"), BOARD, "{link}");
        let record = root.join("skill-notice");
        assert_eq!(fs::read_to_string(&record).expect("record"), "1.10.0");
        let kind = fs::symlink_metadata(&record).expect("record").file_type();
        assert!(!kind.is_symlink(), "{link}");
        assert!(fs::symlink_metadata(root.join(&temporary)).is_err());
        fs::remove_dir_all(root).expect("cleanup");
    }
}
