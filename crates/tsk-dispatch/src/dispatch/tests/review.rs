//! Reviewer launch (`ctrl+w`) tests across Herdr/Rex and Unix/Windows.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use super::super::review::{
    check_review_launch, is_review_label, review_label, same_worktree_dir_on, ReviewLaunch,
    ReviewLaunchError, ReviewLaunchRequest, ReviewPane, ReviewPaneState,
};
use super::super::rex;
use super::super::{
    AgentNaming, CreatedWorktree, DispatchHost, HostKind, HostPlatform, RootPaneError,
};
use crate::agents::{AgentProfiles, ConfigDocument};
use crate::domain::{
    AgentHost, BlockOn, Dispatch, DomainState, HumanStatus, ProvenanceOrigin, ReviewDraft, Task,
    TaskScope,
};

/// The launch of a task whose project is the directory its scope names.
fn launch_reviewer_with_host(
    task: &Task,
    profiles: &AgentProfiles,
    project_archived: bool,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<ReviewLaunch, ReviewLaunchError> {
    let project = match &task.scope {
        TaskScope::Project { path } => Some(Path::new(path)),
        TaskScope::Global => None,
    };
    super::super::review::launch_reviewer_with_host(
        task,
        profiles,
        project,
        project_archived,
        host_kind,
        host,
    )
}

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "tsk-review-test-{label}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("mkdir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OpenedPane {
    workspace_id: String,
    builder_agent: Option<String>,
    label: String,
    cwd: PathBuf,
    command: Option<Vec<String>>,
}

#[derive(Default)]
struct ReviewHost {
    platform: Option<HostPlatform>,
    rex: bool,
    state_dir: Option<String>,
    powershell: Option<Result<PathBuf, String>>,
    batch_only: Option<PathBuf>,
    existing_pane: Option<Result<Option<ReviewPane>, RootPaneError>>,
    open_result: Option<Result<String, RootPaneError>>,
    replace_result: Option<Result<(String, Option<String>), String>>,
    fail_write: Option<String>,
    fail_run: Option<String>,
    launcher_pending: std::cell::Cell<bool>,
    clear_pending_on_lookup: bool,
    launchers: Vec<(String, String)>,
    removed_launchers: Vec<String>,
    opened: Vec<OpenedPane>,
    replaced: Vec<(String, String, PathBuf, Vec<String>)>,
    runs: Vec<(String, String)>,
    closed_panes: Vec<String>,
    order: Vec<&'static str>,
}

impl DispatchHost for ReviewHost {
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
        Err("unused".into())
    }
    fn root_pane(&mut self, _: &str) -> Result<String, RootPaneError> {
        Err(RootPaneError::Failed("unused".into()))
    }
    fn run_in_pane(&mut self, pane_id: &str, command: &str) -> Result<(), String> {
        self.order.push("run");
        self.runs.push((pane_id.to_string(), command.to_string()));
        match &self.fail_run {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }
    fn launches_as_command(&self) -> bool {
        self.rex
    }
    fn platform(&self) -> HostPlatform {
        self.platform.unwrap_or(HostPlatform::Unix)
    }
    fn launcher_path(&self, workspace_id: &str) -> Result<PathBuf, String> {
        let dir = self.state_dir.as_deref().unwrap_or(match self.platform() {
            HostPlatform::Unix => "/tsk",
            HostPlatform::Windows => r"C:\Users\Some One\tsk",
        });
        let ext = match self.platform() {
            HostPlatform::Unix => "sh",
            HostPlatform::Windows => "ps1",
        };
        let safe: String = workspace_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let sep = match self.platform() {
            HostPlatform::Unix => "/",
            HostPlatform::Windows => r"\",
        };
        Ok(PathBuf::from(format!(
            "{dir}{sep}launchers{sep}dispatch-{safe}.{ext}"
        )))
    }
    fn write_launcher(&mut self, workspace_id: &str, script: &str) -> Result<PathBuf, String> {
        self.order.push("write");
        if let Some(error) = &self.fail_write {
            return Err(error.clone());
        }
        let path = self.launcher_path(workspace_id)?;
        self.launchers
            .push((workspace_id.to_string(), script.to_string()));
        Ok(path)
    }
    fn launcher_pending(&self, _: &str) -> bool {
        self.launcher_pending.get()
    }
    fn remove_launcher(&mut self, workspace_id: &str) {
        self.order.push("remove_launcher");
        self.removed_launchers.push(workspace_id.to_string());
    }
    fn powershell_path(&self) -> Result<PathBuf, String> {
        self.powershell.clone().unwrap_or_else(|| {
            Ok(PathBuf::from(
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
            ))
        })
    }
    fn batch_only_program(&self, _: &str, _: &BTreeMap<String, String>) -> Option<PathBuf> {
        self.batch_only.clone()
    }
    fn labelled_review_pane(
        &mut self,
        _: &Dispatch,
        _: &str,
    ) -> Result<Option<ReviewPane>, RootPaneError> {
        if self.clear_pending_on_lookup {
            self.launcher_pending.set(false);
        }
        self.existing_pane.clone().unwrap_or(Ok(None))
    }
    fn open_review_pane_beside(
        &mut self,
        workspace_id: &str,
        builder_agent: Option<&str>,
        label: &str,
        cwd: &Path,
        command: Option<&[String]>,
    ) -> Result<String, RootPaneError> {
        self.order.push("open");
        self.opened.push(OpenedPane {
            workspace_id: workspace_id.to_string(),
            builder_agent: builder_agent.map(str::to_string),
            label: label.to_string(),
            cwd: cwd.to_path_buf(),
            command: command.map(<[String]>::to_vec),
        });
        self.open_result.clone().unwrap_or_else(|| {
            Ok(if self.rex {
                "session:s1/block:rev".to_string()
            } else {
                "w9:p2".to_string()
            })
        })
    }
    fn replace_agent_pane(
        &mut self,
        pane_id: &str,
        label: &str,
        worktree: &Path,
        command: &[String],
    ) -> Result<(String, Option<String>), String> {
        self.order.push("replace");
        self.replaced.push((
            pane_id.to_string(),
            label.to_string(),
            worktree.to_path_buf(),
            command.to_vec(),
        ));
        self.replace_result
            .clone()
            .unwrap_or_else(|| Ok(("session:s1/block:rev2".to_string(), None)))
    }
    fn close_review_pane(&mut self, pane_id: &str) -> Result<(), String> {
        self.order.push("close");
        self.closed_panes.push(pane_id.to_string());
        Ok(())
    }
}

fn profiles(toml: &str) -> AgentProfiles {
    ConfigDocument::parse(toml)
        .agent_profiles()
        .expect("profiles")
}

fn review_task(worktree: &Path, host: AgentHost, on: BlockOn) -> Task {
    let mut state = DomainState::new();
    let id = state
        .create(
            "Fix login bug",
            Some("Brief notes".to_string()),
            TaskScope::Project {
                path: "/repos/app".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    state.assign(id, Some("claude".into())).expect("assign");
    state
        .record_dispatch(
            id,
            Dispatch {
                argv: vec!["claude".into()],
                worktree: worktree.to_string_lossy().into_owned(),
                branch: "tsk/t1-fix-login".into(),
                base: Some("main".into()),
                base_ref: Some("refs/remotes/origin/main".into()),
                base_commit: Some("abc123".into()),
                base_remote: Some("origin".into()),
                host,
                session: match host {
                    AgentHost::Herdr => "w9".into(),
                    AgentHost::Rex => "session:s1/window:w1".into(),
                },
                at: SystemTime::UNIX_EPOCH,
                cleaned: false,
                env: None,
                operation_id: None,
            },
        )
        .expect("dispatch");
    state
        .review(
            id,
            ReviewDraft::from_input(Some("done"), &["check 1".into()], None, on).expect("draft"),
            "claude",
        )
        .expect("review");
    state.assign_numbers_for_persistence();
    state.get(id).expect("task").clone()
}

#[test]
fn review_labels_never_collide_with_builder_labels() {
    assert_eq!(review_label(12, "pi"), "review-t12-pi");
    assert!(!review_label(12, "pi").contains('_'));
    assert_eq!(
        review_label(12, "review-strict"),
        "review-t12-review-strict"
    );
    assert!(!review_label(12, "review-strict").contains('_'));

    let dotted = review_label(12, "review.strict");
    assert!(dotted.contains('_'), "{dotted}");
    assert_ne!(dotted, review_label(12, "review-strict"));
    let (_, hex) = dotted.split_once('_').expect("underscore hash");
    assert_eq!(hex.len(), 6, "{dotted}");
    assert_ne!(dotted, review_label(12, &format!("review-strict-{hex}")));

    assert_ne!(
        review_label(12, "very-long-reviewer-profile-name-alpha"),
        review_label(12, "very-long-reviewer-profile-name-beta")
    );
    assert!(is_review_label("review-t12-pi"));
    assert!(is_review_label("review-t1234-review-strict"));
    assert!(is_review_label("review-t12-review-strict_abcdef"));
    assert!(is_review_label("review-t18446744073709551615_abc"));
    assert!(is_review_label("review-t12"));
    assert!(!is_review_label("t12-pi"));
    assert!(!is_review_label("review-t-pi"));
    assert!(!is_review_label("review-t12-"));
    assert!(!is_review_label("review-t12_"));
    assert!(!is_review_label("review-tx-pi"));
    assert!(!is_review_label("review-tx_abc"));
    assert!(!rex::is_agent_label("review-t12-pi"));
    assert!(!rex::is_agent_label("review-t12_abc"));
    assert!(!rex::is_agent_label("review-t12"));

    // Dotted and over-32-character profiles stay valid, <= 32 chars, with `_`, no `.` or trailing `-`.
    for (num, name) in [
        (12, "review.strict"),
        (12, "very.long.reviewer.profile.name.exceeding.cap"),
        (12, "very-long-reviewer-profile-name-alpha"),
        (12, "very-long-reviewer-profile-name-beta"),
        (12, "12345678901234567890.extra"),
        (12, "...---..."),
        (u64::MAX, "pi"),
        (u64::MAX, "codex"),
        (u64::MAX, "..."),
    ] {
        let label = review_label(num, name);
        assert!(label.len() <= 32, "{num} {name} -> {label:?}");
        assert!(!label.contains('.'), "{num} {name} -> {label:?}");
        assert!(!label.ends_with('-'), "{num} {name} -> {label:?}");
        assert!(is_review_label(&label), "{num} {name} -> {label:?}");
        assert!(!rex::is_agent_label(&label), "{num} {name} -> {label:?}");
    }
    // Short dot-free u64::MAX stays verbatim (31 chars <= 32); longer names keep distinct `_<hex>` suffixes.
    let max_pi = review_label(u64::MAX, "pi");
    let max_codex = review_label(u64::MAX, "codex");
    let max_gemini = review_label(u64::MAX, "gemini");
    assert_eq!(max_pi, "review-t18446744073709551615-pi");
    assert!(max_codex.contains('_'), "{max_codex}");
    assert!(max_gemini.contains('_'), "{max_gemini}");
    assert_ne!(max_codex, max_gemini);
    assert_ne!(max_pi, max_codex);
    assert_ne!(max_pi, max_gemini);
}

#[test]
fn a_reviewer_launch_renders_the_tasks_artifacts() {
    let wt = TempDir::new("artifacts");
    let mut task = review_task(wt.path(), AgentHost::Herdr, BlockOn::Agent("pi".into()));
    let mut state = DomainState::new();
    let id = state
        .create(
            "Refs",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    state
        .add_artifact(id, "https://example.com/pull/42", Some("PR #42"), 0, "you")
        .expect("add");
    task.artifacts = state.get(id).expect("task").artifacts.clone();
    let profs = profiles("[agent.pi]\ncommand = [\"pi\", \"--refs={artifacts}\"]\n");
    let mut host = ReviewHost::default();
    launch_reviewer_with_host(&task, &profs, false, HostKind::Herdr, &mut host).expect("launch");
    let script = &host.launchers[0].1;
    assert!(
        script.contains("--refs=- PR #42: https://example.com/pull/42"),
        "{script}"
    );
}

#[test]
fn herdr_unix_launches_distinct_reviewer_pane_ignoring_builder_prompts() {
    let wt = TempDir::new("herdr-unix");
    let task = review_task(wt.path(), AgentHost::Herdr, BlockOn::Agent("pi".into()));
    let profs = profiles(
        r#"
[dispatch]
prompt = "GLOBAL BUILDER PROMPT"

[project."/repos/app"]
review_on = "coordinator"
prompt_append = "PROJECT APPEND"

[agent.pi]
command = ["pi", "--model", "test"]
prompt_append = "AGENT APPEND"
[agent.pi.env]
MY_FLAG = "1"
"#,
    );
    let mut host = ReviewHost::default();
    let launched =
        launch_reviewer_with_host(&task, &profs, false, HostKind::Herdr, &mut host).expect("ok");

    assert_eq!(launched.reviewer, "pi");
    assert_eq!(launched.label, "review-t1-pi");
    assert!(!launched.reused);
    assert_eq!(launched.warning, None);
    assert_eq!(
        launched.naming,
        Some(AgentNaming {
            pane_id: "w9:p2".into(),
            name: "review-t1-pi".into(),
        })
    );
    assert_eq!(host.order, ["open", "write", "run"]);
    assert_eq!(host.opened[0].workspace_id, "w9");
    assert_eq!(host.opened[0].builder_agent.as_deref(), Some("t1-claude"));
    assert_eq!(host.opened[0].label, "review-t1-pi");
    assert_eq!(host.opened[0].cwd, wt.path());
    assert_eq!(host.opened[0].command, None);
    assert_eq!(host.launchers[0].0, "review-w9--pi");
    let script = &host.launchers[0].1;
    assert!(script.contains("export 'TSK_AGENT'='pi'"), "{script}");
    assert!(script.contains("export 'MY_FLAG'='1'"), "{script}");
    // The worker guide says to start the task and set it to review, which a reviewer must not.
    assert!(!script.contains("tsk guide"), "{script}");
    assert!(
        script.contains("tsk checks 1 set 1=passed 2=failed"),
        "{script}"
    );
    assert!(
        script.contains("tsk list 1 --json --compact --include last-closed"),
        "{script}"
    );
    assert!(script.contains("git diff origin/main...HEAD"), "{script}");
    assert!(script.contains("tsk edit 1 --on coordinator"), "{script}");
    for forbidden in ["GLOBAL BUILDER PROMPT", "PROJECT APPEND", "AGENT APPEND"] {
        assert!(!script.contains(forbidden), "{forbidden} leaked: {script}");
    }

    // Also verify `[dispatch] prompt_append`, `[project] prompt`, and `[agent] prompt` are ignored.
    let profs_prompt = profiles(
        r#"
[dispatch]
prompt_append = "GLOBAL APPEND"

[project."/repos/app"]
prompt = "PROJECT BUILDER PROMPT"

[agent.pi]
command = ["pi"]
prompt = "AGENT BUILDER PROMPT"
"#,
    );
    let mut host_prompt = ReviewHost::default();
    launch_reviewer_with_host(
        &task,
        &profs_prompt,
        false,
        HostKind::Herdr,
        &mut host_prompt,
    )
    .expect("ok");
    let script_prompt = &host_prompt.launchers[0].1;
    for forbidden in [
        "GLOBAL APPEND",
        "PROJECT BUILDER PROMPT",
        "AGENT BUILDER PROMPT",
    ] {
        assert!(
            !script_prompt.contains(forbidden),
            "{forbidden} leaked: {script_prompt}"
        );
    }
    assert_eq!(
        host.runs[0],
        (
            "w9:p2".into(),
            "/bin/sh \"/tsk/launchers/dispatch-review-w9--pi.sh\"".into()
        )
    );
}

/// Its settings are under a directory, and its key is none.
#[test]
fn a_neutral_projects_review_on_is_the_one_of_its_checkout_here() {
    let wt = TempDir::new("neutral");
    let mut state = DomainState::new();
    let key = state.add_neutral_project("App").expect("project");
    let checkout = state.add_checkout(&key, None, "/repos/app");
    checkout.expect("checkout");
    let mut task = review_task(wt.path(), AgentHost::Herdr, BlockOn::Agent("pi".into()));
    task.scope = TaskScope::Project { path: key };
    let profs = profiles(
        "[project.\"/repos/app\"]\nreview_on = \"coordinator\"\n[agent.pi]\ncommand = [\"pi\"]\n",
    );
    let eligible = check_review_launch(&task, &profs, false, HostKind::Herdr).expect("eligible");
    let request = ReviewLaunchRequest::new(&state, &task, &eligible, profs, HostKind::Herdr);
    let mut host = ReviewHost::default();
    let job = host.begin_review_launch(request);
    job.take().expect("landed").expect("launched");
    let script = &host.launchers[0].1;
    assert!(script.contains("tsk edit 1 --on coordinator"), "{script}");
}

#[test]
fn self_handback_guard_and_empty_base_render_cleanly() {
    let wt = TempDir::new("self-handback");
    let mut task = review_task(wt.path(), AgentHost::Herdr, BlockOn::Agent("pi".into()));
    let record = task.dispatch.as_mut().expect("record");
    record.base = None;
    record.base_ref = None;
    let profs = profiles(
        r#"
[project."/repos/app"]
review_on = "pi"
[agent.pi]
command = ["pi"]
"#,
    );
    let mut host = ReviewHost::default();
    launch_reviewer_with_host(&task, &profs, false, HostKind::Herdr, &mut host).expect("ok");
    let script = &host.launchers[0].1;
    assert!(
        script.contains("tsk edit 1 --on you"),
        "self review_on must fall back to you: {script}"
    );
    assert!(!script.contains("based on"), "{script}");
    assert!(!script.contains("git diff"), "{script}");
}

#[test]
fn herdr_windows_validates_and_launches_powershell_script() {
    let wt = TempDir::new("herdr-win");
    let task = review_task(wt.path(), AgentHost::Herdr, BlockOn::Agent("pi".into()));
    let profs = profiles("[agent.pi]\ncommand = [\"pi\"]\n");

    // Unsafe state dir refused before opening any pane or writing any launcher.
    let mut host = ReviewHost {
        platform: Some(HostPlatform::Windows),
        state_dir: Some(r"C:\Users\bad$dir\tsk".into()),
        ..ReviewHost::default()
    };
    let err = launch_reviewer_with_host(&task, &profs, false, HostKind::Herdr, &mut host)
        .expect_err("unsafe state dir");
    assert!(
        matches!(err, ReviewLaunchError::UnsafeStateDir(_)),
        "{err:?}"
    );
    assert!(host.opened.is_empty() && host.launchers.is_empty());

    // Batch-only program refused before opening any pane or writing any launcher.
    let mut host = ReviewHost {
        platform: Some(HostPlatform::Windows),
        batch_only: Some(PathBuf::from(r"C:\npm\pi.cmd")),
        ..ReviewHost::default()
    };
    let err = launch_reviewer_with_host(&task, &profs, false, HostKind::Herdr, &mut host)
        .expect_err("batch only");
    assert!(matches!(err, ReviewLaunchError::AgentConfig(_)), "{err:?}");
    assert!(host.opened.is_empty() && host.launchers.is_empty());

    // Missing PowerShell refused before opening any pane or writing any launcher.
    let mut host = ReviewHost {
        platform: Some(HostPlatform::Windows),
        powershell: Some(Err("no powershell".into())),
        ..ReviewHost::default()
    };
    let err = launch_reviewer_with_host(&task, &profs, false, HostKind::Herdr, &mut host)
        .expect_err("no powershell");
    assert!(
        matches!(err, ReviewLaunchError::UnsupportedPlatform(_)),
        "{err:?}"
    );
    assert!(host.opened.is_empty() && host.launchers.is_empty());

    // Valid Windows Herdr launch.
    let mut host = ReviewHost {
        platform: Some(HostPlatform::Windows),
        ..ReviewHost::default()
    };
    let launched =
        launch_reviewer_with_host(&task, &profs, false, HostKind::Herdr, &mut host).expect("ok");
    assert!(launched.naming.is_some());
    assert_eq!(host.order, ["open", "write", "run"]);
    assert!(host.launchers[0].1.contains("TskProgram"), "ps1 prelude");
    assert!(
        host.runs[0]
            .1
            .starts_with("C:/Windows/System32/WindowsPowerShell/v1.0/powershell.exe -NoProfile -ExecutionPolicy Bypass -File \"C:/Users/Some One/tsk/launchers/dispatch-review-w9--pi.ps1\""),
        "{}",
        host.runs[0].1
    );
}

#[test]
fn rex_unix_and_windows_handle_new_reuse_exited_busy_and_moved_panes() {
    let wt = TempDir::new("rex");
    let other = TempDir::new("rex-other");
    let task = review_task(wt.path(), AgentHost::Rex, BlockOn::Agent("pi".into()));
    let profs = profiles("[agent.pi]\ncommand = [\"pi\"]\n");

    // Rex Unix new pane: writes launcher first, passes command directly, no Herdr naming.
    let mut host = ReviewHost {
        rex: true,
        ..ReviewHost::default()
    };
    let launched =
        launch_reviewer_with_host(&task, &profs, false, HostKind::Rex, &mut host).expect("ok");
    assert_eq!(launched.naming, None);
    assert!(!launched.reused);
    assert_eq!(host.order, ["write", "open"]);
    assert_eq!(
        host.opened[0].command,
        Some(vec![
            "/bin/sh".into(),
            "/tsk/launchers/dispatch-review-session_s1_window_w1--pi.sh".into(),
        ])
    );

    // Rex Windows new pane: passes powershell command directly and refuses unsafe state dir.
    let mut bad_win = ReviewHost {
        rex: true,
        platform: Some(HostPlatform::Windows),
        state_dir: Some(r"C:\bad%dir\tsk".into()),
        ..ReviewHost::default()
    };
    assert!(matches!(
        launch_reviewer_with_host(&task, &profs, false, HostKind::Rex, &mut bad_win),
        Err(ReviewLaunchError::UnsafeStateDir(_))
    ));
    assert!(bad_win.opened.is_empty() && bad_win.launchers.is_empty());

    let mut win_rex = ReviewHost {
        rex: true,
        platform: Some(HostPlatform::Windows),
        ..ReviewHost::default()
    };
    let launched =
        launch_reviewer_with_host(&task, &profs, false, HostKind::Rex, &mut win_rex).expect("ok");
    assert_eq!(launched.naming, None);
    assert_eq!(
        win_rex.opened[0].command,
        Some(vec![
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".into(),
            "-NoProfile".into(),
            "-ExecutionPolicy".into(),
            "Bypass".into(),
            "-File".into(),
            r"C:\Users\Some One\tsk\launchers\dispatch-review-session_s1_window_w1--pi.ps1".into(),
        ])
    );

    // Exited Rex pane: replace_agent_pane, propagates warning note.
    let mut exited = ReviewHost {
        rex: true,
        existing_pane: Some(Ok(Some(ReviewPane {
            pane_id: "session:s1/block:old".into(),
            state: ReviewPaneState::Exited,
        }))),
        replace_result: Some(Ok((
            "session:s1/block:new".into(),
            Some("old block stayed open".into()),
        ))),
        ..ReviewHost::default()
    };
    let launched =
        launch_reviewer_with_host(&task, &profs, false, HostKind::Rex, &mut exited).expect("ok");
    assert!(launched.reused);
    assert_eq!(launched.pane_id, "session:s1/block:new");
    assert!(launched
        .launched_message(1)
        .contains("old block stayed open"));
    assert_eq!(exited.order, ["write", "replace"]);

    // Shell inside worktree: types launch line into reused pane.
    let mut shell = ReviewHost {
        rex: true,
        existing_pane: Some(Ok(Some(ReviewPane {
            pane_id: "session:s1/block:sh".into(),
            state: ReviewPaneState::Shell {
                cwd: Some(wt.path().to_path_buf()),
            },
        }))),
        ..ReviewHost::default()
    };
    let launched =
        launch_reviewer_with_host(&task, &profs, false, HostKind::Rex, &mut shell).expect("ok");
    assert!(launched.reused);
    assert_eq!(launched.naming, None);
    assert_eq!(shell.order, ["write", "run"]);

    // Busy -> AlreadyRunning.
    let mut busy = ReviewHost {
        rex: true,
        existing_pane: Some(Ok(Some(ReviewPane {
            pane_id: "session:s1/block:busy".into(),
            state: ReviewPaneState::Busy,
        }))),
        ..ReviewHost::default()
    };
    assert_eq!(
        launch_reviewer_with_host(&task, &profs, false, HostKind::Rex, &mut busy),
        Err(ReviewLaunchError::AlreadyRunning("review-t1-pi".into()))
    );

    // Shell with None cwd or wrong cwd -> PaneMoved.
    for cwd in [None, Some(other.path().to_path_buf())] {
        let mut moved = ReviewHost {
            rex: true,
            existing_pane: Some(Ok(Some(ReviewPane {
                pane_id: "session:s1/block:sh".into(),
                state: ReviewPaneState::Shell { cwd },
            }))),
            ..ReviewHost::default()
        };
        assert_eq!(
            launch_reviewer_with_host(&task, &profs, false, HostKind::Rex, &mut moved),
            Err(ReviewLaunchError::PaneMoved("review-t1-pi".into()))
        );
        assert!(moved.launchers.is_empty() && moved.runs.is_empty());
    }

    let herdr_task = review_task(wt.path(), AgentHost::Herdr, BlockOn::Agent("pi".into()));
    let mut unconfirmed = ReviewHost {
        existing_pane: Some(Ok(Some(ReviewPane {
            pane_id: "w9:p2".into(),
            state: ReviewPaneState::Unconfirmed,
        }))),
        ..ReviewHost::default()
    };
    let err = launch_reviewer_with_host(
        &herdr_task,
        &profs,
        false,
        HostKind::Herdr,
        &mut unconfirmed,
    )
    .expect_err("unconfirmed pane");
    assert_eq!(
        err,
        ReviewLaunchError::CloseToRelaunch("review-t1-pi".into())
    );
    assert_eq!(
        err.message(1),
        "reviewer pane review-t1-pi is still open; close it to relaunch"
    );
    assert!(
        unconfirmed.opened.is_empty()
            && unconfirmed.launchers.is_empty()
            && unconfirmed.runs.is_empty()
    );

    // Windows worktree cwd normalization.
    assert!(same_worktree_dir_on(
        Path::new(r"\\?\C:\Users\Dev\wt"),
        Path::new("c:/users/dev/wt/"),
        true
    ));
    assert!(!same_worktree_dir_on(
        Path::new(r"C:\Users\Dev\other"),
        Path::new(r"C:\Users\Dev\wt"),
        true
    ));
}

#[test]
fn all_eligibility_refusals_fire_before_host_calls() {
    let wt = TempDir::new("refusals");
    let profs = profiles(
        "[agent.pi]\ncommand = [\"pi\"]\n[agent.badenv]\ncommand = [\"pi\"]\n[agent.badenv.env]\n\"BAD-KEY\" = \"1\"\n",
    );
    let base = review_task(wt.path(), AgentHost::Herdr, BlockOn::Agent("pi".into()));

    let mut deleted = base.clone();
    deleted.soft_deleted = true;
    assert_eq!(
        check_review_launch(&deleted, &profs, false, HostKind::Herdr).unwrap_err(),
        ReviewLaunchError::SoftDeleted
    );

    let mut archived = base.clone();
    archived.archived = true;
    assert_eq!(
        check_review_launch(&archived, &profs, false, HostKind::Herdr).unwrap_err(),
        ReviewLaunchError::Archived
    );
    assert_eq!(
        check_review_launch(&base, &profs, true, HostKind::Herdr).unwrap_err(),
        ReviewLaunchError::Archived
    );

    let mut not_review = base.clone();
    not_review.status = HumanStatus::Started;
    assert_eq!(
        check_review_launch(&not_review, &profs, false, HostKind::Herdr).unwrap_err(),
        ReviewLaunchError::NotInReview
    );
    let mut no_block = base.clone();
    no_block.block = None;
    assert_eq!(
        check_review_launch(&no_block, &profs, false, HostKind::Herdr).unwrap_err(),
        ReviewLaunchError::NotInReview
    );

    for on in [
        BlockOn::You,
        BlockOn::Other("sam".into()),
        BlockOn::Task(42),
    ] {
        let mut waiting = base.clone();
        waiting.block.as_mut().expect("block").on = on.clone();
        assert_eq!(
            check_review_launch(&waiting, &profs, false, HostKind::Herdr).unwrap_err(),
            ReviewLaunchError::NotAnAgent(on.label())
        );
    }

    let mut unknown = base.clone();
    unknown.block.as_mut().expect("block").on = BlockOn::Agent("missing".into());
    assert_eq!(
        check_review_launch(&unknown, &profs, false, HostKind::Herdr).unwrap_err(),
        ReviewLaunchError::UnknownAgent("missing".into())
    );

    let mut same_as_builder = base.clone();
    same_as_builder.block.as_mut().expect("block").on = BlockOn::Agent("claude".into());
    let profs_with_claude = profiles(
        "[agent.pi]\ncommand = [\"pi\"]\n[agent.claude]\ncommand = [\"claude\"]\n[agent.badenv]\ncommand = [\"pi\"]\n[agent.badenv.env]\n\"BAD-KEY\" = \"1\"\n",
    );
    let err = check_review_launch(&same_as_builder, &profs_with_claude, false, HostKind::Herdr)
        .unwrap_err();
    assert_eq!(err, ReviewLaunchError::SameAsBuilder("claude".into()));
    assert_eq!(
        err.message(1),
        "T1 was built by @claude; set waiting on to another agent profile to review it"
    );

    assert_eq!(
        check_review_launch(&base, &profs, false, HostKind::Standalone).unwrap_err(),
        ReviewLaunchError::NoHost
    );

    let mut no_dispatch = base.clone();
    no_dispatch.dispatch = None;
    assert_eq!(
        check_review_launch(&no_dispatch, &profs, false, HostKind::Herdr).unwrap_err(),
        ReviewLaunchError::NotDispatched
    );

    let mut cleaned = base.clone();
    cleaned.dispatch.as_mut().expect("dispatch").cleaned = true;
    assert_eq!(
        check_review_launch(&cleaned, &profs, false, HostKind::Herdr).unwrap_err(),
        ReviewLaunchError::Cleaned
    );

    assert_eq!(
        check_review_launch(&base, &profs, false, HostKind::Rex).unwrap_err(),
        ReviewLaunchError::OtherHost(AgentHost::Herdr)
    );

    let mut missing_wt = base.clone();
    missing_wt.dispatch.as_mut().expect("dispatch").worktree =
        wt.path().join("nope").to_string_lossy().into_owned();
    let mut host = ReviewHost::default();
    assert!(matches!(
        launch_reviewer_with_host(&missing_wt, &profs, false, HostKind::Herdr, &mut host),
        Err(ReviewLaunchError::WorktreeMissing(_))
    ));

    let mut gone = ReviewHost {
        existing_pane: Some(Err(RootPaneError::WorkspaceGone("gone".into()))),
        ..ReviewHost::default()
    };
    assert_eq!(
        launch_reviewer_with_host(&base, &profs, false, HostKind::Herdr, &mut gone),
        Err(ReviewLaunchError::WorkspaceGone("gone".into()))
    );

    let mut bad_env = base;
    bad_env.block.as_mut().expect("block").on = BlockOn::Agent("badenv".into());
    let mut host = ReviewHost::default();
    assert!(matches!(
        launch_reviewer_with_host(&bad_env, &profs, false, HostKind::Herdr, &mut host),
        Err(ReviewLaunchError::AgentConfig(_))
    ));
}

#[test]
fn failures_roll_back_only_newly_opened_panes_and_remove_launchers() {
    let wt = TempDir::new("rollback");
    let herdr_task = review_task(wt.path(), AgentHost::Herdr, BlockOn::Agent("pi".into()));
    let rex_task = review_task(wt.path(), AgentHost::Rex, BlockOn::Agent("pi".into()));
    let profs = profiles("[agent.pi]\ncommand = [\"pi\"]\n");

    // Herdr new pane: write failure closes the new pane and removes launcher.
    let mut host = ReviewHost {
        fail_write: Some("disk full".into()),
        ..ReviewHost::default()
    };
    assert!(
        launch_reviewer_with_host(&herdr_task, &profs, false, HostKind::Herdr, &mut host).is_err()
    );
    assert_eq!(host.closed_panes, ["w9:p2"]);
    assert_eq!(host.removed_launchers, ["review-w9--pi"]);

    // Herdr new pane: run failure closes the new pane and removes launcher.
    let mut host = ReviewHost {
        fail_run: Some("pane gone".into()),
        ..ReviewHost::default()
    };
    assert!(
        launch_reviewer_with_host(&herdr_task, &profs, false, HostKind::Herdr, &mut host).is_err()
    );
    assert_eq!(host.closed_panes, ["w9:p2"]);
    assert_eq!(host.removed_launchers, ["review-w9--pi"]);

    // Herdr reused shell pane: run failure leaves the pane open and removes launcher.
    let mut host = ReviewHost {
        existing_pane: Some(Ok(Some(ReviewPane {
            pane_id: "w9:p7".into(),
            state: ReviewPaneState::Shell {
                cwd: Some(wt.path().to_path_buf()),
            },
        }))),
        fail_run: Some("type failed".into()),
        ..ReviewHost::default()
    };
    assert!(
        launch_reviewer_with_host(&herdr_task, &profs, false, HostKind::Herdr, &mut host).is_err()
    );
    assert!(host.closed_panes.is_empty());
    assert_eq!(host.removed_launchers, ["review-w9--pi"]);

    // Rex new pane: open failure removes launcher and closes nothing.
    let mut host = ReviewHost {
        rex: true,
        open_result: Some(Err(RootPaneError::Failed("split refused".into()))),
        ..ReviewHost::default()
    };
    assert!(launch_reviewer_with_host(&rex_task, &profs, false, HostKind::Rex, &mut host).is_err());
    assert!(host.closed_panes.is_empty());
    assert_eq!(host.removed_launchers, ["review-session:s1/window:w1--pi"]);

    // Rex exited pane: replace failure removes launcher and closes nothing.
    let mut host = ReviewHost {
        rex: true,
        existing_pane: Some(Ok(Some(ReviewPane {
            pane_id: "session:s1/block:old".into(),
            state: ReviewPaneState::Exited,
        }))),
        replace_result: Some(Err("replace failed".into())),
        ..ReviewHost::default()
    };
    assert!(launch_reviewer_with_host(&rex_task, &profs, false, HostKind::Rex, &mut host).is_err());
    assert!(host.closed_panes.is_empty());
    assert_eq!(host.removed_launchers, ["review-session:s1/window:w1--pi"]);

    // Write failures on Rex new, Rex replace, and reused-shell branches remove launchers.
    let mut rex_new_write_fail = ReviewHost {
        rex: true,
        fail_write: Some("disk full".into()),
        ..ReviewHost::default()
    };
    assert!(launch_reviewer_with_host(
        &rex_task,
        &profs,
        false,
        HostKind::Rex,
        &mut rex_new_write_fail
    )
    .is_err());
    assert!(rex_new_write_fail.opened.is_empty());
    assert!(rex_new_write_fail.closed_panes.is_empty());
    assert_eq!(
        rex_new_write_fail.removed_launchers,
        ["review-session:s1/window:w1--pi"]
    );

    let mut rex_replace_write_fail = ReviewHost {
        rex: true,
        existing_pane: Some(Ok(Some(ReviewPane {
            pane_id: "session:s1/block:old".into(),
            state: ReviewPaneState::Exited,
        }))),
        fail_write: Some("disk full".into()),
        ..ReviewHost::default()
    };
    assert!(launch_reviewer_with_host(
        &rex_task,
        &profs,
        false,
        HostKind::Rex,
        &mut rex_replace_write_fail
    )
    .is_err());
    assert!(rex_replace_write_fail.replaced.is_empty());
    assert_eq!(
        rex_replace_write_fail.removed_launchers,
        ["review-session:s1/window:w1--pi"]
    );

    let mut reuse_write_fail = ReviewHost {
        existing_pane: Some(Ok(Some(ReviewPane {
            pane_id: "w9:p7".into(),
            state: ReviewPaneState::Shell {
                cwd: Some(wt.path().to_path_buf()),
            },
        }))),
        fail_write: Some("disk full".into()),
        ..ReviewHost::default()
    };
    assert!(launch_reviewer_with_host(
        &herdr_task,
        &profs,
        false,
        HostKind::Herdr,
        &mut reuse_write_fail
    )
    .is_err());
    assert!(reuse_write_fail.runs.is_empty());
    assert!(reuse_write_fail.closed_panes.is_empty());
    assert_eq!(reuse_write_fail.removed_launchers, ["review-w9--pi"]);
}

#[test]
fn windows_launch_strips_case_insensitive_tsk_agent_aliases() {
    let wt = TempDir::new("win-tsk-agent-alias");
    let task = review_task(wt.path(), AgentHost::Herdr, BlockOn::Agent("pi".into()));
    let profs = profiles(
        r#"
[agent.pi]
command = ["pi"]
[agent.pi.env]
tsk_agent = "builder"
OTHER = "keep"
"#,
    );
    let mut host = ReviewHost {
        platform: Some(HostPlatform::Windows),
        ..ReviewHost::default()
    };
    launch_reviewer_with_host(&task, &profs, false, HostKind::Herdr, &mut host).expect("ok");
    let script = &host.launchers[0].1;
    let b64 = |text: &str| crate::text::base64_encode(text.as_bytes());
    assert!(
        script.contains(&format!(
            "(TskText '{}'), (TskText '{}')",
            b64("TSK_AGENT"),
            b64("pi")
        )),
        "{script}"
    );
    assert!(
        script.contains(&format!(
            "(TskText '{}'), (TskText '{}')",
            b64("OTHER"),
            b64("keep")
        )),
        "{script}"
    );
    assert!(!script.contains(&b64("tsk_agent")), "{script}");
    assert!(!script.contains(&b64("builder")), "{script}");
}

#[test]
fn shell_reuse_refuses_when_pending_launcher_exists() {
    let wt = TempDir::new("pending-launcher");
    let task = review_task(wt.path(), AgentHost::Herdr, BlockOn::Agent("pi".into()));
    let profs = profiles("[agent.pi]\ncommand = [\"pi\"]\n");
    let mut host = ReviewHost {
        existing_pane: Some(Ok(Some(ReviewPane {
            pane_id: "w9:p7".into(),
            state: ReviewPaneState::Shell {
                cwd: Some(wt.path().to_path_buf()),
            },
        }))),
        launcher_pending: std::cell::Cell::new(true),
        ..ReviewHost::default()
    };
    assert_eq!(
        launch_reviewer_with_host(&task, &profs, false, HostKind::Herdr, &mut host),
        Err(ReviewLaunchError::Starting("review-t1-pi".into()))
    );
    assert!(host.launchers.is_empty());
    assert!(host.runs.is_empty());
    assert!(host.opened.is_empty());

    // TOCTOU case: launcher was pending before `labelled_review_pane` and cleared during it.
    let mut toctou = ReviewHost {
        existing_pane: Some(Ok(Some(ReviewPane {
            pane_id: "w9:p7".into(),
            state: ReviewPaneState::Shell {
                cwd: Some(wt.path().to_path_buf()),
            },
        }))),
        launcher_pending: std::cell::Cell::new(true),
        clear_pending_on_lookup: true,
        ..ReviewHost::default()
    };
    assert_eq!(
        launch_reviewer_with_host(&task, &profs, false, HostKind::Herdr, &mut toctou),
        Err(ReviewLaunchError::Starting("review-t1-pi".into()))
    );
    assert!(!toctou.launcher_pending.get());
    assert!(toctou.launchers.is_empty());
    assert!(toctou.runs.is_empty());
}

#[test]
fn stale_launcher_mtime_is_not_pending_and_rex_windows_stays_unconfirmed() {
    use std::time::Duration;

    use super::super::review::LAUNCHER_PENDING_WINDOW;
    use super::super::system::platform::is_pending_mtime;

    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
    // Fresh and future-skewed timestamps are still pending; >= window is stale.
    assert!(is_pending_mtime(
        now - Duration::from_secs(5),
        now,
        LAUNCHER_PENDING_WINDOW
    ));
    assert!(is_pending_mtime(
        now + Duration::from_secs(2),
        now,
        LAUNCHER_PENDING_WINDOW
    ));
    assert!(!is_pending_mtime(
        now - LAUNCHER_PENDING_WINDOW,
        now,
        LAUNCHER_PENDING_WINDOW
    ));
    assert!(!is_pending_mtime(
        now - LAUNCHER_PENDING_WINDOW - Duration::from_secs(1),
        now,
        LAUNCHER_PENDING_WINDOW
    ));

    // Rex on Windows cannot tell a launching powershell.exe from a bare prompt.
    assert_eq!(
        rex::rex_review_pane_state(
            rex::BlockProgram::Shell {
                cwd: Some("/wt".into())
            },
            true
        ),
        ReviewPaneState::Unconfirmed
    );
    assert_eq!(
        rex::rex_review_pane_state(
            rex::BlockProgram::Shell {
                cwd: Some("/wt".into())
            },
            false
        ),
        ReviewPaneState::Shell {
            cwd: Some(PathBuf::from("/wt"))
        }
    );
    assert_eq!(
        rex::rex_review_pane_state(rex::BlockProgram::Exited, true),
        ReviewPaneState::Exited
    );
    assert_eq!(
        rex::rex_review_pane_state(rex::BlockProgram::Exited, false),
        ReviewPaneState::Exited
    );
    assert_eq!(
        rex::rex_review_pane_state(
            rex::BlockProgram::Busy {
                process: "pi".into()
            },
            true
        ),
        ReviewPaneState::Busy
    );
}

#[test]
fn herdr_unix_reuses_idle_shell_pane_in_worktree() {
    let wt = TempDir::new("herdr-reuse-shell");
    let task = review_task(wt.path(), AgentHost::Herdr, BlockOn::Agent("pi".into()));
    let profs = profiles("[agent.pi]\ncommand = [\"pi\"]\n");
    let mut host = ReviewHost {
        existing_pane: Some(Ok(Some(ReviewPane {
            pane_id: "w9:p7".into(),
            state: ReviewPaneState::Shell {
                cwd: Some(wt.path().to_path_buf()),
            },
        }))),
        ..ReviewHost::default()
    };
    let launched =
        launch_reviewer_with_host(&task, &profs, false, HostKind::Herdr, &mut host).expect("ok");
    assert!(launched.reused);
    assert_eq!(
        launched.naming,
        Some(AgentNaming {
            pane_id: "w9:p7".into(),
            name: "review-t1-pi".into(),
        })
    );
    assert_eq!(host.order, ["write", "run"]);
    assert!(host.opened.is_empty());
    assert_eq!(host.runs[0].0, "w9:p7");
}

#[cfg(unix)]
fn find_review(program: &Path) -> Result<Option<ReviewPane>, RootPaneError> {
    let tab = "session:s1/window:w1";
    rex::review_block(program, tab, "review-t1-pi", Path::new("/"))
}

#[cfg(unix)]
#[test]
fn rex_review_helpers_issue_expected_commands_and_close_only_the_review_block() {
    let dir = TempDir::new("rex-stub");
    let stub = dir.path().join("rex");
    let log = dir.path().join("calls.log");
    let script = format!(
        r#"#!/bin/sh
echo "$*" >> "{log}"
case "$1 $2" in
  "window ls")
    echo '{{"windows":[{{"window_id":"window:w1"}}]}}'
    ;;
  "block ls")
    if [ -e "{dir}/with-review" ]; then
      echo '{{"blocks":[{{"block_id":"block:b","window_id":"window:w1","label":"t1-claude"}},{{"block_id":"block:r","window_id":"window:w1","label":"review-t1-pi"}}]}}'
    else
      echo '{{"blocks":[{{"block_id":"block:b","window_id":"window:w1","label":"t1-claude"}}]}}'
    fi
    ;;
  "block call")
    if [ -e "{dir}/non-login" ]; then
      echo '{{"foreground":{{"pid":9,"name":"zsh","argv0":"/bin/zsh","cwd":"/wt"}}}}'
    else
      echo '{{"foreground":{{"pid":9,"name":"zsh","argv0":"-zsh","cwd":"/wt"}}}}'
    fi
    ;;
  "api call")
    case "$3" in
      session.new_split)
        echo '{{"block_ids":["block:r"]}}'
        ;;
      block.close)
        echo '{{}}'
        ;;
    esac
    ;;
