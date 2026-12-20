//! Output formatters for `tsk setup` (Herdr, Rex, and agent skills).

use super::error::{batch_blocked_error, setup_error};
use crate::cli::CliOutput;
use crate::text::terminal_text;

pub fn setup_agent_listed(json: bool) -> CliOutput {
    if json {
        return match crate::setup_agent::detection_json() {
            Ok(text) => CliOutput {
                stdout: text,
                stderr: String::new(),
                code: 0,
            },
            Err(error) => setup_error(&error.to_string(), 1),
        };
    }
    CliOutput {
        stdout: crate::setup_agent::list_text(),
        stderr: String::new(),
        code: 0,
    }
}

/// Plain probe output for installers (`--skill-states`, `herdr --check`).
pub fn setup_probe(text: String) -> CliOutput {
    CliOutput {
        stdout: text,
        stderr: String::new(),
        code: 0,
    }
}

pub fn setup_agent_detected_ids(ids: Vec<String>) -> CliOutput {
    CliOutput {
        stdout: if ids.is_empty() {
            String::new()
        } else {
            format!("{}\n", ids.join(" "))
        },
        stderr: String::new(),
        code: 0,
    }
}

pub fn setup_agent_written(
    target: &crate::setup_agent::Target,
    outcome: &crate::setup_agent::InstallOutcome,
    json: bool,
    hint: bool,
) -> CliOutput {
    if json {
        let mut payload =
            setup_agent_payload(outcome.kind(), Some(target.name()), Some(&outcome.path()));
        payload["skills_root"] = outcome.skills_root().display().to_string().into();
        payload["skills"] = skill_paths_json(outcome);
        return CliOutput {
            stdout: format!("{payload}\n"),
            stderr: String::new(),
            code: 0,
        };
    }
    CliOutput {
        stdout: format!("{}\n", installed_skills_text(outcome)),
        stderr: coordinator_hint(hint),
        code: 0,
    }
}

/// After a default run that left tsk-coordinator out: how to add it.
fn coordinator_hint(hint: bool) -> String {
    if hint {
        "hint: add tsk-coordinator with --coordinator, or both skills with --all\n".into()
    } else {
        String::new()
    }
}

pub fn setup_agent_exists(
    target: &crate::setup_agent::Target,
    path: &std::path::Path,
    json: bool,
) -> CliOutput {
    if json {
        return setup_agent_json("exists", Some(target.name()), Some(path), 1);
    }
    CliOutput {
        stdout: String::new(),
        stderr: "tsk setup: skill-exists\n".into(),
        code: 1,
    }
}

pub fn setup_agent_batch(
    result: crate::setup_agent::BatchResult,
    json: bool,
    hint: bool,
) -> CliOutput {
    if json {
        let payload = serde_json::json!({
            "outcome": if result.declined {
                "declined"
            } else if result.none_detected {
                "none-detected"
            } else if result.applied.is_empty()
                && result.skipped_current.is_empty()
                && !result.not_installed.is_empty()
            {
                // `--installed` with no skill on disk anywhere: nothing is current.
                "not-installed"
            } else if result.applied.is_empty() {
                "current"
            } else {
                "batch"
            },
            "applied": result.applied.iter().map(|(id, outcome)| serde_json::json!({
                "id": id,
                "kind": outcome.kind(),
                "path": outcome.path().display().to_string(),
                "skills_root": outcome.skills_root().display().to_string(),
                "skills": skill_paths_json(outcome),
            })).collect::<Vec<_>>(),
            "skipped_current": result.skipped_current,
            "not_installed": result.not_installed,
            "blocked": result.blocked,
            "declined": result.declined,
            "none_detected": result.none_detected,
        });
        return CliOutput {
            stdout: format!("{payload}\n"),
            stderr: batch_blocked_error(&result.blocked),
            code: u8::from(!result.blocked.is_empty()),
        };
    }
    // One summary row per agent on stdout, for the interactive and scripted paths alike.
    let mut stdout = String::new();
    for (id, outcome) in &result.applied {
        // Skill roots follow HOME and agent-directory overrides, so a control
        // character in the path must not reach the terminal.
        stdout.push_str(&format!("    {id:<8} {}\n", installed_skills_text(outcome)));
    }
    for id in &result.skipped_current {
        stdout.push_str(&format!("    {id:<8} current\n"));
    }
    for id in &result.not_installed {
        stdout.push_str(&format!("    {id:<8} not installed\n"));
    }
    for id in &result.blocked {
        stdout.push_str(&format!("    {id:<8} blocked (symlink)\n"));
    }
    if result.none_detected && stdout.is_empty() {
        stdout.push_str("No agent skill roots detected.\n");
    }
    CliOutput {
        stdout,
        stderr: format!(
            "{}{}",
            coordinator_hint(hint),
            batch_blocked_error(&result.blocked)
        ),
        code: u8::from(!result.blocked.is_empty()),
    }
}

