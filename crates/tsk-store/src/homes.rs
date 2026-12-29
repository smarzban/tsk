//! The Homes of one machine. With one that nobody named, its files are in the state directory
//! itself. Named ones have a directory each (`homes/<slot>/`), which is a whole device state
//! directory of its own: credentials, copy, outbox, names, refusal and signing key. `home.json` in
//! the state directory then lists them, in a version that an older tsk refuses to read.
//!
//! Settings of the machine (`config.toml`, `update.json`) stay in the state directory, and say
//! nothing of any Home.
//!
//! Every change is made under the join lock, with a note of it (`homes/pending.json`) written
//! first. `home.json` is replaced in one step and says alone which Homes there are: what the note
//! names is finished or taken back by that, by whoever comes next.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::agents::{is_temp_name, write_secret_bytes};
use crate::backup::with_lock_file_until;
use crate::devices::{
    check_version, read, read_home, with_join_lock, write, write_home, HomeCredentials,
};
use crate::devices::{HOME_FILE, NAMED_VERSION, VERSION};
use crate::domain::EnvId;
use crate::fsperm::ensure_owner_only_dir;
use crate::runner::RUNNER_FILE;
use crate::signing::{OWNER_KEY_FILE, OWNER_KEY_LOCK};
use crate::spool::{self, Unsent, SEND_LOCK_FILE, SPOOL_LOCK_FILE};
use crate::store::TaskStore;

/// Names the Home that every command is for.
pub const HOME_ENV: &str = "TSK_HOME";

/// In the state directory: one directory for each named Home.
pub const HOMES_DIR: &str = "homes";

/// In there: the change that is being made.
const PENDING_FILE: &str = "pending.json";

/// How old a file is that a write to the state directory left behind. A younger one may be under way.
const STALE_AFTER: Duration = Duration::from_secs(60);

/// How long a change waits for commands that use the files it moves. One of them may be waiting for
/// its Home to answer.
const PATIENCE: Duration = Duration::from_secs(90);

const NAME_MAX: usize = 16;

/// Words that commands and files have another meaning for, and names Windows keeps for devices.
const RESERVED: [&str; 10] = [
    "all", "local", "task", "agent", "other", "you", "con", "prn", "aux", "nul",
];

/// What a person calls a Home on this machine.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct HomeName(String);

impl HomeName {
    /// What a name is made of, for whoever typed none.
    pub const RULE: &'static str =
        "a Home's name has 1 to 16 lowercase letters, digits and hyphens, and begins with a letter";

    pub fn parse(text: &str) -> Result<Self, String> {
        let begins = text.starts_with(|first: char| first.is_ascii_lowercase());
        let is_plain =
            |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
        if !begins || text.len() > NAME_MAX || !text.bytes().all(is_plain) {
            return Err(Self::RULE.into());
        }
        if is_reserved(text) {
            return Err(format!(
                "no Home can be called {text}: tsk or Windows uses that word"
            ));
        }
        Ok(Self(text.to_string()))
    }

    /// The name for a Home that nobody named, after the host that its id begins with, which none of
    /// `taken` has.
    fn of_host(home_id: &EnvId, taken: &[&Self]) -> Self {
        let host = home_id.as_str().rsplit_once('-');
        let host = host.map_or("", |(host, _)| host);
        let host = host.trim_start_matches(|first: char| !first.is_ascii_lowercase());
        let host = host.get(..NAME_MAX).unwrap_or(host).trim_end_matches('-');
        let numbered = (2..).map(|n| format!("home-{n}"));
        let names = [host.to_string(), "home".to_string()].into_iter();
        names
            .chain(numbered)
            .filter_map(|name| Self::parse(&name).ok())
            .find(|name| !taken.contains(&name))
            .expect("the numbers do not end")
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn is_reserved(name: &str) -> bool {
    let port = ["com", "lpt"]
        .iter()
        .find_map(|port| name.strip_prefix(port));
    RESERVED.contains(&name) || port.is_some_and(|n| matches!(n.as_bytes(), [b'1'..=b'9']))
}

impl std::fmt::Display for HomeName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for HomeName {
    type Error = String;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::parse(&text)
    }
}

impl From<HomeName> for String {
    fn from(name: HomeName) -> Self {
        name.0
    }
}

/// The Home that this process is told to work with, whatever that is.
pub fn pinned() -> Option<String> {
    let name = std::env::var_os(HOME_ENV)?;
    Some(name.to_string_lossy().into_owned()).filter(|name| !name.is_empty())
}

/// Why nothing was changed, or found.
#[derive(Debug)]
pub enum HomesError {
    Refused {
        code: &'static str,
        message: String,
    },
    /// There is a board in the state directory.
    HasBoard,
    Io(io::Error),
}

impl From<io::Error> for HomesError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

fn refused(code: &'static str, message: impl Into<String>) -> HomesError {
    HomesError::Refused {
        code,
        message: message.into(),
    }
}

/// One named Home, as `home.json` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HomeSlot {
    pub name: HomeName,
    /// Its directory. It keeps that whatever it is called.
    pub slot: Uuid,
    pub home_id: EnvId,
}