esac
"#,
        log = log.display(),
        dir = dir.path().display(),
    );
    crate::test_stub::write_stub(&stub, script, 0o755);

    assert_eq!(find_review(&stub).expect("lookup"), None);
    let command = vec!["/bin/sh".into(), "/state/launchers/r.sh".into()];
    let opened = rex::open_review_block(
        &stub,
        "session:s1/window:w1",
        Some("t1-claude"),
        "review-t1-pi",
        Path::new("/wt"),
        &command,
    )
    .expect("open");
    assert_eq!(opened, "session:s1/block:r");

    fs::write(dir.path().join("with-review"), "").expect("flag");
    assert_eq!(
        find_review(&stub).expect("found"),
        Some(ReviewPane {
            pane_id: "session:s1/block:r".into(),
            state: ReviewPaneState::Shell {
                cwd: Some(PathBuf::from("/wt")),
            },
        })
    );

    // Non-login launcher shell (`/bin/zsh`) is classified as Busy, never Shell.
    fs::write(dir.path().join("non-login"), "").expect("flag");
    assert_eq!(
        find_review(&stub).expect("non-login"),
        Some(ReviewPane {
            pane_id: "session:s1/block:r".into(),
            state: ReviewPaneState::Busy,
        })
    );

    rex::close_block(&stub, "session:s1/block:r").expect("close");
    let calls = fs::read_to_string(&log).expect("log");
    let split_line = calls
        .lines()
        .find(|line| line.starts_with("api call session.new_split "))
        .expect("split call logged");
    let split_json: serde_json::Value =
        serde_json::from_str(split_line.trim_start_matches("api call session.new_split "))
            .expect("split json");
    assert_eq!(split_json["anchor_id"], "block:b");
    assert_eq!(split_json["layout"]["block"]["label"], "review-t1-pi");
    assert_eq!(split_json["layout"]["block"]["options"]["cwd"], "/wt");
    assert_eq!(
        split_json["layout"]["block"]["options"]["command"],
        serde_json::json!(command)
    );
    assert!(
        calls.contains(r#"block.close {"block_id":"block:r","session_id":"session:s1"}"#),
        "{calls}"
    );
}

