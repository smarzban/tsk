//! `tsk env`: the other machines a board knows. `link` and its neighbours run on the board's
//! machine and talk to `serve` on the other one.

use std::path::{Path, PathBuf};

use crate::agents::{ConfigDocument, EnvironmentSettings, EnvironmentTables};
use crate::cli::args::ArgCursor;
use crate::cli::common;
use crate::devices::Device;
use crate::domain::{
    normalize_thread, thread_refusal_message, AgentHost, DomainState, EnvId, EnvRecord, TargetEnv,
};
use crate::environments::with_link_lock;
use crate::store::TaskStore;
use crate::transport::{check_destination, check_remote_tsk};

pub mod hub;
pub mod import;
pub mod link;
pub mod relay;
mod remote;
pub mod remote_board;
mod repos;
pub mod serve;
pub mod stop;

pub use self::remote::RemoteProject;

/// One `tsk env` action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvAction {
    Link(LinkInput),
    List,
    Inspect {
        name: String,
    },
    Unlink {
        name: String,
        force: bool,
    },
    Import {
        name: String,
    },
    Sync {
        name: Option<String>,
    },
    Serve,
    Hub,
    /// The same as `Hub`, by the name that fits a machine which comes and goes.
    Bridge,
}

/// `tsk env link <name> --ssh <target>`, checked as far as argv alone can be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkInput {
    pub name: String,
    pub ssh: String,
    pub tsk: Option<String>,
    pub host: Option<AgentHost>,
}

/// Parsed `tsk env` input.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlagEnv {
    pub action: Option<EnvAction>,
    pub state_dir: Option<PathBuf>,
    pub help: bool,
    pub json: bool,
    /// `--compact`: with `--json`, leave out null and empty fields.
    pub compact: bool,
}

/// Parse `tsk env <action>` arguments, including argv0.
pub fn parse(args: &[String]) -> Result<FlagEnv, String> {
    let mut cursor = ArgCursor::for_verb(args, "env")?;
    let mut parsed = FlagEnv::default();
    let mut positionals: Vec<&str> = Vec::new();
    // Flags that belong to one action, with the value of those that take one.
    let mut given: Vec<(&'static str, String)> = Vec::new();
    'next: while let Some(flag) = cursor.peek() {
        if let Some(dir) = cursor.take_state_dir()? {
            parsed.state_dir = Some(dir);
            continue;
        }
        for name in ["--ssh", "--tsk", "--host"] {
            if let Some(value) = cursor.take_value_flag(name)? {
                if given.iter().any(|(known, _)| *known == name) {
                    return Err(format!("{name} given more than once"));
                }
                given.push((name, value));
                continue 'next;
            }
        }
        match flag {
            "--force" => given.push(("--force", String::new())),
            "--stdio" => given.push(("--stdio", String::new())),
            "--json" => parsed.json = true,
            "--compact" => parsed.compact = true,
            "--help" => parsed.help = true,
            flag if flag.starts_with('-') => return Err(format!("unknown env argument {flag}")),
            positional => positionals.push(positional),
        }
        cursor.advance();
    }
    if parsed.help {
        return Ok(parsed);
    }
    let Some((&action, operands)) = positionals.split_first() else {
        return Ok(parsed);
    };
    let (takes, name_needed): (&[&str], Option<bool>) = match action {
        "link" => (&["--ssh", "--tsk", "--host"], Some(true)),
        "unlink" => (&["--force"], Some(true)),
        "inspect" | "import" => (&[], Some(true)),
        "sync" => (&[], Some(false)),
        "serve" => (&["--stdio"], None),
        "list" | "hub" | "bridge" => (&[], None),
        other => return Err(format!("unknown env action {other}")),
    };
    if let Some((flag, _)) = given.iter().find(|(flag, _)| !takes.contains(flag)) {
        return Err(format!("{flag} does not go with env {action}"));
    }
    if parsed.json && matches!(action, "serve" | "hub" | "bridge") {
        return Err(format!("--json does not go with env {action}"));
    }
    let name = match (name_needed, operands) {
        (_, []) if name_needed != Some(true) => None,
        (Some(_), [name]) => Some(parse_name(name)?),
        (_, []) => return Err("environment name is required".into()),
        (None, [extra, ..]) | (_, [_, extra, ..]) => {
            return Err(format!("unexpected env argument {extra}"))
        }
    };
    let mut value = |flag: &str| {
        let index = given.iter().position(|(known, _)| *known == flag)?;
        Some(given.swap_remove(index).1)
    };
    let named = || name.clone().expect("a required name was checked");
    parsed.action = Some(match action {
        "link" => {
            let ssh = value("--ssh").ok_or("env link needs --ssh <target>")?;
            check_destination(&ssh)?;
            let tsk = value("--tsk");
            if let Some(tsk) = &tsk {
                check_remote_tsk(tsk)?;
            }
            let host = value("--host")
                .map(|host| AgentHost::parse(&host).ok_or("--host takes herdr or rex"))
                .transpose()?;
            EnvAction::Link(LinkInput {
                name: named(),
                ssh,
                tsk,
                host,
            })
        }
        "unlink" => EnvAction::Unlink {
            name: named(),
            force: value("--force").is_some(),
        },
        "inspect" => EnvAction::Inspect { name: named() },
        "import" => EnvAction::Import { name: named() },
        "sync" => EnvAction::Sync { name },
        "serve" => {
            value("--stdio").ok_or("env serve needs --stdio")?;
            EnvAction::Serve
        }
        "hub" => EnvAction::Hub,
        "bridge" => EnvAction::Bridge,
        _ => EnvAction::List,
    });
    Ok(parsed)
}

