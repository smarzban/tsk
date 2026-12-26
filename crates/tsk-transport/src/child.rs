//! A connection to a child process, over its stdin and stdout.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{sync_channel, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use tsk_domain::domain::EnvId;

use crate::connection::{connect_unless, ConnectError, Connection, Handler, Streams};
use crate::message::Hello;

/// How long a child has to end by itself once its stdin closed.
const EXIT_GRACE: Duration = Duration::from_millis(500);

/// How much of the end of a child's stderr is kept to explain a failure.
const STDERR_KEPT: usize = 4 * 1024;

/// Why no connection to a child was made, and what it printed to stderr: for `ssh`, its own
/// reason (`Permission denied`) or the remote shell's (`tsk: command not found`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectFailure {
    pub error: ConnectError,
    pub stderr: String,
}

impl std::fmt::Display for ConnectFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.error)?;
        let said = self.stderr.lines().map(str::trim);
        if let Some(last) = said.rev().find(|line| !line.is_empty()) {
            write!(f, ": {last}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ConnectFailure {}

/// Start `command` and connect to it. Closing the connection closes the child's stdin, and
/// stops the child when it does not end by itself.
pub fn connect_command(
    command: &mut Command,
    hello: &Hello,
    expected: Option<&EnvId>,
    handler: impl Handler,
    timeout: Duration,
) -> Result<Connection, ConnectFailure> {
    connect_command_unless(command, hello, expected, handler, timeout, &|| false)
}

/// [`connect_command`], stopping the child early once `given_up` says that nobody waits for it
/// any more.
pub fn connect_command_unless(
    command: &mut Command,
    hello: &Hello,
    expected: Option<&EnvId>,
    handler: impl Handler,
    timeout: Duration,
    given_up: &dyn Fn() -> bool,
) -> Result<Connection, ConnectFailure> {
    let (streams, said) = open_command(command).map_err(|reason| ConnectFailure {
        error: ConnectError::Closed(reason),
        stderr: String::new(),
    })?;
    let open = connect_unless(streams, hello, expected, handler, timeout, given_up);
    open.map_err(|error| ConnectFailure {
        error,
        stderr: said.after_the_end(),
    })
}

/// What a child prints to stderr.
pub struct Said(Receiver<String>);

impl Said {
    /// The end of it, once the child's streams were closed. One that it left behind may hold
    /// stderr open, and is not waited for.
    pub fn after_the_end(&self) -> String {
        self.0.recv_timeout(EXIT_GRACE).unwrap_or_default()
    }
}

/// Start `command` for what comes before a connection: its stdin and stdout, which end it when
/// they are closed, and its stderr. The error says why it did not start.
pub fn open_command(command: &mut Command) -> Result<(Streams, Said), String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not run {program}: {error}"))?;
    let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let said = Said(tail(stderr.expect("stderr is piped")));
    let streams = Streams::new(
        stdout.expect("stdout is piped"),
        stdin.expect("stdin is piped"),
        move || end(child),
    );
    Ok((streams, said))
}

/// Drain `stderr`, so the child never blocks on it, and hand over its end once it closes.
fn tail(mut stderr: impl Read + Send + 'static) -> Receiver<String> {
    let (send, receive) = sync_channel(1);
    let _ = thread::Builder::new()
        .name("tsk-link-stderr".into())
        .spawn(move || {
            let mut kept = Vec::new();
            let mut chunk = [0; 1024];
            while let Ok(read @ 1..) = stderr.read(&mut chunk) {
                kept.extend_from_slice(&chunk[..read]);
                let excess = kept.len().saturating_sub(STDERR_KEPT);
                kept.drain(..excess);
            }
            let _ = send.send(String::from_utf8_lossy(&kept).into_owned());
        });
    receive
}

fn end(mut child: Child) {
    let started = Instant::now();
    while started.elapsed() < EXIT_GRACE {
        match child.try_wait() {
            Ok(None) => thread::sleep(Duration::from_millis(5)),
            Ok(Some(_)) => return,
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::connection::RefuseAll;

    /// Ends the child when the test fails before `connect_command` did.
    struct Leftover(String);

    impl Leftover {
        fn signal(&self, signal: &str) -> bool {
            let mut kill = Command::new("kill");
            kill.args([signal, &self.0]).stderr(Stdio::null());
            kill.status().expect("kill").success()
        }
    }

    impl Drop for Leftover {
        fn drop(&mut self) {
            if thread::panicking() {
                self.signal("-KILL");
            }
        }
    }

    /// The child ignores the end of its stdin, so only killing it ends it, and a zombie would
    /// still take a signal.
    #[test]
    fn a_refused_child_that_stays_is_gone_when_connecting_returns() {
        let mut command = Command::new("sh");
        command.args(["-c", "echo $$ >&2; echo $$; exec sleep 600"]);
        let hello = Hello::new(EnvId::parse("board-11111111").expect("id"), &[]);
        let wait = Duration::from_secs(20);
        let refused =
            connect_command(&mut command, &hello, None, RefuseAll, wait).expect_err("no hello");
        let ConnectError::NotTsk(said) = &refused.error else {
            panic!("{refused:?}");
        };
        let child = Leftover(said.clone());
        assert_eq!(refused.stderr.trim(), child.0);
        assert!(child.0.parse::<u32>().is_ok(), "{said}");
        assert!(
            !child.signal("-0"),
            "the child still runs, or was not reaped"
        );
    }
}
