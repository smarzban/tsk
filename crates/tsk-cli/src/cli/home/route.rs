//! Which Home a command is for, on a machine that has several. It is found before anyone is asked
//! anything: by what the command says, else by what the copies that are kept here say of the
//! directory it was given in. A Home is never told of a directory that is another one's.
//!
//! Nothing is guessed. A repository that no Home has, or more than one, goes to none of them, also
//! not to the default one: a new task would tell that Home where it is and what it is a clone of.

use super::offline::copy_of;
use super::place::{Known, Launch, Place};
use super::words::HomeWords;
use super::{Failure, HomeBoard, HomeError};
use crate::homes::{ClientRoot, HomeName, HomesError, Paired, ResolvedHome, HOME_ENV};
use crate::text::terminal_text;

/// No Home is known by that name, or has that repository.
pub const UNKNOWN: &str = "unknown-home";

/// How the Home of a command was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    /// `--home`.
    Flag,
    /// A task of it.
    Task,
    /// `TSK_HOME`.
    Pin,
    /// This machine has no other.
    Only,
    /// It has the directory, or a project that the directory is a clone of.
    Place,
    /// It is the default one, and the directory is in no repository.
    Default,
}

/// Whether a command may be for a Home that nobody named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Needs {
    Any,
    /// With several Homes somebody has to say which, and how that is done.
    Said(&'static str),
}

/// Why there is no Home for a command.
#[derive(Debug)]
pub enum Unrouted {
    /// Nothing says which of these it is. A person can still choose.
    Unclear {
        homes: Vec<HomeName>,
        code: &'static str,
        /// What stands in the way.
        why: String,
        /// How a command says which it is.
        how: String,
    },
    Refused(HomeError),
}

impl From<HomeError> for Unrouted {
    fn from(error: HomeError) -> Self {
        Self::Refused(error)
    }
}

impl From<HomesError> for Unrouted {
    fn from(error: HomesError) -> Self {
        Self::Refused(error.into())
    }
}

impl From<Unrouted> for HomeError {
    fn from(unrouted: Unrouted) -> Self {
        match unrouted {
            Unrouted::Unclear { code, why, how, .. } => {
                Self::refused(code, format!("{why}; {how}"))
            }
            Unrouted::Refused(error) => error,
        }
    }
}

fn refused(code: &'static str, message: impl Into<String>) -> Unrouted {
    Unrouted::Refused(HomeError::refused(code, message))
}

/// What the copy of a Home's board says of directories here.
#[derive(Debug, Clone)]
struct Copy {
    name: HomeName,
    board: Result<Box<HomeBoard>, String>,
}

impl Copy {
    fn of(root: &ClientRoot, home: &crate::homes::HomeSlot) -> Self {
        let found = root.at(home).map_err(|error| {
            let why = HomeError::from(error);
            format!("cannot be read here: {}", why.message())
        });
        Self {
            name: home.name.clone(),
            board: found.and_then(|home| copy_of(&home)).map(Box::new),
        }
    }

    /// Whether that Home has the project of `place`. The error is why nobody can tell.
    fn has(&self, place: &Place) -> Result<bool, String> {
        match &self.board {
            Ok(board) => Ok(place.known(&board.state, board.machine()) != Known::No),
            Err(why) => Err(format!("{} {why}", self.name)),
        }
    }
}

/// The other Homes of this machine, for whoever is about to tell one of a directory.
#[derive(Debug, Clone, Default)]
pub struct Others(Vec<Copy>);

impl Others {
    /// Why the Home that a command is for is told nothing of `launch`, which that one does not have:
    /// another one does, or that cannot be ruled out.
    fn objection(&self, launch: &Launch) -> Option<String> {
        let path = &launch.place.path;
        if self.0.is_empty() {
            return None;
        }
        if launch.is_unclear {
            return Some(format!("Git does not say which repository {path} is in"));
        }
        let (mut theirs, mut unknown) = (Vec::new(), None);
        for other in &self.0 {
            match other.has(&launch.place) {
                Ok(true) => theirs.push(other.name.as_str()),
                Ok(false) => {}
                Err(why) => unknown = Some(why),
            }
        }
        match (theirs.as_slice(), unknown) {
            ([], None) => None,
            ([], Some(why)) => Some(format!("{why}, so {path} may be a project of that Home")),
            (theirs, _) => Some(format!("{path} is a project of {}", theirs.join(", "))),
        }
    }