/// An environment name, by the thread-name rules.
fn parse_name(value: &str) -> Result<String, String> {
    normalize_thread(value).map_err(|error| {
        let reason = thread_refusal_message(error).replacen("thread", "name", 1);
        format!("invalid environment name · {reason}")
    })
}

/// Why a `tsk env` action did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvError {
    /// Exit 1: a stable code, and a message for people.
    Refused { code: &'static str, message: String },
    /// Exit 2: `config.toml` cannot be used as it is.
    Config(String),
    /// Exit 3: the store or a file beside it could not be read or written.
    Store(String),
}

impl EnvError {
    fn refused(code: &'static str, message: impl Into<String>) -> Self {
        Self::Refused {
            code,
            message: message.into(),
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Refused { message, .. } | Self::Config(message) | Self::Store(message) => message,
        }
    }

    fn unknown(name: &str) -> Self {
        Self::refused("unknown-environment", common::unknown_environment(name))
    }
}

/// A linked environment, as the store and `config.toml` together describe it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Linked {
    pub(crate) name: String,
    pub(crate) id: EnvId,
    pub(crate) settings: EnvironmentSettings,
}

/// The name of a linked environment, and how it is reached or why it cannot be.
type Target = (String, Result<Linked, EnvError>);

/// The board's side: its store and what its `config.toml` says about other machines.
pub(crate) struct Board {
    pub(crate) state_dir: PathBuf,
    pub(crate) store: TaskStore,
    pub(crate) domain: DomainState,
    tables: EnvironmentTables,
}

impl Board {
    pub(in crate::cli) fn open(state_dir: Option<PathBuf>) -> Result<Self, EnvError> {
        let state_dir = common::state_dir_or_default(state_dir);
        let store = TaskStore::new(&state_dir);
        let domain = store
            .load()
            .map_err(|error| EnvError::Store(error.to_string()))?;
        let tables = ConfigDocument::read(&state_dir)
            .environments()
            .map_err(|error| EnvError::Config(error.to_string()))?;
        Ok(Self {
            state_dir,
            store,
            domain,
            tables,
        })
    }

    /// Run `body` on this board read again, while no other process links or unlinks. Everything
    /// that writes a part of a link goes through here. A connection is made before: a machine
    /// out of reach takes long to say so.
    fn while_links_hold<T>(
        &self,
        body: impl FnOnce(&Self) -> Result<T, EnvError>,
    ) -> Result<T, EnvError> {
        let state_dir = self.state_dir.clone();
        with_link_lock(&self.state_dir, || body(&Self::open(Some(state_dir))?))
            .map_err(|error| EnvError::Store(format!("could not lock the links: {error}")))?
    }

