//! What a server tells whoever runs it. They may have stopped reading: a pipe that is full, a
//! terminal that is held. No link may wait for that, so everyone only leaves a line here, and one
//! thread prints.

use std::io::{self, Write};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::Duration;

/// How many lines wait to be printed. One more is dropped.
const LINES_WAITING: usize = 64;

/// How long the last lines get to go out when the server ends.
const FLUSH_GRACE: Duration = Duration::from_secs(1);

enum Line {
    Said(String),
    Failed(String),
}

pub(in crate::cli) struct Log {
    /// `None` once it is finished.
    lines: Mutex<Option<SyncSender<Line>>>,
    printed: Mutex<Receiver<()>>,
}

impl Log {
    /// To this process's stdout and stderr.
    pub(super) fn to_terminal() -> Self {
        Self::to(io::stdout(), io::stderr())
    }

    /// For a server whose stdout carries messages.
    pub(super) fn to_stderr() -> Self {
        Self::to(io::sink(), io::stderr())
    }

    pub(in crate::cli) fn to(
        mut out: impl Write + Send + 'static,
        mut err: impl Write + Send + 'static,
    ) -> Self {
        let (lines, waiting) = sync_channel(LINES_WAITING);
        let (done, printed) = sync_channel(1);
        // Without the thread nothing is printed. Serving goes on.
        let _ = thread::Builder::new()
            .name("tsk-serve-log".into())
            .spawn(move || {
                for line in waiting {
                    let _ = match line {
                        Line::Said(line) => writeln!(out, "{line}").and_then(|()| out.flush()),
                        Line::Failed(line) => writeln!(err, "{line}").and_then(|()| err.flush()),
                    };
                }
                let _ = done.send(());
            });
        Self {
            lines: Mutex::new(Some(lines)),
            printed: Mutex::new(printed),
        }
    }

    /// Something happened. For stdout.
    pub(super) fn say(&self, line: impl Into<String>) {
        self.leave(Line::Said(line.into()));
    }

    /// Something went wrong. For stderr. Its words may be a stranger's.
    pub(super) fn warn(&self, line: &str) {
        let line = crate::text::terminal_text(line);
        self.leave(Line::Failed(format!("tsk serve: {line}")));
    }

    fn leave(&self, line: Line) {
        let lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(lines) = &*lines {
            let _ = lines.try_send(line);
        }
    }

    /// Print what waits, as far as anyone reads it, and nothing after.
    pub(super) fn finish(&self) {
        drop(
            self.lines
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take(),
        );
        let printed = self.printed.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = printed.recv_timeout(FLUSH_GRACE);
    }
}