/// `home.json` of a machine with named Homes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registry {
    version: u32,
    pub default: Option<HomeName>,
    pub homes: Vec<HomeSlot>,
}

impl Registry {
    fn new() -> Self {
        Self {
            version: NAMED_VERSION,
            default: None,
            homes: Vec::new(),
        }
    }

    pub fn find(&self, name: &str) -> Option<&HomeSlot> {
        self.homes.iter().find(|home| home.name.as_str() == name)
    }

    /// What they are called, for people.
    pub fn names(&self) -> String {
        let names: Vec<&str> = self.homes.iter().map(|home| home.name.as_str()).collect();
        names.join(", ")
    }

    /// Why nothing is found by `name`.
    pub fn unknown(&self, name: &str) -> HomesError {
        let name = crate::text::terminal_text(name);
        let names = self.names();
        refused(
            "unknown-home",
            format!("no Home here is called {name}; there is {names}"),
        )
    }

    /// Whether each Home can be told from the others, by its name and its directory, and none is there
    /// twice.
    fn is_sound(&self) -> bool {
        let alone = |home: &HomeSlot| {
            let same = |other: &&HomeSlot| {
                other.name == home.name || other.slot == home.slot || other.home_id == home.home_id
            };
            self.homes.iter().filter(same).count() == 1
        };
        let default = self.default.as_ref();
        !self.homes.is_empty()
            && self.homes.iter().all(alone)
            && default.is_none_or(|name| self.find(name.as_str()).is_some())
    }
}

/// What the state directory of a machine says of its Homes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Paired {
    /// It has joined none: there is a board of its own, or nothing yet.
    No,
    /// It has one, which nobody named. Its files are in the state directory itself.
    Unnamed(Box<HomeCredentials>),
    Named(Registry),
}

/// The Home a command works with, and where its files are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedHome {
    /// `None` for one that nobody named.
    pub name: Option<HomeName>,
    /// Where the settings of this machine are.
    pub machine_dir: PathBuf,
    /// Where everything of this Home is, its signing key too.
    pub home_dir: PathBuf,
    pub credentials: HomeCredentials,
}

/// What `home.json` begins with, whichever kind it is.
#[derive(Deserialize)]
struct Head {
    version: u32,
}

/// `homes/pending.json`: the change to the Homes that is under way.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    version: u32,
    change: Change,
}

/// What is under way. Each says by itself what a crash in the middle of it leaves to be done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
enum Change {
    /// The Home that had no name moves from the state directory to `slot`.
    Name { slot: Uuid },
    /// A new Home gets `slot`.
    Join { slot: Uuid },
    /// The Home in `slot` goes. It begins with the end of its `home.json`: whoever still works with
    /// that Home finds that it has none, and keeps nothing more there.
    Forget { slot: Uuid },
    /// Another Home, in `new`, gets the name of the one in `old`, which goes the same way.
    Replace { old: Uuid, new: Uuid },
}

/// Whether the files in `state_dir` are those of a machine that works on other machines' boards. No
/// board is ever made beside them. One that cannot be read counts as such.
pub(crate) fn is_joined_dir(state_dir: &Path) -> bool {
    state_dir.join(HOME_FILE).symlink_metadata().is_ok() || has_slots(state_dir)
}

/// Whether the files in `state_dir` are those of a machine whose Homes have names.
pub(crate) fn has_named_homes(state_dir: &Path) -> bool {
    let head = read::<Head>(state_dir, HOME_FILE).ok().flatten();
    head.is_some_and(|head| head.version == NAMED_VERSION) || has_slots(state_dir)
}

/// Whether `homes/` has a directory with anything in it. Locks alone are nothing: a command that was
/// running while its Home was forgotten may leave them. Nor is a file beside the directories: a write
/// that was cut short leaves one.
fn has_slots(state_dir: &Path) -> bool {
    let is_kept = |entry: io::Result<fs::DirEntry>| {
        entry.map_or(true, |entry| {
            !entry.file_name().to_string_lossy().ends_with(".lock")
        })
    };
    let holds = |entry: io::Result<fs::DirEntry>| {
        entry.map_or(true, |entry| match entry.file_type() {
            Ok(kind) if kind.is_file() => false,
            _ => fs::read_dir(entry.path()).map_or(true, |mut files| files.any(is_kept)),
        })
    };
    let homes = state_dir.join(HOMES_DIR);
    if fs::metadata(&homes).is_ok_and(|homes| homes.is_file()) {
        return false;
    }
    match fs::read_dir(homes) {
        Ok(mut entries) => entries.any(holds),
        Err(error) => error.kind() != io::ErrorKind::NotFound,
    }
}