    /// The machine `name` stands for here, linked or only pinned in `config.toml`. A table that
    /// cannot be used refuses: linking would keep what is wrong with it.
    fn known_machine(&self, name: &str) -> Result<Option<&EnvId>, EnvError> {
        let pinned = match self.tables.get(name) {
            Some(Ok(settings)) => settings.id.as_ref(),
            Some(Err(error)) => return Err(EnvError::Config(error.to_string())),
            None => None,
        };
        Ok(self.domain.environment_named(name).or(pinned))
    }

    /// The linked environment `name`, with what it takes to reach it.
    fn linked(&self, name: &str) -> Result<Linked, EnvError> {
        let id = self
            .domain
            .environment_named(name)
            .ok_or_else(|| EnvError::unknown(name))?;
        let record = &self.domain.environments()[id];
        let settings = match self.tables.get(&record.name) {
            Some(Ok(settings)) => settings.clone(),
            Some(Err(error)) => return Err(EnvError::Config(error.to_string())),
            None => {
                return Err(EnvError::refused(
                    "not-configured",
                    format!(
                        "config.toml has no [env.{}]; link it again to say how to reach it",
                        record.name
                    ),
                ))
            }
        };
        if settings.id.as_ref().is_some_and(|pinned| pinned != id) {
            return Err(EnvError::refused(
                "machine-mismatch",
                format!(
                    "[env.{}] in config.toml names another machine than the board's {id}",
                    record.name
                ),
            ));
        }
        Ok(Linked {
            name: record.name.clone(),
            id: id.clone(),
            settings,
        })
    }

    /// The machines that `tsk env link` added. A paired device comes to `tsk serve` by itself.
    fn linkable(&self) -> impl Iterator<Item = (&EnvId, &EnvRecord)> {
        let machines = self.domain.environments().iter();
        machines.filter(|(id, _)| !Device::is_machine(id))
    }

    /// [`Self::all_linked`], by the machine's id.
    pub(in crate::cli) fn links(&self) -> Vec<(EnvId, Target)> {
        self.linkable()
            .map(|(id, record)| {
                let linked = self.linked(&record.name);
                (id.clone(), (record.name.clone(), linked))
            })
            .collect()
    }

    fn all_linked(&self) -> Vec<Target> {
        let mut all: Vec<_> = self
            .linkable()
            .map(|(_, record)| (record.name.clone(), self.linked(&record.name)))
            .collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all
    }
}

/// This state directory's environment id. Linking and serving need one, so they may make it.
pub(in crate::cli) fn own_id(state_dir: &Path) -> Result<EnvId, EnvError> {
    let id = crate::backup::machine_id(state_dir)
        .map_err(|error| EnvError::Store(format!("could not read machine-id: {error}")))?;
    EnvId::parse(&id).map_err(|error| EnvError::Store(format!("machine-id: {error}")))
}

/// One row of `tsk env list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvRow {
    pub name: String,
    /// `None` for an `[env.<name>]` table nothing was ever linked under.
    pub id: Option<EnvId>,
    pub ssh: Option<String>,
    pub tsk: Option<String>,
    pub host: Option<AgentHost>,
    /// Projects this board knows on it.
    pub projects: usize,
    /// Tasks not done that run on it.
    pub tasks: usize,
    /// Dispatches there that were not cleaned up.
    pub dispatches: usize,
    /// Why it cannot be reached as configured.
    pub problem: Option<String>,
}

