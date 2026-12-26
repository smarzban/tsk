//! `tsk` on a linked machine: send the command to the board, and work on this machine's copy
//! while the board is out of reach. Nothing here ever opens a store of this machine's own.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Value};
use uuid::Uuid;

use super::gate::{self, refuse, Refusal, Verdict, Write};
use super::{local, not_taken, relayed_actor, RelayAnswer, RelayCall, RELAY};
use crate::cli::context::InvocationContext;
use crate::cli::env::remote::PING;
use crate::cli::env::remote_board::{BOARD_CHANGED, BOARD_LOAD, BOARD_SAVE, UNANSWERED};
use crate::cli::env::{self, own_id, EnvAction};
use crate::cli::{args, common, run_in, verb_help_requested, CliOutput};
use crate::dispatch::exec::ENDPOINT_ENV;
use crate::domain::{actor_from_env, DomainState, EnvId, TaskScope};
use crate::environments::PRIMARY_FILE;
use crate::spool::{self, QueuedChange, RelayedCommand, Seen, SeenReview, Spool};
use crate::store::parse_document;
use crate::text::terminal_text;
use crate::transport::{connect, CallError, Connection, Handler, Hello, Peer, RefuseAll, RpcError};

/// How long the server on this machine has to answer first.
const OPEN_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the board has to answer. The server gives up a little before its caller does.
const RELAY_TIMEOUT: Duration = Duration::from_secs(20);
const CALL_TIMEOUT: Duration = Duration::from_secs(25);
/// For a whole board. Whoever shows it gives up when it suits them.
const BOARD_TIMEOUT: Duration = Duration::from_secs(60);
/// A board that has said nothing for this long is asleep, whatever its connection looks like: it
/// checks the link more often than that.
const QUIET: Duration = Duration::from_secs(45);
/// How many callers may be connected here at once without having shown who they are. On a
/// loopback port that may be any user of this machine, and each has a thread.
const STRANGERS_MAX: usize = 64;

/// When the board was last heard on a connection.
#[derive(Clone)]
pub(in crate::cli::env) struct Heard(Arc<Mutex<Instant>>);

impl Heard {
    pub(in crate::cli::env) fn now() -> Self {
        Self(Arc::new(Mutex::new(Instant::now())))
    }

    pub(in crate::cli::env) fn again(&self) {
        *self.0.lock().unwrap_or_else(|held| held.into_inner()) = Instant::now();
    }

    /// Whether it had said nothing for too long at `now`.
    fn quiet(&self, now: Instant) -> bool {
        let last = *self.0.lock().unwrap_or_else(|held| held.into_inner());
        now.saturating_duration_since(last) > QUIET
    }
}

/// The boards open on this machine, which hear when the board they show changed.
#[derive(Clone, Default)]
pub(in crate::cli::env) struct Watchers(Arc<Mutex<Vec<Peer>>>);

impl Watchers {
    pub(in crate::cli::env) fn add(&self, peer: &Peer) {
        let mut peers = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !peers.iter().any(|known| known.is(peer)) {
            peers.push(peer.clone());
        }
    }

    /// Pass the news on, and forget those who are gone.
    pub(in crate::cli::env) fn tell(&self) {
        let mut peers = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        peers.retain(|peer| peer.notify(BOARD_CHANGED, Value::Null).is_ok());
    }
}

/// Passes what processes on this machine ask on to the board. It decides nothing: the board does.
#[derive(Clone)]
struct LocalSide {
    board: Peer,
    heard: Heard,
    watchers: Watchers,
}

impl Handler for LocalSide {
    fn request(&self, asking: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
        if method == BOARD_LOAD {
            // Before it is asked for: a change right after the answer must reach it.
            self.watchers.add(asking);
        }
        self.answer(Instant::now(), method, params)
    }
}