#[cfg(unix)]
#[test]
fn rex_review_block_retries_when_tab_moves_or_reviewer_block_closes() {
    let write_stub = |dir: &Path, body: &str| {
        let stub = dir.join("rex");
        crate::test_stub::write_stub(&stub, body, 0o755);
        stub
    };

    // (a) Tab moves from session:s1 to session:s2 between `block ls` and `block call`.
    let moved_dir = TempDir::new("rex-review-moved");
    let moved_stub = write_stub(
        moved_dir.path(),
        &format!(
            r#"#!/bin/sh
case "$1 $2" in
  "window ls")
    if [ "$4" = "session:s1" ]; then
      if [ -e "{dir}/moved" ]; then
        echo '{{"windows":[]}}'
      else
        echo '{{"windows":[{{"window_id":"window:w1"}}]}}'
      fi
    else
      echo '{{"windows":[{{"window_id":"window:w1"}}]}}'
    fi
    ;;
  "block ls")
    if [ "$4" = "session:s1" ]; then
      echo '{{"blocks":[{{"block_id":"block:b","window_id":"window:w1","label":"t1-claude"}},{{"block_id":"block:r","window_id":"window:w1","label":"review-t1-pi"}}]}}'
    else
      echo '{{"blocks":[{{"block_id":"block:b2","window_id":"window:w1","label":"t1-claude"}},{{"block_id":"block:r2","window_id":"window:w1","label":"review-t1-pi"}}]}}'
    fi
    ;;
  "block call")
    if [ "$4" = "session:s1" ]; then
      touch "{dir}/moved"
      echo "block not found" >&2
      exit 3
    else
      echo '{{"foreground":{{"pid":42,"name":"pi","cwd":"/wt"}}}}'
    fi
    ;;
  "api call")
    if [ "$3" = "target.resolve" ]; then
      echo '{{"results":[{{"query":"window:w1","status":"resolved","target":{{"kind":"window","session_id":"session:s2","window_id":"window:w1"}}}}]}}'
    fi
    ;;
