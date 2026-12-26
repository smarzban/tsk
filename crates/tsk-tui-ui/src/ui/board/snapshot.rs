//! The board's read-only copy of the store: shared task handles plus the lookups every frame
//! needs, built once per sync instead of once per paint.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use uuid::Uuid;

use crate::domain::{DomainState, Task};
use crate::placement::Placement;

/// Snapshot ids are process-unique, so a cache keyed on one never matches a different
/// snapshot, even after a reload restarts the domain's own version counter.
static NEXT_SNAPSHOT_ID: AtomicU64 = AtomicU64::new(1);

/// The tasks and project records one board session reads, shared with the domain state it
/// was taken from (no task is copied) and with any preview seat built from it.
#[derive(Debug)]
pub struct BoardSnapshot {
    id: u64,
    tasks: Vec<Arc<Task>>,
    archived_projects: BTreeSet<String>,
    project_titles: BTreeMap<String, String>,
    /// Which machine each task and project is on.
    placement: Placement,
    by_id: OnceLock<HashMap<Uuid, usize>>,
}

impl Default for BoardSnapshot {
    fn default() -> Self {
        Self::new(Vec::new(), BTreeSet::new(), BTreeMap::new())
    }
}

impl BoardSnapshot {
    pub(crate) fn new(
        tasks: Vec<Arc<Task>>,
        archived_projects: BTreeSet<String>,
        project_titles: BTreeMap<String, String>,
    ) -> Self {
        Self {
            id: NEXT_SNAPSHOT_ID.fetch_add(1, Ordering::Relaxed),
            tasks,
            archived_projects,
            project_titles,
            placement: Placement::default(),
            by_id: OnceLock::new(),
        }
    }

    /// The tasks and project records of `state`, sharing its task handles.
    pub(crate) fn from_domain(state: &DomainState) -> Self {
        Self {
            placement: Placement::of(state),
            ..Self::new(
                state.tasks().to_vec(),
                state.archived_projects(),
                state.project_titles(),
            )
        }
    }

    /// Owned tasks wrapped once, for boards built without a domain state (tests, fixtures).
    pub(crate) fn from_tasks(tasks: Vec<Task>) -> Self {
        Self::new(
            tasks.into_iter().map(Arc::new).collect(),
            BTreeSet::new(),
            BTreeMap::new(),
        )
    }

    /// A process-unique id: two snapshots never share one.
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn tasks(&self) -> &[Arc<Task>] {
        &self.tasks
    }

    pub(crate) fn archived_projects(&self) -> &BTreeSet<String> {
        &self.archived_projects
    }

    pub(crate) fn project_titles(&self) -> &BTreeMap<String, String> {
        &self.project_titles
    }

    pub(crate) fn placement(&self) -> &Placement {
        &self.placement
    }

    /// The task with `id`, by index rather than by scanning.
    pub(crate) fn task(&self, id: Uuid) -> Option<&Task> {
        let index = self.by_id.get_or_init(|| {
            let mut by_id = HashMap::with_capacity(self.tasks.len());
            for (position, task) in self.tasks.iter().enumerate() {
                by_id.entry(task.id).or_insert(position);
            }
            by_id
        });
        index.get(&id).map(|&position| &*self.tasks[position])
    }
}
