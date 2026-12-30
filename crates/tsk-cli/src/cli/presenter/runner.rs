//! Output and help for `tsk runner`.

use serde_json::json;

use super::error::usage_error;
use super::help::{exit_line, group, help, lines, HelpDoc, RUNNER_USAGE};
use super::json::receipt;
use super::serve::printed;
use crate::cli::runner::{Placed, Standing};
use crate::cli::CliOutput;
use crate::devices::HomeCredentials;
use crate::signing::OwnerPublicKey;
use crate::text::terminal_text;

pub fn runner_usage(reason: &str) -> CliOutput {
    usage_error("runner", reason, RUNNER_USAGE)
}

/// What is still to do before `standing` runs anything.
fn missing(standing: &Standing) -> Vec<&'static str> {
    [
        (
            standing.home.is_none(),
            "tsk join pairs this machine with a board",
        ),
        (
            standing.home.is_some() && !standing.enrolled,
            "tsk runner enroll takes the code of tsk serve pair --runner",
        ),
        (
            standing.trust.keys.is_empty(),
            "tsk runner trust <owner-key> says whose approval counts; tsk approve --key prints it",
        ),
        (
            standing.trust.projects.is_empty(),
            "tsk runner project <project> says where a project is, in its directory",
        ),
        (
            standing.allowed_roots.is_empty(),
            "[serve] allowed_roots in config.toml names the folders agents may work in",
        ),
        (
            !standing.enabled,
            "[runner] enabled = true in config.toml turns it on",
        ),
    ]
    .into_iter()
    .filter_map(|(is_missing, what)| is_missing.then_some(what))
    .collect()
}

fn to_do(standing: &Standing) -> String {
    let all = missing(standing).into_iter();
    let all: String = all.map(|what| format!("  {what}\n")).collect();
    match all.is_empty() {
        true => String::new(),
        false => format!("still to do:\n{all}"),
    }
}

pub fn runner_enrolled(home: &HomeCredentials, standing: &Standing) -> CliOutput {
    let line = format!("{} may run agents for {}", home.name, home.home_id);
    printed(format!("{}\n{}", terminal_text(&line), to_do(standing)))
}

pub fn runner_trusts(key: &OwnerPublicKey, remove: bool, changed: bool) -> CliOutput {
    let what = match (remove, changed) {
        (false, true) => "goes by approvals of",
        (false, false) => "goes by approvals already of",
        (true, true) => "goes by no approval any more of",
        (true, false) => "never went by approvals of",
    };
    printed(format!("this machine {what} {key}\n"))
}

pub fn runner_placed(placed: &Placed) -> CliOutput {
    let (project, path) = (&placed.project, placed.path.display());
    let mut said = format!("{}\n", terminal_text(&format!("{project} is in {path}")));
    if !placed.is_allowed {
        said.push_str(
            "nothing runs there before [serve] allowed_roots in config.toml has a folder it is in\n",
        );
    }
    printed(said)
}

pub fn runner_forgot(project: &str) -> CliOutput {
    let line = format!("this machine has no place for {project} any more");
    printed(format!("{}\n", terminal_text(&line)))
}

pub fn runner_standing(standing: &Standing, as_json: bool, compact: bool) -> CliOutput {
    let Standing {
        home,
        enrolled,
        enabled,
        confirm,
        trust,
        allowed_roots,
    } = standing;
    if as_json {
        let value = json!({
            "home": home.as_ref().map(|home| home.home_id.to_string()),
            "name": home.as_ref().map(|home| &home.name),
            "enrolled": enrolled,
            "enabled": enabled,
            "confirm": confirm,
            "keys": trust.keys.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "projects": trust.projects,
            "allowed_roots": allowed_roots,
        });
        return printed(receipt(value, compact));
    }
    let word = |yes: bool, is: &str, is_not: &str| if yes { is } else { is_not }.to_string();
    let mut rows = vec![format!(
        "{} · {}",
        word(*enabled, "on", "off"),
        word(*confirm, "asks before each launch", "asks nobody"),
    )];
    if let Some(home) = home {
        let runs = word(*enrolled, "runs agents for", "is joined to");
        rows.push(format!("{} {runs} {}", home.name, home.home_id));
    }
    rows.extend(trust.keys.iter().map(|key| format!("owner key {key}")));
    let projects = trust.projects.iter();
    rows.extend(projects.map(|(project, path)| format!("{project} is in {}", path.display())));
    let roots = allowed_roots.iter();
    rows.extend(roots.map(|root| format!("allowed: {}", root.display())));
    let rows = rows.iter().map(|row| format!("{}\n", terminal_text(row)));
    printed(format!("{}{}", rows.collect::<String>(), to_do(standing)))
}

pub fn runner_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(RUNNER_USAGE),
        purpose: "Run agents on this machine for the board it joined. It connects to that board's machine, does only what the owner signed with tsk approve, and goes by its own config.toml, its own agent profiles and its own places of the projects.".into(),
        groups: vec![
            group(
                "Actions",
                &[
                    (
                        "enroll",
                        "take the code that tsk serve pair --runner shows on the board's machine; asked for, or read from stdin",
                    ),
                    (
                        "trust <owner-key>",
                        "go by the approvals of this key, which tsk approve --key prints",
                    ),
                    (
                        "project <project> [<path>]",
                        "say where a project of the board is here; this directory by itself",
                    ),
                    ("start", "connect and run agents until stopped"),
                    ("status", "show what this machine goes by, and what is missing"),
                ],
            ),
            group(
                "Options",
                &[
                    ("--remove", "with trust and project: take it back"),
                    ("--host <host>", "with start: launch in herdr or rex, when both are here"),
                    ("--state-dir <dir>", "use another state directory"),
                ],
            ),
            group(
                "Output",
                &[
                    ("--json", "with status: print the result as JSON"),
                    ("--compact", "with --json: leave out null and empty fields"),
                ],
            ),
        ],
        examples: vec![
            "tsk runner enroll".into(),
            "tsk runner project app ~/code/app".into(),
            "tsk runner start --host herdr".into(),
        ],
        refusals: vec![
            "not-joined: tsk join comes first".into(),
            "not-enrolled, no-runner: tsk runner enroll comes first".into(),
            "runner-off: [runner] enabled is not true".into(),
            "needs-terminal: it asks before each launch, and nobody can answer".into(),
            "busy: a runner or a tsk join is running here already".into(),
            "named-homes, inside-a-home: only a machine with one unnamed Home".into(),
            "invalid-code, wrong-code, no-pairing, other-code: not a code for this".into(),
            "unknown-project, needs-git-project, home-unreachable".into(),
            "revoked, board-restored, wrong-home, not-secure, unreachable".into(),
            "protocol-mismatch, unsupported, not-let-in".into(),
        ],
        exit: exit_line("done, or stopped", Some("refused"), true),
    })
}
