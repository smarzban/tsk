//! Undo stack for soft-delete, complete, status changes, steps, artifacts, archive, assignment, base,
//! environment, checkout, block, who a block or review waits on, `after`, a start that dispatched, and a name removed
//! from the assignee picker.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    Artifact, AssigneeKind, Block, BlockOn, CheckoutMode, DomainError, DomainState, EnvId,
    HumanStatus, Step,
};

/// Maximum undo entries retained in a saved document.
pub const UNDO_CAP: usize = 50;

/// What a done entry written before store v6 restores: `open`.
fn pre_v6_previous() -> HumanStatus {
    HumanStatus::Open
}

/// One reversible user action on the undo stack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UndoEntry {
    SoftDelete {
        id: Uuid,
        expected_revision: Uuid,
    },
    /// A done; reversing restores `previous`. An entry written before store v6 carries no
    /// `previous` and reads as `open`, the status such an undo always went back to.
    Complete {
        id: Uuid,
        #[serde(default = "pre_v6_previous")]
        previous: HumanStatus,
        expected_revision: Uuid,
    },
    /// An assignment; reversing restores `previous` with its kind. An entry written before
    /// store v6 carries no kind and reads as an agent, the only kind there was.
    Assign {
        id: Uuid,
        previous: Option<String>,
        #[serde(default, skip_serializing_if = "AssigneeKind::is_agent")]
        previous_kind: AssigneeKind,
        expected_revision: Uuid,
    },
    SetBase {
        id: Uuid,
        previous: Option<String>,
        expected_revision: Uuid,
    },
    /// A change to the environment a task runs on; reversing puts `previous` back.
    SetEnv {
        id: Uuid,
        previous: Option<EnvId>,
        expected_revision: Uuid,
    },
    /// A change to where a task's agent works; reversing puts `previous` back.
    SetCheckout {
        id: Uuid,
        previous: Option<CheckoutMode>,
        expected_revision: Uuid,
    },
    /// A block opened by the board; reversing drops it and restores `previous`.
    Block {
        id: Uuid,
        previous: HumanStatus,
        expected_revision: Uuid,
    },
    /// A board start: one that dispatched, or a start-only row of the bulk start card (inside
    /// a batch). Reversing restores `previous` and leaves any agent and dispatch record in place.
    Start {
        id: Uuid,
        previous: HumanStatus,
        expected_revision: Uuid,
    },
    /// A plain status change on the board (a start that launched nothing, ready, open, an
    /// unblock); reversing restores `previous`.
    Status {
        id: Uuid,
        previous: HumanStatus,
        expected_revision: Uuid,
    },
    /// A change to a task's steps (tick, untick, add, remove, or new text); reversing puts the
    /// `previous` steps back.
    Steps {
        id: Uuid,
        previous: Vec<Step>,
        expected_revision: Uuid,
    },
    /// A change to a task's artifacts (added, relabeled, or removed); reversing puts the
    /// `previous` list back.
    Artifacts {
        id: Uuid,
        previous: Vec<Artifact>,
        expected_revision: Uuid,
    },
    /// New text on the open block or review round; reversing puts the `previous` text back on
    /// the same record. Its replies are not part of the edit, so `previous` carries none.
    /// Nothing records one any more: it is read from the stores tsk 0.15 wrote.
    EditRecord {
        id: Uuid,
        previous: Box<Block>,
        expected_revision: Uuid,
    },
    /// A board archive or unarchive (`ctrl+f`); reversing puts the `previous` flag back.
    Archive {
        id: Uuid,
        previous: bool,
        expected_revision: Uuid,
    },
    /// A change to a task's `after` list (set, chain, or a delete that unlinked it); reversing
    /// puts `previous` back.
    SetAfter {
        id: Uuid,
        previous: Vec<u64>,
        /// The prerequisites it named by id then.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        previous_ids: Vec<Uuid>,
        expected_revision: Uuid,
    },
    /// A change to who the open block or review round waits on; reversing puts `previous`
    /// back on the same record.
    SetOn {
        id: Uuid,
        previous: BlockOn,
        expected_revision: Uuid,
    },
    /// A person name removed from the assignee picker; reversing puts it back. It targets no
    /// task, so no revision guard applies.
    HideAssignee {
        name: String,
        /// Tells it from the same removal made another time, as a revision does for a task.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nonce: Option<Uuid>,
    },
    /// An assignment put a removed name back on the picker; reversing hides it again. It rides
    /// in the assignment's entry, or alone when the assignment changed nothing else.
    ShowAssignee {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nonce: Option<Uuid>,
    },
    /// A project's title set, changed, or cleared; reversing puts `previous` back. It targets
    /// no task: it is live while the project still carries `title`.
    ProjectTitle {
        path: String,
        previous: Option<String>,
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nonce: Option<Uuid>,
    },
    Batch {
        entries: Vec<UndoEntry>,
    },
}

