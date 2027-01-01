//! A dispatch recorded as one Rex pane, in a tab it shares with the board or other agents.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use uuid::Uuid;

use crate::agents::AgentPlacement;
use crate::domain::{Dispatch, DomainState, ProvenanceOrigin, TaskScope};

use super::super::*;
use super::kit::*;
use super::rex::{
    rex_block_runs, rex_dispatched, rex_dispatched_from, rex_layout, rex_log, rex_reports,
};

const PANE: &str = "session:stub/block:b";
const AGENT: &str = "t1-implementer";
const SPLIT: &str = "session:stub/block:c";

/// A task whose agent was dispatched into `block:b` of the shared tab `window:w`.
struct Shared {
    state: DomainState,
    id: Uuid,
    host: SystemDispatchHost,
    root: PathBuf,
    profiles_dir: PathBuf,
    profiles: crate::agents::AgentProfiles,
}

impl Shared {
    fn new(name: &str) -> Self {
        let (profiles_dir, profiles) = profiles();
        let (mut state, id, host, root, _) = rex_dispatched(name, &profiles);
        let record = state.get(id).unwrap().dispatch.clone().unwrap();
        let record = Dispatch {
            session: PANE.into(),
            ..record
        };
        state.record_dispatch(id, record).expect("record");
        let shared = Self {
            state,
            id,
            host,
            root,
            profiles_dir,
            profiles,
        };
        // The board and another task's agent, which work, are in every tab here.
        shared.runs("block:board", "tsk");
        shared.runs("block:other", "claude");
        shared.runs("block:b", "claude");
        shared.holds(&[("block:b", AGENT)]);
        shared.sessions(&["session:stub"]);
        shared
    }

    /// The shared tab holds `panes` after the board and another task's agent.
    fn holds(&self, panes: &[(&str, &str)]) {
        let mut entries = vec![
            ("block:board", "tsk board", "window:w"),
            ("block:other", "t9-implementer", "window:w"),
        ];
        entries.extend(panes.iter().map(|(id, label)| (*id, *label, "window:w")));
        rex_layout(&self.root, &["window:w"], &entries);
    }

    fn runs(&self, block: &str, program: &str) {
        rex_block_runs(&self.root, block, program);
    }

    fn record(&self) -> Dispatch {
        self.state.get(self.id).unwrap().dispatch.clone().unwrap()
    }

    fn sessions(&self, ids: &[&str]) {
        sessions(&self.root, ids);
    }

    fn worktree(&self) -> PathBuf {
        PathBuf::from(self.record().worktree)
    }

    fn clean(&mut self) -> Result<CleanupResult, CleanupError> {
        self.clear_log();
        clean_with_host(&mut self.state, self.id, HostKind::Rex, &mut self.host)
    }

    /// Close the recorded pane.
    fn close(&self, closing: rex::Closing) -> Result<WorkspaceClosed, String> {
        let (rex, here) = (self.root.join("rex"), rex::RexHere::default());
        rex::close_workspace(&rex, &here, PANE, (1, &self.worktree()), closing)
    }

    /// Every pane moved to `session:there`.
    fn move_away(&self) {
        self.sessions(&["session:stub", "session:there"]);
        fs::write(self.root.join("away"), "session:stub").expect("away");
        self.resolves("session:there");
    }

    fn resolves(&self, session: &str) {
        let answer = serde_json::json!({"results": [{
            "query": "block:b", "status": "resolved",
            "target": {"kind": "block", "session_id": session, "block_id": "block:b"},
        }]});
        fs::write(self.root.join("resolve.json"), answer.to_string()).expect("resolve");
    }

    fn route(&mut self) -> (StartRoute, AgentCheck) {
        let task = self.state.get(self.id).unwrap().clone();
        let board = DomainState::new();
        start_route_checked(&board, &task, "you", HostKind::Rex, &mut self.host)
    }

    fn relaunch(&mut self) -> Result<DispatchResult, DispatchError> {
        self.clear_log();
        run_with_host(
            &mut self.state,
            self.id,
            &self.profiles,
            true,
            HostKind::Rex,
            &mut self.host,
        )
    }

    fn clear_log(&self) {
        fs::write(self.root.join("rex.log"), "").expect("log");
    }

    fn closed(&self) -> Vec<String> {
        closed_blocks(&self.root)
    }

    fn note(&self, session: &str, shares_tab: bool, before: Option<&[&str]>) -> LaunchNote {
        let record = Dispatch {
            session: session.into(),
            at: SystemTime::now(),
            ..self.record()
        };
        LaunchNote {
            stage: LaunchStage::Launching,
            project: self.root.join("repo"),
            replaces: None,
            record,
            agent: AGENT.into(),
            launcher: String::new(),
            naming: None,
            tabs_before: before.map(|before| before.iter().map(|id| id.to_string()).collect()),
            shares_tab,
            undo: None,
        }
    }

    /// `block` runs an agent, and Rex sees only the `login` it was started under, as on macOS. The
    /// agent reported to resume in `cwd`, if it did.
    fn works_unseen(&self, block: &str, cwd: Option<&Path>) {
        self.runs(block, "claude");
        let process = r#"{"foreground":{"pid":5,"name":"login"},"child":{"pid":5,"name":"login"}}"#;
        fs::write(self.root.join(format!("process-{block}.json")), process).expect("process");
        let records: Vec<_> = cwd
            .iter()
            .map(|cwd| serde_json::json!({"cwd": cwd}))
            .collect();
        fs::write(
            self.root.join(format!("resume-{block}.json")),
            serde_json::json!({ "records": records }).to_string(),
        )
        .expect("resume");
    }

    fn works_in(&self, block: &str, cwd: &Path) {
        works_in(&self.root, block, cwd);
    }
}

/// The sessions that Rex lists.
fn sessions(root: &Path, ids: &[&str]) {
    let ids: Vec<_> = ids
        .iter()
        .map(|id| serde_json::json!({"session_id": id}))
        .collect();
    let sessions = serde_json::json!({ "sessions": ids }).to_string();
    fs::write(root.join("sessions.json"), sessions).expect("sessions");
}

/// `block` runs an agent in `cwd`.
fn works_in(root: &Path, block: &str, cwd: &Path) {
    let process = serde_json::json!({"foreground": {"pid": 5, "name": "claude", "cwd": cwd}});
    let file = root.join(format!("process-{block}.json"));
    fs::write(file, process.to_string()).expect("process");
}

/// The blocks that were closed, in order, and nothing around them.
fn closed_blocks(root: &Path) -> Vec<String> {
    let log = rex_log(root);
    for whole in ["close_window", "close_layer", "session kill"] {
        assert!(!log.contains(whole), "only panes close: {log}");
    }
    log.lines()
        .filter_map(|line| line.strip_prefix("api call block.close "))
        .map(|request| {
            let request: serde_json::Value = serde_json::from_str(request).expect("json");
            request["block_id"].as_str().expect("a block").to_string()
        })
        .collect()
}

/// How a launch that made its worktree is taken back.
fn worktree_undo(project: PathBuf) -> LaunchUndo {
    LaunchUndo {
        project,
        created: super::super::launch::Created::Worktree { branch_from: None },
        resumed: false,
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
        let _ = fs::remove_dir_all(&self.profiles_dir);
    }
}