impl LocalSide {
    /// Answer what is asked at `now`.
    fn answer(&self, now: Instant, method: &str, params: Value) -> Result<Value, RpcError> {
        let away = |reason: String| RpcError::new("primary-unreachable", reason);
        if self.heard.quiet(now) {
            return Err(away("it has gone quiet".into()));
        }
        match method {
            PING => Ok(Value::Null),
            RELAY => match self.board.call(RELAY, params, RELAY_TIMEOUT) {
                Ok(answer) => {
                    self.heard.again();
                    Ok(answer)
                }
                Err(CallError::Refused(error)) => Err(error),
                Err(error) => Err(away(error.to_string())),
            },
            BOARD_LOAD | BOARD_SAVE => match self.board.call(method, params, BOARD_TIMEOUT) {
                Ok(answer) => {
                    self.heard.again();
                    Ok(answer)
                }
                Err(CallError::Refused(error)) => Err(error),
                Err(error @ (CallError::TimedOut | CallError::Closed(_))) => {
                    Err(RpcError::new(UNANSWERED, error.to_string()))
                }
                Err(error) => Err(away(error.to_string())),
            },
            _ => Err(RpcError::unknown_method(method)),
        }
    }
}

/// Open this machine's endpoint for as long as the result lives, passing commands on to `board`.
pub(in crate::cli::env) fn listen(
    state_dir: &Path,
    hello: &Hello,
    board: Peer,
    heard: Heard,
    watchers: Watchers,
) -> std::io::Result<Relaying> {
    let listener = Arc::new(local::Listener::bind(state_dir)?);
    let side = LocalSide {
        board,
        heard,
        watchers,
    };
    let (accepting, hello) = (Arc::downgrade(&listener), hello.clone());
    std::thread::Builder::new()
        .name("tsk-relay".into())
        .spawn(move || {
            // One more for each caller who has not said hello.
            let strangers = Arc::new(());
            // Ends with the process at the latest: accepting has no other end.
            while let Some(listener) = accepting.upgrade() {
                let Ok(caller) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                };
                if Arc::strong_count(&strangers) > STRANGERS_MAX {
                    continue;
                }
                let stranger = Arc::clone(&strangers);
                let (side, hello) = (side.clone(), hello.clone());
                let _ = std::thread::Builder::new().spawn(move || {
                    let Ok(streams) = caller.open() else { return };
                    let own = hello.machine_id.clone();
                    let open = connect(streams, &hello, Some(&own), side, OPEN_TIMEOUT);
                    drop(stranger);
                    if let Ok(open) = open {
                        open.wait();
                    }
                });
            }
        })?;
    Ok(Relaying(listener))
}

/// Keeps the endpoint. The accepting thread may hold the listener too, blocked for good, so the
/// end of this one takes the endpoint away itself.
pub(in crate::cli::env) struct Relaying(Arc<local::Listener>);

impl Drop for Relaying {
    fn drop(&mut self) {
        self.0.withdraw();
    }
}

/// The board this machine's commands go to.
pub struct Endpoint {
    path: PathBuf,
    /// Holds the marker, the copy and the outbox.
    state_dir: PathBuf,
}

impl Endpoint {
    pub(crate) fn state_dir(&self) -> &Path {
        &self.state_dir
    }
}

/// Where `args` must go instead of a store on this machine: every command about tasks, once
/// `TSK_ENDPOINT` is set or the state directory is marked as another board's.
pub(crate) fn endpoint(args: &[String]) -> Option<Endpoint> {
    let verb = args.get(1)?.as_str();
    let about_tasks = matches!(
        verb,
        "add"
            | "steps"
            | "checks"
            | "artifacts"
            | "list"
            | "watch"
            | "status"
            | "reply"
            | "dispatch"
            | "clean"
            | "edit"
            | "trash"
            | "backup"
            | "restore"
            | "archive"
            | "unarchive"
            | "project"
    );
    // The board's own way in never goes back out, and a usage error is this process's to print.
    let about_links = verb == "env"
        && env::parse(args).is_ok_and(|parsed| {
            parsed
                .action
                .is_some_and(|action| action != EnvAction::Serve)
        });
    if !(about_tasks || about_links) || verb_help_requested(args) {
        return None;
    }
    configured(args)
}