    /// Refuse to tell a Home that does not have `place` of it, where it is another one's.
    pub(super) fn check(&self, place: &Place) -> Result<(), Failure> {
        // Asked again only where there is someone to keep it from.
        let launch = match self.0.is_empty() {
            true => return Ok(()),
            false => Launch::named(&place.path),
        };
        match self.objection(&launch) {
            None => Ok(()),
            Some(why) => Err(Failure::Refused {
                code: "other-home".into(),
                message: format!("{why}; nothing was sent"),
            }),
        }
    }
}

/// The Home of a command, and what it may be told of where that was given.
#[derive(Debug, Clone)]
pub struct Routed {
    pub home: ResolvedHome,
    pub by: By,
    /// Where the command was given. `None` where the Home is not to know.
    pub launch: Option<Launch>,
    /// Why not.
    pub withheld: Option<String>,
    pub(super) others: Others,
    /// The names of all Homes here.
    names: Vec<HomeName>,
}

impl Routed {
    fn only(home: ResolvedHome, launch: Option<Launch>) -> Self {
        Self {
            names: home.name.iter().cloned().collect(),
            home,
            by: By::Only,
            launch,
            withheld: None,
            others: Others::default(),
        }
    }

    /// Refuse a reference to a task of `home` where that is another one: a board knows only its own.
    pub(super) fn check_is_own(&self, home: &HomeName) -> Result<(), HomeError> {
        if self.home.name.as_ref() == Some(home) {
            return Ok(());
        }
        if !self.names.contains(home) {
            return Err(HomeError::refused(
                UNKNOWN,
                format!("no Home here is called {home}"),
            ));
        }
        let own = self.home.name.as_ref().map_or("", HomeName::as_str);
        Err(HomeError::refused(
            "other-home",
            format!("the command is for {own}, and a task there cannot refer to one of {home}; nothing was changed"),
        ))
    }
}

