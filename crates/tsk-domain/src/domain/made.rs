//! What was done to a board in memory and is not saved, on its way to the machine that holds it.

use std::collections::{BTreeMap, HashMap};

use uuid::Uuid;

use super::{DomainState, Task};

/// The unsaved part of a [`DomainState`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Made {
    /// The tasks the board does not have yet, in the order they were added.
    pub new: Vec<Task>,
    /// The tasks it has, each with the revision it was changed from.
    pub changed: Vec<Task>,
    pub projects: BTreeMap<String, ProjectChange>,
    /// Person names hidden from the assignee picker (true) or shown again.
    pub hidden: BTreeMap<String, bool>,
}

/// What changed of one project record. Where a project is checked out and where its tasks run
/// are not a board's to change this way.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectChange {
    pub archived: Option<bool>,
    /// Empty when the title was taken away.
    pub title: Option<String>,
    /// The title that was there before, when that changed.
    pub title_was: Option<String>,
    /// Which change of it this is. The same one made again is another.
    pub title_change: Option<Uuid>,
}

impl DomainState {
    /// What this state changed since it was last loaded or saved. Only a saved task has a number.
    pub fn made(&self) -> Made {
        let is_new = |task: &Task| task.number.is_none() && !task.is_notice();
        let tasks = self.tasks().iter();
        let (new, known): (Vec<_>, Vec<_>) = tasks.partition(|task| is_new(task));
        let changed = known.into_iter();
        let changed = changed.filter(|task| task.merge_base_revision.is_some());
        Made {
            new: new.into_iter().map(|task| Task::clone(task)).collect(),
            changed: changed.map(|task| Task::clone(task)).collect(),
            projects: self.project_changes(),
            hidden: self.hidden_changes().clone(),
        }
    }

    /// What was done to `saved` that made it into this state, however many steps it took. Its new
    /// tasks may have their numbers.
    pub fn made_since(&self, saved: &DomainState) -> Made {
        let mut made = Made {
            projects: self.project_changes(),
            hidden: self.hidden_changes().clone(),
            ..Made::default()
        };
        for task in self.tasks() {
            match saved.get(task.id).map(|before| before.revision) {
                None => made.new.push(Task::clone(task)),
                Some(before) if before == task.revision => {}
                Some(before) => made.changed.push(Task {
                    merge_base_revision: Some(before),
                    ..Task::clone(task)
                }),
            }
        }
        made
    }

    /// Make all that was done to each task since `saved` one change of it. A merge-save takes a
    /// task that changed several times only as a change of the revision the store has.
    pub fn as_one_change_since(&mut self, saved: &DomainState) {
        // Each board is gone through once, however many tasks it has: few of them changed.
        let changed = self.tasks().iter().filter_map(|task| {
            let base = task.merge_base_revision?;
            Some((task.id, (task.revision, base)))
        });
        let changed: HashMap<Uuid, (Uuid, Uuid)> = changed.collect();
        if changed.is_empty() {
            return;
        }
        let several = saved.tasks().iter().filter_map(|task| {
            let (now, base) = changed.get(&task.id)?;
            let before = task.revision;
            (*now != before && *base != before).then_some((task.id, before))
        });
        let several: HashMap<Uuid, Uuid> = several.collect();
        self.update_tasks_where(
            |task| several.contains_key(&task.id),
            |task| task.merge_base_revision = several.get(&task.id).copied(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Assignee, ProvenanceOrigin, TaskScope};
    use super::*;

    fn add(state: &mut DomainState, title: &str) -> Uuid {
        let scope = TaskScope::Project {
            path: "/w/app".into(),
        };
        let id = state.create(title, None, scope, ProvenanceOrigin::Manual, None);
        id.expect("create")
    }

    fn saved(state: &mut DomainState) -> DomainState {
        state.assign_numbers_for_persistence();
        state.clear_merge_bases();
        state.clone()
    }

    #[test]
    fn only_what_was_done_since_is_made() {
        let mut state = DomainState::new();
        let [one, two] = ["one", "two"].map(|title| add(&mut state, title));
        let before = saved(&mut state);
        assert_eq!(state.made(), Made::default());
        assert_eq!(state.made_since(&before), Made::default());

        // Twice changed is changed once, from what was saved.
        state.add_step(one, "a").expect("step");
        state.add_step(one, "b").expect("step");
        let new = add(&mut state, "three");
        for title in ["At", "Atlas"] {
            state.set_project_title("/w/app", title).expect("title");
        }
        let dana = Some(Assignee::person("dana"));
        state.assign(two, dana).expect("assign");
        assert!(state.hide_assignee("dana"));

        let ids = |tasks: &[Task]| tasks.iter().map(|task| task.id).collect::<Vec<_>>();
        for made in [state.made(), state.made_since(&before)] {
            assert_eq!(ids(&made.new), [new]);
            assert_eq!(ids(&made.changed), [one, two]);
            assert_eq!(made.projects["/w/app"].title.as_deref(), Some("Atlas"));
            assert_eq!(made.projects["/w/app"].title_was, None);
            assert_eq!(made.hidden, [("dana".to_string(), true)].into());
        }
        state.assign_numbers_for_persistence();
        let made = state.made_since(&before);
        assert_eq!(ids(&made.new), [new], "its number does not make it saved");
        let base = before.get(one).map(|task| task.revision);
        assert_eq!(made.changed[0].merge_base_revision, base);

        saved(&mut state);
        for title in ["Atla", "Atl"] {
            state.set_project_title("/w/app", title).expect("title");
        }
        let was = state.made().projects["/w/app"].title_was.clone();
        assert_eq!(was.as_deref(), Some("Atlas"), "as it was saved");
    }

    #[test]
    fn several_changes_of_one_task_are_saved_as_one() {
        let mut state = DomainState::new();
        let (id, other) = (add(&mut state, "one"), add(&mut state, "two"));
        let store = saved(&mut state);
        for _ in 0..2 {
            state.add_step(id, "a step").expect("step");
        }
        let mut twice = state.clone();
        twice.merge_for_save(&store).expect_err("two changes");
        state.as_one_change_since(&store);
        state.merge_for_save(&store).expect("one change");
        assert_eq!(state.get(id).expect("task").steps.len(), 2);
        assert_eq!(state.get(other), store.get(other));
        // It is still refused where the task moved on.
        let mut moved = store.clone();
        moved.archive_task(id).expect("archive");
        moved.clear_merge_bases();
        state.merge_for_save(&moved).expect_err("changed meanwhile");
    }
}