/// Fail where `state_dir` is not that of a machine but the directory of one of its named Homes: a
/// machine in there would have Homes inside of a Home, which goes with it.
fn check_is_machine_dir(state_dir: &Path) -> Result<(), HomesError> {
    let real = fs::canonicalize(state_dir).unwrap_or_else(|_| state_dir.to_path_buf());
    let homes = real.parent();
    let is_slot = homes.and_then(Path::file_name) == Some(HOMES_DIR.as_ref())
        && real
            .file_name()
            .is_some_and(|name| Uuid::parse_str(&name.to_string_lossy()).is_ok());
    let Some(machine) = homes.and_then(Path::parent).filter(|_| is_slot) else {
        return Ok(());
    };
    let head = read::<Head>(machine, HOME_FILE).ok().flatten();
    let is_listed = head.is_some_and(|head| head.version == NAMED_VERSION);
    match is_listed || homes.is_some_and(|homes| homes.join(PENDING_FILE).exists()) {
        false => Ok(()),
        true => Err(refused(
            "inside-a-home",
            format!(
                "that is where a named Home is kept; the state directory of this machine is {}",
                machine.display()
            ),
        )),
    }
}

/// Between two steps of a change. A test ends the process there, as far as the files can tell.
#[cfg(not(test))]
fn step(_: &'static str) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
use tests::step;

/// Have the entries of `dir` on the disk before anything names them. Elsewhere the system does not
/// offer that, and [`crate::fsperm::replace_file`] writes through.
fn sync_entries(dir: &Path) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    crate::fsperm::sync_dir(dir)?;
    #[cfg(test)]
    tests::synced(dir);
    let _ = dir;
    Ok(())
}

/// The state directory of a machine that may have joined Homes.
#[derive(Debug, Clone)]
pub struct ClientRoot {
    dir: PathBuf,
}

impl ClientRoot {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn homes_dir(&self) -> PathBuf {
        self.dir.join(HOMES_DIR)
    }

    /// Where everything of the Home in `slot` is.
    pub fn slot_dir(&self, slot: Uuid) -> PathBuf {
        self.homes_dir().join(slot.to_string())
    }

    /// What this machine has joined. A change that was cut short is settled first.
    pub fn paired(&self) -> Result<Paired, HomesError> {
        let pending = self.homes_dir().join(PENDING_FILE);
        if pending.symlink_metadata().is_ok() {
            // Whoever holds the lock makes that change now, and `home.json` is whole at any time.
            let _ = with_join_lock(&self.dir, || LockedRoot(self).settle());
        }
        self.read()
    }

    fn read(&self) -> Result<Paired, HomesError> {
        let Some(head) = read::<Head>(&self.dir, HOME_FILE)? else {
            return match has_slots(&self.dir) {
                false => Ok(Paired::No),
                // Opening an empty board here would hide them.
                true => Err(io::Error::other(format!(
                    "{HOME_FILE} is missing beside {HOMES_DIR}, which has the files of the Homes this machine joined; run it again if tsk join was running, else put {HOME_FILE} back"
                ))
                .into()),
            };
        };
        if head.version != NAMED_VERSION {
            let home = read_home(&self.dir)?;
            return Ok(home.map_or(Paired::No, |home| Paired::Unnamed(Box::new(home))));
        }
        Ok(Paired::Named(self.list()?))
    }

    /// The list of named Homes, where `home.json` is one.
    fn list(&self) -> io::Result<Registry> {
        let registry = read::<Registry>(&self.dir, HOME_FILE)?.filter(Registry::is_sound);
        registry.ok_or_else(|| {
            io::Error::other(format!(
                "{HOME_FILE} does not list the Homes as tsk writes it"
            ))
        })
    }

    /// Whether this machine works on other machines' boards, whichever.
    pub fn is_joined(&self) -> Result<bool, HomesError> {
        Ok(self.paired()? != Paired::No)
    }

