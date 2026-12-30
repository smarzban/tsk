//! A machine that was joined to a Home works on the board there. What it sees comes over a link,
//! and what it changes goes back as typed changes ([`translate`]). Nothing of it is ever a store
//! here: what is kept for while Home is out of reach ([`offline`]) is a copy, and changes to send.

use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};

use crate::cli::join::{enter, open, open_with, upgrade, Opened, Route, CONNECT_TIMEOUT};
use crate::cli::serve::rpc::change::{Changes, Replay};
use crate::cli::serve::rpc::view::PresentView;
use crate::cli::serve::rpc::{Changed, Replayed};
pub use crate::cli::serve::HomeError;
use crate::devices::{read_home, HomeCredentials};
use crate::domain::Present;
use crate::homes::HomesError;
use crate::transport::{
    connect, race, CallError, ConnectError, Connection, Handler, Hello, LinkUrl,
};

mod copy;
mod everywhere;
pub mod link;
pub mod names;
pub(in crate::cli) mod offline;
pub mod place;
pub mod route;
pub(crate) mod run;
mod session;
pub mod sync;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
pub(crate) mod translate;
pub mod words;

pub use copy::HomeBoard;
pub(crate) use session::{HomeSession, Waited};

/// How long Home has for its hello once it let this device in.
pub(super) const HELLO_TIMEOUT: Duration = Duration::from_secs(15);

/// How long a command waits for an answer.
pub(in crate::cli) const ANSWER: Duration = Duration::from_secs(60);

impl From<HomesError> for HomeError {
    fn from(error: HomesError) -> Self {
        match error {
            HomesError::Refused { code, message } => Self::refused(code, message),
            HomesError::HasBoard => Self::refused(
                "has-a-board",
                "this machine has a board of its own beside the Home it joined; move that away first",
            ),
            HomesError::Io(error) => Self::store(error),
        }
    }
}

