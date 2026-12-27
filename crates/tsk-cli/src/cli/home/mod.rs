//! A machine that was joined to a Home works on the board there. What it sees comes over a link,
//! what it changes goes back as typed changes ([`translate`]), and nothing of it is ever written
//! to a store here.

use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};

use crate::cli::join::{enter, open, Opened, Route};
use crate::cli::serve::rpc::change::Changes;
use crate::cli::serve::rpc::view::PresentView;
use crate::cli::serve::rpc::Changed;
pub use crate::cli::serve::HomeError;
use crate::devices::{read_home, HomeCredentials};
use crate::domain::Present;
use crate::transport::{connect, CallError, Connection, Handler, Hello, LinkUrl};

mod copy;
pub mod link;
pub mod place;
pub(crate) mod run;
mod session;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
pub(crate) mod translate;

pub use copy::HomeBoard;
pub(crate) use session::{HomeSession, Waited};

/// How long Home has for its hello once it let this device in.
const HELLO_TIMEOUT: Duration = Duration::from_secs(15);

/// How long a command waits for an answer.
const ANSWER: Duration = Duration::from_secs(60);

/// The Home that the machine with `state_dir` was joined to. A file that cannot be read is an
/// error: without it a second, empty board would open here.
pub fn joined(state_dir: &Path) -> Result<Option<HomeCredentials>, HomeError> {
    read_home(state_dir).map_err(HomeError::store)
}

/// What people call the Home of `credentials`: the host its machine id begins with.
pub fn name_of(credentials: &HomeCredentials) -> String {
    let id = credentials.home_id.as_str();
    let host = id.rsplit_once('-').map_or(id, |(host, _)| host);
    crate::text::terminal_text(host)
}

/// Why there is no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// Home is out of reach, and why. It was not asked.
    Away(String),
    /// Home said no: a code, and a message for people.
    Refused { code: String, message: String },
    /// Home was asked and never answered: what it was asked for may be done.
    Unanswered(String),
}

impl Failure {
    /// Whether trying again may help: Home itself said nothing against it.
    pub fn may_pass(&self) -> bool {
        !matches!(self, Self::Refused { .. })
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Away(message) | Self::Refused { message, .. } | Self::Unanswered(message) => {
                message
            }
        }
    }
}

impl From<CallError> for Failure {
    fn from(error: CallError) -> Self {
        match error {
            // The handler there gave up part way, or could not say what came of it.
            CallError::Refused(refusal)
                if matches!(refusal.code.as_str(), "internal" | "too-long") =>
            {
                Self::Unanswered(refusal.message)
            }
            CallError::Refused(refusal) => Self::Refused {
                code: refusal.code,
                message: refusal.message,
            },
            CallError::TimedOut | CallError::Closed(_) => Self::Unanswered(error.to_string()),
            CallError::Busy | CallError::TooLong => Self::Refused {
                code: "too-long".into(),
                message: error.to_string(),
            },
        }
    }
}

impl From<HomeError> for Failure {
    fn from(error: HomeError) -> Self {
        match error {
            HomeError::Refused { code, message } if code == UNREACHABLE => Self::Away(message),
            HomeError::Refused { code, message } => Self::Refused {
                code: code.into(),
                message,
            },
            HomeError::Store(message) => Self::Refused {
                code: "store-error".into(),
                message,
            },
        }
    }
}

const UNREACHABLE: &str = "unreachable";

/// A link to Home, as the device this machine is there.
pub(crate) struct Client(Connection);

impl Client {
    /// Go to Home by the first way that leads there. `handler` answers what it sends.
    pub(crate) fn open(
        credentials: &HomeCredentials,
        handler: impl Handler + Clone,
    ) -> Result<Self, HomeError> {
        let mut failed = None;
        for route in routes(credentials) {
            match Self::by(&route, credentials, handler.clone(), open) {
                Ok(client) => return Ok(client),
                // Another way may lead there yet. What Home itself said is told first.
                Err(error) => {
                    let away = |error: &HomeError| matches!(error, HomeError::Refused { code, .. } if *code == UNREACHABLE);
                    if failed.as_ref().is_none_or(away) {
                        failed = Some(error);
                    }
                }
            }
        }
        Err(failed.unwrap_or_else(|| {
            HomeError::refused(
                UNREACHABLE,
                "this machine knows no way to its Home; tsk join adds one",
            )
        }))
    }

    fn by(
        route: &Route,
        credentials: &HomeCredentials,
        handler: impl Handler,
        open: impl FnOnce(&Route) -> Result<Opened, HomeError>,
    ) -> Result<Self, HomeError> {
        let (streams, home, _) = enter(route, credentials, open)?;
        let hello = Hello::new(credentials.machine(), &[]);
        connect(streams, &hello, Some(&home.id), handler, HELLO_TIMEOUT)
            .map(Self)
            .map_err(|error| HomeError::refused(UNREACHABLE, error.to_string()))
    }

    pub(crate) fn connection(&self) -> &Connection {
        &self.0
    }

    pub(crate) fn call(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, Failure> {
        Ok(self.0.call(method, params, timeout)?)
    }

    /// [`Self::call`]. `None` when nobody had answered by the end of `timeout`.
    fn call_within(&self, method: &str, timeout: Duration) -> Result<Option<Value>, Failure> {
        match self.0.call(method, json!({}), timeout) {
            Err(CallError::TimedOut) => Ok(None),
            answer => Ok(Some(answer?)),
        }
    }

    pub(crate) fn board(&self, timeout: Duration) -> Result<HomeBoard, Failure> {
        let answer = self.call("board", json!({}), timeout)?;
        Ok(copy::read(answer)?)
    }

    pub(crate) fn change(&self, changes: &Changes, timeout: Duration) -> Result<Changed, Failure> {
        let answer = self.call("change", json!(changes), timeout)?;
        // It is saved, whatever this tsk makes of the answer.
        serde_json::from_value(answer)
            .map_err(|_| Failure::Unanswered(copy::other_version().message().to_string()))
    }

    /// The machines that are connected to Home now, as far as this device may know.
    pub(crate) fn present(&self, timeout: Duration) -> Result<Present, Failure> {
        let answer = self.call("presence", json!({}), timeout)?;
        let PresentView { complete, here } =
            serde_json::from_value(answer).map_err(|_| copy::other_version())?;
        let machines = here.into_iter().map(|here| here.device.machine);
        Ok(Present {
            machines: machines.collect(),
            complete,
        })
    }
}

/// The ways to the Home of `credentials`, the first one first.
fn routes(credentials: &HomeCredentials) -> Vec<Route> {
    let urls = credentials.urls.iter();
    let urls = urls.filter_map(|url| LinkUrl::parse(url).ok().map(Route::Https));
    let ssh = credentials.ssh.clone().map(Route::Ssh);
    urls.chain(ssh).collect()
}
