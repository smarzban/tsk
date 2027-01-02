//! Dispatch CLI: routing, parsing, stable refusal codes, and persistence.

use crate::git_base::git_fixture::{Fixture, FixtureGit};
#[cfg(unix)]
use crate::stub;
use std::fs;
use std::io::Cursor;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use tsk_tui::dispatch::HostKind;

use std::path::{Path, PathBuf};

use tsk_tui::cli::parser::TaskAddress;
use tsk_tui::cli::run_with;
use tsk_tui::cli::{clean, dispatch};
use tsk_tui::dispatch::{CleanupInspection, CreatedWorktree, DispatchHost, WorktreeCleanup};
use tsk_tui::domain::{DomainState, HumanStatus, ProvenanceOrigin, TaskScope};
use tsk_tui::store::TaskStore;

static SEQ: AtomicU64 = AtomicU64::new(0);

/// A real host whose launchers and removal marks land in a fresh temp dir, never the real store.
fn system_host() -> tsk_tui::dispatch::SystemDispatchHost {
    system_host_in(std::env::temp_dir().join(format!(
        "tsk-cli-dispatch-host-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    )))
}

/// A real host beside the store in `state`, without a GitHub CLI: no repository here is on
/// GitHub, and the first start of an installed `gh` takes seconds on Windows.
fn system_host_in(state: impl Into<PathBuf>) -> tsk_tui::dispatch::SystemDispatchHost {
    let state = state.into();
    let gh = state.join("no-gh");
    tsk_tui::dispatch::SystemDispatchHost::in_state_dir(state).with_gh(gh)
}

#[derive(Default)]
struct FakeHost {
    inspection: Option<CleanupInspection>,
    removed: usize,
    /// A store and document a whole-store restore swaps in while the agent launches.
    restore_during_launch: Option<(PathBuf, Vec<u8>)>,
}

impl DispatchHost for FakeHost {
    fn is_git_repo(&mut self, _project: &Path) -> Result<bool, String> {
        Ok(true)
    }

    fn resolve_base(&mut self, _project: &Path) -> Result<String, String> {
        Ok("main".into())
    }

    fn resolve_base_choice(
        &mut self,
        _project: &Path,
        explicit: Option<&str>,
    ) -> Result<tsk_tui::git_base::ResolvedBase, String> {
        let reference = explicit.unwrap_or("main");
        Ok(tsk_tui::git_base::ResolvedBase {
            full_ref: format!("refs/heads/{reference}"),
            reference: reference.into(),
            commit: None,
            remote: None,
            warning: None,
        })
    }

    fn create_worktree(
        &mut self,
        _project: &Path,
        branch: &str,
        _base: Option<&str>,
        _label: &str,
    ) -> Result<CreatedWorktree, String> {
        Ok(CreatedWorktree {
            path: PathBuf::from("/tmp/T1-worktree"),
            branch: branch.into(),
            workspace_id: "workspace-1".into(),
            root_pane_id: "pane-1".into(),
        })
    }

    fn inspect_cleanup(
        &mut self,
        _project: &Path,
        _dispatch: &tsk_tui::domain::Dispatch,
        _host_kind: HostKind,
    ) -> Result<CleanupInspection, String> {
        self.inspection
            .clone()
            .ok_or_else(|| "inspection missing".into())
    }

    fn remove_host_worktree(&mut self, _workspace_id: &str) -> Result<(), String> {
        self.removed += 1;
        Ok(())
    }

    fn delete_branch(&mut self, _project: &Path, _branch: &str) -> Result<(), String> {
        Ok(())
    }

    fn root_pane(
        &mut self,
        _workspace_id: &str,
    ) -> Result<String, tsk_tui::dispatch::RootPaneError> {
        Ok("pane-1".into())
    }

    fn run_in_pane(&mut self, _pane_id: &str, _command: &str) -> Result<(), String> {
        if let Some((dir, document)) = self.restore_during_launch.take() {
            TaskStore::new(dir)
                .restore_document(&document, std::time::SystemTime::now())
                .expect("restore while the agent launches");
        }
        Ok(())
    }

    fn launcher_path(&self, workspace_id: &str) -> Result<std::path::PathBuf, String> {
        Ok(format!("/tsk/launchers/dispatch-{workspace_id}.sh").into())
    }

    fn write_launcher(
        &mut self,
        workspace_id: &str,
        _script: &str,
    ) -> Result<std::path::PathBuf, String> {
        self.launcher_path(workspace_id)
    }
}

/// Run `tsk` as its own process outside any host: a test in a Herdr pane or a Rex terminal
/// would otherwise talk to that host, and refuse another host's dispatch.
fn run_outside_any_host<const N: usize>(args: [&str; N]) -> tsk_tui::cli::CliOutput {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_tsk"))
        .args(&args[1..])
        .env_remove("HERDR_ENV")
        .env_remove("REX_SESSION")
        .env_remove("REX_BLOCK")
        .env_remove("TSK_AGENT")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run tsk");
    tsk_tui::cli::CliOutput {
        stdout: String::from_utf8(output.stdout).expect("utf-8 stdout"),
        stderr: String::from_utf8(output.stderr).expect("utf-8 stderr"),
        code: u8::try_from(output.status.code().expect("exit code")).expect("u8 exit"),
    }
}

#[test]
fn dispatch_requires_a_task_and_accepts_again() {
    let missing = run_with(["tsk", "dispatch"], Cursor::new(Vec::<u8>::new()), true);
    assert_eq!(missing.code, 2);
    assert!(missing.stderr.contains("task number is required"));

    let help = run_with(
        ["tsk", "dispatch", "--help"],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(help.code, 0, "{}", help.stderr);
    assert!(help.stdout.contains("usage: tsk dispatch <task> [--again]"));
    assert!(help.stdout.contains("already-dispatched"));
}

#[test]
fn successful_cli_dispatch_persists_record_and_started_together() {
    let dir = std::env::temp_dir().join(format!(
        "tsk-cli-dispatch-success-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).expect("mkdir");
    fs::write(
        dir.join("config.toml"),
        "[agent.implementer]\ncommand = [\"runner\", \"{prompt}\"]\n",
    )
    .expect("profiles");
    let store = TaskStore::new(&dir);
    let mut state = DomainState::new();
    state
        .create_assigned(
            "assigned",
            None,
            TaskScope::Project {
                path: "/repos/app".into(),
            },
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("task");
    store.save(&state).expect("save");

    let result = dispatch::run_with_host(
        TaskAddress::Number(1),
        false,
        Some(dir.clone()),
        HostKind::Herdr,
        &mut FakeHost::default(),
    )
    .expect("dispatch");
    assert_eq!(result.number, 1);
    let receipt: serde_json::Value = serde_json::from_str(
        &tsk_tui::cli::presenter::dispatched_json(result.clone(), true).stdout,
    )
    .expect("receipt");
    assert_eq!(
        receipt,
        serde_json::json!({
            "number": 1,
            "status": "started",
            "assignee": "implementer",
            "host": "herdr",
            "session": "workspace-1",
            "worktree": result.record.worktree,
            "branch": result.record.branch,
            "base": "main",
        })
    );
    let saved = store.load().expect("reload");
    let task = saved.tasks().first().expect("task");
    assert_eq!(task.status, HumanStatus::Started);
    let record = task.dispatch.as_ref().expect("record");
    assert_eq!(record.session, "workspace-1");
    assert_eq!(record.base.as_deref(), Some("main"));
    assert_eq!(record.base_commit, None);
    assert_eq!(record.base_ref.as_deref(), Some("refs/heads/main"));
    let relaunched = dispatch::run_with_host(
        TaskAddress::Number(1),
        true,
        Some(dir.clone()),
        HostKind::Herdr,
        &mut FakeHost::default(),
    )
    .unwrap();
    assert_eq!(
        relaunched.record.base_ref.as_deref(),
        Some("refs/heads/main")
    );
    fs::remove_dir_all(dir).expect("cleanup");
}

/// A restore that lands while `tsk dispatch` launches replaces the store the command loaded.
/// Its save must refuse rather than write back the task the restore removed.
#[test]
fn a_restore_during_a_dispatch_refuses_its_save_and_keeps_the_restored_store() {
    let dir = std::env::temp_dir().join(format!(
        "tsk-cli-dispatch-restore-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).expect("mkdir");
    fs::write(
        dir.join("config.toml"),
        "[agent.implementer]\ncommand = [\"runner\", \"{prompt}\"]\n",
    )
    .expect("profiles");
    let store = TaskStore::new(&dir);
    let mut state = DomainState::new();
    state
        .create(
            "backed up",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("task");
    store.save(&state).expect("save");
    let backup = fs::read(dir.join("tsk.json")).expect("backup");
    let mut state = store.load().expect("load");
    state
        .create_assigned(
            "created after the backup",
            None,
            TaskScope::Project {
                path: "/repos/app".into(),
            },
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("task");
    store.reload_merge_save(&mut state).expect("save");

    let mut host = FakeHost {
        restore_during_launch: Some((dir.clone(), backup.clone())),
        ..FakeHost::default()
    };
    let error = dispatch::run_with_host(
        TaskAddress::Number(2),
        false,
        Some(dir.clone()),
        HostKind::Herdr,
        &mut host,
    )
    .expect_err("the restore replaced the store dispatch loaded");
    assert_eq!(error.code(), "store-error");
    let message = error.to_string();
    assert!(
        message.starts_with("the store was restored from a backup while this command ran"),
        "{message}"
    );
    assert!(
        message.ends_with("; launch undone: run it again"),
        "{message}"
    );
    let restored = store.load().expect("load");
    let titles: Vec<&str> = restored
        .tasks()
        .iter()
        .map(|task| task.title.as_str())
        .collect();
    assert_eq!(titles, ["backed up"], "the dispatch wrote nothing back");
    assert_eq!(restored.next_task_number, 3, "numbering stays past T2");
    fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn cli_dispatch_one_off_base_reaches_core_without_editing_task_base() {
    let dir = std::env::temp_dir().join(format!(
        "tsk-cli-dispatch-base-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).expect("mkdir");
    fs::write(
        dir.join("config.toml"),
        "[agent.implementer]\ncommand = [\"runner\", \"{prompt}\"]\n",
    )
    .expect("profiles");
    let store = TaskStore::new(&dir);
    let mut state = DomainState::new();
    state
        .create_assigned(
            "assigned",
            None,
            TaskScope::Project {
                path: "/repos/app".into(),
            },
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("task");
    store.save(&state).expect("save");

    let result = dispatch::run_with_host_base(
        TaskAddress::Number(1),
        false,
        Some(dir.clone()),
        HostKind::Herdr,
        Some("release"),
        &mut FakeHost::default(),
    )
    .expect("dispatch");
    assert_eq!(result.record.base.as_deref(), Some("release"));
    let loaded = store.load().expect("reload");
    let task = &loaded.tasks()[0];
    assert_eq!(task.base, None, "one-off override must not edit the task");
    assert_eq!(
        task.dispatch
            .as_ref()
            .and_then(|record| record.base.as_deref()),
        Some("release")
    );
    fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn clean_cli_help_and_success_report_each_removed_resource() {
    let help = run_with(
        ["tsk", "clean", "--help"],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(help.code, 0, "{}", help.stderr);
    assert!(help
        .stdout
        .contains("usage: tsk clean <task> [--merge] [--json]"));
    for code in [
        "unknown-task",
        "not-dispatched",
        "already-cleaned",
        "dirty-worktree",
        "host-failed",
        "store-error",
        "gh-unavailable",
        "no-pr",
        "pr-not-open",
        "pr-base-mismatch",
        "merge-failed",
        "merge-config",
    ] {
        assert!(help.stdout.contains(code), "missing {code}");
    }

    let dir = std::env::temp_dir().join(format!(
        "tsk-cli-clean-success-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).expect("mkdir");
    fs::write(
        dir.join("config.toml"),
        "[agent.implementer]\ncommand = [\"runner\", \"{prompt}\"]\n",
    )
    .expect("profiles");
    let store = TaskStore::new(&dir);
    let mut state = DomainState::new();
    state
        .create_assigned(
            "assigned",
            None,
            TaskScope::Project {
                path: "/repos/app".into(),
            },
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("task");
    let mut launch = FakeHost::default();
    store.save(&state).expect("save");
    dispatch::run_with_host(
        TaskAddress::Number(1),
        false,
        Some(dir.clone()),
        HostKind::Herdr,
        &mut launch,
    )
    .expect("dispatch");

    let mut host = FakeHost {
        inspection: Some(CleanupInspection {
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
    let result = clean::run_with_host(
        TaskAddress::Number(1),
        Some(dir.clone()),
        HostKind::Herdr,
        &mut host,
    )
    .expect("clean");
    assert_eq!(result.worktree, WorktreeCleanup::Removed);
    assert_eq!(host.removed, 1);
    assert!(
        store.load().unwrap().tasks()[0]
            .dispatch
            .as_ref()
            .unwrap()
            .cleaned
    );
    fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn clean_cli_refusals_print_stable_codes() {
    let dir = std::env::temp_dir().join(format!(
        "tsk-cli-clean-refusal-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).expect("mkdir");
    let store = TaskStore::new(&dir);
    let mut state = DomainState::new();
    state
        .create(
            "plain",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("task");
    store.save(&state).expect("save");
    let output = run_with(
        ["tsk", "clean", "T1", "--state-dir", dir.to_str().unwrap()],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(output.code, 1);
    assert_eq!(
        output.stderr,
        "tsk clean: not-dispatched: task has no dispatch to clean\n"
    );
    fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn dispatch_refusals_print_stable_codes_and_persist_nothing() {
    let dir = std::env::temp_dir().join(format!(
        "tsk-cli-dispatch-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).expect("mkdir");
    let store = TaskStore::new(&dir);
    let mut state = DomainState::new();
    state
        .create(
            "unassigned",
            None,
            TaskScope::Project {
                path: "/repos/app".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("task");
    store.save(&state).expect("save");
    let before = fs::read(dir.join("tsk.json")).expect("state bytes");

    let output = run_with(
        [
            "tsk",
            "dispatch",
            "T1",
            "--state-dir",
            dir.to_str().expect("utf-8 path"),
        ],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(output.code, 1);
    assert_eq!(
        output.stderr,
        "tsk dispatch: no-assignee: no agent assigned, use tsk edit T<n> --assignee <name>\n"
    );
    assert_eq!(fs::read(dir.join("tsk.json")).expect("after"), before);

    let unknown = run_with(
        [
            "tsk",
            "dispatch",
            "T9",
            "--state-dir",
            dir.to_str().expect("utf-8 path"),
        ],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(unknown.code, 1);
    assert!(unknown.stderr.starts_with("tsk dispatch: unknown-task:"));
    fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn show_prompt_prints_the_layered_launch_for_any_status_and_writes_nothing() {
    let dir = std::env::temp_dir().join(format!(
        "tsk-cli-dispatch-show-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).expect("mkdir");
    // A clone whose origin has main, release, and a leftover branch of the first dispatch name.
    let repos = dir.with_extension("repos");
    let (origin, clone) = (repos.join("origin"), repos.join("app"));
    fs::create_dir_all(&origin).expect("origin");
    let git = |path: &Path, args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(path)
            .args(args)
            .output()
            .expect("git");
        assert!(output.status.success(), "git {args:?}: {output:?}");
    };
    git(&origin, &["init", "-q", "-b", "main"]);
    git(
        &origin,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    );
    git(&origin, &["branch", "release"]);
    git(&origin, &["branch", "tsk/t1-ship-it"]);
    git(
        &repos,
        &["clone", "-q", origin.to_str().expect("utf-8"), "app"],
    );
    let project = clone.to_str().expect("utf-8 path");
    fs::write(
        dir.join("config.toml"),
        format!(
            "[project.'{project}']\nreview_on = \"coordinator\"\nprompt_append = \"Run the full gate.\"\n\
             [agent.implementer]\ncommand = [\"runner\", \"--flag\"]\nprompt_append = \"Say hi to {{on}}.\"\n\
             [agent.implementer.env]\nAPI_TOKEN = \"sk-secret-value\"\n"
        ),
    )
    .expect("config");
    let store = TaskStore::new(&dir);
    let mut state = DomainState::new();
    let id = state
        .create_assigned(
            "Ship it",
            None,
            TaskScope::Project {
                path: project.into(),
            },
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("task");
    state.set_status(id, HumanStatus::Done).expect("done");
    store.save(&state).expect("save");
    let before = fs::read(dir.join("tsk.json")).expect("state bytes");
    let entries = || {
        let mut names = fs::read_dir(&dir)
            .expect("state dir")
            .map(|entry| entry.expect("entry").file_name())
            .collect::<Vec<_>>();
        names.sort();
        names
    };
    let listed = entries();

    let output = run_with(
        [
            "tsk",
            "dispatch",
            "T1",
            "--show-prompt",
            "--state-dir",
            dir.to_str().expect("utf-8 path"),
        ],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(output.code, 0, "{}", output.stderr);
    let stdout = &output.stdout;
    let default_worktree = dir.join("worktrees").join("app").join("tsk-t1-ship-it-2");
    assert!(
        stdout.starts_with(&format!(
            "T1 for @implementer, nothing launched\ncommand: runner --flag\n\
             env: API_TOKEN, TSK_AGENT (values not shown)\n\
             worktree: {} (default; set [dispatch] or [project] worktrees in config.toml)\n\
             not dispatched yet: worktree and branch are what a dispatch would pick\n\
             prompt:\nYou were dispatched to T1 (Ship it) in worktree ",
            default_worktree.display()
        )),
        "{stdout}"
    );
    // The default base, and the next free branch name: origin already has the first one.
    // The worktree goes under the state dir's `worktrees/<repo>`.
    assert!(
        stdout.contains(&format!(
            "in worktree {} on branch tsk/t1-ship-it-2, based on main. tsk sets",
            default_worktree.display()
        )),
        "{stdout}"
    );
    assert!(
        stdout.contains("`tsk status 1 review --on coordinator --done"),
        "{stdout}"
    );
    assert!(
        stdout.ends_with("before you retry.\n\nRun the full gate.\n\nSay hi to coordinator.\n"),
        "{stdout}"
    );
    assert!(!stdout.contains("sk-secret-value"), "{stdout}");
    assert_eq!(fs::read(dir.join("tsk.json")).expect("after"), before);
    assert_eq!(entries(), listed, "nothing new in the state dir");

    // `--base` resolves like a dispatch: a remote branch reads by its short name.
    let based = run_with(
        [
            "tsk",
            "dispatch",
            "T1",
            "--show-prompt",
            "--base",
            "origin/release",
            "--state-dir",
            dir.to_str().expect("utf-8 path"),
        ],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(based.code, 0, "{}", based.stderr);
    assert!(
        based
            .stdout
            .contains("on branch tsk/t1-ship-it-2, based on release. tsk sets"),
        "{}",
        based.stdout
    );
    assert!(
        based
            .stdout
            .contains("pull request into release, unless the lines after this list say otherwise. Never merge it."),
        "{}",
        based.stdout
    );
    let unknown = run_with(
        [
            "tsk",
            "dispatch",
            "T1",
            "--show-prompt",
            "--base",
            "nope",
            "--state-dir",
            dir.to_str().expect("utf-8 path"),
        ],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(unknown.code, 1);
    assert!(
        unknown.stderr.starts_with("tsk dispatch: unknown-base:"),
        "{}",
        unknown.stderr
    );
    assert!(
        !clone.join(".git/FETCH_HEAD").exists(),
        "a preview never fetches"
    );
    assert_eq!(fs::read(dir.join("tsk.json")).expect("after"), before);

    let again = run_with(
        ["tsk", "dispatch", "T1", "--show-prompt", "--again"],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(again.code, 2);
    assert!(again
        .stderr
        .contains("--show-prompt and --again cannot be combined"));

    // `[dispatch] worktrees` moves the root; one inside the project refuses as a config error.
    let config = fs::read_to_string(dir.join("config.toml")).expect("config");
    let preview = |worktrees: &Path| {
        fs::write(
            dir.join("config.toml"),
            format!(
                "[dispatch]\nworktrees = '{}'\n{config}",
                worktrees.display()
            ),
        )
        .expect("config");
        run_with(
            [
                "tsk",
                "dispatch",
                "T1",
                "--show-prompt",
                "--state-dir",
                dir.to_str().expect("utf-8 path"),
            ],
            Cursor::new(Vec::<u8>::new()),
            true,
        )
    };
    let elsewhere = repos.join("elsewhere");
    let moved = preview(&elsewhere);
    assert_eq!(moved.code, 0, "{}", moved.stderr);
    let moved_worktree = elsewhere.join("app").join("tsk-t1-ship-it-2");
    assert!(
        moved.stdout.contains(&format!(
            "worktree: {} (from [dispatch] worktrees)\n",
            moved_worktree.display()
        )) && moved.stdout.contains(&format!(
            "in worktree {} on branch",
            moved_worktree.display()
        )),
        "{}",
        moved.stdout
    );
    assert!(!elsewhere.exists(), "a preview creates no folder");
    let inside = preview(&clone.join("worktrees"));
    assert_eq!(inside.code, 1, "{}", inside.stdout);
    assert!(
        inside.stderr.starts_with("tsk dispatch: agent-config:")
            && inside.stderr.contains(&format!(
                "puts checkouts at {}, inside the project {}",
                clone.join("worktrees").join("app").display(),
                clone.display()
            ))
            && inside.stderr.contains("such as app-worktrees"),
        "{}",
        inside.stderr
    );

    // A cleaned dispatch previews the worktree from the current `[dispatch] worktrees` root.
    let mut state = store.load().expect("reload");
    state
        .record_dispatch(
            id,
            tsk_tui::domain::Dispatch {
                argv: vec!["runner".into()],
                worktree: "/old/removed/tsk-t1-kept".into(),
                branch: "tsk/t1-kept".into(),
                base: Some("origin/release".into()),
                base_ref: Some("refs/remotes/origin/release".into()),
                base_commit: None,
                base_remote: Some("origin".into()),
                host: tsk_tui::domain::AgentHost::Herdr,
                session: "w1".into(),
                at: std::time::SystemTime::now(),
                cleaned: false,
                env: None,
                operation_id: None,
            },
        )
        .expect("record dispatch");
    state
        .record_dispatch_cleaned(id, tsk_tui::domain::CleanupOutcome::Removed)
        .expect("mark cleaned");
    store.save(&state).expect("save cleaned");
    let cleaned_preview = preview(&elsewhere);
    assert_eq!(cleaned_preview.code, 0, "{}", cleaned_preview.stderr);
    let cleaned_worktree = elsewhere.join("app").join("tsk-t1-kept");
    assert!(
        cleaned_preview.stdout.contains(&format!(
            "worktree: {} (from [dispatch] worktrees)\n\
             previous dispatch was cleaned: --again recreates the worktree here on the recorded branch\n",
            cleaned_worktree.display()
        )) && cleaned_preview.stdout.contains(&format!(
            "in worktree {} on branch tsk/t1-kept, based on release. tsk sets",
            cleaned_worktree.display()
        )) && !cleaned_preview.stdout.contains("/old/removed/tsk-t1-kept"),
        "{}",
        cleaned_preview.stdout
    );
    fs::remove_dir_all(dir).expect("cleanup");
    fs::remove_dir_all(repos).expect("cleanup repos");
}

#[test]
fn project_worktrees_and_prompt_layers_flow_through_cli_and_keep_assign_working() {
    let dir = std::env::temp_dir().join(format!(
        "tsk-cli-project-wt-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).expect("mkdir");
    let repos = dir.with_extension("repos");
    let (origin, clone, other) = (repos.join("origin"), repos.join("app"), repos.join("other"));
    let (global_wt, project_wt) = (repos.join("global-wt"), repos.join("project-wt"));
    fs::create_dir_all(&origin).expect("origin");
    let git = |path: &Path, args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(path)
            .args(args)
            .output()
            .expect("git");
        assert!(output.status.success(), "git {args:?}: {output:?}");
    };
    git(&origin, &["init", "-q", "-b", "main"]);
    git(
        &origin,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    );
    git(
        &repos,
        &["clone", "-q", origin.to_str().expect("utf-8"), "app"],
    );
    git(
        &repos,
        &["clone", "-q", origin.to_str().expect("utf-8"), "other"],
    );
    let project = clone.to_str().expect("utf-8 path");
    let other_project = other.to_str().expect("utf-8 path");
    fs::write(
        dir.join("config.toml"),
        format!(
            "[dispatch]\nworktrees = '{}'\nprompt_append = \"Global append.\"\n\
             [project.'{project}']\nworktrees = '{}'\nprompt = \"Project base for T{{number}}.\"\n\
             [agent.implementer]\ncommand = [\"runner\"]\n",
            global_wt.display(),
            project_wt.display()
        ),
    )
    .expect("config");

    let store = TaskStore::new(&dir);
    let mut state = DomainState::new();
    let app_task = state
        .create_assigned(
            "Ship it",
            None,
            TaskScope::Project {
                path: project.into(),
            },
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("app task");
    state
        .create_assigned(
            "Other task",
            None,
            TaskScope::Project {
                path: other_project.into(),
            },
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("other task");
    store.save(&state).expect("save");

    // Branch collision check uses `[project] worktrees`, not `[dispatch] worktrees`.
    let colliding = project_wt.join("app").join("tsk-t1-ship-it");
    fs::create_dir_all(&colliding).expect("colliding dir");
    let mut real_host = tsk_tui::dispatch::SystemDispatchHost::in_state_dir(&dir);
    assert!(real_host
        .branch_taken(&clone, "tsk/t1-ship-it")
        .expect("check"));
    assert!(!real_host
        .branch_taken(&other, "tsk/t1-ship-it")
        .expect("other check"));

    let show = |task: &str| {
        run_with(
            [
                "tsk",
                "dispatch",
                task,
                "--show-prompt",
                "--state-dir",
                dir.to_str().expect("utf-8 path"),
            ],
            Cursor::new(Vec::<u8>::new()),
            true,
        )
    };
    let app_out = show("T1");
    assert_eq!(app_out.code, 0, "{}", app_out.stderr);
    let expected_app_wt = project_wt.join("app").join("tsk-t1-ship-it-2");
    assert!(
        app_out.stdout.contains(&format!(
            "worktree: {} (from [project] worktrees)\n",
            expected_app_wt.display()
        )) && app_out
            .stdout
            .ends_with("prompt:\nProject base for T1.\n\nGlobal append.\n"),
        "{}",
        app_out.stdout
    );

    let other_out = show("T2");
    assert_eq!(other_out.code, 0, "{}", other_out.stderr);
    let expected_other_wt = global_wt.join("other").join("tsk-t2-other-task");
    assert!(
        other_out.stdout.contains(&format!(
            "worktree: {} (from [dispatch] worktrees)\n",
            expected_other_wt.display()
        )) && other_out.stdout.ends_with("\n\nGlobal append.\n"),
        "{}",
        other_out.stdout
    );

    // Cleaned dispatch also predicts from `[project] worktrees`.
    let mut state = store.load().expect("reload");
    state
        .record_dispatch(
            app_task,
            tsk_tui::domain::Dispatch {
                argv: vec!["runner".into()],
                worktree: "/old/removed/tsk-t1-kept".into(),
                branch: "tsk/t1-kept".into(),
                base: Some("origin/main".into()),
                base_ref: Some("refs/remotes/origin/main".into()),
                base_commit: None,
                base_remote: Some("origin".into()),
                host: tsk_tui::domain::AgentHost::Herdr,
                session: "w1".into(),
                at: std::time::SystemTime::now(),
                cleaned: false,
                env: None,
                operation_id: None,
            },
        )
        .expect("record");
    state
        .record_dispatch_cleaned(app_task, tsk_tui::domain::CleanupOutcome::Removed)
        .expect("cleaned");
    store.save(&state).expect("save cleaned");
    let cleaned_out = show("T1");
    assert_eq!(cleaned_out.code, 0, "{}", cleaned_out.stderr);
    let cleaned_wt = project_wt.join("app").join("tsk-t1-kept");
    assert!(
        cleaned_out.stdout.contains(&format!(
            "worktree: {} (from [project] worktrees)\n\
             previous dispatch was cleaned: --again recreates the worktree here on the recorded branch\n",
            cleaned_wt.display()
        )),
        "{}",
        cleaned_out.stdout
    );

    // Broken `[project] worktrees` keeps `tsk add --assignee` and `tsk edit --assignee` working,
    // while `--show-prompt` refuses with `agent-config`.
    fs::write(
        dir.join("config.toml"),
        format!(
            "[project.'{project}']\nworktrees = 'relative'\n\
             [agent.implementer]\ncommand = [\"runner\"]\n"
        ),
    )
    .expect("bad config");
    let added = run_with(
        [
            "tsk",
            "add",
            "--desk",
            "-t",
            "Assign still works",
            "--assignee",
            "implementer",
            "--state-dir",
            dir.to_str().expect("utf-8 path"),
        ],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(added.code, 0, "{}", added.stderr);
    let edited = run_with(
        [
            "tsk",
            "edit",
            "T1",
            "--assignee",
            "implementer",
            "--state-dir",
            dir.to_str().expect("utf-8 path"),
        ],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(edited.code, 0, "{}", edited.stderr);
    let bad_show = show("T1");
    assert_eq!(bad_show.code, 1, "{}", bad_show.stdout);
    assert!(
        bad_show.stderr.starts_with("tsk dispatch: agent-config:")
            && bad_show.stderr.contains("config.toml: project ")
            && bad_show.stderr.contains("worktrees \"relative\""),
        "{}",
        bad_show.stderr
    );
    let bad_dispatch = dispatch::run_with_host(
        TaskAddress::Number(2),
        false,
        Some(dir.clone()),
        HostKind::Herdr,
        &mut real_host,
    )
    .expect_err("dispatch refuses bad project worktrees");
    assert_eq!(bad_dispatch.code(), "agent-config");
    assert!(
        bad_dispatch.to_string().contains("config.toml: project "),
        "{bad_dispatch}"
    );

    fs::remove_dir_all(dir).expect("cleanup");
    fs::remove_dir_all(repos).expect("cleanup repos");
}

/// The Windows launcher hands a hostile prompt and the profile's env to a real program
/// (`tsk.exe`, which stores the prompt as a task's notes) through Windows PowerShell 5.1
/// exactly: quotes, `$`, `%`, cmd metacharacters, a newline, backslashes, non-ASCII.
#[cfg(windows)]
#[test]
fn windows_launcher_delivers_argv_and_env_verbatim_through_powershell() {
    use tsk_tui::agents::{AgentProfile, RenderContext};

    let dir = std::env::temp_dir().join(format!(
        "tsk-cli-launcher-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let state = dir.join("state dir");
    fs::create_dir_all(&state).expect("mkdir");
    let prompt = "say \"hi there\" and 'single' \\\"pre-escaped\\\"\nnew line $HOME %PATH% \
                  ^ & | < > `tick` C:\\path with space\\ caf\u{e9} \u{6771}\u{4eac} end\\";
    let profile = AgentProfile {
        command: vec![
            env!("CARGO_BIN_EXE_tsk").into(),
            "add".into(),
            "--desk".into(),
            "-t".into(),
            "{title}".into(),
            "-n".into(),
        ],
        prompt: Some(prompt.into()),
        prompt_append: None,
        env: [(
            "TSK_STATE_DIR".to_string(),
            state.to_string_lossy().into_owned(),
        )]
        .into(),
    };
    let rendered = profile.render(
        &RenderContext {
            number: 1,
            title: "a \"quoted\" title\\",
            notes: "",
            steps: "",
            worktree: "C:\\w",
            branch: "tsk/t1",
            base: "main",
            artifacts: "",
        },
        None,
        None,
        tsk_tui::agents::RepositoryRemote::Present,
    );
    let launcher = dir.join("launcher.ps1");
    fs::write(&launcher, rendered.powershell_script()).expect("launcher");

    let output = std::process::Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&launcher)
        .output()
        .expect("powershell");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!launcher.exists(), "the launcher deletes itself");

    let tasks = TaskStore::new(&state).load().expect("store");
    let task = &tasks.tasks()[0];
    assert_eq!(task.title, "a \"quoted\" title\\");
    assert_eq!(task.notes.as_deref(), Some(prompt));
    fs::remove_dir_all(dir).expect("cleanup");
}

/// Run a rendered profile's Windows launcher with `bin` first on PATH, as the pane would.
#[cfg(windows)]
fn run_windows_launcher(
    dir: &Path,
    bin: &Path,
    profile: &tsk_tui::agents::AgentProfile,
    title: &str,
) -> std::process::Output {
    let rendered = profile.render(
        &tsk_tui::agents::RenderContext {
            number: 1,
            title,
            notes: "",
            steps: "",
            worktree: "C:\\w",
            branch: "tsk/t1",
            base: "main",
            artifacts: "",
        },
        None,
        None,
        tsk_tui::agents::RepositoryRemote::Present,
    );
    let launcher = dir.join(format!(
        "launcher-{}.ps1",
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&launcher, rendered.powershell_script()).expect("launcher");
    let path = std::env::join_paths(std::iter::once(bin.to_path_buf()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .expect("PATH");
    let output = std::process::Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&launcher)
        .env("PATH", path)
        .output()
        .expect("powershell");
    assert!(!launcher.exists(), "the launcher deletes itself");
    output
}

/// npm installs an agent as `agent.ps1` and `agent.cmd` shims that forward their arguments to a
/// native program. The launcher picks the PowerShell shim, and a hostile multiline prompt, an
/// empty argument, and trailing backslashes reach the native program (`tsk.exe`) intact.
#[cfg(windows)]
#[test]
fn windows_launcher_hands_arguments_through_an_npm_powershell_shim_intact() {
    use tsk_tui::agents::AgentProfile;

    let dir = std::env::temp_dir().join(format!(
        "tsk-cli-shim-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let (bin, state) = (dir.join("bin"), dir.join("state"));
    fs::create_dir_all(&bin).expect("bin");
    fs::create_dir_all(&state).expect("state");
    let ran_batch = dir.join("ran-batch.txt");
    fs::write(
        bin.join("agent.ps1"),
        format!(
            "#!/usr/bin/env pwsh\r\n& \"{}\" $args\r\nexit $LASTEXITCODE\r\n",
            env!("CARGO_BIN_EXE_tsk")
        ),
    )
    .expect("ps1 shim");
    fs::write(
        bin.join("agent.cmd"),
        format!("@echo off\r\necho ran > \"{}\"\r\n", ran_batch.display()),
    )
    .expect("cmd shim");
    let env = [(
        "TSK_STATE_DIR".to_string(),
        state.to_string_lossy().into_owned(),
    )];
    let prompt = "say \"hi there\" & echo x | y\nnext line $HOME %PATH% `t` end\\";

    // The prompt as notes, after a title with a trailing backslash and a space.
    let notes = AgentProfile {
        command: ["agent", "add", "--desk", "-t", "{title}", "-n"]
            .map(String::from)
            .to_vec(),
        prompt: Some(prompt.into()),
        prompt_append: None,
        env: env.clone().into(),
    };
    let output = run_windows_launcher(&dir, &bin, &notes, "first title\\");
    assert!(output.status.success(), "{output:?}");
    // An empty argument: dropped, `-n` would take `-t` and the add would fail.
    let empty = AgentProfile {
        command: ["agent", "add", "--desk", "-n", "", "-t"]
            .map(String::from)
            .to_vec(),
        prompt: Some("second".into()),
        prompt_append: None,
        env: env.into(),
    };
    let output = run_windows_launcher(&dir, &bin, &empty, "unused");
    assert!(output.status.success(), "{output:?}");

    let tasks = TaskStore::new(&state).load().expect("store");
    let tasks = tasks.tasks();
    assert_eq!(tasks[0].title, "first title\\");
    assert_eq!(tasks[0].notes.as_deref(), Some(prompt));
    assert_eq!(tasks[1].title, "second");
    assert!(!ran_batch.exists(), "the .cmd shim never runs");
    fs::remove_dir_all(dir).expect("cleanup");
}

/// A profile that resolves only to a batch file would hand task text to cmd.exe, where a quote
/// in a title ends quoting and `&` runs a command. The launcher refuses and starts nothing.
#[cfg(windows)]
#[test]
fn windows_launcher_refuses_a_batch_only_program_before_cmd_sees_task_text() {
    use tsk_tui::agents::AgentProfile;

    let dir = std::env::temp_dir().join(format!(
        "tsk-cli-batch-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).expect("bin");
    let (ran, injected) = (dir.join("ran.txt"), dir.join("injected.txt"));
    fs::write(
        bin.join("batchonly.cmd"),
        format!("@echo off\r\necho ran > \"{}\"\r\n", ran.display()),
    )
    .expect("cmd");
    let profile = AgentProfile {
        command: vec!["batchonly".into()],
        prompt: Some("{title}".into()),
        prompt_append: None,
        env: Default::default(),
    };
    let title = format!("x\" & echo pwned > \"{}\" & rem \"", injected.display());

    let output = run_windows_launcher(&dir, &bin, &profile, &title);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("tsk: not starting batchonly: it resolves only to the batch file"),
        "{stderr}"
    );
    assert!(!ran.exists(), "the batch file never starts");
    assert!(!injected.exists(), "task text never reaches cmd.exe");
    fs::remove_dir_all(dir).expect("cleanup");
}

/// Where Windows cleanup's in-use check moves a checkout for a moment.
fn checked_aside(worktree: &Path) -> PathBuf {
    let mut aside = worktree.as_os_str().to_owned();
    aside.push(".tsk-cleanup-check");
    PathBuf::from(aside)
}

/// A cleanup interrupted between the check's two renames leaves the checkout aside. The next
/// cleanup must put it back before it reads the worktree as missing and records it cleaned.
#[test]
fn cleanup_restores_a_checkout_left_aside_and_still_refuses_its_uncommitted_work() {
    let repo = CleanupRepo::new();
    fs::write(repo.worktree.join("work.txt"), "uncommitted").unwrap();
    fs::rename(&repo.worktree, checked_aside(&repo.worktree)).unwrap();
    let (mut state, id) = repo.state("base", None);

    let refused = tsk_tui::dispatch::clean_with_host(
        &mut state,
        id,
        HostKind::Standalone,
        &mut system_host(),
    )
    .expect_err("dirty work is never cleaned");
    assert_eq!(refused, tsk_tui::dispatch::CleanupError::DirtyWorktree);
    assert_eq!(
        fs::read_to_string(repo.worktree.join("work.txt")).unwrap(),
        "uncommitted"
    );
    assert!(!checked_aside(&repo.worktree).exists());
    let record = state.get(id).unwrap().dispatch.as_ref().unwrap();
    assert!(!record.cleaned, "the dispatch stays live");
    fs::remove_dir_all(&repo.root).unwrap();
}

#[test]
fn cleanup_restores_a_clean_checkout_left_aside_and_keeps_its_unmerged_branch() {
    let repo = CleanupRepo::new();
    repo.commit_in_worktree("unmerged work");
    fs::rename(&repo.worktree, checked_aside(&repo.worktree)).unwrap();

    let result = repo.clean("base", None);
    assert_eq!(
        result.worktree,
        WorktreeCleanup::Removed,
        "removed, not missing"
    );
    assert_eq!(
        result.branch_reason,
        Some(tsk_tui::dispatch::BranchRetentionReason::NotMerged)
    );
    assert!(!repo.worktree.exists() && !checked_aside(&repo.worktree).exists());
    assert_eq!(
        repo.git(&["branch", "--list", "tsk/t1-clean"]),
        "tsk/t1-clean"
    );
    fs::remove_dir_all(&repo.root).unwrap();
}

/// The removal mark of the dispatch `CleanupRepo` records (workspace `w1`).
fn removal_mark(repo: &CleanupRepo) -> PathBuf {
    repo.root
        .join("state")
        .join("cleanups")
        .join("dispatch-w1.removing")
}

/// A Windows removal git never finished (a board quit ended tsk, or git stopped midway) left
/// committed files deleted in a still-registered worktree. The next cleanup reports a partial
/// removal, never "uncommitted changes", and its non-destructive advice converges.
#[test]
fn an_unfinished_removal_reads_as_partly_removed_not_as_uncommitted_work() {
    use tsk_tui::dispatch::{CleanupError, DispatchHost};

    let repo = CleanupRepo::new();
    repo.commit_files(&[("tracked.txt", "x")]);
    let (mut state, id) = repo.state("base", None);
    let mut host = system_host_in(repo.root.join("state"));

    // Without a started removal, a deleted tracked file is uncommitted work.
    fs::remove_file(repo.worktree.join("tracked.txt")).unwrap();
    assert_eq!(
        tsk_tui::dispatch::clean_with_host(&mut state, id, HostKind::Standalone, &mut host),
        Err(CleanupError::DirtyWorktree)
    );

    host.mark_removal("w1", true);
    let refused =
        tsk_tui::dispatch::clean_with_host(&mut state, id, HostKind::Standalone, &mut host)
            .expect_err("partly removed");
    assert_eq!(refused.code(), "partly-removed");
    assert!(
        refused.to_string().contains("restore . and clean again"),
        "{refused}"
    );
    assert!(!state.get(id).unwrap().dispatch.as_ref().unwrap().cleaned);

    // Restoring as told lets the next cleanup run normally and converge.
    repo.in_worktree(&["restore", "."]);
    let result =
        tsk_tui::dispatch::clean_with_host(&mut state, id, HostKind::Standalone, &mut host)
            .expect("cleaned");
    assert_eq!(result.worktree, WorktreeCleanup::Removed);
    assert!(state.get(id).unwrap().dispatch.as_ref().unwrap().cleaned);
    assert!(!removal_mark(&repo).exists());
    fs::remove_dir_all(&repo.root).unwrap();
}

/// With a started removal marked, any change git's removal cannot make (it deletes files
/// and never touches the index) is uncommitted work: refused as dirty, nothing deleted, the
/// dispatch live, and the mark cleared so it never vouches for later changes.
#[test]
fn a_marked_removal_never_reads_real_work_as_partly_removed() {
    use tsk_tui::dispatch::{CleanupError, DispatchHost};

    type Change = fn(&CleanupRepo);
    /// Each file afterwards: its content, or `None` when it is gone.
    type After = &'static [(&'static str, Option<&'static str>)];
    let cases: [(&str, Change, After); 4] = [
        (
            "modified",
            |repo| fs::write(repo.worktree.join("a.txt"), "edited").unwrap(),
            &[("a.txt", Some("edited")), ("b.txt", Some("b"))],
        ),
        (
            "untracked",
            |repo| fs::write(repo.worktree.join("new.txt"), "new").unwrap(),
            &[("new.txt", Some("new")), ("a.txt", Some("a"))],
        ),
        (
            "staged deletion",
            |repo| repo.in_worktree(&["rm", "-q", "a.txt"]),
            &[("a.txt", None), ("b.txt", Some("b"))],
        ),
        (
            "deletion and edit",
            |repo| {
                fs::remove_file(repo.worktree.join("a.txt")).unwrap();
                fs::write(repo.worktree.join("b.txt"), "edited").unwrap();
            },
            &[("a.txt", None), ("b.txt", Some("edited"))],
        ),
    ];
    for (label, change, after) in cases {
        let repo = CleanupRepo::new();
        repo.commit_files(&[("a.txt", "a"), ("b.txt", "b")]);
        let (mut state, id) = repo.state("base", None);
        let mut host = system_host_in(repo.root.join("state"));
        host.mark_removal("w1", true);
        change(&repo);

        assert_eq!(
            tsk_tui::dispatch::clean_with_host(&mut state, id, HostKind::Standalone, &mut host),
            Err(CleanupError::DirtyWorktree),
            "{label}"
        );
        for (file, content) in after {
            let found = fs::read_to_string(repo.worktree.join(file)).ok();
            assert_eq!(found.as_deref(), *content, "{label}: {file}");
        }
        assert!(
            !state.get(id).unwrap().dispatch.as_ref().unwrap().cleaned,
            "{label}"
        );
        assert!(!removal_mark(&repo).exists(), "{label}: mark cleared");
        fs::remove_dir_all(&repo.root).unwrap();
    }
}

/// A mark left by a run that ended before git started (an older build, or a crash) proves
/// nothing: a deletion made afterwards is the user's work.
#[test]
fn a_stale_removal_mark_never_vouches_for_a_later_deletion() {
    use tsk_tui::dispatch::CleanupError;

    let repo = CleanupRepo::new();
    repo.commit_files(&[("tracked.txt", "x")]);
    let (mut state, id) = repo.state("base", None);
    fs::create_dir_all(removal_mark(&repo).parent().unwrap()).unwrap();
    fs::write(removal_mark(&repo), "").unwrap();
    fs::remove_file(repo.worktree.join("tracked.txt")).unwrap();

    let mut host = system_host_in(repo.root.join("state"));
    assert_eq!(
        tsk_tui::dispatch::clean_with_host(&mut state, id, HostKind::Standalone, &mut host),
        Err(CleanupError::DirtyWorktree)
    );
    assert!(!state.get(id).unwrap().dispatch.as_ref().unwrap().cleaned);
    assert!(!removal_mark(&repo).exists(), "the stale mark is cleared");
    fs::remove_dir_all(&repo.root).unwrap();
}

/// The real host behind a Windows cleanup whose agent writes one more file as its workspace
/// closes, after the inspection found the worktree clean.
struct AgentWritesOnClose {
    inner: tsk_tui::dispatch::SystemDispatchHost,
    worktree: PathBuf,
}

impl DispatchHost for AgentWritesOnClose {
    fn is_git_repo(&mut self, project: &Path) -> Result<bool, String> {
        self.inner.is_git_repo(project)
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
    fn root_pane(
        &mut self,
        workspace_id: &str,
    ) -> Result<String, tsk_tui::dispatch::RootPaneError> {
        self.inner.root_pane(workspace_id)
    }
    fn run_in_pane(&mut self, pane_id: &str, command: &str) -> Result<(), String> {
        self.inner.run_in_pane(pane_id, command)
    }
    fn platform(&self) -> tsk_tui::dispatch::HostPlatform {
        tsk_tui::dispatch::HostPlatform::Windows
    }
    fn inspect_cleanup(
        &mut self,
        project: &Path,
        dispatch: &tsk_tui::domain::Dispatch,
        _: HostKind,
    ) -> Result<CleanupInspection, String> {
        let inspection = self
            .inner
            .inspect_cleanup(project, dispatch, HostKind::Standalone)?;
        Ok(CleanupInspection {
            workspace_exists: true,
            ..inspection
        })
    }
    fn close_workspace(&mut self, _: &str) -> Result<(), String> {
        fs::write(self.worktree.join("agent-notes.txt"), "written on exit").unwrap();
        Ok(())
    }
    fn worktree_dirty(&mut self, worktree: &Path) -> Result<bool, String> {
        self.inner.worktree_dirty(worktree)
    }
    fn remove_git_worktree(&mut self, project: &Path, worktree: &Path) -> Result<(), String> {
        self.inner.remove_git_worktree(project, worktree)
    }
    fn remove_marked_worktree(
        &mut self,
        project: &Path,
        worktree: &Path,
        workspace_id: &str,
    ) -> Result<(), String> {
        self.inner
            .remove_marked_worktree(project, worktree, workspace_id)
    }
    fn mark_removal(&mut self, workspace_id: &str, started: bool) {
        self.inner.mark_removal(workspace_id, started)
    }
    fn removal_state(
        &mut self,
        project: &Path,
        worktree: &Path,
    ) -> Result<tsk_tui::dispatch::RemovalState, String> {
        self.inner.removal_state(project, worktree)
    }
    fn interrupted_removal(
        &mut self,
        project: &Path,
        worktree: &Path,
        workspace_id: &str,
    ) -> Result<Option<tsk_tui::dispatch::RemovalState>, String> {
        self.inner
            .interrupted_removal(project, worktree, workspace_id)
    }
}

#[test]
fn work_written_after_the_inspection_is_refused_as_uncommitted_and_kept() {
    let repo = CleanupRepo::new();
    repo.commit_files(&[("tracked.txt", "x")]);
    let (mut state, id) = repo.state("base", None);
    let mut host = AgentWritesOnClose {
        inner: system_host_in(repo.root.join("state")),
        worktree: repo.worktree.clone(),
    };
    assert_eq!(
        tsk_tui::dispatch::clean_with_host(&mut state, id, HostKind::Herdr, &mut host),
        Err(tsk_tui::dispatch::CleanupError::DirtyWorktree)
    );
    assert_eq!(
        fs::read_to_string(repo.worktree.join("agent-notes.txt")).unwrap(),
        "written on exit"
    );
    assert_eq!(
        fs::read_to_string(repo.worktree.join("tracked.txt")).unwrap(),
        "x"
    );
    assert!(!state.get(id).unwrap().dispatch.as_ref().unwrap().cleaned);
    assert!(!removal_mark(&repo).exists());
    fs::remove_dir_all(&repo.root).unwrap();
}

struct CleanupRepo {
    root: PathBuf,
    project: PathBuf,
    worktree: PathBuf,
}

impl CleanupRepo {
    fn new() -> Self {
        tsk_tui::git_base::stretch_default_deadlines_for_tests();
        let root = std::env::temp_dir().join(format!(
            "tsk-cli-clean-git-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        static BUILT: OnceLock<Fixture> = OnceLock::new();
        BUILT
            .get_or_init(|| Fixture::build(Self::build))
            .write_to(&root);
        Self {
            project: root.join("repo"),
            worktree: root.join("worktree"),
            root,
        }
    }

    fn build(root: &Path, git: &FixtureGit) {
        let (project, worktree) = (root.join("repo"), root.join("worktree"));
        fs::create_dir_all(&project).unwrap();
        git.run(&project, &["init", "-q", "-b", "main"]);
        git.run(&project, &["commit", "-q", "--allow-empty", "-m", "init"]);
        git.run(&project, &["branch", "base"]);
        git.run(
            &project,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "tsk/t1-clean",
                worktree.to_str().unwrap(),
                "base",
            ],
        );
    }

    fn git(&self, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&self.project)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    fn state(&self, base: &str, remote: Option<&str>) -> (DomainState, uuid::Uuid) {
        let mut state = DomainState::new();
        let id = state
            .create(
                "cleanup",
                None,
                TaskScope::Project {
                    path: self.project.to_string_lossy().into(),
                },
                ProvenanceOrigin::Manual,
                None,
            )
            .unwrap();
        let store = TaskStore::new(self.root.join("state"));
        store.save(&state).unwrap();
        state = store.load().unwrap();
        state
            .record_dispatch(
                id,
                tsk_tui::domain::Dispatch {
                    argv: vec!["agent".into()],
                    worktree: self.worktree.to_string_lossy().into(),
                    branch: "tsk/t1-clean".into(),
                    base: Some(base.into()),
                    base_ref: Some(format!(
                        "refs/{}/{}",
                        if remote.is_some() { "remotes" } else { "heads" },
                        base
                    )),
                    base_commit: None,
                    base_remote: remote.map(str::to_string),
                    host: tsk_tui::domain::AgentHost::Herdr,
                    session: "w1".into(),
                    at: std::time::SystemTime::now(),
                    cleaned: false,
                    env: None,
                    operation_id: None,
                },
            )
            .unwrap();
        (state, id)
    }

    /// `origin/main` cached locally at the task's start, with `origin` unreachable.
    fn offline_remote_base(&self) {
        self.git(&[
            "remote",
            "add",
            "origin",
            self.root.join("missing.git").to_str().unwrap(),
        ]);
        self.git(&["update-ref", "refs/remotes/origin/main", "main"]);
    }

    fn commit_in_worktree(&self, message: &str) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&self.worktree)
            .args([
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                message,
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
    }

    fn in_worktree(&self, args: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&self.worktree)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
    }

    /// Commit `files` (name, content) on the task branch.
    fn commit_files(&self, files: &[(&str, &str)]) {
        for (name, content) in files {
            fs::write(self.worktree.join(name), content).unwrap();
            self.in_worktree(&["add", name]);
        }
        self.in_worktree(&[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-qm",
            "work",
        ]);
    }

    fn clean(&self, base: &str, remote: Option<&str>) -> tsk_tui::dispatch::CleanupResult {
        let (mut state, id) = self.state(base, remote);
        tsk_tui::dispatch::clean_with_host(&mut state, id, HostKind::Standalone, &mut system_host())
            .expect("clean worktree even when base vanished")
    }
}

impl Drop for CleanupRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn cleanup_removes_clean_worktree_when_local_base_vanished() {
    let repo = CleanupRepo::new();
    repo.git(&["branch", "-D", "base"]);
    let result = repo.clean("base", None);
    assert_eq!(result.worktree, WorktreeCleanup::Removed);
    assert_eq!(result.branch, tsk_tui::dispatch::BranchCleanup::Kept);
    assert!(!repo.worktree.exists());
    let output = tsk_tui::cli::presenter::cleaned(result, false);
    assert!(
        output.stdout.contains("base no longer available"),
        "{}",
        output.stdout
    );
    assert!(!output.stdout.contains("squash-merged?"));
}

#[test]
fn cleanup_removes_clean_worktree_when_fetch_prunes_base() {
    let repo = CleanupRepo::new();
    let remote = repo.root.join("remote.git");
    let status = std::process::Command::new("git")
        .args(["init", "--bare", "-q"])
        .arg(&remote)
        .status()
        .unwrap();
    assert!(status.success());
    repo.git(&["remote", "add", "origin", remote.to_str().unwrap()]);
    repo.git(&["push", "-q", "origin", "base"]);
    repo.git(&["config", "fetch.prune", "true"]);
    repo.git(&["push", "-q", "origin", ":base"]);
    // Keep a cached tracking ref until cleanup's fetch prunes it.
    repo.git(&["update-ref", "refs/remotes/origin/base", "base"]);
    let result = repo.clean("origin/base", Some("origin"));
    assert_eq!(result.branch, tsk_tui::dispatch::BranchCleanup::Kept);
    let output = tsk_tui::cli::presenter::cleaned(result, true);
    let value: serde_json::Value = serde_json::from_str(&output.stdout).unwrap();
    assert!(value["branch"]["reason"]
        .as_str()
        .unwrap()
        .contains("base no longer available"));
}

#[test]
fn cleanup_offline_keeps_the_branch_and_says_why_in_human_and_json() {
    for merged in [true, false] {
        let repo = CleanupRepo::new();
        repo.offline_remote_base();
        if !merged {
            repo.commit_in_worktree("unmerged");
        }
        let result = repo.clean("origin/main", Some("origin"));
        // Cached ancestry says merged, but the remote may have dropped the task commits since:
        // only the clean worktree goes.
        assert_eq!(result.worktree, WorktreeCleanup::Removed);
        assert!(!repo.worktree.exists());
        assert_eq!(result.branch, tsk_tui::dispatch::BranchCleanup::Kept);
        assert_eq!(
            result.branch_reason,
            Some(tsk_tui::dispatch::BranchRetentionReason::RemoteUnreachable)
        );
        assert!(!repo.git(&["branch", "--list", "tsk/t1-clean"]).is_empty());
        let human = tsk_tui::cli::presenter::cleaned(result.clone(), false);
        assert!(
            human
                .stdout
                .contains("(kept, could not reach origin to confirm the merge)"),
            "{}",
            human.stdout
        );
        assert!(
            human.stdout.contains("warning: fetch failed (offline"),
            "{}",
            human.stdout
        );
        let json = tsk_tui::cli::presenter::cleaned(result, true);
        let value: serde_json::Value = serde_json::from_str(&json.stdout).unwrap();
        assert_eq!(value["branch"]["outcome"], "kept");
        assert_eq!(
            value["branch"]["reason"],
            "could not reach origin to confirm the merge"
        );
        assert!(value["warning"]
            .as_str()
            .unwrap()
            .contains("merged status not confirmed"));
    }
}

#[test]
fn status_done_clean_keeps_the_branch_when_the_remote_is_unreachable() {
    let repo = CleanupRepo::new();
    repo.offline_remote_base();
    let (state, _) = repo.state("origin/main", Some("origin"));
    let dir = repo.root.join("state");
    TaskStore::new(dir.clone()).save(&state).unwrap();
    let output = run_outside_any_host([
        "tsk",
        "status",
        "T1",
        "done",
        "--clean",
        "--state-dir",
        dir.to_str().unwrap(),
    ]);
    assert_eq!(output.code, 0, "{}", output.stderr);
    assert!(
        output
            .stdout
            .contains("(kept, could not reach origin to confirm the merge)"),
        "{}",
        output.stdout
    );
    assert!(!repo.worktree.exists());
    assert!(!repo.git(&["branch", "--list", "tsk/t1-clean"]).is_empty());
}

#[test]
fn status_done_clean_on_an_already_cleaned_dispatch_succeeds_with_nothing_to_clean() {
    let repo = CleanupRepo::new();
    let (mut state, id) = repo.state("base", None);
    state
        .record_dispatch_cleaned(id, tsk_tui::domain::CleanupOutcome::Removed)
        .unwrap();
    let dir = repo.root.join("state");
    TaskStore::new(dir.clone()).save(&state).unwrap();
    let output = run_with(
        [
            "tsk",
            "status",
            "T1",
            "done",
            "--clean",
            "--state-dir",
            dir.to_str().unwrap(),
        ],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(output.code, 0, "{}", output.stderr);
    assert_eq!(output.stdout, "status T1 done cleanup\nnothing to clean\n");
    assert_eq!(output.stderr, "");
    // The explicit verb still refuses: there the user asked for cleanup specifically.
    let explicit = run_with(
        ["tsk", "clean", "T1", "--state-dir", dir.to_str().unwrap()],
        Cursor::new(Vec::<u8>::new()),
        true,
    );
    assert_eq!(explicit.code, 1);
    assert_eq!(
        explicit.stderr,
        "tsk clean: already-cleaned: dispatch is already cleaned\n"
    );
}

#[test]
fn status_done_clean_still_refuses_a_dirty_worktree_after_done_persists() {
    let repo = CleanupRepo::new();
    let (state, _) = repo.state("base", None);
    let dir = repo.root.join("state");
    TaskStore::new(dir.clone()).save(&state).unwrap();
    fs::write(repo.worktree.join("wip.txt"), "unsaved").unwrap();
    let output = run_outside_any_host([
        "tsk",
        "status",
        "T1",
        "done",
        "--clean",
        "--state-dir",
        dir.to_str().unwrap(),
    ]);
    assert_eq!(output.code, 1);
    assert!(
        output.stderr.starts_with("tsk status: dirty-worktree:"),
        "{}",
        output.stderr
    );
    assert!(repo.worktree.exists());
    let task = TaskStore::new(&dir).load().unwrap().tasks()[0].clone();
    assert_eq!(task.status, tsk_tui::domain::HumanStatus::Done);
}

#[test]
fn cleanup_inside_the_fetch_window_trusts_the_fresh_refs() {
    let repo = CleanupRepo::new();
    let remote = repo.root.join("remote.git");
    let status = std::process::Command::new("git")
        .args(["init", "--bare", "-q"])
        .arg(&remote)
        .status()
        .unwrap();
    assert!(status.success());
    repo.git(&["remote", "add", "origin", remote.to_str().unwrap()]);
    repo.git(&["push", "-q", "origin", "main"]);
    tsk_tui::git_base::fetch_remote(&repo.project, "origin").unwrap();
    // The remote vanishes after a successful fetch: inside the window cleanup never fetches,
    // so the fresh refs confirm the merge and the branch goes.
    fs::remove_dir_all(&remote).unwrap();
    let result = repo.clean("origin/main", Some("origin"));
    assert_eq!(result.warning, None);
    assert_eq!(result.branch, tsk_tui::dispatch::BranchCleanup::Removed);
    assert!(repo.git(&["branch", "--list", "tsk/t1-clean"]).is_empty());
}

#[test]
fn cleanup_with_a_local_only_base_deletes_a_merged_branch_offline() {
    let repo = CleanupRepo::new();
    // A remote that cannot be reached is irrelevant: the local base has no upstream.
    repo.git(&[
        "remote",
        "add",
        "origin",
        repo.root.join("missing.git").to_str().unwrap(),
    ]);
    let result = repo.clean("base", None);
    assert_eq!(result.warning, None);
    assert_eq!(result.branch, tsk_tui::dispatch::BranchCleanup::Removed);
    assert!(!repo.worktree.exists());
}

#[test]
fn cleanup_checked_out_merged_branch_has_truthful_reason() {
    let repo = CleanupRepo::new();
    repo.git(&["checkout", "-q", "tsk/t1-clean", "--ignore-other-worktrees"]);
    let result = repo.clean("base", None);
    assert_eq!(result.branch, tsk_tui::dispatch::BranchCleanup::Kept);
    let human = tsk_tui::cli::presenter::cleaned(result.clone(), false);
    assert!(
        human.stdout.contains("checked out in another worktree"),
        "{}",
        human.stdout
    );
    assert!(!human.stdout.contains("squash-merged?"));
    let json = tsk_tui::cli::presenter::cleaned(result, true);
    assert!(!json.stdout.contains("squash-merged?"));
}

#[test]
fn cleanup_keeps_exact_local_namespace_after_adding_same_named_remote() {
    for merged in [false, true] {
        let repo = CleanupRepo::new();
        repo.git(&["branch", "integration/main", "base"]);
        let (mut state, id) = repo.state("integration/main", None);
        let mut record = state.get(id).unwrap().dispatch.clone().unwrap();
        record.base_ref = Some("refs/heads/integration/main".into());
        if merged {
            record.base = None; // The exact ref is sufficient, the display label is optional.
        }
        state.record_dispatch(id, record).unwrap();
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo.worktree)
            .args([
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "unmerged into local base",
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
        if merged {
            repo.git(&["update-ref", "refs/heads/integration/main", "tsk/t1-clean"]);
        }
        let remote = repo.root.join("integration.git");
        assert!(std::process::Command::new("git")
            .args(["init", "--bare", "-q"])
            .arg(&remote)
            .status()
            .unwrap()
            .success());
        repo.git(&["remote", "add", "integration", remote.to_str().unwrap()]);
        repo.git(&[
            "push",
            "-q",
            "integration",
            if merged {
                "base:main"
            } else {
                "tsk/t1-clean:main"
            },
        ]);
        let result = tsk_tui::dispatch::clean_with_host(
            &mut state,
            id,
            HostKind::Standalone,
            &mut system_host(),
        )
        .unwrap();
        assert_eq!(
            result.branch,
            if merged {
                tsk_tui::dispatch::BranchCleanup::Removed
            } else {
                tsk_tui::dispatch::BranchCleanup::Kept
            }
        );
        assert_eq!(
            result.branch_reason,
            if merged {
                None
            } else {
                Some(tsk_tui::dispatch::BranchRetentionReason::NotMerged)
            }
        );
        assert_eq!(
            result.warning, None,
            "an exact local record must not fetch a newly added remote"
        );
        if !merged {
            repo.git(&["show-ref", "--verify", "refs/heads/tsk/t1-clean"]);
        }
    }
}

struct AdvancingCleanupHost;

impl DispatchHost for AdvancingCleanupHost {
    fn is_git_repo(&mut self, _: &Path) -> Result<bool, String> {
        Ok(true)
    }
    fn create_worktree(
        &mut self,
        _: &Path,
        _: &str,
        _: Option<&str>,
        _: &str,
    ) -> Result<CreatedWorktree, String> {
        unreachable!()
    }
    fn root_pane(&mut self, _: &str) -> Result<String, tsk_tui::dispatch::RootPaneError> {
        unreachable!()
    }
    fn run_in_pane(&mut self, _: &str, _: &str) -> Result<(), String> {
        unreachable!()
    }
    fn inspect_cleanup(
        &mut self,
        project: &Path,
        record: &tsk_tui::domain::Dispatch,
        host_kind: HostKind,
    ) -> Result<CleanupInspection, String> {
        system_host().inspect_cleanup(project, record, host_kind)
    }
    fn remove_git_worktree(&mut self, project: &Path, worktree: &Path) -> Result<(), String> {
        system_host().remove_git_worktree(project, worktree)?;
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(project)
            .args([
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit-tree",
                "HEAD^{tree}",
                "-p",
                "refs/heads/tsk/t1-clean",
                "-m",
                "advanced after inspection",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let tip = String::from_utf8(output.stdout).unwrap();
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(project)
            .args(["update-ref", "refs/heads/tsk/t1-clean", tip.trim()])
            .output()
            .unwrap();
        assert!(output.status.success());
        Ok(())
    }
    fn delete_merged_branch(
        &mut self,
        project: &Path,
        branch: &str,
        base: &str,
    ) -> Result<tsk_tui::dispatch::BranchDeletion, String> {
        system_host().delete_merged_branch(project, branch, base)
    }
}

#[test]
fn cleanup_advanced_merged_branch_has_truthful_reason() {
    let repo = CleanupRepo::new();
    let (mut state, id) = repo.state("base", None);
    let result = tsk_tui::dispatch::clean_with_host(
        &mut state,
        id,
        HostKind::Standalone,
        &mut AdvancingCleanupHost,
    )
    .unwrap();
    assert_eq!(result.branch, tsk_tui::dispatch::BranchCleanup::Kept);
    assert_eq!(
        result.branch_reason,
        Some(tsk_tui::dispatch::BranchRetentionReason::LatestTipNotMerged)
    );
    for json in [true, false] {
        let output = tsk_tui::cli::presenter::cleaned(result.clone(), json);
        assert!(
            output.stdout.contains("changed since inspection"),
            "{}",
            output.stdout
        );
        assert!(!output.stdout.contains("squash-merged?"));
    }
    repo.git(&["show-ref", "--verify", "refs/heads/tsk/t1-clean"]);
}

// Cleanup's status and ancestry reads use a dedicated ~10s deadline (`cleanup_query` in
// src/dispatch.rs), longer than git_base's 250ms metadata default: a real checkout's full
// untracked-file status, or an ancestry walk, can legitimately run past 250ms. These tests
// exercise both edges: a stall well past the dedicated deadline still refuses (and bounds
// the wait), while a stall under it still completes.

#[cfg(unix)]
#[test]
fn cleanup_git_status_is_bounded_even_when_fsmonitor_stalls() {
    let (timeout, hook_secs, min_wait, max_wait) = if cfg!(debug_assertions) {
        (
            std::time::Duration::from_millis(2500),
            60,
            std::time::Duration::from_millis(2000),
            std::time::Duration::from_secs(9),
        )
    } else {
        (
            std::time::Duration::from_secs(10),
            60,
            std::time::Duration::from_secs(9),
            std::time::Duration::from_secs(12),
        )
    };
    let _timeout = tsk_tui::dispatch::cleanup_query_timeout_guard(timeout);
    let repo = CleanupRepo::new();
    let hook = repo.root.join("slow-fsmonitor");
    // Longer than the active deadline, so the deadline (not the hook) ends the wait.
    stub::write_stub(
        &hook,
        format!("#!/bin/sh\nsleep {hook_secs}\nprintf 'token\\0'\n"),
        0o700,
    );
    repo.git(&["config", "core.fsmonitor", hook.to_str().unwrap()]);
    let (mut state, id) = repo.state("base", None);
    let start = std::time::Instant::now();
    let result = tsk_tui::dispatch::clean_with_host(
        &mut state,
        id,
        HostKind::Standalone,
        &mut system_host(),
    );
    let elapsed = start.elapsed();
    assert!(result.is_err(), "stalled Git must time out: {result:?}");
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("Git status timed out after 10s; cleanup refused before removal"));
    assert!(
        elapsed >= min_wait && elapsed < max_wait,
        "expected cleanup deadline ~{timeout:?}, got {elapsed:?}"
    );
    // Refused before any removal: the worktree and its branch both survive.
    assert!(
        repo.worktree.exists(),
        "a refused cleanup must not remove the worktree"
    );
    repo.git(&["show-ref", "--verify", "refs/heads/tsk/t1-clean"]);
    assert!(
        !state.get(id).unwrap().dispatch.as_ref().unwrap().cleaned,
        "a refused cleanup must not mark the dispatch cleaned"
    );
}

#[cfg(unix)]
#[test]
fn cleanup_status_tolerates_a_slow_but_finishing_filesystem_watcher() {
    // Pin the shipped 250ms default so a cleanup query that slipped back onto it fails here.
    tsk_tui::git_base::exact_local_deadline_on_this_thread();
    let repo = CleanupRepo::new();
    let hook = repo.root.join("slow-fsmonitor-ok");
    // Longer than git_base's 250ms metadata default, well under cleanup's ~10s deadline.
    stub::write_stub(&hook, "#!/bin/sh\nsleep 1\nprintf 'token\\0'\n", 0o700);
    repo.git(&["config", "core.fsmonitor", hook.to_str().unwrap()]);
    let (state, id) = repo.state("base", None);
    let record = state.get(id).unwrap().dispatch.as_ref().unwrap();
    let start = std::time::Instant::now();
    let result = system_host().inspect_cleanup(&repo.project, record, HostKind::Standalone);
    let elapsed = start.elapsed();
    assert!(
        result.is_ok(),
        "a status read slower than 250ms must still succeed under the longer deadline: {result:?}"
    );
    assert!(
        elapsed >= std::time::Duration::from_secs(1),
        "expected the hook's artificial delay to be observed, got {elapsed:?}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "must still stay within cleanup's deadline, got {elapsed:?}"
    );
}

/// Run PATH-sensitive probes in their own test process, never the parallel shared harness.
#[cfg(unix)]
fn ancestry_probe_child(name: &str, sleep_secs: u64) -> bool {
    cleanup_query_probe_child(name, sleep_secs, "merge-base:*")
}

#[cfg(unix)]
fn cleanup_query_probe_child(name: &str, sleep_secs: u64, pattern: &str) -> bool {
    if std::env::var("TSK_CLEANUP_ANCESTRY_CHILD").ok().as_deref() == Some(name) {
        return false;
    }
    let output = std::process::Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let real_git = String::from_utf8(output.stdout).unwrap();
    let dir = std::env::temp_dir().join(format!(
        "tsk-slow-ancestry-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    let script = dir.join("git");
    stub::write_stub(&script, format!("#!/bin/sh\ncase \"$3:$4\" in {pattern}) sleep {sleep_secs};; esac\nexec \"{}\" \"$@\"\n", real_git.trim()), 0o700);
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env("TSK_CLEANUP_ANCESTRY_CHILD", name)
        .env(
            "PATH",
            format!(
                "{}:{}",
                dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .output()
        .unwrap();
    fs::remove_dir_all(dir).unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    true
}

#[cfg(unix)]
#[test]
fn delete_merged_branch_retains_branch_when_late_ancestry_check_times_out() {
    let (timeout, sleep_secs, min_wait, max_wait) = if cfg!(debug_assertions) {
        (
            std::time::Duration::from_millis(2500),
            60,
            std::time::Duration::from_millis(2000),
            std::time::Duration::from_secs(9),
        )
    } else {
        (
            std::time::Duration::from_secs(10),
            60,
            std::time::Duration::from_secs(9),
            std::time::Duration::from_secs(13),
        )
    };
    if ancestry_probe_child(
        "cli_dispatch::delete_merged_branch_retains_branch_when_late_ancestry_check_times_out",
        sleep_secs,
    ) {
        return;
    }
    let _timeout = tsk_tui::dispatch::cleanup_query_timeout_guard(timeout);
    let repo = CleanupRepo::new();
    system_host()
        .remove_git_worktree(&repo.project, &repo.worktree)
        .expect("remove worktree ahead of the late ancestry check");
    let start = std::time::Instant::now();
    let result =
        { system_host().delete_merged_branch(&repo.project, "tsk/t1-clean", "refs/heads/base") };
    let elapsed = start.elapsed();
    assert!(
        elapsed >= min_wait && elapsed < max_wait,
        "expected cleanup deadline ~{timeout:?}, got {elapsed:?}"
    );
    assert_eq!(
        result,
        Ok(tsk_tui::dispatch::BranchDeletion::Kept(
            tsk_tui::dispatch::BranchRetentionReason::AncestryCheckTimedOut
        )),
        "a late ancestry timeout must retain the branch with an honest reason, not NotMerged"
    );
    // Branch retained: it must still exist after the timed-out check.
    repo.git(&["show-ref", "--verify", "refs/heads/tsk/t1-clean"]);
}

#[cfg(unix)]
#[test]
fn delete_merged_branch_tolerates_a_slow_but_finishing_ancestry_check() {
    if ancestry_probe_child(
        "cli_dispatch::delete_merged_branch_tolerates_a_slow_but_finishing_ancestry_check",
        1,
    ) {
        return;
    }
    // Pin the shipped 250ms default so a cleanup query that slipped back onto it fails here.
    tsk_tui::git_base::exact_local_deadline_on_this_thread();
    let repo = CleanupRepo::new();
    system_host()
        .remove_git_worktree(&repo.project, &repo.worktree)
        .expect("remove worktree ahead of the ancestry check");
    let start = std::time::Instant::now();
    let result =
        { system_host().delete_merged_branch(&repo.project, "tsk/t1-clean", "refs/heads/base") };
    let elapsed = start.elapsed();
    assert_eq!(
        result,
        Ok(tsk_tui::dispatch::BranchDeletion::Removed),
        "an ancestry check slower than 250ms must still complete and delete a merged branch: {result:?}"
    );
    assert!(
        elapsed >= std::time::Duration::from_secs(1),
        "expected the wrapper's artificial delay to be observed, got {elapsed:?}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "must still stay within cleanup's deadline, got {elapsed:?}"
    );
}

#[cfg(unix)]
#[test]
fn cleanup_inspection_tolerates_a_slow_but_finishing_ancestry_check() {
    if ancestry_probe_child(
        "cli_dispatch::cleanup_inspection_tolerates_a_slow_but_finishing_ancestry_check",
        1,
    ) {
        return;
    }
    // Pin the shipped 250ms default so a cleanup query that slipped back onto it fails here.
    tsk_tui::git_base::exact_local_deadline_on_this_thread();
    let repo = CleanupRepo::new();
    let (state, id) = repo.state("base", None);
    let start = std::time::Instant::now();
    let result = system_host()
        .inspect_cleanup(
            &repo.project,
            state.get(id).unwrap().dispatch.as_ref().unwrap(),
            HostKind::Standalone,
        )
        .unwrap();
    assert!(result.branch_merged);
    assert!(start.elapsed() >= std::time::Duration::from_secs(1));
}

#[cfg(unix)]
#[test]
fn cleanup_tolerates_slow_worktree_listings_at_both_safety_checks() {
    if cleanup_query_probe_child(
        "cli_dispatch::cleanup_tolerates_slow_worktree_listings_at_both_safety_checks",
        1,
        "worktree:list",
    ) {
        return;
    }
    // Pin the shipped 250ms default so a cleanup query that slipped back onto it fails here.
    tsk_tui::git_base::exact_local_deadline_on_this_thread();
    let repo = CleanupRepo::new();
    let (mut state, id) = repo.state("base", None);
    let start = std::time::Instant::now();
    let result = tsk_tui::dispatch::clean_with_host(
        &mut state,
        id,
        HostKind::Standalone,
        &mut system_host(),
    )
    .unwrap();
    assert_eq!(result.branch, tsk_tui::dispatch::BranchCleanup::Removed);
    assert!(!repo.worktree.exists());
    assert!(
        start.elapsed() >= std::time::Duration::from_secs(2),
        "both cleanup listing calls must run through the slow wrapper"
    );
}

#[cfg(unix)]
#[test]
fn timed_out_final_worktree_listing_keeps_the_branch_with_a_clear_reason() {
    let (timeout, sleep_secs, min_wait, max_wait) = if cfg!(debug_assertions) {
        (
            std::time::Duration::from_millis(2500),
            60,
            std::time::Duration::from_millis(2000),
            std::time::Duration::from_secs(9),
        )
    } else {
        (
            std::time::Duration::from_secs(10),
            60,
            std::time::Duration::from_secs(9),
            std::time::Duration::from_secs(13),
        )
    };
    if cleanup_query_probe_child(
        "cli_dispatch::timed_out_final_worktree_listing_keeps_the_branch_with_a_clear_reason",
        sleep_secs,
        "worktree:list",
    ) {
        return;
    }
    let _timeout = tsk_tui::dispatch::cleanup_query_timeout_guard(timeout);
    let repo = CleanupRepo::new();
    system_host()
        .remove_git_worktree(&repo.project, &repo.worktree)
        .unwrap();
    let start = std::time::Instant::now();
    let result = system_host()
        .delete_merged_branch(&repo.project, "tsk/t1-clean", "refs/heads/base")
        .unwrap();
    let elapsed = start.elapsed();
    assert!(
        elapsed >= min_wait && elapsed < max_wait,
        "expected cleanup deadline ~{timeout:?}, got {elapsed:?}"
    );
    let tsk_tui::dispatch::BranchDeletion::Kept(reason) = result else {
        panic!("timed-out listing must not delete the branch");
    };
    assert_eq!(
        reason,
        tsk_tui::dispatch::BranchRetentionReason::WorktreeListingTimedOut
    );
    assert!(reason
        .message(Some("base"), None)
        .contains("worktree listing timed out; branch retained"));
    repo.git(&["show-ref", "--verify", "refs/heads/tsk/t1-clean"]);
}

/// `tsk dispatch` hands naming to a detached `tsk --name-agent` helper, which keeps asking
/// Herdr through slow detection after the caller has moved on, labels the named agent's pane
/// with its name (the label outlives a Herdr restart), then exits.
#[cfg(unix)]
#[test]
fn the_detached_naming_helper_names_a_slow_agent_on_its_own() {
    let dir = std::env::temp_dir().join(format!(
        "tsk-cli-name-agent-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let log = dir.join("calls");
    // Two undetected answers, then the rename lands.
    stub::write_stub(
        &bin.join("herdr"),
        format!(
            "#!/bin/sh\necho \"$*\" >> '{log}'\nif [ $(wc -l < '{log}') -lt 3 ]; then\n  echo '{{\"error\":{{\"code\":\"agent_not_found\",\"message\":\"agent target p1 not found\"}}}}' >&2\n  exit 1\nfi\necho '{{\"result\":{{}}}}'\n",
            log = log.display()
        ),
        0o700,
    );
    let naming = tsk_tui::dispatch::AgentNaming {
        pane_id: "p1".into(),
        name: "t12-claude".into(),
    };
    let mut command =
        tsk_tui::dispatch::agent_naming_command(Path::new(env!("CARGO_BIN_EXE_tsk")), &naming);
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    command.env("PATH", path);
    let mut helper = command.spawn().expect("spawn helper");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let status = loop {
        if let Some(status) = helper.try_wait().unwrap() {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "helper never finished"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert!(status.success());
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        "agent rename p1 t12-claude\n".repeat(3) + "pane rename p1 t12-claude\n"
    );
    fs::remove_dir_all(dir).unwrap();
}

/// A name another agent holds leaves the agent unnamed, and its pane is never labelled with
/// that name: the label must only ever point at the agent that carried it.
#[cfg(unix)]
#[test]
fn the_naming_helper_never_labels_the_pane_when_the_name_is_taken() {
    let dir = std::env::temp_dir().join(format!(
        "tsk-cli-name-agent-taken-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let log = dir.join("calls");
    stub::write_stub(
        &bin.join("herdr"),
        format!(
            "#!/bin/sh\necho \"$*\" >> '{log}'\necho '{{\"error\":{{\"code\":\"agent_name_taken\",\"message\":\"agent name t12-claude is already used\"}}}}' >&2\nexit 1\n",
            log = log.display()
        ),
        0o700,
    );
    let naming = tsk_tui::dispatch::AgentNaming {
        pane_id: "p1".into(),
        name: "t12-claude".into(),
    };
    let mut command =
        tsk_tui::dispatch::agent_naming_command(Path::new(env!("CARGO_BIN_EXE_tsk")), &naming);
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    command.env("PATH", path);
    let status = command.status().expect("helper");
    assert!(status.success());
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        "agent rename p1 t12-claude\n"
    );
    fs::remove_dir_all(dir).unwrap();
}

/// A Herdr that never answers cannot hold the detached naming helper open: each rename is
/// bounded by what is left of the 30 s window, and the stalled herdr is killed and reaped.
#[cfg(unix)]
#[test]
fn the_naming_helper_exits_within_its_window_when_herdr_hangs() {
    let dir = std::env::temp_dir().join(format!(
        "tsk-cli-name-agent-hang-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let pid_file = dir.join("herdr.pid");
    stub::write_stub(
        &bin.join("herdr"),
        format!(
            "#!/bin/sh\necho $$ > '{}'\nexec sleep 600\n",
            pid_file.display()
        ),
        0o700,
    );
    let naming = tsk_tui::dispatch::AgentNaming {
        pane_id: "p1".into(),
        name: "t12-claude".into(),
    };
    let mut command =
        tsk_tui::dispatch::agent_naming_command(Path::new(env!("CARGO_BIN_EXE_tsk")), &naming);
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    command.env("PATH", path);
    let (wait_limit, min_wait) = if cfg!(debug_assertions) {
        command.env("TSK_TEST_AGENT_DETECTION_TIMEOUT_MS", "2000");
        (
            std::time::Duration::from_secs(25),
            std::time::Duration::from_millis(1500),
        )
    } else {
        (
            std::time::Duration::from_secs(40),
            std::time::Duration::from_secs(29),
        )
    };
    let started = std::time::Instant::now();
    let mut helper = command.spawn().expect("spawn helper");

    let deadline = started + wait_limit + std::time::Duration::from_secs(5);
    let status = loop {
        if let Some(status) = helper.try_wait().unwrap() {
            break Some(status);
        }
        if std::time::Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    let herdr: Option<i32> = fs::read_to_string(&pid_file)
        .ok()
        .and_then(|pid| pid.trim().parse().ok());
    if status.is_none() {
        let _ = helper.kill();
        let _ = helper.wait();
    }
    // The stalled herdr must be gone too, whatever happened to the helper.
    let herdr_alive = herdr.is_some_and(|pid| {
        // SAFETY: signal 0 only checks that the process exists.
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        if alive {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        alive
    });
    let _ = fs::remove_dir_all(&dir);
    let status = status.expect("the helper outlived its detection window with herdr hung");
    assert!(status.success());
    assert!(herdr.is_some(), "the helper never ran herdr");
    assert!(!herdr_alive, "the hung herdr was left running");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= min_wait && elapsed < wait_limit,
        "expected helper to exit within {wait_limit:?} (after {min_wait:?}), got {elapsed:?}"
    );
}

/// A stub `gh` for [`CleanupRepo`]: `pr view` answers `state` with `head` into `base`, and
/// `pr merge` exits `merge_exit`. Every call's arguments are logged, one line each.
#[cfg(unix)]
fn stub_gh(repo: &CleanupRepo, state: &str, head: &str, merge_exit: u8) -> (PathBuf, PathBuf) {
    stub_gh_with(repo, state, head, merge_exit, false, false, "")
}

/// A stateful stub `gh`: `pr view` reads the PR's state from a file, and a successful
/// `pr merge` runs `on_merge`, then marks the PR MERGED unless `queue` (a merge queue). With
/// `keeps_branches` it says the repository never deletes a merged branch, so nothing waits the
/// two seconds GitHub may take to.
#[cfg(unix)]
fn stub_gh_with(
    repo: &CleanupRepo,
    state: &str,
    head: &str,
    merge_exit: u8,
    queue: bool,
    keeps_branches: bool,
    on_merge: &str,
) -> (PathBuf, PathBuf) {
    let gh = repo.root.join("gh");
    let log = repo.root.join("gh.log");
    let state_file = repo.root.join("gh.state");
    fs::write(&state_file, state).unwrap();
    let merged = if queue {
        String::new()
    } else {
        format!("echo MERGED > '{}'", state_file.display())
    };
    let repo_view = if keeps_branches {
        "printf '{\"deleteBranchOnMerge\":false}'"
    } else {
        "exit 1"
    };
    stub::write_stub(
        &gh,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{log}'\ncase \"$1 $2\" in\n\
             'pr view') printf '{{\"number\":7,\"url\":\"https://github.com/o/r/pull/7\",\"state\":\"%s\",\"headRefOid\":\"{head}\",\"baseRefName\":\"base\"}}\\n' \"$(cat '{state}')\" ;;\n\
             'pr merge') if [ {merge_exit} != 0 ]; then printf 'X Pull request o/r#7 is not mergeable: the base branch policy prohibits the merge.\\n\\nTo have the pull request merged after all the requirements have been met, add the `--auto` flag.\\n' >&2; exit {merge_exit}; fi\n{on_merge}\n{merged} ;;\n\
             'repo view') {repo_view} ;;\n\
             esac\n",
            log = log.display(),
            state = state_file.display(),
        ),
        0o700,
    );
    (gh, log)
}

#[cfg(unix)]
fn clean_with_gh(repo: &CleanupRepo, gh: &Path) -> tsk_tui::dispatch::CleanupResult {
    let (mut state, id) = repo.state("base", None);
    let mut host = system_host().with_gh(gh);
    tsk_tui::dispatch::clean_with_host(&mut state, id, HostKind::Standalone, &mut host)
        .expect("cleaned")
}

#[cfg(unix)]
#[test]
fn a_squash_merged_branch_is_deleted_when_gh_confirms_its_exact_tip() {
    let repo = CleanupRepo::new();
    repo.commit_files(&[("feature.txt", "work\n")]);
    let tip = repo.git(&["rev-parse", "tsk/t1-clean"]);
    let (gh, log) = stub_gh(&repo, "MERGED", &tip, 0);
    let result = clean_with_gh(&repo, &gh);
    assert_eq!(result.branch, tsk_tui::dispatch::BranchCleanup::Removed);
    assert_eq!(result.branch_reason, None);
    assert_eq!(
        repo.git(&["branch", "--list", "tsk/t1-clean"]),
        "",
        "the squash-merged branch is gone"
    );
    let calls = fs::read_to_string(log).unwrap();
    assert!(calls.starts_with("pr view tsk/t1-clean --json"), "{calls}");
}

#[cfg(unix)]
#[test]
fn a_merged_pr_whose_head_is_not_the_branch_tip_keeps_the_branch() {
    let repo = CleanupRepo::new();
    repo.commit_files(&[("feature.txt", "work\n")]);
    let merged = repo.git(&["rev-parse", "tsk/t1-clean"]);
    repo.commit_files(&[("later.txt", "after the merge\n")]);
    let (gh, _) = stub_gh(&repo, "MERGED", &merged, 0);
    let result = clean_with_gh(&repo, &gh);
    assert_eq!(result.branch, tsk_tui::dispatch::BranchCleanup::Kept);
    let output = tsk_tui::cli::presenter::cleaned(result, false);
    assert!(
        output
            .stdout
            .contains("PR merged but the branch has newer commits; delete by hand"),
        "{}",
        output.stdout
    );
    assert_ne!(repo.git(&["branch", "--list", "tsk/t1-clean"]), "");
}

#[cfg(unix)]
#[test]
fn an_open_pr_keeps_an_unmerged_branch_with_todays_reason() {
    let repo = CleanupRepo::new();
    repo.commit_files(&[("feature.txt", "work\n")]);
    let tip = repo.git(&["rev-parse", "tsk/t1-clean"]);
    let (gh, _) = stub_gh(&repo, "OPEN", &tip, 0);
    let result = clean_with_gh(&repo, &gh);
    assert_eq!(
        result.branch_reason,
        Some(tsk_tui::dispatch::BranchRetentionReason::NotMerged)
    );
    assert_ne!(repo.git(&["branch", "--list", "tsk/t1-clean"]), "");
}

#[cfg(unix)]
#[test]
fn merge_runs_gh_pr_merge_with_the_configured_method_and_refuses_without_changing_anything() {
    let repo = CleanupRepo::new();
    repo.commit_files(&[("feature.txt", "work\n")]);
    let tip = repo.git(&["rev-parse", "tsk/t1-clean"]);
    let (state, _) = repo.state("base", None);
    let state_dir = repo.root.join("state");
    let store = TaskStore::new(&state_dir);
    store.save(&state).unwrap();
    fs::write(
        state_dir.join("config.toml"),
        "[merge]\nmethod = \"squash\"\n",
    )
    .unwrap();
    let before = fs::read_to_string(state_dir.join("tsk.json")).unwrap();

    // gh refuses: the reason comes back, and the task and branch are untouched.
    let (gh, log) = stub_gh(&repo, "OPEN", &tip, 1);
    let refused = clean::merge_with_host(
        TaskAddress::Number(1),
        Some(state_dir.clone()),
        HostKind::Standalone,
        &mut system_host().with_gh(&gh),
    )
    .expect_err("gh refused the merge");
    assert_eq!(refused.code(), "merge-failed");
    // gh's whole message, every line, without the `X ` glyph gh leads it with.
    assert!(
        refused.message().contains(
            "Pull request o/r#7 is not mergeable: the base branch policy prohibits the merge. \
             To have the pull request merged after all the requirements have been met, add the \
             `--auto` flag."
        ) && !refused.message().contains("X Pull request"),
        "{}",
        refused.message()
    );
    assert_eq!(
        fs::read_to_string(state_dir.join("tsk.json")).unwrap(),
        before
    );
    let calls = fs::read_to_string(&log).unwrap();
    assert!(
        calls.contains(&format!(
            "pr merge tsk/t1-clean --squash --match-head-commit {tip}"
        )),
        "{calls}"
    );

    // gh merges.
    let (gh, _) = stub_gh(&repo, "OPEN", &tip, 0);
    let merged = clean::merge_with_host(
        TaskAddress::Number(1),
        Some(state_dir.clone()),
        HostKind::Standalone,
        &mut system_host().with_gh(&gh),
    )
    .expect("merged");
    assert_eq!(merged.outcome.pr.number, 7);
    assert_eq!(merged.outcome.method.name(), "squash");

    // An invalid method refuses before gh is asked anything.
    fs::write(state_dir.join("config.toml"), "[merge]\nmethod = \"ff\"\n").unwrap();
    fs::remove_file(&log).unwrap();
    let refused = clean::merge_with_host(
        TaskAddress::Number(1),
        Some(state_dir),
        HostKind::Standalone,
        &mut system_host().with_gh(&gh),
    )
    .expect_err("bad config");
    assert_eq!(refused.code(), "merge-config");
    assert!(!log.exists(), "gh never ran");
}

/// A dispatched task whose branch is pushed to a bare `origin`, recorded from `origin/base`
/// with its remote, so cleanup fetches and the merge's `ls-remote` runs against real git.
/// `[merge] method = "squash"`. Returns the state dir and the branch tip.
#[cfg(unix)]
fn merge_repo(repo: &CleanupRepo) -> (PathBuf, String) {
    repo.commit_files(&[("feature.txt", "work\n")]);
    let remote = repo.root.join("remote.git");
    let status = std::process::Command::new("git")
        .args(["init", "--bare", "-q"])
        .arg(&remote)
        .status()
        .unwrap();
    assert!(status.success());
    repo.git(&["remote", "add", "origin", remote.to_str().unwrap()]);
    repo.git(&["push", "-q", "origin", "base", "tsk/t1-clean"]);
    repo.git(&["fetch", "-q", "origin"]);
    let (state, _) = repo.state("origin/base", Some("origin"));
    let state_dir = repo.root.join("state");
    TaskStore::new(&state_dir).save(&state).unwrap();
    fs::write(
        state_dir.join("config.toml"),
        "[merge]\nmethod = \"squash\"\n",
    )
    .unwrap();
    (state_dir, repo.git(&["rev-parse", "tsk/t1-clean"]))
}

#[cfg(unix)]
fn task_on_disk(state_dir: &Path) -> tsk_tui::domain::Task {
    TaskStore::new(state_dir)
        .load()
        .unwrap()
        .cloned_tasks()
        .remove(0)
}

#[cfg(unix)]
#[test]
fn clean_merge_json_merges_then_saves_done_then_cleans_and_reports_the_merge() {
    let repo = CleanupRepo::new();
    let (state_dir, tip) = merge_repo(&repo);
    // The stub snapshots the store at the merge: done must not be saved yet.
    let snapshot = repo.root.join("at-merge.json");
    let on_merge = format!(
        "cp '{}' '{}'",
        state_dir.join("tsk.json").display(),
        snapshot.display()
    );
    let (gh, log) = stub_gh_with(&repo, "OPEN", &tip, 0, false, true, &on_merge);
    let output = tsk_tui::cli::merge_done_clean_with_host(
        TaskAddress::Number(1),
        state_dir.clone(),
        "clean",
        true,
        "you",
        HostKind::Standalone,
        &mut system_host().with_gh(&gh),
    );
    assert_eq!(output.code, 0, "{}", output.stderr);
    let value: serde_json::Value = serde_json::from_str(&output.stdout).expect("one JSON object");
    assert_eq!(value["merge"]["pr"], 7);
    assert_eq!(value["merge"]["method"], "squash");
    assert_eq!(
        value["merge"]["remote_branch"], "kept",
        "ls-remote found it on origin"
    );
    assert_eq!(value["status"], "done");
    assert_eq!(
        value["branch"]["outcome"], "removed",
        "the squash-merged branch went"
    );
    assert_eq!(value["worktree"]["outcome"], "removed");
    let before: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&snapshot).unwrap()).unwrap();
    assert_ne!(
        before["tasks"][0]["status"], "done",
        "merge ran before done"
    );
    let task = task_on_disk(&state_dir);
    assert_eq!(task.status, HumanStatus::Done);
    assert!(task.dispatch.as_ref().unwrap().cleaned);
    let calls = fs::read_to_string(&log).unwrap();
    let calls = calls.lines().collect::<Vec<_>>();
    assert!(calls[0].starts_with("pr view"), "{calls:?}");
    assert!(
        calls[1].starts_with("pr merge tsk/t1-clean --squash"),
        "{calls:?}"
    );
    assert!(
        calls[2].starts_with("pr view"),
        "the merge confirmed: {calls:?}"
    );
    assert!(!repo.worktree.exists());
}

#[cfg(unix)]
#[test]
fn status_done_merge_prints_the_merge_the_status_and_the_cleanup() {
    let repo = CleanupRepo::new();
    let (state_dir, tip) = merge_repo(&repo);
    let (gh, _) = stub_gh(&repo, "OPEN", &tip, 0);
    let output = tsk_tui::cli::merge_done_clean_with_host(
        TaskAddress::Number(1),
        state_dir.clone(),
        "status",
        false,
        "you",
        HostKind::Standalone,
        &mut system_host().with_gh(&gh),
    );
    assert_eq!(output.code, 0, "{}", output.stderr);
    let lines = output.stdout.lines().collect::<Vec<_>>();
    assert_eq!(
        lines[0],
        "merged T1 pull request #7 (squash) · remote branch origin/tsk/t1-clean left in place"
    );
    assert_eq!(lines[1], "status T1 done cleanup");
    assert!(lines[2].starts_with("cleaned T1:"), "{lines:?}");
    assert_eq!(task_on_disk(&state_dir).status, HumanStatus::Done);
}

#[cfg(unix)]
#[test]
fn a_merge_whose_done_save_fails_exits_3_reports_the_merge_and_cleans_nothing() {
    let repo = CleanupRepo::new();
    let (state_dir, tip) = merge_repo(&repo);
    // The store goes read-only once GitHub merged: the done save after it fails.
    let on_merge = format!("chmod 555 '{}'", state_dir.display());
    let (gh, _) = stub_gh_with(&repo, "OPEN", &tip, 0, false, true, &on_merge);
    let output = tsk_tui::cli::merge_done_clean_with_host(
        TaskAddress::Number(1),
        state_dir.clone(),
        "clean",
        true,
        "you",
        HostKind::Standalone,
        &mut system_host().with_gh(&gh),
    );
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(output.code, 3, "{}", output.stderr);
    let value: serde_json::Value = serde_json::from_str(&output.stdout).expect("JSON still");
    assert_eq!(value["merge"]["pr"], 7);
    assert_eq!(value["status"], serde_json::Value::Null);
    assert_eq!(value["error"]["stage"], "done");
    assert_eq!(value["error"]["code"], "store-error");
    assert!(
        output.stderr.starts_with("tsk clean: "),
        "{}",
        output.stderr
    );
    assert_ne!(task_on_disk(&state_dir).status, HumanStatus::Done);
    assert!(repo.worktree.exists(), "nothing cleaned");
}

#[cfg(unix)]
#[test]
fn a_merge_gh_only_queued_refuses_and_leaves_the_task() {
    let repo = CleanupRepo::new();
    let (state_dir, tip) = merge_repo(&repo);
    let (gh, _) = stub_gh_with(&repo, "OPEN", &tip, 0, true, false, "");
    let output = tsk_tui::cli::merge_done_clean_with_host(
        TaskAddress::Number(1),
        state_dir.clone(),
        "status",
        false,
        "you",
        HostKind::Standalone,
        &mut system_host().with_gh(&gh),
    );
    assert_eq!(output.code, 1);
    assert_eq!(
        output.stderr,
        "tsk status: merge-failed: queued or not merged yet: open\n"
    );
    assert_ne!(task_on_disk(&state_dir).status, HumanStatus::Done);
    assert!(repo.worktree.exists());
}

#[cfg(unix)]
#[test]
fn a_squash_merged_branch_checked_out_elsewhere_is_kept() {
    let repo = CleanupRepo::new();
    repo.commit_files(&[("feature.txt", "work\n")]);
    let tip = repo.git(&["rev-parse", "tsk/t1-clean"]);
    repo.git(&["checkout", "-q", "--ignore-other-worktrees", "tsk/t1-clean"]);
    let (gh, _) = stub_gh(&repo, "MERGED", &tip, 0);
    let result = clean_with_gh(&repo, &gh);
    assert_eq!(result.branch, tsk_tui::dispatch::BranchCleanup::Kept);
    assert_eq!(
        result.branch_reason,
        Some(tsk_tui::dispatch::BranchRetentionReason::CheckedOutElsewhere)
    );
    assert_eq!(
        repo.git(&["rev-parse", "tsk/t1-clean"]),
        tip,
        "the ref stays"
    );
}

#[cfg(unix)]
#[test]
fn a_merge_whose_cleanup_is_refused_still_reports_the_merge_and_the_done_in_json() {
    let repo = CleanupRepo::new();
    let (state_dir, tip) = merge_repo(&repo);
    // Work lands in the worktree while gh merges: the cleanup after it refuses.
    let on_merge = format!("echo late > '{}'", repo.worktree.join("late.txt").display());
    let (gh, _) = stub_gh_with(&repo, "OPEN", &tip, 0, false, true, &on_merge);
    let output = tsk_tui::cli::merge_done_clean_with_host(
        TaskAddress::Number(1),
        state_dir.clone(),
        "clean",
        true,
        "you",
        HostKind::Standalone,
        &mut system_host().with_gh(&gh),
    );
    assert_eq!(output.code, 1, "{}", output.stderr);
    let value: serde_json::Value = serde_json::from_str(&output.stdout).expect("JSON still");
    assert_eq!(value["merge"]["method"], "squash");
    assert_eq!(value["status"], "done");
    assert_eq!(value["error"]["stage"], "cleanup");
    assert_eq!(value["error"]["code"], "dirty-worktree");
    assert_eq!(
        value["error"]["message"],
        "worktree has uncommitted changes"
    );
    assert_eq!(task_on_disk(&state_dir).status, HumanStatus::Done);
    assert!(repo.worktree.exists());
}

/// A Rex 1.0.1 terminal sets `REX_BLOCK`: the real binary detects Rex from it, opens the tab in
/// the session holding that block (over a stale `REX_SESSION`), and asks Rex where that block
/// is without passing its own `REX_BLOCK` or `REX_SESSION` on, which would narrow the lookup to
/// one session.
#[cfg(unix)]
#[test]
fn a_rex_block_terminal_dispatches_into_the_blocks_session_with_an_unscoped_lookup() {
    let root = std::env::temp_dir().join(format!(
        "tsk-cli-dispatch-rex-block-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let project = root.join("repo");
    let state_dir = root.join("state");
    let bin = root.join("bin");
    for dir in [&project, &state_dir, &bin] {
        fs::create_dir_all(dir).expect("mkdir");
    }
    for args in [
        &["init", "-q", "-b", "main"][..],
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ][..],
    ] {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(args)
            .output()
            .expect("git");
        assert!(output.status.success(), "{args:?}: {output:?}");
    }
    // The stub logs every call; a lookup that inherits the caller's Rex location fails loudly.
    stub::write_stub(
        &bin.join("rex"),
        format!(
            "#!/bin/sh\ndir='{}'\nprintf '%s\\n' \"$*\" >> \"$dir/rex.log\"\n\
             case \"$1 $2 $3\" in\n\
             'api call target.resolve')\n\
             if [ -n \"${{REX_BLOCK+x}}\" ] || [ -n \"${{REX_SESSION+x}}\" ]; then\n\
             printf 'REX_BLOCK=%s REX_SESSION=%s\\n' \"${{REX_BLOCK-}}\" \"${{REX_SESSION-}}\" \
             >> \"$dir/inherited.log\"; echo 'Error: scoped lookup' >&2; exit 1; fi\n\
             printf '%s' '{{\"results\":[{{\"query\":\"block:me\",\"status\":\"resolved\",\
             \"target\":{{\"kind\":\"block\",\"session_id\":\"session:mine\",\
             \"window_id\":\"window:mine\",\"block_id\":\"block:me\"}}}}]}}' ;;\n\
             'api call session.new_window')\n\
             printf '%s' '{{\"window_id\":\"window:w\",\"block_ids\":[\"block:b\"],\"revision\":1}}' ;;\n\
             *) printf '{{}}' ;;\nesac\n",
            root.display()
        ),
        0o755,
    );
    fs::write(
        state_dir.join("config.toml"),
        "[agent.implementer]\ncommand = [\"true\"]\n",
    )
    .expect("profiles");
    let store = TaskStore::new(&state_dir);
    let mut state = DomainState::new();
    state
        .create_assigned(
            "Rex block",
            None,
            TaskScope::Project {
                path: project.to_string_lossy().into_owned(),
            },
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("task");
    store.save(&state).expect("save");

    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_tsk"))
        .args(["dispatch", "1", "--base", "main", "--state-dir"])
        .arg(&state_dir)
        .env("PATH", path)
        .env("REX_BLOCK", "block:me")
        .env("REX_SESSION", "session:stale")
        .env("TSK_NO_UPDATE_CHECK", "1")
        .env_remove("HERDR_ENV")
        .env_remove("TSK_AGENT")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run tsk");
    let log = fs::read_to_string(root.join("rex.log")).unwrap_or_default();
    let inherited = fs::read_to_string(root.join("inherited.log")).unwrap_or_default();
    assert!(
        inherited.is_empty(),
        "target.resolve ran with the caller's Rex location: {inherited}"
    );
    assert!(
        output.status.success(),
        "{}\n{log}",
        String::from_utf8_lossy(&output.stderr)
    );
    let window = log
        .lines()
        .find(|line| line.contains("session.new_window"))
        .expect("a new tab");
    assert!(
        window.contains("\"session_id\":\"session:mine\""),
        "{window}"
    );
    let saved = store.load().expect("reload");
    let record = saved.tasks()[0].dispatch.clone().expect("dispatch record");
    assert_eq!(record.session, "session:mine/window:w");
    fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn cli_dispatch_refuses_person_assignees_with_assignee_not_agent() {
    use tsk_tui::domain::{Assignee, OWNER};

    let dir = std::env::temp_dir().join(format!(
        "tsk-cli-dispatch-person-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).expect("mkdir");
    fs::write(dir.join("config.toml"), "[agent.pi]\ncommand = [\"pi\"]\n").expect("config");
    let store = TaskStore::new(&dir);
    let mut state = DomainState::new();
    let scope = || TaskScope::Project {
        path: "/repos/app".into(),
    };
    let you_id = state
        .create("mine", None, scope(), ProvenanceOrigin::Manual, None)
        .expect("you task");
    state
        .assign(you_id, Some(Assignee::person(OWNER)))
        .expect("assign you");
    let dana_id = state
        .create("dana", None, scope(), ProvenanceOrigin::Manual, None)
        .expect("dana task");
    state
        .assign(dana_id, Some(Assignee::person("dana")))
        .expect("assign dana");
    let pi_person_id = state
        .create("pi person", None, scope(), ProvenanceOrigin::Manual, None)
        .expect("pi person task");
    state
        .assign(pi_person_id, Some(Assignee::person("pi")))
        .expect("assign pi person");
    store.save(&state).expect("save");
    let state_arg = dir.to_str().expect("utf-8 path");

    for (task, expected) in [
        ("T1", "tsk dispatch: assignee-not-agent: assigned to you, not an agent profile\n"),
        ("T2", "tsk dispatch: assignee-not-agent: @dana is a person, not an agent profile\n"),
        ("T3", "tsk dispatch: assignee-not-agent: @pi is assigned as a person; run tsk edit T3 --assignee pi to dispatch the matching profile\n"),
    ] {
        for extra in [&[][..], &["--show-prompt"][..]] {
            let mut args = vec!["tsk", "dispatch", task];
            args.extend_from_slice(extra);
            args.extend_from_slice(&["--state-dir", state_arg]);
            let output = run_with(args, Cursor::new(Vec::<u8>::new()), true);
            assert_eq!(output.code, 1, "{task} {extra:?}");
            assert_eq!(output.stderr, expected, "{task} {extra:?}");
        }
    }
    fs::remove_dir_all(dir).expect("cleanup");
}

/// The real host, except that an agent writes `late.txt` right after cleanup inspected the
/// worktree, the look at it before the removal can fail, and a Herdr removal is only recorded.
struct WritesAfterInspection {
    inner: tsk_tui::dispatch::SystemDispatchHost,
    worktree: PathBuf,
    last_look: Result<(), String>,
    herdr_removals: usize,
}

impl DispatchHost for WritesAfterInspection {
    fn is_git_repo(&mut self, project: &Path) -> Result<bool, String> {
        self.inner.is_git_repo(project)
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
    fn root_pane(
        &mut self,
        workspace_id: &str,
    ) -> Result<String, tsk_tui::dispatch::RootPaneError> {
        self.inner.root_pane(workspace_id)
    }
    fn run_in_pane(&mut self, pane_id: &str, command: &str) -> Result<(), String> {
        self.inner.run_in_pane(pane_id, command)
    }
    fn platform(&self) -> tsk_tui::dispatch::HostPlatform {
        tsk_tui::dispatch::HostPlatform::Unix
    }
    fn inspect_cleanup(
        &mut self,
        project: &Path,
        dispatch: &tsk_tui::domain::Dispatch,
        _: HostKind,
    ) -> Result<CleanupInspection, String> {
        let inspection = self
            .inner
            .inspect_cleanup(project, dispatch, HostKind::Standalone)?;
        assert!(!inspection.dirty, "clean when it was inspected");
        fs::write(self.worktree.join("late.txt"), "written late").unwrap();
        Ok(CleanupInspection {
            workspace_exists: true,
            ..inspection
        })
    }
    fn worktree_dirty(&mut self, worktree: &Path) -> Result<bool, String> {
        self.last_look.clone()?;
        self.inner.worktree_dirty(worktree)
    }
    fn remove_host_worktree(&mut self, _: &str) -> Result<(), String> {
        self.herdr_removals += 1;
        Ok(())
    }
}

/// Herdr removes the checkout itself, and tsk cannot tell whether it would refuse new work.
#[test]
fn work_written_after_the_inspection_never_reaches_a_herdr_removal() {
    use tsk_tui::dispatch::CleanupError;
    // A look that cannot answer is no permission either.
    for (last_look, refusal) in [
        (Ok(()), CleanupError::DirtyWorktree),
        (
            Err("git timed out".to_string()),
            CleanupError::Host("git timed out".into()),
        ),
    ] {
        let repo = CleanupRepo::new();
        let (mut state, id) = repo.state("base", None);
        let mut host = WritesAfterInspection {
            inner: system_host_in(repo.root.join("state")),
            worktree: repo.worktree.clone(),
            last_look,
            herdr_removals: 0,
        };
        assert_eq!(
            tsk_tui::dispatch::clean_with_host(&mut state, id, HostKind::Herdr, &mut host),
            Err(refusal)
        );
        assert_eq!(host.herdr_removals, 0, "Herdr was never asked to remove it");
        assert_eq!(
            fs::read_to_string(repo.worktree.join("late.txt")).unwrap(),
            "written late"
        );
        assert!(!state.get(id).unwrap().dispatch.as_ref().unwrap().cleaned);
    }
}

/// `tsk` as its own process outside any host, with `bin` first on PATH.
#[cfg(unix)]
fn tsk_with_path(state: &Path, bin: &Path, envs: &[(&str, &str)], args: &[&str]) -> CliRun {
    let output = tsk_command(state, bin, envs, args)
        .output()
        .expect("run tsk");
    CliRun {
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        code: output.status.code(),
    }
}

#[cfg(unix)]
fn tsk_command(
    state: &Path,
    bin: &Path,
    envs: &[(&str, &str)],
    args: &[&str],
) -> std::process::Command {
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_tsk"));
    command
        .args(args)
        .arg("--state-dir")
        .arg(state)
        .env_remove("HERDR_ENV")
        .env_remove("REX_BLOCK")
        .env_remove("REX_SESSION")
        .env_remove("TSK_AGENT")
        .env("PATH", path)
        .env("TSK_NO_UPDATE_CHECK", "1")
        .env(tsk_tui::git_base::STRETCH_DEADLINES_ENV, "1")
        .envs(envs.iter().copied())
        .stdin(std::process::Stdio::null());
    command
}

#[cfg(unix)]
#[derive(Debug)]
struct CliRun {
    stderr: String,
    code: Option<i32>,
}

/// A `git` that runs `on_remove` for `git worktree remove`, and the real git for the rest.
#[cfg(unix)]
fn git_shim(repo: &CleanupRepo, on_remove: &str) -> PathBuf {
    let real = std::env::split_paths(&std::env::var_os("PATH").expect("PATH"))
        .map(|dir| dir.join("git"))
        .find(|git| git.is_file())
        .expect("git on PATH");
    let bin = repo.root.join("bin");
    fs::create_dir_all(&bin).expect("bin");
    stub::write_stub(
        &bin.join("git"),
        format!(
            "#!/bin/sh\nreal='{}'\nmark='{}'\nworktree='{}'\n\
             case \" $* \" in *' worktree remove '*) {on_remove} ;; esac\n\
             exec \"$real\" \"$@\"\n",
            real.display(),
            removal_mark(repo).display(),
            repo.worktree.display(),
        ),
        0o755,
    );
    bin
}

#[cfg(unix)]
fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !done() {
        assert!(std::time::Instant::now() < deadline, "{what}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// The dispatch `CleanupRepo` describes, saved where the binary reads it.
#[cfg(unix)]
fn saved_dispatch(repo: &CleanupRepo) -> PathBuf {
    let (mut state, _) = repo.state("base", None);
    let dir = repo.root.join("state");
    TaskStore::new(&dir)
        .reload_merge_save(&mut state)
        .expect("save the dispatch");
    dir
}

/// Git deletes ignored build output file by file, which takes longer than any query: five
/// seconds used to stop it halfway. While it works, a mark says so.
#[cfg(unix)]
#[test]
fn a_slow_worktree_removal_is_marked_and_finishes() {
    let repo = CleanupRepo::new();
    let state = saved_dispatch(&repo);
    let bin = git_shim(
        &repo,
        "n=0; while [ ! -s \"$mark\" ]; do n=$((n+1)); [ $n -gt 100 ] && \
         { echo 'no removal mark' >&2; exit 9; }; sleep 0.05; done; sleep 5.5",
    );
    let run = tsk_with_path(&state, &bin, &[], &["clean", "T1"]);
    assert_eq!(run.code, Some(0), "{run:?}");
    assert!(!repo.worktree.exists(), "{run:?}");
    assert!(
        !removal_mark(&repo).exists(),
        "a finished removal is unmarked"
    );
}

/// A removal git gave up halfway used to read as uncommitted changes, with no way forward.
#[cfg(unix)]
#[test]
fn a_removal_git_stopped_halfway_says_how_to_finish_it() {
    let repo = CleanupRepo::new();
    repo.commit_files(&[("a.txt", "a"), ("b.txt", "b")]);
    let state = saved_dispatch(&repo);
    let bin = git_shim(
        &repo,
        "rm \"$worktree/a.txt\"; echo \"error: failed to delete '$worktree': Permission denied\" >&2; exit 255",
    );
    let halfway = tsk_with_path(&state, &bin, &[], &["clean", "T1"]);
    assert_eq!(halfway.code, Some(1), "{halfway:?}");
    assert!(
        halfway.stderr.starts_with("tsk clean: partly-removed: ")
            && halfway.stderr.contains("restore . and clean again")
            && halfway.stderr.contains("Permission denied"),
        "{halfway:?}"
    );
    assert!(removal_mark(&repo).exists());
    // It stays that way, whichever git runs next, until the files are back.
    let empty = repo.root.join("no-shim");
    let again = tsk_with_path(&state, &empty, &[], &["clean", "T1"]);
    assert!(
        again.stderr.starts_with("tsk clean: partly-removed: "),
        "{again:?}"
    );
    repo.in_worktree(&["restore", "."]);
    let cleaned = tsk_with_path(&state, &empty, &[], &["clean", "T1"]);
    assert_eq!(cleaned.code, Some(0), "{cleaned:?}");
    assert!(!repo.worktree.exists() && !removal_mark(&repo).exists());
}

/// A cleanup card opened while git works finds every tracked file still there. The mark stays
/// anyway: when git then stops halfway, with no tsk left to say so, the next cleanup can still
/// tell its deletions from uncommitted work.
#[cfg(unix)]
#[test]
fn a_look_at_a_running_removal_never_costs_it_its_mark() {
    let repo = CleanupRepo::new();
    repo.commit_files(&[("a.txt", "a")]);
    let state = saved_dispatch(&repo);
    let go = repo.root.join("go");
    let bin = git_shim(
        &repo,
        &format!(
            "n=0; while [ ! -e '{}' ]; do n=$((n+1)); [ $n -gt 600 ] && exit 9; sleep 0.05; done; \
             rm \"$worktree/a.txt\"; exit 255",
            go.display()
        ),
    );
    let mut tsk = tsk_command(&state, &bin, &[], &["clean", "T1"])
        .spawn()
        .expect("run tsk");
    wait_until("the removal never started", || removal_mark(&repo).exists());
    let tasks = TaskStore::new(&state).load().expect("load");
    let look = || {
        tsk_tui::dispatch::inspect_cleanup_cached_with_host(
            &tasks,
            tasks.tasks()[0].id,
            HostKind::Standalone,
            &mut system_host_in(&state),
        )
    };
    look().expect("nothing is missing yet");
    assert!(removal_mark(&repo).exists());

    tsk.kill().expect("kill tsk");
    tsk.wait().expect("tsk ended");
    fs::write(&go, "").expect("let git go on");
    wait_until("the look never told git's deletion from other work", || {
        look().is_err_and(|refused| refused.code() == "partly-removed")
    });
}

/// A mark vouches for deletions only while the git it names can still make them. Once that git
/// is gone and left the worktree whole, the look that finds it clears it, and a file the agent
/// deletes next is uncommitted work rather than something to restore.
#[test]
fn a_mark_on_a_whole_worktree_lasts_only_while_its_git_runs() {
    let minutes = |minutes: u64| std::time::Duration::from_secs(minutes * 60);
    let mut ended = std::process::Command::new("git")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("git");
    // Kept until the end: on Windows the handle keeps the id from being given out again.
    let (own, gone) = (std::process::id(), ended.id());
    ended.wait().expect("git ended");
    let started = "git worktree remove started\n";
    for (label, content, age, kept) in [
        ("git runs", format!("{started}{own}\n"), minutes(0), true),
        ("git ended", format!("{started}{gone}\n"), minutes(0), false),
        (
            "past any removal's deadline",
            format!("{started}{own}\n"),
            minutes(20),
            false,
        ),
        ("no process id", started.to_string(), minutes(0), false),
        ("process id 0", format!("{started}0\n"), minutes(0), false),
        ("not a mark", format!("{started}soon\n"), minutes(0), false),
    ] {
        let repo = CleanupRepo::new();
        repo.commit_files(&[("a.txt", "a")]);
        let (state, id) = repo.state("base", None);
        let mark = removal_mark(&repo);
        fs::create_dir_all(mark.parent().unwrap()).unwrap();
        fs::write(&mark, content).unwrap();
        fs::File::options()
            .write(true)
            .open(&mark)
            .and_then(|file| file.set_modified(std::time::SystemTime::now() - age))
            .expect("age");
        let look = || {
            tsk_tui::dispatch::inspect_cleanup_cached_with_host(
                &state,
                id,
                HostKind::Standalone,
                &mut system_host_in(repo.root.join("state")),
            )
        };
        assert!(!look().expect(label).inspection.dirty, "{label}");
        assert_eq!(mark.exists(), kept, "{label}");

        fs::remove_file(repo.worktree.join("a.txt")).unwrap();
        if kept {
            // No advice to restore the files while git still deletes them.
            let refused = look().expect_err(label);
            assert_eq!(refused.code(), "host-failed", "{label}");
            assert!(
                refused.to_string().contains("git is still removing"),
                "{label}: {refused}"
            );
            assert!(mark.exists(), "{label}");
        } else {
            assert!(look().expect(label).inspection.dirty, "{label}");
        }
    }
}

/// Git can delete a file and end while a look is under way: the look saw the worktree whole,
/// yet the mark must stay to explain the deletion to the next one.
#[cfg(unix)]
#[test]
fn a_removal_that_ends_during_a_look_keeps_its_mark() {
    let repo = CleanupRepo::new();
    repo.commit_files(&[("a.txt", "a")]);
    let state = saved_dispatch(&repo);
    // Stands in for the removing git. Not a child of this test, so once killed it is gone
    // rather than waiting to be reaped.
    let removing = std::process::Command::new("sh")
        .args(["-c", "sleep 60 >/dev/null 2>&1 & echo $!"])
        .output()
        .expect("sh");
    let removing = String::from_utf8(removing.stdout).expect("utf-8");
    let removing = removing.trim();
    fs::create_dir_all(removal_mark(&repo).parent().unwrap()).unwrap();
    fs::write(
        removal_mark(&repo),
        format!("git worktree remove started\n{removing}\n"),
    )
    .unwrap();
    // The look's own `git status` answers first; then the removal deletes the file and ends.
    let bin = git_shim(
        &repo,
        &format!(
            "exit 9 ;; *' status '*) \"$real\" \"$@\"; code=$?; rm -f \"$worktree/a.txt\"; \
             kill {removing} 2>/dev/null; n=0; \
             while kill -0 {removing} 2>/dev/null && ! grep -q '^State:.Z' /proc/{removing}/status 2>/dev/null; \
             do n=$((n+1)); [ $n -gt 500 ] && {{ echo 'the removal never ended' >&2; exit 9; }}; sleep 0.02; done; \
             exit $code"
        ),
    );
    // The status was read before the deletion, so this look finds nothing wrong and goes on to
    // git's own check, which refuses the missing file.
    let first = tsk_with_path(&state, &bin, &[], &["clean", "T1"]);
    assert_eq!(first.code, Some(1), "{first:?}");
    assert!(
        first.stderr.starts_with("tsk clean: dirty-worktree: "),
        "{first:?}"
    );
    assert!(!repo.worktree.join("a.txt").exists());
    let next = tsk_with_path(&state, &repo.root.join("no-shim"), &[], &["clean", "T1"]);
    assert!(
        next.stderr.starts_with("tsk clean: partly-removed: "),
        "{next:?}"
    );
}

/// tsk tells git's refusals apart by their text, so git answers in English in every locale. In
/// another language, a file the agent deleted would read as one git deleted, and the advice
/// would be to bring it back.
#[cfg(unix)]
#[test]
fn a_deletion_the_agent_made_is_uncommitted_work_in_every_locale() {
    let repo = CleanupRepo::new();
    repo.commit_files(&[("a.txt", "a")]);
    let state = saved_dispatch(&repo);
    let bin = git_shim(
        &repo,
        "rm \"$worktree/a.txt\"; [ \"$LC_ALL\" = C ] || \
         { echo 'fatal: enthaelt geaenderte oder nicht versionierte Dateien' >&2; exit 128; }",
    );
    let german = [("LC_ALL", "de_DE.UTF-8"), ("LANG", "de_DE.UTF-8")];
    let run = tsk_with_path(&state, &bin, &german, &["clean", "T1"]);
    assert!(
        run.stderr.starts_with("tsk clean: dirty-worktree: "),
        "{run:?}"
    );
    assert!(!removal_mark(&repo).exists());
}

/// tsk can end while git still deletes (a killed terminal, a quit that waited long enough):
/// git finishes on its own, and the next cleanup records it.
#[cfg(unix)]
#[test]
fn a_removal_outlives_the_tsk_that_started_it() {
    let repo = CleanupRepo::new();
    let state = saved_dispatch(&repo);
    let go = repo.root.join("go");
    let bin = git_shim(
        &repo,
        &format!(
            "n=0; while [ ! -e '{}' ]; do n=$((n+1)); [ $n -gt 600 ] && exit 9; sleep 0.05; done",
            go.display()
        ),
    );
    let mut tsk = tsk_command(&state, &bin, &[], &["clean", "T1"])
        .spawn()
        .expect("run tsk");
    wait_until("the removal never started", || removal_mark(&repo).exists());
    tsk.kill().expect("kill tsk");
    tsk.wait().expect("tsk ended");
    assert!(repo.worktree.exists());

    fs::write(&go, "").expect("let git go on");
    wait_until("git stopped with tsk", || !repo.worktree.exists());
    let next = tsk_with_path(&state, &repo.root.join("no-shim"), &[], &["clean", "T1"]);
    assert_eq!(next.code, Some(0), "{next:?}");
}

/// What an agent wrote after the inspection is uncommitted work to git's own check too, and
/// nothing was deleted, so no mark stays to call it a partial removal later.
#[cfg(unix)]
#[test]
fn work_written_just_before_git_removes_the_worktree_is_kept() {
    let repo = CleanupRepo::new();
    let state = saved_dispatch(&repo);
    let bin = git_shim(&repo, "echo late > \"$worktree/late.txt\"");
    let run = tsk_with_path(&state, &bin, &[], &["clean", "T1"]);
    assert_eq!(run.code, Some(1), "{run:?}");
    assert!(
        run.stderr.starts_with("tsk clean: dirty-worktree: "),
        "{run:?}"
    );
    assert!(repo.worktree.join("late.txt").exists() && !removal_mark(&repo).exists());
}

/// A failure that deleted nothing is git's own refusal, in its words, and leaves no mark. Only
/// on Windows does "permission denied" mean that something holds a file open.
#[cfg(unix)]
#[test]
fn a_removal_git_refuses_outright_keeps_its_reason() {
    let repo = CleanupRepo::new();
    let state = saved_dispatch(&repo);
    let bin = git_shim(
        &repo,
        "echo \"error: failed to delete '$worktree': Permission denied\" >&2; exit 255",
    );
    let denied = tsk_with_path(&state, &bin, &[], &["clean", "T1"]);
    assert_eq!(denied.code, Some(1), "{denied:?}");
    assert!(
        denied.stderr.starts_with("tsk clean: host-failed: ")
            && denied.stderr.contains("Permission denied"),
        "{denied:?}"
    );
    assert!(repo.worktree.exists() && !removal_mark(&repo).exists());

    repo.git(&["worktree", "lock", repo.worktree.to_str().unwrap()]);
    let run = tsk_with_path(&state, &repo.root.join("no-shim"), &[], &["clean", "T1"]);
    assert_eq!(run.code, Some(1), "{run:?}");
    assert!(
        run.stderr.starts_with("tsk clean: host-failed: ") && run.stderr.contains("locked"),
        "{run:?}"
    );
    assert!(repo.worktree.exists() && !removal_mark(&repo).exists());
}

/// A task in `repo`'s project for the `implementer` profile, saved in `state`.
#[cfg(unix)]
fn assigned_task(repo: &CleanupRepo, state: &Path, after: &[u64]) {
    fs::write(
        state.join("config.toml"),
        "[agent.implementer]\ncommand = [\"true\"]\n",
    )
    .expect("profiles");
    let store = TaskStore::new(state);
    let mut tasks = store.load().expect("load");
    let id = tasks
        .create_assigned(
            "for the agent",
            None,
            TaskScope::Project {
                path: repo.project.to_string_lossy().into(),
            },
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("task");
    tasks.set_base(id, Some("main".into())).expect("base");
    tasks.set_after_on_create(id, after).expect("after");
    tasks.set_status(id, HumanStatus::Ready).expect("ready");
    store.reload_merge_save(&mut tasks).expect("save");
}

/// A `rex` on PATH that opens tabs, running `on_open` first.
#[cfg(unix)]
fn rex_shim(repo: &CleanupRepo, on_open: &str) -> PathBuf {
    let bin = repo.root.join("bin");
    fs::create_dir_all(&bin).expect("bin");
    stub::write_stub(
        &bin.join("rex"),
        format!(
            "#!/bin/sh\ncase \"$1 $2 $3\" in\n\
             'api call session.new_window') {on_open}\n\
             printf '%s' '{{\"window_id\":\"window:w\",\"block_ids\":[\"block:b\"],\"revision\":1}}' ;;\n\
             *) printf '{{}}' ;;\nesac\n"
        ),
        0o755,
    );
    bin
}

/// `done --clean` has two things to say when the cleanup refuses too: an agent runs with no
/// record of it, and the worktree stayed.
#[cfg(unix)]
#[test]
fn done_with_clean_keeps_a_lost_record_warning_beside_a_cleanup_refusal() {
    let repo = CleanupRepo::new();
    let state = saved_dispatch(&repo);
    assigned_task(&repo, &state, &[1]);
    // The tab opens, and a restore lands before its record does.
    let bin = rex_shim(
        &repo,
        &format!(
            "printf restored > '{}/tsk.json.restore-token'",
            state.display()
        ),
    );
    let run = tsk_with_path(
        &state,
        &bin,
        &[("REX_SESSION", "session:mine")],
        &["status", "T1", "done", "--clean"],
    );
    assert_eq!(run.code, Some(1), "{run:?}");
    assert!(
        run.stderr.contains("tsk status: other-host: "),
        "the cleanup refusal: {run:?}"
    );
    assert!(
        run.stderr
            .contains("T2's agent @implementer is running but its record did not save"),
        "the lost record: {run:?}"
    );
}

/// Git names a hook's repository to everything the hook runs, and that beats `git -C`: an
/// agent's `tsk dispatch` or `tsk clean --merge` there still acts on the task's project.
#[cfg(unix)]
#[test]
fn dispatch_and_merge_from_another_repositorys_hook_act_on_the_project() {
    let repo = CleanupRepo::new();
    let state = saved_dispatch(&repo);
    assigned_task(&repo, &state, &[]);
    let hook = CleanupRepo::new();
    let hook_dir = hook.project.join(".git");
    let hook_env = ("GIT_DIR", hook_dir.to_str().expect("utf-8"));

    let bin = rex_shim(&repo, ":");
    let log = repo.root.join("gh.log");
    stub::write_stub(
        &bin.join("gh"),
        format!(
            "#!/bin/sh\necho \"${{GIT_DIR-unset}}\" >> '{}'\necho 'no pull requests found' >&2; exit 1\n",
            log.display()
        ),
        0o755,
    );
    let dispatched = tsk_with_path(
        &state,
        &bin,
        &[("REX_SESSION", "session:mine"), hook_env],
        &["dispatch", "T2"],
    );
    assert_eq!(dispatched.code, Some(0), "{dispatched:?}");
    assert!(!repo.git(&["branch", "--list", "tsk/t2-*"]).is_empty());
    assert!(hook.git(&["branch", "--list", "tsk/t2-*"]).is_empty());

    let refused = tsk_with_path(&state, &bin, &[hook_env], &["clean", "T1", "--merge"]);
    assert_eq!(refused.code, Some(1), "{refused:?}");
    let seen = fs::read_to_string(&log).expect("gh ran");
    assert!(seen.lines().all(|dir| dir == "unset"), "{seen}");
}

/// Stub `git` and `rex` that keep what a launch made: `made_worktree` runs after git created
/// one, `opened_tab` after Rex opened a tab. `tabs` holds one line per tab opened, and `cwd.<n>`
/// where the agent of the n-th runs; without it, Rex shows one that runs elsewhere.
#[cfg(unix)]
fn launch_shims(repo: &CleanupRepo, made_worktree: &str, opened_tab: &str) -> (PathBuf, PathBuf) {
    let real = std::env::split_paths(&std::env::var_os("PATH").expect("PATH"))
        .map(|dir| dir.join("git"))
        .find(|git| git.is_file())
        .expect("git on PATH");
    let (bin, tabs) = (repo.root.join("bin"), repo.root.join("tabs"));
    fs::create_dir_all(&bin).expect("bin");
    let start = format!(
        "#!/bin/sh\nroot='{}'\ntabs=\"$root/tabs\"\n",
        repo.root.display()
    );
    let git = format!(
        "{start}case \" $* \" in *' worktree add '*) '{0}' \"$@\" || exit\n{made_worktree}\nexit ;; esac\n\
         exec '{0}' \"$@\"\n",
        real.display()
    );
    let rex = format!(
        "{start}case \"$1 $2 $3\" in\n\
         'api call session.new_window') echo tab >> \"$tabs\"\n\
         n=$(($(wc -l < \"$tabs\")))\n\
         printf '%s' \"$4\" | sed 's/.*\"cwd\":\"\\([^\"]*\\)\".*/\\1/' > \"$root/cwd.$n\"\n\
         {opened_tab}\n\
         printf '{{\"window_id\":\"window:%s\",\"block_ids\":[\"block:%s\"],\"revision\":1}}' $n $n ;;\n\
         'session ls --json') printf '{{\"sessions\":[{{\"session_id\":\"session:mine\"}}]}}' ;;\n\
         'block ls -s') n=0; sep=''; printf '{{\"blocks\":['\n\
         [ ! -e \"$tabs\" ] || while read -r _; do n=$((n+1))\n\
         printf '%s{{\"block_id\":\"block:%s\",\"window_id\":\"window:%s\",\"label\":\"t2-implementer\"}}' \
         \"$sep\" $n $n; sep=','; done < \"$tabs\"\n\
         printf ']}}' ;;\n\
         'block call -s') cwd=\"$(cat \"$root/cwd.${{6#block:}}\" 2>/dev/null || echo /)\"\n\
         printf '{{\"foreground\":{{\"pid\":7,\"name\":\"claude\",\"cwd\":\"%s\"}}}}' \"$cwd\" ;;\n\
         *) printf '{{}}' ;;\nesac\n"
    );
    stub::write_stub(&bin.join("git"), git, 0o755);
    stub::write_stub(&bin.join("rex"), rex, 0o755);
    (bin, tabs)
}

/// What the tab does as it opens: the launcher deletes itself, then starts the agent.
#[cfg(unix)]
const LAUNCHER_RUNS: &str = "rm -f \"$root\"/state/launchers/*";

/// Stops the tsk that ran the stub, the first time only.
#[cfg(unix)]
const KILL_ONCE: &str = "[ -e \"$root/killed\" ] || { : > \"$root/killed\"; kill -9 $PPID; }";

/// Worktrees git made for T2.
#[cfg(unix)]
fn worktrees_of_t2(repo: &CleanupRepo) -> usize {
    repo.git(&["worktree", "list", "--porcelain"])
        .matches("branch refs/heads/tsk/t2-")
        .count()
}

/// tsk is killed right after its worktree was made, or its agent's tab opened, before anything
/// was saved. The next dispatch ends with one of each, on the board.
#[cfg(unix)]
#[test]
fn a_dispatch_killed_midway_is_picked_up_by_the_next() {
    let rex = [("REX_SESSION", "session:mine")];
    let runs_then_killed = format!("{LAUNCHER_RUNS}\n{KILL_ONCE}");
    for (made_worktree, opened_tab, said) in [
        (KILL_ONCE, "", "continued in its worktree"),
        ("", runs_then_killed.as_str(), "launched nothing new"),
    ] {
        let repo = CleanupRepo::new();
        let state = saved_dispatch(&repo);
        assigned_task(&repo, &state, &[]);
        let (bin, tabs) = launch_shims(&repo, made_worktree, opened_tab);
        // Another board's T2 has an agent of the same name in this Rex.
        fs::write(&tabs, "tab\n").expect("their tab");
        let dispatch = || tsk_with_path(&state, &bin, &rex, &["dispatch", "T2"]);
        let saved = || {
            let state = TaskStore::new(&state).load().expect("load");
            state.task_by_number(2).expect("T2").clone()
        };

        assert_eq!(dispatch().code, None, "killed");
        assert_eq!(saved().dispatch, None);
        assert_eq!(worktrees_of_t2(&repo), 1);

        let next = dispatch();
        assert_eq!(next.code, Some(0), "{next:?}");
        assert!(next.stderr.contains(said), "{next:?}");
        assert_eq!(worktrees_of_t2(&repo), 1, "{said}");
        let opened = fs::read_to_string(&tabs).expect("tabs");
        assert_eq!(opened, "tab\ntab\n", "{said}: one tab of its own");
        let task = saved();
        assert_eq!(task.status, HumanStatus::Started);
        let record = task.dispatch.expect("recorded");
        assert_eq!(record.session, "session:mine/window:2");
        assert!(Path::new(&record.worktree).is_dir());

        // It is an ordinary dispatch from here on.
        let again = dispatch();
        assert_eq!(again.code, Some(1), "{again:?}");
        assert!(again.stderr.contains("already-dispatched"), "{again:?}");
    }
}

/// Git locks a worktree while it creates it, and goes on after tsk was killed. Half a checkout is
/// no place for an agent.
#[cfg(unix)]
#[test]
fn a_dispatch_waits_for_a_worktree_git_is_still_creating() {
    let rex = [("REX_SESSION", "session:mine")];
    let repo = CleanupRepo::new();
    let state = saved_dispatch(&repo);
    assigned_task(&repo, &state, &[]);
    let (bin, tabs) = launch_shims(&repo, KILL_ONCE, "");
    let dispatch = || tsk_with_path(&state, &bin, &rex, &["dispatch", "T2"]);
    assert_eq!(dispatch().code, None, "killed");
    let listed = repo.git(&["worktree", "list", "--porcelain"]);
    let made = listed
        .split("\n\n")
        .find(|worktree| worktree.contains("branch refs/heads/tsk/t2-"))
        .and_then(|worktree| worktree.lines().next()?.strip_prefix("worktree "))
        .expect("the worktree it made");
    repo.git(&["worktree", "lock", "--reason", "initializing", made]);

    let waits = dispatch();
    assert_eq!(waits.code, Some(1), "{waits:?}");
    assert!(
        waits.stderr.contains("host-failed: git is still creating "),
        "{waits:?}"
    );
    assert!(!tabs.exists(), "no agent");
    repo.git(&["worktree", "unlock", made]);
    let done = dispatch();
    assert_eq!(done.code, Some(0), "{done:?}");
    assert_eq!(worktrees_of_t2(&repo), 1);
}

/// Two dispatches of one task overlap: the first is still opening its agent's tab.
#[cfg(unix)]
#[test]
fn a_dispatch_refuses_while_another_process_launches_the_task() {
    let rex = [("REX_SESSION", "session:mine")];
    let repo = CleanupRepo::new();
    let state = saved_dispatch(&repo);
    assigned_task(&repo, &state, &[]);
    let wait = "i=0; while [ ! -e \"$root/go\" ] && [ $i -lt 300 ]; do sleep 0.1; i=$((i+1)); done";
    let (bin, tabs) = launch_shims(&repo, "", wait);
    let first = tsk_command(&state, &bin, &rex, &["dispatch", "T2"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("run tsk");
    wait_until("the first opens its tab", || tabs.exists());

    let second = tsk_with_path(&state, &bin, &rex, &["dispatch", "T2"]);
    fs::write(repo.root.join("go"), "").expect("go");
    let first = first.wait_with_output().expect("the first");
    assert_eq!(second.code, Some(1), "{second:?}");
    assert!(
        second
            .stderr
            .contains("tsk dispatch: already-dispatched: already being dispatched"),
        "{second:?}"
    );
    assert!(first.status.success(), "{first:?}");
    assert_eq!(fs::read_to_string(&tabs).expect("tabs"), "tab\n");
    assert_eq!(worktrees_of_t2(&repo), 1);
}

/// The interrupted launch's worktree is on no record, and `tsk clean` removes it all the same.
#[cfg(unix)]
#[test]
fn clean_removes_what_a_killed_dispatch_left() {
    let rex = [("REX_SESSION", "session:mine")];
    let repo = CleanupRepo::new();
    let state = saved_dispatch(&repo);
    assigned_task(&repo, &state, &[]);
    let (bin, _) = launch_shims(&repo, KILL_ONCE, "");
    let dispatch = tsk_with_path(&state, &bin, &rex, &["dispatch", "T2"]);
    assert_eq!(dispatch.code, None, "killed");
    assert_eq!(worktrees_of_t2(&repo), 1);

    let clean = tsk_with_path(&state, &bin, &rex, &["clean", "T2"]);
    assert_eq!(clean.code, Some(0), "{clean:?}");
    assert_eq!(worktrees_of_t2(&repo), 0);
    let branches = repo.git(&["branch", "--list", "tsk/t2-*"]);
    assert_eq!(branches, "", "its branch had nothing on it");
}

/// Git refuses a second checkout of a branch. The one the user has it in is theirs: however often
/// the dispatch is tried again, no agent starts there.
#[cfg(unix)]
#[test]
fn a_relaunch_never_moves_into_the_users_own_checkout() {
    let rex = [("REX_SESSION", "session:mine")];
    let repo = CleanupRepo::new();
    repo.commit_files(&[("a.txt", "a")]);
    let state = saved_dispatch(&repo);
    assigned_task(&repo, &state, &[]);
    let (bin, tabs) = launch_shims(&repo, "", "");
    let no_shim = repo.root.join("no-shim");
    for args in [
        &["edit", "T1", "--assignee", "implementer"][..],
        &["clean", "T1"][..],
    ] {
        let run = tsk_with_path(&state, &no_shim, &[], args);
        assert_eq!(run.code, Some(0), "{run:?}");
    }
    repo.git(&["checkout", "-q", "tsk/t1-clean"]);
    for _ in 0..3 {
        let again = tsk_with_path(&state, &bin, &rex, &["dispatch", "T1", "--again"]);
        assert_eq!(again.code, Some(1), "{again:?}");
        assert!(
            again.stderr.contains("host-failed: ") && again.stderr.contains("tsk/t1-clean"),
            "git's own refusal: {again:?}"
        );
    }
    assert!(!tabs.exists(), "no agent anywhere");
    repo.git(&["checkout", "-q", "main"]);
    let again = tsk_with_path(&state, &bin, &rex, &["dispatch", "T1", "--again"]);
    assert_eq!(again.code, Some(0), "{again:?}");
}

/// An interrupted launch's worktree is the one at its path, on its branch while it is made. A
/// folder deleted by hand is gone, though git still lists it.
#[test]
fn a_worktree_is_found_by_the_path_it_was_made_at() {
    use tsk_tui::dispatch::{ListedWorktree, WorktreeBy};
    let repo = CleanupRepo::new();
    let path = fs::canonicalize(&repo.worktree).expect("worktree");
    let find = |path: &Path, branch: Option<&str>| {
        system_host()
            .find_worktree(&repo.project, WorktreeBy { path, branch })
            .expect("git")
    };
    let listed = |locked| {
        Some(ListedWorktree {
            path: path.clone(),
            locked,
            head: Some(repo.git(&["rev-parse", "tsk/t1-clean"]).trim().to_string()),
        })
    };
    let branch = Some("tsk/t1-clean");
    assert_eq!(find(&repo.worktree, branch), listed(false));
    assert_eq!(find(&repo.worktree, None), listed(false));
    assert_eq!(find(&repo.worktree, Some("tsk/t1")), None, "another branch");
    let elsewhere = repo.root.join("elsewhere");
    assert_eq!(find(&elsewhere, branch), None, "the branch alone");
    assert_eq!(find(Path::new(""), branch), None, "no path is known");

    let worktree = repo.worktree.to_str().expect("utf-8");
    repo.git(&["worktree", "lock", worktree]);
    assert_eq!(find(&repo.worktree, branch), listed(true));
    repo.git(&["worktree", "unlock", worktree]);
    fs::remove_dir_all(&repo.worktree).expect("deleted by hand");
    assert!(repo.git(&["worktree", "list"]).contains("tsk/t1-clean"));
    assert_eq!(find(&repo.worktree, branch), None);
    assert_eq!(find(&repo.worktree, None), None);
}

/// A removal can take minutes, and the task is edited meanwhile: the edit stays, and the dispatch
/// is marked cleaned all the same.
#[cfg(unix)]
#[test]
fn clean_marks_a_task_that_was_edited_during_the_removal() {
    let repo = CleanupRepo::new();
    let state = saved_dispatch(&repo);
    let tsk = env!("CARGO_BIN_EXE_tsk");
    let edit = format!("'{tsk}' steps T1 add meanwhile --state-dir \"$root/state\" >/dev/null");
    let bin = git_shim(
        &repo,
        &format!("root='{}'; {edit} || exit 9", repo.root.display()),
    );
    let clean = tsk_with_path(&state, &bin, &[], &["clean", "T1"]);
    assert_eq!(clean.code, Some(0), "{clean:?}");
    let task = task_on_disk(&state);
    assert_eq!(task.steps.len(), 1, "the edit");
    assert!(task.dispatch.expect("record").cleaned, "the mark");
}

/// The task is finished while its agent launches. The receipts say what it is, not what a
/// dispatch usually makes of it.
#[cfg(unix)]
#[test]
fn dispatch_receipts_name_the_status_the_task_kept() {
    for args in [
        &["dispatch", "T2", "--json"][..],
        &["status", "T2", "started", "--json"][..],
    ] {
        let repo = CleanupRepo::new();
        let state = saved_dispatch(&repo);
        assigned_task(&repo, &state, &[]);
        let done = format!(
            "'{}' status T2 done --state-dir \"$root/state\" >/dev/null",
            env!("CARGO_BIN_EXE_tsk")
        );
        let (bin, _) = launch_shims(&repo, "", &done);
        let rex = [("REX_SESSION", "session:mine")];
        let output = tsk_command(&state, &bin, &rex, args)
            .output()
            .expect("run tsk");
        assert!(output.status.success(), "{args:?}: {output:?}");
        let receipt: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("one JSON object");
        assert_eq!(receipt["status"], "done", "{args:?}: {receipt}");
    }
}

/// tsk is killed as it asks Rex for the tab, and none opens. Another board's T2 opens one of the
/// same name later: that is not the agent this task is waiting for.
#[cfg(unix)]
#[test]
fn a_tab_another_board_opened_since_is_never_picked_up() {
    let rex = [("REX_SESSION", "session:mine")];
    let repo = CleanupRepo::new();
    let state = saved_dispatch(&repo);
    assigned_task(&repo, &state, &[]);
    let never_opens =
        "[ -e \"$root/killed\" ] || { : > \"$root/killed\"; rm \"$tabs\"; kill -9 $PPID; }";
    let (bin, tabs) = launch_shims(&repo, "", never_opens);
    let dispatch = || tsk_with_path(&state, &bin, &rex, &["dispatch", "T2"]);
    assert_eq!(dispatch().code, None, "killed");
    fs::write(&tabs, "tab\n").expect("their tab");
    let launchers = || -> Vec<PathBuf> {
        fs::read_dir(state.join("launchers"))
            .expect("launchers")
            .map(|entry| entry.expect("entry").path())
            .collect()
    };
    let first = launchers();
    assert_eq!(first.len(), 1, "never run");

    let early = dispatch();
    assert_eq!(early.code, Some(1), "{early:?}");
    assert!(early.stderr.contains("may still be finishing"), "{early:?}");

    // An hour later.
    let note = fs::read_dir(state.join("launching"))
        .expect("launching")
        .map(|entry| entry.expect("entry").path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "jsonl")
        })
        .expect("a note");
    let aged: String = fs::read_to_string(&note)
        .expect("note")
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let mut value: serde_json::Value = serde_json::from_str(line).expect("a note");
            let at = value["record"]["at"][0].as_u64().expect("seconds");
            value["record"]["at"][0] = (at - 3600).into();
            format!("{value}\n")
        })
        .collect();
    fs::write(&note, aged).expect("age it");
    let next = dispatch();
    assert_eq!(next.code, Some(0), "{next:?}");
    let task = TaskStore::new(&state).load().expect("load");
    let record = task.task_by_number(2).expect("T2").dispatch.clone();
    assert_eq!(record.expect("record").session, "session:mine/window:2");
    assert_eq!(fs::read_to_string(&tabs).expect("tabs"), "tab\ntab\n");
    assert_eq!(worktrees_of_t2(&repo), 1);
    // Should the first tab open after all, it must not run the second one's launcher.
    let second = launchers();
    assert_eq!(second.len(), 1);
    assert_ne!(first, second);
}

/// The agent had started, and its tab was closed before anyone recorded it. Another board's T2 has
/// one of the same name: tsk asks instead of taking it, and starts nothing beside it.
#[cfg(unix)]
#[test]
fn a_tab_whose_agent_runs_elsewhere_is_never_recorded() {
    let rex = [("REX_SESSION", "session:mine")];
    let repo = CleanupRepo::new();
    let state = saved_dispatch(&repo);
    assigned_task(&repo, &state, &[]);
    let closed = format!("{LAUNCHER_RUNS}\nrm \"$tabs\" \"$root\"/cwd.*\n{KILL_ONCE}");
    let (bin, tabs) = launch_shims(&repo, "", &closed);
    let dispatch = || tsk_with_path(&state, &bin, &rex, &["dispatch", "T2"]);
    assert_eq!(dispatch().code, None, "killed");
    fs::write(&tabs, "tab\n").expect("their tab");

    let refused = dispatch();
    assert_eq!(refused.code, Some(1), "{refused:?}");
    let said = "opened the rex tab labelled t2-implementer (session:mine/window:1)";
    assert!(refused.stderr.contains(said), "{refused:?}");
    let task = TaskStore::new(&state).load().expect("load");
    assert_eq!(task.task_by_number(2).expect("T2").dispatch, None);
    assert_eq!(fs::read_to_string(&tabs).expect("tabs"), "tab\n");
}

#[test]
fn show_prompt_handles_no_remote_global_git_config_and_pull_request_mode() {
    let dir = std::env::temp_dir().join(format!(
        "tsk-show-prompt-pr-mode-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let state = dir.join("state");
    let repo = dir.join("repo");
    let global_cfg = dir.join("global.gitconfig");
    fs::create_dir_all(&state).expect("state");
    fs::create_dir_all(&repo).expect("repo");
    // A global remote address must never make a local-only repository look remote.
    fs::write(
        &global_cfg,
        "[remote \"global\"]\n\turl = https://example.com/global/app.git\n",
    )
    .expect("global gitconfig");

    let git_in = |args: &[&str]| {
        let output = tsk_tui::process::git_command(&repo)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &global_cfg)
            .args(args)
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git_in(&["init", "-q", "-b", "main"]);
    git_in(&["config", "user.email", "test@example.com"]);
    git_in(&["config", "user.name", "test"]);
    git_in(&["commit", "-q", "--allow-empty", "-m", "initial"]);

    let repo_canonical = repo.canonicalize().expect("canonical");
    let repo_str = repo_canonical.to_string_lossy().into_owned();
    let config_path = state.join("config.toml");
    let write_config = |extra: &str| {
        fs::write(
            &config_path,
            format!("{extra}[agent.implementer]\ncommand = [\"runner\"]\n"),
        )
        .expect("config");
    };
    write_config("");

    let store = TaskStore::new(&state);
    let mut domain = DomainState::new();
    let id = domain
        .create_assigned(
            "Local workflow",
            None,
            TaskScope::Project {
                path: repo_str.clone(),
            },
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("create");
    domain.assign_numbers_for_persistence();
    domain.set_base(id, Some("main".into())).expect("base");
    store.save(&domain).expect("save");
    let before = fs::read(state.join("tsk.json")).expect("before");

    let show_prompt = || {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_tsk"))
            .env(tsk_tui::git_base::STRETCH_DEADLINES_ENV, "1")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &global_cfg)
            .args([
                "dispatch",
                "T1",
                "--show-prompt",
                "--base",
                "main",
                "--state-dir",
                state.to_str().expect("utf-8"),
            ])
            .output()
            .expect("tsk");
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("utf-8")
    };

    // 1. No local remote (even with GIT_CONFIG_GLOBAL defining a remote) -> commits only.
    let no_remote = show_prompt();
    assert!(
        no_remote.contains(
            "Commit your work on tsk/t1-local-workflow. Do not push it or open a pull request"
        ),
        "{no_remote}"
    );
    assert!(
        !no_remote.contains("Push and open a pull request into"),
        "{no_remote}"
    );

    // 2. Add a local remote -> auto asks for a pull request.
    git_in(&["remote", "add", "origin", "https://example.com/a/app.git"]);
    let with_remote = show_prompt();
    assert!(
        with_remote.contains("Push and open a pull request into main"),
        "{with_remote}"
    );

    // 3. `[dispatch] pull_request = "off"` -> commits only even with a remote.
    write_config("[dispatch]\npull_request = \"off\"\n");
    let dispatch_off = show_prompt();
    assert!(
        dispatch_off.contains("Do not push it or open a pull request"),
        "{dispatch_off}"
    );

    // 4. `[project."<repo>"] pull_request = "auto"` overrides `[dispatch] pull_request = "off"`.
    let repo_toml = repo_str.replace('\\', "\\\\").replace('"', "\\\"");
    write_config(&format!(
        "[dispatch]\npull_request = \"off\"\n[project.\"{repo_toml}\"]\npull_request = \"auto\"\n"
    ));
    let project_auto = show_prompt();
    assert!(
        project_auto.contains("Push and open a pull request into main"),
        "{project_auto}"
    );

    // 5. Custom prompt is sent verbatim regardless of `pull_request = "off"`.
    write_config("[dispatch]\npull_request = \"off\"\nprompt = \"Custom for T{number}.\"\n");
    let custom = show_prompt();
    assert!(custom.ends_with("prompt:\nCustom for T1.\n"), "{custom}");

    assert_eq!(fs::read(state.join("tsk.json")).expect("after"), before);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn show_prompt_without_base_uses_head_only_in_committed_remote_less_repos() {
    let dir = std::env::temp_dir().join(format!(
        "tsk-cli-local-head-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let state = dir.join("state");
    let repo = dir.join("repo");
    let unborn = dir.join("unborn");
    let global_origin = dir.join("global-origin");
    let global_cfg = dir.join("global.gitconfig");
    fs::create_dir_all(&state).expect("mkdir state");
    fs::create_dir_all(&repo).expect("mkdir repo");
    fs::create_dir_all(&unborn).expect("mkdir unborn");
    fs::create_dir_all(&global_origin).expect("mkdir global-origin");
    fs::write(&global_cfg, "").expect("empty global gitconfig");

    let git_in = |cwd: &Path, args: &[&str]| {
        let out = tsk_tui::process::git_command(cwd)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &global_cfg)
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git_in(&global_origin, &["init", "-q", "-b", "foreign"]);
    git_in(
        &global_origin,
        &["config", "user.email", "test@example.com"],
    );
    git_in(&global_origin, &["config", "user.name", "test"]);
    git_in(
        &global_origin,
        &["commit", "-q", "--allow-empty", "-m", "foreign"],
    );
    // A global `origin` remote with a reachable repo and tracking refspec must never be
    // fetched for a local-only repository or override its checked-out branch.
    let global_origin_url = global_origin.to_string_lossy().replace('\\', "/");
    fs::write(
        &global_cfg,
        format!(
            "[remote \"origin\"]\n\turl = {global_origin_url}\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n"
        ),
    )
    .expect("global gitconfig");

    git_in(&repo, &["init", "-q", "-b", "trunk"]);
    git_in(&repo, &["config", "user.email", "test@example.com"]);
    git_in(&repo, &["config", "user.name", "test"]);
    git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "initial"]);
    git_in(&unborn, &["init", "-q", "-b", "main"]);

    fs::write(
        state.join("config.toml"),
        "[agent.implementer]\ncommand = [\"runner\"]\n",
    )
    .expect("config");

    let repo_str = repo
        .canonicalize()
        .expect("canonical")
        .to_string_lossy()
        .into_owned();
    let unborn_str = unborn
        .canonicalize()
        .expect("canonical unborn")
        .to_string_lossy()
        .into_owned();
    let store = TaskStore::new(&state);
    let mut domain = DomainState::new();
    domain
        .create_assigned(
            "Local repo task",
            None,
            TaskScope::Project { path: repo_str },
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("create T1");
    domain
        .create_assigned(
            "Unborn repo task",
            None,
            TaskScope::Project { path: unborn_str },
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("create T2");
    domain.assign_numbers_for_persistence();
    store.save(&domain).expect("save");

    let run_show = |task: &str| {
        std::process::Command::new(env!("CARGO_BIN_EXE_tsk"))
            .env(tsk_tui::git_base::STRETCH_DEADLINES_ENV, "1")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &global_cfg)
            .args([
                "dispatch",
                task,
                "--show-prompt",
                "--state-dir",
                state.to_str().expect("utf-8"),
            ])
            .output()
            .expect("tsk")
    };

    // 1. Committed remote-less repo: resolves HEAD without --base and omits PR instructions.
    let ok = run_show("T1");
    assert!(
        ok.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let stdout = String::from_utf8(ok.stdout).expect("utf-8");
    assert!(
        stdout.contains("on branch tsk/t1-local-repo-task, based on trunk."),
        "{stdout}"
    );
    assert!(
        stdout.contains("Do not push it or open a pull request"),
        "{stdout}"
    );
    assert!(
        !repo.join(".git").join("FETCH_HEAD").exists(),
        "global origin remote must never be fetched for a local-only repository"
    );

    // 2. Detached HEAD refuses with no-default-base.
    git_in(&repo, &["checkout", "--detach", "-q", "HEAD"]);
    let detached = run_show("T1");
    assert_eq!(detached.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&detached.stderr).starts_with("tsk dispatch: no-default-base:"),
        "{}",
        String::from_utf8_lossy(&detached.stderr)
    );

    // 3. Reattached HEAD with any remote configured refuses with no-default-base.
    git_in(&repo, &["checkout", "-q", "trunk"]);
    git_in(
        &repo,
        &["remote", "add", "upstream", "https://example.invalid/r.git"],
    );
    let with_remote = run_show("T1");
    assert_eq!(with_remote.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&with_remote.stderr).starts_with("tsk dispatch: no-default-base:"),
        "{}",
        String::from_utf8_lossy(&with_remote.stderr)
    );

    // 4. Unborn HEAD refuses with no-default-base.
    let empty = run_show("T2");
    assert_eq!(empty.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&empty.stderr).starts_with("tsk dispatch: no-default-base:"),
        "{}",
        String::from_utf8_lossy(&empty.stderr)
    );

    let _ = fs::remove_dir_all(&dir);
}