impl UndoEntry {
    /// Return the single-task entries in action order, flattening nested batches.
    pub fn leaf_entries(&self) -> Vec<&UndoEntry> {
        fn collect<'a>(entry: &'a UndoEntry, leaves: &mut Vec<&'a UndoEntry>) {
            match entry {
                UndoEntry::Batch { entries } => {
                    for child in entries {
                        collect(child, leaves);
                    }
                }
                UndoEntry::SoftDelete { .. }
                | UndoEntry::Complete { .. }
                | UndoEntry::Assign { .. }
                | UndoEntry::SetBase { .. }
                | UndoEntry::SetEnv { .. }
                | UndoEntry::SetCheckout { .. }
                | UndoEntry::Block { .. }
                | UndoEntry::Start { .. }
                | UndoEntry::Status { .. }
                | UndoEntry::Steps { .. }
                | UndoEntry::Artifacts { .. }
                | UndoEntry::EditRecord { .. }
                | UndoEntry::Archive { .. }
                | UndoEntry::SetAfter { .. }
                | UndoEntry::SetOn { .. }
                | UndoEntry::HideAssignee { .. }
                | UndoEntry::ShowAssignee { .. }
                | UndoEntry::ProjectTitle { .. } => leaves.push(entry),
            }
        }

        let mut leaves = Vec::new();
        collect(self, &mut leaves);
        leaves
    }

    pub fn targets(&self) -> Vec<(Uuid, Uuid)> {
        self.leaf_entries()
            .into_iter()
            .filter_map(|entry| match *entry {
                UndoEntry::SoftDelete {
                    id,
                    expected_revision,
                }
                | UndoEntry::Complete {
                    id,
                    expected_revision,
                    ..
                }
                | UndoEntry::Assign {
                    id,
                    expected_revision,
                    ..
                }
                | UndoEntry::SetBase {
                    id,
                    expected_revision,
                    ..
                }
                | UndoEntry::SetEnv {
                    id,
                    expected_revision,
                    ..
                }
                | UndoEntry::SetCheckout {
                    id,
                    expected_revision,
                    ..
                }
                | UndoEntry::Block {
                    id,
                    expected_revision,
                    ..
                }
                | UndoEntry::Start {
                    id,
                    expected_revision,
                    ..
                }
                | UndoEntry::Status {
                    id,
                    expected_revision,
                    ..
                }
                | UndoEntry::Steps {
                    id,
                    expected_revision,
                    ..
                }
                | UndoEntry::Artifacts {
                    id,
                    expected_revision,
                    ..
                }
                | UndoEntry::EditRecord {
                    id,
                    expected_revision,
                    ..
                }
                | UndoEntry::Archive {
                    id,
                    expected_revision,
                    ..
                }
                | UndoEntry::SetAfter {
                    id,
                    expected_revision,
                    ..
                }
                | UndoEntry::SetOn {
                    id,
                    expected_revision,
                    ..
                } => Some((id, expected_revision)),
                UndoEntry::HideAssignee { .. }
                | UndoEntry::ShowAssignee { .. }
                | UndoEntry::ProjectTitle { .. } => None,
                UndoEntry::Batch { .. } => unreachable!("batches are flattened"),
            })
            .collect()
    }

    /// Point every leaf that expects `id` at `from` to expect `to` instead.
    pub(crate) fn retarget(&mut self, id: Uuid, from: Uuid, to: Uuid) {
        match self {
            UndoEntry::Batch { entries } => {
                for entry in entries {
                    entry.retarget(id, from, to);
                }
            }
            UndoEntry::SoftDelete {
                id: target,
                expected_revision,
            }
            | UndoEntry::Complete {
                id: target,
                expected_revision,
                ..
            }
            | UndoEntry::Assign {
                id: target,
                expected_revision,
                ..
            }
            | UndoEntry::SetBase {
                id: target,
                expected_revision,
                ..
            }
            | UndoEntry::SetEnv {
                id: target,
                expected_revision,
                ..
            }
            | UndoEntry::SetCheckout {
                id: target,
                expected_revision,
                ..
            }
            | UndoEntry::Block {
                id: target,
                expected_revision,
                ..
            }
            | UndoEntry::Start {
                id: target,
                expected_revision,
                ..
            }
            | UndoEntry::Status {
                id: target,
                expected_revision,
                ..
            }
            | UndoEntry::Steps {
                id: target,
                expected_revision,
                ..
            }
            | UndoEntry::Artifacts {
                id: target,
                expected_revision,
                ..
            }
            | UndoEntry::EditRecord {
                id: target,
                expected_revision,
                ..
            }
            | UndoEntry::Archive {
                id: target,
                expected_revision,
                ..
            }
            | UndoEntry::SetAfter {
                id: target,
                expected_revision,
                ..
            }
            | UndoEntry::SetOn {
                id: target,
                expected_revision,
                ..
            } => {
                if *target == id && *expected_revision == from {
                    *expected_revision = to;
                }
            }
            UndoEntry::HideAssignee { .. }
            | UndoEntry::ShowAssignee { .. }
            | UndoEntry::ProjectTitle { .. } => {}
        }
    }

    fn reverse(self, state: &mut DomainState) -> Result<(), DomainError> {
        match self {
            UndoEntry::SoftDelete { id, .. } => state.restore(id),
            UndoEntry::Complete { id, previous, .. } => state.restore_uncompleted(id, previous),
            UndoEntry::Assign {
                id,
                previous,
                previous_kind,
                ..
            } => state.restore_assignee(id, previous, previous_kind),
            UndoEntry::SetBase { id, previous, .. } => state.restore_base(id, previous),
            UndoEntry::SetEnv { id, previous, .. } => state.restore_env(id, previous),
            UndoEntry::SetCheckout { id, previous, .. } => state.restore_checkout(id, previous),
            UndoEntry::Block { id, previous, .. } => state.restore_unblocked(id, previous),
            UndoEntry::Start { id, previous, .. } | UndoEntry::Status { id, previous, .. } => {
                state.restore_status(id, previous)
            }
            UndoEntry::Steps { id, previous, .. } => state.restore_steps(id, previous),
            UndoEntry::Artifacts { id, previous, .. } => state.restore_artifacts(id, previous),
            UndoEntry::EditRecord { id, previous, .. } => state.restore_record(id, *previous),
            UndoEntry::Archive { id, previous, .. } => state.restore_archived(id, previous),
            UndoEntry::SetAfter {
                id,
                previous,
                previous_ids,
                ..
            } => state.restore_after(id, previous, previous_ids),
            UndoEntry::SetOn { id, previous, .. } => state.restore_on(id, previous),
            UndoEntry::HideAssignee { name, .. } => {
                state.unhide_assignee(&name);
                Ok(())
            }
            UndoEntry::ShowAssignee { name, .. } => {
                state.rehide_assignee(&name);
                Ok(())
            }
            UndoEntry::ProjectTitle { path, previous, .. } => {
                state.restore_project_title(&path, previous);
                Ok(())
            }
            UndoEntry::Batch { entries } => {
                for entry in entries.into_iter().rev() {
                    entry.reverse(state)?;
                }
                Ok(())
            }
        }
    }
}

