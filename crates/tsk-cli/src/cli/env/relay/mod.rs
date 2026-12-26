//! Running `tsk` on a linked machine against the board: the command goes through a private
//! socket to `tsk env serve` there ([`local`]), over its link to the board, and runs on the board
//! ([`board`]) as far as the [`gate`] lets it. With the board out of reach, [`client`] works on
//! the copy and the outbox `tsk_store::spool` keeps.
//!
//! A board opened there goes the same way, as [`super::remote_board`].

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::cli::CliOutput;
use crate::domain::{normalize_thread, EnvId, OWNER};
use crate::spool::RelayedCommand;

pub(super) mod board;
pub(crate) mod client;
pub(crate) mod gate;
pub(super) mod local;

/// Runs the [`RelayCall`] in its params. Asked of `tsk env serve` over its socket, and by it of
/// the board.
pub(super) const RELAY: &str = "relay";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct RelayCall {
    /// The link of the machine it was given on.
    link: Uuid,
    command: RelayedCommand,
    /// The width of the terminal its output goes to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    width: Option<usize>,
    /// Its number in that machine's outbox, for a command that changes the board.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seq: Option<u64>,
    /// Whether it waited there, so the board may have moved on.
    #[serde(default)]
    replay: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct RelayAnswer {
    stdout: String,
    stderr: String,
    code: u8,
    /// The board counts the change as dealt with, applied or refused. Without it the change was
    /// not saved, and may be sent again.
    #[serde(default)]
    counted: bool,
    /// It was dealt with before. The output says nothing.
    #[serde(default)]
    repeated: bool,
}

impl RelayAnswer {
    fn output(self) -> CliOutput {
        CliOutput {
            stdout: self.stdout,
            stderr: self.stderr,
            code: self.code,
        }
    }
}

/// Say which command the board did not take, and why.
fn not_taken(args: &[String], answer: &RelayAnswer) -> String {
    let command: Vec<&str> = args.iter().skip(1).take(3).map(String::as_str).collect();
    format!(
        "not taken: {}: {}",
        command.join(" "),
        answer.stderr.trim_end()
    )
}

/// Who a change from another machine is recorded as made by. Never the board's owner, whose
/// replies are delivered to agents as theirs: without an agent's name it is the machine's.
pub(super) fn relayed_actor(
    claimed: &str,
    env: &EnvId,
    env_name: &str,
    owner: Option<&str>,
) -> String {
    let theirs =
        |name: &str| name == OWNER || owner.is_some_and(|owner| owner.eq_ignore_ascii_case(name));
    normalize_thread(claimed)
        .ok()
        .filter(|name| !theirs(name))
        .or_else(|| (!theirs(env_name)).then(|| env_name.to_string()))
        .unwrap_or_else(|| env.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relayed_change_is_never_the_owners() {
        let env = EnvId::parse("devbox-664a1c4a").expect("id");
        let actor = |claimed: &str, name: &str| relayed_actor(claimed, &env, name, Some("sam"));
        assert_eq!(actor("claude", "box"), "claude");
        for claimed in ["you", "You", "sam", "SAM", "", "a b"] {
            assert_eq!(actor(claimed, "box"), "box", "{claimed:?}");
        }
        assert_eq!(actor("you", "sam"), "devbox-664a1c4a");
        assert_eq!(actor("you", "you"), "devbox-664a1c4a");
    }
}
