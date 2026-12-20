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