impl UndoEntry {
    /// Point every task leaf at `revision_of` its task, so a batch built from several verbs
    /// on the same task expects the revision the last of them left.
    fn stamp_final_revisions(&mut self, revision_of: &impl Fn(Uuid) -> Option<Uuid>) {
        match self {
            UndoEntry::Batch { entries } => {
                for entry in entries {
                    entry.stamp_final_revisions(revision_of);
                }
            }
            UndoEntry::SoftDelete {
                id,
                expected_revision,
            }
            | UndoEntry::Complete {
                id,
                expected_revision,
                ..
            }
            | UndoEntry::Assign {
                id,
                expected_revision,
                ..
            }
            | UndoEntry::SetBase {
                id,
                expected_revision,
                ..
            }
            | UndoEntry::SetEnv {
                id,
                expected_revision,
                ..
            }
            | UndoEntry::SetCheckout {
                id,
                expected_revision,
                ..
            }
            | UndoEntry::Block {
                id,
                expected_revision,
                ..
            }
            | UndoEntry::Start {
                id,
                expected_revision,
                ..
            }
            | UndoEntry::Status {
                id,
                expected_revision,
                ..
            }
            | UndoEntry::Steps {
                id,
                expected_revision,
                ..
            }
            | UndoEntry::Artifacts {
                id,
                expected_revision,
                ..
            }
            | UndoEntry::EditRecord {
                id,
                expected_revision,
                ..
            }
            | UndoEntry::Archive {
                id,
                expected_revision,
                ..
            }
            | UndoEntry::SetAfter {
                id,
                expected_revision,
                ..
            }
            | UndoEntry::SetOn {
                id,
                expected_revision,
                ..
            } => {
                if let Some(revision) = revision_of(*id) {
                    *expected_revision = revision;
                }
            }
            UndoEntry::HideAssignee { .. }
            | UndoEntry::ShowAssignee { .. }
            | UndoEntry::ProjectTitle { .. } => {}
        }
    }
}

impl DomainState {
    /// Run several undoable verbs as one action: every undo entry `change` pushes folds into
    /// one [`UndoEntry::Batch`] whose leaves expect each task's final revision, so one undo
    /// reverses all of it. A change that pushes nothing leaves the stack as it was. On error
    /// the state is restored and nothing is pushed.
    pub fn as_one_undo<T, E>(
        &mut self,
        change: impl FnOnce(&mut Self) -> Result<T, E>,
    ) -> Result<T, E> {
        let baseline = self.clone();
        let mark = self.undo_stack.len();
        match change(self) {
            Ok(value) => {
                if self.undo_stack.len() > mark {
                    let entries: Vec<UndoEntry> = self
                        .undo_stack
                        .drain(mark..)
                        .flat_map(|entry| {
                            entry
                                .leaf_entries()
                                .into_iter()
                                .cloned()
                                .collect::<Vec<_>>()
                        })
                        .collect();
                    let mut batch = UndoEntry::Batch { entries };
                    batch.stamp_final_revisions(&|id| self.get(id).map(|task| task.revision));
                    self.undo_stack.push(batch);
                }
                Ok(value)
            }
            Err(error) => {
                *self = baseline;
                Err(error)
            }
        }
    }