    /// The Home to work with: the one that `pin` names, else the only one. `None` when this machine
    /// has joined none. Which of several it is, is never guessed here: that takes what each of them
    /// knows of the directory that a command is given in.
    pub fn resolve(&self, pin: Option<&str>) -> Result<Option<ResolvedHome>, HomesError> {
        let not_here = |name: &str, why: &str| {
            let name = crate::text::terminal_text(name);
            refused("unknown-home", format!("{HOME_ENV} is {name}, and {why}"))
        };
        let registry = match (self.paired()?, pin) {
            (Paired::No, None) => return Ok(None),
            (Paired::No, Some(name)) => {
                return Err(not_here(name, "this machine has joined no Home"));
            }
            (Paired::Unnamed(credentials), None) => {
                return Ok(Some(ResolvedHome {
                    name: None,
                    machine_dir: self.dir.clone(),
                    home_dir: self.dir.clone(),
                    credentials: *credentials,
                }));
            }
            (Paired::Unnamed(_), Some(name)) => {
                let why = "the Home of this machine has no name; tsk home name gives it one";
                return Err(not_here(name, why));
            }
            (Paired::Named(registry), _) => registry,
        };
        let home = match (pin, registry.homes.as_slice()) {
            (Some(name), _) => registry
                .find(name)
                .ok_or_else(|| not_here(name, &format!("this machine has {}", registry.names())))?,
            (None, [only]) => only,
            (None, _) => {
                return Err(refused(
                    "home-required",
                    format!(
                        "this machine has several Homes ({}); say which with {HOME_ENV}=<name>",
                        registry.names()
                    ),
                ));
            }
        };
        self.at(home).map(Some)
    }

    /// `home`, with what is in its directory.
    pub fn at(&self, home: &HomeSlot) -> Result<ResolvedHome, HomesError> {
        let home_dir = self.slot_dir(home.slot);
        let credentials = read_home(&home_dir)?.ok_or_else(|| {
            io::Error::other(format!("{HOME_FILE} of the Home {} is missing", home.name))
        })?;
        // Its copy and its key would be used for whichever Home these lead to.
        if credentials.home_id != home.home_id {
            return Err(io::Error::other(format!(
                "{HOME_FILE} of the Home {} is of another Home than the one listed; tsk join --home {0} --replace pairs it anew",
                home.name
            ))
            .into());
        }
        Ok(ResolvedHome {
            name: Some(home.name.clone()),
            machine_dir: self.dir.clone(),
            home_dir,
            credentials,
        })
    }

    /// Fail in the directory of one named Home, which is not that of a machine.
    pub fn check_is_machine_dir(&self) -> Result<(), HomesError> {
        check_is_machine_dir(&self.dir)
    }

    /// Run `body` as the only one that changes the Homes of this machine, or fail at once while
    /// another does. What was cut short before is settled first.
    pub fn locked<T, E: From<HomesError>>(
        &self,
        body: impl FnOnce(&LockedRoot<'_>) -> Result<T, E>,
    ) -> Result<T, E> {
        self.check_is_machine_dir()?;
        let root = LockedRoot(self);
        let done = with_join_lock(&self.dir, || {
            root.settle().map_err(HomesError::from)?;
            body(&root)
        });
        done.map_err(|error| match error.kind() {
            io::ErrorKind::WouldBlock => {
                refused("busy", "another tsk join is running on this machine")
            }
            _ => HomesError::Io(error),
        })?
    }
}

/// Where a Home is kept that this machine joins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// In the state directory itself, without a name.
    Unnamed,
    /// In the place of the named Home that is there.
    Named(HomeSlot),
    /// Beside the others, by this name.
    New(HomeName),
}

/// [`ClientRoot`], while nobody else changes its Homes.
pub struct LockedRoot<'a>(&'a ClientRoot);

