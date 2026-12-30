//! Output and help for `tsk home`.

use serde_json::json;

use super::error::{human_reason, usage_error};
use super::help::{exit_line, group, help, lines, HelpDoc, HOME_USAGE};
use super::json::receipt;
use super::quiet;
use super::serve::printed;
use crate::cli::home::names::{Done, Listed};
use crate::cli::CliOutput;
use crate::homes::{HomeName, HOME_ENV};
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
        purpose: format!("Name the Homes this machine is paired with, and list or forget them. tsk join --home adds one. With more than one, a command goes to the Home that has its directory, or that --home <name>, work:T12 or {HOME_ENV}=<name> says."),
        groups: vec![
            group(
                "Actions",
                &[
                    ("list", "every Home, what it calls this machine, and what waits for it"),
                    ("name", "name the one Home that has no name yet"),
                    ("default", "the Home for commands outside of Git repositories that name none"),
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

/// What one Home of several answered.
#[derive(Debug, Clone)]
pub struct OfHome {
    /// What it is called here. `None` for the one that nobody named.
    pub name: Option<HomeName>,
    /// The machine it is on, which stands for that.
    pub host: String,
    /// What the command prints for it, or a code and why there is nothing.
    pub said: Result<String, (String, String)>,
    /// What to say beside it.
    pub notes: Vec<String>,
    /// The command did not get through there with all that it was to do, and why, as far as that is
    /// not in what it prints.
    pub held_up: Option<Option<(String, String)>>,
}

/// The answers of every Home to `verb`. With `json` each has printed one value, and with `is_table`
/// lines that name their Home themselves. It fails when one of them did.
pub fn each_home(verb: &str, homes: &[OfHome], json: bool, is_table: bool) -> CliOutput {
    let mut output = quiet();
    let mut parts = Vec::new();
    for home in homes {
        let called = home
            .name
            .as_ref()
            .map_or(home.host.as_str(), HomeName::as_str);
        let called = terminal_text(called);
        let line = |(code, why): &(String, String)| {
            let (code, why) = (terminal_text(code), human_reason(why));
            format!("tsk {verb}: {called}: {code}: {why}\n")
        };
        for note in &home.notes {
            let note = terminal_text(note);
            output.stderr.push_str(&format!("tsk: {called}: {note}\n"));
        }
        if home.said.is_err() || home.held_up.is_some() {
            output.code = 1;
        }
        // A script reads it in the value itself.
        let held_up = home.held_up.iter().flatten().filter(|_| !json);
        held_up.for_each(|why| output.stderr.push_str(&line(why)));
        match &home.said {
            Ok(said) if json => {
                let name = json!(home.name);
                parts.push(format!(
                    "{{\"home\":{name},\"result\":{}}}",
                    said.trim_end()
                ));
            }
            Err((code, message)) if json => parts.push(
                json!({ "home": home.name, "error": { "code": code, "message": message } })
                    .to_string(),
            ),
            Err(why) => output.stderr.push_str(&line(why)),
            Ok(said) if is_table => parts.push(said.clone()),
            Ok(said) => {
                let is_line = said.trim_end().lines().count() == 1;
                parts.push(match is_line {
                    true => format!("{called}: {said}"),
                    false => format!("{called}:\n{said}"),
                });
            }
        }
    }
    output.stdout = match (json, is_table) {
        (true, _) => format!("[{}]\n", parts.join(",")),
        (_, true) => parts.concat(),
        _ if parts.iter().all(|part| part.lines().count() == 1) => parts.concat(),
        _ => parts.join("\n"),
    };
    output
}
