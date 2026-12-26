//! Taking over the tasks another machine's own store holds.
//!
//! Everything in that store is written from its point of view: its numbers, its paths, and "no
//! environment" for itself. Each is translated here, so no reference ever lands on a task,
//! directory or machine of this board that only looks the same.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use uuid::Uuid;

use super::{
    is_http_url, BlockOn, DomainError, DomainState, EnvId, EventDetail, Task, TaskEventKind,
    TaskScope,
};
use crate::scope::{parse_remote_project_key, remote_project_key};

/// One task an import added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedTask {
    pub id: Uuid,
    /// Its number in the store it came from.
    pub from: u64,
    /// Its number here.
    pub number: u64,
    pub title: String,
}

impl DomainState {
    /// Add every live task of `source`, the store of the registered environment `env`, in the
    /// order of their numbers there. Each gets the next free number here, and `after` lists,
    /// blocks and history follow. `here` is this board's own environment id, if it has one.
    ///
    /// Tasks keep their id, so one that is on the board already, or in `gone`, is skipped and
    /// repeating an import adds only what is new. Notices and deleted tasks stay behind.
    pub fn import_tasks(
        &mut self,
        env: &EnvId,
        here: Option<&EnvId>,
        mut source: DomainState,
        gone: &BTreeSet<Uuid>,
    ) -> Result<Vec<ImportedTask>, DomainError> {
        if !self.environments().contains_key(env) {
            return Err(DomainError::UnknownEnvironment(env.clone()));
        }
        self.assign_numbers_for_persistence();
        source.assign_numbers_for_persistence();
        let mut live: Vec<&Task> = source
            .tasks()
            .iter()
            .map(|task| &**task)
            .filter(|task| !task.soft_deleted && !task.is_notice())
            .collect();
        live.sort_by_key(|task| task.number);

        // Every number first: a link may point forward.
        let mut numbers = BTreeMap::new();
        let mut added = Vec::new();
        let mut next = self.next_task_number;
        for task in &live {
            let from = task.number.expect("numbers were just assigned");
            if let Some(known) = self.get(task.id) {
                if let Some(number) = known.number.filter(|_| !known.soft_deleted) {
                    numbers.insert(from, number);
                }
            } else if !gone.contains(&task.id) {
                numbers.insert(from, next);
                added.push((*task, from, next));
                next += 1;
            }
        }

        let view = View {
            env,
            here,
            env_name: self.environment_name(env).to_string(),
            numbers,
        };
        let mut projects = BTreeSet::new();
        let mut tasks = Vec::with_capacity(added.len());
        let mut imported = Vec::with_capacity(added.len());
        for (task, from, number) in added {
            let mut task = task.clone();
            task.env = match (&task.scope, source.env_of(&task)) {
                (TaskScope::Global, None) => None,
                (_, there) => view.env(there),
            };
            if let TaskScope::Project { path } = &task.scope {
                let key = self.imported_project(&view, path)?;
                projects.insert((path.clone(), key.clone()));
                task.scope = TaskScope::Project { path: key };
            }
            view.translate(&mut task);
            // One that is deleted there is waited on no more, and would be unknown here.
            task.after_ids.retain(|id| {
                let known = source.get(*id);
                known.is_none_or(|prerequisite| !prerequisite.soft_deleted)
            });
            task.number = Some(number);
            task.revision = Uuid::new_v4();
            task.merge_base_revision = None;
            imported.push(ImportedTask {
                id: task.id,
                from,
                number,
                title: task.title.clone(),
            });
            tasks.push(Arc::new(task));
        }

        for (path, key) in projects {
            let only_there = parse_remote_project_key(&key).is_some_and(|(owner, _)| owner == *env);
            if !only_there || self.projects().contains_key(&key) {
                continue;
            }
            // A title another project here has stays behind: titles are unique.
            let title = source
                .project_title(&path)
                .filter(|title| self.check_project_title(title, None).is_ok())
                .map(str::to_string);
            self.settle_remote_project(&key, env, title);
            if source.is_project_archived(&path) {
                self.archive_project(&key)?;
            }
        }
        self.tasks_mut().extend(tasks);
        self.next_task_number = next;
        Ok(imported)
    }

    /// The key here of the project at `path` in the imported store.
    fn imported_project(&self, view: &View<'_>, path: &str) -> Result<String, DomainError> {
        if let Some((owner, local)) = parse_remote_project_key(path) {
            // It knew this board's machine as another one, or a third machine as we do.
            if Some(&owner) == view.here {
                return Ok(local.to_string());
            }
            let known = self.project_at(&owner, local);
            return Ok(known.unwrap_or_else(|| path.to_string()));
        }
        self.project_at(view.env, path)
            .or_else(|| remote_project_key(view.env, path))
            .ok_or_else(|| DomainError::UnmappedProject(path.to_string()))
    }
}

/// How the imported store's words read here.
struct View<'a> {
    env: &'a EnvId,
    here: Option<&'a EnvId>,
    env_name: String,
    /// Numbers there to numbers here, for every task that is on this board afterwards.
    numbers: BTreeMap<u64, u64>,
}

impl View<'_> {
    /// An environment it names: "none" is itself, and this board's machine is "none" here.
    fn env(&self, there: Option<EnvId>) -> Option<EnvId> {
        match there {
            None => Some(self.env.clone()),
            Some(id) if Some(&id) == self.here => None,
            id => id,
        }
    }

    /// Who a record waits on. A task that did not come along becomes text naming where it is,
    /// since its bare number would be another task here.
    fn on(&self, on: &mut BlockOn) {
        if let BlockOn::Task(number) = on {
            *on = match self.numbers.get(number) {
                Some(number) => BlockOn::Task(*number),
                None => BlockOn::Other(format!("T{number} on {}", self.env_name)),
            };
        }
    }

    fn translate(&self, task: &mut Task) {
        // A number no live task carries waits on nothing, so it goes.
        task.after = task
            .after
            .iter()
            .filter_map(|number| self.numbers.get(number).copied())
            .collect();
        for block in task.block.iter_mut().chain(&mut task.past_blocks) {
            self.on(&mut block.on);
        }
        if let Some(dispatch) = &mut task.dispatch {
            dispatch.env = self.env(dispatch.env.take());
        }
        for artifact in &mut task.artifacts {
            if !is_http_url(&artifact.target) {
                artifact.env = self.env(artifact.env.take());
            }
        }
        for event in &mut task.history {
            if let Some(detail) = &mut event.detail {
                self.detail(event.kind, detail);
            }
        }
    }

    fn detail(&self, kind: TaskEventKind, detail: &mut EventDetail) {
        detail.after = detail
            .after
            .and_then(|number| self.numbers.get(&number).copied());
        for on in detail.on_from.iter_mut().chain(&mut detail.on_to) {
            self.on(on);
        }
        let on_a_machine = match kind {
            TaskEventKind::Dispatched => true,
            TaskEventKind::ArtifactAdded
            | TaskEventKind::ArtifactLabeled
            | TaskEventKind::ArtifactRemoved => detail
                .artifact
                .as_deref()
                .is_some_and(|target| !is_http_url(target)),
            _ => false,
        };
        if on_a_machine {
            detail.env = self.env(detail.env.take());
        }
    }
}

#[cfg(test)]
mod tests;