esac
"#,
            dir = moved_dir.path().display()
        ),
    );
    assert_eq!(
        find_review(&moved_stub).expect("moved"),
        Some(ReviewPane {
            pane_id: "session:s2/block:r2".into(),
            state: ReviewPaneState::Busy,
        })
    );

    // (b) Reviewer block closes while its tab stays open -> retry returns Ok(None).
    let closed_dir = TempDir::new("rex-review-closed");
    let closed_stub = write_stub(
        closed_dir.path(),
        &format!(
            r#"#!/bin/sh
case "$1 $2" in
  "window ls")
    echo '{{"windows":[{{"window_id":"window:w1"}}]}}'
    ;;
  "block ls")
    if [ -e "{dir}/closed" ]; then
      echo '{{"blocks":[{{"block_id":"block:b","window_id":"window:w1","label":"t1-claude"}}]}}'
    else
      echo '{{"blocks":[{{"block_id":"block:b","window_id":"window:w1","label":"t1-claude"}},{{"block_id":"block:r","window_id":"window:w1","label":"review-t1-pi"}}]}}'
    fi
    ;;
  "block call")
    touch "{dir}/closed"
    echo "block not found" >&2
    exit 3
    ;;
esac
"#,
            dir = closed_dir.path().display()
        ),
    );
    assert_eq!(find_review(&closed_stub).expect("closed"), None);
}

