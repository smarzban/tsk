//! Output and help for `tsk env` and for projects on other machines.

use serde_json::json;

use super::error::{human_reason, usage_error};
use super::help::{exit_line, group, help, lines, HelpDoc, ENV_USAGE};
use super::json::receipt;
use crate::cli::archive::{ProjectCheckout, ProjectCheckoutError};
use crate::cli::env::hub::Synced;
use crate::cli::env::import::Imported;
use crate::cli::env::link::{Machine, Suggestion, Unlinked};
use crate::cli::env::{EnvError, EnvRow};
use crate::cli::CliOutput;
use crate::text::terminal_text;

/// How an env receipt prints: lines for people, or one JSON line.
#[derive(Debug, Clone, Copy)]
pub struct EnvShape {
    pub json: bool,
    pub compact: bool,
}

impl EnvShape {
    fn print(self, value: impl FnOnce() -> serde_json::Value, human: String) -> CliOutput {
        CliOutput {
            stdout: if self.json {
                receipt(value(), self.compact)
            } else {
                human
            },
            ..quiet()
        }
    }
}

/// Success with nothing to say.
pub fn quiet() -> CliOutput {
    CliOutput {
        stdout: String::new(),
        stderr: String::new(),
        code: 0,
    }
}

pub fn env_usage(reason: &str) -> CliOutput {
    usage_error("env", reason, ENV_USAGE)
}

pub fn env_rejected(error: &EnvError) -> CliOutput {
    let (detail, code) = match error {
        EnvError::Refused { code, message } => (format!("{code}: {}", human_reason(message)), 1),
        EnvError::Config(message) => (human_reason(message), 2),
        EnvError::Store(message) => (human_reason(message), 3),
    };
    CliOutput {
        stderr: format!("tsk env: {detail}\n"),
        code,
        ..quiet()
    }
}

/// Things that did not stop the action, on stderr in every output shape.
fn warned(mut output: CliOutput, warnings: &[String]) -> CliOutput {
    for warning in warnings {
        output
            .stderr
            .push_str(&format!("tsk env: warning: {}\n", terminal_text(warning)));
    }
    output
}

pub fn env_listed(rows: &[EnvRow], shape: EnvShape) -> CliOutput {
    let mut human = String::new();
    for row in rows {
        let mut parts = vec![row.name.clone()];
        parts.extend(row.ssh.clone());
        parts.extend(row.host.map(|host| host.key().to_string()));
        if row.id.is_some() {
            parts.push(counted(row.projects, "project"));
            parts.push(counted(row.tasks, "task"));
        }
        if row.dispatches > 0 {
            parts.push(format!("{} not cleaned up", row.dispatches));
        }
        parts.extend(row.id.as_ref().map(|id| id.to_string()));
        human.push_str(&format!("{}\n", terminal_text(&parts.join(" · "))));
        if let Some(problem) = &row.problem {
            human.push_str(&format!("  {}\n", terminal_text(problem)));
        }
    }
    if rows.is_empty() {
        human.push_str("no environments\n");
    }
    let value = || {
        rows.iter()
            .map(|row| {
                json!({
                    "name": row.name,
                    "id": row.id,
                    "ssh": row.ssh,
                    "tsk": row.tsk,
                    "host": row.host,
                    "projects": row.projects,
                    "tasks": row.tasks,
                    "uncleaned_dispatches": row.dispatches,
                    "problem": row.problem,
                })
            })
            .collect()
    };
    shape.print(value, human)
}

fn counted(count: usize, noun: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {noun}{plural}")
}

fn machine_json(machine: &Machine) -> serde_json::Value {
    let found = &machine.capabilities;
    let projects: Vec<serde_json::Value> = machine
        .projects
        .iter()
        .map(|known| {
            json!({
                "path": known.remote.path,
                "remotes": known.remote.remotes,
                "tasks": known.remote.tasks,
                "allowed": known.remote.allowed,
                "project": known.project,
            })
        })
        .collect();
    let suggestions: Vec<serde_json::Value> = machine
        .suggestions
        .iter()
        .map(|suggestion| {
            json!({
                "project": suggestion.project,
                "path": suggestion.path,
                "remote": suggestion.remote,
            })
        })
        .collect();
    json!({
        "name": machine.name,
        "id": machine.id,
        "ssh": machine.settings.ssh,
        "tsk": machine.settings.tsk,
        "host": machine.settings.host,
        "tsk_version": machine.tsk_version,
        "protocol": machine.protocol,
        "hostname": found.hostname,
        "os": found.os,
        "arch": found.arch,
        "hosts": found.hosts,
        "tasks": found.tasks,
        "primary": found.primary,
        "projects": projects,
        "suggestions": suggestions,
    })
}