/// The Home of a command that says `words`, given in `launch` while `TSK_HOME` is `pin`. `None` on a
/// machine that has joined none.
///
/// Nobody is asked: it reads what is kept here, and changes nothing.
pub fn route(
    root: &ClientRoot,
    words: &HomeWords,
    pin: Option<&str>,
    launch: Option<Launch>,
    needs: Needs,
) -> Result<Option<Routed>, Unrouted> {
    let registry = match root.paired()? {
        Paired::Named(registry) => registry,
        paired => {
            let Some(name) = words.first() else {
                let only = root.resolve(pin)?;
                return Ok(only.map(|home| Routed::only(home, launch)));
            };
            let why = match paired {
                Paired::Unnamed(_) => {
                    "the one of this machine has no name; tsk home name gives it one"
                }
                _ => "this machine has joined none",
            };
            let name = terminal_text(name);
            return Err(refused(
                UNKNOWN,
                format!("no Home here is called {name}: {why}"),
            ));
        }
    };
    let find = |name: &str| registry.find(name).ok_or_else(|| registry.unknown(name));
    let flag = words.flag.as_deref().map(find).transpose()?;
    let tasks = words.tasks.iter().map(|name| find(name.as_str()));
    let tasks = tasks.collect::<Result<Vec<_>, _>>()?;
    for name in &words.after {
        find(name.as_str())?;
    }
    if pin.is_some_and(|pin| registry.find(pin).is_none()) {
        root.resolve(pin)?;
    }
    if let [one, other, ..] = tasks.as_slice() {
        return Err(refused(
            "other-home",
            format!(
                "one command works on one Home, and these are tasks of {} and {}; nothing was changed",
                one.name, other.name
            ),
        ));
    }
    if let (Some(flag), Some(task)) = (flag, tasks.first()) {
        if flag.slot != task.slot {
            return Err(refused(
                "home-mismatch",
                format!(
                    "--home is {}, and the task is one of {}",
                    flag.name, task.name
                ),
            ));
        }
    }
    let said = match (flag, tasks.first()) {
        (Some(flag), _) => Some((flag, By::Flag)),
        (None, Some(task)) => Some((*task, By::Task)),
        (None, None) => None,
    };
    if let (Some((said, _)), Some(pin)) = (said, pin) {
        if said.name.as_str() != pin {
            return Err(refused(
                "home-pinned",
                format!(
                    "{HOME_ENV} is {pin} for every command here, and this one is for {}",
                    said.name
                ),
            ));
        }
    }
    let names: Vec<HomeName> = registry
        .homes
        .iter()
        .map(|home| home.name.clone())
        .collect();
    let unclear = |(code, why, how): Unknown| Unrouted::Unclear {
        homes: names.clone(),
        code,
        why,
        how,
    };
    let several_homes = || format!("this machine has several Homes ({})", registry.names());

    let pinned = pin.and_then(|pin| registry.find(pin));
    let said = said.or(pinned.map(|home| (home, By::Pin)));
    let several = registry.homes.len() > 1;
    // With one there is nobody to keep anything from, and it is that one whatever its copy says.
    let looks = several && (launch.is_some() || words.path.is_some());
    let copies = registry.homes.iter().filter(|_| looks);
    let mut copies: Vec<Copy> = copies.map(|home| Copy::of(root, home)).collect();
    let (home, by) = match (said, registry.homes.as_slice(), needs) {
        (Some(said), ..) => said,
        (None, [only], _) => (only, By::Only),
        (None, _, Needs::Said(how)) => {
            return Err(unclear(("home-required", several_homes(), how.into())));
        }
        (None, _, Needs::Any) => {
            let named = words.path.as_deref().map(Launch::named);
            let place = named.as_ref().or(launch.as_ref());
            match by_place(&copies, place).map_err(unclear)? {
                Some(name) => (find(name.as_str())?, By::Place),
                None => {
                    let default = registry.default.as_ref();
                    let default = default.and_then(|name| registry.find(name.as_str()));
                    let default = default.ok_or_else(|| {
                        let why = format!("{}, and nothing here says which", several_homes());
                        let how = "use --home <name>, or set one for outside of repositories with tsk home default <name>";
                        unclear(("home-required", why, how.into()))
                    });
                    (default?, By::Default)
                }
            }
        }
    };

    let own = copies.iter().position(|copy| copy.name == home.name);
    let own = own.map(|at| copies.remove(at));
    let others = Others(copies);
    let is_its = |launch: &Launch| {
        let has = own.as_ref().map(|own| own.has(&launch.place));
        has == Some(Ok(true))
    };
    let objection = launch.as_ref().filter(|launch| !is_its(launch));
    let withheld = objection.and_then(|launch| others.objection(launch));
    let routed = Routed {
        home: root.at(home)?,
        by,
        launch: launch.filter(|_| withheld.is_none()),
        withheld,
        others,
        names,
    };
    let on = words.on.iter().filter(|name| routed.names.contains(name));
    for name in words.after.iter().chain(on) {
        routed.check_is_own(name)?;
    }
    Ok(Some(routed))
}

/// A code, why nobody can tell which Home it is, and how a command says it.
type Unknown = (&'static str, String, String);

/// The one Home that has `place`, or `None` where the default one may stand in for it.
fn by_place(copies: &[Copy], place: Option<&Launch>) -> Result<Option<HomeName>, Unknown> {
    let Some(launch) = place else {
        return Ok(None);
    };
    let path = terminal_text(&launch.place.path);
    let mut found = Vec::new();
    for copy in copies {
        match copy.has(&launch.place) {
            Ok(true) => found.push(copy.name.clone()),
            Ok(false) => {}
            Err(why) => {
                let why = terminal_text(&why);
                return Err((
                    "home-unreadable",
                    format!("the Home {why}, so nobody can tell whether it has {path}"),
                    format!(
                        "say which it is for with --home <name>; tsk list --home {} gets that board again",
                        copy.name
                    ),
                ));
            }
        }
    }
    match found.as_slice() {
        [only] => Ok(Some(only.clone())),
        [] if launch.in_git || launch.is_unclear => Err((
            UNKNOWN,
            format!("no Home here has {path}"),
            "say which it is for with --home <name>, which tells that Home of it when you add a task"
                .into(),
        )),
        [] => Ok(None),
        several => {
            let names: Vec<_> = several.iter().map(HomeName::as_str).collect();
            Err((
                "ambiguous-home",
                format!("more than one Home has {path} ({})", names.join(", ")),
                "say which it is for with --home <name>".into(),
            ))
        }
    }
}