#[test]
fn remove_launcher_cleans_session_review_scripts_without_touching_prefix_neighbors() {
    let dir = TempDir::new("rm-review-launchers");
    let launchers = dir.path().join("launchers");
    fs::create_dir_all(&launchers).expect("mkdir");
    let mut host = super::super::SystemDispatchHost::in_state_dir(dir.path());
    let main = host.launcher_path("w1").expect("main path");
    let rev_sh = launchers.join("dispatch-review-w1--pi.sh");
    let rev_ps1 = launchers.join("dispatch-review-w1--codex.ps1");
    let neighbor = launchers.join("dispatch-review-w10--pi.sh");
    let neighbor_main = host.launcher_path("w10").expect("neighbor main");
    for path in [&main, &rev_sh, &rev_ps1, &neighbor, &neighbor_main] {
        fs::write(path, "script").expect("write");
    }

    host.remove_launcher("w1");

    assert!(!main.exists(), "builder launcher removed");
    assert!(!rev_sh.exists(), "matching .sh review launcher removed");
    assert!(!rev_ps1.exists(), "matching .ps1 review launcher removed");
    assert!(neighbor.exists(), "w10 review launcher kept");
    assert!(neighbor_main.exists(), "w10 builder launcher kept");
}

#[cfg(unix)]
#[test]
fn rex_without_agent_skips_review_block_for_find_agent_and_reusable_pane() {
    let dir = TempDir::new("rex-review-only");
    let stub = dir.path().join("rex");
    crate::test_stub::write_stub(
        &stub,
        r#"#!/bin/sh
case "$1 $2" in
  "window ls")
    echo '{"windows":[{"window_id":"window:w1"}]}'
    ;;
  "block ls")
    echo '{"blocks":[{"block_id":"block:r","window_id":"window:w1","label":"review-t1-pi"}]}'
    ;;
  "block call")
    echo '{"foreground":{"pid":42,"name":"pi","cwd":"/wt"}}'
    ;;
