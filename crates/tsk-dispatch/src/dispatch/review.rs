//! Launch a task's waiting-on agent as an independent reviewer of its dispatched work.
//!
//! The reviewer runs in a new pane of the builder's Herdr workspace, in the builder's worktree,
//! labelled [`review_label`]. A launch saves nothing: the task stays in review, its assignee,
//! dispatch record, and review round are untouched. The reviewer reports through the round
//! itself (`tsk checks`, `tsk reply`) and hands it back with `tsk edit --on`.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::naming::rendered_steps;
use super::system::git::same_path;
use super::{sh_launch_line, AgentNaming, DispatchHost, HostKind, HostPlatform, RootPaneError};
use crate::agents::{AgentProfiles, RenderContext};
use crate::domain::{AgentHost, BlockOn, Task, TaskScope};

/// Why a Rex host refuses a reviewer launch.
pub const REX_NOT_BUILT: &str = "launching a reviewer in Rex is not built yet";

/// What the reviewer is told. `{base}` is the base as git names it in the worktree, such as
/// `origin/main`; `{on}` is who the round goes back to.
pub const REVIEW_PROMPT: &str = "You are an independent reviewer of T{number} ({title}). Another agent built it in worktree {worktree} on branch {branch}, based on {base}. You run in that worktree. Review only; you did not build it.

1. Run `tsk guide`, then `tsk list {number} --json`. The notes are the brief. The open review round says what was done and lists the checks to verify.
2. Read the repo's agent instructions (AGENTS.md or CLAUDE.md) if present.
3. Review the change on {branch} since it left {base} (`git diff {base}...HEAD`) and the code around it. Run the project's checks when they are safe to run. Never edit, commit, push, merge, or change the task's status.
4. Mark every check: `tsk checks {number} set <n> passed` or `tsk checks {number} set <n> failed`.
5. Give each finding as feedback, one per reply, with file, line, and why it matters: `tsk reply {number} \"…\"`. When you find nothing, reply that you found nothing.
6. When done, hand the review back: `tsk edit {number} --on {on}`. Then stop.";

/// The label of a task's reviewer pane, and the Herdr agent name the reviewer gets:
/// `review-t12-pi`. It never reads as a builder's `t12-…` name, so relaunch, replies, and
/// cleanup never mistake the reviewer for the builder.
pub fn review_label(number: u64, reviewer: &str) -> String {
    format!("review-t{number}-{reviewer}")
}

/// A pane [`DispatchHost::labelled_pane`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelledPane {
    pub pane_id: String,
    /// A program, such as an agent, runs in the pane; `false` is a bare shell.
    pub busy: bool,
    /// The directory the pane's shell is in, when the host says.
    pub cwd: Option<PathBuf>,
}

/// A reviewer that started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewLaunch {
    pub number: u64,
    pub reviewer: String,
    /// Name the agent once the host detects it: [`review_label`].
    pub naming: AgentNaming,
    /// The launch reused the bare shell of an earlier reviewer pane.
    pub reused: bool,
}

/// Why no reviewer launched. Nothing is saved either way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewLaunchError {
    /// The task has no open review round.
    NotInReview,
    /// The round waits on you, a person, or a task: its label, such as `you`.
    NotAnAgent(String),
    UnknownAgent(String),
    /// Outside Herdr.
    NoHost,
    Rex,
    UnsupportedPlatform,
    /// The task was never dispatched, so there is no worktree to review.
    NotDispatched,
    /// The dispatch was cleaned up.
    Cleaned,
    /// The dispatch belongs to another host.
    OtherHost(AgentHost),
    /// The recorded worktree is missing.
    WorktreeMissing(String),
    /// The dispatch's workspace is closed.
    WorkspaceGone,
    /// The reviewer's pane runs a program.
    AlreadyRunning(String),
    /// The reviewer's pane holds a shell outside the worktree.
    PaneMoved(String),
    AgentConfig(String),
    Host(String),
}