/// Every environment the board knows, read here alone: no machine is asked.
pub fn list(state_dir: Option<PathBuf>) -> Result<Vec<EnvRow>, EnvError> {
    let board = Board::open(state_dir)?;
    let domain = &board.domain;
    let mut rows: Vec<EnvRow> = board
        .all_linked()
        .into_iter()
        .map(|(name, linked)| {
            let id = domain.environment_named(&name).expect("just listed");
            let (settings, problem) = match linked {
                Ok(linked) => (linked.settings, None),
                Err(error) => (
                    EnvironmentSettings::default(),
                    Some(error.message().to_string()),
                ),
            };
            let runs_there = |task: &crate::domain::Task| {
                !task.soft_deleted
                    && !task.is_notice()
                    && task.status != crate::domain::HumanStatus::Done
                    && matches!(domain.resolve_target_env(task), TargetEnv::Remote(on) if &on == id)
            };
            EnvRow {
                name,
                id: Some(id.clone()),
                ssh: settings.ssh,
                tsk: settings.tsk,
                host: settings.host,
                projects: link::projects_on(domain, id).len(),
                tasks: domain
                    .tasks()
                    .iter()
                    .filter(|task| runs_there(task))
                    .count(),
                dispatches: link::uncleaned_on(domain, id).len(),
                problem,
            }
        })
        .collect();
    for (name, settings) in &board.tables {
        if domain.environment_named(name).is_some() {
            continue;
        }
        let (settings, problem) = match settings {
            Ok(settings) => (
                settings.clone(),
                "in config.toml, but never linked".to_string(),
            ),
            Err(error) => (EnvironmentSettings::default(), error.to_string()),
        };
        rows.push(EnvRow {
            name: name.clone(),
            id: None,
            ssh: settings.ssh,
            tsk: settings.tsk,
            host: settings.host,
            projects: 0,
            tasks: 0,
            dispatches: 0,
            problem: Some(problem),
        });
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(words: &[&str]) -> Result<Option<EnvAction>, String> {
        let args: Vec<String> = ["tsk", "env"]
            .iter()
            .chain(words)
            .map(|word| word.to_string())
            .collect();
        parse(&args).map(|parsed| parsed.action)
    }

    #[test]
    fn each_action_takes_its_own_operand_and_flags() {
        assert_eq!(
            parsed(&[
                "link",
                "DevBox",
                "--ssh",
                "sam@box",
                "--tsk=~/bin/tsk",
                "--host",
                "rex"
            ]),
            Ok(Some(EnvAction::Link(LinkInput {
                name: "devbox".into(),
                ssh: "sam@box".into(),
                tsk: Some("~/bin/tsk".into()),
                host: Some(AgentHost::Rex),
            })))
        );
        let name = || "devbox".to_string();
        for (words, action) in [
            (&["list"][..], EnvAction::List),
            (&["inspect", "devbox"], EnvAction::Inspect { name: name() }),
            (
                &["unlink", "devbox", "--force"],
                EnvAction::Unlink {
                    name: name(),
                    force: true,
                },
            ),
            (&["import", "devbox"], EnvAction::Import { name: name() }),
            (&["sync"], EnvAction::Sync { name: None }),
            (&["sync", "devbox"], EnvAction::Sync { name: Some(name()) }),
            (&["serve", "--stdio"], EnvAction::Serve),
            (&["hub"], EnvAction::Hub),
            (&["bridge"], EnvAction::Bridge),
        ] {
            assert_eq!(parsed(words), Ok(Some(action)), "{words:?}");
        }
        assert_eq!(parsed(&[]), Ok(None));
    }

    #[test]
    fn a_bad_command_line_says_what_is_wrong() {
        for (words, reason) in [
            (&["link", "devbox"][..], "needs --ssh"),
            (&["link", "--ssh", "box"], "name is required"),
            (
                &["link", "my box", "--ssh", "box"],
                "invalid environment name",
            ),
            (
                &["link", "a", "--ssh=-oProxyCommand=id"],
                "must not start with -",
            ),
            (&["link", "a", "--ssh", "box id"], "ssh destination"),
            (
                &["link", "a", "--ssh", "box", "--tsk", "tsk;id"],
                "tsk path",
            ),
            (
                &["link", "a", "--ssh", "box", "--host", "tmux"],
                "herdr or rex",
            ),
            (&["link", "a", "--ssh", "b", "--ssh", "c"], "more than once"),
            (&["list", "devbox"], "unexpected env argument devbox"),
            (&["inspect", "a", "b"], "unexpected env argument b"),
            (
                &["inspect", "a", "--force"],
                "--force does not go with env inspect",
            ),
            (&["serve"], "needs --stdio"),
            (&["hub", "--json"], "--json does not go with env hub"),
            (&["bridge", "devbox"], "unexpected env argument devbox"),
            (&["copy"], "unknown env action copy"),
            (&["list", "--all"], "unknown env argument --all"),
        ] {
            let refused = parsed(words).expect_err("refused");
            assert!(refused.contains(reason), "{words:?}: {refused}");
        }
    }
}