fn is_gone(route: &StartRoute) -> bool {
    matches!(route, StartRoute::AgentGone { .. })
}

#[test]
fn a_recorded_pane_is_found_where_it_moved_and_gone_only_when_rex_says_so() {
    let mut shared = Shared::new("pane-moved");
    let (route, check) = shared.route();
    assert_eq!(route, StartRoute::Plain);
    assert!(
        matches!(&check, AgentCheck::Running { pane, .. } if pane == PANE),
        "{check:?}"
    );

    shared.move_away();
    let (_, check) = shared.route();
    assert!(
        matches!(&check, AgentCheck::Running { pane, .. } if pane == "session:there/block:b"),
        "{check:?}"
    );
    assert_eq!(shared.record().session, PANE, "a read rewrites no record");
    shared.clear_log();
    clean_with_host(
        &mut shared.state,
        shared.id,
        HostKind::Rex,
        &mut shared.host,
    )
    .expect("clean");
    assert_eq!(shared.closed(), ["block:b"]);
    assert!(rex_log(&shared.root).contains("\"session_id\":\"session:there\""));

    // No answer says nothing. An answer that no session holds the pane says it is gone.
    let mut shared = Shared::new("pane-unsure");
    shared.holds(&[]);
    fs::write(shared.root.join("resolve.json"), "{}").expect("resolve");
    let (route, check) = shared.route();
    assert_eq!(route, StartRoute::Plain);
    assert!(matches!(check, AgentCheck::Unreachable { .. }), "{check:?}");
    fs::remove_file(shared.root.join("resolve.json")).expect("resolve");
    assert!(is_gone(&shared.route().0));
}

#[test]
fn a_neighbour_of_a_recorded_pane_is_never_its_agent() {
    let mut shared = Shared::new("pane-neighbour");

    // Closed: the board and the other agent beside it run on, and are not taken for it.
    shared.holds(&[]);
    assert!(is_gone(&shared.route().0));
    assert!(!rex_log(&shared.root).contains("-b block:other"));
    let record = shared.record();
    let find = |shared: &mut Shared, agent| shared.host.find_agent(&record, agent);
    let gone = find(&mut shared, None);
    assert!(
        matches!(gone, Err(RootPaneError::WorkspaceGone(_))),
        "{gone:?}"
    );

    // Under another label it may be the agent while a program runs in it, and is not after.
    shared.holds(&[("block:b", "notes")]);
    let (route, check) = shared.route();
    assert_eq!(route, StartRoute::Plain);
    assert!(
        matches!(&check, AgentCheck::Unreachable { reason }
            if reason.contains("rex pane session:stub/block:b") && reason.contains("runs claude")),
        "{check:?}"
    );
    shared.runs("block:b", "-zsh");
    assert!(is_gone(&shared.route().0));

    // A pane with the task's own label in that tab is the agent, when it runs in the worktree.
    shared.holds(&[("block:b", "exited agent"), ("block:c", AGENT)]);
    let worktree = shared.worktree();
    let in_worktree: [&dyn Fn(&Shared); 2] =
        [&|shared| shared.works_in("block:c", &worktree), &|shared| {
            shared.works_unseen("block:c", Some(&worktree))
        }];
    for works in in_worktree {
        works(&shared);
        let (_, check) = shared.route();
        assert!(
            matches!(&check, AgentCheck::Running { pane, .. } if pane == SPLIT),
            "{check:?}"
        );
    }
    // Another board's task has the same number, and its agent works somewhere else.
    let elsewhere = shared.root.clone();
    shared.works_in("block:c", &elsewhere);
    assert!(is_gone(&shared.route().0));
    shared.works_unseen("block:c", Some(&elsewhere));
    assert!(is_gone(&shared.route().0));
    // Where it works is not known: it may be the agent.
    shared.works_unseen("block:c", None);
    let (route, check) = shared.route();
    assert_eq!(route, StartRoute::Plain);
    assert!(
        matches!(&check, AgentCheck::Unreachable { reason } if reason.contains("cannot tell")),
        "{check:?}"
    );
    // Labelled for the task itself, the recorded one is.
    shared.runs("block:b", "claude");
    shared.holds(&[("block:c", AGENT), ("block:b", AGENT)]);
    let (_, check) = shared.route();
    assert!(
        matches!(&check, AgentCheck::Running { pane, .. } if pane == PANE),
        "{check:?}"
    );
}

#[test]
fn a_reply_goes_to_the_recorded_pane() {
    let mut shared = Shared::new("pane-reply");
    fs::remove_file(shared.root.join("process-block:b.json")).expect("process");
    rex_reports(&shared.root, &["idle"], "2.1.318", None);
    let (_, check) = shared.route();
    let task = shared.state.get(shared.id).unwrap().clone();
    shared.clear_log();
    let sent = deliver_reply(&task, &check, "unblocked", Some("yes"), &mut shared.host);
    assert_eq!(sent, Some(Delivery::Sent));
    let log = rex_log(&shared.root);
    assert!(
        log.contains("send-key -s session:stub -b block:b enter"),
        "{log}"
    );
}

#[test]
fn cleaning_a_recorded_pane_leaves_its_tab_and_every_neighbour() {
    let mut shared = Shared::new("pane-clean");
    shared.holds(&[
        ("block:r1", "review-t1-strict"),
        ("block:b", AGENT),
        ("block:r9", "review-t9-strict"),
        ("block:r10", "review-t10-strict"),
        ("block:mine", "dev server"),
    ]);
    let worktree = shared.worktree();
    shared.works_in("block:r1", &worktree);

    fs::write(shared.root.join("close-fails"), "").expect("marker");
    shared
        .clean()
        .expect_err("a pane that stays open keeps the worktree");
    assert!(worktree.exists());
    fs::remove_file(shared.root.join("close-fails")).expect("marker");

    let result = shared.clean().expect("clean");
    assert_eq!(result.workspace, WorkspaceCleanup::Removed);
    // The recorded pane goes last: without it nothing leads to the reviewer's.
    assert_eq!(shared.closed(), ["block:r1", "block:b"]);
    assert!(!worktree.exists());
}

/// A reviewer that has exited runs nowhere, so only the tab it shares with the agent leads to it.
#[test]
fn cleaning_a_recorded_pane_closes_the_reviewers_that_exited_beside_it() {
    let mut shared = Shared::new("pane-clean-exited");
    shared.holds(&[
        ("block:r1", "review-t1-strict"),
        ("block:b", AGENT),
        ("block:r9", "review-t9-strict"),
        ("block:theirs", "review-t1-other"),
    ]);
    shared.runs("block:r1", "");
    shared.runs("block:r9", "");
    shared.works_in("block:theirs", &shared.root);
    let result = shared.clean().expect("clean");
    assert_eq!(result.workspace_warning, None);
    assert_eq!(shared.closed(), ["block:r1", "block:b"]);
}

