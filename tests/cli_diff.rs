//! `tsk diff` runs the configured tool in the task's worktree and changes nothing.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use tsk_tui::domain::{AgentHost, Dispatch, DomainState, ProvenanceOrigin, TaskScope};
use tsk_tui::store::TaskStore;

static SEQ: AtomicU64 = AtomicU64::new(0);

/// `command` as a terminal starts it. A test run in the background ignores `ctrl+c`, and hands
/// that on.
fn interruptible(command: &mut Command) -> &mut Command {
    // SAFETY: `signal` may be called between fork and exec, and nothing else is.
    unsafe {
        command.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            Ok(())
        })
    }
}

struct World(PathBuf);

impl World {
    /// T1, dispatched into `worktree`, and T2, which never was.
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "tsk-cli-diff-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(dir.join("worktree")).expect("mkdir");
        let dir = dir.canonicalize().expect("canonical");
        let tool = dir.join("tool");
        fs::write(
            &tool,
            "#!/bin/sh\npwd\nprintf '[%s]\\n' \"$@\"\necho \"git:${GIT_DIR-unset}\"\nexit ${TOOL_EXIT:-0}\n",
        )
        .expect("tool");
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).expect("chmod");
        let mut state = DomainState::new();
        let mut add = |title: &str| {
            state
                .create(
                    title,
                    None,
                    TaskScope::Global,
                    ProvenanceOrigin::Manual,
                    None,
                )
                .expect("task")
        };
        let first = add("Say \"hi\" to $HOME");
        add("Never dispatched");
        let record = Dispatch {
            argv: vec!["claude".into()],
            worktree: dir.join("worktree").to_string_lossy().into_owned(),
            branch: "tsk/t1".into(),
            base: Some("main".into()),
            base_ref: None,
            base_commit: Some("abc123".into()),
            base_remote: None,
            host: AgentHost::Herdr,
            session: "w1".into(),
            at: SystemTime::UNIX_EPOCH,
            cleaned: false,
            env: None,
            operation_id: None,
        };
        state.record_dispatch(first, record).expect("record");
        TaskStore::new(dir.join("state"))
            .reload_merge_save(&mut state)
            .expect("save");
        let world = Self(dir);
        world.configure(&["tool", "{base_commit}...-", "{title}", "--to={agent_pane}"]);
        world
    }

    fn configure(&self, command: &[&str]) {
        fs::write(
            self.0.join("state/config.toml"),
            format!("[diff]\ncommand = {command:?}\n"),
        )
        .expect("config");
    }

    fn run(&self, args: &[&str], envs: &[(&str, &str)]) -> Output {
        let path = std::env::var("PATH").unwrap_or_default();
        interruptible(Command::new(env!("CARGO_BIN_EXE_tsk")).args(args))
            .arg("--state-dir")
            .arg(self.0.join("state"))
            .env("PATH", format!("{}:{path}", self.0.display()))
            .env("TSK_NO_UPDATE_CHECK", "1")
            .env_remove("HERDR_ENV")
            .env_remove("REX_BLOCK")
            .env_remove("REX_SESSION")
            .env_remove("TSK_AGENT")
            .envs(envs.iter().copied())
            .output()
            .expect("run tsk")
    }

    fn store(&self) -> Vec<u8> {
        fs::read(Path::new(&self.0).join("state/tsk.json")).expect("store")
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn it_runs_the_tool_in_the_worktree_and_changes_nothing() {
    let world = World::new();
    let before = world.store();
    let output = world.run(&["diff", "T1"], &[("GIT_DIR", "/elsewhere")]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!(
            "{}\n[abc123...-]\n[Say \"hi\" to $HOME]\ngit:unset\n",
            world.0.join("worktree").display()
        )
    );
    assert!(
        stderr.contains("warning: T1's agent is not running"),
        "{stderr}"
    );
    assert_eq!(world.store(), before);
}

#[test]
fn each_refusal_has_its_code() {
    let world = World::new();
    let refused = |args: &[&str], envs: &[(&str, &str)], exit: i32, start: &str| {
        let output = world.run(args, envs);
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(exit), "{stderr}");
        assert!(stderr.contains(&format!("tsk diff: {start}")), "{stderr}");
    };
    refused(&["diff"], &[], 2, "task number is required");
    refused(&["diff", "T1", "--json"], &[], 2, "unknown diff argument");
    refused(&["diff", "T9"], &[], 1, "unknown-task: T9");
    refused(&["diff", "T2"], &[], 1, "not-dispatched: T2");
    refused(&["diff", "T1"], &[("TOOL_EXIT", "3")], 1, "diff-failed: ");
    world.configure(&["tsk-no-such-tool"]);
    refused(&["diff", "T1"], &[], 1, "program-not-found: ");
    world.configure(&[]);
    refused(&["diff", "T1"], &[], 1, "diff-config: config.toml: [diff]");
    fs::remove_file(world.0.join("state/config.toml")).expect("remove");
    refused(&["diff", "T1"], &[], 1, "no-diff-command: ");
    world.configure(&["tool"]);
    fs::remove_dir(world.0.join("worktree")).expect("remove");
    refused(&["diff", "T1"], &[], 1, "worktree-missing: ");
}

#[test]
fn quitting_the_pager_early_is_no_failure() {
    let world = World::new();
    // As git ends when `less` is quit before it read everything.
    for ending in ["kill -s PIPE $$", "exit 141"] {
        world.configure(&["sh", "-c", ending]);
        let output = world.run(&["diff", "T1"], &[]);
        assert_eq!(output.status.code(), Some(0), "{ending}: {output:?}");
    }
}

/// `ctrl+c` reaches the whole foreground group. The tool decides what it means, and tsk waits.
#[test]
fn an_interrupt_is_the_tools_to_handle() {
    let world = World::new();
    let ready = world.0.join("ready");
    let script = format!(
        "trap 'echo kept' INT; : > '{}'; n=0; while [ $n -lt 30 ]; do sleep 0.1; n=$((n+1)); done; echo done",
        ready.display()
    );
    world.configure(&["sh", "-c", &script]);
    let child = interruptible(&mut Command::new(env!("CARGO_BIN_EXE_tsk")))
        .args(["diff", "T1", "--state-dir"])
        .arg(world.0.join("state"))
        .env_remove("HERDR_ENV")
        .env_remove("REX_BLOCK")
        .env_remove("REX_SESSION")
        .stdout(std::process::Stdio::piped())
        .process_group(0)
        .spawn()
        .expect("run tsk");
    let group = child.id();
    let began = std::time::Instant::now();
    while !ready.exists() {
        assert!(began.elapsed().as_secs() < 20, "the tool never started");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let sent = Command::new("kill")
        .args(["-s", "INT", "--", &format!("-{group}")])
        .status()
        .expect("kill");
    assert!(sent.success());
    let output = child.wait_with_output().expect("wait");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("kept") && text.contains("done"), "{text}");
}

/// A tool that does not handle `ctrl+c` still ends by it.
#[test]
fn an_interrupt_ends_a_tool_that_does_not_handle_it() {
    let world = World::new();
    world.configure(&["sh", "-c", "kill -s INT $$; echo survived"]);
    let output = world.run(&["diff", "T1"], &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("survived"));
}
