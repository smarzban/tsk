//! `tsk serve`: the board on this machine, for the devices that were paired with it here. `pair`,
//! `devices` and `revoke` work on this machine's own files: nothing that comes over a connection
//! reaches them.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::cli::args::ArgCursor;
use crate::cli::common;
use crate::device::{Role, Secret};
use crate::devices::{Device, Devices, Revoked};
use crate::domain::{normalize_thread, thread_refusal_message, EnvId};
use crate::homes::ClientRoot;
use crate::store::TaskStore;
use crate::transport::{AuthError, PairingCode};

mod https;
pub(in crate::cli) mod link;
pub(in crate::cli) mod log;
mod origins;
pub(in crate::cli) mod rpc;
mod runner;
pub(in crate::cli) mod stop;
mod tailscale;

/// The port of this machine's tailnet name when none is asked for. Not 443: another service is
/// likely to be there.
pub const HTTPS_PORT: u16 = 18443;

/// One `tsk serve` action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServeAction {
    /// Behind `tailscale serve`, on `https` of the tailnet name and loopback `port` (0 picks one).
    Tailscale {
        https: u16,
        port: u16,
    },
    /// One device, over this process's stdin and stdout.
    Stdio,
    Pair {
        name: String,
        role: Role,
    },
    /// `pair --runner`: a code that has a paired device run agents too.
    PairRunner {
        name: String,
    },
    Devices,
    Revoke {
        name: String,
    },
    /// `revoke --runner`: the device stays, and runs no agents any more.
    RevokeRunner {
        name: String,
    },
}

/// Parsed `tsk serve` input.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlagServe {
    pub action: Option<ServeAction>,
    pub state_dir: Option<PathBuf>,
    pub help: bool,
    pub json: bool,
    /// `--compact`: with `--json`, leave out null and empty fields.
    pub compact: bool,
}

/// Parse `tsk serve` arguments, including argv0.
pub fn parse(args: &[String]) -> Result<FlagServe, String> {
    let mut cursor = ArgCursor::for_verb(args, "serve")?;
    let mut parsed = FlagServe::default();
    let mut words: Vec<&str> = Vec::new();
    let mut given: Vec<(&'static str, String)> = Vec::new();
    'next: while let Some(flag) = cursor.peek() {
        if let Some(dir) = cursor.take_state_dir()? {
            parsed.state_dir = Some(dir);
            continue;
        }
        for name in ["--name", "--role", "--https-port", "--port"] {
            if let Some(value) = cursor.take_value_flag(name)? {
                if given.iter().any(|(known, _)| *known == name) {
                    return Err(format!("{name} given more than once"));
                }
                given.push((name, value));
                continue 'next;
            }
        }
        match flag {
            "--tailscale-serve" => given.push(("--tailscale-serve", String::new())),
            "--stdio" => given.push(("--stdio", String::new())),
            "--runner" => given.push(("--runner", String::new())),
            "--json" => parsed.json = true,
            "--compact" => parsed.compact = true,
            "--help" => parsed.help = true,
            flag if flag.starts_with('-') => return Err(format!("unknown serve argument {flag}")),
            word => words.push(word),
        }
        cursor.advance();
    }
    if parsed.help {
        return Ok(parsed);
    }
    let has = |flag: &str| given.iter().any(|(known, _)| *known == flag);
    let value = |flag: &str| {
        let found = given.iter().find(|(known, _)| *known == flag);
        found.map(|(_, value)| value.as_str())
    };
    let (what, takes): (&str, &[&str]) = match words.first() {
        None if has("--stdio") => ("--stdio", &["--stdio"]),
        None => (
            "--tailscale-serve",
            &["--tailscale-serve", "--https-port", "--port"],
        ),
        Some(&"pair") => ("pair", &["--name", "--role", "--runner"]),
        Some(&"devices") => ("devices", &[]),
        Some(&"revoke") => ("revoke", &["--runner"]),
        Some(other) => return Err(format!("unknown serve action {other}")),
    };
    if let Some((flag, _)) = given.iter().find(|(flag, _)| !takes.contains(flag)) {
        return Err(format!("{flag} does not go with serve {what}"));
    }
    if parsed.json && what != "devices" {
        return Err(format!("--json does not go with serve {what}"));
    }
    let operands = words.get(1..).unwrap_or_default();
    let most = usize::from(what == "revoke");
    if let Some(extra) = operands.get(most) {
        return Err(format!("unexpected serve argument {extra}"));
    }
    parsed.action = Some(match what {
        "--stdio" => ServeAction::Stdio,
        "--tailscale-serve" if !has("--tailscale-serve") => {
            return Err("serve needs --tailscale-serve or --stdio, or an action".into())
        }
        "--tailscale-serve" => ServeAction::Tailscale {
            https: match value("--https-port") {
                None => HTTPS_PORT,
                Some(port) => match parse_port(port) {
                    Some(port @ 1..) => port,
                    _ => return Err("--https-port takes a number from 1 to 65535".into()),
                },
            },
            port: match value("--port") {
                None => 0,
                Some(port) => parse_port(port).ok_or("--port takes a number from 0 to 65535")?,
            },
        },
        "pair" if has("--runner") => {
            if has("--role") {
                return Err(
                    "--runner is for a device that is paired already, and has its role".into(),
                );
            }
            ServeAction::PairRunner {
                name: parse_name(value("--name").ok_or("serve pair needs --name <name>")?)?,
            }
        }
        "pair" => ServeAction::Pair {
            name: parse_name(value("--name").ok_or("serve pair needs --name <name>")?)?,
            role: value("--role")
                .and_then(Role::parse)
                .ok_or("serve pair needs --role read-only, worker, editor, or owner")?,
        },
        "devices" => ServeAction::Devices,
        "revoke" if has("--runner") => ServeAction::RevokeRunner {
            name: parse_name(operands.first().ok_or("device name is required")?)?,
        },
        _ => ServeAction::Revoke {
            name: parse_name(operands.first().ok_or("device name is required")?)?,
        },
    });
    Ok(parsed)
}

