//! Output and help for `tsk sync`.

use super::error::usage_error;
use super::help::{exit_line, group, help, home_refusals, lines, HelpDoc, HOME_OPTION, SYNC_USAGE};
use super::quiet;
use crate::cli::home::sync::{About, Report, Standing, Waiting};
use crate::cli::CliOutput;
use crate::text::terminal_text;

pub fn sync_usage(reason: &str) -> CliOutput {
    usage_error("sync", reason, SYNC_USAGE)
}

/// Text of one or more lines, each made safe for a terminal and `indent` deep. What follows the
/// first line stands under it.
fn block(indent: usize, label: &str, text: &str) -> String {
    let mut all = String::new();
    for (at, line) in text.split('\n').enumerate() {
        let lead = match at {
            0 => label.to_string(),
            _ => " ".repeat(label.chars().count()),
        };
        let line = format!("{:indent$}{lead}{}", "", terminal_text(line));
        all.push_str(line.trim_end());
        all.push('\n');
    }
    all
}

fn about(task: &About) -> String {
    let mut told = format!("  {} {}\n", task.name, terminal_text(&task.title));
    for said in &task.said {
        match &said.home_told {
            None => told.push_str(&block(4, &format!("{}: ", said.field()), &said.mine_told)),
            Some(home) => {
                told.push_str(&format!("    {}\n", said.field()));
                told.push_str(&block(6, "mine: ", &said.mine_told));
                told.push_str(&block(6, "Home: ", home));
            }
        }
    }
    for artifact in &task.artifacts {
        told.push_str(&block(4, "", artifact));
    }
    told
}

fn change(waiting: &Waiting) -> String {
    let how = match &waiting.standing {
        Standing::Waiting => "waits".to_string(),
        Standing::Conflict(why) => format!("conflict: {}", terminal_text(why)),
        Standing::Refused(code, why) => {
            format!("refused, {}: {}", terminal_text(code), terminal_text(why))
        }
    };
    let mut told = format!("#{} {how}\n", waiting.seq);
    told.extend(waiting.about.iter().map(about));
    let choices = match &waiting.standing {
        Standing::Waiting => return told,
        Standing::Conflict(_) if waiting.can_keep_mine => "--keep-mine or --keep-home",
        Standing::Conflict(_) => "--drop",
        Standing::Refused(..) => "--drop, or let tsk sync try again",
    };
    told.push_str(&format!(
        "  settle it: tsk sync resolve {} {choices}\n",
        waiting.seq
    ));
    told
}

/// One that is never sent: nothing waits there, and nothing can be settled.
fn kept_aside(waiting: &Waiting) -> String {
    let about = waiting.about.iter().map(about);
    format!("#{}\n{}", waiting.seq, about.collect::<String>())
}

fn count(changes: usize) -> String {
    match changes {
        1 => "1 change".into(),
        count => format!("{count} changes"),
    }
}

/// What came of `tsk sync`. `asked` is false when Home was not to be asked.
pub fn synced(report: &Report, json: bool, asked: bool) -> CliOutput {
    let code = u8::from(asked && report.is_stuck());
    if json {
        return CliOutput {
            stdout: format!("{}\n", report.json()),
            code,
            ..quiet()
        };
    }
    let home = terminal_text(&report.home);
    let mut told = String::new();
    if let Some(dropped) = &report.dropped {
        told.push_str(&format!("dropped #{}, which said:\n", dropped.seq));
        told.extend(dropped.about.iter().map(about));
    }
    if report.sent > 0 {
        told.push_str(&format!("sent {} to {home}\n", count(report.sent)));
    }
    for (name, number) in &report.named {
        told.push_str(&format!("{} is T{number}\n", terminal_text(name)));
    }
    match report.waiting.len() {
        0 if report.sent == 0 && report.dropped.is_none() => {
            told.push_str(&format!("nothing waits for {home}\n"));
        }
        0 => {}
        waiting => told.push_str(&format!("{} for {home}:\n", count(waiting))),
    }
    told.extend(report.waiting.iter().map(change));
    for aside in &report.aside {
        let file = terminal_text(&aside.file);
        match &aside.changes {
            Ok((_, changes)) => {
                let changes_there = count(changes.len());
                told.push_str(&format!(
                    "{file}: {changes_there} from before this machine was paired again; never sent\n"
                ));
                told.extend(changes.iter().map(kept_aside));
            }
            Err(why) => told.push_str(&format!("{file}: {}\n", terminal_text(why))),
        }
    }
    let stderr = report.held_up.as_ref().map_or_else(String::new, |held_up| {
        let (code, why) = held_up;
        format!(
            "tsk sync: {}: {}\n",
            terminal_text(code),
            terminal_text(why)
        )
    });
    CliOutput {
        stdout: told,
        stderr,
        code,
    }
}

pub fn sync_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(SYNC_USAGE),
        purpose: "Send what this machine changed while its Home was out of reach, and settle what Home did not take. The oldest change goes first, and those behind it wait for it. Changes to different fields of a task come together. What both sides changed is a conflict, and nothing is written over.".into(),
        groups: vec![
            group(
                "Actions",
                &[
                    ("status", "only show what waits, without asking Home"),
                    (
                        "resolve <number>",
                        "say what becomes of a change that Home did not take",
                    ),
                ],
            ),
            group(
                "Resolve",
                &[
                    (
                        "--keep-mine",
                        "make the change on what Home has now; a deleted task stays deleted",
                    ),
                    ("--keep-home", "leave the task as Home has it, and drop the change"),
                    ("--drop", "drop the change; its text is printed once more"),
                ],
            ),
            group(
                "Options",
                &[
                    ("--json", "print the result as JSON"),
                    HOME_OPTION,
                    ("--all-homes", "every Home of this machine, except with resolve; with --json one {home, result or error} for each"),
                    ("--state-dir <dir>", "use another state directory"),
                ],
            ),
        ],
        examples: vec![
            "tsk sync".into(),
            "tsk sync status --json".into(),
            "tsk sync resolve 3 --keep-mine".into(),
            "tsk sync --all-homes".into(),
        ],
        refusals: vec![
            "not-joined: this machine works on a board of its own".into(),
            "unknown-change: no change with that number waits".into(),
            "not-stopped: Home has not refused that change".into(),
            "task-deleted: its task is gone, and is not brought back".into(),
            "cannot-keep-mine: it would say something else by now".into(), home_refusals()],
        exit: exit_line(
            "nothing is left to settle",
            Some("refused, or a change is stuck or Home is out of reach"),
            true,
        ),
    })
}
