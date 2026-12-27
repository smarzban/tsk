//! Linking another machine to the board, looking at it, and letting it go.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::Value;
use uuid::Uuid;

use super::relay::board::{settle, Brought, MirrorSender};
use super::remote::{
    ask, ask_marker, connect, connect_linked, Capabilities, Marker, RemoteProject, CALL_TIMEOUT,
    CAPABILITIES, CLEAR_PRIMARY, DISCOVER_PROJECTS, LONG_CALL_TIMEOUT, MARK_PRIMARY,
};
use super::{own_id, repos, Board, EnvError, LinkInput};
use crate::agents::EnvironmentSettings;
use crate::devices::Device;
use crate::domain::{AgentHost, DomainState, EnvId, TaskScope};
use crate::environments::{remove_environment, set_environment, Primary};
use crate::scope::{is_local_project_path, parse_remote_project_key};
use crate::spool::Drained;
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
    let name = input.name;
    let known = board.known_machine(&name)?;
    let own = own_id(&board.state_dir)?;
    let mut settings = EnvironmentSettings {
        ssh: Some(input.ssh),
        tsk: input.tsk,
        host: input.host,
        id: None,
    };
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

    let primary = Primary::new(own, crate::backup::hostname(), name.clone());
    let brought =
        board.while_links_hold(|board| write_link(board, &connection, &settings, &primary))?;
    warnings.extend(brought.refused);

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

/// Write both halves of a link, on a board read since the connection was made: the marker
/// there, then this side's. When this side fails, what was there before comes back.
fn write_link(
    board: &Board,
    connection: &Connection,
    settings: &EnvironmentSettings,
    primary: &Primary,
) -> Result<Brought, EnvError> {
    let (name, id) = (&primary.env, &connection.hello().machine_id);
    check_name(&board.domain, name, id)?;
    if board.known_machine(name)?.is_some_and(|known| known != id) {
        return Err(another_machine(name));
    }
    let marked = |primary: &Primary, drained| {
        let primary = primary.clone();
        let marker = Marker { primary, drained };
        ask_marker::<Option<Primary>>(connection, name, MARK_PRIMARY, &marker)
    };
    let (brought, replaced) = settle(board, name, id, connection, |_, drained| {
        marked(primary, drained)
    })?;
    let recorded = record(board, name, id, settings, primary.link).inspect_err(|_| {
        // Not when something was given under the new link already: the next sync takes that up.
        let none = Some(Drained {
            link: primary.link,
            seq: 0,
        });
        let _ = match &replaced {
            Some(before) => marked(before, none).map(|marked| {
                if marked.is_some() {
                    copy_again(board, name, id, connection);
                }
            }),
            None => clear_marker(connection, name, primary, none).map(drop),
        };
    });
    match recorded {
        Ok(()) => Ok(brought),
        Err(error) => Err(brought.and_then_failed(error)),
    }
}

