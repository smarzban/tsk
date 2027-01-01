//! Going to the pane of a task's agent, in Rex and in Herdr.
#![cfg(unix)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::json;

use super::super::{
    focus_agent_with_host, rex, FocusError, FocusRequest, HostKind, PaneFocus, SystemDispatchHost,
};
use super::record::elsewhere;
use super::{rex_reports, rex_stub};
use crate::domain::{
    AgentHost, Assignee, Dispatch, DomainState, ProvenanceOrigin, Task, TaskScope,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "tsk-focus-test-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("mkdir");
        Self(dir)
    }

    /// tsk in the Rex block `block:b`, which `session` holds.
    fn host(&self, session: &str) -> SystemDispatchHost {
        let found = format!(
            r#"{{"results":[{{"query":"block:b","status":"resolved","target":{{"kind":"block","block_id":"block:b","session_id":"{session}","window_id":"window:w"}}}}]}}"#
        );
        fs::write(self.0.join("resolve.json"), found).expect("resolve");
        SystemDispatchHost::in_state_dir(self.0.join("state"))
            .on(HostKind::Rex)
            .with_rex(self.0.join("rex"))
            .in_rex(rex::RexHere {
                block: Some("block:b".into()),
                session: None,
            })
    }

    fn clients(&self, clients: &[&str]) {
        let listed = format!(r#"{{"clients":[{}]}}"#, clients.join(","));
        fs::write(self.0.join("clients.json"), listed).expect("clients");
    }

    fn calls(&self, containing: &str) -> Vec<String> {
        let log = fs::read_to_string(self.0.join("rex.log")).unwrap_or_default();
        let calls = log.lines().filter(|line| line.contains(containing));
        calls.map(str::to_string).collect()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn record(host: AgentHost) -> Dispatch {
    Dispatch {
        worktree: "/w".into(),
        branch: "tsk/t1-fix".into(),
        host,
        session: "session:stub/window:w".into(),
        ..elsewhere()
    }
}

/// T1, dispatched to `builder` and given to `other` since.
fn task(record: Dispatch) -> Task {
    let mut state = DomainState::new();
    let id = state
        .create_assigned(
            "Fix it",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
            Some("builder".into()),
        )
        .expect("task");
    state.assign_numbers_for_persistence();
    state.record_dispatch(id, record.clone()).expect("record");
    state
        .assign(id, Some(Assignee::agent("other")))
        .expect("assign");
    // As given: recording a dispatch makes it a live one.
    Task {
        dispatch: Some(record),
        ..state.get(id).expect("task").clone()
    }
}

fn request() -> FocusRequest {
    FocusRequest::new(&task(record(AgentHost::Rex)), HostKind::Rex).expect("request")
}

#[test]
fn the_agents_own_block_gets_the_focus_and_the_app_stays_on_its_session() {
    let temp = TempDir::new();
    rex_stub(&temp.0, "t1-builder");
    let mut host = temp.host("session:stub");
    let focus = focus_agent_with_host(&request(), &mut host).expect("focused");
    assert_eq!(focus, PaneFocus::Shown);
    let calls = temp.calls("session.focus_block");
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].contains(r#""block_id":"block:b""#), "{calls:?}");
    assert!(calls[0].contains(r#""session_id":"session:stub""#));
    assert!(temp.calls("session.select").is_empty());
}

#[test]
fn a_minimized_agent_comes_back_before_it_gets_the_focus() {
    let temp = TempDir::new();
    rex_stub(&temp.0, "t1-builder");
    let mut host = temp.host("session:stub");
    let layers = |tiled: &str, state: &str| {
        let windows = format!(
            r#"{{"windows":[{{"window_id":"window:w","layers":[
                {{"layer_id":"layer:t","kind":"tiled","blocks":[{tiled}]}},
                {{"layer_id":"layer:o","kind":"floating","state":"minimized","blocks":[{{"block_id":"block:o"}}]}},
                {{"layer_id":"layer:f","kind":"floating"{state},"blocks":[{{"block_id":"block:b"}}]}}]}}]}}"#
        );
        fs::write(temp.0.join("windows.json"), windows).expect("windows");
    };
    let beside = r#"{"block_id":"block:x"}"#;
    layers(beside, "");
    focus_agent_with_host(&request(), &mut host).expect("focused");
    assert!(temp.calls("set_layer_state").is_empty(), "it is in sight");

    // Every pane that is left in the tab may be a floating one.
    let minimized = r#","state":"minimized""#;
    layers("", minimized);
    focus_agent_with_host(&request(), &mut host).expect("focused");
    assert_eq!(temp.calls("set_layer_state").len(), 1);

    layers(beside, minimized);
    let focus = focus_agent_with_host(&request(), &mut host).expect("focused");
    assert_eq!(focus, PaneFocus::Shown);
    let calls = temp.calls("api call session.");
    let [.., restored, focused] = calls.as_slice() else {
        panic!("{calls:?}");
    };
    assert_eq!(
        restored,
        r#"api call session.set_layer_state {"focus":true,"layer_id":"layer:f","session_id":"session:stub","state":"normal"}"#
    );
    assert!(focused.contains("session.focus_block"), "{focused}");

    // Rex says whether the pane was reached: a layer that stays as it was does not.
    fs::write(temp.0.join("layer-stays"), "").expect("flag");
    let calls = || {
        let calls = temp.calls("api call session.");
        [calls.len(), temp.calls("set_layer_state").len()]
    };
    let before = calls();
    let focus = focus_agent_with_host(&request(), &mut host).expect("focused");
    assert_eq!(focus, PaneFocus::Shown);
    let asked = temp.calls("api call session.");
    assert!(asked.last().expect("asked").contains("focus_block"));
    // The layer and the focus.
    assert_eq!(calls(), [before[0] + 2, before[1] + 1], "{asked:?}");
}

