//! What the projects on this machine are clones of, so that a clone on a device is told to be one of
//! them. Home looks by itself, before it lets a device ask: no request runs git here.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use crate::domain::{DomainState, RepositoryOrigin, TaskScope};
use crate::repository::repository_origin;
use crate::scope::is_local_project_path;
use crate::store::{StoreSignature, TaskStore};

/// How long a directory without an address is taken to have none, when nothing about it says that
/// it may have got one.
const ASKED_FOR: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct Origins(Mutex<Looked>);

#[derive(Default)]
struct Looked {
    /// The store that `without` was read from.
    at: Option<StoreSignature>,
    /// The projects here that have no address on the board, each with a directory of it.
    without: Vec<(String, String)>,
    /// The directories that had none, and how they were then: git does not run in each of them for
    /// every link.
    none: BTreeMap<String, Asked>,
}

struct Asked {
    config: Option<(SystemTime, u64)>,
    at: Instant,
}

impl Asked {
    fn now(directory: &str) -> Self {
        // A worktree has it elsewhere, and is asked again when its time is up.
        let config = Path::new(directory).join(".git/config").metadata();
        let config = config.and_then(|config| Ok((config.modified()?, config.len())));
        Self {
            config: config.ok(),
            at: Instant::now(),
        }
    }

    fn holds(&self, now: &Self) -> bool {
        self.config == now.config && now.at.duration_since(self.at) < ASKED_FOR
    }
}

impl Origins {
    /// Note on the board of `store` the address of each project here that has none yet.
    pub(super) fn note(&self, store: &TaskStore) -> Result<(), String> {
        let mut looked = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        // Before it is read: a save in between is then looked at once more.
        let now = store.state_signature();
        if now.is_none() {
            return Ok(());
        }
        if looked.at != now {
            let state = store.load().map_err(|error| error.to_string())?;
            looked.without = without_origin(&state);
            looked.at = now;
        }
        let Looked { without, none, .. } = &mut *looked;
        none.retain(|asked, _| without.iter().any(|(_, directory)| directory == asked));
        let mut found: Vec<(String, RepositoryOrigin)> = Vec::new();
        for (project, directory) in without {
            // Before git reads it, too.
            let asked = Asked::now(directory);
            if none
                .get(directory)
                .is_some_and(|before| before.holds(&asked))
            {
                continue;
            }
            match repository_origin(Path::new(directory)) {
                Some(origin) => found.push((project.clone(), origin)),
                None => {
                    none.insert(directory.clone(), asked);
                }
            }
        }
        if found.is_empty() {
            return Ok(());
        }
        // One that is not saved is found again for the next link.
        store.locked_transition_if_changed(|state| {
            let mut changed = false;
            for (project, origin) in found {
                let record = state.projects().get(&project);
                if record.is_none_or(|record| record.origin.is_none()) {
                    let set = state.set_project_origin(&project, origin, false);
                    // A project that is gone by now needs none.
                    changed |= set.unwrap_or(false);
                }
            }
            Ok(((), changed))
        })
    }
}

/// The projects without an address that are on this machine, each with a directory of it.
fn without_origin(state: &DomainState) -> Vec<(String, String)> {
    let of_tasks = state.tasks().iter().filter_map(|task| match &task.scope {
        TaskScope::Project { path } if !task.soft_deleted => Some(path.clone()),
        _ => None,
    });
    let keys: BTreeSet<String> = of_tasks.chain(state.projects().keys().cloned()).collect();
    let here = keys.into_iter().filter_map(|key| {
        let record = state.projects().get(&key);
        if record.is_some_and(|record| record.origin.is_some()) {
            return None;
        }
        let directory = match is_local_project_path(&key) {
            true => key.clone(),
            false => record?.local_checkouts.first()?.path.clone(),
        };
        Some((key, directory))
    });
    here.collect()
}
