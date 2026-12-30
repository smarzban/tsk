//! Output and help for `tsk serve` and `tsk join`.

use serde_json::json;

use super::error::{human_reason, usage_error};
use super::help::{exit_line, group, help, lines, HelpDoc, JOIN_USAGE, SERVE_USAGE};
use super::json::receipt;
use super::quiet;
use crate::backup::human_time;
use crate::cli::home::Failure;
use crate::cli::join::Joined;
use crate::cli::serve::{HomeError, NewPairing};
use crate::cli::CliOutput;
use crate::devices::{Device, Revoked, PAIRING_ATTEMPTS, PAIRING_LIFETIME};
use crate::homes::HOME_ENV;
use crate::text::terminal_text;

pub fn serve_usage(reason: &str) -> CliOutput {
    usage_error("serve", reason, SERVE_USAGE)
}

pub fn join_usage(reason: &str) -> CliOutput {
    usage_error("join", reason, JOIN_USAGE)
}

/// `verb` is `serve` or `join`.
pub fn home_rejected(verb: &str, error: &HomeError) -> CliOutput {
    let (detail, code) = match error {
        HomeError::Refused { code, message } => (format!("{code}: {}", human_reason(message)), 1),
        HomeError::Store(message) => (human_reason(message), 3),
    };
    CliOutput {
        stderr: format!("tsk {verb}: {detail}\n"),
        code,
        ..quiet()
    }
}

/// Why a command on the board of Home did not go through. Without an answer it may be saved, as
/// when a store cannot be written: look before trying again.
pub fn home_failed(verb: &str, failure: &Failure) -> CliOutput {
    let (detail, code) = match failure {
        Failure::Away(message) => (format!("home-unreachable: {}", human_reason(message)), 1),
        Failure::Refused { code, message } => (
            format!("{}: {}", human_reason(code), human_reason(message)),
            if code == "store-error" { 3 } else { 1 },
        ),
        Failure::Unanswered(message) => (
            format!(
                "no-answer: {}; look at the board before you try again",
                human_reason(message)
            ),
            3,
        ),
    };
    CliOutput {
        stderr: format!("tsk {verb}: {detail}\n"),
        code,
        ..quiet()
    }
}

pub(super) fn printed(stdout: String) -> CliOutput {
    CliOutput { stdout, ..quiet() }
}

pub fn pairing_opened(pairing: &NewPairing) -> CliOutput {
    let (name, role) = (&pairing.name, pairing.role.key());
    let minutes = PAIRING_LIFETIME.as_secs() / 60;
    if pairing.runner {
        return printed(format!(
            "code that has {name} run agents for this board, for one use within {minutes} minutes:\n\n  {}\n\nOn {name}, run tsk runner enroll and type it there.\n",
            pairing.code.shown()
        ));
    }
    printed(format!(
        "pairing code for {name} ({role}), for one use within {minutes} minutes:\n\n  {}\n\nOn {name}, run tsk join with the address that tsk serve shows, and type it there.\n",
        pairing.code.shown()
    ))
}

pub fn devices_listed(devices: &[Device], json: bool, compact: bool) -> CliOutput {
    if json {
        let rows = devices.iter().map(|device| {
            json!({
                "id": device.id,
                "name": device.name,
                "role": device.role,
                "runner": device.runner,
                "created": device.created,
                "last_seen": device.last_seen,
                "revoked": device.revoked,
            })
        });
        return printed(receipt(rows.collect(), compact));
    }
    if devices.is_empty() {
        return printed("no devices\n".into());
    }
    let rows = devices.iter().map(|device| {
        let mut parts = vec![device.name.clone(), device.role.key().to_string()];
        if device.runner {
            parts.push("runner".into());
        }
        parts.push(format!("paired {}", human_time(device.created)));
        match (device.revoked, device.last_seen) {
            (Some(at), _) => parts.push(format!("revoked {}", human_time(at))),
            (None, Some(at)) => parts.push(format!("last seen {}", human_time(at))),
            (None, None) => {}
        }
        format!("{}\n", terminal_text(&parts.join(" · ")))
    });
    printed(rows.collect())
}

pub fn device_revoked(name: &str, revoked: &Revoked) -> CliOutput {
    let mut said = String::new();
    if revoked.device.is_some() {
        said.push_str(&format!("revoked {name}\n"));
    }
    if revoked.code {
        said.push_str(&format!("the open pairing code for {name} is void\n"));
    }
    printed(said)
}

pub fn runner_revoked(name: &str) -> CliOutput {
    printed(format!("{name} runs no agents for this board any more\n"))
}

pub fn joined(joined: &Joined) -> CliOutput {
    let (home, route) = (&joined.home, &joined.route);
    let device = format!("{} ({})", joined.device.name, joined.device.role.key());
    let line = if joined.paired {
        format!("joined {home} as {device} over {route}")
    } else {
        format!("{route} leads to {home}, where this machine is {device}")
    };
    let mut said = format!("{}\n", terminal_text(&line));
    if let Some(name) = joined.name.as_ref().filter(|_| joined.paired) {
        said.push_str(&format!("this machine calls it {name}\n"));
        if let Some(named) = &joined.named {
            said.push_str(&format!(
                "the Home it had before is called {named} now; tsk home rename {named} <name> changes that\n"
            ));
        }
    }
    let flag = joined.name.as_ref();
    let flag = flag.map_or_else(String::new, |name| format!(" --home {name}"));
    let stderr = joined.no_copy.as_ref().map(|why| {
        let why = terminal_text(why);
        format!("tsk join: no copy of its board is here yet: {why}; tsk list{flag} gets one\n")
    });
    CliOutput {
        stderr: stderr.unwrap_or_default(),
        ..printed(said)
    }
}

