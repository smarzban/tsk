//! Linking another machine to the board, looking at it, and letting it go.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::remote::{
    ask, connect, connect_linked, Capabilities, ClearPrimary, RemoteProject, CALL_TIMEOUT,
    CAPABILITIES, CLEAR_PRIMARY, DISCOVER_PROJECTS, LONG_CALL_TIMEOUT, MARK_PRIMARY,
};
use super::{own_id, repos, Board, EnvError, LinkInput};
use crate::agents::EnvironmentSettings;
use crate::domain::{AgentHost, DomainState, EnvId, TaskScope};
use crate::environments::{remove_environment, set_environment, Primary};
use crate::scope::{is_remote_project_key, parse_remote_project_key};
use crate::transport::Connection;

/// Another machine as it answered just now, with how its projects fit the board's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Machine {
    pub name: String,
    pub id: EnvId,
    pub settings: EnvironmentSettings,
    pub tsk_version: String,
    pub protocol: u32,
    pub capabilities: Capabilities,
    pub projects: Vec<KnownProject>,
    /// Clones of one repository the board does not know to be one project. Only the user links
    /// them.
    pub suggestions: Vec<Suggestion>,
    /// What did not work, and did not stop the rest.
    pub warnings: Vec<String>,
}

/// A project there, and what the board calls it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownProject {
    pub remote: RemoteProject,
    /// The key of the board's project at that path.
    pub project: Option<String>,
}

/// A project on the board and a directory there that share a git remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    /// The board's project key.
    pub project: String,
    /// The path there.
    pub path: String,
    /// The shared remote, `host/owner/name`.
    pub remote: String,
}

/// `tsk env link`. Everything that can refuse does so before anything is written; the marker on
/// the other machine is written first and taken back when this machine cannot save its half.
/// Linking the same machine under the same name again replaces its settings.
pub fn link(input: LinkInput, state_dir: Option<PathBuf>) -> Result<Machine, EnvError> {
    let board = Board::open(state_dir)?;
    let own = own_id(&board.state_dir)?;
    let name = input.name;
    let mut settings = EnvironmentSettings {
        ssh: Some(input.ssh),
        tsk: input.tsk,
        host: input.host,
        id: None,
    };
    let pinned = board
        .tables
        .get(&name)
        .and_then(|table| table.as_ref().ok());
    let linked = board.domain.environment_named(&name);
    let known = linked.or(pinned.and_then(|settings| settings.id.as_ref()));
    let connection = connect(&own, &name, &settings, known)?;
    let id = connection.hello().machine_id.clone();
    if id == own {
        return Err(EnvError::refused(
            "same-machine",
            "that address leads back to this board",
        ));
    }
    check_name(&board.domain, &name, &id)?;

    let capabilities: Capabilities = ask(&connection, &name, CAPABILITIES, (), CALL_TIMEOUT)?;
    let mut warnings = Vec::new();
    match settings.host {
        Some(host) if !capabilities.hosts.iter().any(|found| found == host.key()) => {
            warnings.push(format!(
                "{} was not found on the PATH ssh gets there",
                host.key()
            ));
        }
        Some(_) => {}
        // Only when there is nothing to choose.
        None => {
            if let [host] = capabilities.hosts.as_slice() {
                settings.host = AgentHost::parse(host);
            }
        }
    }
    settings.id = Some(id.clone());

    let primary = Primary::new(own.clone(), crate::backup::hostname(), name.clone());
    ask::<Value>(&connection, &name, MARK_PRIMARY, &primary, CALL_TIMEOUT)?;
    if let Err(error) = record(&board, &name, &id, &settings) {
        // Linked before, it still is: only a new marker goes.
        if linked.is_none() && capabilities.primary.is_none() {
            let _ = clear_marker(&connection, &name, &own);
        }
        return Err(error);
    }

    let domain = board
        .store
        .load()
        .map_err(|error| EnvError::Store(error.to_string()))?;
    Ok(describe(
        &domain,
        &connection,
        name,
        settings,
        capabilities,
        warnings,
    ))
}