#[test]
fn a_minimized_agent_is_brought_back_in_the_session_its_tab_moved_to() {
    let temp = TempDir::new();
    let stub = rex_stub(&temp.0, "t1-builder");
    temp.host("session:there");
    fs::write(temp.0.join("away"), "session:stub").expect("away");
    let blocks = r#"{"blocks":[
        {"block_id":"block:x","label":"tsk","window_id":"window:w","layer_id":"layer:t"},
        {"block_id":"block:b","label":"t1-builder","window_id":"window:w","layer_id":"layer:f"}]}"#;
    fs::write(temp.0.join("blocks.json"), blocks).expect("blocks");
    let windows = r#"{"windows":[{"window_id":"window:w","layers":[
        {"layer_id":"layer:f","kind":"floating","state":"minimized","blocks":[{"block_id":"block:b"}]}]}]}"#;
    fs::write(temp.0.join("windows.json"), windows).expect("windows");
    let here = rex::RexHere {
        block: Some("block:b".into()),
        session: None,
    };
    let focus = rex::focus_block(&stub, &here, "session:stub/block:b");
    assert_eq!(focus, Ok(PaneFocus::Shown));
    for method in ["set_layer_state", "focus_block"] {
        let calls = temp.calls(method);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert!(calls[0].contains("session:there"), "{calls:?}");
    }
}

