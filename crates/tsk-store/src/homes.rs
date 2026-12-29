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

use crate::agents::{write_secret_bytes, CONFIG_TEMP_PREFIX};
use crate::backup::with_lock_file_until;
use crate::devices::{read, read_home, with_join_lock, write, write_home, HomeCredentials};
use crate::devices::{HOME_FILE, NAMED_VERSION, VERSION};
use crate::domain::EnvId;
use crate::fsperm::ensure_private_dir;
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

    fn names(&self) -> String {
        let names: Vec<&str> = self.homes.iter().map(|home| home.name.as_str()).collect();
        names.join(", ")
    }

    fn unknown(&self, name: &str) -> HomesError {
        let name = crate::text::terminal_text(name);
        let names = self.names();
        refused(
            "unknown-home",
            format!("no Home here is called {name}; there is {names}"),
        )
    }

    /// Whether each Home can be told from the others, by its name and by its directory.
    fn is_sound(&self) -> bool {
        let alone = |home: &HomeSlot| {
            let same = |other: &&HomeSlot| other.name == home.name || other.slot == home.slot;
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

/// A change to the Homes that is under way.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    version: u32,
    /// The directory that is made or removed.
    slot: Uuid,
    /// It takes over the files of the Home that had no name.
    takes_over: bool,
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
    match fs::read_dir(state_dir.join(HOMES_DIR)) {
        Ok(mut entries) => entries.any(holds),
        Err(error) => error.kind() != io::ErrorKind::NotFound,
    }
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
        if self.homes_dir().join(PENDING_FILE).try_exists()? {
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
        let registry = read::<Registry>(&self.dir, HOME_FILE)?.filter(Registry::is_sound);
        let registry = registry.ok_or_else(|| {
            io::Error::other(format!(
                "{HOME_FILE} does not list the Homes as tsk writes it"
            ))
        })?;
        Ok(Paired::Named(registry))
    }

    /// Whether this machine works on other machines' boards, whichever.
    pub fn is_joined(&self) -> Result<bool, HomesError> {
        Ok(self.paired()? != Paired::No)
    }

    /// The Home to work with: the one that `pin` names, else the only one. `None` when this machine
    /// has joined none. Which of several it is, is never guessed, nor is it the default one yet: a
    /// new task would tell that Home of a repository that belongs to another.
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
        Ok(ResolvedHome {
            name: Some(home.name.clone()),
            machine_dir: self.dir.clone(),
            home_dir,
            credentials,
        })
    }

    /// Run `body` as the only one that changes the Homes of this machine, or fail at once while
    /// another does. What was cut short before is settled first.
    pub fn locked<T, E: From<HomesError>>(
        &self,
        body: impl FnOnce(&LockedRoot<'_>) -> Result<T, E>,
    ) -> Result<T, E> {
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
                self.note(home.slot, false)?;
                write_home(&self.0.slot_dir(home.slot), credentials)?;
                self.settle()?;
                Ok(None)
            }
            Target::New(name) => self.add(name, credentials),
        })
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
        self.note(slot, false)?;
        write_home(&self.make_slot(slot)?, credentials)?;
        registry.homes.push(HomeSlot {
            name: name.clone(),
            slot,
            home_id: credentials.home_id.clone(),
        });
        self.write(&registry)?;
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
            self.note(slot, true)?;
            let to = self.make_slot(slot)?;
            for file in taken_over(dir)? {
                write_secret_bytes(&to, &file, &fs::read(dir.join(&file))?)?;
            }
            write_home(&to, home)?;
            let mut registry = Registry::new();
            registry.homes.push(HomeSlot {
                name: name.clone(),
                slot,
                home_id: home.home_id.clone(),
            });
            self.write(&registry)?;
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
        let mut registry = self.registry()?;
        let home = registry.find(name).ok_or_else(|| registry.unknown(name))?;
        let (slot, dir) = (home.slot, self.0.slot_dir(home.slot));
        let device = read_home(&dir).ok().flatten().map(|home| home.name);
        self.while_unused(&dir, || {
            if let Some(unsent) = spool::unsent(&dir)?.first() {
                return Err(still_waits(name, &dir, unsent));
            }
            self.note(slot, false)?;
            registry.homes.retain(|home| home.slot != slot);
            if registry
                .default
                .as_ref()
                .is_some_and(|known| known.as_str() == name)
            {
                registry.default = None;
            }
            match registry.homes.is_empty() {
                true => fs::remove_file(self.0.dir.join(HOME_FILE))?,
                false => self.write(&registry)?,
            }
            Ok(())
        })?;
        // Only now: Windows removes no directory that has an open lock in it.
        self.settle()?;
        Ok(device)
    }

    fn write(&self, registry: &Registry) -> io::Result<()> {
        write(&self.0.dir, HOME_FILE, registry)
    }

    fn make_slot(&self, slot: Uuid) -> io::Result<PathBuf> {
        let dir = self.0.slot_dir(slot);
        ensure_private_dir(&dir)?;
        Ok(dir)
    }

    fn note(&self, slot: Uuid, takes_over: bool) -> io::Result<()> {
        let homes = self.0.homes_dir();
        ensure_private_dir(&homes)?;
        let pending = Pending {
            version: VERSION,
            slot,
            takes_over,
        };
        write(&homes, PENDING_FILE, &pending)
    }

    /// Finish the change that was noted, or take it back: whichever `home.json` says it is.
    fn settle(&self) -> io::Result<()> {
        let homes = self.0.homes_dir();
        // Only whoever has the lock writes there, so whoever began one of these is gone.
        for file in fs::read_dir(&homes).into_iter().flatten().flatten() {
            let name = file.file_name();
            if name.to_string_lossy().starts_with(CONFIG_TEMP_PREFIX) {
                let _ = fs::remove_file(file.path());
            }
        }
        let Some(pending) = read::<Pending>(&homes, PENDING_FILE)? else {
            return Ok(());
        };
        crate::devices::check_version(PENDING_FILE, pending.version)?;
        let slot = self.0.slot_dir(pending.slot);
        let registry = match read::<Head>(&self.0.dir, HOME_FILE)? {
            Some(Head { version }) if version == NAMED_VERSION => {
                read::<Registry>(&self.0.dir, HOME_FILE)?
            }
            // The copy may be all that is left of that Home.
            None if pending.takes_over => return Ok(()),
            _ => None,
        };
        let listed = registry.filter(|known| known.homes.iter().any(|it| it.slot == pending.slot));
        match listed {
            Some(_) if pending.takes_over => {
                for file in taken_over(&self.0.dir)? {
                    fs::remove_file(self.0.dir.join(file))?;
                }
            }
            // It may have been paired anew, with another Home.
            Some(mut registry) => {
                let now = read_home(&slot)?.map(|home| home.home_id);
                let mut homes = registry.homes.iter_mut();
                let listed = homes.find(|home| home.slot == pending.slot);
                if let (Some(listed), Some(now)) = (listed, now) {
                    if listed.home_id != now {
                        listed.home_id = now;
                        self.write(&registry)?;
                    }
                }
            }
            None => match fs::remove_dir_all(&slot) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            },
        }
        fs::remove_file(homes.join(PENDING_FILE))?;
        // It is empty after the last one, and not before.
        let _ = fs::remove_dir(&homes);
        Ok(())
    }
}

/// The files in `dir` that belong to a Home, but for its credentials and the locks.
fn taken_over(dir: &Path) -> io::Result<Vec<String>> {
    let mut files = Vec::new();
    for file in fs::read_dir(dir)? {
        let name = file?.file_name().to_string_lossy().into_owned();
        if name == OWNER_KEY_FILE || spool::is_kept_of_a_home(&name) {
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
