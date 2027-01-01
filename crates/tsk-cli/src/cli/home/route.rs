//! Which Home a command is for, on a machine with named Homes. It is found before anyone is asked
//! anything: by what the command says, else by what the copies that are kept here say of the
//! directory it was given in. A Home is never told of a directory that is another one's.
//!
//! Nothing is guessed. A repository that no Home has, or more than one, goes to none of them, also
//! not to the default one: a new task would tell that Home where it is and what it is a clone of.

use super::offline::copy_of;
use super::place::{Claim, Launch, Place};
use super::words::{About, HomeWords, Told};
use super::{Failure, HomeBoard, HomeError};
use crate::domain::{DomainState, EnvId};
use crate::homes::{
    ClientRoot, HomeName, HomeSlot, HomesError, Paired, Registry, ResolvedHome, HOME_ENV,
};
use crate::scope::{resolve_project_path, with_projects_elsewhere, ProjectResolveError};
use crate::text::terminal_text;
use std::sync::Arc;
use uuid::Uuid;

/// No Home is known by that name, or has that repository.
pub const UNKNOWN: &str = "unknown-home";

/// What `--home` says for every Home. None can be called that.
pub const ALL: &str = "all";

/// It is about something of another Home than the one it is for.
const OTHER: &str = "other-home";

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
    /// Its board is open beside the one that was asked for.
    Beside,
}

/// Whether a command may be for a Home that nobody named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Needs {
    Any,
    /// The only named board can open on the desk without learning the directory.
    Board,
    /// With several Homes somebody has to say which, and how that is done.
    Said(&'static str),
}

/// Why there is no Home for a command.
#[derive(Debug)]
pub enum Unrouted {
    /// Nothing says which of these it is. A person can still choose.
    Unclear {
        homes: Vec<HomeSlot>,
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
    board: Result<Arc<HomeBoard>, String>,
}

impl Copy {
    fn of(root: &ClientRoot, home: &HomeSlot) -> Self {
        let found = root.at(home).map_err(|error| {
            let why = HomeError::from(error);
            format!("cannot be read here: {}", why.message())
        });
        Self {
            name: home.name.clone(),
            board: found.and_then(|home| copy_of(&home)).map(Arc::new),
        }
    }

    /// How much of a claim that Home has to `place`. The error is why nobody can tell.
    fn claim(&self, place: &Place) -> Result<Claim, String> {
        let board = self.board()?;
        Ok(place.known(&board.state, board.machine()).claim())
    }

    /// Whether that Home has a project that people call `name`, or several.
    fn calls_one(&self, name: &str) -> Result<bool, String> {
        let board = self.board()?;
        // Its paths are none of this disk.
        let found =
            with_projects_elsewhere(true, || resolve_project_path(name, &board.state, None));
        Ok(matches!(
            found,
            Ok(_) | Err(ProjectResolveError::Ambiguous(_))
        ))
    }

    fn unreadable(&self, what: &str, why: &str) -> Unknown {
        Unknown::Unclear(
            "home-unreadable",
            format!(
                "the Home {}, so nobody can tell whether it has {what}",
                terminal_text(why)
            ),
            format!(
                "say which it is for with --home <name>; tsk list --home {} gets that board again",
                self.name
            ),
        )
    }

