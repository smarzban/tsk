//! Opening a task's diff beside the board.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use super::super::{
    open_diff_with_host, prepare_diff, rex, CreatedWorktree, DiffError, DiffRequest, DispatchHost,
    FoundAgent, HostKind, HostPlatform, PaneAgent, PaneAnchor, RootPaneError, SystemDispatchHost,
};
use super::rex_stub;
use crate::agents::{ConfigDocument, DiffSettings};
use crate::domain::{
    AgentHost, Assignee, Dispatch, DomainState, ProvenanceOrigin, Task, TaskScope,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "tsk-diff-test-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(dir.join("worktree")).expect("mkdir");
        Self(dir)
    }

    fn worktree(&self) -> PathBuf {
        self.0.join("worktree")
    }

    fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("script");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct DiffHost {
    rex: bool,
    windows: bool,
    found: Option<FoundAgent>,
    anchor: PaneAnchor,
    asked: Vec<(String, Option<String>)>,
    opened: Vec<(String, PathBuf, Option<Vec<String>>)>,
    runs: Vec<(String, String)>,
    scripts: Vec<String>,
    removed: Vec<String>,
    closed: Vec<String>,
    fail_open: bool,
    fail_run: bool,
}

impl DispatchHost for DiffHost {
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
    fn find_agent(
        &mut self,
        workspace: &str,
        agent: Option<&str>,
    ) -> Result<FoundAgent, RootPaneError> {
        self.asked
            .push((workspace.into(), agent.map(str::to_string)));
        self.found
            .clone()
            .ok_or_else(|| RootPaneError::WorkspaceGone("closed".into()))
    }
    fn pane_anchor(&mut self, _: &str) -> Result<PaneAnchor, String> {
        Ok(self.anchor.clone())
    }
    fn platform(&self) -> HostPlatform {
        match self.windows {
            true => HostPlatform::Windows,
            false => HostPlatform::Unix,
        }
    }
    fn launcher_path(&self, key: &str) -> Result<PathBuf, String> {
        Ok(match self.windows {
            true => format!(r"C:\tsk\launchers\{}.ps1", key.replace(['/', ':'], "_")).into(),
            false => format!("/tsk/launchers/{}.sh", key.replace(['/', ':'], "_")).into(),
        })
    }
    fn launches_as_command(&self) -> bool {
        self.rex
    }
    fn write_launcher(&mut self, key: &str, script: &str) -> Result<PathBuf, String> {
        self.scripts.push(script.into());
        self.launcher_path(key)
    }
    fn remove_launcher(&mut self, key: &str) {
        self.removed.push(key.into());
    }
    fn open_pane_here(
        &mut self,
        label: &str,
        cwd: &Path,
        command: Option<&[String]>,
    ) -> Result<String, String> {
        if self.fail_open {
            return Err("no room for a pane".into());
        }
        self.opened
            .push((label.into(), cwd.into(), command.map(<[String]>::to_vec)));
        Ok("pane-diff".into())
    }
    fn run_in_pane(&mut self, pane: &str, line: &str) -> Result<(), String> {
        self.runs.push((pane.into(), line.into()));
        match self.fail_run {
            true => Err("the pane is gone".into()),
            false => Ok(()),
        }
    }
    fn close_review_pane(&mut self, pane: &str) -> Result<(), String> {
        self.closed.push(pane.into());
        Ok(())
    }
}

fn settings(command: &[&str]) -> DiffSettings {
    ConfigDocument::parse(&format!("[diff]\ncommand = {command:?}\n"))
        .diff_settings()
        .expect("settings")
}

fn record(worktree: &Path, host: AgentHost) -> Dispatch {
    Dispatch {
        argv: vec!["claude".into()],
        worktree: worktree.to_string_lossy().into_owned(),
        branch: "tsk/t1-fix".into(),
        base: Some("origin/main".into()),
        base_ref: Some("refs/remotes/origin/main".into()),
        base_commit: Some("abc123".into()),
        base_remote: Some("origin".into()),
        host,
        session: match host {
            AgentHost::Rex => "session:stub/window:w".into(),
            AgentHost::Herdr => "w1".into(),
        },
        at: SystemTime::UNIX_EPOCH,
        cleaned: false,
        env: None,
        operation_id: None,
    }
}