    /// True when `entry` is the top of the undo stack and every task it targets is still at
    /// the revision it recorded, so `undo` would reverse exactly that entry.
    pub fn undo_entry_is_live_top(&self, entry: &UndoEntry) -> bool {
        self.last_undo() == Some(entry) && self.undo_refusal(entry).is_none()
    }

    /// Why `entry` cannot be undone now: a task or a project it targets has moved on, or it
    /// would send a task elsewhere while its agent is out ([`DomainError::ActiveDispatch`]).
    /// Asked before anything is reversed, so a batch is undone whole or not at all.
    fn undo_refusal(&self, entry: &UndoEntry) -> Option<DomainError> {
        for (id, expected_revision) in entry.targets() {
            match self.get(id) {
                None => return Some(DomainError::UnknownId(id)),
                Some(task) if task.revision != expected_revision => {
                    return Some(DomainError::StaleUndo(id));
                }
                Some(_) => {}
            }
        }
        if let Some(path) = self.stale_project_title(entry) {
            return Some(DomainError::StaleProjectUndo(path));
        }
        // A launch that kept the undo entries of its task left them expecting its revision.
        entry.leaf_entries().into_iter().find_map(|leaf| {
            let UndoEntry::SetEnv { id, .. } = leaf else {
                return None;
            };
            let run = self.get(*id)?.dispatch.as_ref()?;
            (!run.cleaned).then_some(DomainError::ActiveDispatch(*id))
        })
    }

    /// The project of the first title step in `entry` whose project no longer carries the
    /// title that step set: undoing it would overwrite another writer's change.
    fn stale_project_title(&self, entry: &UndoEntry) -> Option<String> {
        entry
            .leaf_entries()
            .into_iter()
            .find_map(|leaf| match leaf {
                UndoEntry::ProjectTitle { path, .. } if !self.name_leaf_is_live(leaf) => {
                    Some(path.clone())
                }
                _ => None,
            })
    }

    /// Apply the inverse of the last undo entry when its target revision still matches.
    ///
    /// Empty stack is a documented no-op. Stale entries are retained so a refused Undo never
    /// changes durable state or exposes an older entry accidentally.
    pub fn undo(&mut self) -> Result<(), DomainError> {
        let Some(entry) = self.last_undo().cloned() else {
            return Ok(());
        };
        if let Some(refusal) = self.undo_refusal(&entry) {
            return Err(refusal);
        }

        // A batch may reverse several leaves on one task; like `as_one_change`, the task keeps
        // the merge base it had before the first, so the save merges the undo as one change.
        let baselines: Vec<(Uuid, Uuid, Option<Uuid>)> = entry
            .targets()
            .into_iter()
            .filter_map(|(id, _)| {
                self.get(id)
                    .map(|task| (id, task.revision, task.merge_base_revision))
            })
            .collect();
        self.pop_undo()
            .expect("undo entry remains present after its checks")
            .reverse(self)?;
        for (id, revision, merge_base) in baselines {
            let task = self.task_mut(id)?;
            if task.revision != revision {
                task.merge_base_revision = merge_base.or(Some(revision));
            }
        }
        Ok(())
    }

    /// Whether the top undo entry would apply now.
    pub fn top_undo_is_live(&self) -> bool {
        self.last_undo()
            .is_some_and(|entry| self.undo_refusal(entry).is_none())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Assignee, HumanStatus, ProvenanceOrigin, TaskScope};

    fn create_sample(state: &mut DomainState) -> Uuid {
        state
            .create(
                "Fix flake",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("valid title creates a task")
    }

    fn persisted_undo_len(state: &DomainState) -> usize {
        serde_json::to_value(state).expect("state serializes")["undo_stack"]
            .as_array()
            .expect("undo_stack is an array")
            .len()
    }

    #[test]
    fn as_one_undo_folds_several_verbs_on_the_same_tasks_into_one_live_batch() {
        let mut state = DomainState::new();
        let first = create_sample(&mut state);
        let second = create_sample(&mut state);
        let before = state.undo_len();
        state
            .as_one_undo(|state| {
                state.assign_batch(
                    &[first, second],
                    Some(crate::domain::Assignee::person("sam")),
                )?;
                state.set_base_batch(&[first, second], Some("main".into()))
            })
            .expect("both verbs apply");
        assert_eq!(state.undo_len(), before + 1, "one undo entry for the set");
        let Some(UndoEntry::Batch { entries }) = state.last_undo() else {
            panic!("a batch: {:?}", state.last_undo());
        };
        assert_eq!(entries.len(), 4, "two fields on two tasks");
        assert!(
            state.top_undo_is_live(),
            "every leaf expects the final revision"
        );
        state.undo().expect("one undo reverses the whole set");
        for id in [first, second] {
            let task = state.get(id).expect("task");
            assert_eq!(task.assignee, None);
            assert_eq!(task.base, None);
        }
    }

    #[test]
    fn as_one_undo_restores_the_state_when_a_verb_refuses() {
        let mut state = DomainState::new();
        let first = create_sample(&mut state);
        let before = state.undo_len();
        let refused = state.as_one_undo(|state| {
            state.set_base_batch(&[first], Some("main".into()))?;
            state.set_base_batch(&[Uuid::new_v4()], Some("dev".into()))
        });
        assert!(refused.is_err());
        assert_eq!(state.undo_len(), before);
        assert_eq!(state.get(first).expect("task").base, None);
    }

    #[test]
    fn undo_cap_is_fifty() {
        assert_eq!(UNDO_CAP, 50);
    }

    #[test]
    fn stale_top_entry_still_refuses_in_memory_because_pruning_runs_only_at_save() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        state.complete(id).expect("complete");
        state
            .edit(id, "changed", None, TaskScope::Global, None)
            .expect("edit");

        let error = state.undo().expect_err("a stale top entry refuses");
        assert_eq!(error, DomainError::StaleUndo(id));
        assert_eq!(
            persisted_undo_len(&state),
            1,
            "a refused undo retains the entry in memory"
        );
    }