    fn board(&self) -> Result<&HomeBoard, String> {
        let board = self.board.as_deref();
        board.map_err(|why| format!("{} {why}", self.name))
    }
}

/// The other Homes of this machine, for whoever is about to tell one of a directory.
#[derive(Debug, Clone, Default)]
pub struct Others(Vec<Copy>);

impl Others {
    /// Why a Home is told nothing of `launch`, to which it has the claim `own`. Only one that has
    /// that very checkout is told whatever the others have: that it has a project with the same
    /// origin says nothing of where a person keeps their clone for another one.
    fn objection(&self, launch: &Launch, own: Claim) -> Option<String> {
        let path = &launch.place.path;
        if self.0.is_empty() || own == Claim::Here {
            return None;
        }
        if launch.is_unclear {
            return Some(format!("Git does not say which repository {path} is in"));
        }
        let (mut theirs, mut clones, mut unknown) = (Vec::new(), Vec::new(), None);
        for other in &self.0 {
            match other.claim(&launch.place) {
                Ok(Claim::Here) => theirs.push(other.name.as_str()),
                Ok(Claim::Origin) => clones.push(other.name.as_str()),
                Ok(Claim::No) => {}
                Err(why) => unknown = Some(why),
            }
        }
        match (theirs.as_slice(), clones.as_slice(), unknown) {
            ([], [], None) => None,
            ([], [], Some(why)) => Some(format!("{why}, so {path} may be a project of that Home")),
            ([], clones, _) => Some(format!(
                "{path} is a clone of a project of {}",
                clones.join(", ")
            )),
            (theirs, ..) => Some(format!("{path} is a project of {}", theirs.join(", "))),
        }
    }

    /// Whether one of them has that very checkout, or nobody can tell.
    fn may_have(&self, place: &Place) -> bool {
        let mut claims = self.0.iter().map(|other| other.claim(place));
        claims.any(|claim| !matches!(claim, Ok(Claim::No | Claim::Origin)))
    }

    /// Refuse to tell a Home of `place`, to which it has the claim `own`, where that is another
    /// one's.
    pub(super) fn check(&self, place: &Place, own: Claim) -> Result<(), Failure> {
        // Asked again only where there is someone to keep it from.
        let launch = match self.0.is_empty() {
            true => return Ok(()),
            false => Launch::named(&place.path),
        };
        match self.objection(&launch, own) {
            None => Ok(()),
            Some(why) => Err(Failure::Refused {
                code: OTHER.into(),
                message: format!("{why}; nothing was sent"),
            }),
        }
    }
}

/// Looks at the other Homes of this machine as they are by now, for a board that stays open: it may
/// be about to tell its Home of a directory that another one got since.
#[derive(Debug, Clone)]
pub struct Guard {
    root: ClientRoot,
    home: EnvId,
}

impl Guard {
    /// For a board of the Home `home`, on the machine of `root`.
    pub fn new(root: ClientRoot, home: EnvId) -> Self {
        Self { root, home }
    }

    /// Refuse to tell it of `place`, to which it has the claim `own`, where that is another one's.
    pub fn check(&self, place: &Place, own: Claim) -> Result<(), Failure> {
        let homes = match self.root.paired().map_err(HomeError::from)? {
            Paired::Named(registry) => registry.homes,
            _ => return Ok(()),
        };
        let others = homes.iter().filter(|home| home.home_id != self.home);
        let others = others.map(|home| Copy::of(&self.root, home)).collect();
        Others(others).check(place, own)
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
    /// That place, for [`Self::hear`] alone.
    doubted: Option<Launch>,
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
            doubted: None,
            others: Others::default(),
        }
    }

    /// What this Home says of itself: `board`, on which this machine is `here`. The copy that was
    /// looked at may be older. Then it is told of no more than it says there: it has that very
    /// checkout, and no other Home has.
    pub fn hear(&mut self, board: &DomainState, here: &EnvId) {
        let is_its_own = |launch: &Launch| {
            !launch.is_unclear
                && launch.place.known(board, here).claim() == Claim::Here
                && !self.others.may_have(&launch.place)
        };
        if self.doubted.as_ref().is_some_and(is_its_own) {
            self.launch = self.doubted.take();
            self.withheld = None;
        }
    }

