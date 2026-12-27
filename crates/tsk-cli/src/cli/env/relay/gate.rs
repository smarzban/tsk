//! What a command from a linked machine may do on the board. Everything not listed here is
//! refused: whoever controls that machine must not be able to run anything on the board's.
//!
//! The decision is made on what the verb's own parser reads, so no spelling gets past it.

use crate::cli::artifacts::ArtifactsAction;
use crate::cli::checks::ChecksAction;
use crate::cli::parser::{self, TaskAddress};
use crate::cli::presenter::quiet;
use crate::cli::steps::StepsAction;
use crate::cli::{list, CliOutput};
use crate::domain::HumanStatus;
use crate::text::terminal_text;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The verb prints its own usage or help and touches no board.
    Usage,
    Read,
    Write(Write),
    Refused(Refusal),
}

/// A change that may wait for the board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Write {
    pub(crate) task: TaskAddress,
    pub(crate) json: bool,
    /// Whether it hands the task back, which a person's own change since then overrules.
    pub(crate) hands_back: bool,
    /// The positions of the review checks it sets.
    pub(crate) checks: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refusal {
    verb: String,
    reason: String,
    /// It is ordinary work on the board, only not from here, rather than something no other
    /// machine may ever ask for.
    pub(crate) board_work: bool,
}

impl Refusal {
    pub(crate) fn output(&self) -> CliOutput {
        refuse(&self.verb, "relay-refused", &self.reason)
    }

    pub(crate) fn verb(&self) -> &str {
        &self.verb
    }
}

/// Exit 1, with a code for scripts and a message for people.
pub(crate) fn refuse(verb: &str, code: &str, reason: &str) -> CliOutput {
    let line = terminal_text(&format!("tsk {verb}: {code}: {reason}"));
    CliOutput {
        stderr: format!("{line}\n"),
        code: 1,
        ..quiet()
    }
}