    #[test]
    fn bulk_complete_pushes_one_ordered_deduped_batch_and_one_undo_reopens_all() {
        let mut state = DomainState::new();
        let first = create_sample(&mut state);
        let second = create_sample(&mut state);

        state
            .complete_batch(&[second, first, second])
            .expect("bulk complete");

        assert_eq!(state.get(first).expect("first").status, HumanStatus::Done);
        assert_eq!(state.get(second).expect("second").status, HumanStatus::Done);
        let undo = serde_json::to_value(state.last_undo().expect("one batch undo")).expect("json");
        let entries = undo["batch"]["entries"].as_array().expect("batch entries");
        assert_eq!(entries.len(), 2, "duplicate ids collapse");
        assert_eq!(entries[0]["complete"]["id"], second.to_string());
        assert_eq!(entries[1]["complete"]["id"], first.to_string());

        state.undo().expect("undo whole batch");
        assert_eq!(state.get(first).expect("first").status, HumanStatus::Open);
        assert_eq!(state.get(second).expect("second").status, HumanStatus::Open);
        assert!(state.last_undo().is_none(), "one undo consumes the batch");
    }

    #[test]
    fn bulk_complete_undo_only_reopens_tasks_changed_by_the_batch() {
        let mut state = DomainState::new();
        let already_done = create_sample(&mut state);
        let newly_done = create_sample(&mut state);
        state.complete(already_done).expect("complete first task");

        state
            .complete_batch(&[already_done, newly_done])
            .expect("complete mixed batch");
        let undo = serde_json::to_value(state.last_undo().expect("batch undo")).expect("json");
        assert_eq!(
            undo["batch"]["entries"]
                .as_array()
                .expect("batch entries")
                .len(),
            1,
            "the batch records only its changed task"
        );

        state.undo().expect("undo mixed batch");
        assert_eq!(
            state.get(already_done).expect("already done").status,
            HumanStatus::Done
        );
        assert_eq!(
            state.get(newly_done).expect("newly done").status,
            HumanStatus::Open
        );
    }

    #[test]
    fn bulk_verbs_prevalidate_every_id_before_mutating() {
        for complete in [false, true] {
            let mut state = DomainState::new();
            let first = create_sample(&mut state);
            let missing = Uuid::new_v4();
            let before = serde_json::to_value(&state).expect("snapshot");

            let result = if complete {
                state.complete_batch(&[first, missing])
            } else {
                state.soft_delete_batch(&[first, missing])
            };
            assert_eq!(result, Err(DomainError::UnknownId(missing)));
            assert_eq!(serde_json::to_value(&state).expect("snapshot"), before);
        }
    }

    #[test]
    fn stale_batch_child_refuses_without_consuming_or_reversing_any_child() {
        let mut state = DomainState::new();
        let first = create_sample(&mut state);
        let second = create_sample(&mut state);
        state
            .complete_batch(&[first, second])
            .expect("bulk complete");
        state
            .edit(second, "changed", None, TaskScope::Global, None)
            .expect("make the second child stale");
        let before = serde_json::to_value(&state).expect("snapshot");

        assert_eq!(state.undo(), Err(DomainError::StaleUndo(second)));
        assert_eq!(
            serde_json::to_value(&state).expect("snapshot"),
            before,
            "refused batch undo changes neither tasks nor stack"
        );
    }