    /// [`Self::withheld`] for a board, which was opened there and has one row for it.
    pub fn withheld_from_board(&self) -> Option<String> {
        let path = &self.doubted.as_ref()?.place.path;
        let why = self.withheld.as_ref()?.replace(path, "this directory");
        Some(format!("{why}; this is the desk"))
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
            OTHER,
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
            OTHER,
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
    let unclear = |unknown: Unknown| match unknown {
        Unknown::Unclear(code, why, how) => Unrouted::Unclear {
            homes: registry.homes.clone(),
            code,
            why,
            how,
        },
        Unknown::Refused(code, why) => refused(code, why),
    };

    let pinned = pin.and_then(|pin| registry.find(pin));
    let said = said.or(pinned.map(|home| (home, By::Pin)));
    let several = registry.homes.len() > 1;
    let mut looked = Looked {
        copies: match several {
            true => registry
                .homes
                .iter()
                .map(|home| Copy::of(root, home))
                .collect(),
            false => Vec::new(),
        },
        launch: launch.as_ref(),
        registry: &registry,
    };
    let mut withheld = None;
    let (home, by) = match (said, registry.homes.as_slice(), needs) {
        (Some(said), ..) => said,
        (None, [only], _) => match for_only(root, only, launch.as_ref(), &words.about) {
            Ok(by) => (only, by),
            Err(Unknown::Unclear(..)) if needs == Needs::Board => {
                withheld = launch
                    .as_ref()
                    .map(|launch| format!("{} is not told of {}", only.name, launch.place.path));
                (only, By::Only)
            }
            Err(why) => return Err(unclear(why)),
        },
        (None, _, Needs::Said(how)) => {
            let why = looked.several_homes();
            return Err(unclear(Unknown::Unclear("home-required", why, how.into())));
        }
        (None, ..) => {
            let (name, by) = looked.home_of(&words.about).map_err(unclear)?;
            (find(name.as_str())?, by)
        }
    };

    let own = looked.copies.iter().position(|copy| copy.name == home.name);
    let own = own.map(|at| looked.copies.remove(at));
    let others = Others(looked.copies);
    let claim = |place: &Place| {
        let claim = own.as_ref().map(|own| own.claim(place));
        claim.and_then(Result::ok).unwrap_or(Claim::No)
    };
    check_told(words, by, &others, claim)?;
    let objection = |launch: &Launch| others.objection(launch, claim(&launch.place));
    let withheld = withheld.or_else(|| launch.as_ref().and_then(objection));
    let (launch, doubted) = match withheld {
        None => (launch, None),
        Some(_) => (None, launch),
    };
    let routed = Routed {
        home: root.at(home)?,
        by,
        launch,
        withheld,
        doubted,
        others,
        names,
    };
    let on = words.on.iter().filter(|name| routed.names.contains(name));
    for name in words.after.iter().chain(on) {
        routed.check_is_own(name)?;
    }
    Ok(Some(routed))
}

/// The boards of all Homes of this machine, for one terminal.
#[derive(Debug)]
pub struct Boards {
    /// Each Home with what its board may be told of, or why its files here cannot be read.
    pub homes: Vec<(HomeSlot, Result<Routed, HomeError>)>,
    /// The one that shows first, or that the cursor is on where all do.
    pub first: Uuid,
    /// The list of all Homes shows, and not the board of one.
    pub is_all: bool,
}

/// The Homes whose boards open together, with `--home` as `flag` and while `TSK_HOME` is `pin`. `None`
/// where that is one at most, which [`route`] finds.
///
/// What shows is what nobody may be asked for here: the Home that is named, else the one that has the
/// directory of `launch`, else the list of all of them, which `--home all` asks for anywhere. That says
/// nothing of who is told of the directory. Only one that is named may hear of a repository that no Home
/// has.
pub fn boards(
    root: &ClientRoot,
    flag: Option<&str>,
    pin: Option<&str>,
    launch: Option<&Launch>,
) -> Result<Option<Boards>, HomeError> {
    let Paired::Named(registry) = root.paired()? else {
        return Ok(None);
    };
    // Also with one Home alone: what is asked for goes against the fence all the same.
    if let (Some(pin), Some(ALL)) = (pin, flag) {
        let pin = terminal_text(pin);
        return Err(HomeError::refused(
            "home-pinned",
            format!(
                "{HOME_ENV} is {pin} for every command here, and --home {ALL} is for each Home"
            ),
        ));
    }
    if pin.is_some() || registry.homes.len() < 2 {
        return Ok(None);
    }
    let find = |name: &str| registry.find(name).ok_or_else(|| registry.unknown(name));
    let named = flag.filter(|name| *name != ALL).map(find).transpose()?;
    let copies = registry.homes.iter().map(|home| Copy::of(root, home));
    let looked = Looked {
        copies: copies.collect(),
        launch,
        registry: &registry,
    };
    // Whether it is the one that shows for the sake of the directory.
    let (first, for_place) = match (named, looked.home_of(&[])) {
        (Some(named), _) => (named, true),
        (None, Ok((name, by))) => (find(name.as_str())?, by == By::Place),
        (None, Err(_)) => {
            let default = registry.default.as_ref();
            let default = default.and_then(|name| registry.find(name.as_str()));
            (default.unwrap_or(&registry.homes[0]), false)
        }
    };
    let names: Vec<HomeName> = registry
        .homes
        .iter()
        .map(|home| home.name.clone())
        .collect();
    let routed = |home: &HomeSlot| {
        let is_first = home.slot == first.slot;
        let (own, others): (Vec<_>, Vec<_>) = looked
            .copies
            .iter()
            .cloned()
            .partition(|copy| copy.name == home.name);
        let others = Others(others);
        let withheld = launch.and_then(|launch| {
            let claim = own.first().map(|own| own.claim(&launch.place));
            let claim = claim.and_then(Result::ok).unwrap_or(Claim::No);
            let objection = others.objection(launch, claim);
            let may_hear = claim == Claim::Here || is_first && for_place;
            let not_told = || format!("{} is not told of {}", home.name, launch.place.path);
            objection.or_else(|| (!may_hear).then(not_told))
        });
        let (told, doubted) = match withheld {
            None => (launch.cloned(), None),
            Some(_) => (None, launch.cloned()),
        };
        // Outside of repositories nobody expects a project.
        let is_plain = launch.is_some_and(|launch| !launch.in_git && !launch.is_unclear);
        let withheld = withheld.filter(|_| !is_plain);
        Ok(Routed {
            home: root.at(home)?,
            by: match (is_first, named, for_place) {
                (false, ..) => By::Beside,
                (true, Some(_), _) => By::Flag,
                (true, None, true) => By::Place,
                (true, None, false) => By::Default,
            },
            launch: told,
            withheld,
            doubted,
            others,
            names: names.clone(),
        })
    };
    Ok(Some(Boards {
        homes: registry
            .homes
            .iter()
            .map(|home| (home.clone(), routed(home)))
            .collect(),
        first: first.slot,
        is_all: flag == Some(ALL) || named.is_none() && !for_place,
    }))
}

/// The Home that a new task is for on the list of all Homes, in the directory of `launch`: the one that has
/// it, or the default one outside of repositories. `None` where only a person can say, also in a
/// repository that no Home has. The default one never gets a task for that.
pub fn add_to(root: &ClientRoot, launch: Option<&Launch>) -> Option<Uuid> {
    let Ok(Paired::Named(registry)) = root.paired() else {
        return None;
    };
    let copies = registry.homes.iter().map(|home| Copy::of(root, home));
    let looked = Looked {
        copies: copies.collect(),
        launch,
        registry: &registry,
    };
    let (name, _) = looked.home_of(&[]).ok()?;
    registry.find(name.as_str()).map(|home| home.slot)
}

/// Refuse a command that would tell a Home of a directory or a file of another one, before that hears
/// anything at all. `claim` is what the Home of the command has of a place.
fn check_told(
    words: &HomeWords,
    by: By,
    others: &Others,
    claim: impl Fn(&Place) -> Claim,
) -> Result<(), Unrouted> {
    let is_said = matches!(words.told, Told::Checkout { is_typed: true }) && by == By::Flag;
    let paths = words.about.iter().filter_map(|about| match about {
        About::Path(path) if words.told != Told::Nothing && !is_said => Some(path),
        _ => None,
    });
    for path in paths {
        let launch = Launch::named(path);
        if let Some(why) = others.objection(&launch, claim(&launch.place)) {
            return Err(refused(OTHER, format!("{why}; nothing was sent")));
        }
    }
    // Git is asked about each, for nothing where there is no other Home.
    let files = words.files.iter().filter(|_| !others.0.is_empty());
    for file in files {
        for launch in Launch::around(file) {
            let own = claim(&launch.place);
            if own == Claim::Here {
                break;
            }
            if let Some(why) = others.objection(&launch, own) {
                let file = terminal_text(file.trim());
                return Err(refused(
                    OTHER,
                    format!("{file} is not for this Home: {why}; nothing was sent"),
                ));
            }
        }
    }
    Ok(())
}

/// Why nobody can tell which Home it is.
enum Unknown {
    /// A code, the reason, and how a command says it.
    Unclear(&'static str, String, String),
    /// Naming one would not help.
    Refused(&'static str, String),
}

/// A forgotten Home may have had a clone of the same project. Check only what this Home knows,
/// without keeping any record of the one that went. A plan must pass for every directory.
fn for_only(
    root: &ClientRoot,
    only: &HomeSlot,
    launch: Option<&Launch>,
    about: &[About],
) -> Result<By, Unknown> {
    let mut copy = None;
    let about = match about {
        [] => &[About::Here],
        about => about,
    };
    let repository = launch.filter(|here| here.in_git || here.is_unclear);
    for project in about {
        let named;
        let here = match project {
            About::Desk => continue,
            About::Path(path) => {
                named = Launch::named(path);
                &named
            }
            About::Here | About::Name(_) => match repository {
                Some(here) => here,
                None => continue,
            },
        };
        let copy = copy.get_or_insert_with(|| Copy::of(root, only));
        let path = terminal_text(&here.place.path);
        let claim = copy
            .claim(&here.place)
            .map_err(|why| copy.unreadable(&path, &why))?;
        if here.is_unclear || claim != Claim::Here {
            let name = &only.name;
            return Err(Unknown::Unclear(
                UNKNOWN,
                format!("{name} may not know this checkout at {path}"),
                format!("use --home {name} to confirm telling {name} about this directory"),
            ));
        }
    }
    Ok(if copy.is_some() { By::Place } else { By::Only })
}

/// What is kept here, to find the Home of a command that names none.
struct Looked<'a> {
    copies: Vec<Copy>,
    launch: Option<&'a Launch>,
    registry: &'a Registry,
}

impl Looked<'_> {
    fn several_homes(&self) -> String {
        format!("this machine has several Homes ({})", self.registry.names())
    }

