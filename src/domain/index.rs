//! Lookups over a [`super::DomainState`]'s tasks, built once per change and shared by clones.

use std::collections::HashMap;
use std::sync::Arc;

use uuid::Uuid;

use super::Task;

/// Where each task sits and what waits on it, for one version of the task list.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DomainIndex {
    /// Position in the task list, by id.
    pub by_id: HashMap<Uuid, usize>,
    /// Position of the live task carrying each number: not deleted, not a notice row. The
    /// first one in task order when a damaged store repeats a number.
    pub by_number: HashMap<u64, usize>,
    /// For each number, the numbers of the live tasks whose `after` list names it, in task
    /// order.
    pub dependents: HashMap<u64, Vec<u64>>,
    /// Whether any project record is archived.
    pub has_archived_projects: bool,
}

impl DomainIndex {
    pub(super) fn build(tasks: &[Arc<Task>], has_archived_projects: bool) -> Self {
        let mut index = Self {
            by_id: HashMap::with_capacity(tasks.len()),
            by_number: HashMap::with_capacity(tasks.len()),
            dependents: HashMap::new(),
            has_archived_projects,
        };
        for (position, task) in tasks.iter().enumerate() {
            index.by_id.entry(task.id).or_insert(position);
            if task.soft_deleted || task.is_notice() {
                continue;
            }
            if let Some(number) = task.number {
                index.by_number.entry(number).or_insert(position);
                for prerequisite in &task.after {
                    let waiting = index.dependents.entry(*prerequisite).or_default();
                    // A repeated link in one `after` list counts once.
                    if waiting.last() != Some(&number) {
                        waiting.push(number);
                    }
                }
            }
        }
        index
    }

    /// The numbers of the tasks waiting on `number`, in task order.
    pub fn dependents_of(&self, number: u64) -> &[u64] {
        self.dependents.get(&number).map_or(&[], Vec::as_slice)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use uuid::Uuid;

    use super::DomainIndex;
    use crate::domain::{DomainState, HumanStatus, ProvenanceOrigin, Task, TaskScope};

    fn project() -> TaskScope {
        TaskScope::Project {
            path: "/repos/index".into(),
        }
    }

    fn create(state: &mut DomainState, title: &str) -> Uuid {
        state
            .create(title, None, project(), ProvenanceOrigin::Manual, None)
            .expect("create")
    }

    /// The cached index matches one built from scratch, and every lookup through it matches
    /// the plain scan the state does with no index built.
    fn assert_index_current(state: &DomainState) {
        let cached = state.index();
        let archived = !state.archived_projects().is_empty();
        assert_eq!(*cached, DomainIndex::build(state.tasks(), archived));
        let unindexed = state.clone_without_index();
        for task in state.tasks() {
            assert_eq!(state.get(task.id), unindexed.get(task.id));
            if let Some(number) = task.number {
                assert_eq!(
                    state.task_by_number(number).map(|task| task.id),
                    unindexed.task_by_number(number).map(|task| task.id),
                    "T{number}"
                );
                assert_eq!(state.before(number), unindexed.before(number), "T{number}");
            }
        }
    }

    #[test]
    fn the_index_follows_every_kind_of_change() {
        let mut state = DomainState::new();
        let first = create(&mut state, "first");
        let second = create(&mut state, "second");
        let third = create(&mut state, "third");
        state.assign_numbers_for_persistence();
        assert_index_current(&state);

        // A create and a removal with the index built: nothing else drops it.
        let unlinked = create(&mut state, "unlinked");
        assert_index_current(&state);
        assert!(state.get(unlinked).is_some());
        state.remove_tasks(&[unlinked].into_iter().collect());
        assert_index_current(&state);
        assert!(state.get(unlinked).is_none());

        state.set_after(second, &[1]).expect("link");
        state.set_after(third, &[1, 2]).expect("link");
        assert_index_current(&state);
        assert_eq!(state.index().dependents_of(1), [2, 3]);

        state.set_status(first, HumanStatus::Done).expect("done");
        assert_index_current(&state);

        state.soft_delete(second).expect("delete");
        assert_index_current(&state);
        assert_eq!(state.before(1), [3], "a deleted task waits on nothing");
        state.undo().expect("undo the delete");
        assert_index_current(&state);
        assert_eq!(state.before(1), [2, 3]);

        let mut disk = state.clone();
        let fourth = create(&mut disk, "from disk");
        disk.assign_numbers_for_persistence();
        disk.set_after(fourth, &[3]).expect("link");
        state.merge_tasks_from_disk(&disk);
        assert_index_current(&state);
        assert_eq!(state.before(3), [4]);

        state.remove_tasks(&[third].into_iter().collect());
        assert_index_current(&state);
        assert!(state.task_by_number(3).is_none());

        assert!(!state.index().has_archived_projects);
        state.archive_project("/repos/index").expect("archive");
        assert_index_current(&state);
        assert!(state.index().has_archived_projects);
    }

    #[test]
    fn a_clone_shares_every_task_until_one_changes() {
        let mut state = DomainState::new();
        let ids: Vec<Uuid> = (0..3)
            .map(|i| create(&mut state, &format!("t{i}")))
            .collect();
        state.assign_numbers_for_persistence();
        let mut copy = state.clone();
        for (original, cloned) in state.tasks().iter().zip(copy.tasks()) {
            assert!(Arc::ptr_eq(original, cloned), "a clone copies no task");
        }

        copy.set_status(ids[1], HumanStatus::Started)
            .expect("start");

        assert!(Arc::ptr_eq(&state.tasks()[0], &copy.tasks()[0]));
        assert!(!Arc::ptr_eq(&state.tasks()[1], &copy.tasks()[1]));
        assert!(Arc::ptr_eq(&state.tasks()[2], &copy.tasks()[2]));
        assert_eq!(
            state.get(ids[1]).map(|task| task.status),
            Some(HumanStatus::Open)
        );
        assert_eq!(
            copy.get(ids[1]).map(|task| task.status),
            Some(HumanStatus::Started)
        );

        let before: Vec<Arc<Task>> = copy.tasks().to_vec();
        copy.clear_merge_bases();
        copy.assign_numbers_for_persistence();
        for (was, now) in before.iter().zip(copy.tasks()) {
            if was.merge_base_revision.is_none() {
                assert!(
                    Arc::ptr_eq(was, now),
                    "a pass that changes nothing copies nothing"
                );
            }
        }
    }
}
