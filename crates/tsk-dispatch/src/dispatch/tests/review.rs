//! Reviewer launch (`ctrl+w`) tests across Herdr/Rex and Unix/Windows.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use super::super::review::{
    check_review_launch, is_review_label, launch_reviewer_with_host, review_label,
    same_worktree_dir_on, ReviewLaunchError, ReviewPane, ReviewPaneState,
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
    builder_agent: Option<String>,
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
        _: &str,
        _: &str,
    ) -> Result<Option<ReviewPane>, RootPaneError> {
        self.existing_pane.clone().unwrap_or(Ok(None))
    }
    fn open_review_pane_beside(
        &mut self,
        _workspace_id: &str,
        builder_agent: Option<&str>,
        _label: &str,
        _cwd: &Path,
        command: Option<&[String]>,
    ) -> Result<String, RootPaneError> {
        self.order.push("open");
        self.opened.push(OpenedPane {
            builder_agent: builder_agent.map(str::to_string),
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
    assert_eq!(
        review_label(12, "review.strict"),
        "review-t12-review-strict"
    );
    assert!(is_review_label("review-t12-pi"));
    assert!(is_review_label("review-t1234-review-strict"));
    assert!(is_review_label("review-t12"));
    assert!(!is_review_label("t12-pi"));
    assert!(!is_review_label("review-t-pi"));
    assert!(!is_review_label("review-t12-"));
    assert!(!is_review_label("review-tx-pi"));
    assert!(!rex::is_agent_label("review-t12-pi"));
    assert!(!rex::is_agent_label("review-t12"));

    // Dotted and over-32-character profiles stay valid, <= 32 chars, without `.` or trailing `-`.
    for (num, name) in [
        (12, "review.strict"),
        (12, "very.long.reviewer.profile.name.exceeding.cap"),
        (12, "12345678901234567890.extra"),
        (12, "...---..."),
        (u64::MAX, "pi"),
        (u64::MAX, "..."),
    ] {
        let label = review_label(num, name);
        assert!(label.len() <= 32, "{num} {name} -> {label:?}");
        assert!(!label.contains('.'), "{num} {name} -> {label:?}");
        assert!(!label.ends_with('-'), "{num} {name} -> {label:?}");
        assert!(is_review_label(&label), "{num} {name} -> {label:?}");
        assert!(!rex::is_agent_label(&label), "{num} {name} -> {label:?}");
    }
    assert_eq!(
        review_label(12, "12345678901234567890.extra"),
        "review-t12-12345678901234567890"
    );
    assert_eq!(review_label(12, "...---..."), "review-t12");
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
    assert_eq!(host.opened[0].builder_agent.as_deref(), Some("t1-claude"));
    assert_eq!(host.opened[0].command, None);
    assert_eq!(host.launchers[0].0, "review-w9--pi");
    let script = &host.launchers[0].1;
    assert!(script.contains("export 'TSK_AGENT'='pi'"), "{script}");
    assert!(script.contains("export 'MY_FLAG'='1'"), "{script}");
    assert!(script.contains("tsk guide worker"), "{script}");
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
    let mut profs_with_claude = profiles(
        "[agent.pi]\ncommand = [\"pi\"]\n[agent.claude]\ncommand = [\"claude\"]\n[agent.badenv]\ncommand = [\"pi\"]\n[agent.badenv.env]\n\"BAD-KEY\" = \"1\"\n",
    );
    let err = check_review_launch(&same_as_builder, &profs_with_claude, false, HostKind::Herdr)
        .unwrap_err();
    assert_eq!(err, ReviewLaunchError::SameAsBuilder("claude".into()));
    assert_eq!(
        err.message(1),
        "T1 was built by @claude; set waiting on to another agent profile to review it"
    );
    let _ = &mut profs_with_claude;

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
}

#[cfg(unix)]
#[test]
fn rex_review_helpers_issue_expected_commands_and_close_only_the_review_block() {
    use std::os::unix::fs::PermissionsExt;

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
    echo '{{"foreground":{{"pid":9,"name":"-zsh","cwd":"/wt"}}}}'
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
    fs::write(&stub, script).expect("write stub");
    let mut perms = fs::metadata(&stub).expect("meta").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&stub, perms).expect("chmod");

    assert_eq!(
        rex::review_block(&stub, "session:s1/window:w1", "review-t1-pi").expect("lookup"),
        None
    );
    let opened = rex::open_review_block(
        &stub,
        "session:s1/window:w1",
        Some("t1-claude"),
        "review-t1-pi",
        Path::new("/wt"),
        &["/bin/sh".into(), "/state/launchers/r.sh".into()],
    )
    .expect("open");
    assert_eq!(opened, "session:s1/block:r");

    fs::write(dir.path().join("with-review"), "").expect("flag");
    assert_eq!(
        rex::review_block(&stub, "session:s1/window:w1", "review-t1-pi").expect("found"),
        Some(ReviewPane {
            pane_id: "session:s1/block:r".into(),
            state: ReviewPaneState::Shell {
                cwd: Some(PathBuf::from("/wt")),
            },
        })
    );

    rex::close_block(&stub, "session:s1/block:r").expect("close");
    let calls = fs::read_to_string(&log).expect("log");
    assert!(calls.contains("session.new_split"), "{calls}");
    assert!(
        calls.contains(r#"block.close {"block_id":"block:r","session_id":"session:s1"}"#),
        "{calls}"
    );
}

#[cfg(unix)]
#[test]
fn rex_review_block_retries_when_tab_moves_or_reviewer_block_closes() {
    use std::os::unix::fs::PermissionsExt;

    let write_stub = |dir: &Path, body: &str| {
        let stub = dir.join("rex");
        fs::write(&stub, body).expect("write stub");
        let mut perms = fs::metadata(&stub).expect("meta").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&stub, perms).expect("chmod");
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
        rex::review_block(&moved_stub, "session:s1/window:w1", "review-t1-pi").expect("moved"),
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
    assert_eq!(
        rex::review_block(&closed_stub, "session:s1/window:w1", "review-t1-pi").expect("closed"),
        None
    );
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