    #[test]
    fn undo_merge_dedupes_single_entries_already_held_by_a_batch() {
        let mut state = DomainState::new();
        let first = create_sample(&mut state);
        let second = create_sample(&mut state);
        state
            .complete_batch(&[first, second])
            .expect("bulk complete");

        let mut other_document = serde_json::to_value(&state).expect("state json");
        let children = other_document["undo_stack"][0]["batch"]["entries"]
            .as_array()
            .expect("batch children")
            .clone();
        other_document["undo_stack"] = serde_json::Value::Array(children);
        let other: DomainState = serde_json::from_value(other_document).expect("single stack");

        state.merge_tasks_from_disk(&other);
        let merged = serde_json::to_value(&state).expect("merged json");
        assert_eq!(
            merged["undo_stack"].as_array().expect("undo stack").len(),
            1,
            "leaf-equivalent entries are not duplicated across batch boundaries"
        );
    }

    #[test]
    fn old_single_entry_variants_still_deserialize() {
        let id = Uuid::new_v4();
        let expected_revision = Uuid::new_v4();
        for (variant, expected) in [
            (
                "soft_delete",
                UndoEntry::SoftDelete {
                    id,
                    expected_revision,
                },
            ),
            (
                "complete",
                UndoEntry::Complete {
                    id,
                    previous: HumanStatus::Open,
                    expected_revision,
                },
            ),
        ] {
            let value = serde_json::json!({
                (variant): { "id": id, "expected_revision": expected_revision }
            });
            assert_eq!(
                serde_json::from_value::<UndoEntry>(value).expect("old variant"),
                expected
            );
        }
    }

    #[test]
    fn soft_delete_then_undo_clears_soft_deleted() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        state.soft_delete(id).expect("soft_delete");
        assert!(state.get(id).expect("task exists").soft_deleted);

        state.undo().expect("undo after soft_delete");