fn parse_port(text: &str) -> Option<u16> {
    let digits = text.bytes().all(|byte| byte.is_ascii_digit());
    digits.then(|| text.parse().ok()).flatten()
}

/// A device name, by the thread-name rules.
fn parse_name(value: &str) -> Result<String, String> {
    normalize_thread(value).map_err(|error| {
        let reason = thread_refusal_message(error).replacen("thread", "name", 1);
        format!("invalid device name · {reason}")
    })
}

/// Why `tsk serve` or `tsk join` did not do it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeError {
    /// Exit 1: a stable code, and a message for people.
    Refused { code: &'static str, message: String },
    /// Exit 3: a file of the board or beside it could not be read or written.
    Store(String),
}

impl HomeError {
    pub(super) fn refused(code: &'static str, message: impl Into<String>) -> Self {
        Self::Refused {
            code,
            message: message.into(),
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Refused { message, .. } | Self::Store(message) => message,
        }
    }

    pub(super) fn store(error: impl std::fmt::Display) -> Self {
        Self::Store(error.to_string())
    }

    /// Cryptography that did not work before anyone was asked anything.
    pub(super) fn crypto(error: AuthError) -> Self {
        Self::refused("unsupported", error.to_string())
    }
}

pub(super) fn unix_now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.unwrap_or_default().as_secs()
}

/// The state directory of the board on this machine. One that works on the board of its Home has
/// none, and its files must not make one.
pub fn own_board(state_dir: Option<PathBuf>) -> Result<PathBuf, HomeError> {
    let state_dir = common::state_dir_or_default(state_dir);
    if ClientRoot::new(&state_dir).is_joined()? {
        return Err(HomeError::refused(
            "not-the-home",
            "this machine works on another machine's board; run it there",
        ));
    }
    Ok(state_dir)
}

fn home_id(state_dir: &Path) -> Result<EnvId, HomeError> {
    let id = crate::backup::machine_id(state_dir)
        .map_err(|error| HomeError::store(format!("could not read machine-id: {error}")))?;
    EnvId::parse(&id).map_err(|error| HomeError::store(format!("machine-id: {error}")))
}

/// Answer devices behind `tailscale serve` until stopped.
pub fn over_tailscale(state_dir: &Path, https: u16, port: u16) -> Result<(), HomeError> {
    https::run(state_dir, https, port)
}

/// Answer the one device at the other end of stdin and stdout until it leaves.
pub fn over_stdio(state_dir: &Path) -> Result<(), HomeError> {
    link::over_stdio(state_dir)
}

