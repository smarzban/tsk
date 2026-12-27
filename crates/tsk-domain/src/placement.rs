//! Which machine each task and project of a board is on, worked out once per board state for
//! whatever paints, filters or searches it.

use std::collections::{BTreeMap, HashMap, HashSet};

use uuid::Uuid;

use crate::domain::{Checkout, DomainState, EnvId, ProjectRecord, TargetEnv, Task, TaskScope};
use crate::scope::{is_local_project_path, parse_remote_project_key, ProjectKeys};

/// What people call the board's own machine, beside its environments.
pub const LOCAL: &str = "local";

/// Where a board's tasks and projects are. Empty for a board that knows no other machine, which
/// then says nothing about machines anywhere.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Placement {
    envs: BTreeMap<EnvId, Env>,
    /// Where each task is that is not on the board's own machine.
    tasks: HashMap<Uuid, TargetEnv>,
    /// The projects that are on another machine too, or only there, by stored key.
    projects: BTreeMap<String, Places>,
    /// Another spelling of a key of `projects` that some task has.
    aliases: HashMap<String, String>,
    /// Where a task of a project runs when it names no machine itself, by the path a task or a
    /// record has for it. A path that is not here runs on the board's own.
    targets: HashMap<String, TargetEnv>,
    /// The tasks whose agent is still to be launched on another machine, and whether the owner
    /// approved that.
    approved: HashMap<Uuid, bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Env {
    name: String,
    /// The board knows it. One that was unlinked goes by its id while a task is still there.
    linked: bool,
}

/// Where one project is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Places {
    /// Its path on the board's own machine, when it is there.
    pub local: Option<String>,
    /// Its path on each other machine.
    pub on: BTreeMap<EnvId, String>,
}

impl Placement {
    pub fn of(state: &DomainState) -> Self {
        let scoped = |task: &Task| match &task.scope {
            TaskScope::Project { path } => !is_local_project_path(path),
            TaskScope::Global => false,
        };
        let dispatched = |task: &Task| task.dispatch.as_ref().is_some_and(|run| run.env.is_some());
        let says = |(key, record): (&String, &ProjectRecord)| {
            !record.checkouts.is_empty()
                || record.default_env.is_some()
                || !is_local_project_path(key)
        };
        let known = !state.environments().is_empty()
            || state.projects().iter().any(says)
            || state
                .tasks()
                .iter()
                .any(|task| task.env.is_some() || dispatched(task) || scoped(task));
        if !known {
            return Self::default();
        }

        let mut placement = Self::default();
        for (id, record) in state.environments() {
            placement.envs.insert(
                id.clone(),
                Env {
                    name: record.name.clone(),
                    linked: true,
                },
            );
        }
        for (key, record) in state.projects() {
            placement.place(key, record);
        }
        // Every path of the board is looked up once, not compared with each record: that would
        // ask the disk about every pair.
        let placed = state.placed_projects();
        let stored = state.projects().keys().map(String::as_str);
        let elsewhere = stored.clone().filter(|key| !is_local_project_path(key));
        let keys = ProjectKeys::new(placed.iter().map(|(key, _)| *key).chain(elsewhere));
        let records: HashMap<&str, &ProjectRecord> = placed.into_iter().collect();
        let paths = state.tasks().iter().filter_map(|task| match &task.scope {
            TaskScope::Project { path } => Some(path.as_str()),
            TaskScope::Global => None,
        });
        let mut seen = HashSet::new();
        for path in stored.chain(paths) {
            if !seen.insert(path) {
                continue;
            }
            let key = keys.find(path);
            placement.name_project(path, key);
            let record = key.and_then(|key| records.get(key).copied());
            let target = DomainState::project_target(path, record);
            if target != TargetEnv::Local {
                placement.targets.insert(path.to_string(), target);
            }
        }
        for task in state.tasks() {
            let target = match &task.dispatch {
                Some(run) if !run.cleaned => run.env.clone().into(),
                _ => placement.target(&task.scope, task.env.as_ref()),
            };
            if let TargetEnv::Remote(env) = &target {
                placement.envs.entry(env.clone()).or_insert_with(|| Env {
                    name: env.to_string(),
                    linked: false,
                });
            }
            if target != TargetEnv::Local {
                placement.tasks.insert(task.id, target);
                if let Some(approved) = state.launch_approved(task.id) {
                    placement.approved.insert(task.id, approved);
                }
            }
        }
        placement
    }

    /// Whether the owner approved the launch of `task` on another machine as it is now. `None` where
    /// none is ahead.
    pub fn launch_approved(&self, task: Uuid) -> Option<bool> {
        self.approved.get(&task).copied()
    }