#[test]
fn an_agent_in_another_session_is_shown_by_the_app_or_said_to_be_there() {
    let temp = TempDir::new();
    rex_stub(&temp.0, "t1-builder");
    let mut host = temp.host("session:board");
    let mut go = || focus_agent_with_host(&request(), &mut host).expect("focused");
    let other = r#"{"client_id":"client:other","info":{"kind":"app"},"connection_state":"connected","session_ids":["session:x"]}"#;
    let stale = r#"{"client_id":"client:stale","info":{"kind":"app"},"connection_state":"lost","session_ids":["session:board"]}"#;
    let cli = r#"{"client_id":"client:cli","info":{"kind":"cli"},"connection_state":"connected","session_ids":["session:board"]}"#;
    let app = r#"{"client_id":"client:app","info":{"kind":"app"},"connection_state":"connected","session_ids":["session:board"]}"#;
    temp.clients(&[other, stale, cli, app]);
    assert_eq!(go(), PaneFocus::Shown);
    let asked = "do session.select session_id=session:stub window_id=window:w -C client:app";
    assert_eq!(temp.calls("session.select"), [asked]);
    // Rex may leave the state out, or name one that tsk does not know.
    for state in ["", r#""connection_state":"reconnecting","#] {
        let unsure = app.replace(r#""connection_state":"connected","#, state);
        temp.clients(&[stale, &unsure]);
        assert_eq!(go(), PaneFocus::Shown);
    }
    assert_eq!(temp.calls("session.select"), [asked; 3]);

    // No app that shows tsk, or two of them: none is asked.
    for clients in [&[other, stale, cli][..], &[app, app]] {
        temp.clients(clients);
        assert_eq!(go(), PaneFocus::OtherSession);
    }
    assert_eq!(temp.calls("session.select").len(), 3);

    temp.clients(&[app]);
    fs::write(temp.0.join("select-fails"), "").expect("flag");
    assert_eq!(go(), PaneFocus::OtherSession);
}

#[test]
fn a_session_rex_cannot_name_is_not_taken_for_another_one() {
    let temp = TempDir::new();
    rex_stub(&temp.0, "t1-builder");
    let mut host = temp.host("session:stub");
    fs::write(temp.0.join("resolve.json"), "{}").expect("resolve");
    let focus = focus_agent_with_host(&request(), &mut host).expect("focused");
    assert_eq!(focus, PaneFocus::Unknown);
    assert_eq!(temp.calls("session.focus_block").len(), 1);
    assert!(temp.calls("session.select").is_empty());
}

#[test]
fn what_is_said_fits_one_row() {
    for focus in [
        PaneFocus::Shown,
        PaneFocus::OtherSession,
        PaneFocus::Unknown,
    ] {
        assert!(focus.message(1234).chars().count() < 80, "{focus:?}");
    }
}

#[test]
fn a_gone_agent_or_a_silent_rex_focuses_nothing() {
    let temp = TempDir::new();
    rex_stub(&temp.0, "t1-builder");
    let mut host = temp.host("session:stub");
    // The agent ended and left its shell.
    rex_reports(&temp.0, &[], "zsh", None);
    let refused = focus_agent_with_host(&request(), &mut host);
    assert_eq!(refused, Err(FocusError::AgentGone));
    // Only another task's block is in the tab, with its program ended.
    rex_reports(&temp.0, &[], "", None);
    let blocks =
        r#"{"blocks":[{"block_id":"block:b","label":"t2-builder","window_id":"window:w"}]}"#;
    fs::write(temp.0.join("blocks.json"), blocks).expect("blocks");
    let refused = focus_agent_with_host(&request(), &mut host);
    assert_eq!(refused, Err(FocusError::AgentGone));
    fs::write(temp.0.join("blocks.json"), "{}").expect("blocks");
    let refused = focus_agent_with_host(&request(), &mut host);
    assert!(matches!(refused, Err(FocusError::Host(_))), "{refused:?}");
    assert!(temp.calls("session.focus_block").is_empty());
}

#[test]
fn what_the_task_alone_rules_out_asks_no_host() {
    let refuse = |task: &Task, kind| FocusRequest::new(task, kind).expect_err("refused");
    let (rex, herdr) = (AgentHost::Rex, AgentHost::Herdr);
    for (host, kind, other) in [
        (rex, HostKind::Rex, HostKind::Herdr),
        (herdr, HostKind::Herdr, HostKind::Rex),
    ] {
        let given = || record(host);
        let never = Task {
            dispatch: None,
            ..task(given())
        };
        assert_eq!(refuse(&never, kind), FocusError::NotDispatched);
        let deleted = Task {
            soft_deleted: true,
            ..task(given())
        };
        assert_eq!(refuse(&deleted, kind), FocusError::SoftDeleted);
        let cleaned = task(Dispatch {
            cleaned: true,
            ..given()
        });
        assert_eq!(refuse(&cleaned, kind), FocusError::Cleaned);
        let away = task(Dispatch {
            env: Some(crate::domain::EnvId::of_device(uuid::Uuid::nil())),
            ..given()
        });
        assert_eq!(refuse(&away, kind), FocusError::OtherMachine);
        let standalone = refuse(&task(given()), HostKind::Standalone);
        assert_eq!(standalone, FocusError::NoHost(host));
        let elsewhere = refuse(&task(given()), other);
        assert_eq!(elsewhere, FocusError::OtherHost(host));
    }
    let message = FocusError::OtherHost(herdr).message("T1");
    assert_eq!(message, "dispatched in Herdr; go to its agent from Herdr");
    let message = FocusError::NoHost(herdr).message("T1");
    assert_eq!(
        message,
        "T1's agent is in Herdr: go to it from a Herdr pane"
    );

    let unnamed = Task {
        history: Vec::new(),
        assignee: None,
        ..task(record(rex))
    };
    let refused = refuse(&unnamed, HostKind::Rex);
    assert_eq!(refused.code(), "agent-unconfirmed");
}

#[test]
fn a_tab_that_runs_something_under_another_label_says_so_and_not_how_to_relaunch() {
    let temp = TempDir::new();
    rex_stub(&temp.0, "mine");
    rex_reports(&temp.0, &[], "claude", None);
    let mut host = temp.host("session:stub");
    let refused = focus_agent_with_host(&request(), &mut host).expect_err("refused");
    assert_eq!(refused.code(), "agent-unconfirmed");
    assert_eq!(
        refused.message("T1"),
        "cannot tell which pane is T1's agent: pane mine runs claude"
    );
    assert!(temp.calls("session.focus_block").is_empty());
}

#[test]
fn an_agent_whose_tab_moved_is_focused_in_the_session_it_is_in_now() {
    let temp = TempDir::new();
    rex_stub(&temp.0, "t1-builder");
    fs::write(temp.0.join("away"), "session:stub").expect("away");
    let found = json!({"results": [{"query": "window:w", "status": "resolved", "target":
        {"kind": "window", "window_id": "window:w", "session_id": "session:there"}}]});
    fs::write(temp.0.join("resolve.json"), found.to_string()).expect("resolve");
    let mut host = SystemDispatchHost::in_state_dir(temp.0.join("state"))
        .on(HostKind::Rex)
        .with_rex(temp.0.join("rex"))
        .in_rex_session(Some("session:there".into()));
    let focus = focus_agent_with_host(&request(), &mut host).expect("focused");
    assert_eq!(focus, PaneFocus::Shown);
    let calls = temp.calls("session.focus_block");
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].contains("session:there"), "{calls:?}");
}

