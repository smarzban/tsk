//! `tsk runner`: have this machine run agents for the board it joined. What it does for that board
//! is said here and nowhere else: whose signature it goes by, where each project is, and whether it
//! runs at all.

use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::agents::ConfigDocument;
use crate::cli::args::ArgCursor;
use crate::cli::common;
use crate::cli::home::{
    first_way, joined, no_way, not_connected, says, HomeSession, HELLO_TIMEOUT, UNREACHABLE,
};
use crate::cli::join::{enter_as, home_of, read_code, Opened, Route};
use crate::cli::serve::{stop, HomeError};
use crate::device::Secret;
use crate::devices::HomeCredentials;
use crate::dispatch::exec::{is_under, Confirm, ExecServer, RunnerLinks, ServedMachine, METHODS};
use crate::dispatch::{approved_brief, spawn_agent_naming, HostKind, SystemDispatchHost};
use crate::domain::{AgentHost, ApprovedAction, DomainState, LaunchManifest, MergeWay, TaskScope};
use crate::homes::{ClientRoot, Paired};
use crate::repository::repository_root;
use crate::runner::{read_runner, while_running, write_runner, Run, RunnerCredentials, Trust};
use crate::signing::OwnerPublicKey;
use crate::text::terminal_text;
use crate::transport::{
    connect, Claim, Handler, Hello, Home, Peer, RpcError, Streams, Welcome, HEARTBEAT,
};

/// How soon a runner tries again after its link ended, and how long that grows to be while its Home
/// is away.
const AGAIN: Duration = Duration::from_secs(1);
const AGAIN_AT_MOST: Duration = Duration::from_secs(60);

/// How soon it notices that it is to end.
const LOOK_EVERY: Duration = Duration::from_millis(200);

/// Home said no, or cannot be trusted to be Home. Nothing changes that but a person.
const FINAL: [&str; 7] = [
    "revoked",
    "no-runner",
    "board-restored",
    "wrong-home",
    "not-secure",
    "unsupported",
    "protocol-mismatch",
];

/// One `tsk runner` action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunnerAction {
    Enroll,
    Trust {
        key: OwnerPublicKey,
        remove: bool,
    },
    Project {
        project: String,
        /// `None` for the directory the command was given in.
        path: Option<PathBuf>,
        remove: bool,
    },
    Status,
    Start {
        host: Option<AgentHost>,
    },
}

/// Parsed `tsk runner` input.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlagRunner {
    pub action: Option<RunnerAction>,
    pub state_dir: Option<PathBuf>,
    pub help: bool,
    pub json: bool,
    pub compact: bool,
}

/// Parse `tsk runner` arguments, including argv0.
pub fn parse(args: &[String]) -> Result<FlagRunner, String> {
    let mut cursor = ArgCursor::for_verb(args, "runner")?;
    let mut parsed = FlagRunner::default();
    let (mut words, mut host, mut remove) = (Vec::new(), None, false);
    while let Some(word) = cursor.peek() {
        if let Some(dir) = cursor.take_state_dir()? {
            parsed.state_dir = Some(dir);
            continue;
        }
        if let Some(value) = cursor.take_value_flag("--host")? {
            let named = match value.as_str() {
                "herdr" => AgentHost::Herdr,
                "rex" => AgentHost::Rex,
                _ => return Err("--host takes herdr or rex".into()),
            };
            if host.replace(named).is_some() {
                return Err("--host given more than once".into());
            }
            continue;
        }
        match word {
            "--remove" => remove = true,
            "--json" => parsed.json = true,
            "--compact" => parsed.compact = true,
            "--help" => parsed.help = true,
            flag if flag.starts_with('-') => {
                return Err(format!("unknown runner argument {flag}"));
            }
            word => words.push(word),
        }
        cursor.advance();
    }
    if parsed.help {
        return Ok(parsed);
    }
    let action = *words.first().ok_or("runner action is required")?;
    if host.is_some() && action != "start" {
        return Err(format!("--host does not go with runner {action}"));
    }
    if remove && !["trust", "project"].contains(&action) {
        return Err(format!("--remove does not go with runner {action}"));
    }
    if parsed.json && action != "status" {
        return Err(format!("--json does not go with runner {action}"));
    }
    if parsed.compact && !parsed.json {
        return Err("--compact needs --json".into());
    }
    let operands = &words[1..];
    let most = match action {
        "trust" => 1,
        "project" if remove => 1,
        "project" => 2,
        _ => 0,
    };
    parsed.action = Some(match action {
        "enroll" => RunnerAction::Enroll,
        "trust" => {
            let key = operands.first().ok_or("an owner key is required")?;
            let key = OwnerPublicKey::parse(key)
                .ok_or("that is no owner key; tsk approve --key prints it, 64 hex digits")?;
            RunnerAction::Trust { key, remove }
        }
        "project" => RunnerAction::Project {
            project: operands.first().ok_or("a project is required")?.to_string(),
            path: operands.get(1).map(PathBuf::from),
            remove,
        },
        "status" => RunnerAction::Status,
        "start" => RunnerAction::Start { host },
        other => return Err(format!("unknown runner action {other}")),
    });
    if let Some(extra) = operands.get(most) {
        // Someone may have typed the code here, where others could read it.
        return Err(match action {
            "enroll" => {
                "enroll takes no argument: it asks for the code, or reads it from stdin".into()
            }
            _ => format!("unexpected runner argument {extra}"),
        });
    }
    Ok(parsed)
}