/// Write the board's half of a link: `[env.<name>]`, then the store.
fn record(
    board: &Board,
    name: &str,
    id: &EnvId,
    settings: &EnvironmentSettings,
    link: Uuid,
) -> Result<(), EnvError> {
    set_environment(&board.state_dir, name, settings).map_err(EnvError::Config)?;
    let registered = board
        .store
        .locked_transition_if_changed(|domain| {
            if let Err(error) = check_name(domain, name, id) {
                return Ok((Err(error), false));
            }
            let named = domain
                .register_environment(id, name)
                .map_err(|error| error.to_string())?;
            let linked = domain.begin_link(id, link);
            Ok((Ok(()), named || linked))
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

/// One name for one machine, both ways, and never another machine's id.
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
        return Err(another_machine(name));
    }
    if let Ok(as_id) = EnvId::parse(name) {
        if as_id != *id && domain.references_environment(&as_id) {
            return Err(another_machine(name));
        }
    }
    if let Some((other_id, _)) = domain
        .environments()
        .iter()
        .find(|(other_id, record)| *other_id != id && record.name.eq_ignore_ascii_case(id.as_str()))
    {
        return Err(EnvError::refused(
            "machine-mismatch",
            format!("{other_id} is already named {id}; unlink it first"),
        ));
    }
    Ok(())
}

fn another_machine(name: &str) -> EnvError {
    EnvError::refused(
        "machine-mismatch",
        format!("{name} is another machine already"),
    )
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
/// are clones of one repository, by their `origin`.
fn suggestions(domain: &DomainState, env: &EnvId, there: &[KnownProject]) -> Vec<Suggestion> {
    let unknown: Vec<&RemoteProject> = there
        .iter()
        .filter(|known| known.project.is_none() && !known.remote.remotes.is_empty())
        .map(|known| &known.remote)
        .collect();
    if unknown.is_empty() {
        return Vec::new();
    }
    let mut here: BTreeMap<&str, String> = BTreeMap::new();
    for path in project_keys(domain) {
        let scope = TaskScope::Project { path: path.into() };
        if is_local_project_path(path) && domain.checkout_for(&scope, Some(env)).is_none() {
            if let Some(origin) = repos::origin(Path::new(path)) {
                here.insert(path, origin.to_string());
            }
        }
    }
    let mut suggestions = Vec::new();
    for (project, origin) in here {
        for candidate in &unknown {
            // Many hosts take a path in any case, and a person decides about a suggestion.
            let mut remotes = candidate.remotes.iter();
            if remotes.any(|remote| remote.eq_ignore_ascii_case(&origin)) {
                suggestions.push(Suggestion {
                    project: project.to_string(),
                    path: candidate.path.clone(),
                    remote: origin.clone(),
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
    let id = board
        .domain
        .environment_named(name)
        .ok_or_else(|| EnvError::unknown(name))?;
    if Device::is_machine(id) {
        return Err(EnvError::refused(
            "paired-device",
            format!(
                "{name} is a paired device, not a linked machine; tsk serve revoke <name> ends one, and tsk serve devices shows them"
            ),
        ));
    }
    // Before anything is asked there. Checked again as it is unlinked.
    left_behind(&board.domain, id, force)?;
    // Broken settings must not keep a machine linked.
    let connection = board
        .linked(name)
        .and_then(|linked| connect_linked(&board, &linked));
    board.while_links_hold(|board| end_link(board, name, id, force, connection))
}

/// Take back both halves of the link to the machine `id`, on a board read since `connection` was
/// tried.
fn end_link(
    board: &Board,
    name: &str,
    id: &EnvId,
    force: bool,
    connection: Result<Connection, EnvError>,
) -> Result<Unlinked, EnvError> {
    left_behind(&board.domain, id, force)?;
    let mut warnings = Vec::new();
    // First there, then here: a change the board can still count is never left behind. What it
    // cannot take stays in the outbox there, with the marker.
    let closed = connection.as_ref().map_err(Clone::clone).and_then(|there| {
        let own = own_id(&board.state_dir)?;
        settle(board, name, id, there, |marker, drained| {
            let Some(ours) = marker.filter(|marker| marker.id == own) else {
                return Ok(Some(None));
            };
            let cleared = clear_marker(there, name, &ours, drained)?;
            Ok(cleared.map(|()| {
                Some(Marker {
                    primary: ours,
                    drained,
                })
            }))
        })
    });
    let unregistered = board
        .store
        .locked_transition_if_changed(|domain| {
            let unlinked = match domain.environment_named(name) {
                None => Err(EnvError::unknown(name)),
                Some(now) if now != id => Err(EnvError::refused(
                    "machine-mismatch",
                    format!("{name} was linked to another machine meanwhile"),
                )),
                Some(_) => left_behind(domain, id, force)
                    .map(|left| (domain.environment_name(id).to_string(), left)),
            };
            let changed = unlinked.is_ok();
            if changed {
                domain.unregister_environment(id);
            }
            Ok((unlinked, changed))
        })
        .map_err(EnvError::Store)
        .and_then(|unlinked| unlinked);
    if let (Err(_), Ok(there), Ok((_, Some(marker)))) = (&unregistered, &connection, &closed) {
        if let Ok(Some(_)) = ask_marker::<Value>(there, name, MARK_PRIMARY, marker) {
            copy_again(board, name, id, there);
        }
    }
    let (name, left) = match (unregistered, &closed) {
        (Ok(unlinked), _) => unlinked,
        (Err(error), Ok((brought, _))) => return Err(brought.clone().and_then_failed(error)),
        (Err(error), Err(_)) => return Err(error),
    };
    // Unlinked from here on: whatever stays behind is a warning.
    if let Err(error) = remove_environment(&board.state_dir, &name) {
        warnings.push(format!("[env.{name}] stays in config.toml: {error}"));
    }
    match closed {
        Ok((brought, _)) => warnings.extend(brought.refused),
        Err(error) => {
            if connection.is_ok() {
                warnings.push(format!(
                    "changes made on {name} may not have been taken; they stay in outbox.jsonl there"
                ));
            }
            warnings.push(format!(
                "delete primary.json in the tsk directory there to use it alone: {}",
                error.message()
            ));
        }
    }
    Ok(Unlinked {
        name,
        id: id.clone(),
        left,
        warnings,
    })
}

/// The tasks whose worktrees on `id` an unlink leaves there, which needs `force`.
fn left_behind(domain: &DomainState, id: &EnvId, force: bool) -> Result<Vec<u64>, EnvError> {
    let left = uncleaned_on(domain, id);
    if left.is_empty() || force {
        return Ok(left);
    }
    Err(EnvError::refused(
        "live-dispatch",
        format!(
            "{} still has a worktree on {}; clean it up first, or --force leaves it there",
            task_list(&left),
            domain.environment_name(id)
        ),
    ))
}

/// Give the machine `id` its copy of the board back, which went with the marker of a link that
/// is there again. Without it, nothing works there until the next sync.
fn copy_again(board: &Board, name: &str, id: &EnvId, connection: &Connection) {
    let _ = MirrorSender::default().send(board, name, id, connection);
}

/// Remove the marker of the link `primary` stands for: a later link's stays. `None` when changes
/// wait there past `drained`.
fn clear_marker(
    connection: &Connection,
    name: &str,
    primary: &Primary,
    drained: Option<Drained>,
) -> Result<Option<()>, EnvError> {
    let primary = primary.clone();
    let marker = Marker { primary, drained };
    let cleared = ask_marker::<Value>(connection, name, CLEAR_PRIMARY, &marker)?;
    Ok(cleared.map(drop))
}
