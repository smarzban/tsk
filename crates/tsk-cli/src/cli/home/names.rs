//! `tsk home`: what the Homes of this machine are called, and which there are. None is asked
//! anything.

use std::path::PathBuf;

use crate::cli::args::ArgCursor;
use crate::cli::common;
use crate::cli::serve::HomeError;
use crate::devices::HomeCredentials;
use crate::domain::EnvId;
use crate::homes::{ClientRoot, HomeName, Paired};
use crate::spool;

/// One `tsk home` action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeAction {
    List,
    Name(HomeName),
    /// `None` for no default any more.
    Default(Option<String>),
    Rename {
        old: String,
        new: HomeName,
    },
    Forget(String),
}

/// Parsed `tsk home` input.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlagHome {
    pub action: Option<HomeAction>,
    pub json: bool,
    pub compact: bool,
    pub state_dir: Option<PathBuf>,
    pub help: bool,
}

/// Parse `tsk home` arguments, including argv0.
pub fn parse(args: &[String]) -> Result<FlagHome, String> {
    let mut cursor = ArgCursor::for_verb(args, "home")?;
    let mut parsed = FlagHome::default();
    let (mut words, mut clear) = (Vec::new(), false);
    while let Some(word) = cursor.peek() {
        if let Some(dir) = cursor.take_state_dir()? {
            parsed.state_dir = Some(dir);
            continue;
        }
        match word {
            "--clear" => clear = true,
            "--json" => parsed.json = true,
            "--compact" => parsed.compact = true,
            "--help" => parsed.help = true,
            flag if flag.starts_with('-') => return Err(format!("unknown home argument {flag}")),
            word => words.push(word),
        }
        cursor.advance();
    }
    if parsed.help {
        return Ok(parsed);
    }
    let action = *words.first().ok_or("home action is required")?;
    if clear && action != "default" {
        return Err(format!("--clear does not go with home {action}"));
    }
    if parsed.json && action != "list" {
        return Err(format!("--json does not go with home {action}"));
    }
    if parsed.compact && !parsed.json {
        return Err("--compact needs --json".into());
    }
    parsed.action = Some(match (words.as_slice(), clear) {
        (["list"], _) => HomeAction::List,
        (["name", name], _) => HomeAction::Name(HomeName::parse(name)?),
        (["default"], true) => HomeAction::Default(None),
        (["default", name], false) => HomeAction::Default(Some(name.to_string())),
        (["rename", old, new], _) => HomeAction::Rename {
            old: old.to_string(),
            new: HomeName::parse(new)?,
        },
        (["forget", name], _) => HomeAction::Forget(name.to_string()),
        (["list", ..], _) => return Err("home list takes no argument".into()),
        (["name", ..], _) => return Err("home name takes one name".into()),
        (["default", ..], _) => return Err("home default takes one name, or --clear".into()),
        (["rename", ..], _) => return Err("home rename takes the old name and the new one".into()),
        (["forget", ..], _) => return Err("home forget takes one name".into()),
        _ => return Err(format!("unknown home action {action}")),
    });
    Ok(parsed)
}

/// One Home of this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// `None` for the one that nobody named.
    pub name: Option<HomeName>,
    pub home: EnvId,
    pub is_default: bool,
    /// What Home calls this device, or why what is kept here cannot be read.
    pub device: Result<String, String>,
    /// How many changes no board has: they wait to be sent, or were set aside.
    pub waiting: Result<usize, String>,
}

/// What `tsk home` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Done {
    Listed(Vec<Listed>),
    Named(HomeName),
    Default(Option<String>),
    Renamed {
        old: String,
        new: HomeName,
    },
    /// The Home, and what it calls this device.
    Forgot(String, Option<String>),
}

pub fn run(action: HomeAction, state_dir: Option<PathBuf>) -> Result<Done, HomeError> {
    let root = ClientRoot::new(common::state_dir_or_default(state_dir));
    root.check_is_machine_dir()?;
    if action == HomeAction::List {
        return Ok(Done::Listed(list(&root)?));
    }
    // Before the lock is taken, which makes the directory.
    if !root.is_joined()? {
        return Err(not_joined());
    }
    root.locked(|homes| match action {
        HomeAction::List => Ok(Done::Listed(list(&root)?)),
        HomeAction::Name(name) => {
            homes.name(&name)?;
            Ok(Done::Named(name))
        }
        HomeAction::Default(name) => {
            homes.set_default(name.as_deref())?;
            Ok(Done::Default(name))
        }
        HomeAction::Rename { old, new } => {
            homes.rename(&old, &new)?;
            Ok(Done::Renamed { old, new })
        }
        HomeAction::Forget(name) => {
            let device = homes.forget(&name)?;
            Ok(Done::Forgot(name, device))
        }
    })
}

fn not_joined() -> HomeError {
    HomeError::refused(
        "not-joined",
        "this machine works on no other machine's board; tsk join pairs it with one first",
    )
}

/// Every Home, by name. One whose files are damaged is among them and says so.
fn list(root: &ClientRoot) -> Result<Vec<Listed>, HomeError> {
    let waiting = |dir: &std::path::Path| {
        let unsent = spool::unsent(dir).map_err(|error| error.to_string())?;
        unsent.into_iter().map(|unsent| unsent.changes).sum()
    };
    let registry = match root.paired()? {
        Paired::No => return Ok(Vec::new()),
        Paired::Unnamed(home) => {
            let HomeCredentials { home_id, name, .. } = *home;
            return Ok(vec![Listed {
                name: None,
                home: home_id,
                is_default: false,
                device: Ok(name),
                waiting: waiting(root.dir()),
            }]);
        }
        Paired::Named(registry) => registry,
    };
    let mut homes: Vec<Listed> = registry
        .homes
        .iter()
        .map(|home| Listed {
            name: Some(home.name.clone()),
            home: home.home_id.clone(),
            is_default: registry.default.as_ref() == Some(&home.name),
            device: root
                .at(home)
                .map(|home| home.credentials.name)
                .map_err(|error| HomeError::from(error).message().to_string()),
            waiting: waiting(&root.slot_dir(home.slot)),
        })
        .collect();
    homes.sort_by(|one, other| one.name.cmp(&other.name));
    Ok(homes)
}