pub(in crate::cli::env) fn configured(args: &[String]) -> Option<Endpoint> {
    if let Some(path) = std::env::var_os(ENDPOINT_ENV).filter(|path| !path.is_empty()) {
        let path = PathBuf::from(path);
        let state_dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        return Some(Endpoint { path, state_dir });
    }
    // One that cannot be read still says that the tasks are elsewhere.
    let marked =
        |state_dir: &PathBuf| std::fs::symlink_metadata(state_dir.join(PRIMARY_FILE)).is_ok();
    // This machine's own directory comes first: `--state-dir` is no way around its marker, and
    // the gate refuses it.
    let state_dir = [
        crate::store::default_state_dir(),
        args::scan_state_dir(args),
    ]
    .into_iter()
    .find(marked)?;
    Some(Endpoint {
        path: state_dir.join(local::ENDPOINT_FILE),
        state_dir,
    })
}

/// Connect to the server `endpoint` leads to, as a program of this machine. `handler` answers
/// what comes back over it.
pub(in crate::cli::env) fn dial_endpoint(
    endpoint: &Endpoint,
    handler: impl Handler,
) -> Result<Connection, String> {
    let own = own_id(&endpoint.state_dir).map_err(|error| error.message().to_string())?;
    let streams = local::connect(&endpoint.path).map_err(|_| "no link to it is open")?;
    let hello = Hello::new(own.clone(), &[]);
    connect(streams, &hello, Some(&own), handler, OPEN_TIMEOUT).map_err(|error| error.to_string())
}

/// This machine's copy of the board, with the changes that wait here. `None` without one.
pub(in crate::cli::env) fn copy_with_waiting(
    endpoint: &Endpoint,
) -> Result<Option<DomainState>, String> {
    let spool = spool::read_spool(&endpoint.state_dir).map_err(|error| error.to_string())?;
    let Some(spool) = spool else {
        return Ok(None);
    };
    let overlay = Overlay::of(endpoint, &spool, None)?;
    Ok(overlay.map(|overlay| overlay.state))
}

/// The board did not take or answer the command, and why.
struct Away(String);

/// An open way to the board.
struct Line(Connection);

impl Line {
    fn open(endpoint: &Endpoint) -> Result<Self, Away> {
        let line = Self(dial_endpoint(endpoint, RefuseAll).map_err(Away)?);
        // The server may outlive its link to the board.
        line.ask(PING, Value::Null, OPEN_TIMEOUT)?;
        Ok(line)
    }

    fn send(&self, call: &RelayCall) -> Result<RelayAnswer, Away> {
        let answer = self.ask(RELAY, json!(call), CALL_TIMEOUT)?;
        serde_json::from_value(answer).map_err(|error| Away(error.to_string()))
    }