#[test]
fn a_reviewer_whose_place_is_unknown_stays_open_and_blocks_no_cleanup() {
    let mut shared = Shared::new("pane-clean-unsure");
    let worktree = shared.worktree();
    shared.holds(&[("block:r1", "review-t1-strict"), ("block:b", AGENT)]);
    shared.works_unseen("block:r1", None);
    let result = shared.clean().expect("clean");
    assert_eq!(result.workspace, WorkspaceCleanup::Removed);
    assert_eq!(result.warning, None);
    let warning = result.workspace_warning.expect("named");
    assert!(
        warning.contains("left review-t1-strict in rex pane session:stub/block:r1 open"),
        "{warning}"
    );
    assert_eq!(shared.closed(), ["block:b"]);
    assert!(!worktree.exists());

    // Alone, with the recorded pane and the worktree gone: nothing was closed.
    let mut shared = Shared::new("pane-clean-unsure-gone");
    shared.holds(&[("block:r1", "review-t1-strict")]);
    shared.works_unseen("block:r1", None);
    fs::remove_dir_all(shared.worktree()).expect("remove");
    let result = shared.clean().expect("clean");
    assert_eq!(result.worktree, WorktreeCleanup::Missing);
    assert_eq!(result.workspace, WorkspaceCleanup::Missing);
    let warning = result.workspace_warning.expect("named");
    assert!(warning.contains("session:stub/block:r1"), "{warning}");
    assert!(shared.closed().is_empty());
}

#[test]
fn a_recorded_pane_that_moves_while_it_closes_is_closed_where_it_went() {
    let shared = Shared::new("pane-close-moves");
    fs::write(shared.root.join("close-moves"), "session:stub").expect("marker");
    shared.clear_log();
    shared.resolves("session:there");
    shared.close(rex::Closing::Launch).expect("closed");
    assert_eq!(shared.closed(), ["block:b", "block:b"]);
    let log = rex_log(&shared.root);
    let sessions: Vec<_> = log
        .lines()
        .filter(|line| line.contains("block.close"))
        .map(|line| line.contains("\"session_id\":\"session:there\""))
        .collect();
    assert_eq!(sessions, [false, true], "{log}");

    // Already closed is closed.
    let shared = Shared::new("pane-closed");
    shared.holds(&[]);
    shared.clear_log();
    shared.close(rex::Closing::Launch).expect("closed");
    assert!(shared.closed().is_empty());
}

#[test]
fn the_agents_new_pane_beside_a_recorded_one_is_closed_with_it() {
    let shared = Shared::new("pane-close-both");
    shared.holds(&[("block:b", "exited agent"), ("block:c", AGENT)]);
    let close = || {
        shared.clear_log();
        shared.close(rex::Closing::Dispatch)
    };
    shared.works_in("block:c", &shared.worktree());
    close().expect("closed");
    assert_eq!(shared.closed(), ["block:c", "block:b"]);
    shared.works_in("block:c", &shared.root);
    close().expect("closed");
    assert_eq!(shared.closed(), ["block:b"], "another board's stays");
}

/// Nothing leads from a pane that was closed by hand to the reviewer beside it.
#[test]
fn a_reviewer_that_outlived_the_recorded_pane_is_closed_before_its_worktree_goes() {
    let mut shared = Shared::new("pane-orphan");
    let worktree = shared.worktree();
    shared.holds(&[
        ("block:theirs", "review-t1-strict"),
        ("block:r1", "review-t1-strict"),
        ("block:r9", "review-t9-strict"),
    ]);
    shared.works_in("block:theirs", &shared.root);
    shared.works_in("block:r9", &worktree);

    shared.works_unseen("block:r1", Some(&worktree));
    let result = shared.clean().expect("clean");
    assert_eq!(result.workspace, WorkspaceCleanup::Removed);
    assert_eq!(shared.closed(), ["block:r1"]);
    assert!(!worktree.exists());
}

/// The worktree was deleted by hand too, and its path resolves no more.
#[test]
fn a_reviewer_that_outlived_its_worktree_is_closed() {
    let mut shared = Shared::new("pane-orphan-gone");
    let worktree = shared.worktree();
    shared.holds(&[("block:r1", "review-t1-strict")]);
    shared.works_in("block:r1", &worktree.canonicalize().expect("worktree"));
    fs::remove_dir_all(&worktree).expect("remove");
    let result = shared.clean().expect("clean");
    assert_eq!(result.worktree, WorktreeCleanup::Missing);
    assert_eq!(shared.closed(), ["block:r1"]);
}

#[test]
fn a_relaunch_closes_the_reviewer_its_new_tab_would_not_lead_to() {
    let mut shared = Shared::new("pane-orphan-relaunch");
    shared.holds(&[("block:r1", "review-t1-strict")]);
    shared.works_in("block:r1", &shared.worktree());
    let result = shared.relaunch().expect("relaunch");
    assert_eq!(result.record.session, "session:stub/window:w");
    assert_eq!(shared.closed(), ["block:r1"]);
    let log = rex_log(&shared.root);
    assert!(
        log.find("block.close") < log.find("session.new_window"),
        "{log}"
    );
}

#[test]
fn a_relaunch_leaves_a_reviewer_whose_place_is_unknown_and_names_it() {
    let mut shared = Shared::new("pane-relaunch-unsure");
    shared.holds(&[("block:r1", "review-t1-strict")]);
    shared.works_unseen("block:r1", None);
    let result = shared.relaunch().expect("relaunch");
    assert_eq!(result.record.session, "session:stub/window:w");
    assert!(shared.closed().is_empty());
    let warning = result.warning.expect("named");
    assert!(warning.contains("session:stub/block:r1"), "{warning}");
}

/// The board asks this on its event loop, where a look at every session would hold it up.
#[test]
fn whether_a_worktree_is_still_missing_is_told_without_asking_rex() {
    let mut shared = Shared::new("pane-still-missing");
    shared.holds(&[]);
    let look = |shared: &mut Shared| {
        shared.clear_log();
        let (state, host) = (&shared.state, &mut shared.host);
        let preview = inspect_still_missing(state, shared.id, HostKind::Rex, host);
        assert_eq!(rex_log(&shared.root), "");
        preview
    };
    assert_eq!(look(&mut shared), None, "it is there");
    fs::remove_dir_all(shared.worktree()).expect("remove");
    let preview = look(&mut shared).expect("gone");
    assert!(
        preview.inspection.workspace_exists,
        "for a close to find out"
    );
    let (state, host) = (&shared.state, &mut shared.host);
    let outside = inspect_still_missing(state, shared.id, HostKind::Standalone, host);
    assert!(!outside.expect("gone").inspection.workspace_exists);
}

#[test]
fn a_reviewer_of_another_board_in_the_shared_tab_is_not_this_tasks() {
    let shared = Shared::new("pane-review-theirs");
    let find = || {
        let (program, worktree) = (shared.root.join("rex"), shared.worktree());
        rex::review_block(&program, PANE, "review-t1-strict", &worktree).expect("read")
    };
    shared.holds(&[
        ("block:b", AGENT),
        ("block:theirs", "review-t1-strict"),
        ("block:r1", "review-t1-strict"),
    ]);
    shared.works_in("block:theirs", &shared.root);
    shared.works_in("block:r1", &shared.worktree());
    let found = find().expect("this task's");
    assert_eq!(found.pane_id, "session:stub/block:r1");
    shared.holds(&[("block:b", AGENT), ("block:theirs", "review-t1-strict")]);
    assert_eq!(find(), None);
}