/// A code that waits for its device, for the one screen it is shown on.
pub struct NewPairing {
    pub name: String,
    pub role: Role,
    /// It is for `tsk runner enroll`, and not for `tsk join`.
    pub runner: bool,
    pub code: PairingCode,
}

/// Open a pairing for a device `name`, which will have `role`. Only for someone who sits at a
/// terminal of this machine: the code goes nowhere but to that screen.
pub fn pair(
    state_dir: &Path,
    name: &str,
    role: Role,
    at_a_terminal: bool,
) -> Result<NewPairing, HomeError> {
    let (code, digest) = new_code(at_a_terminal)?;
    // What the device is going to remember has to be there before it asks.
    home_id(state_dir)?;
    let store = TaskStore::new(state_dir);
    store.ensure_board_generation().map_err(HomeError::store)?;
    let opened = Devices::new(state_dir).open_pairing(name, role, digest, unix_now());
    if !opened.map_err(HomeError::store)? {
        return Err(HomeError::refused(
            "device-exists",
            format!("a device {name} is paired; tsk serve revoke {name} ends it"),
        ));
    }
    Ok(NewPairing {
        name: name.to_string(),
        role,
        runner: false,
        code,
    })
}

fn new_code(at_a_terminal: bool) -> Result<(PairingCode, Secret), HomeError> {
    if !at_a_terminal {
        return Err(HomeError::refused(
            "needs-terminal",
            "a pairing code is made in a terminal on this machine, by the person who carries it over",
        ));
    }
    let code = PairingCode::random().map_err(HomeError::crypto)?;
    let digest = code.digest().map_err(HomeError::crypto)?;
    Ok((code, digest))
}

fn unknown_device(name: &str) -> HomeError {
    HomeError::refused(
        "unknown-device",
        format!("no device {name} is paired; tsk serve devices shows them"),
    )
}

/// Open a pairing that has the device `name` run agents for this board. It gets another token for
/// that, which opens no board.
pub fn pair_runner(
    state_dir: &Path,
    name: &str,
    at_a_terminal: bool,
) -> Result<NewPairing, HomeError> {
    let (code, digest) = new_code(at_a_terminal)?;
    let known = devices(state_dir)?.into_iter();
    let device = known
        .filter(|device| device.revoked.is_none())
        .find(|device| device.name == name)
        .ok_or_else(|| unknown_device(name))?;
    // No task can be sent to its machine.
    if device.role < Role::Worker {
        return Err(HomeError::refused(
            "read-only",
            format!("{name} only reads the board; pair it anew as a worker or more first"),
        ));
    }
    let opened = Devices::new(state_dir).open_runner_pairing(name, digest, unix_now());
    if !opened.map_err(HomeError::store)? {
        return Err(unknown_device(name));
    }
    Ok(NewPairing {
        name: name.to_string(),
        role: device.role,
        runner: true,
        code,
    })
}

/// Have the device `name` run no agents any more. It stays a device of the board.
pub fn revoke_runner(state_dir: &Path, name: &str) -> Result<(), HomeError> {
    match Devices::new(state_dir)
        .end_runner(name)
        .map_err(HomeError::store)?
    {
        true => Ok(()),
        false => Err(HomeError::refused(
            "unknown-device",
            format!("no device {name} runs agents for this board; tsk serve devices shows them"),
        )),
    }
}

pub fn devices(state_dir: &Path) -> Result<Vec<Device>, HomeError> {
    Devices::new(state_dir).all().map_err(HomeError::store)
}

/// End the device `name`. Every `tsk serve` of this board drops it by itself.
pub fn revoke(state_dir: &Path, name: &str) -> Result<Revoked, HomeError> {
    let revoked = Devices::new(state_dir).revoke(name, unix_now());
    let revoked = revoked.map_err(HomeError::store)?;
    if revoked == Revoked::default() {
        return Err(unknown_device(name));
    }
    if let Some(device) = &revoked.device {
        // Nothing is sent to its machine any more, and another may have its name. What names it
        // keeps doing so. The device is out already, whatever becomes of this.
        let _ = TaskStore::new(state_dir).locked_transition_if_changed(|state| {
            let changed = state.unregister_environment(&device.machine());
            Ok(((), changed))
        });
    }
    Ok(revoked)
}

#[cfg(test)]
mod tests;