impl LockedRoot<'_> {
    pub fn dir(&self) -> &Path {
        self.0.dir()
    }

    pub fn slot_dir(&self, slot: Uuid) -> PathBuf {
        self.0.slot_dir(slot)
    }

    pub fn paired(&self) -> Result<Paired, HomesError> {
        self.0.read()
    }

    fn registry(&self) -> Result<Registry, HomesError> {
        match self.paired()? {
            Paired::Named(registry) => Ok(registry),
            Paired::No => Err(not_joined()),
            Paired::Unnamed(_) => Err(refused(
                "unknown-home",
                "the Home of this machine has no name; tsk home name gives it one",
            )),
        }
    }

    /// The Homes this machine has, each with what it is called.
    pub fn known(&self) -> Result<Vec<(Option<HomeName>, HomeCredentials)>, HomesError> {
        self.known_but(None)
    }

    /// The same without the one in the slot `but`, whose files are not looked at.
    fn known_but(
        &self,
        but: Option<Uuid>,
    ) -> Result<Vec<(Option<HomeName>, HomeCredentials)>, HomesError> {
        let registry = match self.paired()? {
            Paired::No => return Ok(Vec::new()),
            Paired::Unnamed(home) => return Ok(vec![(None, *home)]),
            Paired::Named(registry) => registry,
        };
        let others = registry.homes.iter().filter(|home| Some(home.slot) != but);
        others
            .map(|home| self.0.at(home))
            .map(|home| home.map(|home| (home.name, home.credentials)))
            .collect()
    }

    /// Whether the Homes of this machine may have names. One that runs agents has one Home, whose
    /// approvals and dispatches are of that.
    pub fn may_have_names(&self) -> Result<(), HomesError> {
        match self.0.dir.join(RUNNER_FILE).symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
            Ok(_) => Err(refused(
                "runner-enrolled",
                format!(
                    "this machine runs agents for its Home, and one that does has no other Home and no name for it; end that on Home with tsk serve revoke <device> --runner, then remove {RUNNER_FILE} here"
                ),
            )),
        }
    }

    /// Keep `credentials` as `target` says, unless a board was made here meanwhile. Gives back what
    /// the Home without a name is called by now, when this took one.
    pub fn keep(
        &self,
        target: &Target,
        credentials: &HomeCredentials,
    ) -> Result<Option<HomeName>, HomesError> {
        self.while_there_is_no_board(|| match target {
            Target::Unnamed => {
                write_home(&self.0.dir, credentials)?;
                Ok(None)
            }
            Target::Named(home) => {
                self.is_new(credentials, Some(home.slot))?;
                match self.is_of(home, credentials) {
                    true => write_home(&self.0.slot_dir(home.slot), credentials)?,
                    false => self.replace(home, credentials)?,
                }
                Ok(None)
            }
            Target::New(name) => self.add(name, credentials),
        })
    }

    /// Whether what is kept of `home` is certainly of the Home that `credentials` are for. Its copy,
    /// and the key that the owner signs with for it, are for no other.
    fn is_of(&self, home: &HomeSlot, credentials: &HomeCredentials) -> bool {
        let kept = self.0.at(home);
        kept.is_ok_and(|kept| kept.credentials.home_id == credentials.home_id)
    }

    /// Whether a pairing in the place of `home` would be refused whichever Home it is with: its files do
    /// not say which it was, and changes wait there.
    pub fn may_replace(&self, home: &HomeSlot) -> Result<(), HomesError> {
        let dir = self.0.slot_dir(home.slot);
        match self.0.at(home) {
            Err(_) if dir.is_dir() => nothing_waits(home.name.as_str(), &dir),
            _ => Ok(()),
        }
    }

    /// Give the name of `home` to the Home of `credentials`, with a directory of its own. Nothing that is
    /// kept of the one before gets there.
    fn replace(&self, home: &HomeSlot, credentials: &HomeCredentials) -> Result<(), HomesError> {
        let (old, new) = (home.slot, Uuid::new_v4());
        let dir = self.0.slot_dir(old);
        self.while_unused(&dir, || {
            nothing_waits(home.name.as_str(), &dir)?;
            self.note(Change::Replace { old, new })?;
            self.fill_slot(new, credentials)?;
            self.close(old)?;
            self.put_in_place(old, new, credentials)?;
            Ok(())
        })?;
        step("released")?;
        self.settle()?;
        Ok(())
    }

    fn put_in_place(&self, old: Uuid, new: Uuid, credentials: &HomeCredentials) -> io::Result<()> {
        let mut registry = self.0.list()?;
        for home in registry.homes.iter_mut().filter(|home| home.slot == old) {
            home.slot = new;
            home.home_id = credentials.home_id.clone();
        }
        self.write(&registry)?;
        step("listed")
    }

    fn add(
        &self,
        name: &HomeName,
        credentials: &HomeCredentials,
    ) -> Result<Option<HomeName>, HomesError> {
        self.may_have_names()?;
        self.is_new(credentials, None)?;
        let (mut registry, named) = match self.paired()? {
            Paired::No => (Registry::new(), None),
            Paired::Named(registry) => (registry, None),
            Paired::Unnamed(home) => {
                let named = HomeName::of_host(&home.home_id, &[name]);
                (self.give_name(&named, &home)?, Some(named))
            }
        };
        if registry.find(name.as_str()).is_some() {
            return Err(name_is_taken(name));
        }
        let slot = Uuid::new_v4();
        self.note(Change::Join { slot })?;
        self.fill_slot(slot, credentials)?;
        registry.homes.push(HomeSlot {
            name: name.clone(),
            slot,
            home_id: credentials.home_id.clone(),
        });
        self.write(&registry)?;
        step("listed")?;
        self.settle()?;
        Ok(named)
    }

    /// Whether `credentials` are of a Home that no other here is, but for the one in the slot `but`.
    fn is_new(&self, credentials: &HomeCredentials, but: Option<Uuid>) -> Result<(), HomesError> {
        let mut others = self.known_but(but)?.into_iter();
        match others.find(|(_, home)| home.home_id == credentials.home_id) {
            None => Ok(()),
            Some((name, _)) => Err(is_known(name.as_ref())),
        }
    }

    /// Call the Home that has no name `name`.
    pub fn name(&self, name: &HomeName) -> Result<(), HomesError> {
        self.may_have_names()?;
        match self.paired()? {
            Paired::No => Err(not_joined()),
            Paired::Named(registry) => Err(refused(
                "has-a-name",
                format!(
                    "every Home here has a name ({}); tsk home rename <old> <new> changes one",
                    registry.names()
                ),
            )),
            Paired::Unnamed(home) => self
                .while_there_is_no_board(|| self.give_name(name, &home))
                .map(drop),
        }
    }

    /// Move all that belongs to `home` from the state directory to one of its own. The files are
    /// copied first, and are what counts there until `home.json` lists the copy.
    fn give_name(&self, name: &HomeName, home: &HomeCredentials) -> Result<Registry, HomesError> {
        let dir = &self.0.dir;
        self.while_unused(dir, || {
            let slot = Uuid::new_v4();
            self.note(Change::Name { slot })?;
            let to = self.make_slot(slot)?;
            for file in taken_over(dir)? {
                write_secret_bytes(&to, &file, &fs::read(dir.join(&file))?)?;
                step("copied")?;
            }
            self.fill_slot(slot, home)?;
            let mut registry = Registry::new();
            registry.homes.push(HomeSlot {
                name: name.clone(),
                slot,
                home_id: home.home_id.clone(),
            });
            self.write(&registry)?;
            step("listed")?;
            self.settle()?;
            Ok(registry)
        })
    }

    /// Run `body` while no other process reads or changes what is kept in `dir`, in the order in
    /// which those take the locks.
    fn while_unused<T>(
        &self,
        dir: &Path,
        body: impl FnOnce() -> Result<T, HomesError>,
    ) -> Result<T, HomesError> {
        let until = Instant::now() + PATIENCE;
        let done = with_lock_file_until(dir, SEND_LOCK_FILE, until, || {
            with_lock_file_until(dir, SPOOL_LOCK_FILE, until, || {
                with_lock_file_until(dir, OWNER_KEY_LOCK, until, || Ok(body()))
            })
        });
        done.map_err(|error| match error.kind() {
            io::ErrorKind::TimedOut => refused(
                "busy",
                "another tsk is sending changes to that Home; try again",
            ),
            _ => HomesError::Io(error),
        })?
    }

    /// Run `body` if there is no board in the state directory, and let none be made meanwhile.
    fn while_there_is_no_board<T>(
        &self,
        body: impl FnOnce() -> Result<T, HomesError>,
    ) -> Result<T, HomesError> {
        let store = TaskStore::new(&self.0.dir);
        let done = store.while_there_is_no_board(|| Ok(body()))?;
        done.unwrap_or(Err(HomesError::HasBoard))
    }

    pub fn rename(&self, old: &str, new: &HomeName) -> Result<(), HomesError> {
        let mut registry = self.registry()?;
        let slot = registry
            .find(old)
            .ok_or_else(|| registry.unknown(old))?
            .slot;
        if registry
            .find(new.as_str())
            .is_some_and(|home| home.slot != slot)
        {
            return Err(name_is_taken(new));
        }
        if registry
            .default
            .as_ref()
            .is_some_and(|name| name.as_str() == old)
        {
            registry.default = Some(new.clone());
        }
        for home in registry.homes.iter_mut().filter(|home| home.slot == slot) {
            home.name = new.clone();
        }
        Ok(self.write(&registry)?)
    }

    /// Make the Home called `name` the default one, or none.
    pub fn set_default(&self, name: Option<&str>) -> Result<(), HomesError> {
        let mut registry = self.registry()?;
        registry.default = match name {
            None => None,
            Some(name) => {
                let home = registry.find(name).ok_or_else(|| registry.unknown(name))?;
                Some(home.name.clone())
            }
        };
        Ok(self.write(&registry)?)
    }

    /// Remove all that is kept of the Home called `name`, unless changes wait there that are nowhere
    /// else. Gives back what Home calls this device, when that can still be read.
    pub fn forget(&self, name: &str) -> Result<Option<String>, HomesError> {
        let registry = self.registry()?;
        let home = registry.find(name).ok_or_else(|| registry.unknown(name))?;
        let (slot, dir) = (home.slot, self.0.slot_dir(home.slot));
        let device = read_home(&dir).ok().flatten().map(|home| home.name);
        self.while_unused(&dir, || {
            nothing_waits(name, &dir)?;
            self.note(Change::Forget { slot })?;
            self.close(slot)?;
            self.unlist(slot)?;
            Ok(())
        })?;
        step("released")?;
        // Only now: Windows removes no directory that has an open lock in it.
        self.settle()?;
        Ok(device)
    }

    /// Take its credentials from `slot`, while nobody uses it. From then on whoever waited for its locks,
    /// or comes later, finds no Home there and keeps nothing.
    fn close(&self, slot: Uuid) -> io::Result<()> {
        let dir = self.0.slot_dir(slot);
        remove_if_there(&dir.join(HOME_FILE))?;
        sync_entries(&dir)?;
        step("closed")
    }

    fn is_closed(&self, slot: Uuid) -> bool {
        let home = self.0.slot_dir(slot).join(HOME_FILE).symlink_metadata();
        home.is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
    }

    /// Have `home.json` list `slot` no more. It goes with the last one.
    fn unlist(&self, slot: Uuid) -> io::Result<()> {
        let mut registry = self.0.list()?;
        let default = registry.default.take();
        registry.homes.retain(|home| home.slot != slot);
        registry.default = default.filter(|name| registry.find(name.as_str()).is_some());
        match registry.homes.is_empty() {
            true => {
                remove_if_there(&self.0.dir.join(HOME_FILE))?;
                sync_entries(&self.0.dir)?;
            }
            false => self.write(&registry)?,
        }
        step("listed")
    }

    fn write(&self, registry: &Registry) -> io::Result<()> {
        write(&self.0.dir, HOME_FILE, registry)
    }

    fn make_slot(&self, slot: Uuid) -> io::Result<PathBuf> {
        let dir = self.0.slot_dir(slot);
        ensure_owner_only_dir(&dir)?;
        Ok(dir)
    }

    /// Write `credentials` to `slot`, as the last of its files, and have all of it on the disk: what is
    /// listed after that is there whatever happens.
    fn fill_slot(&self, slot: Uuid, credentials: &HomeCredentials) -> io::Result<()> {
        write_home(&self.make_slot(slot)?, credentials)?;
        self.sync_homes()?;
        step("filled")
    }

    /// Have the entry of each slot on the disk, and that of `homes/` itself.
    fn sync_homes(&self) -> io::Result<()> {
        sync_entries(&self.0.homes_dir())?;
        sync_entries(&self.0.dir)
    }

    fn remove_slot(&self, slot: Uuid) -> io::Result<()> {
        let mut tries = 0;
        loop {
            match fs::remove_dir_all(self.0.slot_dir(slot)) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                // Whoever comes too late takes a lock there, looks for the Home and goes again.
                Err(_) if tries < 10 => std::thread::sleep(Duration::from_millis(20)),
                done => return done,
            }
            tries += 1;
        }
    }

    fn note(&self, change: Change) -> io::Result<()> {
        let homes = self.0.homes_dir();
        ensure_owner_only_dir(&homes)?;
        let version = VERSION;
        write(&homes, PENDING_FILE, &Pending { version, change })?;
        step("noted")
    }

    /// Finish the change that was noted, or take it back: whichever the files say it is. Where they say
    /// neither, nothing is removed and the note stays.
    fn settle(&self) -> io::Result<()> {
        let homes = self.0.homes_dir();
        sweep(&self.0.dir, Some(STALE_AFTER));
        // Only whoever has the lock writes there, so whoever began one of these is gone.
        sweep(&homes, None);
        if !homes.is_dir() {
            return Ok(());
        }
        let Some(pending) = read::<Pending>(&homes, PENDING_FILE)? else {
            return Ok(());
        };
        check_version(PENDING_FILE, pending.version)?;
        let registry = match read::<Head>(&self.0.dir, HOME_FILE)?.map(|head| head.version) {
            Some(NAMED_VERSION) => Some(self.0.list()?),
            Some(VERSION) | None => None,
            // Of a newer tsk, which may list what this one would remove.
            Some(newer) => return check_version(HOME_FILE, newer),
        };
        let is_unnamed = registry.is_none() && self.0.dir.join(HOME_FILE).try_exists()?;
        let lists = |slot| {
            let mut homes = registry.iter().flat_map(|registry| &registry.homes);
            homes.any(|home| home.slot == slot)
        };
        match pending.change {
            Change::Name { slot } if lists(slot) => {
                for file in taken_over(&self.0.dir)? {
                    fs::remove_file(self.0.dir.join(file))?;
                }
            }
            Change::Name { slot } if is_unnamed => self.remove_slot(slot)?,
            // The copy may be all that is left of that Home.
            Change::Name { .. } => return Ok(()),
            Change::Join { slot } if lists(slot) => {}
            Change::Join { slot } => self.remove_slot(slot)?,
            // It never began, and changes may have been made since.
            Change::Forget { slot } if lists(slot) && !self.is_closed(slot) => {}
            // Nor does anything say that it did. A list without that Home would: it is closed before.
            Change::Forget { slot } if registry.is_none() && !self.is_closed(slot) => return Ok(()),
            Change::Forget { slot } => {
                if lists(slot) {
                    self.unlist(slot)?;
                }
                self.remove_slot(slot)?;
            }
            Change::Replace { old, new } if lists(new) && !lists(old) => self.remove_slot(old)?,
            Change::Replace { old, new } if lists(old) && !lists(new) => {
                match read_home(&self.0.slot_dir(new))?.filter(|_| self.is_closed(old)) {
                    Some(home) => {
                        // Whoever wrote it may have been cut off before this.
                        self.sync_homes()?;
                        self.put_in_place(old, new, &home)?;
                        self.remove_slot(old)?;
                    }
                    None => self.remove_slot(new)?,
                }
            }
            // No replacement leaves both on the list, or neither: the note is damaged, or of before.
            Change::Replace { .. } => return Ok(()),
        }
        fs::remove_file(homes.join(PENDING_FILE))?;
        // It is empty after the last one, and not before.
        let _ = fs::remove_dir(&homes);
        Ok(())
    }
}