/// A launch whose record could not be saved closes the pane it opened, not the tab around it.
#[test]
fn a_launch_into_a_shared_tab_is_taken_back_with_its_pane_only() {
    let mut shared = Shared::new("pane-undo");
    assert_eq!(shared.undo(), None);
    assert_eq!(shared.closed(), ["block:b"]);
    assert!(!shared.worktree().exists());
}

#[test]
fn a_new_tab_opens_near_a_recorded_pane_only_once_that_is_gone() {
    let shared = Shared::new("pane-near");
    let here = rex::RexHere {
        block: None,
        session: Some("session:here".into()),
    };
    let near = || {
        rex::tab_session(
            &shared.root.join("rex"),
            Some(PANE),
            &here,
            (AGENT, &shared.root),
        )
    };
    let refused = near().expect_err("open");
    assert!(
        refused.contains("rex pane session:stub/block:b is still open"),
        "{refused}"
    );
    shared.holds(&[]);
    assert_eq!(near().as_deref(), Ok("session:stub"));
    fs::write(shared.root.join("gone"), "").expect("gone");
    assert_eq!(near().as_deref(), Ok("session:here"));
}

#[test]
fn a_relaunch_records_the_pane_its_agent_runs_in() {
    // Exited: a new pane beside it takes its place.
    let mut shared = Shared::new("pane-replace");
    shared.runs("block:b", "");
    let result = shared.relaunch().expect("relaunch");
    assert_eq!(result.record.session, SPLIT);
    assert_eq!(shared.closed(), ["block:b"]);
    let log = rex_log(&shared.root);
    assert!(!log.contains("new_window"), "{log}");
    // The launcher is still there: a cleanup of the new record takes it away.
    let launchers = || {
        let launchers = fs::read_dir(shared.root.join("state/launchers")).expect("launchers");
        launchers.count()
    };
    assert!(launchers() > 0);
    rex_layout(
        &shared.root,
        &["window:w"],
        &[("block:c", AGENT, "window:w")],
    );
    let host = &mut shared.host;
    clean_with_host(&mut shared.state, shared.id, HostKind::Rex, host).expect("clean");
    assert_eq!(launchers(), 0);

    // Its label gone and only a shell in it: the agent gets a pane beside it.
    let mut shared = Shared::new("pane-add");
    shared.holds(&[("block:b", "notes")]);
    shared.runs("block:b", "-zsh");
    assert_eq!(shared.relaunch().expect("relaunch").record.session, SPLIT);
    assert!(rex_log(&shared.root).contains("\"anchor_id\":\"block:b\""));
    assert!(shared.closed().is_empty());

    // A shell a restart left is typed into, also in the pane that took the recorded one's place.
    let mut shared = Shared::new("pane-type");
    shared.holds(&[("block:b", "exited agent"), ("block:c", AGENT)]);
    let worktree = shared.worktree();
    rex_reports(&shared.root, &[], "-zsh", Some(&worktree));
    assert_eq!(shared.relaunch().expect("relaunch").record.session, SPLIT);
    let log = rex_log(&shared.root);
    assert!(log.contains("-b block:c write"), "{log}");

    // Running: refused, and nothing opens.
    let mut shared = Shared::new("pane-busy");
    let error = shared.relaunch().expect_err("it runs").to_string();
    assert!(
        error.contains("t1-implementer still runs in rex pane session:stub/block:b"),
        "{error}"
    );
    assert!(!rex_log(&shared.root).contains("new_"));
}

#[test]
fn an_interrupted_launch_into_a_shared_tab_is_picked_up_as_its_pane() {
    let mut shared = Shared::new("pane-interrupted");
    let worktree = PathBuf::from(shared.record().worktree);
    shared.works_in("block:b", &worktree);
    let pending = rex::pending_id(&worktree);

    let note = shared.note(&pending, true, None);
    assert_eq!(shared.host.launched_session(&note), Ok(Some(PANE.into())));
    shared.works_unseen("block:b", Some(&worktree));
    assert_eq!(shared.host.launched_session(&note), Ok(Some(PANE.into())));
    shared.works_in("block:b", &worktree);
    let own_tab = shared.note(&pending, false, None);
    assert_eq!(
        shared.host.launched_session(&own_tab),
        Ok(Some("session:stub/window:w".into())),
        "a tab of its own is still picked up whole"
    );

    // A relaunch was stopped after it closed the recorded pane, its agent in a new one.
    shared.holds(&[("block:c", AGENT)]);
    shared.works_in("block:c", &worktree);
    let note = shared.note(PANE, false, None);
    assert_eq!(shared.host.launched_session(&note), Ok(Some(SPLIT.into())));

    // One of that name somewhere else may be it, unless it was there before.
    shared.works_in("block:c", &shared.root);
    let error = shared.host.launched_session(&note).expect_err("unsure");
    assert!(error.contains("opened the rex pane labelled"), "{error}");
    let before = shared.host.tabs_named(AGENT).expect("listed");
    assert_eq!(before, ["session:stub/window:w", SPLIT]);
    let before: Vec<_> = before.iter().map(String::as_str).collect();
    let note = shared.note(PANE, false, Some(&before));
    assert_eq!(shared.host.launched_session(&note), Ok(None));
}

#[test]
fn a_reviewer_opens_beside_the_recorded_pane_and_never_beside_a_neighbour() {
    let shared = Shared::new("pane-review");
    let program = shared.root.join("rex");
    let command = ["true".to_string()];
    let open = || {
        shared.clear_log();
        let cwd = Path::new("/");
        rex::open_review_block(
            &program,
            PANE,
            Some(AGENT),
            "review-t1-strict",
            cwd,
            &command,
        )
    };
    for label in [AGENT, "notes"] {
        shared.holds(&[("block:b", label)]);
        assert_eq!(open(), Ok(SPLIT.into()));
        assert!(rex_log(&shared.root).contains("\"anchor_id\":\"block:b\""));
    }
    shared.holds(&[]);
    assert!(matches!(open(), Err(RootPaneError::WorkspaceGone(_))));
}

const TAB: &str = "session:stub/window:w";

/// A task whose agent was dispatched into the tab `window:w` of its own, where another task's agent
/// was opened since.
fn own_tab(name: &str) -> Shared {
    let mut shared = Shared::new(name);
    let record = Dispatch {
        session: TAB.into(),
        ..shared.record()
    };
    shared
        .state
        .record_dispatch(shared.id, record)
        .expect("record");
    shared
}

impl Shared {
    /// tsk runs in `block` of the shared tab, and places agents by `placement`.
    fn tsk_in(&mut self, block: &str, placement: &str) {
        self.profiles = placing(placement);
        // Rex is asked session by session, so each block is found where it is.
        fs::write(self.root.join("resolve-missing"), "").expect("flag");
        self.host = SystemDispatchHost::in_state_dir(self.root.join("state"))
            .on(HostKind::Rex)
            .with_rex(self.root.join("rex"))
            .in_rex(rex::RexHere {
                block: Some(block.into()),
                session: None,
            });
    }