/// The commands that would link what looks like one project. A path there is that machine's
/// word, so both are quoted for the shell they get pasted into.
fn suggested(machine: &Machine) -> String {
    let line = |suggestion: &Suggestion| {
        terminal_text(&format!(
            "same repository ({}): tsk project link {} --env {} --path {}",
            suggestion.remote,
            shell_word(&suggestion.project),
            machine.name,
            shell_word(&suggestion.path)
        )) + "\n"
    };
    machine.suggestions.iter().map(line).collect()
}

fn shell_word(word: &str) -> String {
    let plain = |c: char| {
        c.is_ascii_alphanumeric()
            || matches!(c, '/' | '.' | '_' | '-' | ':' | '@' | '+')
            || (cfg!(windows) && c == '\\')
    };
    if !word.is_empty() && !word.starts_with('-') && word.chars().all(plain) {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

pub fn env_linked(machine: &Machine, shape: EnvShape) -> CliOutput {
    let mut human = terminal_text(&format!(
        "linked {} ({}), tsk {}",
        machine.name, machine.id, machine.tsk_version
    )) + "\n";
    human.push_str(&suggested(machine));
    if machine.capabilities.tasks > 0 {
        human.push_str(&format!(
            "{} in its own store: tsk env import {}\n",
            counted(machine.capabilities.tasks, "task"),
            machine.name
        ));
    }
    warned(
        shape.print(|| machine_json(machine), human),
        &machine.warnings,
    )
}

pub fn env_inspected(machine: &Machine, shape: EnvShape) -> CliOutput {
    let found = &machine.capabilities;
    let hosts = if found.hosts.is_empty() {
        "none".to_string()
    } else {
        found.hosts.join(", ")
    };
    let mut human = String::new();
    for (label, text) in [
        ("name", machine.name.clone()),
        ("id", machine.id.to_string()),
        ("ssh", machine.settings.ssh.clone().unwrap_or_default()),
        (
            "machine",
            format!("{}, {} {}", found.hostname, found.os, found.arch),
        ),
        (
            "tsk",
            format!("{}, protocol {}", machine.tsk_version, machine.protocol),
        ),
        ("hosts", hosts),
        ("tasks", format!("{} in its own store", found.tasks)),
    ] {
        human.push_str(&format!("{label:8}{}\n", terminal_text(&text)));
    }
    for known in &machine.projects {
        let mut line = known.remote.path.clone();
        if let Some(project) = &known.project {
            line.push_str(&format!(" · {project}"));
        }
        if known.remote.tasks > 0 {
            line.push_str(&format!(" · {}", counted(known.remote.tasks, "task")));
        }
        if !known.remote.allowed {
            line.push_str(" · outside allowed_roots");
        }
        human.push_str(&format!("{:8}{}\n", "project", terminal_text(&line)));
    }
    human.push_str(&suggested(machine));
    warned(
        shape.print(|| machine_json(machine), human),
        &machine.warnings,
    )
}

pub fn env_unlinked(unlinked: &Unlinked, shape: EnvShape) -> CliOutput {
    let value = || {
        json!({
            "name": unlinked.name,
            "id": unlinked.id,
            "left_dispatches": unlinked.left,
        })
    };
    let human = format!("unlinked {} ({})\n", unlinked.name, unlinked.id);
    warned(shape.print(value, human), &unlinked.warnings)
}

pub fn env_imported(imported: &Imported, shape: EnvShape) -> CliOutput {
    let mut human: String = imported
        .tasks
        .iter()
        .map(|task| {
            let line = format!("T{} was T{}: {}", task.number, task.from, task.title);
            terminal_text(&line) + "\n"
        })
        .collect();
    human.push_str(&format!(
        "imported {} from {}",
        counted(imported.tasks.len(), "task"),
        imported.name
    ));
    if imported.skipped > 0 {
        human.push_str(&format!(", {} already here", imported.skipped));
    }
    human.push('\n');
    let value = || {
        let tasks: Vec<serde_json::Value> = imported
            .tasks
            .iter()
            .map(|task| {
                json!({
                    "id": task.id,
                    "from": task.from,
                    "number": task.number,
                    "title": task.title,
                })
            })
            .collect();
        json!({ "name": imported.name, "imported": tasks, "skipped": imported.skipped })
    };
    shape.print(value, human)
}

/// One line per environment. One that failed makes the exit code 1, after every other ran.
pub fn env_synced(synced: &[Synced], shape: EnvShape) -> CliOutput {
    let mut human = String::new();
    let mut failed = String::new();
    let mut warnings = Vec::new();
    for one in synced {
        match &one.result {
            Ok(brought) => {
                let name = terminal_text(&one.name);
                human.push_str(&match brought.applied {
                    0 if brought.refused.is_empty() => format!("{name}: nothing to sync\n"),
                    1 => format!("{name}: 1 change applied\n"),
                    count => format!("{name}: {count} changes applied\n"),
                });
                warnings.extend(brought.refused.iter().cloned());
            }
            Err(error) => failed.push_str(&env_rejected(error).stderr),
        }
    }
    if synced.is_empty() {
        human.push_str("no environments\n");
    }
    let value = || {
        synced
            .iter()
            .map(|one| {
                let error = one.result.as_ref().err();
                json!({
                    "name": one.name,
                    "applied": one.result.as_ref().map_or(0, |brought| brought.applied),
                    "refused": one.result.as_ref().map_or(&[][..], |brought| &brought.refused),
                    "error": error.map(EnvError::message),
                })
            })
            .collect()
    };
    let mut output = warned(shape.print(value, human), &warnings);
    if !failed.is_empty() {
        output.stderr.push_str(&failed);
        output.code = 1;
    }
    output
}

pub fn project_linked(result: &ProjectCheckout) -> CliOutput {
    checkout_line("linked", result)
}

pub fn project_added(result: &ProjectCheckout) -> CliOutput {
    checkout_line("added", result)
}

fn checkout_line(done: &str, result: &ProjectCheckout) -> CliOutput {
    let line = format!(
        "{done} project {} ({} on {})",
        result.name, result.path, result.env
    );
    CliOutput {
        stdout: terminal_text(&line) + "\n",
        ..quiet()
    }
}

pub fn project_checkout_rejected(error: &ProjectCheckoutError) -> CliOutput {
    let (detail, code) = match error {
        ProjectCheckoutError::Refused { code, message } => {
            (format!("{code}: {}", human_reason(message)), 1)
        }
        ProjectCheckoutError::Store(message) => (human_reason(message), 3),
    };
    CliOutput {
        stderr: format!("tsk project: {detail}\n"),
        code,
        ..quiet()
    }
}

pub fn env_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(ENV_USAGE),
        purpose: "Link other machines to this board over ssh, so it knows their projects and tasks."
            .into(),
        groups: vec![
            group(
                "Arguments",
                &[
                    (
                        "<name>",
                        "what you call the machine: letters, numbers, hyphens, dots",
                    ),
                    (
                        "<target>",
                        "where ssh logs in, without a prompt: devbox, sam@devbox, a Host of your ssh config",
                    ),
                ],
            ),
            group(
                "Actions",
                &[
                    (
                        "link",
                        "connect, check the machine, and add it; again to change how it is reached",
                    ),
                    ("list", "show every environment, without connecting"),
                    ("inspect", "ask a machine for its version, hosts, and projects"),
                    (
                        "unlink",
                        "forget a machine; its tasks stay and come back when it is linked again",
                    ),
                    (
                        "import",
                        "copy the tasks of a machine's own store here, with new numbers",
                    ),
                    (
                        "sync",
                        "bring in the changes waiting on one machine, or on every one",
                    ),
                    (
                        "hub",
                        "hold a link open to every machine until stopped, so tsk there works on this board",
                    ),
                    ("bridge", "the same, for a board on a laptop: it takes no connection from outside"),
                    ("serve", "answer a board; it runs this over ssh itself"),
                ],
            ),
            group(
                "Options",
                &[
                    ("--ssh <target>", "with link: where to log in"),
                    (
                        "--tsk <path>",
                        "with link: tsk there, when ssh does not find it on PATH",
                    ),
                    (
                        "--host herdr|rex",
                        "with link: where its agents run; found by itself when only one is there",
                    ),
                    (
                        "--force",
                        "with unlink: leave worktrees that were not cleaned up",
                    ),
                    ("--state-dir <dir>", "use another board store"),
                ],
            ),
            group(
                "Output",
                &[
                    ("--json", "print the result as JSON"),
                    ("--compact", "with --json: leave out null and empty fields"),
                ],
            ),
        ],
        examples: vec![
            "tsk env link devbox --ssh sam@devbox".into(),
            "tsk env link devbox --ssh sam@devbox --tsk '~/.local/bin/tsk'".into(),
            "tsk env inspect devbox --json".into(),
            "tsk env import devbox".into(),
            "tsk env unlink devbox".into(),
        ],
        refusals: vec![
            "unknown-environment, not-configured".into(),
            "unreachable, protocol-mismatch, remote-refused".into(),
            "machine-mismatch: another machine answered than the one linked".into(),
            "link: same-machine, already-linked".into(),
            "unlink, import: live-dispatch".into(),
            "import: unsupported-format, invalid-project".into(),
            "sync: unsupported-outbox".into(),
        ],
        exit: exit_line("done", Some("refused, or a machine is out of reach"), true),
    })
}
