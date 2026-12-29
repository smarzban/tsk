//! Output and help for `tsk home`.

use serde_json::json;

use super::error::usage_error;
use super::help::{exit_line, group, help, lines, HelpDoc, HOME_USAGE};
use super::json::receipt;
use super::serve::printed;
use crate::cli::home::names::{Done, Listed};
use crate::cli::CliOutput;
use crate::homes::HOME_ENV;
use crate::text::terminal_text;

pub fn home_usage(reason: &str) -> CliOutput {
    usage_error("home", reason, HOME_USAGE)
}

pub fn home_done(done: &Done, json: bool, compact: bool) -> CliOutput {
    match done {
        Done::Listed(homes) if json => {
            let rows = homes.iter().map(|home| {
                json!({
                    "name": home.name,
                    "home": home.home,
                    "default": home.is_default,
                    "device": home.device.as_ref().ok(),
                    "waiting": home.waiting.as_ref().ok(),
                    "error": home.device.as_ref().err().or(home.waiting.as_ref().err()),
                })
            });
            printed(receipt(rows.collect(), compact))
        }
        Done::Listed(homes) if homes.is_empty() => printed("no Homes\n".into()),
        Done::Listed(homes) => printed(homes.iter().map(listed).collect()),
        Done::Named(name) => printed(format!("the Home of this machine is called {name} now\n")),
        Done::Default(Some(name)) => printed(format!("{name} is the default Home\n")),
        Done::Default(None) => printed("no Home is the default one\n".into()),
        Done::Renamed { old, new } => printed(format!("{old} is called {new} now\n")),
        Done::Forgot(name, device) => {
            let device = device.as_deref().map_or("<device>".into(), terminal_text);
            printed(format!(
                "forgot {name}, and its copy and signing key here\nIt still lets this machine in: run tsk serve revoke {device} there\n"
            ))
        }
    }
}

fn listed(home: &Listed) -> String {
    let name = home.name.as_ref().map_or("(no name)", |name| name.as_str());
    let mut parts = vec![name.to_string(), home.home.to_string()];
    match &home.device {
        Ok(device) => parts.push(format!("as {device}")),
        Err(why) => parts.push(format!("cannot be read: {why}")),
    }
    if home.is_default {
        parts.push("default".into());
    }
    match &home.waiting {
        Ok(0) => {}
        Ok(1) => parts.push("1 change waits".into()),
        Ok(waiting) => parts.push(format!("{waiting} changes wait")),
        Err(why) => parts.push(format!("what waits cannot be read: {why}")),
    }
    format!("{}\n", terminal_text(&parts.join(" · ")))
}

pub fn home_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(HOME_USAGE),
        purpose: format!("Name the Homes this machine is paired with, and list or forget them. tsk join --home adds one. With more than one, {HOME_ENV}=<name> says which a command is for."),
        groups: vec![
            group(
                "Actions",
                &[
                    ("list", "every Home, what it calls this machine, and what waits for it"),
                    ("name", "name the one Home that has no name yet"),
                    ("default", "note one as the default; no command goes by it yet"),
                    ("rename", "call one something else"),
                    (
                        "forget",
                        "remove all that is kept here of one: credentials, copy, and signing key",
                    ),
                ],
            ),
            group(
                "Arguments",
                &[(
                    "<name>",
                    "1 to 16 lowercase letters, digits and hyphens, a letter first",
                )],
            ),
            group(
                "Options",
                &[
                    ("--clear", "with default: have none"),
                    ("--state-dir <dir>", "use another state directory"),
                ],
            ),
            group(
                "Output",
                &[
                    ("--json", "with list: print the result as JSON"),
                    ("--compact", "with --json: leave out null and empty fields"),
                ],
            ),
        ],
        examples: vec![
            "tsk home name personal".into(),
            "tsk home list --json".into(),
            "tsk home rename work acme".into(),
            "tsk home forget work".into(),
        ],
        refusals: vec![
            "not-joined: this machine is paired with no Home".into(),
            "unknown-home: no Home here has that name".into(),
            "home-exists: another Home here has that name".into(),
            "has-a-name: with name, every Home has one; use rename".into(),
            "changes-waiting: with forget, changes are here that no board has".into(),
            "runner-enrolled: this machine runs agents for its Home".into(),
            "has-a-board: this machine has a board of its own".into(),
            "inside-a-home: --state-dir is where a named Home is kept".into(),
            "busy: another tsk uses those files; try again".into(),
        ],
        exit: exit_line("done", Some("refused"), true),
    })
}
