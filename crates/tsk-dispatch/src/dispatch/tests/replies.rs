//! Reply, closing message, and Herdr outcome decoding tests.

use super::super::system::herdr::{pane_agent_outcome, prompt_outcome};
use super::super::*;

/// One feedback entry runs on before the failed checks, as it always did; several are
/// numbered one per line, oldest first, and blank entries never count.
#[test]
fn send_back_text_numbers_several_entries() {
    let failed = ["no flicker", "docs build"];
    assert_eq!(
        send_back_text(&["fix it"], &failed).as_deref(),
        Some("fix it Failed checks: no flicker; docs build")
    );
    assert_eq!(
        send_back_text(&["fix it", "  ", "and the dip"], &failed).as_deref(),
        Some("1. fix it\n2. and the dip\nFailed checks: no flicker; docs build")
    );
    assert_eq!(
        send_back_text(&["fix it", "and the dip"], &[]).as_deref(),
        Some("1. fix it\n2. and the dip")
    );
    assert_eq!(
        send_back_text(&[], &failed).as_deref(),
        Some("Failed checks: no flicker; docs build")
    );
    assert_eq!(send_back_text(&[], &[]), None);
}

#[test]
fn closing_message_forwards_reviewer_findings_and_skips_builder_replies() {
    use crate::domain::{
        Check, CheckState, DomainState, HumanStatus, ProvenanceOrigin, ReviewDraft, TaskScope,
        OWNER,
    };
    let mut state = DomainState::new();
    let id = state
        .create(
            "feature",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    state.assign(id, Some("claude".into())).expect("assign");
    state
        .review(
            id,
            ReviewDraft {
                checks: vec![Check {
                    text: "tests pass".into(),
                    state: CheckState::Open,
                }],
                ..ReviewDraft::default()
            },
            "claude",
        )
        .expect("review");
    state.set_check(id, 0, CheckState::Failed).expect("fail");
    state
        .reply(id, "file.rs:10 off by one", "pi")
        .expect("reviewer reply");
    state
        .reply(id, "builder note", "claude")
        .expect("builder reply");
    state
        .reply(id, "already sent", OWNER)
        .expect("sent owner reply");
    state
        .reply(id, "deleted finding", OWNER)
        .expect("deleted owner reply");
    let key = state.get(id).expect("task").block.as_ref().unwrap().key();
    assert!(
        state
            .mark_reply_sent(id, &key, 2, "already sent")
            .expect("mark sent"),
        "owner reply should be marked sent"
    );
    state.delete_reply(id, 3).expect("delete reply");
    // Reviewer findings alone (no owner text) still send back with failed checks.
    state
        .set_status(id, HumanStatus::Started)
        .expect("send back");
    let task = state.get(id).expect("task");
    let msg = closing_message(task).expect("closing message");
    assert_eq!(msg.label, "sent back");
    assert_eq!(msg.entries, 1);
    assert_eq!(msg.noun, "feedback");
    assert_eq!(
        msg.text.as_deref(),
        Some("@pi: file.rs:10 off by one Failed checks: tests pass")
    );

    // Owner + reviewer entries are numbered in chronological order without builder echoes.
    let mut state2 = DomainState::new();
    let id2 = state2
        .create(
            "feature",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    state2.assign(id2, Some("claude".into())).expect("assign");
    state2
        .review(id2, ReviewDraft::default(), "claude")
        .expect("review");
    state2
        .reply(id2, "first finding", "pi")
        .expect("reviewer reply");
    state2
        .reply(id2, "should not echo", "claude")
        .expect("builder reply");
    state2
        .reply(id2, "fix both please", OWNER)
        .expect("owner reply");
    state2
        .set_status(id2, HumanStatus::Started)
        .expect("send back");
    let msg2 = closing_message(state2.get(id2).expect("task")).expect("closing message");
    assert_eq!(msg2.entries, 2);
    assert_eq!(msg2.noun, "2 feedback entries");
    assert_eq!(
        msg2.text.as_deref(),
        Some("1. @pi: first finding\n2. fix both please")
    );
}

mod herdr_outcome_tests {
    use super::{pane_agent_outcome, prompt_outcome, PaneAgent, PromptError};

    fn error(code: &str) -> Vec<u8> {
        format!(r#"{{"error":{{"code":"{code}","message":"{code} happened"}}}}"#).into_bytes()
    }

    #[test]
    fn a_prompt_outcome_separates_a_waiting_agent_from_other_failures() {
        assert_eq!(prompt_outcome(true, b""), Ok(()));
        assert_eq!(
            prompt_outcome(false, &error("agent_blocked")),
            Err(PromptError::AgentBlocked)
        );
        assert_eq!(
            prompt_outcome(false, &error("agent_not_found")),
            Err(PromptError::Failed(
                "herdr: agent_not_found happened".into()
            ))
        );
        assert_eq!(
            prompt_outcome(false, b"plain text failure\n"),
            Err(PromptError::Failed("plain text failure".into()))
        );
        assert_eq!(
            prompt_outcome(false, b""),
            Err(PromptError::Failed("herdr failed".into()))
        );
    }

    #[test]
    fn a_pane_agent_outcome_reads_the_live_name() {
        let named = br#"{"result":{"agent":{"name":"t12-claude","pane_id":"w1:p1"}}}"#;
        assert_eq!(
            pane_agent_outcome(true, named, b""),
            Ok(PaneAgent::Present {
                name: Some("t12-claude".into())
            })
        );
        let unnamed = br#"{"result":{"agent":{"pane_id":"w1:p1"}}}"#;
        assert_eq!(
            pane_agent_outcome(true, unnamed, b""),
            Ok(PaneAgent::Present { name: None })
        );
        assert_eq!(
            pane_agent_outcome(false, b"", &error("agent_not_found")),
            Ok(PaneAgent::Absent)
        );
        assert!(pane_agent_outcome(false, b"", &error("server_down")).is_err());
        assert!(pane_agent_outcome(true, b"not json", b"").is_err());
    }
}