fn home(state_dir: &Path) -> Result<HomeCredentials, HomeError> {
    joined(state_dir)?.ok_or_else(|| {
        HomeError::refused(
            "not-joined",
            "this machine works on no other machine's board; tsk join pairs it with one first",
        )
    })
}

/// A machine that runs agents has one Home, without a name: its approvals and dispatches are all of
/// that one.
pub fn check_one_home(state_dir: &Path) -> Result<(), HomeError> {
    let root = ClientRoot::new(state_dir);
    root.check_is_machine_dir()?;
    match root.paired()? {
        Paired::Named(_) => Err(HomeError::refused(
            "named-homes",
            "a machine with named Homes runs no agents; pair another state directory for that, with --state-dir",
        )),
        Paired::No | Paired::Unnamed(_) => Ok(()),
    }
}

/// Have this machine run agents for the board it joined, with the code that was made for that. What
/// it gets for it opens no board, as its token for the board runs no agents.
pub fn enroll(
    state_dir: &Path,
    stdin: &mut impl Read,
    at_a_terminal: bool,
) -> Result<HomeCredentials, HomeError> {
    home(state_dir)?;
    // Until the token is kept: the Home gets no name and no other one beside it meanwhile.
    ClientRoot::new(state_dir).locked(|_| enroll_here(state_dir, stdin, at_a_terminal))
}

fn enroll_here(
    state_dir: &Path,
    stdin: &mut impl Read,
    at_a_terminal: bool,
) -> Result<HomeCredentials, HomeError> {
    check_one_home(state_dir)?;
    let home = home(state_dir)?;
    if at_a_terminal {
        eprint!("Pairing code: ");
    }
    let secret = read_code(stdin)?.secret().map_err(HomeError::crypto)?;
    let paired = first_way(&home, |ways, unusable| {
        by_first(ways, unusable, Claim::Pairing, &secret)
    });
    let (streams, there, device) = paired?;
    streams.end();
    let is_for_this = device.runner && device.device == home.device_id && there == home_of(&home);
    let Some(token) = device.token.filter(|_| is_for_this) else {
        return Err(HomeError::refused(
            "other-code",
            format!(
                "that code was for something else, and is used up now; tsk serve pair --name {} --runner makes one for this",
                home.name
            ),
        ));
    };
    let runner = RunnerCredentials {
        version: RunnerCredentials::VERSION,
        home_id: home.home_id.clone(),
        board_generation: home.board_generation,
        device_id: home.device_id,
        token,
    };
    write_runner(state_dir, &runner).map_err(HomeError::store)?;
    Ok(home)
}

/// Go in as `claim` by the first way where someone is there. Whoever is there and says no is not
/// asked again on another way: each time costs a pairing code one of its tries.
fn by_first(
    ways: &mut dyn Iterator<Item = (Route, Result<Opened, HomeError>)>,
    mut failed: Option<HomeError>,
    claim: Claim,
    secret: &Secret,
) -> Result<(Streams, Home, Welcome), HomeError> {
    for (route, opened) in ways {
        let entered =
            opened.and_then(|opened| enter_as(&route, claim.clone(), secret.clone(), opened));
        let error = match entered {
            Ok(entered) => return Ok(entered),
            Err(error) => error,
        };
        let is_away = matches!(&error, HomeError::Refused { code, .. } if *code == UNREACHABLE);
        if claim == Claim::Pairing && !is_away {
            return Err(error);
        }
        if failed
            .as_ref()
            .is_none_or(|known| says(&error) > says(known))
        {
            failed = Some(error);
        }
    }
    Err(failed.unwrap_or_else(no_way))
}