    /// Note where the project `key` is, when that is on another machine at all: on each, the
    /// checkout its tasks run in.
    fn place(&mut self, key: &str, record: &ProjectRecord) {
        let first = |there: &[Checkout]| there.first().map(|checkout| checkout.path.clone());
        let mut on: BTreeMap<EnvId, String> = record
            .checkouts
            .iter()
            .filter_map(|(env, there)| Some((env.clone(), first(there)?)))
            .collect();
        if let Some((env, path)) = parse_remote_project_key(key) {
            on.entry(env).or_insert_with(|| path.to_string());
        }
        let is_path = is_local_project_path(key);
        let local = if is_path {
            Some(key.to_string())
        } else {
            first(&record.local_checkouts)
        };
        if !on.is_empty() || !is_path {
            self.projects.insert(key.to_string(), Places { local, on });
        }
    }

    /// Note which project a task calls `path`: another spelling of the stored `key`, or a
    /// project of another machine that has no record of its own.
    fn name_project(&mut self, path: &str, key: Option<&str>) {
        if self.projects.contains_key(path) {
            return;
        }
        if let Some(key) = key.filter(|key| self.projects.contains_key(*key)) {
            self.aliases.insert(path.to_string(), key.to_string());
        } else if !is_local_project_path(path) {
            self.place(path, &ProjectRecord::default());
        }
    }

    /// Whether the board says anything about other machines.
    pub fn any(&self) -> bool {
        !self.envs.is_empty() || !self.projects.is_empty()
    }

    /// Where the task `id` is, as [`DomainState::resolve_target_env`] has it. `None` for the
    /// board's own machine.
    pub fn task_target(&self, id: Uuid) -> Option<&TargetEnv> {
        self.tasks.get(&id)
    }

    /// The one other machine the task `id` is on. `None` for the board's own, and while nothing
    /// says which of several it is ([`Self::task_target`]).
    pub fn env(&self, id: Uuid) -> Option<&EnvId> {
        match self.tasks.get(&id)? {
            TargetEnv::Remote(env) => Some(env),
            _ => None,
        }
    }

    /// Where a task in `scope` runs when its own machine is `env`, as
    /// [`DomainState::target_for`] has it.
    pub fn target(&self, scope: &TaskScope, env: Option<&EnvId>) -> TargetEnv {
        if let Some(env) = env {
            return TargetEnv::Remote(env.clone());
        }
        match scope {
            TaskScope::Project { path } => self.targets.get(path).cloned(),
            TaskScope::Global => None,
        }
        .unwrap_or(TargetEnv::Local)
    }

    /// What people call `env`.
    pub fn name<'a>(&'a self, env: &'a EnvId) -> &'a str {
        self.envs.get(env).map_or(env.as_str(), |env| &env.name)
    }

    /// The names its row has for the task `id`: of the machine it is on, or of each it may go
    /// to. None for one on the board's own.
    pub fn env_names(&self, id: Uuid) -> Vec<&str> {
        let on = match self.tasks.get(&id) {
            Some(TargetEnv::Remote(env)) => std::slice::from_ref(env),
            Some(TargetEnv::Ambiguous(on)) => on,
            Some(TargetEnv::Local) | None => &[],
        };
        on.iter().map(|env| self.name(env)).collect()
    }

    /// Every environment that joined the board, by name.
    pub fn linked(&self) -> Vec<&EnvId> {
        self.by_name(|env| env.linked)
    }

    /// Every environment that joined the board or has a task of it, by name.
    pub fn envs(&self) -> Vec<&EnvId> {
        self.by_name(|_| true)
    }

    fn by_name(&self, wanted: impl Fn(&Env) -> bool) -> Vec<&EnvId> {
        let mut envs: Vec<_> = self.envs.iter().filter(|(_, env)| wanted(env)).collect();
        envs.sort_by_key(|(id, env)| (env.name.to_lowercase(), *id));
        envs.into_iter().map(|(id, _)| id).collect()
    }

    /// Where the project at `path` is, `None` when it is on the board's own machine alone.
    pub fn places(&self, path: &str) -> Option<&Places> {
        let key = self.aliases.get(path).map_or(path, String::as_str);
        self.projects.get(key)
    }