    /// The one Home that all projects in `about` are for, each found as if it were alone.
    fn home_of(&self, about: &[About]) -> Result<(HomeName, By), Unknown> {
        let about = match about {
            [] => &[About::Here],
            about => about,
        };
        let mut found: Option<(HomeName, By)> = None;
        for about in about {
            let one = self.home_of_one(about)?;
            match &found {
                Some((home, _)) if *home != one.0 => {
                    return Err(Unknown::Refused(
                        OTHER,
                        format!(
                            "one command works on one Home, and this has tasks for {home} and {}; nothing was changed",
                            one.0
                        ),
                    ));
                }
                Some(_) => {}
                None => found = Some(one),
            }
        }
        found.ok_or_else(|| self.no_default())
    }

    fn home_of_one(&self, about: &About) -> Result<(HomeName, By), Unknown> {
        let named = match about {
            About::Path(path) => Some(Launch::named(path)),
            _ => None,
        };
        if let Some(launch) = named.as_ref().or(self.launch) {
            if let Some(home) = self.by_place(launch)? {
                return Ok((home, By::Place));
            }
        }
        // The default one hears no word of a task for a project that it does not have.
        if let About::Name(name) = about {
            return Ok((self.by_name(name)?, By::Place));
        }
        let default = self.registry.default.clone();
        let default = default.filter(|name| self.registry.find(name.as_str()).is_some());
        let default = default.ok_or_else(|| self.no_default())?;
        Ok((default, By::Default))
    }