/// Write the board's half of a link: `[env.<name>]`, then the store.
fn record(
    board: &Board,
    name: &str,
    id: &EnvId,
    settings: &EnvironmentSettings,
) -> Result<(), EnvError> {
    set_environment(&board.state_dir, name, settings).map_err(EnvError::Config)?;
    let registered = board
        .store
        .locked_transition_if_changed(|domain| {
            if let Err(error) = check_name(domain, name, id) {
                return Ok((Err(error), false));
            }
            let changed = domain
                .register_environment(id, name)
                .map_err(|error| error.to_string())?;
            Ok((Ok(()), changed))
        })
        .map_err(EnvError::Store)
        .and_then(|registered| registered);
    if registered.is_err() {
        let _ = match board.tables.get(name) {
            Some(Ok(previous)) => set_environment(&board.state_dir, name, previous),
            _ => remove_environment(&board.state_dir, name),
        };
    }
    registered
}

/// One name for one machine, both ways.
fn check_name(domain: &DomainState, name: &str, id: &EnvId) -> Result<(), EnvError> {
    if let Some(record) = domain.environments().get(id) {
        if record.name != name {
            return Err(EnvError::refused(
                "already-linked",
                format!(
                    "that machine is linked as {}; unlink it first to rename it",
                    record.name
                ),
            ));
        }
    } else if domain.environment_named(name).is_some() {
        return Err(EnvError::refused(
            "machine-mismatch",
            format!("{name} is another machine already"),
        ));
    }
    Ok(())
}

/// `tsk env inspect`: ask a linked machine what it is and has right now.
pub fn inspect(name: &str, state_dir: Option<PathBuf>) -> Result<Machine, EnvError> {
    let board = Board::open(state_dir)?;
    let linked = board.linked(name)?;
    let connection = connect_linked(&board, &linked)?;
    let capabilities: Capabilities =
        ask(&connection, &linked.name, CAPABILITIES, (), CALL_TIMEOUT)?;
    Ok(describe(
        &board.domain,
        &connection,
        linked.name,
        linked.settings,
        capabilities,
        Vec::new(),
    ))
}

fn describe(
    domain: &DomainState,
    connection: &Connection,
    name: String,
    settings: EnvironmentSettings,
    capabilities: Capabilities,
    mut warnings: Vec<String>,
) -> Machine {
    let id = connection.hello().machine_id.clone();
    // The link stands without its projects.
    let found: Vec<RemoteProject> =
        ask(connection, &name, DISCOVER_PROJECTS, (), LONG_CALL_TIMEOUT).unwrap_or_else(|error| {
            warnings.push(format!(
                "its projects could not be read: {}",
                error.message()
            ));
            Vec::new()
        });
    let projects: Vec<KnownProject> = found
        .into_iter()
        .map(|remote| KnownProject {
            project: domain.project_at(&id, &remote.path),
            remote,
        })
        .collect();
    Machine {
        suggestions: suggestions(domain, &id, &projects),
        name,
        id,
        settings,
        tsk_version: connection.hello().tsk.clone(),
        protocol: connection.protocol(),
        capabilities,
        projects,
        warnings,
    }
}

/// Every pair of a board project with no checkout on `env` and an unknown directory there that
/// share a git remote.
fn suggestions(domain: &DomainState, env: &EnvId, there: &[KnownProject]) -> Vec<Suggestion> {
    let unknown: Vec<&RemoteProject> = there
        .iter()
        .filter(|known| known.project.is_none() && !known.remote.remotes.is_empty())
        .map(|known| &known.remote)
        .collect();
    if unknown.is_empty() {
        return Vec::new();
    }
    let mut here: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for path in project_keys(domain) {
        let scope = TaskScope::Project { path: path.into() };
        if !is_remote_project_key(path) && domain.checkout_for(&scope, Some(env)).is_none() {
            here.insert(path, repos::remotes(Path::new(path)));
        }
    }
    let mut suggestions = Vec::new();
    for (project, remotes) in here {
        for candidate in &unknown {
            let shared = candidate
                .remotes
                .iter()
                .find(|name| remotes.contains(*name));
            if let Some(remote) = shared {
                suggestions.push(Suggestion {
                    project: project.to_string(),
                    path: candidate.path.clone(),
                    remote: remote.clone(),
                });
            }
        }
    }
    suggestions
}