    /// The projects that are on another machine, by stored key.
    pub fn projects(&self) -> impl Iterator<Item = &str> {
        self.projects.keys().map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ProvenanceOrigin;

    fn add(state: &mut DomainState, scope: TaskScope) -> Uuid {
        let origin = ProvenanceOrigin::Manual;
        state.create("t", None, scope, origin, None).expect("task")
    }

    fn project(path: &str) -> TaskScope {
        TaskScope::Project { path: path.into() }
    }

    #[test]
    fn a_board_of_one_machine_places_nothing() {
        let mut state = DomainState::new();
        add(&mut state, TaskScope::Global);
        add(&mut state, project("/w/app"));
        state.set_project_title("/w/app", "App").expect("title");
        let placement = Placement::of(&state);
        assert_eq!(placement, Placement::default());
        assert!(!placement.any());
    }

    #[test]
    fn tasks_and_projects_are_where_the_store_says() {
        let mut state = DomainState::new();
        let [vps, gpu] = ["vps-1", "gpu-2"].map(|id| EnvId::parse(id).expect("id"));
        state.register_environment(&vps, "vps").expect("env");
        state.register_environment(&gpu, "alpha").expect("env");
        let checkout = state.add_checkout("/w/app", Some(&vps), "/srv/app");
        checkout.expect("checkout");
        let key = crate::scope::remote_project_key(&gpu, "/srv/train").expect("key");
        let here = add(&mut state, project("/w/app"));
        let there = add(&mut state, project(&key));
        let sent = add(&mut state, TaskScope::Global);
        state.set_task_env(sent, Some(vps.clone())).expect("env");

        let placement = Placement::of(&state);
        assert!(placement.any());
        assert_eq!(placement.env(here), None, "a checkout sends nobody there");
        assert_eq!(placement.env_names(there), ["alpha"]);
        assert_eq!(placement.env(sent), Some(&vps));
        for id in [here, there, sent] {
            let task = state.get(id).expect("task");
            let own = task.env.as_ref();
            let target = placement.target(&task.scope, own);
            assert_eq!(target, state.target_for(&task.scope, own));
        }
        assert_eq!(placement.linked(), [&gpu, &vps], "by name");
        let app = placement.places("/w/app").expect("places");
        assert_eq!(app.local.as_deref(), Some("/w/app"));
        assert_eq!(app.on, [(vps.clone(), "/srv/app".to_string())].into());
        let train = placement.places(&key).expect("places");
        assert_eq!(train.local, None);
        assert_eq!(train.on, [(gpu.clone(), "/srv/train".to_string())].into());

        // Unlinked, its task is still there. It goes by its id.
        state.unregister_environment(&vps);
        let placement = Placement::of(&state);
        assert_eq!(placement.linked(), [&gpu]);
        assert_eq!(placement.envs(), [&gpu, &vps]);
        assert_eq!(placement.env_names(sent), ["vps-1"]);
    }

    #[test]
    fn a_task_that_may_go_to_two_machines_is_on_neither() {
        let mut state = DomainState::new();
        let [vps, gpu] = ["vps-1", "gpu-2"].map(|id| EnvId::parse(id).expect("id"));
        state.register_environment(&vps, "vps").expect("env");
        state.register_environment(&gpu, "gpu").expect("env");
        let key = crate::scope::remote_project_key(&gpu, "/srv/train").expect("key");
        let task = add(&mut state, project(&key));
        let checkout = state.add_checkout(&key, Some(&vps), "/home/train");
        checkout.expect("checkout");
        let placement = Placement::of(&state);
        let both = TargetEnv::Ambiguous(vec![gpu.clone(), vps.clone()]);
        assert_eq!(placement.task_target(task), Some(&both));
        assert_eq!(placement.env(task), None);
        assert_eq!(placement.env_names(task), ["gpu", "vps"]);

        state.set_task_env(task, Some(vps.clone())).expect("env");
        let placement = Placement::of(&state);
        assert_eq!(placement.env(task), Some(&vps));
        assert_eq!(placement.env_names(task), ["vps"]);
    }

    /// Every task path is a link to a checked out project, so none is found as text.
    #[cfg(unix)]
    #[test]
    fn other_spellings_are_found_with_one_disk_lookup_for_each_path() {
        const PROJECTS: usize = 30;
        let root = std::env::temp_dir().join(format!("tsk-placement-{}", Uuid::new_v4()));
        let mut state = DomainState::new();
        let vps = EnvId::parse("vps-1").expect("id");
        state.register_environment(&vps, "vps").expect("env");
        let mut linked = Vec::new();
        for number in 0..PROJECTS {
            let [real, link] = ["real", "link"].map(|kind| root.join(format!("{kind}-{number}")));
            std::fs::create_dir_all(&real).expect("project");
            std::os::unix::fs::symlink(&real, &link).expect("link");
            let [real, link] = [real, link].map(|path| path.to_string_lossy().into_owned());
            let there = format!("/srv/{number}");
            state.add_checkout(&real, Some(&vps), &there).expect("path");
            // The odd ones run there by default.
            if number % 2 == 1 {
                state.run_project_on(&real, &vps);
            }
            linked.push((add(&mut state, project(&link)), real, link));
        }
        let before = crate::scope::disk_lookups();
        let placement = Placement::of(&state);
        let asked = crate::scope::disk_lookups() - before;
        assert!(asked <= 2 * PROJECTS, "{asked} lookups");
        for (number, (task, real, link)) in linked.iter().enumerate() {
            let places = placement.places(link).expect("the same project");
            assert_eq!(places.local.as_ref(), Some(real));
            assert_eq!(places.on[&vps], format!("/srv/{number}"));
            let expected = (number % 2 == 1).then_some(&vps);
            assert_eq!(placement.env(*task), expected, "{number}");
            let resolved = state.resolve_target_env(state.get(*task).expect("task"));
            assert_eq!(placement.target(&project(link), None), resolved);
        }
        std::fs::remove_dir_all(&root).expect("clean up");
    }
}