impl ReviewLaunchError {
    /// The status-row line for task `number`.
    pub fn message(&self, number: u64) -> String {
        let task = format!("T{number}");
        match self {
            Self::NotInReview => format!("{task} has no open review"),
            Self::NotAnAgent(on) => {
                format!("{task}'s review waits on {on}, not an agent · w to pick an agent reviewer")
            }
            Self::UnknownAgent(name) => {
                format!("no agent profile named {name} in config.toml · nothing launched")
            }
            Self::NoHost => "no reviewer launched: outside Herdr".to_string(),
            Self::Rex => format!("no reviewer launched: {REX_NOT_BUILT}"),
            Self::UnsupportedPlatform => {
                "no reviewer launched: not built for Windows yet".to_string()
            }
            Self::NotDispatched => {
                format!("{task} was never dispatched · no worktree to review")
            }
            Self::Cleaned => format!("{task}'s worktree was cleaned up · nothing to review"),
            Self::OtherHost(host) => format!(
                "{task} was dispatched in {} · launch its reviewer there",
                match host {
                    AgentHost::Herdr => "Herdr",
                    AgentHost::Rex => "Rex",
                }
            ),
            Self::WorktreeMissing(path) => format!("{task}'s worktree {path} is missing"),
            Self::WorkspaceGone => format!(
                "{task}'s workspace is closed · relaunch its builder (palette dispatch again) first"
            ),
            Self::AlreadyRunning(label) => {
                format!("{label} is already running in {task}'s workspace")
            }
            Self::PaneMoved(label) => {
                format!("{label}'s pane left the worktree · close that pane to launch again")
            }
            Self::AgentConfig(reason) => format!("no reviewer launched: {reason}"),
            Self::Host(reason) => format!("no reviewer launched: {reason}"),
        }
    }
}

/// Whether `herdr pane process-info` shows a program in the pane's foreground rather than its
/// shell.
pub fn foreground_busy(value: &Value) -> Result<bool, String> {
    let info = value
        .pointer("/result/process_info")
        .ok_or_else(|| "herdr gave no process info".to_string())?;
    let group = info
        .get("foreground_process_group_id")
        .and_then(Value::as_u64);
    let shell = info.get("shell_pid").and_then(Value::as_u64);
    match (group, shell) {
        (Some(group), Some(shell)) => Ok(group != shell),
        // Unknown: treat it as busy, so nothing is typed into a running program.
        _ => Ok(true),
    }
}

/// The base as git names it in the worktree: `origin/main` for a remote branch, `main` for a
/// local one.
fn git_base(task: &Task) -> String {
    let Some(record) = &task.dispatch else {
        return String::new();
    };
    let Some(base) = record.base_ref.as_deref().or(record.base.as_deref()) else {
        return String::new();
    };
    base.strip_prefix("refs/heads/")
        .or_else(|| base.strip_prefix("refs/remotes/"))
        .unwrap_or(base)
        .to_string()
}