/// T1, dispatched to `builder` and given to `other` since.
fn task(record: Option<Dispatch>) -> Task {
    let mut state = DomainState::new();
    let id = state
        .create_assigned(
            "Fix $(touch pwned) it's {branch}",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
            Some("builder".into()),
        )
        .expect("task");
    state.assign_numbers_for_persistence();
    if let Some(record) = &record {
        state.record_dispatch(id, record.clone()).expect("record");
        state
            .assign(id, Some(Assignee::agent("other")))
            .expect("assign");
    }
    // As given: recording a dispatch makes it a live one.
    Task {
        dispatch: record,
        ..state.get(id).expect("task").clone()
    }
}

fn running(pane: &str, name: Option<&str>, label: Option<&str>) -> FoundAgent {
    FoundAgent {
        pane: pane.into(),
        label: label.map(str::to_string),
        agent: PaneAgent::Present {
            name: name.map(str::to_string),
        },
    }
}

#[test]
fn a_task_without_a_usable_worktree_or_tool_says_which() {
    let temp = TempDir::new();
    let live = record(&temp.worktree(), AgentHost::Herdr);
    let tool = settings(&["sh", "{base_commit}"]);
    let refuse = |record: Option<Dispatch>, settings: &DiffSettings| {
        DiffRequest::new(&task(record), settings.clone(), HostKind::Herdr).expect_err("refused")
    };
    assert_eq!(refuse(None, &tool), DiffError::NotDispatched);
    let cleaned = Dispatch {
        cleaned: true,
        ..live.clone()
    };
    assert_eq!(refuse(Some(cleaned), &tool), DiffError::Cleaned);
    let elsewhere = Dispatch {
        env: Some(crate::domain::EnvId::of_device(uuid::Uuid::nil())),
        ..live.clone()
    };
    assert_eq!(refuse(Some(elsewhere), &tool), DiffError::OtherMachine);
    assert_eq!(
        refuse(Some(live.clone()), &DiffSettings::default()),
        DiffError::NotConfigured
    );
    let old = Dispatch {
        base_commit: None,
        ..live.clone()
    };
    assert_eq!(refuse(Some(old.clone()), &tool), DiffError::NoBaseCommit);
    let baseless = Dispatch {
        base: None,
        ..live.clone()
    };
    assert_eq!(
        refuse(Some(baseless), &settings(&["sh", "origin/{base}...-"])),
        DiffError::NoBase
    );
    // A command that does not ask for the commit works with an old record.
    DiffRequest::new(&task(Some(old)), settings(&["sh"]), HostKind::Herdr).expect("allowed");

    let mut host = DiffHost::default();
    let mut open = |record: Dispatch, command: &[&str], kind: HostKind| {
        let request = DiffRequest::new(&task(Some(record)), settings(command), kind).expect("ok");
        open_diff_with_host(&request, &mut host).expect_err("refused")
    };
    let gone = record(&temp.0.join("gone"), AgentHost::Herdr);
    assert!(matches!(
        open(gone, &["sh"], HostKind::Herdr),
        DiffError::WorktreeMissing(_)
    ));
    assert_eq!(
        open(live.clone(), &["tsk-no-such-tool"], HostKind::Herdr),
        DiffError::ProgramNotFound("tsk-no-such-tool".into())
    );
    assert_eq!(open(live, &["sh"], HostKind::Standalone), DiffError::NoHost);
    assert!(host.opened.is_empty() && host.scripts.is_empty());
}

