//! What a board changed and has not saved, on its way to the machine that holds the store.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{DomainState, Task, UndoEntry, STORE_FORMAT_VERSION};

/// The unsaved part of a [`DomainState`]. Its document leaves most of that out, so it is named
/// here piece by piece: what a merge-save of the state itself would go by.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangeSet {
    /// The store format of the tasks in it.
    pub format: u32,
    /// The restore token of the state it was made on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_token: Option<String>,
    /// Each new task, and each changed one with the revision it was changed from.
    pub tasks: Vec<Task>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub projects: BTreeMap<String, ProjectChange>,
    /// Person names hidden from the assignee picker (true) or shown again.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub hidden: BTreeMap<String, bool>,
    /// The whole undo stack: an entry that was undone is only missing from it.
    pub undo: Vec<UndoEntry>,
    /// Tasks that became done, whose dependents may start.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub completed: Vec<Uuid>,
}

/// What changed of one project record. Where a project is checked out and where its tasks run
/// are not a board's to change this way.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
    /// Empty when the title was taken away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

impl DomainState {
    /// What this state changed since it was last loaded or saved.
    pub fn changes(&self) -> ChangeSet {
        let numbered = |task: &Task| match &task.notice {
            Some(notice) => notice.number.is_some(),
            None => task.number.is_some(),
        };
        ChangeSet {
            format: STORE_FORMAT_VERSION,
            restore_token: self.restore_token().map(str::to_string),
            tasks: self
                .tasks()
                .iter()
                .filter(|task| task.merge_base_revision.is_some() || !numbered(task))
                .map(|task| Task::clone(task))
                .collect(),
            projects: self.project_changes(),
            hidden: self.hidden_changes().clone(),
            undo: self.undo_stack.clone(),
            completed: self.completed.clone(),
        }
    }

    /// Make `changes` this freshly loaded state's own unsaved changes, as if they had been made
    /// on it. A merge-save then judges them against the store like any others.
    pub fn take_changes(&mut self, changes: ChangeSet) {
        if let Some(token) = changes.restore_token {
            self.set_restore_token(token);
        }
        for task in changes.tasks {
            self.put_changed_task(task);
        }
        for (key, change) in changes.projects {
            self.put_project_change(&key, change);
        }
        for (name, hidden) in changes.hidden {
            self.put_hidden_change(name, hidden);
        }
        self.undo_stack = changes.undo;
        self.completed = changes.completed;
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
    use super::super::{HumanStatus, ProvenanceOrigin, TaskScope};
    use super::*;

    fn saved(state: &mut DomainState) -> DomainState {
        state.assign_numbers_for_persistence();
        state.clear_merge_bases();
        state.take_completed();
        state.clone()
    }

    fn add(state: &mut DomainState, title: &str) -> Uuid {
        let scope = TaskScope::Project {
            path: "/w/app".into(),
        };
        state
            .create(title, None, scope, ProvenanceOrigin::Manual, None)
            .expect("create")
    }

    /// Over the wire and onto another copy of the same store.
    fn sent(from: &DomainState, onto: &DomainState) -> DomainState {
        let text = serde_json::to_string(&from.changes()).expect("json");
        let mut there = onto.clone();
        there.take_changes(serde_json::from_str(&text).expect("a change set"));
        there.merge_for_save(onto).expect("merge");
        there
    }

    #[test]
    fn a_state_with_nothing_unsaved_sends_no_task() {
        let mut state = DomainState::new();
        add(&mut state, "one");
        let state = saved(&mut state);
        let changes = state.changes();
        assert_eq!((changes.tasks.len(), changes.completed.len()), (0, 0));
        assert!(changes.projects.is_empty() && changes.hidden.is_empty());
    }

    /// Everything the document of a state leaves out arrives: without it an archive, a title, a
    /// hidden name or a release would be lost in silence.
    #[test]
    fn every_kind_of_unsaved_change_arrives() {
        let mut state = DomainState::new();
        let (first, second) = (add(&mut state, "first"), add(&mut state, "second"));
        let store = saved(&mut state);

        state.complete(first).expect("done");
        add(&mut state, "third");
        state.archive_project("/w/app").expect("archive");
        state.set_project_title("/w/app", "Atlas").expect("title");
        assert!(state.hide_assignee("dana"));

        let there = sent(&state, &store);
        assert_eq!(
            there.get(first).expect("task").status,
            HumanStatus::Done,
            "a change"
        );
        assert!(there.tasks().iter().any(|task| task.title == "third"));
        assert_eq!(there.get(second), store.get(second), "untouched");
        assert!(there.is_project_archived("/w/app"));
        assert_eq!(there.project_title("/w/app"), Some("Atlas"));
        assert!(there.hidden_assignees().contains("dana"));
        assert_eq!(there.completed, [first]);
        assert_eq!(there.undo_stack, state.undo_stack);

        // And what was taken away stays away.
        let mut state = there.clone();
        let store = saved(&mut state);
        state.set_project_title("/w/app", "").expect("title");
        state.unarchive_project("/w/app").expect("unarchive");
        let there = sent(&state, &store);
        assert_eq!(there.project_title("/w/app"), None);
        assert!(!there.is_project_archived("/w/app"));
    }

    #[test]
    fn an_undone_entry_does_not_come_back_with_the_merge() {
        let mut state = DomainState::new();
        let id = add(&mut state, "one");
        saved(&mut state);
        state.complete(id).expect("done");
        let store = saved(&mut state);
        assert_eq!(store.undo_len(), 1);
        state.undo().expect("undo");
        let there = sent(&state, &store);
        assert_eq!(there.get(id).expect("task").status, HumanStatus::Open);
        assert_eq!(there.undo_len(), 0);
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

    #[test]
    fn a_change_to_a_task_that_moved_on_is_refused() {
        let mut state = DomainState::new();
        let id = add(&mut state, "one");
        let mut store = saved(&mut state);
        state.complete(id).expect("done");
        store.archive_task(id).expect("archive");
        store.clear_merge_bases();
        let mut there = store.clone();
        there.take_changes(state.changes());
        there.merge_for_save(&store).expect_err("changed meanwhile");
    }
}