esac
"#,
        0o755,
    );
    // Builder closed, reviewer running: find_agent reports WorkspaceGone (AgentGone) and
    // reusable_pane adds a new builder block beside the reviewer block.
    assert!(matches!(
        rex::find_agent(
            &stub,
            "session:s1/window:w1",
            Some("t1-claude"),
            Path::new("/")
        ),
        Err(RootPaneError::WorkspaceGone(_))
    ));
    assert_eq!(
        rex::reusable_pane(
            &stub,
            "session:s1/window:w1",
            Some("t1-claude"),
            Path::new("/wt")
        ),
        Ok(super::super::Reuse::Add("session:s1/block:r".into()))
    );
}

#[cfg(unix)]
#[test]
fn herdr_system_host_review_and_find_agent_paths() {
    let dir = TempDir::new("herdr-stub");
    let stub = dir.path().join("herdr");
    let log = dir.path().join("calls.log");
    let wt = dir.path().join("wt");
    fs::create_dir_all(&wt).expect("wt");
    let script = format!(
        r#"#!/bin/sh
echo "$*" >> "{log}"
case "$1 $2" in
  "pane list")
    if [ -e "{dir}/reviewer-only" ]; then
      echo '{{"result":{{"panes":[{{"pane_id":"w9:p2","label":"review-t1-pi","cwd":"{wt}"}}]}}}}'
    elif [ -e "{dir}/agent-busy" ]; then
      echo '{{"result":{{"panes":[{{"pane_id":"w9:p1","label":"t1-claude"}},{{"pane_id":"w9:p2","label":"review-t1-pi","agent":"pi","cwd":"{wt}"}}]}}}}'
    elif [ -e "{dir}/with-review" ]; then
      echo '{{"result":{{"panes":[{{"pane_id":"w9:p1","label":"t1-claude"}},{{"pane_id":"w9:p2","label":"review-t1-pi","cwd":"{wt}"}}]}}}}'
    else
      echo '{{"result":{{"panes":[{{"pane_id":"w9:p1","label":"t1-claude"}}]}}}}'
    fi
    ;;
  "pane split")
    echo '{{"result":{{"type":"pane_info","pane":{{"pane_id":"w9:p2"}}}}}}'
    ;;
  "pane rename")
    if [ -e "{dir}/fail-rename" ]; then
      echo '{{"error":{{"code":"rename_failed","message":"rename refused"}}}}' >&2
      exit 1
    fi
    echo '{{"result":{{}}}}'
    ;;
  "pane close")
    echo '{{"result":{{}}}}'
    ;;
  "pane process-info")
    if [ -e "{dir}/exec-vim" ]; then
      echo '{{"result":{{"type":"pane_process_info","process_info":{{"pane_id":"w9:p2","shell_pid":123,"foreground_process_group_id":123,"foreground_processes":[{{"pid":123,"name":"vim","argv":["vim"]}}]}}}}}}'
    else
      echo '{{"result":{{"type":"pane_process_info","process_info":{{"pane_id":"w9:p2","shell_pid":123,"foreground_process_group_id":123,"foreground_processes":[{{"pid":123,"name":"zsh","argv":["-zsh"]}}]}}}}}}'
    fi
    ;;