        let task = state.get(id).expect("task still in store");
        assert!(!task.soft_deleted);
        assert_eq!(task.status, HumanStatus::Open);
        assert_eq!(task.title, "Fix flake");
    }

    #[test]
    fn complete_then_undo_returns_status_open() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        state.complete(id).expect("complete");
        assert_eq!(
            state.get(id).expect("task exists").status,
            HumanStatus::Done
        );

        state.undo().expect("undo after complete");

        assert_eq!(
            state.get(id).expect("task exists").status,
            HumanStatus::Open
        );
    }

    /// Assigning a person over an agent of the same name is a change, and undo puts the
    /// agent back with its kind, so its start dispatches again.
    #[test]
    fn undoing_an_assignment_restores_the_previous_kind() {
        use crate::domain::{Assignee, AssigneeKind};
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        state
            .assign(id, Some(Assignee::agent("dana")))
            .expect("agent");
        assert!(state
            .assign(id, Some(Assignee::person("dana")))
            .expect("person"));
        assert_eq!(state.get(id).unwrap().assignee_kind, AssigneeKind::Person);
        assert_eq!(state.get(id).unwrap().agent_assignee(), None);

        state.undo().expect("undo");
        let task = state.get(id).unwrap();
        assert_eq!(task.assigned(), Some(Assignee::agent("dana")));
        assert_eq!(task.agent_assignee(), Some("dana"));

        state.assign(id, Some(Assignee::you())).expect("you");
        state.assign(id, None).expect("unassign");
        assert_eq!(
            state.get(id).unwrap().assignee_kind,
            AssigneeKind::Agent,
            "an unassigned task carries the default kind"
        );
        state.undo().expect("undo unassign");
        assert_eq!(state.get(id).unwrap().assigned(), Some(Assignee::you()));
    }

    #[test]
    fn bulk_assignment_is_one_batch_and_one_undo_restores_every_previous_value() {
        let mut state = DomainState::new();
        let first = create_sample(&mut state);
        let second = state
            .create(
                "second",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create second");
        state
            .assign(first, Some("old-agent".into()))
            .expect("seed assignment");
        while state.pop_undo().is_some() {}

        state
            .assign_batch(&[second, first, first], Some("new-agent".into()))
            .expect("bulk assign");
        assert_eq!(persisted_undo_len(&state), 1);
        assert!(
            matches!(state.last_undo(), Some(UndoEntry::Batch { entries }) if entries.len() == 2)
        );
        assert_eq!(
            state.get(first).expect("first").assignee.as_deref(),
            Some("new-agent")
        );
        assert_eq!(
            state.get(second).expect("second").assignee.as_deref(),
            Some("new-agent")
        );

        state.undo().expect("undo batch");
        assert_eq!(
            state.get(first).expect("first").assignee.as_deref(),
            Some("old-agent")
        );
        assert_eq!(state.get(second).expect("second").assignee, None);
    }

    #[test]
    fn repeated_assignment_is_a_noop_without_an_undo_entry() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        state.assign(id, Some("agent".into())).expect("assign");
        while state.pop_undo().is_some() {}

        state.assign(id, Some("agent".into())).expect("repeat");
        assert_eq!(persisted_undo_len(&state), 0);
    }

    /// One step for the whole set, which a task that says so already is no part of.
    #[test]
    fn a_checkout_of_several_tasks_is_one_undo_that_restores_each() {
        use CheckoutMode::{Branch, Worktree};
        let mut state = DomainState::new();
        let ids = [(); 3].map(|()| create_sample(&mut state));
        let set = |state: &mut DomainState, ids: &[Uuid], to| {
            state.set_checkout_batch(ids, to).expect("checkout")
        };
        assert!(set(&mut state, &ids[..1], Some(Worktree)));
        assert!(set(&mut state, &ids[1..2], Some(Branch)));
        while state.pop_undo().is_some() {}
        let now = |state: &DomainState| ids.map(|id| state.get(id).expect("task").checkout);

        assert!(set(&mut state, &ids, Some(Branch)));
        assert_eq!(now(&state), [Some(Branch); 3]);
        assert_eq!(persisted_undo_len(&state), 1);
        let targets = state.undo_entries()[0].targets();
        assert_eq!(targets.len(), 2, "one said so already");
        state.undo().expect("undo");
        assert_eq!(now(&state), [Some(Worktree), Some(Branch), None]);
        let last = state.get(ids[2]).expect("task").history.last().cloned();
        let last = last.expect("event");
        assert_eq!(last.kind, crate::domain::TaskEventKind::CheckoutSet);
        assert_eq!(last.detail.and_then(|detail| detail.checkout), None);

        assert!(!set(&mut state, &ids[..1], Some(Worktree)));
        assert_eq!(persisted_undo_len(&state), 0);
    }

    #[test]
    fn bulk_base_change_is_one_batch_and_one_undo_restores_every_previous_value() {
        let mut state = DomainState::new();
        let first = create_sample(&mut state);
        let second = state
            .create(
                "second",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create second");
        state
            .set_base(first, Some("release".into()))
            .expect("seed base");
        while state.pop_undo().is_some() {}

        state
            .set_base_batch(&[second, first, first], Some("dispatch".into()))
            .expect("bulk base");
        assert_eq!(persisted_undo_len(&state), 1);
        assert!(
            matches!(state.last_undo(), Some(UndoEntry::Batch { entries }) if entries.len() == 2)
        );
        assert_eq!(
            state.get(first).expect("first").base.as_deref(),
            Some("dispatch")
        );
        assert_eq!(
            state.get(second).expect("second").base.as_deref(),
            Some("dispatch")
        );

        state.undo().expect("undo batch");
        assert_eq!(
            state.get(first).expect("first").base.as_deref(),
            Some("release")
        );
        assert_eq!(state.get(second).expect("second").base, None);
    }

    /// The statuses a done can leave, each set up the way the board reaches it.
    fn task_in(state: &mut DomainState, status: HumanStatus) -> Uuid {
        let id = create_sample(state);
        match status {
            HumanStatus::Open => {}
            HumanStatus::Blocked => state
                .block(
                    id,
                    crate::domain::BlockDraft {
                        why: Some("waiting on design".into()),
                        ..Default::default()
                    },
                    "you",
                )
                .expect("block"),
            other => state.set_status(id, other).expect("set status"),
        }
        id
    }

    const BEFORE_DONE: [HumanStatus; 5] = [
        HumanStatus::Open,
        HumanStatus::Ready,
        HumanStatus::Started,
        HumanStatus::Blocked,
        HumanStatus::Review,
    ];

    #[test]
    fn undo_of_done_restores_the_status_it_left() {
        for previous in BEFORE_DONE {
            let mut state = DomainState::new();
            let id = task_in(&mut state, previous);
            state.complete(id).expect("done");
            assert_eq!(
                state.last_undo(),
                Some(&UndoEntry::Complete {
                    id,
                    previous,
                    expected_revision: state.get(id).expect("task").revision,
                })
            );
            state.undo().expect("undo the done");
            let task = state.get(id).expect("task");
            assert_eq!(task.status, previous, "undo of a done from {previous:?}");
            assert_eq!(
                task.history.last().map(|event| event.kind),
                Some(crate::domain::TaskEventKind::Reopened)
            );
        }
    }

    #[test]
    fn undo_of_a_marked_done_restores_each_status_it_left() {
        let mut state = DomainState::new();
        let ids: Vec<Uuid> = BEFORE_DONE
            .iter()
            .map(|status| task_in(&mut state, *status))
            .collect();
        state.complete_batch(&ids).expect("bulk done");
        assert!(ids
            .iter()
            .all(|id| state.get(*id).expect("task").status == HumanStatus::Done));
        state.undo().expect("undo the bulk done");
        for (id, previous) in ids.iter().zip(BEFORE_DONE) {
            assert_eq!(state.get(*id).expect("task").status, previous);
        }
    }

    #[test]
    fn undo_of_done_from_blocked_reopens_the_same_block() {
        let mut state = DomainState::new();
        let id = task_in(&mut state, HumanStatus::Blocked);
        state.complete(id).expect("done");
        assert!(state.get(id).expect("task").block.is_none());
        state.undo().expect("undo the done");
        let task = state.get(id).expect("task");
        let block = task.block.as_ref().expect("the block is open again");
        assert_eq!(block.why.as_deref(), Some("waiting on design"));
        assert_eq!(block.closed_at, None);
    }

    #[test]
    fn undo_of_a_reopen_puts_the_done_back_single_and_marked() {
        let mut state = DomainState::new();
        let first = task_in(&mut state, HumanStatus::Started);
        let second = task_in(&mut state, HumanStatus::Blocked);
        state.complete(first).expect("done");
        state.complete(second).expect("done");
        state.take_completed();

        assert!(state
            .change_status(&[first], HumanStatus::Open, false)
            .expect("reopen"));
        assert!(matches!(state.last_undo(), Some(UndoEntry::Status { .. })));
        state.undo().expect("undo the reopen");
        assert_eq!(state.get(first).expect("first").status, HumanStatus::Done);

        assert!(state
            .change_status(&[first, second], HumanStatus::Open, true)
            .expect("marked reopen"));
        assert!(
            matches!(state.last_undo(), Some(UndoEntry::Batch { entries }) if entries.len() == 2)
        );
        state.undo().expect("undo the marked reopen");
        for id in [first, second] {
            assert_eq!(state.get(id).expect("task").status, HumanStatus::Done);
        }
        assert!(
            state.get(second).expect("second").block.is_none(),
            "done keeps no open block"
        );
        assert!(
            state.take_completed().is_empty(),
            "undoing a reopen releases nothing: the release belonged to the original done"
        );
    }

    #[test]
    fn change_status_skips_tasks_already_there_and_pushes_nothing_when_none_move() {
        let mut state = DomainState::new();
        let id = task_in(&mut state, HumanStatus::Ready);
        while state.pop_undo().is_some() {}
        assert!(!state
            .change_status(&[id], HumanStatus::Ready, false)
            .expect("no-op"));
        assert_eq!(persisted_undo_len(&state), 0);
    }

    #[test]
    fn steps_undo_restores_ticks_text_adds_and_removals_and_skips_no_ops() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        let alpha = state.add_step(id, "alpha").expect("alpha");
        let bravo = state.add_step(id, "bravo").expect("bravo");
        while state.pop_undo().is_some() {}
        let original = state.get(id).expect("task").steps.clone();
        type StepChange = Box<dyn Fn(&mut DomainState) -> Result<(), DomainError>>;
        let changes: [(&str, StepChange); 4] = [
            ("tick", Box::new(move |s| s.toggle_step(id, alpha))),
            (
                "rename",
                Box::new(move |s| s.rename_step(id, bravo, "bravo!")),
            ),
            (
                "add",
                Box::new(move |s| s.add_step(id, "charlie").map(|_| ())),
            ),
            ("remove", Box::new(move |s| s.remove_step(id, alpha))),
        ];
        for (label, change) in changes {
            state.with_steps_undo(id, |s| change(s)).expect(label);
            assert_ne!(state.get(id).expect("task").steps, original, "{label}");
            state.undo().expect(label);
            assert_eq!(
                state.get(id).expect("task").steps,
                original,
                "undo of {label}"
            );
        }
        state.with_steps_undo(id, |_| Ok(())).expect("no-op");
        assert!(
            !matches!(state.last_undo(), Some(UndoEntry::Steps { .. })),
            "a change that leaves the steps alone pushes nothing"
        );
    }

    #[test]
    fn undo_with_empty_stack_is_noop() {
        let mut state = DomainState::new();
        // Documented no-op: empty stack must not panic and must succeed.
        state.undo().expect("empty undo is Ok");
        assert!(state.tasks().is_empty());
    }

    /// A task's entry has the revision it made. These have nothing else that tells them apart.
    #[test]
    fn what_is_done_twice_the_same_way_is_two_entries() {
        let mut state = DomainState::new();
        let scope = TaskScope::Project {
            path: "/w/app".into(),
        };
        let task = state.create("one", None, scope, ProvenanceOrigin::Manual, None);
        let task = task.expect("task");
        let dana = || Some(Assignee::person("dana"));
        state.assign(task, dana()).expect("assign");
        let mut round = || {
            let mut made = Vec::new();
            assert!(state.set_project_title("/w/app", "Atlas").expect("title"));
            made.push(state.last_undo().expect("an entry").clone());
            state.undo().expect("undo");
            assert!(state.hide_assignee("dana"));
            made.push(state.last_undo().expect("an entry").clone());
            // She has the task already, so all that this does is to show her name.
            state.assign(task, dana()).expect("assign");
            made.push(state.last_undo().expect("an entry").clone());
            made
        };
        let [first, second] = [round(), round()];
        assert!(matches!(first[2], UndoEntry::ShowAssignee { .. }));
        for (first, second) in first.iter().zip(&second) {
            assert_ne!(first, second);
            // One from before they were told apart still reads, and is written as it was.
            let mut stored = serde_json::to_value(first).expect("json");
            let fields = stored
                .as_object_mut()
                .expect("one kind")
                .values_mut()
                .next();
            let fields = fields.and_then(|fields| fields.as_object_mut());
            assert!(fields.expect("fields").remove("nonce").is_some());
            let read: UndoEntry = serde_json::from_value(stored.clone()).expect("read");
            assert_eq!(serde_json::to_value(read).expect("json"), stored);
        }
    }
}