    fn ask(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, Away> {
        let answer = self.0.call(method, params, timeout);
        answer.map_err(|error| Away(error.to_string()))
    }
}

/// Run `args` against the board `endpoint` leads to.
pub(crate) fn run(args: Vec<String>, endpoint: &Endpoint, width: Option<usize>) -> CliOutput {
    let verb = args[1].clone();
    let command = RelayedCommand {
        args,
        actor: actor_from_env(),
        roots: repository(),
        seen: None,
    };
    let verdict = gate::check(&command.args);
    let spool = match spool::read_spool(&endpoint.state_dir) {
        Ok(spool) => spool,
        Err(error) => return failed(&verb, &error),
    };
    let Some(spool) = spool else {
        let away = Away("this machine is not linked to it".into());
        return match verdict {
            Verdict::Refused(refusal) => refused_away(&refusal, "the board", &away),
            _ => unreachable(&verb, "the board", &away),
        };
    };
    let send = |command: &RelayedCommand| {
        Line::open(endpoint)?.send(&RelayCall {
            link: spool.primary.link,
            command: command.clone(),
            width,
            seq: None,
            replay: false,
        })
    };
    let board = format!("the board on {}", spool.primary.host);
    match verdict {
        Verdict::Usage => match Overlay::empty(endpoint, &spool) {
            Ok(mut overlay) => overlay.run(&command, width),
            Err(error) => failed(&verb, &error),
        },
        // The board refuses for itself. Only its silence is answered here.
        Verdict::Refused(refusal) => match send(&command) {
            Ok(answer) => answer.output(),
            Err(away) => refused_away(&refusal, &board, &away),
        },
        Verdict::Read => match send(&command) {
            Ok(answer) => answer.output(),
            Err(away) => list_away(endpoint, &spool, &command, width, &board, &away),
        },
        Verdict::Write(write) => {
            let written = spool::with_send_lock(&endpoint.state_dir, || {
                Changing {
                    endpoint,
                    link: spool.primary.link,
                    verb: &verb,
                    write,
                    width,
                    board: &board,
                }
                .run(command)
            });
            written.unwrap_or_else(|error| failed(&verb, &error))
        }
    }
}

/// The repository this process is in, by each path that names it.
fn repository() -> Vec<String> {
    let TaskScope::Project { path } = crate::context::snapshot_from_env().default_scope else {
        return Vec::new();
    };
    let real = Path::new(&path).canonicalize().ok();
    let real = real.and_then(|real| real.to_str().map(str::to_string));
    let mut roots = vec![path];
    roots.extend(real.filter(|real| *real != roots[0]));
    roots
}

fn unreachable(verb: &str, board: &str, away: &Away) -> CliOutput {
    let reason = format!("{board} is out of reach: {}", away.0);
    refuse(verb, "primary-unreachable", &reason)
}

fn refused_away(refusal: &Refusal, board: &str, away: &Away) -> CliOutput {
    if refusal.board_work {
        unreachable(refusal.verb(), board, away)
    } else {
        refusal.output()
    }
}

/// Exit 3, as when a store cannot be read or written.
fn failed(verb: &str, error: &dyn std::fmt::Display) -> CliOutput {
    CliOutput {
        stderr: format!("{}\n", terminal_text(&format!("tsk {verb}: {error}"))),
        code: 3,
        ..crate::cli::presenter::quiet()
    }
}

fn list_away(
    endpoint: &Endpoint,
    spool: &Spool,
    command: &RelayedCommand,
    width: Option<usize>,
    board: &str,
    away: &Away,
) -> CliOutput {
    let (Some(mirror), overlay) = (&spool.mirror, Overlay::of(endpoint, spool, None)) else {
        return unreachable("list", board, away);
    };
    let mut overlay = match overlay {
        Ok(Some(overlay)) => overlay,
        Ok(None) => return unreachable("list", board, away),
        Err(error) => return failed("list", &error),
    };
    let mut output = overlay.run(command, width);
    let waiting = match spool.outbox.undelivered().count() {
        0 => String::new(),
        1 => ", with 1 change waiting to be sent".into(),
        count => format!(", with {count} changes waiting to be sent"),
    };
    let age = mirror
        .at
        .and_then(|at| SystemTime::now().duration_since(at).ok())
        .unwrap_or_default()
        .as_secs();
    let age = match age {
        0..=59 => format!("{age}s"),
        60..=3599 => format!("{}m", age / 60),
        _ => format!("{}h", age / 3600),
    };
    let note =
        format!("tsk list: {board} is out of reach; its tasks here as of {age} ago{waiting}");
    output
        .stderr
        .push_str(&format!("{}\n", terminal_text(&note)));
    output
}

/// One change, while no other process here sends any.
struct Changing<'a> {
    endpoint: &'a Endpoint,
    /// The link when the command was given. Its tasks are those of that link's board.
    link: Uuid,
    verb: &'a str,
    write: Write,
    width: Option<usize>,
    board: &'a str,
}