esac
"#,
        log = log.display(),
        dir = dir.path().display(),
        wt = wt.display(),
    );
    crate::test_stub::write_stub(&stub, script, 0o755);

    let mut host = super::super::SystemDispatchHost::in_state_dir(dir.path()).with_herdr(&stub);

    // 1. open_review_pane_beside splits right beside builder and renames the new pane.
    let opened = host
        .open_review_pane_beside("w9", Some("t1-claude"), "review-t1-pi", &wt, None)
        .expect("open review pane");
    assert_eq!(opened, "w9:p2");
    let calls = fs::read_to_string(&log).expect("log");
    assert!(
        calls.contains(&format!(
            "pane split w9:p1 --direction right --cwd {} --no-focus",
            wt.display()
        )),
        "{calls}"
    );
    assert!(calls.contains("pane rename w9:p2 review-t1-pi"), "{calls}");

    // 2. Rename failure rolls back by closing the newly opened pane.
    fs::write(&log, "").expect("clear log");
    fs::write(dir.path().join("fail-rename"), "").expect("flag");
    assert!(host
        .open_review_pane_beside("w9", Some("t1-claude"), "review-t1-pi", &wt, None)
        .is_err());
    let calls = fs::read_to_string(&log).expect("log");
    assert!(calls.contains("pane close w9:p2"), "{calls}");
    fs::remove_file(dir.path().join("fail-rename")).expect("clear flag");

    let w9 = Dispatch {
        session: "w9".into(),
        ..super::record::elsewhere()
    };
    // 3. labelled_review_pane covers Busy (agent), Busy (exec vim), and Shell (zsh).
    fs::write(dir.path().join("agent-busy"), "").expect("flag");
    assert_eq!(
        host.labelled_review_pane(&w9, "review-t1-pi")
            .expect("agent busy"),
        Some(ReviewPane {
            pane_id: "w9:p2".into(),
            state: ReviewPaneState::Busy,
        })
    );
    fs::remove_file(dir.path().join("agent-busy")).expect("clear flag");

    fs::write(dir.path().join("with-review"), "").expect("flag");
    fs::write(dir.path().join("exec-vim"), "").expect("flag");
    assert_eq!(
        host.labelled_review_pane(&w9, "review-t1-pi")
            .expect("exec vim"),
        Some(ReviewPane {
            pane_id: "w9:p2".into(),
            state: ReviewPaneState::Busy,
        })
    );
    fs::remove_file(dir.path().join("exec-vim")).expect("clear flag");

    assert_eq!(
        host.labelled_review_pane(&w9, "review-t1-pi")
            .expect("bare shell"),
        Some(ReviewPane {
            pane_id: "w9:p2".into(),
            state: ReviewPaneState::Shell {
                cwd: Some(wt.clone()),
            },
        })
    );

    // 4. Reviewer-only workspace: find_agent returns PaneAgent::Absent, agent_pane refuses.
    fs::write(dir.path().join("reviewer-only"), "").expect("flag");
    assert_eq!(
        host.find_agent(&w9, Some("t1-claude")).expect("find agent"),
        super::super::FoundAgent {
            pane: String::new(),
            label: None,
            agent: super::super::PaneAgent::Absent,
        }
    );
    assert_eq!(
        host.agent_pane("w9", "t1-claude"),
        Err(RootPaneError::Failed(
            "herdr workspace w9 has only a reviewer pane left; close it to relaunch".into()
        ))
    );
}

