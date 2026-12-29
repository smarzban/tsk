//! `tsk join`: pair this machine with a Home, or add another way to the one it has.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::cli::args::ArgCursor;
use crate::cli::common;
use crate::cli::home::offline::Keeper;
use crate::cli::home::sync::Deaf;
use crate::cli::home::{Client, Failure, ANSWER};
use crate::cli::serve::HomeError;
use crate::device::Secret;
use crate::devices::{read_home, HomeCredentials, SshRoute};
use crate::domain::EnvId;
use crate::homes::{
    self, ClientRoot, HomeName, HomeSlot, HomesError, LockedRoot, Paired, ResolvedHome, Target,
    HOME_ENV,
};
use crate::spool::{note_entry, Link};
use crate::store::TaskStore;
use crate::transport::{
    check_destination, check_remote_tsk, open_command, prove, reach, ssh_home_command, AuthError,
    Claim, DialError, Home, LinkUrl, PairingCode, Reached, Said, Streams, Tls, Welcome,
    AUTH_TIMEOUT,
};

/// How long it may take to get to the addresses of a Home, all of them together. Short, so that a
/// machine that is offline finds out soon. Nothing was said there by then.
pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// How long a Home has to answer once someone got there.
const UPGRADE_TIMEOUT: Duration = Duration::from_secs(15);

/// How long it has over ssh, which has to log in first.
const SSH_TIMEOUT: Duration = Duration::from_secs(30);

/// The most that is read where a pairing code belongs.
const TYPED_MAX: u64 = 256;

/// A way to a Home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    Https(LinkUrl),
    Ssh(SshRoute),
}

impl Route {
    /// What both sides bind their proofs to ([`prove`]). ssh has checked the host itself.
    pub(super) fn authority(&self) -> Option<String> {
        match self {
            Self::Https(url) => Some(url.authority()),
            Self::Ssh(_) => None,
        }
    }
}

impl std::fmt::Display for Route {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Https(url) => write!(f, "{url}"),
            Self::Ssh(route) => write!(f, "ssh {}", route.destination),
        }
    }
}

/// Parsed `tsk join` input.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlagJoin {
    pub route: Option<Route>,
    /// `--home`: what the Home is called on this machine.
    pub home: Option<HomeName>,
    /// `--replace`: pair anew, whatever this machine was paired with.
    pub replace: bool,
    pub state_dir: Option<PathBuf>,
    pub help: bool,
}

/// Parse `tsk join` arguments, including argv0. No error repeats a word that could be the code.
pub fn parse(args: &[String]) -> Result<FlagJoin, String> {
    let mut cursor = ArgCursor::for_verb(args, "join")?;
    let mut parsed = FlagJoin::default();
    let (mut urls, mut ssh, mut tsk) = (Vec::new(), None, None);
    while let Some(word) = cursor.peek() {
        if let Some(dir) = cursor.take_state_dir()? {
            parsed.state_dir = Some(dir);
            continue;
        }
        if let Some(value) = cursor.take_value_flag("--ssh")? {
            if ssh.replace(value).is_some() {
                return Err("--ssh given more than once".into());
            }
            continue;
        }
        if let Some(value) = cursor.take_value_flag("--tsk")? {
            if tsk.replace(value).is_some() {
                return Err("--tsk given more than once".into());
            }
            continue;
        }
        if let Some(value) = cursor.take_value_flag("--home")? {
            if parsed.home.replace(HomeName::parse(&value)?).is_some() {
                return Err("--home given more than once".into());
            }
            continue;
        }
        match word {
            "--replace" => parsed.replace = true,
            "--help" => parsed.help = true,
            flag if flag == "--code" || flag.starts_with("--code=") => {
                return Err(NO_CODE_HERE.into())
            }
            flag if flag.starts_with('-') => {
                let name = flag.split('=').next().unwrap_or_default();
                return Err(format!("unknown join argument {name}"));
            }
            url => urls.push(url),
        }
        cursor.advance();
    }
    if parsed.help {
        return Ok(parsed);
    }
    parsed.route = Some(match (urls.as_slice(), ssh) {
        ([], None) => return Err("join needs the https:// address of a Home, or --ssh".into()),
        ([_], Some(_)) => return Err("join takes an address or --ssh, not both".into()),
        ([url], None) => {
            if tsk.is_some() {
                return Err("--tsk goes with --ssh".into());
            }
            Route::Https(LinkUrl::parse(url).map_err(|error| error.to_string())?)
        }
        ([], Some(destination)) => {
            check_destination(&destination)?;
            if let Some(tsk) = &tsk {
                check_remote_tsk(tsk)?;
            }
            Route::Ssh(SshRoute { destination, tsk })
        }
        _ => return Err(format!("join takes one address; {NO_CODE_HERE}")),
    });
    Ok(parsed)
}