    /// Take the launch on record back, as when its record could not be saved.
    fn undo(&mut self) -> Option<LeftBehind> {
        let (project, record) = (self.root.join("repo"), self.record());
        let worktree = self.worktree();
        self.host.adopt_launch(&record.session, &project, &worktree);
        self.clear_log();
        undo_launch(&mut self.host, 1, &record, &worktree_undo(project))
    }
}

#[test]
fn cleaning_an_agents_own_tab_leaves_another_tasks_agent_running_in_it() {
    let mut shared = own_tab("tab-shared-clean");
    let worktree = shared.worktree();
    shared.holds(&[
        ("block:b", AGENT),
        ("block:r1", "review-t1-strict"),
        ("block:r9", "review-t9-strict"),
    ]);
    shared.works_in("block:r1", &worktree);
    let result = shared.clean().expect("clean");
    assert_eq!(shared.closed(), ["block:r1", "block:b"]);
    assert_eq!(result.workspace, WorkspaceCleanup::Removed);
    assert_eq!(
        result.workspace_warning.as_deref(),
        Some("rex tab session:stub/window:w stays open: it holds t9-implementer, review-t9-strict")
    );
    assert!(!worktree.exists());

    // Its own agent is gone by now: nothing of it is left to close.
    let mut shared = own_tab("tab-shared-gone");
    shared.holds(&[]);
    let result = shared.clean().expect("clean");
    assert!(shared.closed().is_empty());
    assert_eq!(result.workspace, WorkspaceCleanup::Missing);
    assert!(result
        .workspace_warning
        .expect("said")
        .contains("t9-implementer"));
}

#[test]
fn a_shared_own_tab_closes_nothing_that_may_be_someone_elses() {
    // The agent may run on under another label, in the worktree or out of sight.
    let mut shared = own_tab("tab-shared-renamed");
    let worktree = shared.worktree();
    shared.holds(&[("block:b", "notes")]);
    let runs: [&dyn Fn(&Shared); 2] =
        [&|shared| shared.works_in("block:b", &worktree), &|shared| {
            shared.works_unseen("block:b", None)
        }];
    for run in runs {
        run(&shared);
        let error = shared.clean().expect_err("unsure").reason();
        assert!(
            error.contains("rex pane session:stub/block:b runs"),
            "{error}"
        );
        assert!(shared.closed().is_empty());
        assert!(worktree.exists());
    }

    // Another board has a task of the same number.
    let mut shared = own_tab("tab-shared-number");
    let worktree = shared.worktree();
    shared.holds(&[("block:theirs", AGENT), ("block:b", AGENT)]);
    shared.works_in("block:theirs", &shared.root);
    shared.works_unseen("block:b", None);
    let error = shared.clean().expect_err("unsure").reason();
    assert!(error.contains("cannot tell"), "{error}");
    shared.works_in("block:b", &worktree);
    shared.clean().expect("clean");
    assert_eq!(shared.closed(), ["block:b"]);
}

#[test]
fn a_launch_taken_back_leaves_another_tasks_agent_in_its_tab() {
    let mut shared = own_tab("tab-shared-undo");
    assert_eq!(shared.undo(), None, "a neighbour is nothing it left behind");
    assert_eq!(shared.closed(), ["block:b"]);
    assert!(!shared.worktree().exists());

    // The launch's pane is in the tab under another label, or under none that is known.
    for label in ["notes", "t9-reviewer"] {
        let mut shared = own_tab("tab-shared-undo-unsure");
        shared.holds(&[("block:b", label)]);
        shared.works_in("block:b", &shared.root);
        let left = shared.undo().expect("left");
        assert!(shared.closed().is_empty());
        assert!(left.worktree && left.workspace_open, "{left:?}");
        assert!(left.what.contains("cannot tell which pane"), "{left:?}");
        assert!(shared.worktree().exists());
    }
}

#[test]
fn a_launch_undone_beside_a_neighbour_says_that_it_was_undone() {
    let mut shared = own_tab("tab-shared-undone");
    let (project, record) = (shared.root.join("repo"), shared.record());
    shared
        .host
        .adopt_launch(&record.session, &project, &shared.worktree());
    let launched = Launched {
        record,
        naming: None,
        warning: None,
        undo: worktree_undo(project),
        claim: LaunchClaim::default(),
    };
    let restored = crate::store::StoreError::Restored;
    let error = unrecorded_save(&mut shared.host, 1, &launched, &restored).to_string();
    assert!(error.contains("launch undone"), "{error}");
    assert!(!error.contains("left behind"), "{error}");
    let kept = super::super::launch::RESTORED_LAUNCH_KEPT;
    assert!(!error.contains(kept), "{error}");
}

/// A cleanup leaves the tab to the other task's agent, and the task is dispatched again.
#[test]
fn a_cleaned_task_is_dispatched_again_while_its_old_tab_is_still_open() {
    for (placement, opened) in [("tab", TAB), ("split", SPLIT), ("minimized", SPLIT)] {
        let mut shared = own_tab("tab-shared-again");
        shared.tsk_in("block:board", placement);
        shared.clean().expect("clean");
        assert_eq!(shared.closed(), ["block:b"]);

        // Its agent runs on after all, or may.
        for label in [AGENT, "notes"] {
            shared.holds(&[("block:b", label)]);
            shared.works_unseen("block:b", None);
            let error = shared.relaunch().expect_err("unsure").to_string();
            let says = match label {
                AGENT => "is still open",
                _ => "may be the agent or another program in the task's worktree",
            };
            assert!(error.contains(says), "{error}");
            assert!(!rex_log(&shared.root).contains("session.new_"), "{error}");
        }

        shared.holds(&[]);
        let result = shared.relaunch().expect("relaunch");
        assert_eq!(result.record.session, opened, "{placement}");
        assert!(!result.record.cleaned);
    }
}

/// The board was opened in the tab of an agent that is cleaned up from there.
#[test]
fn cleaning_from_the_agents_own_tab_never_closes_the_pane_tsk_runs_in() {
    let mut shared = own_tab("tab-own-board");
    let worktree = shared.worktree();
    let panes = [
        ("block:me", "shell", "window:w"),
        ("block:b", AGENT, "window:w"),
    ];
    rex_layout(&shared.root, &["window:w"], &panes);
    shared.works_in("block:me", &worktree);
    shared.tsk_in("block:me", "tab");
    let result = shared.clean().expect("clean");
    assert_eq!(shared.closed(), ["block:b"]);
    let warning = result.workspace_warning.expect("said");
    assert!(
        warning.contains("it holds the pane tsk runs in"),
        "{warning}"
    );

    // Only that one is left, whatever tsk was started in.
    let mut shared = own_tab("tab-own-board-left");
    rex_layout(&shared.root, &["window:w"], &panes[..1]);
    shared.works_in("block:me", &shared.worktree());
    shared.tsk_in("block:me", "tab");
    shared.clean().expect("clean");
    assert!(shared.closed().is_empty());

    // An agent that cleans up its own task takes its tab along.
    let mut shared = own_tab("tab-own-agent");
    rex_layout(&shared.root, &["window:w"], &panes);
    shared.tsk_in("block:b", "tab");
    shared.clean().expect("clean");
    assert!(rex_log(&shared.root).contains("session.close_window"));
}

