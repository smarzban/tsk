//! Output and help for `tsk approve`.

use super::error::{human_reason, usage_error};
use super::help::{
    exit_line, group, help, home_refusals, lines, HelpDoc, APPROVE_USAGE, HOME_OPTION,
};
use super::quiet;
use super::serve::printed;
use crate::cli::approve::{ApproveError, Approved};
use crate::cli::CliOutput;
use crate::dispatch::released_message;
use crate::signing::OwnerPublicKey;
use crate::text::terminal_text;

pub fn approve_usage(reason: &str) -> CliOutput {
    usage_error("approve", reason, APPROVE_USAGE)
}

pub fn approve_rejected(error: &ApproveError) -> CliOutput {
    let (detail, code) = match error {
        ApproveError::Refused { code, message } => {
            (format!("{code}: {}", human_reason(message)), 1)
        }
        ApproveError::Store(message) => (human_reason(message), 3),
    };
    CliOutput {
        stderr: format!("tsk approve: {detail}\n"),
        code,
        ..quiet()
    }
}

pub fn owner_key(key: &OwnerPublicKey) -> CliOutput {
    printed(format!("{key}\n"))
}

pub fn approved(approved: &Approved) -> CliOutput {
    let Approved {
        name,
        action,
        machine,
        released,
    } = approved;
    let line = match action {
        Some(action) => {
            let action = action.replace('_', " ");
            format!("approved {name} for {machine}: {action}, once, as it is now")
        }
        None => format!("{name} is not approved any more"),
    };
    let lines = [Some(line), released_message(released)];
    let lines = lines.into_iter().flatten();
    printed(
        lines
            .map(|line| format!("{}\n", terminal_text(&line)))
            .collect(),
    )
}

pub fn approve_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(APPROVE_USAGE),
        purpose: "Sign what an agent on another machine may do for a task as it is now. It holds once, for one machine, and changing what the agent launches with takes it back. Only you approve, never an agent. A ready task that waited for this alone starts. On a joined device it shows all that is signed and asks first. With several Homes, you name the one it is for: each has a key of its own.".into(),
        groups: vec![
            group("Arguments", &[("<task>", "a task number, L- name or UUID")]),
            group(
                "What",
                &[
                    ("--again", "another launch of a task that was dispatched"),
                    ("--clean", "remove its worktree there"),
                    ("--merge", "merge its pull request there, at one commit"),
                    ("--pr <number>", "with --merge: the pull request"),
                    ("--head <commit>", "with --merge: the commit, all 40 digits"),
                    ("--method <how>", "with --merge: merge, squash, or rebase"),
                    ("--withdraw", "take back what was approved and not used"),
                    (
                        "--key",
                        "print your public key for tsk runner trust; makes a key if there is none",
                    ),
                ],
            ),
            group(
                "Options",
                &[
                    (
                        "--confirm <digest>",
                        "in place of the question on a joined device: sign only what this is the digest of, as approve showed it",
                    ),
                    HOME_OPTION,
                    ("--state-dir <dir>", "use another board store"),
                ],
            ),
        ],
        examples: vec!["tsk approve --key".into(), "tsk approve T12".into(), "tsk approve work:T12".into()],
        refusals: vec![
            "owner-only: an agent asked".into(),
            "no-key: tsk approve --key makes one on this machine".into(),
            "nothing-to-approve: it runs on no paired machine, or has no agent".into(),
            "unknown-task, already-dispatched, not-dispatched".into(),
            "task-changed: it is not what was looked at any more; look at it again".into(),
            "not-confirmed, needs-terminal: nobody said yes; --confirm takes the digest of what you read".into(), home_refusals()],
        exit: exit_line("approved", Some("refused"), true),
    })
}