/// Go by the signature of `key` from now on, or no longer. False when that was so already.
pub fn trust(state_dir: &Path, key: OwnerPublicKey, remove: bool) -> Result<bool, HomeError> {
    let changed = Trust::change(state_dir, |trust| {
        let known = trust.keys.contains(&key);
        match remove {
            true => trust.keys.retain(|known| *known != key),
            false if !known => trust.keys.push(key),
            false => {}
        }
        known == remove
    });
    changed.map_err(HomeError::store)
}

/// A project of the board, and where it is on this machine.
pub struct Placed {
    pub project: String,
    pub path: PathBuf,
    /// Nothing runs there before `config.toml` allows it.
    pub is_allowed: bool,
}

/// Say that `project` of the board is in `path`. The name is looked up on the board, and what the
/// board calls the project is what is kept and shown.
pub fn place(state_dir: &Path, project: &str, path: Option<&Path>) -> Result<Placed, HomeError> {
    let home = home(state_dir)?;
    let session = HomeSession::open(&home, state_dir.to_path_buf());
    let session = session
        .map_err(|failure| HomeError::refused("home-unreachable", failure.message().to_string()))?;
    let project = project_of(&session.state(), project)?;
    let directory = match path {
        Some(path) => path.to_path_buf(),
        None => std::env::current_dir().map_err(HomeError::store)?,
    };
    let Some(path) = repository_root(&directory) else {
        return Err(HomeError::refused(
            "needs-git-project",
            format!("{} is in no git repository", directory.display()),
        ));
    };
    let change = |trust: &mut Trust| trust.projects.insert(project.clone(), path.clone());
    Trust::change(state_dir, change).map_err(HomeError::store)?;
    let settings = ConfigDocument::read(state_dir).serve_settings();
    let settings = settings.map_err(HomeError::store)?;
    Ok(Placed {
        is_allowed: is_under(&path, &settings.allowed_roots),
        project,
        path,
    })
}

/// What the board calls the project that `named` is a name of.
fn project_of(board: &DomainState, named: &str) -> Result<String, HomeError> {
    let is_known = |key: &String| {
        let scope = TaskScope::Project { path: key.clone() };
        board.projects().contains_key(key) || board.tasks().iter().any(|task| task.scope == scope)
    };
    crate::scope::resolve_permissive_project_path(named, board, None)
        .ok()
        .filter(is_known)
        .ok_or_else(|| {
            HomeError::refused(
                "unknown-project",
                format!("no one project on the board is called {named}"),
            )
        })
}

/// Forget where `project` is. It is named as `tsk runner status` shows it.
pub fn forget(state_dir: &Path, project: &str) -> Result<(), HomeError> {
    let forgotten = Trust::change(state_dir, |trust| trust.projects.remove(project).is_some());
    match forgotten.map_err(HomeError::store)? {
        true => Ok(()),
        false => Err(HomeError::refused(
            "unknown-project",
            format!("this machine has no place for {project}; tsk runner status shows what it has"),
        )),
    }
}

/// All that this machine goes by as a runner.
pub struct Standing {
    pub home: Option<HomeCredentials>,
    pub enrolled: bool,
    pub enabled: bool,
    pub confirm: bool,
    pub trust: Trust,
    pub allowed_roots: Vec<PathBuf>,
}

pub fn status(state_dir: &Path) -> Result<Standing, HomeError> {
    let home = joined(state_dir)?;
    let runner = read_runner(state_dir).map_err(HomeError::store)?;
    let config = ConfigDocument::read(state_dir);
    let settings = config.runner_settings().map_err(HomeError::store)?;
    let serve = config.serve_settings().map_err(HomeError::store)?;
    let is_of_this =
        |home: &HomeCredentials| runner.as_ref().is_some_and(|runner| runner.is_of(home));
    Ok(Standing {
        enrolled: home.as_ref().is_some_and(is_of_this),
        home,
        enabled: settings.enabled,
        confirm: settings.confirm,
        trust: Trust::read(state_dir).map_err(HomeError::store)?,
        allowed_roots: serve.allowed_roots,
    })
}