pub fn serve_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(SERVE_USAGE),
        purpose: "Serve this machine's board to the devices that were paired with it here. Being on the tailnet, or logged in over ssh, lets nobody in.".into(),
        groups: vec![
            group(
                "Actions",
                &[
                    (
                        "pair",
                        "show a code that lets in one new device; only in a terminal on this machine",
                    ),
                    ("devices", "list the devices, revoked ones too"),
                    (
                        "revoke",
                        "end a device: its open links close, and it cannot come back",
                    ),
                    (
                        "--runner",
                        "with pair: a code that has a paired device run agents, for tsk runner enroll; with revoke: end only that",
                    ),
                ],
            ),
            group(
                "Serve",
                &[
                    (
                        "--tailscale-serve",
                        "serve on this machine's tailnet name until stopped; other routes stay as they are",
                    ),
                    ("--https-port <n>", "the port there (18443)"),
                    (
                        "--port <n>",
                        "the port on 127.0.0.1 behind it; a free one by itself",
                    ),
                    (
                        "--stdio",
                        "answer one device over stdin and stdout; tsk join --ssh runs it",
                    ),
                ],
            ),
            group(
                "Pair",
                &[
                    (
                        "--name <name>",
                        "what the device is called: letters, numbers, hyphens, dots",
                    ),
                    ("--role <role>", "read-only, worker, editor, or owner"),
                ],
            ),
            group("Options", &[("--state-dir <dir>", "use another board store")]),
            group(
                "Output",
                &[
                    ("--json", "with devices: print the result as JSON"),
                    ("--compact", "with --json: leave out null and empty fields"),
                ],
            ),
        ],
        examples: vec![
            "tsk serve --tailscale-serve".into(),
            "tsk serve pair --name laptop --role editor".into(),
            "tsk serve pair --name laptop --runner".into(),
            "tsk serve devices --json".into(),
            "tsk serve revoke laptop".into(),
        ],
        refusals: vec![
            "not-the-home: this machine works on another machine's board".into(),
            "needs-terminal: a pairing code is only made in a terminal here".into(),
            "device-exists: a device has that name; revoke it first".into(),
            "unknown-device: no device has that name".into(),
            "read-only: with --runner, a device that only reads the board".into(),
            "funnel-on: Tailscale Funnel opens this machine to the internet".into(),
            "port-in-use: something is served on that port already".into(),
            "tailscale-failed: tailscale is not there, not connected, or refused".into(),
            "unsupported: this CPU lacks instructions the cryptography needs".into(),
            "not-let-in, no-link: with --stdio, the caller is no device or left".into(),
        ],
        exit: exit_line("done, or stopped", Some("refused"), true),
    })
}

pub fn join_help() -> CliOutput {
    help(HelpDoc {
        usage: lines(JOIN_USAGE),
        purpose: format!("Pair this machine with the board that tsk serve offers on another one. It asks for the code that tsk serve pair shows there, or reads it from stdin. A code takes {PAIRING_ATTEMPTS} tries. On a paired machine it checks the route and keeps it as one more; with --home it pairs with another Home beside that one. {HOME_ENV}=<name> stands for --home, but only for a Home that is here already."),
        groups: vec![
            group(
                "Arguments",
                &[("<https-url>", "the address that tsk serve shows")],
            ),
            group(
                "Options",
                &[
                    (
                        "--ssh <target>",
                        "go over ssh instead: devbox, sam@devbox, a Host of your ssh config",
                    ),
                    (
                        "--tsk <path>",
                        "with --ssh: tsk there, when ssh does not find it on PATH",
                    ),
                    (
                        "--home <name>",
                        "what this machine calls that Home, beside others it has",
                    ),
                    (
                        "--replace",
                        "pair anew and forget the Home this machine had; with --home, that one. The same Home keeps your approval key",
                    ),
                    ("--state-dir <dir>", "use another state directory"),
                ],
            ),
        ],
        examples: vec![
            "tsk join https://devbox.example.ts.net:18443".into(),
            "tsk join --ssh sam@devbox".into(),
            "tsk join https://office.example.ts.net:18443 --home work".into(),
        ],
        refusals: vec![
            "invalid-code: what was typed is no pairing code".into(),
            "wrong-code: it is not the code that is open there".into(),
            "no-pairing: no code is open there, or it is used up".into(),
            "revoked: that Home no longer lets this machine in".into(),
            "wrong-home: not the Home this machine is paired with".into(),
            "home-exists: with --home, that Home or that name is here already".into(),
            "home-required: several Homes are here; say which with --home".into(),
            format!("unknown-home: {HOME_ENV} names no Home here; --home pairs a new one"),
            "changes-waiting: with --replace, changes for the old Home are only here".into(),
            "inside-a-home: --state-dir is where a named Home is kept".into(),
            "runner-enrolled: with --home, this machine runs agents for its Home".into(),
            "board-restored: the board there was restored; pair again".into(),
            "runner-code: the code is for tsk runner enroll, on a joined machine".into(),
            "redirected, not-secure, unreachable: no safe way to the address".into(),
            "protocol-mismatch: one of the two tsk needs an update".into(),
            "not-let-in, busy, unsupported".into(),
        ],
        exit: exit_line("joined", Some("refused"), true),
    })
}