/// Launch the agent `task`'s open review waits on as its reviewer, beside the builder in the
/// dispatch's workspace. Reads no store and writes none; the caller names the agent with
/// [`ReviewLaunch::naming`].
///
/// A pane already labelled for this reviewer is reused when it holds a bare shell in the
/// worktree, and refuses while anything runs in it. A pane this launch opened is closed again
/// when the launch fails.
pub fn launch_reviewer_with_host(
    task: &Task,
    profiles: &AgentProfiles,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<ReviewLaunch, ReviewLaunchError> {
    let number = task.number.ok_or(ReviewLaunchError::NotInReview)?;
    let round = task
        .block
        .as_ref()
        .filter(|block| block.is_review())
        .ok_or(ReviewLaunchError::NotInReview)?;
    let reviewer = match &round.on {
        BlockOn::Agent(name) => name.clone(),
        other => return Err(ReviewLaunchError::NotAnAgent(other.label())),
    };
    let mut profile = profiles
        .get(&reviewer)
        .ok_or_else(|| ReviewLaunchError::UnknownAgent(reviewer.clone()))?
        .clone();
    match host_kind {
        HostKind::Herdr => {}
        HostKind::Rex => return Err(ReviewLaunchError::Rex),
        HostKind::Standalone => return Err(ReviewLaunchError::NoHost),
    }
    if host.platform() == HostPlatform::Windows {
        return Err(ReviewLaunchError::UnsupportedPlatform);
    }
    let record = task
        .dispatch
        .as_ref()
        .ok_or(ReviewLaunchError::NotDispatched)?;
    if record.cleaned {
        return Err(ReviewLaunchError::Cleaned);
    }
    if record.host != AgentHost::Herdr {
        return Err(ReviewLaunchError::OtherHost(record.host));
    }
    let worktree = Path::new(&record.worktree);
    if !worktree.is_dir() {
        return Err(ReviewLaunchError::WorktreeMissing(record.worktree.clone()));
    }
    // The reviewer's `tsk` calls sign its checks and feedback with its profile name.
    profile
        .env
        .insert(crate::domain::AGENT_ENV.to_string(), reviewer.clone());
    if let Some(refusal) = crate::agents::unix_env_refusal(&profile.env) {
        return Err(ReviewLaunchError::AgentConfig(refusal));
    }
    let label = review_label(number, &reviewer);
    let launcher_key = format!("{}-{label}", record.session);
    let launcher = host
        .launcher_path(&launcher_key)
        .map_err(ReviewLaunchError::Host)?;
    let line =
        sh_launch_line(&launcher).map_err(|error| ReviewLaunchError::Host(error.to_string()))?;

    let gone = |error: RootPaneError| match error {
        RootPaneError::WorkspaceGone(_) => ReviewLaunchError::WorkspaceGone,
        RootPaneError::Failed(reason) => ReviewLaunchError::Host(reason),
    };
    let (pane, reused) = match host.labelled_pane(&record.session, &label).map_err(gone)? {
        Some(pane) if pane.busy => return Err(ReviewLaunchError::AlreadyRunning(label)),
        Some(pane)
            if pane
                .cwd
                .as_deref()
                .is_some_and(|cwd| !same_path(cwd, worktree)) =>
        {
            return Err(ReviewLaunchError::PaneMoved(label));
        }
        Some(pane) => (pane.pane_id, true),
        None => {
            let anchor = host.root_pane(&record.session).map_err(gone)?;
            let pane = host
                .open_pane_beside(&anchor, &label, worktree)
                .map_err(ReviewLaunchError::Host)?;
            (pane, false)
        }
    };

    let project_settings = match &task.scope {
        TaskScope::Project { path } => profiles.project(Path::new(path)),
        TaskScope::Global => None,
    };
    let on = project_settings.map_or(crate::domain::OWNER, |settings| settings.on());
    let steps = rendered_steps(task);
    let base = git_base(task);
    let rendered = profile.render_with_prompt(
        REVIEW_PROMPT,
        &RenderContext {
            number,
            title: &task.title,
            notes: task.notes.as_deref().unwrap_or_default(),
            steps: &steps,
            worktree: &record.worktree,
            branch: &record.branch,
            base: &base,
        },
        on,
    );
    let launched = host
        .write_launcher(
            &launcher_key,
            &rendered.shell_script(&launcher.to_string_lossy()),
        )
        .and_then(|_| host.run_in_pane(&pane, &line));
    if let Err(error) = launched {
        host.remove_launcher(&launcher_key);
        // A pane this launch opened goes again; a reused one was there before.
        let error = match (!reused).then(|| host.close_pane(&pane)) {
            None | Some(Ok(())) => error,
            Some(Err(left)) => format!("{error}; pane {pane} left open ({left})"),
        };
        return Err(ReviewLaunchError::Host(error));
    }
    Ok(ReviewLaunch {
        number,
        reviewer,
        naming: AgentNaming {
            pane_id: pane,
            name: label,
        },
        reused,
    })
}

/// The status-row line for a reviewer that started.
pub fn launched_message(launch: &ReviewLaunch) -> String {
    format!(
        "@{} reviewing T{} · in pane {} beside the builder",
        launch.reviewer, launch.number, launch.naming.name
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Dispatch, DomainState, ProvenanceOrigin, ReviewDraft};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    /// A worktree directory that exists, one per test.
    fn worktree(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tsk-review-launch-{label}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("worktree");
        dir
    }

    fn profiles() -> AgentProfiles {
        let dir = worktree("config");
        std::fs::write(
            dir.join("config.toml"),
            "[agent.builder]\ncommand = [\"build\"]\n\n\
             [agent.pi]\ncommand = [\"pi\", \"--model\", \"x\"]\n\
             prompt_append = \"Builder-only line.\"\n",
        )
        .expect("config");
        AgentProfiles::load(&dir).expect("profiles")
    }

    /// T-something built by `builder` in `worktree`, in review waiting on `on`.
    fn task(worktree: &Path, on: BlockOn) -> Task {
        let mut state = DomainState::new();
        let id = state
            .create(
                "Fix login",
                None,
                TaskScope::Project {
                    path: "/repos/app".into(),
                },
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        state.assign_numbers_for_persistence();
        state.assign(id, Some("builder".into())).expect("assign");
        state
            .record_dispatch(
                id,
                Dispatch {
                    argv: vec!["build".into()],
                    worktree: worktree.to_string_lossy().into_owned(),
                    branch: "tsk/t1-fix-login".into(),
                    base: Some("refs/remotes/origin/main".into()),
                    base_ref: Some("refs/remotes/origin/main".into()),
                    base_commit: None,
                    base_remote: Some("origin".into()),
                    host: AgentHost::Herdr,
                    session: "w7".into(),
                    at: std::time::SystemTime::now(),
                    cleaned: false,
                },
            )
            .expect("dispatch");
        state
            .review(
                id,
                ReviewDraft::from_input(Some("built"), &["tests pass".into()], None, on)
                    .expect("draft"),
                "builder",
            )
            .expect("review");
        state.get(id).cloned().expect("task")
    }

    #[derive(Default)]
    struct Host {
        /// What `labelled_pane` answers.
        existing: Option<LabelledPane>,
        workspace_gone: bool,
        fail_run: bool,
        opened: Vec<(String, String, PathBuf)>,
        typed: Vec<(String, String)>,
        scripts: Vec<(String, String)>,
        closed: Vec<String>,
        removed: Vec<String>,
    }

    impl DispatchHost for Host {
        fn is_git_repo(&mut self, _: &Path) -> Result<bool, String> {
            Ok(true)
        }
        fn create_worktree(
            &mut self,
            _: &Path,
            _: &str,
            _: Option<&str>,
            _: &str,
        ) -> Result<super::super::CreatedWorktree, String> {
            Err("a reviewer never creates a worktree".into())
        }
        fn root_pane(&mut self, workspace_id: &str) -> Result<String, RootPaneError> {
            Ok(format!("{workspace_id}:p1"))
        }
        fn run_in_pane(&mut self, pane: &str, line: &str) -> Result<(), String> {
            if self.fail_run {
                return Err("herdr refused".into());
            }
            self.typed.push((pane.into(), line.into()));
            Ok(())
        }
        fn launcher_path(&self, key: &str) -> Result<PathBuf, String> {
            Ok(PathBuf::from(format!("/state/launchers/{key}.sh")))
        }
        fn write_launcher(&mut self, key: &str, script: &str) -> Result<PathBuf, String> {
            self.scripts.push((key.into(), script.into()));
            self.launcher_path(key)
        }
        fn remove_launcher(&mut self, key: &str) {
            self.removed.push(key.into());
        }
        fn labelled_pane(
            &mut self,
            _: &str,
            _: &str,
        ) -> Result<Option<LabelledPane>, RootPaneError> {
            if self.workspace_gone {
                return Err(RootPaneError::WorkspaceGone("gone".into()));
            }
            Ok(self.existing.clone())
        }
        fn open_pane_beside(
            &mut self,
            anchor: &str,
            label: &str,
            cwd: &Path,
        ) -> Result<String, String> {
            self.opened.push((anchor.into(), label.into(), cwd.into()));
            Ok("w7:p2".into())
        }
        fn close_pane(&mut self, pane: &str) -> Result<(), String> {
            self.closed.push(pane.into());
            Ok(())
        }
    }

    fn launch(task: &Task, host: &mut Host) -> Result<ReviewLaunch, ReviewLaunchError> {
        launch_reviewer_with_host(task, &profiles(), HostKind::Herdr, host)
    }

    #[test]
    fn opens_the_reviewer_beside_the_builder_with_the_review_prompt() {
        let dir = worktree("opens");
        let task = task(&dir, BlockOn::Agent("pi".into()));
        let number = task.number.expect("number");
        let mut host = Host::default();
        let launch = launch(&task, &mut host).expect("launch");
        let label = format!("review-t{number}-pi");
        assert_eq!(host.opened, [("w7:p1".into(), label.clone(), dir.clone())]);
        assert_eq!(launch.naming.pane_id, "w7:p2");
        assert_eq!(launch.naming.name, label);
        assert!(!launch.reused);
        assert_eq!(host.typed.len(), 1);
        assert_eq!(host.typed[0].0, "w7:p2");
        let key = format!("w7-{label}");
        assert_eq!(
            host.typed[0].1,
            format!("/bin/sh \"/state/launchers/{key}.sh\"")
        );
        let (written, script) = &host.scripts[0];
        assert_eq!(written, &key);
        assert!(script.contains("export 'TSK_AGENT'='pi'"), "{script}");
        assert!(script.contains("exec 'pi' '--model' 'x' 'You are an independent reviewer of T"));
        assert!(script.contains("git diff origin/main...HEAD"));
        assert!(script.contains(&format!("tsk edit {number} --on you")));
        assert!(script.contains("branch tsk/t1-fix-login"));
        assert!(
            !script.contains("Builder-only line."),
            "a builder's prompt_append never briefs the reviewer"
        );
    }

    #[test]
    fn a_bare_shell_in_the_worktree_is_reused_and_a_busy_pane_refuses() {
        let dir = worktree("reuse");
        let task = task(&dir, BlockOn::Agent("pi".into()));
        let mut host = Host {
            existing: Some(LabelledPane {
                pane_id: "w7:p5".into(),
                busy: false,
                cwd: Some(dir.clone()),
            }),
            ..Host::default()
        };
        let launch = launch(&task, &mut host).expect("launch");
        assert!(launch.reused);
        assert!(host.opened.is_empty());
        assert_eq!(host.typed[0].0, "w7:p5");

        let label = review_label(task.number.expect("number"), "pi");
        let mut busy = Host {
            existing: Some(LabelledPane {
                pane_id: "w7:p5".into(),
                busy: true,
                cwd: Some(dir.clone()),
            }),
            ..Host::default()
        };
        assert_eq!(
            super::super::review::launch_reviewer_with_host(
                &task,
                &profiles(),
                HostKind::Herdr,
                &mut busy
            ),
            Err(ReviewLaunchError::AlreadyRunning(label.clone()))
        );
        assert!(busy.typed.is_empty() && busy.opened.is_empty() && busy.scripts.is_empty());

        let mut moved = Host {
            existing: Some(LabelledPane {
                pane_id: "w7:p5".into(),
                busy: false,
                cwd: Some(PathBuf::from("/elsewhere")),
            }),
            ..Host::default()
        };
        assert_eq!(
            launch_reviewer_with_host(&task, &profiles(), HostKind::Herdr, &mut moved),
            Err(ReviewLaunchError::PaneMoved(label))
        );
        assert!(moved.typed.is_empty());
    }

    #[test]
    fn a_failed_launch_closes_the_pane_it_opened_and_removes_its_launcher() {
        let dir = worktree("fails");
        let task = task(&dir, BlockOn::Agent("pi".into()));
        let mut host = Host {
            fail_run: true,
            ..Host::default()
        };
        assert_eq!(
            launch(&task, &mut host),
            Err(ReviewLaunchError::Host("herdr refused".into()))
        );
        assert_eq!(host.closed, ["w7:p2"]);
        assert_eq!(host.removed.len(), 1);

        // A pane that was there before stays.
        let mut reused = Host {
            fail_run: true,
            existing: Some(LabelledPane {
                pane_id: "w7:p5".into(),
                busy: false,
                cwd: None,
            }),
            ..Host::default()
        };
        assert!(launch(&task, &mut reused).is_err());
        assert!(reused.closed.is_empty());
    }

    #[test]
    fn refuses_without_an_agent_reviewer_a_live_dispatch_or_herdr() {
        let dir = worktree("refuse");
        let on_you = task(&dir, BlockOn::You);
        assert_eq!(
            launch(&on_you, &mut Host::default()),
            Err(ReviewLaunchError::NotAnAgent("you".into()))
        );
        let unknown = task(&dir, BlockOn::Agent("ghost".into()));
        assert_eq!(
            launch(&unknown, &mut Host::default()),
            Err(ReviewLaunchError::UnknownAgent("ghost".into()))
        );
        let on_pi = task(&dir, BlockOn::Agent("pi".into()));
        for (kind, refusal) in [
            (HostKind::Standalone, ReviewLaunchError::NoHost),
            (HostKind::Rex, ReviewLaunchError::Rex),
        ] {
            let mut host = Host::default();
            assert_eq!(
                launch_reviewer_with_host(&on_pi, &profiles(), kind, &mut host),
                Err(refusal)
            );
            assert!(host.opened.is_empty() && host.typed.is_empty());
        }
        let mut cleaned = on_pi.clone();
        cleaned.dispatch.as_mut().expect("record").cleaned = true;
        assert_eq!(
            launch(&cleaned, &mut Host::default()),
            Err(ReviewLaunchError::Cleaned)
        );
        let mut never = on_pi.clone();
        never.dispatch = None;
        assert_eq!(
            launch(&never, &mut Host::default()),
            Err(ReviewLaunchError::NotDispatched)
        );
        let mut started = on_pi.clone();
        started.block = None;
        assert_eq!(
            launch(&started, &mut Host::default()),
            Err(ReviewLaunchError::NotInReview)
        );
        let gone = Host {
            workspace_gone: true,
            ..Host::default()
        };
        assert_eq!(
            launch(&on_pi, &mut { gone }),
            Err(ReviewLaunchError::WorkspaceGone)
        );
        let missing = task(&dir.join("missing"), BlockOn::Agent("pi".into()));
        assert!(matches!(
            launch(&missing, &mut Host::default()),
            Err(ReviewLaunchError::WorktreeMissing(_))
        ));
    }

    /// The reviewer's name never reads as a builder's `t<n>-<profile>`, or Rex relaunch and
    /// reply delivery could take it for the builder.
    #[test]
    fn the_review_label_is_never_a_builder_agent_name() {
        let label = review_label(12, "pi");
        assert_eq!(label, "review-t12-pi");
        assert!(!super::super::rex::is_agent_label(&label));
    }

    #[test]
    fn process_info_reads_a_bare_shell_as_idle() {
        let info = |group: u64, shell: u64| {
            serde_json::json!({"result": {"process_info": {
                "foreground_process_group_id": group, "shell_pid": shell}}})
        };
        assert_eq!(foreground_busy(&info(10, 10)), Ok(false));
        assert_eq!(foreground_busy(&info(11, 10)), Ok(true));
        assert_eq!(
            foreground_busy(&serde_json::json!({"result": {"process_info": {}}})),
            Ok(true)
        );
    }
}