/// The Home whose files are in `state_dir`. A file that cannot be read is an error: without it a
/// second, empty board would open here.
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

    /// Whether an open board is not shown any more after this: Home said no, or what answers in its
    /// place is not to be trusted. A code that nobody here knows is one too.
    pub fn closes_the_board(&self) -> bool {
        matches!(self, Self::Refused { code, .. } if !offline::IN_THE_WAY.contains(&code.as_str()))
    }

    /// Whether that holds until Home lets this device in again, also when nobody answers meanwhile.
    /// What a network in between can say ends with that network.
    pub fn holds_the_board_closed(&self) -> bool {
        let of_the_network = |code: &str| ["redirected", "not-secure"].contains(&code);
        matches!(self, Self::Refused { code, .. } if !of_the_network(code))
            && self.closes_the_board()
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

pub(super) const UNREACHABLE: &str = "unreachable";

/// A link to Home, as the device this machine is there.
pub(crate) struct Client(Connection);

impl Client {
    /// Go to Home by the first way that leads there: its addresses in their order, which have one
    /// short time to connect between them, and ssh last. `handler` answers what it sends.
    ///
    /// Each way proves to be the Home of `credentials`, with the same history of its board, before
    /// it is told anything.
    pub(crate) fn open(
        credentials: &HomeCredentials,
        handler: impl Handler + Clone,
    ) -> Result<Self, HomeError> {
        first_way(credentials, |ways, unusable| {
            Self::by_first(ways, unusable, credentials, handler)
        })
    }

    /// Go in by the first of `ways` that leads to Home. `failed` is why an earlier one does not.
    fn by_first(
        ways: impl Iterator<Item = (Route, Result<Opened, HomeError>)>,
        mut failed: Option<HomeError>,
        credentials: &HomeCredentials,
        handler: impl Handler + Clone,
    ) -> Result<Self, HomeError> {
        for (route, opened) in ways {
            match Self::by(&route, credentials, handler.clone(), |_| opened) {
                Ok(client) => return Ok(client),
                // Another way may lead there yet.
                Err(error) => {
                    let known = failed.as_ref().map(says);
                    if known.is_none_or(|known| says(&error) > known) {
                        failed = Some(error);
                    }
                }
            }
        }
        Err(failed.unwrap_or_else(no_way))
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
            .map_err(|error| not_connected(&error))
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

    pub(crate) fn change(&self, changes: &Changes, timeout: Duration) -> Result<Changed, Failure> {
        let answer = self.call("change", json!(changes), timeout)?;
        // It is saved, whatever this tsk makes of the answer.
        serde_json::from_value(answer)
            .map_err(|_| Failure::Unanswered(copy::other_version().message().to_string()))
    }

    /// Send a change that waited.
    fn replay(&self, replay: &Replay, timeout: Duration) -> Result<Replayed, Failure> {
        let answer = self.call("replay", json!(replay), timeout)?;
        // It may be saved, whatever this tsk makes of the answer. Asked again, Home says the same.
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

/// Have `go` try the ways to the Home of `credentials`, in their order and each opened once it is
/// its turn. It is told what is wrong with an address that is never tried.
pub(super) fn first_way<T>(
    credentials: &HomeCredentials,
    go: impl FnOnce(
        &mut dyn Iterator<Item = (Route, Result<Opened, HomeError>)>,
        Option<HomeError>,
    ) -> Result<T, HomeError>,
) -> Result<T, HomeError> {
    let (urls, unusable) = addresses(credentials);
    let connected = race(&urls, CONNECT_TIMEOUT).map(|(at, reached)| {
        let route = Route::Https(urls[at].clone());
        let opened = open_with(&route, |_, tls| upgrade(reached, tls));
        (route, opened)
    });
    let ssh = credentials.ssh.clone().map(Route::Ssh).into_iter();
    let mut ways = connected.chain(ssh.map(|route| {
        let opened = open(&route);
        (route, opened)
    }));
    go(&mut ways, unusable)
}

/// No way led there, and none was tried.
pub(super) fn no_way() -> HomeError {
    HomeError::refused(
        UNREACHABLE,
        "this machine knows no way to its Home; tsk join adds one",
    )
}

/// How much `error`, the end of one way, says of Home. Of several ways the one that says most is
/// told, and of these the first.
pub(super) fn says(error: &HomeError) -> u8 {
    match error {
        // Nobody was there.
        HomeError::Refused { code, .. } if *code == UNREACHABLE => 0,
        // Home lets this device in no more, on whatever way. That is noted, and must not be lost
        // behind a way that leads elsewhere.
        HomeError::Refused { code, .. } if offline::ENDED.contains(code) => 2,
        // Something is there, on this way. A Home that said no is not out of reach.
        _ => 1,
    }
}

/// Why there is no link to a Home that let this device in. One that is another machine or speaks
/// another protocol is there: what is kept here would hide that.
pub(super) fn not_connected(error: &ConnectError) -> HomeError {
    let code = match error {
        ConnectError::Protocol { .. } => "protocol-mismatch",
        ConnectError::WrongMachine { .. } => "wrong-home",
        ConnectError::Closed(_) | ConnectError::NotTsk(_) | ConnectError::TimedOut(_) => {
            UNREACHABLE
        }
    };
    HomeError::refused(code, error.to_string())
}

/// The addresses of the Home of `credentials`, the first one first, and what is wrong with one that
/// is not `https://`. Nothing is ever sent there.
fn addresses(credentials: &HomeCredentials) -> (Vec<LinkUrl>, Option<HomeError>) {
    let mut wrong = None;
    let mut urls = Vec::new();
    for url in &credentials.urls {
        match LinkUrl::parse(url) {
            Ok(url) => urls.push(url),
            Err(error) => {
                let why = format!("{}: {error}", crate::text::terminal_text(url));
                wrong.get_or_insert(HomeError::refused("not-secure", why));
            }
        }
    }
    (urls, wrong)
}

#[cfg(test)]
mod tests;