/// Run agents for the board until stopped. `ask` puts a question to whoever sits here.
pub fn start(
    state_dir: &Path,
    host: Option<AgentHost>,
    at_a_terminal: bool,
) -> Result<(), HomeError> {
    let config = ConfigDocument::read(state_dir);
    let settings = config.runner_settings().map_err(HomeError::store)?;
    credentials(state_dir, &home(state_dir)?)?;
    if !settings.enabled {
        return Err(HomeError::refused(
            "runner-off",
            "this machine runs no agents for a board before [runner] enabled = true is in config.toml",
        ));
    }
    if settings.confirm && !at_a_terminal {
        return Err(HomeError::refused(
            "needs-terminal",
            "a runner asks before each launch, and nobody can answer here; run it in a terminal, or set [runner] confirm = false in config.toml",
        ));
    }
    let person = Arc::new(Person::new(at_a_terminal));
    let ran = while_running(state_dir, || {
        if let Err(error) = stop::listen() {
            say_wrong(&format!("could not listen for signals: {error}"));
        }
        run(state_dir, &hosts(host), &person)
    });
    ran.map_err(|error| match error.kind() {
        std::io::ErrorKind::WouldBlock => {
            HomeError::refused("busy", "another tsk runner is running on this machine")
        }
        _ => HomeError::store(error),
    })?
}

/// What this machine is a runner by, as the device that `home` says it is. One that it was before it
/// joined another board is none any more.
fn credentials(state_dir: &Path, home: &HomeCredentials) -> Result<RunnerCredentials, HomeError> {
    let runner = read_runner(state_dir).map_err(HomeError::store)?;
    runner.filter(|runner| runner.is_of(home)).ok_or_else(|| {
        HomeError::refused(
            "not-enrolled",
            "this machine runs no agents for the board yet; tsk runner enroll takes the code that tsk serve pair --runner shows on Home",
        )
    })
}

/// The terminal hosts to launch in: the one that was named, else the one this runs in, else each
/// that is installed.
fn hosts(asked: Option<AgentHost>) -> Vec<AgentHost> {
    if let Some(host) = asked.or(HostKind::detect().agent_host()) {
        return vec![host];
    }
    let on_path = |name: &str| {
        let name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
        let path = std::env::var_os("PATH").unwrap_or_default();
        let found = std::env::split_paths(&path).any(|dir| dir.join(&name).is_file());
        found
    };
    let all = [(AgentHost::Herdr, "herdr"), (AgentHost::Rex, "rex")];
    all.into_iter()
        .filter(|(_, name)| on_path(name))
        .map(|(host, _)| host)
        .collect()
}

fn say(line: &str) {
    println!("{}", terminal_text(line));
}

fn say_wrong(line: &str) {
    eprintln!("tsk runner: {}", terminal_text(line));
}

/// Keep a link to Home up. It is this machine that connects: Home has no way here.
fn run(state_dir: &Path, hosts: &[AgentHost], person: &Arc<Person>) -> Result<(), HomeError> {
    let links = RunnerLinks::default();
    let mut wait = AGAIN;
    let mut told = None;
    while !stop::asked() {
        let began = Instant::now();
        let ended = run_once(state_dir, hosts, person, &links);
        links.ended();
        let Err(error) = ended else {
            // It was there, so it may be back at once.
            (wait, told) = (AGAIN, None);
            pause(wait);
            continue;
        };
        if matches!(&error, HomeError::Refused { code, .. } if FINAL.contains(code)) {
            return Err(error);
        }
        // Once for each reason, however long that lasts.
        if told.as_deref() != Some(error.message()) {
            say_wrong(&format!("{}; trying again", error.message()));
            told = Some(error.message().to_string());
        }
        pause(wait.saturating_sub(began.elapsed()).max(AGAIN));
        wait = (wait * 2).min(AGAIN_AT_MOST);
    }
    Ok(())
}

fn pause(time: Duration) {
    let until = Instant::now() + time;
    while !stop::asked() && Instant::now() < until {
        thread::sleep(LOOK_EVERY.min(until.saturating_duration_since(Instant::now())));
    }
}

struct Served(ExecServer<SystemDispatchHost>);

impl Handler for Served {
    fn request(&self, home: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
        let answer = self.0.request(home, method, params);
        answer.unwrap_or_else(|| Err(RpcError::unknown_method(method)))
    }

    fn notification(&self, home: &Peer, method: &str, params: Value) {
        let _ = self.0.request(home, method, params);
    }
}