impl Changing<'_> {
    fn run(self, command: RelayedCommand) -> CliOutput {
        // Read again: another process may have sent, queued or been linked while this one waited.
        let state_dir = &self.endpoint.state_dir;
        let spool = match spool::read_spool(state_dir) {
            Ok(Some(spool)) if spool.primary.link == self.link => spool,
            Ok(_) => return self.link_is_over(),
            Err(error) => return failed(self.verb, &error),
        };
        match Line::open(self.endpoint) {
            Ok(line) => self.through(&line, spool, command),
            Err(away) => self.queue(spool, command, &away),
        }
    }

    /// Keep the change, then send everything that waits, oldest first and this one last. Whoever
    /// made an earlier one was told that it is queued and is gone, so what the board did not
    /// take of those is said here.
    fn through(&self, line: &Line, spool: Spool, command: RelayedCommand) -> CliOutput {
        let mut refused = Vec::new();
        let mut output = self.send_all(line, spool, command, &mut refused);
        for earlier in refused {
            let line = format!("tsk {}: an earlier change was {earlier}", self.verb);
            output
                .stderr
                .push_str(&format!("{}\n", terminal_text(&line)));
        }
        output
    }

    /// When the link ends before the board answers, nobody knows whether a change was applied: it
    /// stays queued under its number, and the board tells.
    fn send_all(
        &self,
        line: &Line,
        spool: Spool,
        mut command: RelayedCommand,
        refused: &mut Vec<String>,
    ) -> CliOutput {
        let state_dir = &self.endpoint.state_dir;
        // Without a copy, or with one this tsk cannot read, the board alone judges the change.
        if let Ok(Some(overlay)) = Overlay::of(self.endpoint, &spool, None) {
            command.seen = overlay.seen(&self.write);
        }
        let change = match spool::enqueue(state_dir, self.link, command) {
            Ok(Some(change)) => change,
            Ok(None) => return self.link_is_over(),
            Err(error) => return failed(self.verb, &error),
        };
        let mut waiting: Vec<QueuedChange> = spool.outbox.undelivered().cloned().collect();
        waiting.push(change.clone());
        for mut next in waiting {
            let own = next.seq == change.seq;
            let sent = line.send(&RelayCall {
                link: next.link,
                command: next.command.clone(),
                width: self.width.filter(|_| own),
                seq: Some(next.seq),
                replay: !own,
            });
            let Ok(answer) = sent else { break };
            if !answer.counted && !own {
                // The board cannot save now, and the later ones must wait for this one.
                break;
            }
            // Not counted, this one is the caller's to try again, as after any failed save. One
            // that was dealt with before may well be applied: the copy will tell.
            let applied = answer.counted && (answer.repeated || answer.code == 0);
            if !own && !applied {
                refused.push(not_taken(&next.command.args, &answer));
            }
            if own && !answer.repeated {
                // Applied as it was given, whatever it found here.
                next.command.seen = None;
            }
            if let Err(error) = spool::delivered(state_dir, &next, applied) {
                return failed(self.verb, &error);
            }
            // Dealt with over another connection meanwhile, its output is gone.
            if own && !answer.repeated {
                return answer.output();
            }
        }
        self.queued_receipt(&change)
    }

    /// Check the change against the copy, and keep it for the board.
    fn queue(&self, spool: Spool, mut command: RelayedCommand, away: &Away) -> CliOutput {
        let mut overlay = match Overlay::of(self.endpoint, &spool, None) {
            Ok(Some(overlay)) => overlay,
            Ok(None) => return unreachable(self.verb, self.board, away),
            Err(error) => return failed(self.verb, &error),
        };
        command.seen = overlay.seen(&self.write);
        let output = overlay.run(&command, self.width);
        if output.code != 0 {
            return output;
        }
        match spool::enqueue(&self.endpoint.state_dir, self.link, command) {
            Ok(Some(_)) => mark_queued(output, self.write.json),
            Ok(None) => self.link_is_over(),
            Err(error) => failed(self.verb, &error),
        }
    }

    /// The receipt of a change that is queued already, as far as the copy here can tell.
    fn queued_receipt(&self, change: &QueuedChange) -> CliOutput {
        let spool = spool::read_spool(&self.endpoint.state_dir).ok().flatten();
        let overlay = spool
            .filter(|spool| spool.primary.link == self.link)
            .and_then(|spool| Overlay::of(self.endpoint, &spool, Some(change.seq)).ok()?)
            .map(|mut overlay| overlay.replay(&change.command, self.width, true))
            .filter(|output| output.code == 0);
        let bare = || CliOutput {
            stdout: if self.write.json { "{}\n" } else { "" }.into(),
            ..crate::cli::presenter::quiet()
        };
        mark_queued(overlay.unwrap_or_else(bare), self.write.json)
    }

    /// The machine was unlinked, or linked again, since the command was given. The same number
    /// may be another task on the board it belongs to now.
    fn link_is_over(&self) -> CliOutput {
        let reason = format!(
            "this machine's link to {} ended meanwhile; nothing was changed",
            self.board
        );
        refuse(self.verb, "stale-link", &reason)
    }
}

