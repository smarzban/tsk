//! Signs of life. A network that drops a connection without a word leaves a side that only
//! waits waiting for ever.

use std::io::{self, Read};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::{lock, CallError, Connection, Peer};

/// How often the other side is asked for a sign of life, and how long it has to give one.
pub const HEARTBEAT: Duration = Duration::from_secs(15);

/// Any answer will do, so the other side need not serve it: a refusal is a sign of life too.
const PING: &str = "ping";

/// How many times in a row it may give none. The first may have been behind a long message.
const MISSES: u32 = 2;

impl Connection {
    /// From now on ask the other side for a sign of life every [`HEARTBEAT`], and end the
    /// connection when it gives none.
    pub fn keep_alive(&self) -> io::Result<()> {
        self.keep_alive_every(self.peer.shared.beat)
    }

    /// [`Self::keep_alive`] with another time than [`HEARTBEAT`].
    pub fn keep_alive_every(&self, every: Duration) -> io::Result<()> {
        let peer = self.peer.clone();
        thread::Builder::new()
            .name("tsk-link-heartbeat".into())
            .spawn(move || peer.beat(every))?;
        Ok(())
    }
}

impl Peer {
    /// How long ago the other side last sent anything, an answer to a heartbeat included.
    pub fn silent_for(&self) -> Duration {
        lock(&self.shared.heard).elapsed()
    }

    fn beat(&self, every: Duration) {
        let mut missed = 0;
        loop {
            // After a miss the time was already waited.
            if missed == 0 && self.ended_within(every).is_some() {
                return;
            }
            let asked = Instant::now();
            let silent = match self.call(PING, Value::Null, every) {
                Ok(_) | Err(CallError::Refused(_)) => false,
                Err(CallError::Closed(_)) => return,
                Err(CallError::TimedOut | CallError::Busy | CallError::TooLong) => {
                    // Busy comes at once, and says nothing yet.
                    if self
                        .ended_within(every.saturating_sub(asked.elapsed()))
                        .is_some()
                    {
                        return;
                    }
                    !self.moved_since(asked)
                }
            };
            missed = if silent { missed + 1 } else { 0 };
            if missed == MISSES {
                self.close_because("the other side stopped answering");
                return;
            }
        }
    }

    /// Whether anything came since, or something is still on its way out. A write that no longer
    /// moves is for [`Peer::watch_writing`] to notice.
    fn moved_since(&self, since: Instant) -> bool {
        if *lock(&self.shared.heard) >= since {
            return true;
        }
        let state = lock(&self.shared.state);
        !state.outgoing.is_empty() || state.writing_since.is_some()
    }
}

/// Notes when the other side last sent anything, however little of a long message it is.
pub(super) struct Heard<R> {
    pub(super) peer: Peer,
    pub(super) reader: R,
}

impl<R: Read> Read for Heard<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.reader.read(buf)?;
        *lock(&self.peer.shared.heard) = Instant::now();
        Ok(read)
    }
}