/// Judge a whole command line, program name included.
pub(crate) fn check(args: &[String]) -> Verdict {
    let verb = args.get(1).map(String::as_str).unwrap_or_default();
    let refused = |reason: &str, board_work| {
        Verdict::Refused(Refusal {
            verb: verb.to_string(),
            reason: reason.to_string(),
            board_work,
        })
    };
    let never = || refused("run it on the board's own machine", false);
    let board_work = || refused("a linked machine cannot do this; do it on the board", true);
    let other_store = || refused("a linked machine cannot choose the store", false);
    // `--compact` without `--json`, and a missing operand, are usage errors in every verb.
    let write = |task: Option<TaskAddress>, json: bool, compact: bool, hands_back: bool| match task
    {
        Some(task) if json || !compact => Verdict::Write(Write {
            task,
            json,
            hands_back,
            checks: Vec::new(),
        }),
        _ => Verdict::Usage,
    };
    match verb {
        "list" => match list::parse(args) {
            Err(_) => Verdict::Usage,
            Ok(input) if input.help => Verdict::Usage,
            Ok(input) if input.state_dir.is_some() => other_store(),
            Ok(_) => Verdict::Read,
        },
        "steps" => match parser::parse_flag_steps(args) {
            Err(_) => Verdict::Usage,
            Ok(input) if input.help => Verdict::Usage,
            Ok(input) if input.state_dir.is_some() => other_store(),
            Ok(input) => match input.action {
                None => Verdict::Usage,
                Some(StepsAction::Check { .. } | StepsAction::Toggle { .. }) => {
                    write(input.task, input.json, input.compact, false)
                }
                Some(_) => board_work(),
            },
        },
        "checks" => match parser::parse_flag_checks(args) {
            Err(_) => Verdict::Usage,
            Ok(input) if input.help => Verdict::Usage,
            Ok(input) if input.action.is_some() && input.state_dir.is_some() => other_store(),
            Ok(input) => {
                let checks = match input.action {
                    None => return Verdict::Usage,
                    Some(ChecksAction::Set { position, .. }) => vec![position],
                    Some(ChecksAction::SetMany(pairs)) => {
                        pairs.into_iter().map(|(position, _)| position).collect()
                    }
                };
                match write(input.task, input.json, input.compact, false) {
                    Verdict::Write(write) => Verdict::Write(Write { checks, ..write }),
                    other => other,
                }
            }
        },
        "artifacts" => match parser::parse_flag_artifacts(args) {
            Err(_) => Verdict::Usage,
            Ok(input) if input.help => Verdict::Usage,
            Ok(input) if input.state_dir.is_some() => other_store(),
            Ok(input) => match input.action {
                None => Verdict::Usage,
                Some(ArtifactsAction::Add { .. }) => {
                    write(input.task, input.json, input.compact, false)
                }
                Some(ArtifactsAction::List) => refused("tsk list <task> shows them", true),
                Some(ArtifactsAction::Remove { .. }) => board_work(),
            },
        },
        "reply" => match parser::parse_flag_reply(args) {
            Err(_) => Verdict::Usage,
            Ok(input) if input.help || input.text.is_none() => Verdict::Usage,
            Ok(input) if input.state_dir.is_some() => other_store(),
            Ok(input) if input.send => {
                refused("--send prompts an agent, which only the board does", false)
            }
            Ok(input) => write(input.task, input.json, input.compact, false),
        },
        "status" => match parser::parse_flag_status(args) {
            Err(_) => Verdict::Usage,
            Ok(input) if input.help => Verdict::Usage,
            Ok(input) if input.state_dir.is_some() => other_store(),
            Ok(input) if input.clean || input.merge || input.again => never(),
            Ok(input) => match input.status {
                None => Verdict::Usage,
                Some(HumanStatus::Blocked | HumanStatus::Review) if input.more.is_empty() => {
                    // The parser takes no other flag with either. Should it ever, refuse.
                    let extra =
                        input.reply.is_some() || input.send || input.no_dispatch || input.force;
                    if extra {
                        board_work()
                    } else {
                        write(input.task, input.json, input.compact, true)
                    }
                }
                Some(HumanStatus::Blocked | HumanStatus::Review) => {
                    refused("set one task at a time from a linked machine", true)
                }
                Some(_) => refused(
                    "a linked machine sets only blocked and review; the rest is the board's",
                    true,
                ),
            },
        },
        "add" | "edit" | "archive" | "unarchive" | "project" | "trash" => board_work(),
        _ => never(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn judge(words: &[&str]) -> Verdict {
        let args: Vec<String> = std::iter::once("tsk")
            .chain(words.iter().copied())
            .map(str::to_string)
            .collect();
        check(&args)
    }

    #[test]
    fn only_the_listed_commands_pass() {
        for words in [
            &["list"][..],
            &["list", "T1", "--json", "--compact"],
            &["list", "--all", "--status", "review,blocked"],
        ] {
            assert_eq!(judge(words), Verdict::Read, "{words:?}");
        }
        for (words, hands_back) in [
            (&["steps", "T1", "check", "ab", "cd", "--json"][..], false),
            (&["steps", "T1", "uncheck", "ab"], false),
            (&["steps", "T1", "toggle", "ab"], false),
            (&["checks", "T1", "set", "1", "passed"], false),
            (&["checks", "T1", "set", "1=passed", "2=failed"], false),
            (&["reply", "T1", "yes"], false),
            (&["reply", "T1", "--", "--send"], false),
            (&["artifacts", "T1", "add", "https://a.dev"], false),
            (&["status", "T1", "review", "--done", "x"], true),
            (&["status", "T1", "blocked", "--why", "--state-dir=x"], true),
            (&["status", "T1", "blocked", "--why=x", "--json"], true),
        ] {
            match judge(words) {
                Verdict::Write(write) => {
                    assert_eq!(write.task, TaskAddress::Number(1), "{words:?}");
                    assert_eq!(write.hands_back, hands_back, "{words:?}");
                    assert_eq!(write.json, words.contains(&"--json"), "{words:?}");
                    let checks = match words {
                        ["checks", _, _, "1", _] => vec![1],
                        ["checks", ..] => vec![1, 2],
                        _ => vec![],
                    };
                    assert_eq!(write.checks, checks, "{words:?}");
                }
                // A flag's value never starts with a dash, so this one is malformed instead.
                Verdict::Usage => assert_eq!(words[4], "--state-dir=x", "{words:?}"),
                other => panic!("{words:?}: {other:?}"),
            }
        }
    }

    #[test]
    fn everything_else_is_refused_by_name() {
        for (words, board_work) in [
            (&["dispatch", "T1"][..], false),
            (&["dispatch", "T1", "--show-prompt"], false),
            (&["dispatch", "--help"], false),
            (&["clean", "T1"], false),
            (&["clean", "T1", "--merge"], false),
            (&["restore", "x"], false),
            (&["backup"], false),
            (&["backup", "setup", "x"], false),
            (&["env", "list"], false),
            (&["env", "serve", "--stdio"], false),
            (&["env", "link", "a", "--ssh", "b"], false),
            (&["serve", "--stdio"], false),
            (&["serve", "pair", "--name", "a", "--role", "owner"], false),
            (&["serve", "devices"], false),
            (&["serve", "revoke", "a"], false),
            (&["join", "https://box.ts.net"], false),
            (&["watch"], false),
            (&["setup", "herdr"], false),
            (&["update"], false),
            (&["guide"], false),
            (&["capture"], false),
            (&["--open-board"], false),
            (&["merge", "T1"], false),
            (&[], false),
            (&["status", "T1", "done"], true),
            (&["status", "T1", "done", "--clean"], false),
            (&["status", "T1", "done", "--merge"], false),
            (&["status", "T1", "started"], true),
            (&["status", "T1", "start"], true),
            (&["status", "T1", "started", "--no-dispatch"], true),
            (&["status", "T1", "started", "--again"], false),
            (&["status", "T1", "started", "--reply", "x"], true),
            (&["status", "T1", "ready"], true),
            (&["status", "T1", "open"], true),
            (&["status", "T1", "T2", "review"], true),
            (&["reply", "T1", "x", "--send"], false),
            (&["steps", "T1", "add", "x"], true),
            (&["steps", "T1", "rename", "ab", "x"], true),
            (&["steps", "T1", "move", "ab", "--first"], true),
            (&["steps", "T1", "remove", "ab"], true),
            (&["artifacts", "T1"], true),
            (&["artifacts", "T1", "remove", "1"], true),
            (&["add", "-t", "x"], true),
            (&["add", "--file", "/etc/passwd"], true),
            (&["edit", "T1", "--title", "x"], true),
            (&["archive", "T1"], true),
            (&["unarchive", "T1"], true),
            (&["project", "archive", "x"], true),
            (&["trash", "restore", "T1"], true),
        ] {
            match judge(words) {
                Verdict::Refused(refusal) => {
                    assert_eq!(refusal.board_work, board_work, "{words:?}");
                    let output = refusal.output();
                    assert_eq!((output.code, output.stdout.as_str()), (1, ""));
                    let start = format!("tsk {}: relay-refused: ", refusal.verb());
                    assert!(output.stderr.starts_with(&start), "{}", output.stderr);
                }
                other => panic!("{words:?}: {other:?}"),
            }
        }
    }

    #[test]
    fn no_command_may_choose_the_store() {
        for words in [
            &["list"][..],
            &["steps", "T1", "check", "ab"],
            &["steps", "T1", "add", "x"],
            &["checks", "T1", "set", "1", "passed"],
            &["reply", "T1", "yes"],
            &["artifacts", "T1", "add", "https://a.dev"],
            &["status", "T1", "review"],
            &["status", "T1", "done"],
        ] {
            for flag in [&["--state-dir", "/tmp/x"][..], &["--state-dir=/tmp/x"]] {
                let words = [words, flag].concat();
                assert!(
                    matches!(judge(&words), Verdict::Refused(refusal) if !refusal.board_work),
                    "{words:?}"
                );
            }
        }
    }

    #[test]
    fn a_command_line_its_verb_would_not_take_is_that_verbs_to_explain() {
        for words in [
            &["list", "--nope"][..],
            &["list", "--help"],
            &["status", "T1"],
            &["status", "T1", "review", "--compact"],
            &["status", "T1", "review", "--no-dispatch"],
            &["steps", "T1"],
            &["steps", "T1", "check"],
            &["checks", "T1"],
            &["reply", "T1"],
            &["reply", "--help"],
            &["artifacts"],
        ] {
            assert_eq!(judge(words), Verdict::Usage, "{words:?}");
        }
    }
}