/// Remove what writes to `dir` that were cut short left there: each, or those older than `age`, where
/// others may be writing now.
fn sweep(dir: &Path, age: Option<Duration>) {
    for file in fs::read_dir(dir).into_iter().flatten().flatten() {
        if !is_temp_name(&file.file_name().to_string_lossy()) {
            continue;
        }
        let modified = file.metadata().and_then(|file| file.modified());
        let since = modified.ok().and_then(|at| at.elapsed().ok());
        if age.is_none_or(|age| since.is_some_and(|since| since > age)) {
            let _ = fs::remove_file(file.path());
        }
    }
}

fn remove_if_there(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Fail when `dir`, of the Home called `name`, has changes that are nowhere else.
fn nothing_waits(name: &str, dir: &Path) -> Result<(), HomesError> {
    match spool::unsent(dir)?.first() {
        Some(unsent) => Err(still_waits(name, dir, unsent)),
        None => Ok(()),
    }
}

/// The files in `dir` that belong to a Home, but for its credentials and the locks.
fn taken_over(dir: &Path) -> io::Result<Vec<String>> {
    let mut files = Vec::new();
    for file in fs::read_dir(dir)? {
        let file = file?;
        let name = file.file_name().to_string_lossy().into_owned();
        let is_ours = name == OWNER_KEY_FILE || spool::is_kept_of_a_home(&name);
        // A directory is none of tsk's, whatever it is called.
        if is_ours && fs::metadata(file.path())?.is_file() {
            files.push(name);
        }
    }
    Ok(files)
}

fn not_joined() -> HomesError {
    refused(
        "not-joined",
        "this machine works on no other machine's board; tsk join pairs it with one first",
    )
}

fn name_is_taken(name: &HomeName) -> HomesError {
    refused(
        "home-exists",
        format!("a Home here is called {name} already"),
    )
}

/// This machine has that Home, by the name `name` if by any.
pub fn is_known(name: Option<&HomeName>) -> HomesError {
    refused(
        "home-exists",
        match name {
            Some(name) => format!("this machine has that Home already, and calls it {name}"),
            None => "this machine has that Home already; tsk home name gives it a name".into(),
        },
    )
}

fn still_waits(name: &str, dir: &Path, unsent: &Unsent) -> HomesError {
    let file = dir.join(&unsent.file);
    let file = file.display();
    let counted = |changes: &usize| match changes {
        1 => "1 change".to_string(),
        changes => format!("{changes} changes"),
    };
    let why = match &unsent.changes {
        Ok(changes) if unsent.is_set_aside => format!(
            "{} from an earlier pairing only in {file}; move that away first",
            counted(changes)
        ),
        Ok(changes) => format!(
            "{} not sent yet; tsk sync with {HOME_ENV}={name} sends what waits",
            counted(changes)
        ),
        Err(why) => format!("{file} cannot be read ({why}); move it away first"),
    };
    refused("changes-waiting", why)
}

#[cfg(test)]
mod tests;