const NO_CODE_HERE: &str =
    "the pairing code is no argument, where others on this machine could read it: join asks for it, or reads it from stdin";

/// What `tsk join` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Joined {
    pub device: Welcome,
    pub home: EnvId,
    pub route: String,
    /// False when this machine was paired before and only the route was looked at.
    pub paired: bool,
    /// What that Home is called here, when it has a name.
    pub name: Option<HomeName>,
    /// What the Home is called from now on that this machine had without a name.
    pub named: Option<HomeName>,
    /// Why there is no copy of its board here yet, where that is so.
    pub no_copy: Option<String>,
}

/// A stream to where a Home should be, and what ssh prints beside it.
pub(super) struct Opened {
    pub(super) streams: Streams,
    pub(super) said: Option<Said>,
    pub(super) timeout: Duration,
}

/// Join by `route`. The code is asked for at a terminal, or read from `stdin`. It is for the Home
/// `name`, else for the one that `TSK_HOME` has for every command, which has to be here already.
pub fn run(
    route: &Route,
    name: Option<HomeName>,
    replace: bool,
    state_dir: Option<PathBuf>,
    stdin: &mut impl Read,
    at_a_terminal: bool,
) -> Result<Joined, HomeError> {
    let code = || {
        if at_a_terminal {
            eprint!("Pairing code: ");
        }
        read_code(stdin)
    };
    let which = match (name, homes::pinned()) {
        (Some(name), _) => Which::Named(name),
        (None, Some(pin)) => Which::Pinned(pin),
        (None, None) => Which::Only,
    };
    let state_dir = common::state_dir_or_default(state_dir);
    let mut joined = join_as(route, &which, replace, &state_dir, code, open)?;
    if joined.paired {
        let name = joined.name.as_ref().map(HomeName::as_str);
        let home = ClientRoot::new(&state_dir).resolve(name);
        joined.no_copy = match home {
            Ok(Some(home)) => first_copy(&home, |own, deaf| Client::open(own, deaf)).err(),
            Ok(None) => Some("this machine left it meanwhile".into()),
            Err(error) => Some(HomeError::from(error).message().into()),
        };
    }
    Ok(joined)
}

/// Get the board of `home` for the first time, over a link that `dial` opens. From then on this
/// machine can tell which projects that Home has, also without a network. The code is used up by now
/// and the machine is paired, so what fails here is only told: the next command gets it.
pub(super) fn first_copy(
    home: &ResolvedHome,
    dial: impl FnOnce(&HomeCredentials, Deaf) -> Result<Client, HomeError>,
) -> Result<(), String> {
    let kept = dial(&home.credentials, Deaf)
        .map_err(Failure::from)
        .and_then(|client| {
            let keeper = Keeper::new(&home.home_dir, &home.credentials);
            Ok(keeper.board(&client, ANSWER)?.1)
        });
    match kept {
        Ok(None) => Ok(()),
        Ok(Some(failure)) | Err(failure) => Err(failure.message().to_string()),
    }
}

/// Which Home of this machine a `tsk join` is about.
pub(super) enum Which {
    /// The only one it has, or gets.
    Only,
    /// The one by that name, or a new one.
    Named(HomeName),
    /// The one by the name that `TSK_HOME` has. It is said for every command alike, so a new Home is
    /// not made by it.
    Pinned(String),
}

/// [`join_as`], without a name.
#[cfg(test)]
pub(super) fn join(
    route: &Route,
    replace: bool,
    state_dir: &Path,
    code: impl FnOnce() -> Result<PairingCode, HomeError>,
    open: impl FnOnce(&Route) -> Result<Opened, HomeError>,
) -> Result<Joined, HomeError> {
    join_as(route, &Which::Only, replace, state_dir, code, open)
}