/// `<skills root>  (tsk-cli, tsk-coordinator)`: the folder and every skill written there.
fn installed_skills_text(outcome: &crate::setup_agent::InstallOutcome) -> String {
    format!(
        "{}  ({})",
        terminal_text(&outcome.skills_root().display().to_string()),
        outcome.skill_names()
    )
}

fn skill_paths_json(outcome: &crate::setup_agent::InstallOutcome) -> serde_json::Value {
    outcome
        .skill_paths()
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .into()
}

fn setup_agent_payload(
    outcome: &str,
    target: Option<&str>,
    path: Option<&std::path::Path>,
) -> serde_json::Value {
    serde_json::json!({
        "outcome": outcome,
        "target": target,
        "path": path.map(|value| value.display().to_string()),
    })
}

fn setup_agent_json(
    outcome: &str,
    target: Option<&str>,
    path: Option<&std::path::Path>,
    code: u8,
) -> CliOutput {
    CliOutput {
        stdout: format!("{}\n", setup_agent_payload(outcome, target, path)),
        stderr: String::new(),
        code,
    }
}

pub fn setup(result: crate::setup::SetupResult) -> CliOutput {
    let mut stdout = String::new();
    if let Some(backup) = result.backup {
        stdout.push_str(&format!(
            "    Config backup:\n        {}\n",
            terminal_text(&backup.display().to_string())
        ));
    }
    // The content-addressed plugin root is not something users act on; it stays in
    // error messages, where `plugin unlink` or a manual look needs it.
    let shortcuts: Vec<String> = result
        .shortcuts
        .iter()
        .map(|(keys, label)| format!("{} {label}", terminal_text(keys)))
        .collect();
    if shortcuts.is_empty() {
        stdout.push_str("    Shortcuts:      none bound\n");
    } else {
        stdout.push_str(&format!("    Shortcuts:      {}\n", shortcuts.join(", ")));
    }
    if result.declined_conflicts {
        stdout.push_str("Declined conflicts were left unchanged.\n");
    }
    stdout.push_str(
        "\nReload Herdr (herdr server reload-config) or restart it to apply the shortcuts.\n",
    );
    CliOutput {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}

pub fn setup_rex(result: crate::setup::rex::RexSetupResult) -> CliOutput {
    let mut stdout = format!(
        "    Rex config:     {}\n",
        terminal_text(&result.config.display().to_string())
    );
    if let Some(backup) = result.backup {
        stdout.push_str(&format!(
            "    Config backup:\n        {}\n",
            terminal_text(&backup.display().to_string())
        ));
    }
    let shortcuts: Vec<String> = result
        .shortcuts
        .iter()
        .map(|(keys, label)| format!("{} {label}", terminal_text(keys)))
        .collect();
    if shortcuts.is_empty() {
        stdout.push_str("    Shortcuts:      none bound\n");
    } else {
        stdout.push_str(&format!("    Shortcuts:      {}\n", shortcuts.join(", ")));
    }
    if result.declined_conflicts {
        stdout.push_str("Declined conflicts were left unchanged.\n");
    }
    for (key, label, source) in &result.shadowed {
        stdout.push_str(&format!(
            "{} {label} is taken by a later binding at {}. Move require(\"tsk\") to the end of init.lua, then run tsk setup rex again.\n",
            terminal_text(key),
            terminal_text(source)
        ));
    }
    stdout.push_str("\nRex reloaded its config; the shortcuts work in every Rex pane.\n");
    CliOutput {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}