impl Shared {
    /// The tab has only these panes, and no board and no other task's agent.
    fn only(&self, panes: &[(&str, &str)]) {
        let panes: Vec<_> = panes
            .iter()
            .map(|(id, label)| (*id, *label, "window:w"))
            .collect();
        rex_layout(&self.root, &["window:w"], &panes);
    }
}

/// Two boards may have a task of the same number and an agent of the same name, and one opened its
/// agent beside the other's.
#[test]
fn an_own_tab_keeps_the_agent_of_another_boards_task_with_the_same_number() {
    for seen in [true, false] {
        let mut shared = own_tab("tab-same-number");
        let (worktree, elsewhere) = (shared.worktree(), shared.root.clone());
        let works = |shared: &Shared, block: &str, place: &Path| match seen {
            true => shared.works_in(block, place),
            false => shared.works_unseen(block, Some(place)),
        };
        shared.only(&[("block:theirs", AGENT), ("block:b", AGENT)]);
        works(&shared, "block:theirs", &elsewhere);
        works(&shared, "block:b", &worktree);
        let (_, check) = shared.route();
        assert!(
            matches!(&check, AgentCheck::Running { pane, .. } if pane == PANE),
            "{check:?}"
        );
        let result = shared.clean().expect("clean");
        assert_eq!(shared.closed(), ["block:b"]);
        assert!(result.workspace_warning.expect("said").contains(AGENT));
    }

    // Nobody can say whose they are.
    let mut shared = own_tab("tab-same-number-unsure");
    shared.only(&[("block:theirs", AGENT), ("block:b", AGENT)]);
    for block in ["block:theirs", "block:b"] {
        shared.works_unseen(block, None);
    }
    let error = shared.clean().expect_err("unsure").to_string();
    assert!(error.contains("cannot tell whether"), "{error}");
    assert!(shared.closed().is_empty());
}

#[test]
fn an_exited_reviewer_of_another_board_does_not_hide_the_one_that_runs() {
    for session in [PANE, TAB] {
        let shared = Shared::new("review-hidden");
        let label = "review-t1-strict";
        shared.holds(&[
            ("block:b", AGENT),
            ("block:dead", label),
            ("block:r1", label),
        ]);
        shared.runs("block:dead", "");
        shared.works_in("block:r1", &shared.worktree());
        let found = rex::review_block(&shared.root.join("rex"), session, label, &shared.worktree());
        let found = found.expect("read").expect("one");
        assert_eq!(found.pane_id, "session:stub/block:r1", "{session}");
        assert_eq!(found.state, ReviewPaneState::Busy);
    }
}