#[test]
fn the_dispatched_agent_is_named_and_never_another_one() {
    let temp = TempDir::new();
    let command = ["sh", "{base}", "{base_commit}", "--agent={agent_pane}"];
    let prepare = |kind: HostKind, on: AgentHost, found: Option<FoundAgent>| {
        let task = task(Some(record(&temp.worktree(), on)));
        let request = DiffRequest::new(&task, settings(&command), kind).expect("request");
        let mut host = DiffHost {
            found,
            ..DiffHost::default()
        };
        let prepared = prepare_diff(&request, &mut host).expect("prepared");
        (prepared.argv[1..].to_vec(), prepared.agent_gone, host.asked)
    };
    let with = |pane: &str| {
        vec![
            "main".to_string(),
            "abc123".into(),
            format!("--agent={pane}"),
        ]
    };
    let without = vec!["main".to_string(), "abc123".into()];

    let (argv, gone, asked) = prepare(
        HostKind::Rex,
        AgentHost::Rex,
        Some(running("session:s/block:b", Some("t1-builder"), None)),
    );
    // The assignee is `other` by now: the agent that was launched is still `builder`.
    assert_eq!(
        asked,
        [("session:stub/window:w".into(), Some("t1-builder".into()))]
    );
    assert_eq!((argv, gone), (with("block:b"), false));

    let herdr = |found| prepare(HostKind::Herdr, AgentHost::Herdr, found);
    let (argv, ..) = herdr(Some(running("w1:p2", Some("t1-builder"), None)));
    assert_eq!(argv, with("w1:p2"));
    for found in [
        None,
        Some(running("w1:p2", Some("t9-builder"), Some("t1-builder"))),
        Some(running("w1:p2", None, None)),
        Some(FoundAgent {
            agent: PaneAgent::Absent,
            ..running("w1:p2", None, Some("t1-builder"))
        }),
    ] {
        let (argv, gone, _) = herdr(found);
        assert_eq!((argv, gone), (without.clone(), true));
    }
    // Herdr forgets the name when it restarts, and keeps the label. The agent has to be in the
    // worktree as well, as for a reply.
    let inside = temp.worktree().to_string_lossy().into_owned();
    let elsewhere = temp.0.to_string_lossy().into_owned();
    for (label, cwd, is_it) in [
        ("t1-builder", &inside, true),
        ("t1-builder", &elsewhere, false),
        ("t2-builder", &inside, false),
    ] {
        let task = task(Some(record(&temp.worktree(), AgentHost::Herdr)));
        let request =
            DiffRequest::new(&task, settings(&command), HostKind::Herdr).expect("request");
        let mut host = DiffHost {
            found: Some(running("w1:p2", None, None)),
            anchor: PaneAnchor {
                label: Some(label.into()),
                cwd: Some(cwd.clone()),
            },
            ..DiffHost::default()
        };
        let prepared = prepare_diff(&request, &mut host).expect("prepared");
        assert_eq!(!prepared.agent_gone, is_it, "{label} in {cwd}");
    }
    // Another host cannot be asked.
    for kind in [HostKind::Rex, HostKind::Standalone] {
        let (argv, gone, asked) = prepare(kind, AgentHost::Herdr, None);
        assert_eq!((argv, gone, asked.len()), (without.clone(), true, 0));
    }
}

#[test]
fn a_command_that_names_no_agent_asks_the_host_for_none() {
    let temp = TempDir::new();
    let task = task(Some(record(&temp.worktree(), AgentHost::Herdr)));
    let request = DiffRequest::new(&task, settings(&["sh"]), HostKind::Herdr).expect("request");
    let mut host = DiffHost::default();
    let opened = open_diff_with_host(&request, &mut host).expect("opened");
    assert!(!opened.agent_gone);
    assert!(host.asked.is_empty());
}

#[test]
fn herdr_types_only_the_launcher_line_and_rex_runs_it() {
    let temp = TempDir::new();
    for rex in [false, true] {
        let (kind, on) = match rex {
            true => (HostKind::Rex, AgentHost::Rex),
            false => (HostKind::Herdr, AgentHost::Herdr),
        };
        let task = task(Some(record(&temp.worktree(), on)));
        let request = DiffRequest::new(&task, settings(&["sh", "{title}"]), kind).expect("request");
        let mut host = DiffHost {
            rex,
            ..DiffHost::default()
        };
        open_diff_with_host(&request, &mut host).expect("opened");
        let (label, cwd, command) = &host.opened[0];
        assert_eq!((label.as_str(), cwd), ("diff-t1", &temp.worktree()));
        // The title reaches the tool as it is, quoted in the launcher alone.
        assert!(
            host.scripts[0].contains(r"'Fix $(touch pwned) it'\''s {branch}'"),
            "{}",
            host.scripts[0]
        );
        match command {
            Some(command) => {
                assert!(rex && host.runs.is_empty());
                assert_eq!(command[0], "/bin/sh");
            }
            None => {
                assert!(!rex);
                let (pane, line) = &host.runs[0];
                assert_eq!(pane, "pane-diff");
                assert!(
                    line.starts_with("/bin/sh \"") && !line.contains("pwned"),
                    "{line}"
                );
            }
        }
        assert!(host.removed.is_empty());
    }
}

#[test]
fn a_pane_that_fails_leaves_no_launcher_behind() {
    let temp = TempDir::new();
    let task = task(Some(record(&temp.worktree(), AgentHost::Herdr)));
    let request = DiffRequest::new(&task, settings(&["sh"]), HostKind::Herdr).expect("request");
    let mut host = DiffHost {
        fail_open: true,
        ..DiffHost::default()
    };
    assert_eq!(
        open_diff_with_host(&request, &mut host),
        Err(DiffError::Host("no room for a pane".into()))
    );
    assert_eq!(host.removed.len(), 1);
    let mut host = DiffHost {
        fail_run: true,
        ..DiffHost::default()
    };
    open_diff_with_host(&request, &mut host).expect_err("refused");
    assert_eq!((host.removed.len(), host.closed.len()), (1, 1));
}

