//! What the projects on this machine are clones of, so that a clone on a device is told to be one of
//! them. Home looks by itself, before it lets a device ask: no request runs git here.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use crate::domain::{DomainState, RepositoryOrigin, TaskScope};
use crate::repository::repository_origin;
use crate::scope::is_local_project_path;
use crate::store::{StoreSignature, TaskStore};

#[derive(Default)]
pub(super) struct Origins(Mutex<Looked>);

#[derive(Default)]
struct Looked {
    /// The store as it was looked through last.
    at: Option<StoreSignature>,
    /// The directories that were asked. One without an address is not asked for every device.
    asked: BTreeSet<String>,
}

impl Origins {
    /// Note on the board of `store` the address of each project here that has none yet.
    pub(super) fn note(&self, store: &TaskStore) -> Result<(), String> {
        let mut looked = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let now = store.state_signature();
        if now.is_none() || looked.at == now {
            return Ok(());
        }
        let state = store.load().map_err(|error| error.to_string())?;
        let mut found: Vec<(String, RepositoryOrigin)> = Vec::new();
        for (project, directory) in without_origin(&state) {
            if looked.asked.insert(directory.clone()) {
                let origin = repository_origin(Path::new(&directory));
                found.extend(origin.map(|origin| (project, origin)));
            }
        }
        if !found.is_empty() {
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
            })?;
        }
        looked.at = store.state_signature();
        Ok(())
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