    fn no_default(&self) -> Unknown {
        Unknown::Unclear(
            "home-required",
            format!("{}, and nothing here says which", self.several_homes()),
            "use --home <name>, or set one for outside of repositories with tsk home default <name>"
                .into(),
        )
    }

    /// What `ask` says of each Home. One that cannot be read may be the one.
    fn each<T>(
        &self,
        what: &str,
        ask: impl Fn(&Copy) -> Result<T, String>,
    ) -> Result<Vec<(HomeName, T)>, Unknown> {
        let answers = self.copies.iter().map(|copy| {
            let answer = ask(copy).map_err(|why| copy.unreadable(what, &why))?;
            Ok((copy.name.clone(), answer))
        });
        answers.collect()
    }

    /// The one Home that has a project called `name`.
    fn by_name(&self, name: &str) -> Result<HomeName, Unknown> {
        let what = format!("a project called {}", terminal_text(name));
        let found = self.each(&what, |copy| copy.calls_one(name))?;
        let found: Vec<_> = found.into_iter().filter(|(_, has)| *has).collect();
        match found.as_slice() {
            [(only, _)] => Ok(only.clone()),
            [] => Err(Unknown::Unclear(
                UNKNOWN,
                format!("no Home here has {what}, as far as this machine knows"),
                "say which it is for with --home <name>".into(),
            )),
            several => Err(ambiguous(&what, several.iter().map(|(home, _)| home), "")),
        }
    }