#[test]
fn herdr_splits_the_boards_own_pane_and_focuses_the_new_one() {
    let temp = TempDir::new();
    let log = temp.0.join("herdr.log");
    let herdr = temp.script(
        "herdr",
        &format!(
            "echo \"$*\" >> '{}'\necho '{{\"result\":{{\"pane\":{{\"pane_id\":\"w1:p9\"}}}}}}'",
            log.display()
        ),
    );
    let mut host = SystemDispatchHost::in_state_dir(temp.0.join("state"))
        .with_herdr(herdr)
        .in_herdr_pane(Some("w1:p3".into()));
    let pane = host
        .open_pane_here("diff-t1", &temp.worktree(), None)
        .expect("pane");
    assert_eq!(pane, "w1:p9");
    let calls = fs::read_to_string(log).expect("log");
    assert_eq!(
        calls.lines().next().expect("a call"),
        format!(
            "pane split w1:p3 --direction right --cwd {} --focus",
            temp.worktree().display()
        )
    );
    let mut lost = host.in_herdr_pane(None);
    let error = lost
        .open_pane_here("diff-t1", &temp.worktree(), None)
        .expect_err("no anchor");
    assert!(error.contains("HERDR_PANE_ID"), "{error}");
}

#[test]
fn rex_splits_the_boards_own_block_focuses_the_new_one_and_closes_it_at_the_end() {
    let request = rex::beside_request(
        "session:s",
        "block:board",
        "diff-t1",
        Path::new("/w"),
        &["/bin/sh".into(), "/l".into()],
        &["/bin".into()],
    );
    assert_eq!(request["anchor_id"], "block:board");
    assert_eq!(request["focus"], true);
    let options = &request["layout"]["block"]["options"];
    assert_eq!(options["exit"]["on_completion"], true);
    assert_eq!(options["cwd"], "/w");

    let temp = TempDir::new();
    let found = r#"{"results":[{"query":"block:b","status":"resolved","target":{"kind":"block","block_id":"block:b","session_id":"session:stub"}}]}"#;
    fs::write(temp.0.join("resolve.json"), found).expect("resolve");
    let mut host = SystemDispatchHost::in_state_dir(temp.0.join("state"))
        .on(HostKind::Rex)
        .with_rex(rex_stub(&temp.0, "shell"))
        .in_rex(rex::RexHere {
            block: Some("block:b".into()),
            session: None,
        });
    let command = ["/bin/sh".to_string(), "/l".into()];
    host.open_pane_here("diff-t1", &temp.worktree(), Some(&command))
        .expect("pane");
    let calls = fs::read_to_string(temp.0.join("rex.log")).expect("log");
    let split = calls
        .lines()
        .find(|line| line.contains("session.new_split"))
        .expect("a split");
    assert!(split.contains("\"anchor_id\":\"block:b\""), "{split}");
    assert!(split.contains("\"session_id\":\"session:stub\""), "{split}");
}

/// A pane that closes with the tool waits when its output would be lost. One with a shell of its
/// own does not, and on Windows that shell never sits in the worktree, which could then not be
/// removed.
#[test]
fn the_pane_fits_how_its_host_closes_it() {
    let temp = TempDir::new();
    for (rex, windows) in [(false, false), (true, false), (false, true), (true, true)] {
        let (kind, on) = match rex {
            true => (HostKind::Rex, AgentHost::Rex),
            false => (HostKind::Herdr, AgentHost::Herdr),
        };
        let task = task(Some(record(&temp.worktree(), on)));
        let request = DiffRequest::new(&task, settings(&["sh"]), kind).expect("request");
        let mut host = DiffHost {
            rex,
            windows,
            ..DiffHost::default()
        };
        open_diff_with_host(&request, &mut host).expect("opened");
        assert_eq!(host.scripts[0].contains("Press Enter"), rex);
        let start = &host.opened[0].1;
        assert_eq!(start == &temp.worktree(), !windows, "{}", start.display());
    }
}

/// Neither host takes a diff pane for the agent's once that one is closed.
#[test]
fn a_diff_pane_is_never_the_agents() {
    use super::super::system::herdr::herdr_agent_pane;
    let panes = |label: &str| serde_json::json!({"result": {"panes": [{"pane_id": "w1:p9", "label": label}]}});
    assert_eq!(
        herdr_agent_pane(&panes("diff-t12"), Some("t12-claude")),
        None
    );
    let own = herdr_agent_pane(&panes("diff-tool"), Some("t12-claude"));
    assert_eq!(own.as_deref(), Some("w1:p9"));
}