/// Join by `route`, as `which` Home of this machine.
pub(super) fn join_as(
    route: &Route,
    which: &Which,
    replace: bool,
    state_dir: &Path,
    code: impl FnOnce() -> Result<PairingCode, HomeError>,
    open: impl FnOnce(&Route) -> Result<Opened, HomeError>,
) -> Result<Joined, HomeError> {
    // Its tasks would show nowhere once this machine is joined.
    if TaskStore::new(state_dir).has_board() {
        return Err(has_a_board(state_dir, ""));
    }
    let root = ClientRoot::new(state_dir);
    // Also shows, before a code is used up, that this directory can be written to.
    root.locked(|homes| {
        let target = target(homes, which, route)?;
        if let Target::Named(home) = &target {
            if replace {
                homes.may_replace(home)?;
            }
        }
        let known = match &target {
            Target::New(_) => None,
            Target::Unnamed => read_home(state_dir).map_err(HomeError::store)?,
            // One that is damaged can still be paired anew.
            Target::Named(_) if replace => None,
            Target::Named(home) => Some(root.at(home)?.credentials),
        };
        let mut joined = match known {
            Some(home) if !replace => add_route(route, home, homes, &target, open)?,
            _ => pair(route, homes, &target, code, open)?,
        };
        joined.name = match target {
            Target::Unnamed => None,
            Target::Named(home) => Some(home.name),
            Target::New(name) => Some(name),
        };
        Ok(joined)
    })
}

/// The Home that `which` stands for, or that it is a new one. What would refuse a new one
/// is asked now, and not once its code is used up.
fn target(homes: &LockedRoot<'_>, which: &Which, route: &Route) -> Result<Target, HomeError> {
    let registry = match homes.paired()? {
        Paired::Named(registry) => Some(registry),
        Paired::No | Paired::Unnamed(_) => None,
    };
    let find = |name: &str| {
        registry
            .as_ref()
            .and_then(|known| known.find(name).cloned())
    };
    let name = match which {
        Which::Named(name) => name,
        Which::Pinned(name) => {
            return find(name).map(Target::Named).ok_or_else(|| {
                let name = crate::text::terminal_text(name);
                HomeError::refused(
                    "unknown-home",
                    format!("{HOME_ENV} is {name}, and no Home here is called that; --home <name> pairs this machine with a new one"),
                )
            });
        }
        Which::Only => {
            return match registry.map(|registry| registry.homes) {
                None => Ok(Target::Unnamed),
                Some(homes) => match <[HomeSlot; 1]>::try_from(homes) {
                    Ok([only]) => Ok(Target::Named(only)),
                    Err(_) => Err(HomeError::refused(
                        "home-required",
                        "this machine has several Homes; say which one this is with --home <name>",
                    )),
                },
            }
        }
    };
    if let Some(home) = find(name.as_str()) {
        return Ok(Target::Named(home));
    }
    homes.may_have_names()?;
    let leads_there = |home: &HomeCredentials| match route {
        Route::Https(url) => home.urls.contains(&url.to_string()),
        Route::Ssh(route) => home.ssh.as_ref() == Some(route),
    };
    match homes.known()?.iter().find(|(_, home)| leads_there(home)) {
        Some((known, _)) => Err(homes::is_known(known.as_ref()).into()),
        None => Ok(Target::New(name.clone())),
    }
}

fn has_a_board(state_dir: &Path, more: &str) -> HomeError {
    HomeError::refused(
        "has-a-board",
        format!(
            "this machine has a board of its own in {}; a joined one works on Home's, so move that away first{more}",
            state_dir.display()
        ),
    )
}

/// Become a device of the Home that made the code.
fn pair(
    route: &Route,
    homes: &LockedRoot<'_>,
    target: &Target,
    code: impl FnOnce() -> Result<PairingCode, HomeError>,
    open: impl FnOnce(&Route) -> Result<Opened, HomeError>,
) -> Result<Joined, HomeError> {
    let secret = code()?.secret().map_err(HomeError::crypto)?;
    let (streams, home, mut device) = enter_as(route, Claim::Pairing, secret, open(route)?)?;
    streams.end();
    // Its token opens no board.
    if device.runner {
        return Err(HomeError::refused(
            "runner-code",
            "that code has a machine that is joined already run agents, and it is used up now; make another one, and give it to tsk runner enroll there",
        ));
    }
    let Some(token) = device.token.take() else {
        return Err(HomeError::refused(
            "not-let-in",
            "Home gave this machine no token",
        ));
    };
    let mut credentials = HomeCredentials {
        version: HomeCredentials::VERSION,
        home_id: home.id.clone(),
        board_generation: home.generation,
        device_id: device.device,
        name: device.name.clone(),
        urls: Vec::new(),
        ssh: None,
        token,
    };
    remember(&mut credentials, route);
    let revoke = format!("; end it on Home with tsk serve revoke {}", device.name);
    let nothing_kept = format!(". It was paired and keeps nothing of that{revoke}");
    // A board may have been made here meanwhile: the code may take minutes to type.
    let named = homes
        .keep(target, &credentials)
        .map_err(|error| match error {
            HomesError::HasBoard => has_a_board(homes.dir(), &nothing_kept),
            HomesError::Refused { code, message } => {
                HomeError::refused(code, format!("{message}{nothing_kept}"))
            }
            HomesError::Io(error) => HomeError::Store(format!(
                "this machine was paired, but could not keep its token: {error}{revoke}"
            )),
        })?;
    Ok(Joined {
        device,
        home: home.id,
        route: route.to_string(),
        paired: true,
        name: None,
        named,
        no_copy: None,
    })
}