impl TempDir {
    /// A Herdr whose workspace has the agent's pane, labelled and running `name`, after one that
    /// is somebody else's.
    fn herdr(&self, label: Option<&str>, name: Option<&str>) -> SystemDispatchHost {
        let shared = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/support/herdr-agent-stub.sh");
        let _ = std::os::unix::fs::symlink(shared, self.0.join("herdr"));
        fs::create_dir_all(self.0.join("worktree")).expect("worktree");
        let mut pane =
            json!({"pane_id": "w9:p2", "tab_id": "w9:t3", "cwd": self.0.join("worktree")});
        if let Some(label) = label {
            pane["label"] = json!(label);
        }
        let other = json!({"pane_id": "w9:p1", "tab_id": "w9:t1", "label": "review-t1-pi"});
        self.answer("pane-list", json!({"panes": [other, pane]}));
        self.answer("pane-get", json!({"pane": pane}));
        self.answer(
            "agent-get",
            json!({"agent": {"name": name, "agent": "claude"}}),
        );
        SystemDispatchHost::in_state_dir(self.0.join("state")).with_herdr(self.0.join("herdr"))
    }

    fn answer(&self, call: &str, result: serde_json::Value) {
        let answer = json!({ "result": result }).to_string();
        fs::write(self.0.join(format!("{call}.json")), answer).expect("answer");
    }

    fn fails(&self, call: &str, code: &str) {
        let error = json!({"error": {"code": code, "message": format!("{call} refused")}});
        fs::write(self.0.join(format!("{call}.error")), error.to_string()).expect("error");
    }

    fn herdr_focus_calls(&self) -> Vec<String> {
        let log = fs::read_to_string(self.0.join("herdr.log")).unwrap_or_default();
        let calls = log.lines().filter(|line| line.contains(" focus "));
        calls.map(str::to_string).collect()
    }