/// Rex gives up on its server before tsk gives up on Rex.
#[test]
fn a_pane_that_rex_gave_up_waiting_for_may_still_open() {
    let marked = |root: &Path| fs::write(root.join("split-times-out"), "").expect("flag");
    let Err((error, root)) = placed("place-times-out", "split", true, marked) else {
        panic!("it launched");
    };
    let error = error.to_string();
    assert!(error.contains("may still open"), "{error}");
    let worktrees = root.join("state/worktrees/repo");
    assert_eq!(fs::read_dir(worktrees).expect("kept").count(), 1);
    fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn a_tab_that_holds_no_other_task_closes_whole() {
    let mut shared = own_tab("tab-whole");
    let panes = [
        ("block:b", AGENT, "window:w"),
        ("block:r1", "review-t1-strict", "window:w"),
        ("block:r2", "review-t1-pi", "window:w"),
        ("block:d", "diff-t1", "window:w"),
        ("block:x", "notes", "window:w"),
    ];
    rex_layout(&shared.root, &["window:w"], &panes);
    shared.runs("block:x", "vim");
    let result = shared.clean().expect("clean");
    let log = rex_log(&shared.root);
    assert_eq!(log.matches("session.close_window").count(), 1, "{log}");
    assert!(!log.contains("block.close"), "{log}");
    assert_eq!(result.workspace, WorkspaceCleanup::Removed);
    assert_eq!(result.workspace_warning, None);
}

#[test]
fn a_relaunch_goes_beside_another_tasks_agent_that_runs_in_its_tab() {
    let mut shared = own_tab("tab-shared-relaunch");
    let other = [("block:other", "t9-implementer", "window:w")];
    rex_layout(&shared.root, &["window:w"], &other);
    assert!(is_gone(&shared.route().0));
    let result = shared.relaunch().expect("relaunch");
    assert_eq!(result.record.session, TAB);
    assert!(rex_log(&shared.root).contains("\"anchor_id\":\"block:other\""));
    assert!(shared.closed().is_empty());
}

/// Make Rex's answer to opening a pane by `placement` one that names none.
fn unreadable(root: &Path, placement: &str) {
    let method = match placement {
        "split" => "split",
        _ => "layer",
    };
    fs::write(root.join(format!("{method}-unreadable")), "").expect("flag");
}

/// A dispatch by a profile with `placement`, from `block:me` in the tab `window:mine`, or from a
/// terminal that names no block.
fn placed(
    name: &str,
    placement: &str,
    from_block: bool,
    setup: impl FnOnce(&Path),
) -> Result<(Dispatch, PathBuf), (DispatchError, PathBuf)> {
    placed_board(name, placement, from_block, setup)
        .map(|(state, id, _, root, _)| (state.get(id).unwrap().dispatch.clone().unwrap(), root))
}

fn placing(placement: &str) -> crate::agents::AgentProfiles {
    profiles_from(&format!(
        "[agent.implementer]\ncommand = [\"runner\"]\nplacement = \"{placement}\"\n"
    ))
}

/// [`placed`], with the board and its host.
fn placed_board(
    name: &str,
    placement: &str,
    from_block: bool,
    setup: impl FnOnce(&Path),
) -> Result<super::rex::RexDispatched, (DispatchError, PathBuf)> {
    let profiles = placing(placement);
    let here = rex::RexHere {
        block: from_block.then(|| "block:me".into()),
        session: Some("session:mine".into()),
    };
    rex_dispatched_from(name, &profiles, here, |root| {
        let answer = serde_json::json!({"results": [{
            "query": "block:me", "status": "resolved",
            "target": {"kind": "block", "session_id": "session:mine",
                "window_id": "window:mine", "block_id": "block:me"},
        }]});
        fs::write(root.join("resolve.json"), answer.to_string()).expect("resolve");
        setup(root);
    })
}

#[test]
fn a_split_or_minimized_agent_is_closed_and_taken_back_as_its_pane_alone() {
    for placement in ["split", "minimized"] {
        for undone in [false, true] {
            let board = placed_board("place-close", placement, true, |_| {});
            let (mut state, id, mut host, root, project) = board.expect("dispatch");
            let record = state.get(id).unwrap().dispatch.clone().unwrap();
            rex_layout(&root, &["window:mine"], &[BOARD, OPENED]);
            sessions(&root, &["session:mine"]);
            fs::write(root.join("rex.log"), "").expect("log");
            if undone {
                let undo = worktree_undo(project);
                assert_eq!(undo_launch(&mut host, 1, &record, &undo), None);
            } else {
                clean_with_host(&mut state, id, HostKind::Rex, &mut host).expect("clean");
            }
            assert_eq!(closed_blocks(&root), ["block:c"], "{placement}");
            assert!(!Path::new(&record.worktree).exists());
            fs::remove_dir_all(root).expect("cleanup");
        }
    }
}

/// tsk in `block:me` of the tab `window:mine`, and tasks with these titles that nobody started.
fn board_beside(
    name: &str,
    titles: &[&str],
) -> (DomainState, Vec<Uuid>, SystemDispatchHost, PathBuf) {
    let (root, project) = super::rex::rex_repo(name);
    let stub = super::rex::rex_stub(&root, AGENT);
    rex_layout(&root, &["window:mine"], &[BOARD]);
    // Rex is asked session by session, so each block is found where it is.
    fs::write(root.join("resolve-missing"), "").expect("flag");
    sessions(&root, &["session:mine"]);
    let mut state = DomainState::new();
    let scope = TaskScope::Project {
        path: project.to_string_lossy().into_owned(),
    };
    let mut ids = Vec::new();
    for title in titles {
        let to = Some("implementer".into());
        let by = ProvenanceOrigin::Manual;
        let id = state.create_assigned(title, None, scope.clone(), by, None, to);
        let id = id.expect("task");
        state.set_base(id, Some("main".into())).expect("base");
        ids.push(id);
    }
    state.assign_numbers_for_persistence();
    let host = SystemDispatchHost::in_state_dir(root.join("state"))
        .on(HostKind::Rex)
        .with_rex(&stub)
        .in_rex(rex::RexHere {
            block: Some("block:me".into()),
            session: None,
        });
    (state, ids, host, root)
}

const BOARD: (&str, &str, &str) = ("block:me", "tsk board", "window:mine");
const OPENED: (&str, &str, &str) = ("block:c", AGENT, "window:mine");

/// Dispatch `ids` as one marked set, by a profile that splits: how many launched, and what each
/// split opened beside.
fn split_set(
    state: &DomainState,
    ids: &[Uuid],
    host: &mut SystemDispatchHost,
    root: &Path,
) -> (usize, Vec<String>) {
    fs::write(root.join("rex.log"), "").expect("log");
    let profiles = placing("split");
    let jobs: Vec<_> = ids
        .iter()
        .map(|id| check_task(state, *id, &profiles, HostKind::Rex).expect("eligible"))
        .collect();
    let batch = host.begin_launches(jobs);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !batch.all_landed() {
        assert!(std::time::Instant::now() < deadline, "never landed");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let mut launched = 0;
    for (_, outcome) in batch.take_landed() {
        if let Ok(outcome) = outcome {
            outcome.claim.clear();
            launched += 1;
        }
    }
    let anchor = |(_, request): (String, serde_json::Value)| {
        request["anchor_id"].as_str().expect("anchor").to_string()
    };
    (launched, asked(root).into_iter().map(anchor).collect())
}

#[test]
fn each_split_of_a_marked_set_opens_beside_the_one_before() {
    let (state, ids, mut host, root) = board_beside("place-set", &["one", "two", "three"]);
    let panes = ["block:s1", "block:s2", "block:s3"].map(|id| (id, AGENT, "window:mine"));
    let answers = |answers: [&str; 3]| {
        for (turn, block) in answers.iter().enumerate() {
            fs::write(root.join(format!("split-{}", turn + 1)), block).expect("answer");
        }
    };
    rex_layout(
        &root,
        &["window:mine"],
        &[BOARD, panes[0], panes[1], panes[2]],
    );
    answers(["block:s1", "block:s2", "block:s3"]);
    let anchors = |all: [&str; 3]| all.map(str::to_string).to_vec();
    assert_eq!(
        split_set(&state, &ids, &mut host, &root),
        (3, anchors(["block:me", "block:s1", "block:s2"]))
    );
    // One that did not open is no neighbour for the next.
    answers(["block:s1", "", "block:s3"]);
    assert_eq!(
        split_set(&state, &ids, &mut host, &root),
        (2, anchors(["block:me", "block:s1", "block:s1"]))
    );
    // Neither is one that was closed, and another set begins at tsk's own pane.
    rex_layout(&root, &["window:mine"], &[BOARD, panes[1]]);
    answers(["block:s1", "block:s2", "block:s3"]);
    assert_eq!(
        split_set(&state, &ids, &mut host, &root),
        (3, anchors(["block:me", "block:me", "block:s2"]))
    );
    fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn an_interrupted_split_or_minimized_launch_is_recorded_as_its_pane() {
    for placement in ["split", "minimized"] {
        let (mut state, ids, mut host, root) = board_beside("place-interrupted", &["Cut off"]);
        unreadable(&root, placement);
        let profiles = placing(placement);
        let mut dispatch = || {
            let host = &mut host;
            run_with_host(&mut state, ids[0], &profiles, false, HostKind::Rex, host)
        };
        dispatch().expect_err("Rex named no pane");

        // It had opened: the agent runs in the launch's worktree, in the tab of the board.
        let opened = asked(&root);
        let (_, request) = opened.last().expect("opened");
        let options = &request["layout"]["block"]["options"];
        let worktree = PathBuf::from(options["cwd"].as_str().expect("cwd"));
        let launcher = options["command"].as_array().expect("command").last();
        let launcher = launcher.and_then(|path| path.as_str()).expect("launcher");
        fs::remove_file(launcher).expect("it ran");
        rex_layout(&root, &["window:mine"], &[BOARD, OPENED]);
        works_in(&root, "block:c", &worktree);
        fs::write(root.join("rex.log"), "").expect("log");
        let found = dispatch().expect("picked up");
        assert_eq!(found.record.session, "session:mine/block:c", "{placement}");
        assert!(!rex_log(&root).contains("session.new_"));
        fs::remove_dir_all(root).expect("cleanup");
    }
}

/// What Rex was asked to open or change, each as its method and request.
fn asked(root: &Path) -> Vec<(String, serde_json::Value)> {
    rex_log(root)
        .lines()
        .filter_map(|line| line.strip_prefix("api call session."))
        .map(|call| {
            let (method, request) = call.split_once(' ').expect("a request");
            let request = serde_json::from_str(request).expect("json");
            (method.to_string(), request)
        })
        .collect()
}

#[test]
fn the_placement_decides_what_a_launch_opens_and_records() {
    let methods = |asked: &[(String, serde_json::Value)]| -> Vec<String> {
        asked.iter().map(|(method, _)| method.clone()).collect()
    };
    let (record, root) = placed("place-tab", "tab", true, |_| {}).expect("tab");
    assert_eq!(record.session, "session:mine/window:w");
    assert_eq!(methods(&asked(&root)), ["new_window"]);
    fs::remove_dir_all(root).expect("cleanup");

    let (record, root) = placed("place-split", "split", true, |_| {}).expect("split");
    assert_eq!(record.session, "session:mine/block:c");
    let calls = asked(&root);
    assert_eq!(methods(&calls), ["new_split"]);
    let split = &calls[0].1;
    assert_eq!(split["session_id"], "session:mine");
    assert_eq!(split["anchor_id"], "block:me");
    assert_eq!(split["focus"], false);
    let block = &split["layout"]["block"];
    assert_eq!(block["label"], AGENT);
    assert_eq!(block["options"]["cwd"], record.worktree);
    assert_eq!(block["options"]["exit"]["on_completion"], false);
    fs::remove_dir_all(root).expect("cleanup");

    let (record, root) = placed("place-min", "minimized", true, |_| {}).expect("minimized");
    assert_eq!(record.session, "session:mine/block:c");
    let calls = asked(&root);
    assert_eq!(methods(&calls), ["new_layer", "set_layer_state"]);
    let layer = &calls[0].1;
    assert_eq!(layer["window_id"], "window:mine");
    assert_eq!(layer["focus"], false);
    assert_eq!(layer["layout"]["block"]["label"], AGENT);
    assert_eq!(
        calls[1].1,
        serde_json::json!({"session_id": "session:mine", "layer_id": "layer:f",
            "state": "minimized", "focus": false})
    );
    fs::remove_dir_all(root).expect("cleanup");
}

/// The launch goes by the settings of its check, whatever `config.toml` says once it runs.
#[test]
fn a_launch_opens_by_the_project_and_dispatch_settings_it_was_checked_with() {
    for (project, dispatch, on_disk, method) in [
        ("", "split", "tab", "new_split"),
        ("split", "tab", "tab", "new_split"),
        ("tab", "split", "split", "new_window"),
        ("minimized", "split", "tab", "new_layer"),
    ] {
        let (state, ids, mut host, root) = board_beside("place-layers", &["Fix it"]);
        let config = |project: &str, dispatch: &str| {
            let line = |value: &str| match value {
                "" => String::new(),
                value => format!("placement = \"{value}\"\n"),
            };
            format!(
                "[agent.implementer]\ncommand = [\"runner\"]\n[project.\"{}\"]\n{}[dispatch]\n{}",
                root.join("repo").display(),
                line(project),
                line(dispatch)
            )
        };
        let document = crate::agents::ConfigDocument::parse(&config(project, dispatch));
        let profiles = document.agent_profiles().expect("profiles");
        let settings = document.dispatch_settings().expect("dispatch");
        let job = check_with_host(&state, ids[0], &profiles, false, HostKind::Rex, &mut host)
            .expect("check")
            .with_dispatch_settings(Ok(settings));
        fs::create_dir_all(root.join("state")).expect("state");
        fs::write(root.join("state/config.toml"), config(on_disk, on_disk)).expect("config");
        launch_with_host(&job, None, &mut host).expect("launch");
        assert_eq!(asked(&root)[0].0, method, "{project:?} {dispatch:?}");
        fs::remove_dir_all(root).expect("cleanup");
    }
}

#[test]
fn without_a_pane_to_open_beside_an_agent_gets_a_tab() {
    for placement in ["split", "minimized"] {
        let (record, root) = placed("place-nowhere", placement, false, |_| {}).expect("tab");
        assert_eq!(record.session, "session:mine/window:w", "{placement}");
        fs::remove_dir_all(root).expect("cleanup");
    }
    let host = |kind| {
        let here = rex::RexHere {
            block: Some("block:me".into()),
            session: None,
        };
        SystemDispatchHost::in_state_dir(std::env::temp_dir())
            .on(kind)
            .in_rex(here)
    };
    let split = AgentPlacement::Split;
    assert_eq!(host(HostKind::Rex).placement(split), split);
    for elsewhere in [host(HostKind::Rex).serving(), host(HostKind::Herdr)] {
        assert_eq!(elsewhere.placement(split), AgentPlacement::Tab);
    }
}

#[test]
fn an_agent_that_could_not_be_minimized_runs_and_is_recorded() {
    let mut shared = Shared::new("place-stays");
    fs::write(shared.root.join("layer-stays"), "").expect("flag");
    shared.resolves("session:stub");
    let here = rex::RexHere {
        block: Some("block:b".into()),
        session: None,
    };
    // Rex named no tab for the block: nothing opens in a tab that tsk is not in.
    let open = |shared: &Shared| {
        let (rex, minimized) = (shared.root.join("rex"), AgentPlacement::Minimized);
        rex::open_agent(
            &rex,
            minimized,
            None,
            &here,
            None,
            AGENT,
            &shared.root,
            &["true".into()],
        )
    };
    shared.clear_log();
    assert!(matches!(open(&shared), Err(OpenSessionError::Failed(_))));
    assert!(!rex_log(&shared.root).contains("new_layer"));
    let answer = fs::read_to_string(shared.root.join("resolve.json")).expect("resolve");
    let answer = answer.replace("\"kind\"", "\"window_id\":\"window:w\",\"kind\"");
    fs::write(shared.root.join("resolve.json"), answer).expect("resolve");
    let (place, pane, note) = open(&shared).expect("open");
    assert_eq!((place.as_str(), pane.as_str()), (SPLIT, SPLIT));
    let note = note.expect("said");
    assert!(note.contains("could not be minimized"), "{note}");
    // Nothing opens beside a recorded pane that is still there.
    let command = ["true".to_string()];
    let (worktree, near) = (shared.worktree(), Some(PANE));
    let split = AgentPlacement::Split;
    let refused = shared
        .host
        .open_agent_session(split, near, AGENT, &worktree, &command);
    assert!(
        matches!(&refused, Err(OpenSessionError::Failed(why)) if why.contains("still open")),
        "{refused:?}"
    );
}

#[test]
fn a_pane_that_rex_does_not_name_is_looked_for_as_a_pane() {
    for placement in ["split", "minimized"] {
        let unreadable = |root: &Path| unreadable(root, placement);
        let Err((error, root)) = placed("place-unsure", placement, true, unreadable) else {
            panic!("recorded a pane nobody named");
        };
        let error = error.to_string();
        assert!(
            error.contains("t1-implementer pane may have opened"),
            "{error}"
        );
        assert!(error.contains(" kept"), "the worktree stays: {error}");
        assert!(!rex_log(&root).contains("block.close"));
        let notes: Vec<_> = fs::read_dir(root.join("state/launching"))
            .expect("notes")
            .filter_map(|entry| fs::read_to_string(entry.expect("entry").path()).ok())
            .collect();
        assert!(
            notes
                .iter()
                .any(|note| note.replace(' ', "").contains("\"shares_tab\":true")),
            "{notes:?}"
        );
        fs::remove_dir_all(root).expect("cleanup");
    }
}

#[test]
fn a_relaunch_whose_pane_is_gone_opens_by_the_setting_of_now() {
    let mut shared = Shared::new("place-again");
    shared.holds(&[]);
    shared.tsk_in("block:board", "split");
    let result = shared.relaunch().expect("relaunch");
    assert_eq!(result.record.session, SPLIT);
    let log = rex_log(&shared.root);
    assert!(log.contains("\"anchor_id\":\"block:board\""), "{log}");
}