/// Check that `route` leads to the Home this machine has, by proving to be its device there, and
/// keep it.
fn add_route(
    route: &Route,
    mut credentials: HomeCredentials,
    homes: &LockedRoot<'_>,
    target: &Target,
    open: impl FnOnce(&Route) -> Result<Opened, HomeError>,
) -> Result<Joined, HomeError> {
    let entered = enter(route, &credentials, open).map_err(|error| match (error, target) {
        (HomeError::Refused { code: "wrong-home", .. }, Target::Named(home)) => {
            HomeError::refused(
                "home-exists",
                format!(
                    "the Home called {name} here is not the one that answers there; give that one another name with --home, or --replace {name} by it",
                    name = home.name
                ),
            )
        }
        (error, _) => error,
    });
    let (streams, home, device) = entered?;
    streams.end();
    remember(&mut credentials, route);
    credentials.name.clone_from(&device.name);
    homes
        .keep(target, &credentials)
        .map_err(|error| match error {
            HomesError::HasBoard => has_a_board(homes.dir(), ""),
            error => error.into(),
        })?;
    // It was let in just now, whatever it was told before.
    let dir = match target {
        Target::Named(home) => homes.slot_dir(home.slot),
        Target::Unnamed | Target::New(_) => homes.dir().to_path_buf(),
    };
    note_entry(&dir, &Link::of(&credentials), None).map_err(HomeError::store)?;
    Ok(Joined {
        device,
        home: home.id,
        route: route.to_string(),
        paired: false,
        name: None,
        named: None,
        no_copy: None,
    })
}

/// Go to the Home of `credentials` by `route`, and prove to be its device there.
pub(super) fn enter(
    route: &Route,
    credentials: &HomeCredentials,
    open: impl FnOnce(&Route) -> Result<Opened, HomeError>,
) -> Result<(Streams, Home, Welcome), HomeError> {
    let claim = Claim::Device {
        id: credentials.device_id,
        home: home_of(credentials),
    };
    enter_as(route, claim, credentials.token.clone(), open(route)?)
}

/// The Home of `credentials`, as a claim names it.
pub(super) fn home_of(credentials: &HomeCredentials) -> Home {
    Home {
        id: credentials.home_id.clone(),
        generation: credentials.board_generation,
    }
}

/// Prove over `opened`, which leads there by `route`, to be what `claim` says.
pub(super) fn enter_as(
    route: &Route,
    claim: Claim,
    secret: Secret,
    opened: Opened,
) -> Result<(Streams, Home, Welcome), HomeError> {
    let (at, pairing) = (route.authority(), claim == Claim::Pairing);
    let proven = prove(opened.streams, claim, secret, at.as_deref(), opened.timeout);
    proven.map_err(|error| refusal(&error, pairing, opened.said.as_ref()))
}

fn remember(credentials: &mut HomeCredentials, route: &Route) {
    match route {
        Route::Https(url) => {
            let url = url.to_string();
            if !credentials.urls.contains(&url) {
                credentials.urls.push(url);
            }
        }
        Route::Ssh(ssh) => credentials.ssh = Some(ssh.clone()),
    }
}

pub(super) fn open(route: &Route) -> Result<Opened, HomeError> {
    open_with(route, |url, tls| upgrade(reach(url, CONNECT_TIMEOUT), tls))
}

/// What becomes of a connection to an address of a Home.
pub(super) fn upgrade(
    reached: Result<Reached, DialError>,
    tls: &Tls,
) -> Result<Streams, DialError> {
    reached?.upgrade(tls, UPGRADE_TIMEOUT)
}

