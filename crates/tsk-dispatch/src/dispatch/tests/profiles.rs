//! Agent profile rendering, launcher security, naming, and base override tests.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::SystemTime;

use crate::agents::AgentProfiles;
use crate::domain::{Dispatch, ProvenanceOrigin, TaskScope};

use super::super::launcher::{launcher_file_name, own_launcher};
use super::super::*;
use super::kit::*;

#[test]
fn a_dispatch_sends_the_projects_review_on_and_both_prompt_appends() {
    let profiles = layered_profiles();
    let (mut state, id) = task();
    let mut host = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    let result = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
        .expect("dispatch");
    let prompt = result.record.argv.last().expect("prompt");
    assert!(
        prompt.contains(&format!(
            "`tsk status {} review --on coordinator --done",
            result.number
        )),
        "{prompt}"
    );
    assert!(
        prompt.ends_with(&format!(
            "read the task before you retry.\n\nProject rule for T{}.\n\nProfile rule.",
            result.number
        )),
        "{prompt}"
    );
}

#[test]
fn a_dispatch_without_a_remote_asks_for_commits_only_and_the_preview_says_the_same() {
    for no_remote in [false, true] {
        let profiles = layered_profiles();
        let (mut state, id) = task();
        let mut host = FakeHost {
            git: true,
            no_remote,
            ..FakeHost::default()
        };
        let preview = preview_prompt(&state, id, &profiles, None, &mut host).expect("preview");
        let launched = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect("dispatch");
        for argv in [&preview.argv, &launched.record.argv] {
            let prompt = argv.last().expect("prompt");
            assert_eq!(
                prompt.contains("Do not push it or open a pull request"),
                no_remote,
                "{prompt}"
            );
            assert_eq!(
                prompt.contains("Push and open a pull request into"),
                !no_remote,
                "{prompt}"
            );
        }
    }
}

#[test]
fn off_and_custom_prompts_do_not_probe_for_a_remote() {
    let cases = [
        (
            "dispatch off",
            "[dispatch]\npull_request = \"off\"\n[agent.implementer]\ncommand = [\"runner\"]\n",
            false,
        ),
        (
            "project off",
            "[project.\"/repos/app\"]\npull_request = \"off\"\n[agent.implementer]\ncommand = [\"runner\"]\n",
            false,
        ),
        (
            "dispatch custom prompt",
            "[dispatch]\nprompt = \"Global custom.\"\n[agent.implementer]\ncommand = [\"runner\"]\n",
            false,
        ),
        (
            "project custom prompt",
            "[project.\"/repos/app\"]\nprompt = \"Project custom.\"\n[agent.implementer]\ncommand = [\"runner\"]\n",
            false,
        ),
        (
            "agent custom prompt",
            "[agent.implementer]\ncommand = [\"runner\"]\nprompt = \"Agent custom.\"\n",
            false,
        ),
        (
            "default auto",
            "[dispatch]\npull_request = \"auto\"\n[agent.implementer]\ncommand = [\"runner\"]\n",
            true,
        ),
    ];
    for (label, config, should_probe) in cases {
        let document = crate::agents::ConfigDocument::parse(config);
        let profiles = document.agent_profiles().expect("profiles");
        let dispatch_settings = document.dispatch_settings().expect("dispatch");
        let (mut state, id) = task();
        let mut host = FakeHost {
            git: true,
            dispatch_settings: Some(Ok(dispatch_settings)),
            ..FakeHost::default()
        };
        preview_prompt(&state, id, &profiles, None, &mut host).expect("preview");
        let after_preview = host.has_remote_checks;
        run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect("dispatch");
        if should_probe {
            assert_eq!(after_preview, 1, "{label}: preview should probe once");
            assert_eq!(
                host.has_remote_checks, 2,
                "{label}: launch should probe once"
            );
        } else {
            assert_eq!(after_preview, 0, "{label}: preview must not probe");
            assert_eq!(host.has_remote_checks, 0, "{label}: launch must not probe");
        }
    }
}