    fn herdr_request(&self) -> FocusRequest {
        self.herdr_request_of("w9")
    }

    fn herdr_request_of(&self, session: &str) -> FocusRequest {
        let record = Dispatch {
            session: session.into(),
            worktree: self.0.join("worktree").to_string_lossy().into_owned(),
            ..record(AgentHost::Herdr)
        };
        FocusRequest::new(&task(record), HostKind::Herdr).expect("request")
    }
}

/// `agent focus` alone leaves an attached Herdr client where it is.
#[test]
fn in_herdr_the_agents_tab_comes_into_view_before_its_pane_gets_the_focus() {
    let temp = TempDir::new();
    let mut host = temp.herdr(Some("t1-builder"), Some("t1-builder"));
    let focus = focus_agent_with_host(&temp.herdr_request(), &mut host);
    assert_eq!(focus, Ok(PaneFocus::Shown));
    assert_eq!(
        temp.herdr_focus_calls(),
        ["tab focus w9:t3", "agent focus w9:p2"]
    );
}

#[test]
fn a_herdr_agent_in_a_split_is_found_as_its_pane() {
    let temp = TempDir::new();
    let mut host = temp.herdr(Some("t1-builder"), Some("t1-builder"));
    let focus = focus_agent_with_host(&temp.herdr_request_of("w9/w9:p2"), &mut host);
    assert_eq!(focus, Ok(PaneFocus::Shown));
    let went = ["tab focus w9:t3", "agent focus w9:p2"];
    assert_eq!(temp.herdr_focus_calls(), went);
}

#[test]
fn a_herdr_agent_that_lost_its_name_counts_by_its_label_in_the_worktree() {
    let temp = TempDir::new();
    let mut host = temp.herdr(Some("t1-builder"), None);
    let focus = focus_agent_with_host(&temp.herdr_request(), &mut host);
    assert_eq!(focus, Ok(PaneFocus::Shown));
    assert_eq!(temp.herdr_focus_calls().len(), 2);

    // The label alone is not enough: the pane works somewhere else by now.
    let moved =
        json!({"pane_id": "w9:p2", "tab_id": "w9:t3", "label": "t1-builder", "cwd": temp.0});
    temp.answer("pane-get", json!({ "pane": moved }));
    let refused = focus_agent_with_host(&temp.herdr_request(), &mut host).expect_err("refused");
    assert_eq!(refused.code(), "agent-unconfirmed");
    assert_eq!(temp.herdr_focus_calls().len(), 2);
}

/// Herdr has no pane of the agent's name here, and gives the first one of the workspace.
#[test]
fn another_agent_in_the_herdr_workspace_never_gets_the_focus() {
    for (label, name, says) in [
        (None, Some("t2-builder"), "pane w9:p2 runs t2-builder"),
        (None, None, "pane w9:p2 runs an agent without a name"),
    ] {
        let temp = TempDir::new();
        let mut host = temp.herdr(label, name);
        let refused = focus_agent_with_host(&temp.herdr_request(), &mut host).expect_err("refused");
        assert_eq!(refused, FocusError::Unconfirmed(says.into()));
        assert!(temp.herdr_focus_calls().is_empty());
    }
}

#[test]
fn a_herdr_agent_that_is_gone_or_a_herdr_that_fails_says_which() {
    let temp = TempDir::new();
    let mut host = temp.herdr(Some("t1-builder"), Some("t1-builder"));
    let mut go = || focus_agent_with_host(&temp.herdr_request(), &mut host);
    temp.fails("agent-focus", "agent_not_found");
    assert!(matches!(go(), Err(FocusError::Host(why)) if why.contains("agent-focus refused")));
    temp.fails("tab-focus", "tab_not_found");
    assert!(matches!(go(), Err(FocusError::Host(why)) if why.contains("tab-focus refused")));
    temp.fails("agent-get", "agent_not_found");
    assert_eq!(go(), Err(FocusError::AgentGone));
    temp.fails("pane-list", "workspace_not_found");
    assert_eq!(go(), Err(FocusError::AgentGone));
    temp.fails("pane-list", "server_busy");
    assert!(matches!(go(), Err(FocusError::Host(_))));
}