    /// The one Home that has the place of `launch`, or `None` where the default one may stand in for
    /// it. One that has that very checkout goes before every one that has a clone of it elsewhere.
    fn by_place(&self, launch: &Launch) -> Result<Option<HomeName>, Unknown> {
        let path = terminal_text(&launch.place.path);
        let claims = self.each(&path, |copy| copy.claim(&launch.place))?;
        let best = claims.iter().map(|(_, claim)| *claim).max();
        let best = best.filter(|best| *best != Claim::No);
        let found: Vec<_> = claims
            .iter()
            .filter(|(_, claim)| Some(*claim) == best)
            .map(|(home, _)| home)
            .collect();
        match found.as_slice() {
            [only] => Ok(Some((*only).clone())),
            [] if launch.in_git || launch.is_unclear => Err(Unknown::Unclear(
                UNKNOWN,
                format!("no Home here has {path}"),
                "say which it is for with --home <name>, which tells that Home of it when you add a task"
                    .into(),
            )),
            [] => Ok(None),
            several => {
                // Neither is told where a clone of both is, until a person says it outright.
                let settles = match best {
                    Some(Claim::Origin) => "; tsk project link <project> <path> --home <name> settles it",
                    _ => "",
                };
                Err(ambiguous(&path, several.iter().copied(), settles))
            }
        }
    }
}

fn ambiguous<'a>(what: &str, homes: impl Iterator<Item = &'a HomeName>, settles: &str) -> Unknown {
    let names: Vec<_> = homes.map(HomeName::as_str).collect();
    Unknown::Unclear(
        "ambiguous-home",
        format!("more than one Home has {what} ({})", names.join(", ")),
        format!("say which it is for with --home <name>{settles}"),
    )
}