/// Every project the board has a task or a record for.
fn project_keys(domain: &DomainState) -> BTreeSet<&str> {
    let tasks = domain.tasks().iter().filter_map(|task| match &task.scope {
        TaskScope::Project { path } => Some(path.as_str()),
        TaskScope::Global => None,
    });
    tasks
        .chain(domain.projects().keys().map(String::as_str))
        .collect()
}

/// The board's projects that are on `env`: checked out there, or only there.
pub(super) fn projects_on<'a>(domain: &'a DomainState, env: &EnvId) -> BTreeSet<&'a str> {
    project_keys(domain)
        .into_iter()
        .filter(|key| {
            let record = domain.projects().get(*key);
            record.is_some_and(|record| record.checkouts.contains_key(env))
                || parse_remote_project_key(key).is_some_and(|(owner, _)| owner == *env)
        })
        .collect()
}

/// The numbers of the tasks with a dispatch on `env` that was not cleaned up.
pub(super) fn uncleaned_on(domain: &DomainState, env: &EnvId) -> Vec<u64> {
    let mut numbers: Vec<u64> = domain
        .uncleaned_dispatches()
        .filter(|task| {
            let dispatch = task.dispatch.as_ref();
            dispatch.is_some_and(|dispatch| dispatch.env.as_ref() == Some(env))
        })
        .filter_map(|task| task.number)
        .collect();
    numbers.sort_unstable();
    numbers
}

pub(super) fn task_list(numbers: &[u64]) -> String {
    let names: Vec<String> = numbers.iter().map(|number| format!("T{number}")).collect();
    names.join(", ")
}

/// What `tsk env unlink` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unlinked {
    pub name: String,
    pub id: EnvId,
    /// With `--force`: the tasks whose worktrees stay on that machine.
    pub left: Vec<u64>,
    /// What is still there: the marker on a machine out of reach, or a table in `config.toml`.
    pub warnings: Vec<String>,
}

/// `tsk env unlink`. Tasks, checkouts and records keep naming the machine by its id, so linking
/// it again brings them back. A machine out of reach is still unlinked here.
pub fn unlink(name: &str, force: bool, state_dir: Option<PathBuf>) -> Result<Unlinked, EnvError> {
    let board = Board::open(state_dir)?;
    // Broken settings must not keep a machine linked.
    let linked = board.linked(name);
    let (id, name, left) = board
        .store
        .locked_transition_if_changed(|domain| {
            let Some(id) = domain.environment_named(name).cloned() else {
                return Ok((Err(EnvError::unknown(name)), false));
            };
            let name = domain.environment_name(&id).to_string();
            let left = uncleaned_on(domain, &id);
            if !left.is_empty() && !force {
                let refusal = EnvError::refused(
                    "live-dispatch",
                    format!(
                        "{} still has a worktree on {name}; clean it up first, or --force leaves it there",
                        task_list(&left)
                    ),
                );
                return Ok((Err(refusal), false));
            }
            domain.unregister_environment(&id);
            Ok((Ok((id, name, left)), true))
        })
        .map_err(EnvError::Store)??;
    // Unlinked from here on: whatever stays behind is a warning.
    let mut warnings = Vec::new();
    if let Err(error) = remove_environment(&board.state_dir, &name) {
        warnings.push(format!("[env.{name}] stays in config.toml: {error}"));
    }
    let cleared = linked.and_then(|linked| {
        let connection = connect_linked(&board, &linked)?;
        clear_marker(&connection, &name, &own_id(&board.state_dir)?)
    });
    if let Err(error) = cleared {
        warnings.push(format!(
            "delete primary.json in the tsk directory there to use it alone: {}",
            error.message()
        ));
    }
    Ok(Unlinked {
        name,
        id,
        left,
        warnings,
    })
}

fn clear_marker(connection: &Connection, name: &str, own: &EnvId) -> Result<(), EnvError> {
    let params = ClearPrimary { id: own.clone() };
    ask::<Value>(connection, name, CLEAR_PRIMARY, params, CALL_TIMEOUT).map(drop)
}