/// The real host starts it on a thread of its own, from what the request says and nothing else.
#[cfg(unix)]
#[test]
fn the_real_host_hands_a_neutral_projects_review_back_to_whom_it_says() {
    let dir = TempDir::new("neutral-real");
    let [checkout, wt] = ["app", "wt"].map(|name| dir.path().join(name));
    for made in [&checkout, &wt] {
        fs::create_dir_all(made).expect("mkdir");
    }
    let stub = dir.path().join("herdr");
    let script = r#"#!/bin/sh
case "$1 $2" in
  "pane list") echo '{"result":{"panes":[{"pane_id":"w9:p1","label":"t1-claude"}]}}' ;;
  "pane split") echo '{"result":{"type":"pane_info","pane":{"pane_id":"w9:p2"}}}' ;;
  *) echo '{"result":{}}' ;;
esac
"#;
    crate::test_stub::write_stub(&stub, script, 0o755);
    let checkout = checkout.to_str().expect("utf-8");
    let mut state = DomainState::new();
    let key = state.add_neutral_project("App").expect("project");
    state.add_checkout(&key, None, checkout).expect("checkout");
    let mut task = review_task(&wt, AgentHost::Herdr, BlockOn::Agent("pi".into()));
    task.scope = TaskScope::Project { path: key };
    let profs = profiles(&format!(
        "[project.\"{checkout}\"]\nreview_on = \"coordinator\"\n[agent.pi]\ncommand = [\"pi\"]\n"
    ));
    let eligible = check_review_launch(&task, &profs, false, HostKind::Herdr).expect("eligible");
    let request = ReviewLaunchRequest::new(&state, &task, &eligible, profs, HostKind::Herdr);
    assert_eq!(request.project.as_deref(), Some(Path::new(checkout)));

    let mut host = super::super::SystemDispatchHost::in_state_dir(dir.path()).with_herdr(&stub);
    let job = host.begin_review_launch(request);
    let asked = std::time::Instant::now();
    let launched = loop {
        if let Some(launched) = job.take() {
            break launched.expect("launched");
        }
        assert!(asked.elapsed().as_secs() < 30, "it never lands");
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    assert_eq!(launched.pane_id, "w9:p2");
    let launchers = fs::read_dir(dir.path().join("launchers")).expect("launchers");
    let scripts: Vec<String> = launchers
        .map(|file| fs::read_to_string(file.expect("file").path()).expect("script"))
        .collect();
    assert_eq!(scripts.len(), 1);
    assert!(
        scripts[0].contains("tsk edit 1 --on coordinator"),
        "{}",
        scripts[0]
    );
}