/// Say on a receipt that the board has not confirmed the change.
fn mark_queued(mut output: CliOutput, json: bool) -> CliOutput {
    if !json {
        output
            .stdout
            .push_str("queued until the board is back in reach\n");
        return output;
    }
    if let Ok(mut receipt) = serde_json::from_str::<Value>(&output.stdout) {
        let receipts = match &mut receipt {
            Value::Array(receipts) => receipts.as_mut_slice(),
            one => std::slice::from_mut(one),
        };
        for receipt in receipts {
            receipt["queued"] = true.into();
        }
        output.stdout = format!("{receipt}\n");
    }
    output
}

/// The board as this machine knows it: its copy, with the changes the copy does not show yet.
struct Overlay {
    state: DomainState,
    env: EnvId,
    env_name: String,
    state_dir: PathBuf,
}

impl Overlay {
    fn empty(endpoint: &Endpoint, spool: &Spool) -> Result<Self, String> {
        let env = own_id(&endpoint.state_dir).map_err(|error| error.message().to_string())?;
        Ok(Self {
            state: DomainState::new(),
            env,
            env_name: spool.primary.env.clone(),
            state_dir: endpoint.state_dir.clone(),
        })
    }

    /// `None` without a copy. With `before`, only the changes made before that one.
    fn of(endpoint: &Endpoint, spool: &Spool, before: Option<u64>) -> Result<Option<Self>, String> {
        let Some(mirror) = &spool.mirror else {
            return Ok(None);
        };
        let mut overlay = Self::empty(endpoint, spool)?;
        overlay.state = parse_document(mirror.document.as_bytes())
            .map_err(|error| format!("this machine's copy of the board cannot be read: {error}"))?;
        for change in spool.outbox.after(mirror.applied_seq) {
            if before.is_none_or(|before| change.seq < before) {
                let waits = change.seq > spool.outbox.answered();
                overlay.replay(&change.command, None, waits);
            }
        }
        Ok(Some(overlay))
    }

    /// Run `command` as the board would, keeping what it changes in here.
    fn run(&mut self, command: &RelayedCommand, width: Option<usize>) -> CliOutput {
        self.run_as_seen(command, width, None)
    }

    /// [`Self::run`], for a change that waits: a newer copy may show that someone changed its
    /// task since, and the board will not take it over that. When it still `waits`, the board
    /// will compare it even if nobody knows what it found.
    fn replay(&mut self, command: &RelayedCommand, width: Option<usize>, waits: bool) -> CliOutput {
        let seen = command.seen.clone();
        self.run_as_seen(command, width, seen.or_else(|| waits.then(Seen::default)))
    }

    fn run_as_seen(
        &mut self,
        command: &RelayedCommand,
        width: Option<usize>,
        seen: Option<Seen>,
    ) -> CliOutput {
        let mut context = InvocationContext::on_copy(
            self.env.clone(),
            relayed_actor(&command.actor, &self.env, &self.env_name, None),
            command.roots.clone(),
            std::mem::take(&mut self.state),
            self.state_dir.clone(),
        );
        context.seen = seen;
        let output = crate::scope::with_projects_elsewhere(true, || {
            run_in(
                command.args.clone(),
                &mut std::io::empty(),
                false,
                width,
                &context,
            )
        });
        self.state = context.into_copy().unwrap_or_default();
        output
    }