#[test]
fn system_host_falls_back_to_commit_only_when_git_cannot_answer() {
    let dir = std::env::temp_dir().join(format!(
        "tsk-no-git-remote-fallback-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let non_git = dir.join("not-a-repo");
    fs::create_dir_all(&non_git).expect("mkdir");
    let mut host = SystemDispatchHost::in_state_dir(&dir);
    assert!(
        !host.has_remote(&non_git),
        "failed git probe must default to commit-only (false)"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// A stalled `git config --local --includes --null --get-regexp` probe hits the bounded 250 ms local
/// deadline and falls back to commit-only, even in a valid repository that has a remote.
/// Uses an active (uncleaned) dispatch record so `preview_prompt` runs ONLY the remote probe
/// under the 250 ms deadline, with zero unrelated git subcommands that could flake under load.
#[cfg(unix)]
#[test]
fn a_timed_out_remote_probe_falls_back_to_commit_only_within_deadline() {
    const CHILD_ENV: &str = "TSK_TEST_STALL_REMOTE_PROBE_ROOT";
    if let Some(root) = std::env::var_os(CHILD_ENV) {
        let root = PathBuf::from(root);
        let state_dir = root.join("state");
        let repo = root.join("repo");
        let log = root.join("git.log");
        let profiles = profiles_from("[agent.implementer]\ncommand = [\"runner\"]\n");
        let mut state = crate::domain::DomainState::new();
        let id = state
            .create_assigned(
                "Stalled probe",
                None,
                TaskScope::Project {
                    path: repo.to_string_lossy().into_owned(),
                },
                ProvenanceOrigin::Manual,
                None,
                Some("implementer".into()),
            )
            .expect("task");
        state.assign_numbers_for_persistence();
        state.set_base(id, Some("main".into())).expect("base");
        state
            .record_dispatch(
                id,
                crate::domain::Dispatch {
                    argv: vec!["runner".into()],
                    worktree: root.join("wt").to_string_lossy().into_owned(),
                    branch: "tsk/t1-stalled-probe".into(),
                    base: Some("main".into()),
                    base_ref: Some("refs/heads/main".into()),
                    base_commit: None,
                    base_remote: None,
                    host: crate::domain::AgentHost::Herdr,
                    session: "w1".into(),
                    at: std::time::SystemTime::now(),
                    cleaned: false,
                    env: None,
                    operation_id: None,
                },
            )
            .expect("record dispatch");

        // Warm the shim binary before starting the 250 ms deadline (macOS can spend >250 ms
        // on the first exec of a freshly created executable), then clear the log so we assert
        // that ONLY the remote probe runs under the 250 ms deadline.
        let warm = std::process::Command::new("git")
            .arg("--version")
            .output()
            .expect("warm git shim");
        assert!(warm.status.success(), "warm git shim failed");
        fs::write(&log, "").expect("reset git log");

        crate::git_base::exact_local_deadline_on_this_thread();
        let mut host = SystemDispatchHost::in_state_dir(&state_dir);
        let started = std::time::Instant::now();
        let preview = preview_prompt(&state, id, &profiles, None, &mut host)
            .expect("preview should still succeed");
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_millis(1500),
            "bounded 250ms timeout should prevent waiting for the 2s stall (took {elapsed:?})"
        );
        let prompt = preview.argv.last().expect("prompt");
        assert!(
            prompt.contains("Do not push it or open a pull request"),
            "timed-out remote probe must fall back to commit-only:\n{prompt}"
        );
        assert!(
            !prompt.contains("Push and open a pull request into"),
            "{prompt}"
        );
        let logged = fs::read_to_string(&log).expect("git log");
        let lines: Vec<&str> = logged.lines().collect();
        assert_eq!(
            lines.len(),
            1,
            "only the remote probe should run under the 250ms deadline: {lines:#?}"
        );
        assert!(
            lines[0].contains("config --local --includes --null --get-regexp"),
            "unexpected git call: {:?}",
            lines[0]
        );
        return;
    }

    let root = std::env::temp_dir().join(format!(
        "tsk-stall-remote-probe-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let bin = root.join("bin");
    let state_dir = root.join("state");
    let repo = root.join("repo");
    let log = root.join("git.log");
    fs::create_dir_all(&bin).expect("bin");
    fs::create_dir_all(&state_dir).expect("state");
    fs::create_dir_all(&repo).expect("repo");

    let real_git = std::process::Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .expect("which git");
    let real_git = String::from_utf8_lossy(&real_git.stdout).trim().to_string();
    assert!(!real_git.is_empty(), "git on PATH");

    let run_real_git = |args: &[&str]| {
        let output = crate::process::git_command(&repo)
            .args(["-c", "user.email=t@t", "-c", "user.name=t"])
            .args(args)
            .output()
            .expect("git");
        assert!(output.status.success(), "{args:?}: {output:?}");
    };
    run_real_git(&["init", "-q", "-b", "main"]);
    run_real_git(&["commit", "-q", "--allow-empty", "-m", "init"]);
    run_real_git(&["remote", "add", "origin", "https://example.com/a/app.git"]);

    let shim = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \"$*\" in\n  *\"config --local --includes --null --get-regexp\"*) sleep 2 ;;\nesac\nexec '{real_git}' \"$@\"\n",
        log.display()
    );
    crate::test_stub::write_stub(&bin.join("git"), shim, 0o755);

    let mut path = bin.into_os_string();
    if let Some(old) = std::env::var_os("PATH") {
        path.push(":");
        path.push(old);
    }
    let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "dispatch::tests::profiles::a_timed_out_remote_probe_falls_back_to_commit_only_within_deadline",
            "--exact",
            "--nocapture",
        ])
        .env("PATH", path)
        .env(CHILD_ENV, &root)
        .env_remove(crate::git_base::STRETCH_DEADLINES_ENV)
        .output()
        .expect("child test");
    let _ = fs::remove_dir_all(&root);
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Completing a prerequisite that releases multiple tasks keeps `[dispatch]` and `[project]`
/// from one `ConfigDocument` snapshot across every released launch (both sequential CLI
/// `launch_released_with_host` and board `begin_released_launches`).
#[test]
fn released_launches_keep_one_config_snapshot_across_sequential_launches() {
    struct MovingConfigHost {
        inner: FakeHost,
        state_dir: PathBuf,
        moved: bool,
    }

    impl DispatchHost for MovingConfigHost {
        fn is_git_repo(&mut self, project: &Path) -> Result<bool, String> {
            self.inner.is_git_repo(project)
        }
        fn has_remote(&mut self, project: &Path) -> bool {
            self.inner.has_remote(project)
        }
        fn resolve_base(&mut self, project: &Path) -> Result<String, String> {
            self.inner.resolve_base(project)
        }
        fn dispatch_settings(&self) -> Result<crate::agents::DispatchSettings, String> {
            crate::agents::DispatchSettings::load(&self.state_dir)
                .map_err(|error| error.to_string())
        }
        fn create_worktree(
            &mut self,
            project: &Path,
            branch: &str,
            base: Option<&str>,
            label: &str,
        ) -> Result<CreatedWorktree, String> {
            let created = self.inner.create_worktree(project, branch, base, label)?;
            if !self.moved {
                self.moved = true;
                // Mid-sequence edit: move `pull_request = "off"` from `[dispatch]` to `[project]`.
                fs::write(
                    self.state_dir.join("config.toml"),
                    "[project.\"/repos/app\"]\npull_request = \"off\"\n\
                     [agent.implementer]\ncommand = [\"runner\"]\n",
                )
                .expect("moved config");
            }
            Ok(created)
        }
        fn root_pane(&mut self, workspace: &str) -> Result<String, RootPaneError> {
            self.inner.root_pane(workspace)
        }
        fn run_in_pane(&mut self, pane: &str, command: &str) -> Result<(), String> {
            self.inner.run_in_pane(pane, command)
        }
        fn launcher_path(&self, workspace_id: &str) -> Result<PathBuf, String> {
            self.inner.launcher_path(workspace_id)
        }
        fn write_launcher(&mut self, workspace_id: &str, content: &str) -> Result<PathBuf, String> {
            self.inner.write_launcher(workspace_id, content)
        }
    }

    let make_board = |suffix: &str| {
        let dir = std::env::temp_dir().join(format!(
            "tsk-released-snapshot-{suffix}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(
            dir.join("config.toml"),
            "[dispatch]\npull_request = \"off\"\n\
             [agent.implementer]\ncommand = [\"runner\"]\n",
        )
        .expect("config");
        let store = crate::store::TaskStore::new(&dir);
        let mut state = crate::domain::DomainState::new();
        let scope = TaskScope::Project {
            path: "/repos/app".into(),
        };
        let t1 = state
            .create(
                "Prereq",
                None,
                scope.clone(),
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("t1");
        let t2 = state
            .create_assigned(
                "First dependent",
                None,
                scope.clone(),
                ProvenanceOrigin::Manual,
                None,
                Some("implementer".into()),
            )
            .expect("t2");
        let t3 = state
            .create_assigned(
                "Second dependent",
                None,
                scope,
                ProvenanceOrigin::Manual,
                None,
                Some("implementer".into()),
            )
            .expect("t3");
        state.assign_numbers_for_persistence();
        state.set_after(t2, &[1]).expect("after t2");
        state.set_after(t3, &[1]).expect("after t3");
        state
            .set_status(t2, crate::domain::HumanStatus::Ready)
            .expect("ready t2");
        state
            .set_status(t3, crate::domain::HumanStatus::Ready)
            .expect("ready t3");
        store.save(&state).expect("save");
        (dir, store, state, t1, t2, t3)
    };

    // 1. Sequential `launch_released_with_host`: T2 moves `off` from `[dispatch]` to `[project]`;
    //    T3 must still render commit-only instead of mixing old `[project]` with new `[dispatch]`.
    {
        let (dir, store, mut state, t1, t2, t3) = make_board("seq");
        let mut host = MovingConfigHost {
            inner: FakeHost {
                git: true,
                ..FakeHost::default()
            },
            state_dir: dir.clone(),
            moved: false,
        };
        state
            .set_status(t1, crate::domain::HumanStatus::Done)
            .expect("done");
        let _ = crate::dispatch::save_releasing_with_host(
            &store,
            &mut state,
            crate::domain::OWNER,
            HostKind::Herdr,
            None,
            &mut host,
        )
        .expect("done");
        assert!(host.moved, "T2 launch should have rewritten config.toml");
        for id in [t2, t3] {
            let prompt = state
                .get(id)
                .and_then(|task| task.dispatch.as_ref())
                .and_then(|record| record.argv.last())
                .expect("released prompt");
            assert!(
                prompt.contains("Do not push it or open a pull request"),
                "released task must stay commit-only:\n{prompt}"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    // 2. Board `begin_released_launches`: config moves during T2's launch; T3 must stay on the
    //    same config snapshot.
    {
        let (dir, store, mut state, t1, _t2, _t3) = make_board("board");
        let mut host = MovingConfigHost {
            inner: FakeHost {
                git: true,
                ..FakeHost::default()
            },
            state_dir: dir.clone(),
            moved: false,
        };
        state
            .set_status(t1, crate::domain::HumanStatus::Done)
            .expect("done");
        let _ = crate::dispatch::save_releasing_planned(
            &store,
            &mut state,
            crate::domain::OWNER,
            HostKind::Herdr,
            None,
            &mut host,
        )
        .expect("planned");

        let (refused, launches, batch) =
            crate::dispatch::begin_released_launches(&mut state, &dir, HostKind::Herdr, &mut host);
        assert!(refused.is_empty(), "{refused:?}");
        assert_eq!(launches.len(), 2);
        assert!(host.moved, "T2 launch should have rewritten config.toml");
        let landed = batch.take_landed();
        assert_eq!(landed.len(), 2);
        for (_, outcome) in landed {
            let launched = outcome.expect("launched");
            let prompt = launched.record.argv.last().expect("prompt");
            assert!(
                prompt.contains("Do not push it or open a pull request"),
                "board released task must stay commit-only:\n{prompt}"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }
}

/// Capturing `Result<DispatchSettings, String>` prevents an invalid `[dispatch]` table from
/// falling back to a second disk read if `config.toml` is repaired before launch/preview runs
/// (which would otherwise mix old `profiles` with the new `[dispatch]` and ask for a PR).
#[test]
fn invalid_dispatch_snapshot_is_never_reloaded_after_concurrent_repair() {
    let dir = std::env::temp_dir().join(format!(
        "tsk-invalid-repair-race-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let repo = dir.join("repo");
    fs::create_dir_all(&repo).expect("repo");
    let git = |args: &[&str]| {
        let output = crate::process::git_command(&repo)
            .args(["-c", "user.email=t@t", "-c", "user.name=t"])
            .args(args)
            .output()
            .expect("git");
        assert!(output.status.success(), "{args:?}: {output:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "init"]);
    git(&["remote", "add", "origin", "https://example.com/a/app.git"]);

    let repo_str = repo.to_string_lossy().into_owned();
    let config_path = dir.join("config.toml");
    // v1: invalid `[dispatch]`, no `[project]` override.
    fs::write(
        &config_path,
        "[dispatch]\npull_request = \"never\"\n[agent.implementer]\ncommand = [\"runner\"]\n",
    )
    .expect("v1 config");

    let document = crate::agents::ConfigDocument::read(&dir);
    let profiles = document.agent_profiles().expect("profiles valid in v1");
    let captured_dispatch = document
        .dispatch_settings()
        .map_err(|error| error.to_string());
    assert!(captured_dispatch.is_err());

    // v2: repaired by moving `"off"` into `[project]` and clearing `[dispatch]`.
    fs::write(
        &config_path,
        format!(
            "[project.\"{}\"]\npull_request = \"off\"\n[agent.implementer]\ncommand = [\"runner\"]\n",
            repo_str.replace('\\', "\\\\").replace('"', "\\\"")
        ),
    )
    .expect("v2 config");

    let mut state = crate::domain::DomainState::new();
    let id = state
        .create_assigned(
            "Race check",
            None,
            TaskScope::Project { path: repo_str },
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("task");
    state.assign_numbers_for_persistence();
    state.set_base(id, Some("main".into())).expect("base");

    // 1. `preview_prompt` with pinned `Err` refuses with `agent-config` instead of reloading v2.
    let mut sys_host = SystemDispatchHost::in_state_dir(&dir);
    sys_host.pin_dispatch_settings(Some(captured_dispatch.clone()));
    let preview_err = preview_prompt(&state, id, &profiles, Some("main"), &mut sys_host)
        .expect_err("pinned Err must not fall back to repaired disk config");
    sys_host.pin_dispatch_settings(None);
    assert_eq!(preview_err.code(), "agent-config");

    // 2. `launch_with_host` with captured `Err` refuses with `agent-config` instead of reloading v2.
    let mut fake = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    let job = check_with_host(&state, id, &profiles, false, HostKind::Herdr, &mut fake)
        .expect("eligible")
        .with_dispatch_settings(captured_dispatch);
    let launch_err = launch_with_host(&job, Some("main"), &mut fake)
        .expect_err("captured Err must refuse without mixing v1 profiles with v2 [dispatch]");
    assert_eq!(launch_err.code(), "agent-config");
    assert_eq!(fake.creates, 0);

    // 3. Released launches (`launch_released_with_host` and `begin_released_launches`) preserve
    //    the captured `Err` even if `config.toml` is repaired before execution.
    struct RepairingHost {
        inner: FakeHost,
        config_path: PathBuf,
        repaired_config: String,
    }

    impl DispatchHost for RepairingHost {
        fn is_git_repo(&mut self, project: &Path) -> Result<bool, String> {
            // Simulate concurrent repair right after `launch_config` read v1.
            fs::write(&self.config_path, &self.repaired_config).expect("repair");
            self.inner.is_git_repo(project)
        }
        fn dispatch_settings(&self) -> Result<crate::agents::DispatchSettings, String> {
            crate::agents::DispatchSettings::load(self.config_path.parent().expect("dir"))
                .map_err(|error| error.to_string())
        }
        fn resolve_base(&mut self, project: &Path) -> Result<String, String> {
            self.inner.resolve_base(project)
        }
        fn create_worktree(
            &mut self,
            project: &Path,
            branch: &str,
            base: Option<&str>,
            label: &str,
        ) -> Result<CreatedWorktree, String> {
            self.inner.create_worktree(project, branch, base, label)
        }
        fn root_pane(&mut self, workspace: &str) -> Result<String, RootPaneError> {
            self.inner.root_pane(workspace)
        }
        fn run_in_pane(&mut self, pane: &str, command: &str) -> Result<(), String> {
            self.inner.run_in_pane(pane, command)
        }
        fn launcher_path(&self, workspace_id: &str) -> Result<PathBuf, String> {
            self.inner.launcher_path(workspace_id)
        }
        fn write_launcher(&mut self, workspace_id: &str, content: &str) -> Result<PathBuf, String> {
            self.inner.write_launcher(workspace_id, content)
        }
    }

    let repaired_text = "[project.\"/repos/app\"]\npull_request = \"off\"\n\
                         [agent.implementer]\ncommand = [\"runner\"]\n"
        .to_string();
    let invalid_text = "[dispatch]\npull_request = \"never\"\n\
                        [agent.implementer]\ncommand = [\"runner\"]\n";

    // 3a. Sequential `launch_released_with_host`.
    {
        let rdir = dir.join("rel-seq");
        fs::create_dir_all(&rdir).expect("rdir");
        fs::write(rdir.join("config.toml"), invalid_text).expect("invalid");
        let store = crate::store::TaskStore::new(&rdir);
        let mut rstate = crate::domain::DomainState::new();
        let scope = TaskScope::Project {
            path: "/repos/app".into(),
        };
        let t1 = rstate
            .create(
                "Prereq",
                None,
                scope.clone(),
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("t1");
        let t2 = rstate
            .create_assigned(
                "Dep",
                None,
                scope,
                ProvenanceOrigin::Manual,
                None,
                Some("implementer".into()),
            )
            .expect("t2");
        rstate.assign_numbers_for_persistence();
        rstate.set_after(t2, &[1]).expect("after");
        rstate
            .set_status(t2, crate::domain::HumanStatus::Ready)
            .expect("ready");
        store.save(&rstate).expect("save");
        rstate
            .set_status(t1, crate::domain::HumanStatus::Done)
            .expect("done");

        let mut rhost = RepairingHost {
            inner: FakeHost {
                git: true,
                ..FakeHost::default()
            },
            config_path: rdir.join("config.toml"),
            repaired_config: repaired_text.clone(),
        };
        let released = crate::dispatch::save_releasing_with_host(
            &store,
            &mut rstate,
            crate::domain::OWNER,
            HostKind::Herdr,
            None,
            &mut rhost,
        )
        .expect("save");
        assert!(
            released.iter().any(|r| matches!(
                &r.start,
                crate::dispatch::ReleasedStart::BackToReady(msg) if msg.contains("pull_request")
            )),
            "sequential released launch must refuse with captured agent-config error: {released:?}"
        );
        assert_eq!(rhost.inner.creates, 0);
    }

    // 3b. Board `begin_released_launches`.
    {
        let rdir = dir.join("rel-board");
        fs::create_dir_all(&rdir).expect("rdir");
        fs::write(rdir.join("config.toml"), invalid_text).expect("invalid");
        let store = crate::store::TaskStore::new(&rdir);
        let mut rstate = crate::domain::DomainState::new();
        let scope = TaskScope::Project {
            path: "/repos/app".into(),
        };
        let t1 = rstate
            .create(
                "Prereq",
                None,
                scope.clone(),
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("t1");
        let t2 = rstate
            .create_assigned(
                "Dep",
                None,
                scope,
                ProvenanceOrigin::Manual,
                None,
                Some("implementer".into()),
            )
            .expect("t2");
        rstate.assign_numbers_for_persistence();
        rstate.set_after(t2, &[1]).expect("after");
        rstate
            .set_status(t2, crate::domain::HumanStatus::Ready)
            .expect("ready");
        store.save(&rstate).expect("save");
        rstate
            .set_status(t1, crate::domain::HumanStatus::Done)
            .expect("done");

        let mut rhost = RepairingHost {
            inner: FakeHost {
                git: true,
                ..FakeHost::default()
            },
            config_path: rdir.join("config.toml"),
            repaired_config: repaired_text,
        };
        let _ = crate::dispatch::save_releasing_planned(
            &store,
            &mut rstate,
            crate::domain::OWNER,
            HostKind::Herdr,
            None,
            &mut rhost,
        )
        .expect("planned");
        let (refused, launches, batch) = crate::dispatch::begin_released_launches(
            &mut rstate,
            &rdir,
            HostKind::Herdr,
            &mut rhost,
        );
        assert!(refused.is_empty(), "{refused:?}");
        assert_eq!(launches.len(), 1);
        let landed = batch.take_landed();
        assert_eq!(landed.len(), 1);
        let err = landed[0]
            .1
            .as_ref()
            .expect_err("board released launch must refuse with captured agent-config error");
        assert_eq!(err.code(), "agent-config");
        assert_eq!(rhost.inner.creates, 0);
    }

    let _ = fs::remove_dir_all(&dir);
}

/// The settings, the worktree and the base are those of the directory its launch runs in.
#[test]
fn a_neutral_project_is_previewed_in_its_checkout_here() {
    let profiles = layered_profiles();
    let (mut state, id) = task();
    let key = state.add_neutral_project("App").expect("project");
    let scope = TaskScope::Project { path: key.clone() };
    state
        .edit(id, "Ship Dispatch!!!", None, scope, None)
        .expect("move");
    let mut host = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    let nowhere = preview_prompt(&state, id, &profiles, None, &mut host);
    assert_eq!(nowhere, Err(DispatchError::NeedsGitProject));

    state.add_checkout(&key, None, "/repos/app").expect("path");
    let preview = preview_prompt(&state, id, &profiles, None, &mut host).expect("preview");
    let expected = Path::new("/worktrees")
        .join("app")
        .join("tsk-t1-ship-dispatch");
    let expected = expected.to_string_lossy().into_owned();
    assert_eq!(preview.worktree.as_ref(), Some(&expected));
    let prompt = preview.argv.last().expect("prompt");
    assert!(
        prompt.ends_with("Project rule for T1.\n\nProfile rule."),
        "{prompt}"
    );
}

#[test]
fn a_prompt_preview_renders_like_a_dispatch_and_changes_nothing() {
    let profiles = layered_profiles();
    let (mut state, id) = task();
    state.set_base(id, Some("release".into())).expect("base");
    let before = serde_json::to_string(&state).expect("state");
    // A leftover branch of the first name moves the preview on, as a dispatch would.
    let mut host = FakeHost {
        git: true,
        taken: vec!["tsk/t1-ship-dispatch".into()],
        ..FakeHost::default()
    };
    let preview = preview_prompt(&state, id, &profiles, None, &mut host).expect("preview");
    assert_eq!(serde_json::to_string(&state).expect("state"), before);
    assert!(preview.predicted && !preview.cleaned && !preview.desk);
    let expected_worktree = Path::new("/worktrees")
        .join("app")
        .join("tsk-t1-ship-dispatch-2");
    assert_eq!(
        preview.worktree.as_deref(),
        Some(expected_worktree.to_string_lossy().as_ref())
    );
    assert_eq!(preview.env_names, [crate::domain::AGENT_ENV]);
    let prompt = preview.argv.last().expect("prompt");
    assert!(
        prompt
            .contains("tsk-t1-ship-dispatch-2 on branch tsk/t1-ship-dispatch-2, based on release."),
        "{prompt}"
    );
    assert!(prompt.contains("review --on coordinator"), "{prompt}");
    assert!(
        prompt.ends_with("Project rule for T1.\n\nProfile rule."),
        "{prompt}"
    );

    // A desk task has no project settings: the default, the profile's own text, and you.
    let desk = state
        .create_assigned(
            "Desk work",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("desk task");
    state.assign_numbers_for_persistence();
    let preview =
        preview_prompt(&state, desk, &profiles, Some("main"), &mut host).expect("preview");
    assert!(preview.desk && !preview.predicted && !preview.cleaned);
    assert_eq!(preview.worktree, None);
    let prompt = preview.argv.last().expect("prompt");
    assert!(
        prompt.contains("in worktree {worktree} on branch {branch}, based on {base}."),
        "{prompt}"
    );
    assert!(
        prompt.contains("Push and open a pull request into {base}"),
        "{prompt}"
    );
    assert!(prompt.contains("review --on you"), "{prompt}");
    assert!(!prompt.contains("Project rule"), "{prompt}");
    assert!(prompt.ends_with("\n\nProfile rule."), "{prompt}");

    // With `[dispatch] pull_request = "off"`, a desk preview switches to commit-only too.
    let mut off_host = FakeHost {
        git: true,
        dispatch_settings: Some(Ok(crate::agents::ConfigDocument::parse(
            "[dispatch]\npull_request = \"off\"\n",
        )
        .dispatch_settings()
        .expect("off"))),
        ..FakeHost::default()
    };
    let off_preview =
        preview_prompt(&state, desk, &profiles, Some("main"), &mut off_host).expect("off preview");
    let off_prompt = off_preview.argv.last().expect("prompt");
    assert!(
        off_prompt.contains("Commit your work on {branch}. Do not push it or open a pull request"),
        "{off_prompt}"
    );

    state.assign(desk, None).expect("unassign");
    assert_eq!(
        preview_prompt(&state, desk, &profiles, None, &mut host).map(|_| ()),
        Err(DispatchError::NoAssignee)
    );
}

#[test]
fn a_dispatch_and_its_preview_render_the_tasks_artifacts() {
    let profiles = profiles_from(
        "[agent.implementer]\ncommand = [\"runner\", \"refs={artifacts}\"]\n\
         prompt = \"Read:\\n{artifacts}\"\n",
    );
    let (mut state, id) = task();
    let mut host = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    // Nothing attached renders as nothing, not as a literal placeholder.
    let preview = preview_prompt(&state, id, &profiles, None, &mut host).expect("preview");
    assert_eq!(preview.argv, ["runner", "refs=", "Read:\n"]);

    let url = "https://example.com/pull/42";
    state
        .add_artifact(id, url, Some("PR #42"), 0, "you")
        .expect("add");
    state
        .add_artifact(id, "https://example.com/run/7", None, 0, "you")
        .expect("add");
    let list = "- PR #42: https://example.com/pull/42\n- https://example.com/run/7";
    let expected = [
        "runner".to_owned(),
        format!("refs={list}"),
        format!("Read:\n{list}"),
    ];
    let preview = preview_prompt(&state, id, &profiles, None, &mut host).expect("preview");
    assert_eq!(preview.argv, expected);
    let result = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
        .expect("dispatch");
    assert_eq!(result.record.argv, expected);
}

#[test]
fn a_prompt_preview_of_a_dispatched_task_reads_its_record() {
    let profiles = layered_profiles();
    let (mut state, id) = task();
    let mut host = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host).expect("dispatch");
    // A record the next dispatch would never pick: a renamed worktree and branch, and a
    // remote base that shortens with its recorded remote.
    let mut record = state
        .get(id)
        .and_then(|task| task.dispatch.clone())
        .expect("record");
    record.worktree = "/work/kept-T1".into();
    record.branch = "tsk/t1-kept".into();
    record.base = Some("upstream/release".into());
    record.base_remote = Some("upstream".into());
    state.record_dispatch(id, record).expect("record");
    let before = serde_json::to_string(&state).expect("state");

    let mut fresh = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    let preview = preview_prompt(&state, id, &profiles, Some("main"), &mut fresh).expect("preview");
    assert_eq!(serde_json::to_string(&state).expect("state"), before);
    assert!(!preview.predicted && !preview.cleaned && !preview.desk);
    assert_eq!(preview.worktree.as_deref(), Some("/work/kept-T1"));
    let prompt = preview.argv.last().expect("prompt");
    assert!(
        prompt.contains("in worktree /work/kept-T1 on branch tsk/t1-kept, based on release."),
        "{prompt}"
    );
}

#[test]
fn a_prompt_preview_of_a_cleaned_dispatch_uses_the_current_worktree_root() {
    let profiles = layered_profiles();
    let (mut state, id) = task();
    let mut host = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host).expect("dispatch");
    let mut record = state
        .get(id)
        .and_then(|task| task.dispatch.clone())
        .expect("record");
    record.worktree = "/old/removed-T1".into();
    record.branch = "tsk/t1-kept".into();
    record.base = Some("upstream/release".into());
    record.base_remote = Some("upstream".into());
    state.record_dispatch(id, record).expect("record");
    state
        .record_dispatch_cleaned(id, crate::domain::CleanupOutcome::Removed)
        .expect("mark cleaned");
    let before = serde_json::to_string(&state).expect("state");

    let mut fresh = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    let preview = preview_prompt(&state, id, &profiles, Some("main"), &mut fresh).expect("preview");
    assert_eq!(serde_json::to_string(&state).expect("state"), before);
    assert!(preview.predicted && preview.cleaned && !preview.desk);
    let expected_worktree = Path::new("/worktrees").join("app").join("tsk-t1-kept");
    let expected_worktree = expected_worktree.to_string_lossy();
    assert_eq!(
        preview.worktree.as_deref(),
        Some(expected_worktree.as_ref())
    );
    let prompt = preview.argv.last().expect("prompt");
    assert!(
        prompt.contains(&format!(
            "in worktree {expected_worktree} on branch tsk/t1-kept, based on release."
        )),
        "{prompt}"
    );
    assert!(!prompt.contains("/old/removed-T1"), "{prompt}");

    let mut bad = FakeHost {
        git: true,
        fail_root: Some("config.toml: [dispatch] worktrees must be a string".into()),
        ..FakeHost::default()
    };
    assert!(matches!(
        preview_prompt(&state, id, &profiles, None, &mut bad),
        Err(DispatchError::AgentConfig(_))
    ));
}

#[test]
fn a_prompt_preview_of_a_cleaned_dispatch_moved_to_the_desk_keeps_placeholders() {
    let profiles = layered_profiles();
    let (mut state, id) = task();
    let mut host = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host).expect("dispatch");
    let mut record = state
        .get(id)
        .and_then(|task| task.dispatch.clone())
        .expect("record");
    record.worktree = "/old/removed-T1".into();
    record.branch = "tsk/t1-kept".into();
    state.record_dispatch(id, record).expect("record");
    state
        .record_dispatch_cleaned(id, crate::domain::CleanupOutcome::Removed)
        .expect("mark cleaned");
    state
        .edit_with_assignee_and_base(
            id,
            "Ship Dispatch!!!",
            Some("notes".into()),
            TaskScope::Global,
            None,
            Some("implementer".into()),
            None,
        )
        .expect("move to desk");

    let preview = preview_prompt(&state, id, &profiles, None, &mut host).expect("preview");
    assert!(preview.desk && !preview.predicted && !preview.cleaned);
    assert_eq!(preview.worktree, None);
    let prompt = preview.argv.last().expect("prompt");
    assert!(
        prompt.contains("in worktree {worktree} on branch {branch}, based on {base}."),
        "{prompt}"
    );
    assert!(!prompt.contains("/old/removed-T1"), "{prompt}");
}

#[test]
fn dispatch_and_preview_apply_dispatch_prompt_layers_and_refuse_broken_config_before_side_effects()
{
    let dir = std::env::temp_dir().join(format!(
        "tsk-dispatch-layers-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).expect("mkdir");
    fs::write(
        dir.join("config.toml"),
        "[dispatch]\nprompt = \"Global base for T{number} to {on}.\"\n\
         [project.\"/repos/app\"]\nreview_on = \"coordinator\"\nprompt_append = \"Project append.\"\n\
         [agent.implementer]\ncommand = [\"runner\"]\nprompt_append = \"Profile append.\"\n",
    )
    .expect("config");
    let profiles = AgentProfiles::load(&dir).expect("profiles");
    let dispatch_settings = crate::agents::DispatchSettings::load(&dir).expect("dispatch");
    let (mut state, id) = task();
    let mut host = FakeHost {
        git: true,
        dispatch_settings: Some(Ok(dispatch_settings.clone())),
        ..FakeHost::default()
    };

    let launched = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
        .expect("dispatch");
    assert_eq!(
        launched.record.argv.last().map(String::as_str),
        Some("Global base for T1 to coordinator.\n\nProject append.\n\nProfile append.")
    );

    // Desk task receives `[dispatch] prompt` with `{on}` = `you` and no project layer.
    let desk = state
        .create_assigned(
            "Desk work",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("desk");
    state.assign_numbers_for_persistence();
    let desk_preview = preview_prompt(&state, desk, &profiles, None, &mut host).expect("desk");
    assert_eq!(
        desk_preview.argv.last().map(String::as_str),
        Some("Global base for T2 to you.\n\nProfile append.")
    );

    // Broken `[dispatch]` refuses `launch_with_host` before any worktree, workspace, or launcher.
    let (mut fresh_state, fresh_id) = task();
    let before = serde_json::to_string(&fresh_state).expect("before");
    let mut broken = FakeHost {
        git: true,
        dispatch_settings: Some(Err(
            "config.toml: [dispatch] set prompt or prompt_append, not both: prompt replaces the default, prompt_append adds to it".into(),
        )),
        ..FakeHost::default()
    };
    let error = run_with_host(
        &mut fresh_state,
        fresh_id,
        &profiles,
        false,
        HostKind::Herdr,
        &mut broken,
    )
    .expect_err("broken dispatch refuses");
    assert_eq!(error.code(), "agent-config");
    assert_eq!(broken.creates, 0);
    assert!(broken.runs.is_empty() && broken.launchers.is_empty());
    assert_eq!(serde_json::to_string(&fresh_state).expect("after"), before);

    // Broken `[dispatch]` refuses `preview_prompt` on both project and desk tasks.
    assert!(matches!(
        preview_prompt(&fresh_state, fresh_id, &profiles, None, &mut broken),
        Err(DispatchError::AgentConfig(_))
    ));
    assert!(matches!(
        preview_prompt(&state, desk, &profiles, None, &mut broken),
        Err(DispatchError::AgentConfig(_))
    ));
    fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn unix_dispatch_types_a_fixed_line_and_keeps_task_text_and_env_values_off_it() {
    let path = std::env::temp_dir().join(format!(
        "tsk-dispatch-env-profiles-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&path).expect("mkdir");
    fs::write(
        path.join("config.toml"),
        "[agent.implementer]\ncommand = [\"runner\", \"{title}\"]\n\
         [agent.implementer.env]\nAPI_TOKEN = \"sk-secret-value\"\n",
    )
    .expect("agents");
    let profiles = AgentProfiles::load(&path).expect("profiles");
    let (mut state, id) = task();
    let mut host = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    let result = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
        .expect("dispatch");

    assert_eq!(
        host.runs,
        vec![(
            "w9:p1".to_string(),
            "/bin/sh \"/home/some one/tsk/launchers/dispatch-w9.sh\"".to_string()
        )]
    );
    assert_eq!(host.launchers.len(), 1, "one launcher per launch");
    let (workspace, script) = &host.launchers[0];
    assert_eq!(workspace, "w9");
    assert!(
        script.contains("\nexport 'API_TOKEN'='sk-secret-value'\n"),
        "{script}"
    );
    assert!(
        script.contains(&format!("\nexport 'TSK_AGENT'='{}'\n", result.assignee)),
        "the agent's tsk calls know who they are: {script}"
    );
    assert!(script.contains("'Ship Dispatch!!!'"), "{script}");

    assert!(!result.record.argv.concat().contains("sk-secret-value"));
    let saved = serde_json::to_string(&state).expect("state");
    assert!(saved.contains("Ship Dispatch!!!"), "the record is saved");
    assert!(!saved.contains("sk-secret-value"), "{saved}");
    assert!(!saved.contains("API_TOKEN"), "{saved}");
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn a_unix_dispatch_refuses_an_env_key_sh_cannot_export_before_anything_exists() {
    let path = std::env::temp_dir().join(format!(
        "tsk-dispatch-bad-env-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&path).expect("mkdir");
    fs::write(
        path.join("config.toml"),
        "[agent.implementer]\ncommand = [\"runner\"]\n\
         [agent.implementer.env]\n\"BAD-KEY\" = \"v\"\n",
    )
    .expect("agents");
    let profiles = AgentProfiles::load(&path).expect("profiles");
    let (mut state, id) = task();
    let before = serde_json::to_value(&state).expect("before");
    let mut host = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    let error = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
        .expect_err("refused");
    assert_eq!(error.code(), "agent-config");
    assert!(
        error
            .to_string()
            .contains("env key \"BAD-KEY\" is not a variable name"),
        "{error}"
    );
    assert_eq!((host.creates, host.runs.len()), (0, 0));
    assert!(host.launchers.is_empty());
    assert_eq!(serde_json::to_value(&state).expect("after"), before);
    // Windows names variables its own way: the same key launches there.
    let mut host = windows_host();
    run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host).expect("dispatch");
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn unix_cleanup_removes_the_launcher_a_failed_login_left_behind() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    run_with_host(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Herdr,
        &mut FakeHost {
            git: true,
            ..FakeHost::default()
        },
    )
    .expect("dispatch");
    let mut host = FakeHost {
        cleanup: Some(clean_inspection()),
        ..FakeHost::default()
    };
    clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect("cleaned");
    assert_eq!(host.removed_launchers, ["w9"]);
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn a_unix_launch_the_pane_never_ran_removes_its_launcher() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    let mut host = FakeHost {
        git: true,
        fail_run: Some("pane gone".into()),
        ..FakeHost::default()
    };
    run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
        .expect_err("refused");
    assert_eq!(host.removed_launchers, ["w9"]);
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn launcher_files_are_named_from_the_workspace_id_alone() {
    assert_eq!(
        launcher_file_name("w7T", HostPlatform::Windows),
        "dispatch-w7T.ps1"
    );
    assert_eq!(
        launcher_file_name(r"..\w:1", HostPlatform::Windows),
        "dispatch-___w_1.ps1"
    );
    assert_eq!(
        launcher_file_name("../w:1", HostPlatform::Unix),
        "dispatch-___w_1.sh"
    );
}

#[test]
fn the_unix_launch_line_runs_a_literal_launcher_with_bin_sh() {
    assert_eq!(
        sh_launch_line(Path::new(
            "/Users/Some One (work)/tsk & co's/launchers/dispatch-w7T.sh"
        )),
        Ok("/bin/sh \"/Users/Some One (work)/tsk & co's/launchers/dispatch-w7T.sh\"".into())
    );
    // Every character sh, bash, zsh, fish, or nushell still reads inside double quotes.
    for state in [
        "/tsk/$state",
        "/tsk/$(touch x)",
        "/tsk/`tick`",
        "/tsk/back\\slash",
        "/tsk/dq\"uote",
        "/tsk/bang!",
        "/tsk/new\nline",
        "/tsk/smart\u{201c}quote",
    ] {
        let launcher = format!("{state}/launchers/dispatch-w1.sh");
        let refused = sh_launch_line(Path::new(&launcher)).expect_err(state);
        assert_eq!(refused.code(), "unsafe-state-dir", "{state:?}");
        assert!(
            refused
                .to_string()
                .starts_with(&format!("the state directory {state} contains")),
            "{refused}"
        );
    }
    assert_eq!(
        sh_launch_line(Path::new("tsk/launchers/x.sh")),
        Err(DispatchError::Host(
            "launcher path tsk/launchers/x.sh is not absolute".into()
        ))
    );
}

#[test]
fn a_unix_state_dir_the_pane_would_expand_refuses_before_anything_exists() {
    let (path, profiles) = profiles();
    let (mut state_doc, id) = task();
    let before = serde_json::to_value(&state_doc).expect("before");
    let mut host = FakeHost {
        git: true,
        state_dir: Some("/home/$USER/tsk".into()),
        ..FakeHost::default()
    };
    let error = run_with_host(
        &mut state_doc,
        id,
        &profiles,
        false,
        HostKind::Herdr,
        &mut host,
    )
    .expect_err("refused");
    assert_eq!(error.code(), "unsafe-state-dir");
    assert_eq!((host.creates, host.runs.len()), (0, 0));
    assert!(host.launchers.is_empty());
    assert_eq!(serde_json::to_value(&state_doc).expect("after"), before);
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn the_launch_line_names_the_trusted_powershell_and_a_literal_launcher() {
    assert_eq!(
        powershell_launch_line(
            Path::new(POWERSHELL),
            Path::new(r"C:\Users\Some One (work)\tsk & co\launchers\dispatch-w7T.ps1")
        ),
        Ok(
            "C:/WINDOWS/System32/WindowsPowerShell/v1.0/powershell.exe -NoProfile \
            -ExecutionPolicy Bypass -File \
            \"C:/Users/Some One (work)/tsk & co/launchers/dispatch-w7T.ps1\""
                .to_string()
        )
    );
    // Every character a PowerShell, cmd, or POSIX pane still expands inside double quotes.
    for state in [
        r"C:\tsk\$state",
        r"C:\tsk\$(Start-Process calc)",
        r"C:\tsk\`tick",
        r"C:\tsk\%USERPROFILE%",
        r"C:\tsk\bang!",
        "C:\\tsk\\smart\u{201c}quote",
    ] {
        let launcher = format!(r"{state}\launchers\dispatch-w1.ps1");
        let refused =
            powershell_launch_line(Path::new(POWERSHELL), Path::new(&launcher)).expect_err(state);
        assert_eq!(refused.code(), "unsafe-state-dir", "{state}");
        let refused = refused.to_string();
        assert!(
            refused.starts_with(&format!(
                "the state directory {} contains",
                state.replace('\\', "/")
            )),
            "{refused}"
        );
    }
    assert_eq!(
        powershell_launch_line(Path::new(POWERSHELL), Path::new(r"tsk\launchers\x.ps1")),
        Err(DispatchError::Host(
            "launcher path tsk/launchers/x.ps1 is not absolute".into()
        ))
    );
    for powershell in [r"C:\Program Files\PowerShell\powershell.exe", "powershell"] {
        assert!(
            powershell_launch_line(Path::new(powershell), Path::new(r"C:\t\x.ps1")).is_err(),
            "{powershell}"
        );
    }
}

#[test]
fn a_state_dir_the_pane_would_expand_refuses_before_anything_exists() {
    let (path, profiles) = profiles();
    for state in [r"C:\tsk\$state dir", r"C:\tsk\`x", r"C:\tsk\100% here"] {
        let (mut state_doc, id) = task();
        let before = serde_json::to_value(&state_doc).expect("before");
        let mut host = FakeHost {
            state_dir: Some(state.into()),
            ..windows_host()
        };
        let error = run_with_host(
            &mut state_doc,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut host,
        )
        .expect_err("refused");
        assert_eq!(error.code(), "unsafe-state-dir", "{state}");
        let named = state
            .chars()
            .find(|c| "$`%".contains(*c))
            .expect("character");
        assert!(
            error.to_string().contains(&format!("contains {named:?}")),
            "{error}"
        );
        assert_eq!((host.creates, host.runs.len()), (0, 0), "{state}");
        assert!(host.launchers.is_empty());
        assert_eq!(serde_json::to_value(&state_doc).expect("after"), before);
    }
    // A space is fine.
    let (mut state_doc, id) = task();
    let mut host = FakeHost {
        state_dir: Some(r"C:\Users\Some One\tsk state".into()),
        ..windows_host()
    };
    run_with_host(
        &mut state_doc,
        id,
        &profiles,
        false,
        HostKind::Herdr,
        &mut host,
    )
    .expect("dispatch");
    assert!(host.runs[0]
        .1
        .ends_with("-File \"C:/Users/Some One/tsk state/launchers/dispatch-w9.ps1\""));
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn the_system_host_writes_absolute_launchers_in_its_state_dir_and_removes_them() {
    let relative = PathBuf::from("target").join(format!(
        "tsk-launchers-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut host = SystemDispatchHost::in_state_dir(&relative);
    let written = host.write_launcher("w:1", "script").expect("written");
    let expected = std::env::current_dir()
        .expect("cwd")
        .join(&relative)
        .join("launchers")
        .join(launcher_file_name("w:1", HostPlatform::native()));
    assert!(written.is_absolute(), "{}", written.display());
    assert_eq!(written, expected);
    assert_eq!(host.launcher_path("w:1"), Ok(expected.clone()));
    assert_eq!(fs::read_to_string(&written).expect("launcher"), "script");
    // It may carry `env` values: owner-only, even over an older readable file.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| fs::metadata(path).expect("mode").permissions().mode() & 0o777;
        assert_eq!(mode(&written), 0o600);
        assert_eq!(mode(written.parent().expect("dir")), 0o700);
        fs::set_permissions(&written, fs::Permissions::from_mode(0o644)).expect("chmod");
        host.write_launcher("w:1", "again").expect("rewritten");
        assert_eq!(mode(&written), 0o600);
    }
    // Its launches' own go with it, never a neighbour's.
    let own = [own_launcher("w:1"), own_launcher("w:1"), "w:1".into()];
    let theirs = [own_launcher("w:10"), "w:1--notes".into()];
    let written = |host: &mut SystemDispatchHost, name: &String| {
        host.write_launcher(name, "script").expect("written")
    };
    let own = own.map(|name| written(&mut host, &name));
    let theirs = theirs.map(|name| written(&mut host, &name));
    assert_ne!(own[0], own[1], "each launch has its own");
    host.remove_launcher("w:1");
    assert!(own.iter().all(|launcher| !launcher.exists()));
    assert!(theirs.iter().all(|launcher| launcher.exists()));
    fs::remove_dir_all(relative).expect("cleanup");
}

#[test]
fn launch_names_the_herdr_agent_after_the_task_and_profile() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    let number = state.get(id).and_then(|task| task.number).expect("number");
    let mut host = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    let result = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
        .expect("dispatch");
    assert_eq!(
        result.naming,
        Some(AgentNaming {
            pane_id: "w9:p1".into(),
            name: format!("t{number}-implementer"),
        })
    );
    assert_eq!(
        host.agent_checks, 0,
        "a fresh pane needs no occupancy check"
    );
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn again_names_only_a_pane_that_had_no_running_agent() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    let number = state.get(id).and_then(|task| task.number).expect("number");
    let mut first = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    run_with_host(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Herdr,
        &mut first,
    )
    .expect("first");

    let mut empty_pane = FakeHost {
        git: true,
        pane_agent: Some(false),
        ..FakeHost::default()
    };
    let relaunch = run_with_host(
        &mut state,
        id,
        &profiles,
        true,
        HostKind::Herdr,
        &mut empty_pane,
    )
    .expect("again");
    assert_eq!(
        relaunch.naming.map(|naming| naming.name),
        Some(format!("t{number}-implementer"))
    );

    for pane_agent in [Some(true), None] {
        let mut occupied = FakeHost {
            git: true,
            pane_agent,
            ..FakeHost::default()
        };
        let relaunch = run_with_host(
            &mut state,
            id,
            &profiles,
            true,
            HostKind::Herdr,
            &mut occupied,
        )
        .expect("again");
        assert_eq!(occupied.agent_checks, 1);
        assert_eq!(occupied.runs.len(), 1, "the relaunch itself still runs");
        assert_eq!(relaunch.naming, None, "{pane_agent:?}");
    }
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn agent_name_is_herdr_legal_for_every_profile_name() {
    assert_eq!(agent_name(105, "claude"), "t105-claude");
    assert_eq!(agent_name(12, "review.strict"), "t12-review-strict");
    let long = "a".repeat(32);
    let name = agent_name(1234, &long);
    assert_eq!(name.len(), 32);
    assert_eq!(name, format!("t1234-{}", "a".repeat(26)));
    let cut_at_separator = format!("{}.b", "a".repeat(26));
    assert_eq!(
        agent_name(1234, &cut_at_separator),
        format!("t1234-{}", "a".repeat(26))
    );
}

#[test]
fn dispatch_records_and_reuses_the_creation_base_while_legacy_cleanup_keeps_the_branch() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    let mut launch = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    let dispatched = run_with_host(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Herdr,
        &mut launch,
    )
    .expect("dispatch");
    assert_eq!(dispatched.record.base.as_deref(), Some("main"));
    assert_eq!(launch.created_bases, vec![Some("main".into())]);

    // Records from before exact base tracking: no base at all, or a short base without
    // `base_ref`. Both clean the worktree but keep the branch, even when reported merged.
    for base in [None, Some("main")] {
        let (mut legacy, legacy_id) = task();
        legacy
            .record_dispatch(
                legacy_id,
                Dispatch {
                    argv: vec!["agent".into()],
                    worktree: "/tmp/worktree".into(),
                    branch: "tsk/t1-legacy".into(),
                    base: base.map(str::to_string),
                    base_ref: None,
                    base_commit: None,
                    base_remote: None,
                    host: crate::domain::AgentHost::Herdr,
                    session: "w9".into(),
                    at: SystemTime::now(),
                    cleaned: false,
                    env: None,
                    operation_id: None,
                },
            )
            .expect("legacy dispatch");
        let mut cleanup = FakeHost {
            cleanup: Some(CleanupInspection {
                unreachable_remote: None,
                warning: None,
                base_available: true,
                worktree_exists: true,
                dirty: false,
                dirty_files: Vec::new(),
                checked_out_elsewhere: false,
                branch_merged: true,
                workspace_exists: true,
                target_matches: true,
            }),
            ..FakeHost::default()
        };
        let result =
            clean_with_host(&mut legacy, legacy_id, HostKind::Herdr, &mut cleanup).expect("clean");
        assert_eq!(cleanup.inspected_bases, vec![base.map(str::to_string)]);
        assert_eq!(result.worktree, WorktreeCleanup::Removed, "base {base:?}");
        assert_eq!(result.branch, BranchCleanup::Kept, "base {base:?}");
        assert_eq!(
            result.branch_reason,
            Some(BranchRetentionReason::NoRecordedBase),
            "base {base:?}"
        );
        assert_eq!(cleanup.deleted_branches, 0, "base {base:?}");
    }
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn explicit_base_and_one_off_override_leave_task_preference_unchanged() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    state.set_base(id, Some("saved-base".into())).unwrap();
    let mut launch = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    let dispatched = run_with_host_base(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Herdr,
        Some("override"),
        &mut launch,
    )
    .unwrap();
    assert_eq!(dispatched.record.base.as_deref(), Some("override"));
    assert_eq!(state.get(id).unwrap().base.as_deref(), Some("saved-base"));
    assert_eq!(launch.created_bases, vec![Some("override".into())]);
    let mut again = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    let relaunched = run_with_host_base(
        &mut state,
        id,
        &profiles,
        true,
        HostKind::Herdr,
        Some("different"),
        &mut again,
    )
    .unwrap();
    assert_eq!(relaunched.record.base.as_deref(), Some("override"));
    assert!(again.created_bases.is_empty());
    fs::remove_dir_all(path).unwrap();
}