/// Connect, and work for Home until that ends.
fn run_once(
    state_dir: &Path,
    hosts: &[AgentHost],
    person: &Arc<Person>,
    links: &RunnerLinks,
) -> Result<(), HomeError> {
    // Read each time: this machine may have been paired anew meanwhile.
    let home = home(state_dir)?;
    let runner = credentials(state_dir, &home)?;
    let claim = Claim::Runner {
        id: runner.device_id,
        home: Home {
            id: runner.home_id.clone(),
            generation: runner.board_generation,
        },
    };
    let entered = first_way(&home, |ways, unusable| {
        by_first(ways, unusable, claim, &runner.token)
    });
    let (streams, there, device) = entered?;
    let link = device.link.ok_or_else(|| {
        HomeError::refused(
            "protocol-mismatch",
            "that Home gave this connection no number",
        )
    })?;
    let server = Served(server(state_dir, hosts, (link, links), person));
    let hello = Hello::new(home.machine(), &METHODS);
    let link = connect(streams, &hello, Some(&there.id), server, HELLO_TIMEOUT);
    let link = link.map_err(|error| not_connected(&error))?;
    let _ = link.keep_alive_every(HEARTBEAT);
    say(&format!("connected to {} as {}", there.id, device.name));
    let ended = loop {
        if let Some(why) = link.ended_within(LOOK_EVERY) {
            // At once: a question that is open is about this connection.
            links.ended();
            break why;
        }
        if stop::asked() {
            links.ended();
            link.peer().close();
            return Ok(());
        }
    };
    say(&format!("disconnected: {ended}"));
    Ok(())
}

fn server(
    state_dir: &Path,
    hosts: &[AgentHost],
    (link, links): (u64, &RunnerLinks),
    person: &Arc<Person>,
) -> ExecServer<SystemDispatchHost> {
    let machine = ServedMachine {
        state_dir: state_dir.to_path_buf(),
        hosts: hosts.to_vec(),
        link,
        links: links.clone(),
        confirm: confirm(person),
    };
    let state_dir = state_dir.to_path_buf();
    ExecServer::new(
        machine,
        move |kind| SystemDispatchHost::detected(&state_dir).on(kind).serving(),
        |naming| drop(spawn_agent_naming(HostKind::Herdr, naming.clone())),
    )
}

/// Whoever sits at this terminal, when it is one.
struct Person {
    lines: Option<Mutex<Receiver<String>>>,
    /// Where they read what they are asked.
    shown: Mutex<Box<dyn Write + Send>>,
}

impl Person {
    fn new(at_a_terminal: bool) -> Self {
        let lines = at_a_terminal.then(|| {
            let (typed, lines) = channel();
            // It ends with the process: a read from a terminal cannot be broken off.
            let _ = thread::Builder::new()
                .name("tsk-runner-typed".into())
                .spawn(move || {
                    for line in std::io::stdin().lock().lines() {
                        let Ok(line) = line else { return };
                        if typed.send(line).is_err() {
                            return;
                        }
                    }
                });
            Mutex::new(lines)
        });
        Self {
            lines,
            shown: Mutex::new(Box::new(std::io::stderr())),
        }
    }

    fn show(&self, text: &str) {
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = shown
            .write_all(text.as_bytes())
            .and_then(|()| shown.flush());
    }