/// [`open`], by `dial` when it is an address.
pub(super) fn open_with(
    route: &Route,
    dial: impl FnOnce(&LinkUrl, &Tls) -> Result<Streams, DialError>,
) -> Result<Opened, HomeError> {
    let unreachable = |reason: String| HomeError::refused("unreachable", reason);
    match route {
        Route::Https(url) => {
            let tls = Tls::new().map_err(|error| undialled(&error))?;
            let streams = dial(url, &tls).map_err(|error| undialled(&error))?;
            Ok(Opened {
                streams,
                said: None,
                timeout: AUTH_TIMEOUT,
            })
        }
        Route::Ssh(SshRoute { destination, tsk }) => {
            let command = ssh_home_command(destination, tsk.as_deref());
            let mut command = command.map_err(|reason| unreachable(reason.into()))?;
            let (streams, said) = open_command(&mut command).map_err(unreachable)?;
            Ok(Opened {
                streams,
                said: Some(said),
                timeout: SSH_TIMEOUT,
            })
        }
    }
}

fn undialled(error: &DialError) -> HomeError {
    let code = match error {
        DialError::UnsupportedCpu => "unsupported",
        DialError::Redirected(_) => "redirected",
        DialError::Tls(_) => "not-secure",
        _ => "unreachable",
    };
    HomeError::refused(code, error.to_string())
}

/// `error` for people. Nothing proves who sent a refusal, so its words are never passed on.
fn refusal(error: &AuthError, pairing: bool, said: Option<&Said>) -> HomeError {
    let refused = |code, message: &str| HomeError::refused(code, message);
    match error {
        AuthError::Refused(answer) => match answer.code.as_str() {
            "no-pairing" => refused(
                "no-pairing",
                "no pairing code is open there: it was used, is older than 10 minutes, or was tried too often; make a new one on Home with tsk serve pair",
            ),
            "unknown-device" | "revoked" => refused(
                "revoked",
                "that Home no longer lets this machine in; pair it again with --replace",
            ),
            "other-home" => refused(
                "wrong-home",
                "another Home answers there than the one this machine is paired with; tsk join --home <name> pairs it beside that one, and --replace leaves the first for it",
            ),
            "board-restored" => refused(
                "board-restored",
                "the board was restored from a backup since this machine was paired; pair it again with --replace",
            ),
            "no-runner" => refused(
                "no-runner",
                "that Home does not have this machine run agents; make a code there with tsk serve pair --name <name> --runner, and use it here with tsk runner enroll",
            ),
            "protocol-mismatch" => refused(
                "protocol-mismatch",
                "the tsk there and this one do not understand each other; update the older one",
            ),
            _ => refused("not-let-in", "that Home could not let this machine in; tsk serve there says why"),
        },
        AuthError::HomeNotProven if pairing => refused(
            "wrong-code",
            "the code is not the one that is open there, or this is not the Home that made it; after 5 tries a new code is needed",
        ),
        AuthError::HomeNotProven => refused(
            "wrong-home",
            "what answers there did not prove to be the Home this machine is paired with; it learned nothing",
        ),
        AuthError::UnsupportedCpu => HomeError::crypto(error.clone()),
        _ => {
            let said = said.map(Said::after_the_end).unwrap_or_default();
            unanswered(error, &said)
        }
    }
}

/// What `ssh` says when the machine there is not proven to be the one it knows. Each is in its
/// message in one language only.
const NOT_THAT_HOST: [&str; 4] = [
    "host key verification failed",
    "remote host identification has changed",
    "possible dns spoofing detected",
    "host key is known for",
];

/// Why nobody answered, where `said` is the end of what `ssh` printed.
pub(super) fn unanswered(error: &AuthError, said: &str) -> HomeError {
    let lower = said.to_lowercase();
    let code = match NOT_THAT_HOST.iter().any(|words| lower.contains(words)) {
        true => "not-secure",
        false => "unreachable",
    };
    let last = said.lines().map(str::trim).rfind(|line| !line.is_empty());
    let reason = last.map(|line| format!(": {line}")).unwrap_or_default();
    HomeError::refused(code, format!("{error}{reason}"))
}

/// One line of `stdin`, as a code. A mistake is noticed here when it can be, where it costs none
/// of the attempts.
pub(super) fn read_code(stdin: &mut impl Read) -> Result<PairingCode, HomeError> {
    let mut typed = Vec::new();
    BufReader::new(stdin.take(TYPED_MAX))
        .read_until(b'\n', &mut typed)
        .map_err(|error| HomeError::refused("invalid-code", error.to_string()))?;
    let code = std::str::from_utf8(&typed)
        .ok()
        .and_then(PairingCode::parse);
    code.ok_or_else(|| {
        HomeError::refused(
            "invalid-code",
            "that is no pairing code; it has 28 letters and digits, as tsk serve pair shows them",
        )
    })
}