    /// What `write` finds here, for the board to compare when it comes later.
    fn seen(&self, write: &Write) -> Option<Seen> {
        let task = common::find_task(&self.state, write.task)?;
        Some(Seen {
            status: write.hands_back.then_some(task.status),
            review: Some(&write.checks)
                .filter(|checks| !checks.is_empty())
                .and_then(|checks| SeenReview::of(task, checks.iter().copied())),
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::Read;
    use std::os::unix::net::UnixStream;

    use super::*;
    use crate::domain::{HumanStatus, ProvenanceOrigin};
    use crate::environments::Primary;
    use crate::transport::Streams;

    struct Echo;

    impl Handler for Echo {
        fn request(&self, _: &Peer, _: &str, params: Value) -> Result<Value, RpcError> {
            Ok(params)
        }
    }

    /// Two connected sides, each answering with its own handler.
    fn pair(one: impl Handler, other: impl Handler) -> (Connection, Connection) {
        let (a, b) = UnixStream::pair().expect("pair");
        let hello = Hello::new(EnvId::parse("box-11111111").expect("id"), &[]);
        let open = |socket, handler: Box<dyn FnOnce(Streams) -> Connection + Send>| {
            handler(Streams::unix(socket).expect("streams"))
        };
        let (first, second) = (hello.clone(), hello);
        std::thread::scope(|scope| {
            let other = scope.spawn(move || {
                let side = move |streams| connect(streams, &second, None, other, OPEN_TIMEOUT);
                open(b, Box::new(|streams| side(streams).expect("connect")))
            });
            let side = move |streams| connect(streams, &first, None, one, OPEN_TIMEOUT);
            let one = open(a, Box::new(|streams| side(streams).expect("connect")));
            (one, other.join().expect("other side"))
        })
    }

    /// A laptop that went to sleep leaves its connection standing, and every command here would
    /// wait for it.
    #[test]
    fn a_board_that_went_quiet_is_out_of_reach_at_once() {
        let (to_board, _board) = pair(RefuseAll, Echo);
        let heard = Heard::now();
        let side = LocalSide {
            board: to_board.peer().clone(),
            heard: heard.clone(),
            watchers: Watchers::default(),
        };
        let (line, _server) = pair(RefuseAll, side.clone());
        let ask = |method: &str| line.call(method, json!("x"), OPEN_TIMEOUT);
        assert_eq!(ask(RELAY), Ok(json!("x")));
        assert_eq!(ask(PING), Ok(Value::Null));

        let last = *heard.0.lock().expect("lock");
        let ask_after = |silence, method| {
            let answer = side.answer(last + silence, method, json!("x"));
            answer.map_err(|error| error.code)
        };
        let moment = Duration::from_secs(1);
        for (method, answer) in [(PING, Value::Null), (RELAY, json!("x"))] {
            let away = Err("primary-unreachable".to_string());
            assert_eq!(ask_after(QUIET + moment, method), away, "{method}");
            assert_eq!(ask_after(QUIET - moment, method), Ok(answer), "{method}");
        }
        // The answer was a sign of life.
        assert_ne!(*heard.0.lock().expect("lock"), last);
    }

    /// The one who asked still has its connection, and only the server there knows that the
    /// board's ended while it saved.
    #[test]
    fn a_save_that_the_board_never_answered_says_that_it_may_be_done() {
        struct Goes;
        impl Handler for Goes {
            fn request(&self, board: &Peer, method: &str, _: Value) -> Result<Value, RpcError> {
                assert_eq!(method, BOARD_SAVE);
                board.close();
                Ok(Value::Null)
            }
        }
        let (to_board, _board) = pair(RefuseAll, Goes);
        let side = LocalSide {
            board: to_board.peer().clone(),
            heard: Heard::now(),
            watchers: Watchers::default(),
        };
        let (line, _server) = pair(RefuseAll, side);
        let refused = |method: &str| match line.call(method, Value::Null, OPEN_TIMEOUT) {
            Err(CallError::Refused(error)) => error.code,
            other => panic!("{method}: {other:?}"),
        };
        assert_eq!(refused(BOARD_SAVE), UNANSWERED);
        assert_eq!(line.call(PING, Value::Null, OPEN_TIMEOUT), Ok(Value::Null));
    }

    /// A caller of a loopback port may be anyone, and each one costs a thread.
    #[test]
    fn only_so_many_may_connect_without_saying_who_they_are() {
        let dir = local::test_dir();
        let (to_board, _board) = pair(RefuseAll, Echo);
        let hello = Hello::new(own_id(&dir).expect("id"), &[]);
        let board = to_board.peer().clone();
        let watchers = Watchers::default();
        let _relaying = listen(&dir, &hello, board, Heard::now(), watchers).expect("listen");
        let endpoint = Endpoint {
            path: dir.join(local::ENDPOINT_FILE),
            state_dir: dir.clone(),
        };
        let stranger = || UnixStream::connect(&endpoint.path).expect("connect");
        let mut strangers: Vec<_> = (0..STRANGERS_MAX).map(|_| stranger()).collect();
        // Said goodbye to, not left waiting.
        let mut turned_away = stranger();
        let patience = Some(Duration::from_secs(2));
        turned_away.set_read_timeout(patience).expect("timeout");
        assert_eq!(turned_away.read(&mut [0]).expect("the end"), 0);
        assert!(Line::open(&endpoint).is_err());

        // Those who said it do not count, however long they stay.
        strangers.pop();
        let asked = Instant::now();
        let opened = || loop {
            match Line::open(&endpoint) {
                Ok(line) => return line,
                Err(away) => assert!(asked.elapsed() < OPEN_TIMEOUT, "{}", away.0),
            }
        };
        let _open = [opened(), opened(), opened()];
        drop(strangers);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The command waited its turn while this machine went to another board, where T1 is
    /// another task.
    #[test]
    fn a_change_is_only_for_the_board_it_was_given_for() {
        let dir = local::test_dir();
        let mark = |board: &str| {
            let id = EnvId::parse(board).expect("id");
            let primary = Primary::new(id, board.into(), "box".into());
            let marked = spool::mark_primary(&dir, &primary, None).expect("write");
            assert!(matches!(marked, spool::Marked::Replacing(_)), "{marked:?}");
            primary
        };
        let first = mark("mac-11111111");
        let unmarked = spool::unmark_primary(&dir, &first, None).expect("write");
        assert_eq!(unmarked, spool::Unmarked::Cleared);
        let second = mark("mac-22222222");
        let mut board = DomainState::new();
        let origin = ProvenanceOrigin::Manual;
        let task = board.create("another", None, TaskScope::Global, origin, None);
        let blocked = board.set_status(task.expect("task"), HumanStatus::Blocked);
        blocked.expect("block");
        board.assign_numbers_for_persistence();
        let document = crate::store::document_bytes(&board).expect("document");
        let mirror = spool::Mirror {
            link: second.link,
            revision: 1,
            applied_seq: 0,
            at: None,
            document: String::from_utf8(document).expect("utf-8"),
        };
        assert!(spool::set_mirror(&dir, &mirror).expect("write"));

        let endpoint = Endpoint {
            path: dir.join(local::ENDPOINT_FILE),
            state_dir: dir.clone(),
        };
        let reply = |link| {
            let args = ["tsk", "reply", "T1", "yes"].map(str::to_string).to_vec();
            let Verdict::Write(write) = gate::check(&args) else {
                panic!("a reply is a change");
            };
            let changing = Changing {
                endpoint: &endpoint,
                link,
                verb: "reply",
                write,
                width: None,
                board: "the board",
            };
            let output = changing.run(RelayedCommand {
                args,
                actor: "claude".into(),
                roots: Vec::new(),
                seen: None,
            });
            let spool = spool::read_spool(&dir).expect("read").expect("marked");
            (
                output.code,
                output.stderr,
                spool.outbox.undelivered().count(),
            )
        };
        let (code, stderr, waiting) = reply(first.link);
        assert_eq!((code, waiting), (1, 0), "{stderr}");
        assert!(stderr.starts_with("tsk reply: stale-link: "), "{stderr}");
        assert_eq!(reply(second.link), (0, String::new(), 1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_receipt_says_that_it_is_queued_in_the_shape_it_has() {
        let receipt = |stdout: &str, json| {
            let output = CliOutput {
                stdout: stdout.into(),
                ..crate::cli::presenter::quiet()
            };
            mark_queued(output, json).stdout
        };
        assert_eq!(
            receipt("{\"number\":1}\n", true),
            "{\"number\":1,\"queued\":true}\n"
        );
        assert_eq!(receipt("{}\n", true), "{\"queued\":true}\n");
        assert_eq!(
            receipt("[{},{}]\n", true),
            "[{\"queued\":true},{\"queued\":true}]\n"
        );
        assert_eq!(
            receipt("replied T1\n", false),
            "replied T1\nqueued until the board is back in reach\n"
        );
    }
}