    /// Ask, and wait for an answer until `until`, or until nobody on Home waits for it (`live`). Only
    /// a yes to this very question is one.
    fn agrees(
        &self,
        question: &str,
        until: Instant,
        live: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        let Some(lines) = &self.lines else {
            return Err("nobody sits at the machine to say yes; it asks before each launch".into());
        };
        let lines = lines.lock().unwrap_or_else(PoisonError::into_inner);
        // Typed before the question was there.
        while lines.try_recv().is_ok() {}
        self.show(&format!("\n{question}\n[y/N] "));
        while Instant::now() < until && !stop::asked() {
            if !live() {
                self.show("\nthe connection ended; nothing is done\n");
                return Err("the connection ended before anybody answered".into());
            }
            match lines.recv_timeout(LOOK_EVERY) {
                Ok(line) if ["y", "yes"].contains(&line.trim().to_lowercase().as_str()) => {
                    return Ok(())
                }
                Ok(_) => return Err("whoever sits at the machine said no".into()),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        self.show("\nno answer\n");
        Err("nobody at the machine answered in time".into())
    }
}

fn confirm(person: &Arc<Person>) -> Confirm {
    let person = Arc::clone(person);
    Box::new(move |manifest, run, until, live| person.agrees(&question(manifest, run), until, live))
}

/// All that is approved, and the dispatch that it is done to as this machine has it on record. What
/// the approval calls that is Home's word.
fn question(manifest: &LaunchManifest, run: Option<&Run>) -> String {
    let mut text = what_is_approved(manifest);
    if let Some(run) = run {
        let (number, agent, record) = (run.number, &run.profile_name, &run.record);
        for line in [
            format!("Here that is T{number}, launched with @{agent}"),
            format!("Branch: {}", record.branch),
            format!("Worktree: {}", record.worktree),
        ] {
            text.push('\n');
            text.push_str(&terminal_text(&line));
        }
    }
    text
}

/// All that is approved, as it is, so that whoever says yes has read it.
pub(super) fn what_is_approved(manifest: &LaunchManifest) -> String {
    let (number, agent) = (manifest.number, &manifest.profile_name);
    let mut lines = vec![match &manifest.action {
        ApprovedAction::Launch { base, .. } => {
            let from = base.as_deref().unwrap_or("the default branch");
            format!("Launch @{agent} for T{number}, from {from}?")
        }
        ApprovedAction::Relaunch { .. } => format!("Launch @{agent} for T{number} again?"),
        ApprovedAction::Deliver { text, .. } => {
            format!("Send @{agent} of T{number} this message?\n{text}")
        }
        ApprovedAction::Clean { .. } => format!("Remove the worktree of T{number}?"),
        ApprovedAction::MergePr { pr, head, way, .. } => {
            let how = match way {
                MergeWay::Merge => "with a merge commit",
                MergeWay::Squash => "squashed into one commit",
                MergeWay::Rebase => "rebased",
            };
            format!("Merge pull request #{pr} of T{number} at {head}, {how}?")
        }
    }];
    lines.push(format!("Project: {}", manifest.project_id));
    if manifest.action.brief().is_none() && !agent.is_empty() {
        lines.push(format!("Agent: @{agent}"));
    }
    if let ApprovedAction::Launch { base_commit, .. } = &manifest.action {
        let at = base_commit.as_deref();
        lines.push(format!(
            "Commit: {}",
            at.unwrap_or("whatever that is at by then")
        ));
    }
    if let Some(brief) = manifest.action.brief() {
        // Word for word what the agent reads.
        lines.push(format!("\n{}\n", approved_brief(number, brief)));
    }
    let text = lines.join("\n");
    // Line by line: only the breaks between them are the text's own.
    let shown: Vec<_> = text.lines().map(terminal_text).collect();
    shown.join("\n")
}

/// The state directory that `asked` names.
pub fn state_dir(asked: Option<PathBuf>) -> PathBuf {
    common::state_dir_or_default(asked)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::Sender;

    use serde_json::json;
    use uuid::Uuid;

    use super::*;
    use crate::domain::{Brief, MergeWay, MANIFEST_VERSION};

    fn args(line: &str) -> Vec<String> {
        let words = ["tsk", "runner"].into_iter().chain(line.split_whitespace());
        words.map(str::to_string).collect()
    }

    #[test]
    fn each_action_takes_what_is_its_own() {
        let action = |line: &str| parse(&args(line)).expect(line).action.expect(line);
        assert_eq!(action("enroll"), RunnerAction::Enroll);
        assert_eq!(action("status --json --compact"), RunnerAction::Status);
        let host = Some(AgentHost::Rex);
        assert_eq!(action("start --host rex"), RunnerAction::Start { host });
        let hex = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
        let key = OwnerPublicKey::parse(hex).expect("key");
        let remove = true;
        assert_eq!(
            action(&format!("trust {hex} --remove")),
            RunnerAction::Trust { key, remove }
        );
        assert_eq!(
            action("project app /src/app"),
            RunnerAction::Project {
                project: "app".into(),
                path: Some("/src/app".into()),
                remove: false,
            }
        );
        for wrong in [
            "",
            "stop",
            "enroll ABCD",
            "trust",
            "trust abcd",
            "project",
            "project a b c",
            "project a b --remove",
            "status --remove",
            "status --host rex",
            "status --compact",
            "start --json",
            "start --host tmux",
            "start --host rex --host rex",
        ] {
            assert!(parse(&args(wrong)).is_err(), "{wrong}");
        }
        let code = parse(&args("enroll SECRET-CODE")).expect_err("a code");
        assert!(!code.contains("SECRET"), "{code}");
    }

    fn manifest(action: ApprovedAction) -> LaunchManifest {
        LaunchManifest {
            version: MANIFEST_VERSION,
            approval_id: Uuid::nil(),
            operation_id: Uuid::nil(),
            board_generation: Uuid::nil(),
            task_id: Uuid::nil(),
            number: 12,
            execution_generation: 0,
            runner_device_id: Uuid::nil(),
            project_id: "/w/app".into(),
            profile_name: "claude".into(),
            action,
        }
    }

    /// What it says must be what is done, whatever is written in the task.
    #[test]
    fn whoever_is_asked_reads_all_of_what_was_approved() {
        let brief = Brief {
            title: "Greet\u{1b}[2J".into(),
            notes: Some("Say hello.\nThen wave.".into()),
            steps: Vec::new(),
            artifacts: Vec::new(),
            after: Vec::new(),
        };
        let launch = question(
            &manifest(ApprovedAction::Launch {
                base: None,
                base_commit: None,
                brief,
            }),
            None,
        );
        for part in ["@claude", "T12", "/w/app", "Say hello.\nThen wave."] {
            assert!(launch.contains(part), "{part}: {launch}");
        }
        assert!(!launch.contains('\u{1b}'), "{launch:?}");
        let dispatch = Uuid::nil();
        let head = "c".repeat(40);
        let merge = question(
            &manifest(ApprovedAction::MergePr {
                dispatch,
                pr: 42,
                head: head.clone(),
                way: MergeWay::Merge,
            }),
            None,
        );
        assert!(merge.contains("#42") && merge.contains(&head), "{merge}");
        let text = "Go on".to_string();
        let deliver = question(&manifest(ApprovedAction::Deliver { dispatch, text }), None);
        assert!(deliver.contains("Go on"), "{deliver}");

        // The dispatch as it is here, whatever the approval calls it.
        let record = json!({
            "argv": [], "worktree": "/src/app-t3", "branch": "tsk/t3-greet", "session": "w1",
            "at": [1, 0], "host": "herdr", "cleaned": false,
        });
        let run = Run {
            operation_id: dispatch,
            task_id: Uuid::nil(),
            number: 3,
            title: "Greet".into(),
            project_id: "/w/app".into(),
            project: "/src/app".into(),
            profile_name: "pi".into(),
            record: serde_json::from_value(record).expect("record"),
            launched: true,
            acknowledged: true,
        };
        let clean = question(&manifest(ApprovedAction::Clean { dispatch }), Some(&run));
        for part in ["T12", "@claude", "T3", "@pi", "/src/app-t3", "tsk/t3-greet"] {
            assert!(clean.contains(part), "{part}: {clean}");
        }
    }

    /// The very words, and all of them: what an artifact is called and what is done before too.
    #[test]
    fn whoever_is_asked_reads_the_brief_that_the_agent_gets() {
        let mut state = DomainState::new();
        let scope = TaskScope::Project {
            path: "/w/app".into(),
        };
        let origin = crate::domain::ProvenanceOrigin::Manual;
        let id = state.create("Greet", Some("Say hello.".into()), scope, origin, None);
        let id = id.expect("task");
        state.assign_numbers_for_persistence();
        state.add_step(id, "Look up the name").expect("step");
        let mut brief = Brief::of(state.get(id).expect("task"));
        brief.after = vec![7];
        let artifact = json!({
            "target": "https://example.com/plan", "label": "The plan", "by": "you", "at": [1, 0],
        });
        brief.artifacts = vec![serde_json::from_value(artifact).expect("artifact")];
        for action in [
            ApprovedAction::Launch {
                base: Some("main".into()),
                base_commit: Some("ab".repeat(20)),
                brief: brief.clone(),
            },
            ApprovedAction::Relaunch {
                dispatch: Uuid::nil(),
                brief: brief.clone(),
            },
        ] {
            let asked = question(&manifest(action), None);
            let words = approved_brief(12, &brief);
            assert!(asked.contains(words.trim()), "{asked}");
            for part in [
                "Greet",
                "Say hello.",
                "Look up the name",
                "The plan",
                "https://example.com/plan",
                "T7",
            ] {
                assert!(asked.contains(part), "{part}: {asked}");
            }
        }
        for (way, says) in [
            (MergeWay::Merge, "with a merge commit"),
            (MergeWay::Squash, "squashed into one commit"),
            (MergeWay::Rebase, "rebased"),
        ] {
            let merge = question(
                &manifest(ApprovedAction::MergePr {
                    dispatch: Uuid::nil(),
                    pr: 42,
                    head: "c".repeat(40),
                    way,
                }),
                None,
            );
            assert!(merge.contains(says), "{merge}");
        }
    }

    /// Where a question is shown, told as it is.
    struct Screen(Sender<String>);

    impl Write for Screen {
        fn write(&mut self, text: &[u8]) -> std::io::Result<usize> {
            let shown = String::from_utf8_lossy(text).into_owned();
            let _ = self.0.send(shown);
            Ok(text.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    const WAIT: Duration = Duration::from_secs(20);

    fn at_a_terminal() -> (Person, Sender<String>, Receiver<String>) {
        let ((typed, lines), (screen, shown)) = (channel(), channel());
        let person = Person {
            lines: Some(Mutex::new(lines)),
            shown: Mutex::new(Box::new(Screen(screen))),
        };
        (person, typed, shown)
    }

    #[test]
    fn only_a_yes_after_the_question_is_one() {
        let (person, typed, shown) = at_a_terminal();
        let until = || Instant::now() + WAIT;
        for (answer, agrees) in [("y", true), ("YES ", true), ("", false), ("yep", false)] {
            // Typed too early: this one is about nothing.
            let early = if agrees { "n" } else { "y" };
            typed.send(early.into()).expect("typed");
            thread::scope(|scope| {
                let asked = scope.spawn(|| person.agrees("Really?", until(), &|| true));
                let question = shown.recv_timeout(WAIT).expect("the question");
                assert!(question.contains("Really?"), "{question}");
                typed.send(answer.into()).expect("typed");
                let agreed = asked.join().expect("asked");
                assert_eq!(agreed.is_ok(), agrees, "{answer}: {agreed:?}");
            });
        }
        let nobody = Person {
            lines: None,
            shown: Mutex::new(Box::new(std::io::sink())),
        };
        assert!(nobody.agrees("?", until(), &|| true).is_err());
        let past = Instant::now();
        assert!(person.agrees("?", past, &|| true).is_err(), "too late");
    }

    /// Home waits no longer, so an answer would be to nobody. One that comes after that is no answer to
    /// the next question either.
    #[test]
    fn a_question_ends_with_the_connection() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (person, typed, shown) = at_a_terminal();
        let is_there = AtomicBool::new(true);
        let live = || is_there.load(Ordering::SeqCst);
        thread::scope(|scope| {
            let asked = scope.spawn(|| person.agrees("Launch?", Instant::now() + WAIT, &live));
            shown.recv_timeout(WAIT).expect("the question");
            is_there.store(false, Ordering::SeqCst);
            let why = asked.join().expect("asked").expect_err("nobody waits");
            assert!(why.contains("connection ended"), "{why}");
        });
        let told = shown.recv_timeout(WAIT).expect("told");
        assert!(told.contains("nothing is done"), "{told}");
        typed.send("y".into()).expect("late");
        thread::scope(|scope| {
            let next = || person.agrees("Another?", Instant::now() + WAIT, &|| true);
            let asked = scope.spawn(next);
            shown.recv_timeout(WAIT).expect("the question");
            typed.send("n".into()).expect("typed");
            assert!(
                asked.join().expect("asked").is_err(),
                "the late yes is none"
            );
        });
    }

    /// It went over to another Home, and what it was a runner by is still there.
    #[test]
    fn a_machine_that_joined_another_board_is_no_runner_of_the_first() {
        let dir = std::env::temp_dir().join(format!("tsk-rejoined-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("directory");
        let home = HomeCredentials {
            version: HomeCredentials::VERSION,
            home_id: crate::domain::EnvId::parse("home-1").expect("id"),
            board_generation: Uuid::from_u128(1),
            device_id: Uuid::from_u128(2),
            name: "laptop".into(),
            urls: Vec::new(),
            ssh: None,
            token: Secret::new([8; 32]),
        };
        let runner = RunnerCredentials {
            version: RunnerCredentials::VERSION,
            home_id: home.home_id.clone(),
            board_generation: home.board_generation,
            device_id: home.device_id,
            token: Secret::new([7; 32]),
        };
        write_runner(&dir, &runner).expect("credential");
        let is_runner = |home: &HomeCredentials| credentials(&dir, home).is_ok();
        assert!(is_runner(&home));
        let changes: [fn(&mut HomeCredentials); 3] = [
            |home| home.home_id = crate::domain::EnvId::parse("home-2").expect("id"),
            |home| home.board_generation = Uuid::from_u128(9),
            |home| home.device_id = Uuid::from_u128(9),
        ];
        for change in changes {
            let mut other = home.clone();
            change(&mut other);
            assert!(!is_runner(&other), "{other:?}");
        }
        std::fs::remove_dir_all(&dir).expect("remove");
    }
}
