//! `after`: a task runs after other tasks, named by their store-global numbers.
//!
//! A task waits while any prerequisite is not done. When the last one becomes done, a waiting
//! task in `ready` starts; the board and CLI take [`DomainState::take_completed`] before they
//! save and start what it released, so the start lands in the same save as the done.
//!
//! A prerequisite made where the board could not number it is named by its id instead
//! ([`Task::after_ids`]), until a save finds its task on the board and moves it to the numbers.

use std::collections::BTreeSet;
use std::time::SystemTime;

use uuid::Uuid;

use super::{
    current_actor, record_event, sync_block_with_status, DomainError, DomainState, EditedField,
    EventDetail, HumanStatus, Task, TaskEventKind, TaskName, UndoEntry,
};

fn after_detail() -> Option<EventDetail> {
    Some(EventDetail {
        fields: vec![EditedField::After],
        ..EventDetail::default()
    })
}

/// Parse a task number with or without a leading `T`/`t`.
pub fn parse_task_number(value: &str) -> Option<u64> {
    let digits = value.strip_prefix(['T', 't']).unwrap_or(value);
    digits
        .parse::<u64>()
        .ok()
        .filter(|number| *number > 0 && digits.bytes().all(|byte| byte.is_ascii_digit()))
}

/// The status as the board and CLI print it.
pub fn status_word(status: HumanStatus) -> &'static str {
    match status {
        HumanStatus::Open => "open",
        HumanStatus::Ready => "ready",
        HumanStatus::Started => "started",
        HumanStatus::Blocked => "blocked",
        HumanStatus::Review => "review",
        HumanStatus::Done => "done",
    }
}

/// `numbers` without repeats, first position kept: the form an `after` list is stored in.
pub fn dedupe(numbers: &[u64]) -> Vec<u64> {
    let mut seen = BTreeSet::new();
    numbers
        .iter()
        .copied()
        .filter(|number| seen.insert(*number))
        .collect()
}

/// The prerequisites named by id that `task` keeps when its numbers become `after`. Whoever sets
/// the numbers may not know of the others, so only taking every number away takes them.
pub(super) fn ids_beside(after: &[u64], task: &Task) -> Vec<Uuid> {
    if after.is_empty() && !task.after.is_empty() {
        Vec::new()
    } else {
        task.after_ids.clone()
    }
}

impl DomainState {
    /// The live (not deleted, not a notice) task carrying `number`.
    pub fn task_by_number(&self, number: u64) -> Option<&Task> {
        if let Some(index) = self.built_index() {
            return index
                .by_number
                .get(&number)
                .map(|&position| &*self.tasks()[position]);
        }
        self.tasks()
            .iter()
            .find(|task| task.number == Some(number) && !task.soft_deleted && !task.is_notice())
            .map(|task| &**task)
    }

    /// The prerequisites `task` still waits on, in its own order: live tasks not yet done.
    /// A number no live task carries any more waits on nothing.
    pub fn waiting_on(&self, task: &Task) -> Vec<u64> {
        task.after
            .iter()
            .copied()
            .filter(|number| {
                self.task_by_number(*number)
                    .is_some_and(|prerequisite| prerequisite.status != HumanStatus::Done)
            })
            .collect()
    }

    /// The prerequisites named by id that `task` still waits on: not done, or not on the board
    /// yet. One that is deleted there is waited on no more, like a number.
    pub fn waiting_on_ids(&self, task: &Task) -> Vec<Uuid> {
        let waits = |id: &Uuid| match self.get(*id) {
            Some(prerequisite) => {
                !prerequisite.soft_deleted && prerequisite.status != HumanStatus::Done
            }
            None => true,
        };
        task.after_ids.iter().copied().filter(waits).collect()
    }

    /// Name one more prerequisite of `id` by its own id. The tasks need no number, and the
    /// prerequisite need not be here yet. `Ok(false)` when `id` runs after it already.
    pub fn add_after_id(&mut self, id: Uuid, prerequisite: Uuid) -> Result<bool, DomainError> {
        let task = self.get(id).ok_or(DomainError::UnknownId(id))?;
        if task.soft_deleted {
            return Err(DomainError::SoftDeleted(id));
        }
        let number = self.get(prerequisite).and_then(|task| task.number);
        if task.after_ids.contains(&prerequisite)
            || number.is_some_and(|number| task.after.contains(&number))
        {
            return Ok(false);
        }
        if self.runs_after(prerequisite, id) {
            return Err(DomainError::AfterIdLoop { id, prerequisite });
        }
        let task = self.task_mut(id)?;
        match number {
            Some(number) => task.after.push(number),
            None => task.after_ids.push(prerequisite),
        }
        let at = SystemTime::now();
        record_event(task, TaskEventKind::Edited, at, None, after_detail());
        Ok(true)
    }

    /// Move each prerequisite named by id to the numbers once its task has one. Bookkeeping like
    /// the numbering it follows: no event, and no revision. One that would close a loop stays an
    /// id, so nothing in the loop starts by itself.
    pub(super) fn settle_after_ids(&mut self) {
        let pending: Vec<Uuid> = self
            .tasks()
            .iter()
            .filter(|task| !task.after_ids.is_empty())
            .map(|task| task.id)
            .collect();
        for id in pending {
            let task = self.get(id).expect("a task listed just now");
            let mut after = task.after.clone();
            let mut left = Vec::new();
            for &prerequisite in &task.after_ids {
                let number = self
                    .get(prerequisite)
                    .filter(|task| !task.soft_deleted)
                    .and_then(|task| task.number);
                match number {
                    Some(number) if after.contains(&number) => {}
                    Some(number) if !self.runs_after(prerequisite, id) => after.push(number),
                    _ => left.push(prerequisite),
                }
            }
            if left.len() < task.after_ids.len() {
                let task = self.task_mut(id).expect("a task listed just now");
                task.after = after;
                task.after_ids = left;
            }
        }
    }

    /// `T3 runs after T2 (started), L-a3f2 (pending)`: what `task` still waits on, or `None` when
    /// it waits on nothing. One that Home has not numbered yet is pending.
    pub fn waiting_text(&self, task: &Task) -> Option<String> {
        let numbered = self.waiting_on(task).into_iter().map(|number| {
            let status = self
                .task_by_number(number)
                .map_or(HumanStatus::Open, |task| task.status);
            format!("T{number} ({})", status_word(status))
        });
        let named = self.waiting_on_ids(task).into_iter().map(|id| {
            let known = self.get(id);
            let number = known.and_then(|task| task.number).map(TaskName::Number);
            let name = number.unwrap_or_else(|| self.name_beside(id, task));
            let status = known.filter(|task| task.number.is_some());
            let status = status.map_or("pending", |task| status_word(task.status));
            format!("{name} ({status})")
        });
        let list = numbered.chain(named).collect::<Vec<_>>().join(", ");
        if list.is_empty() {
            return None;
        }
        let own = task.name().unwrap_or(TaskName::Number(0));
        Some(format!("{own} runs after {list}"))
    }

    /// What the prerequisite `id` of `waiting` is called while it has no number.
    fn name_beside(&self, id: Uuid, waiting: &Task) -> TaskName {
        let beside = super::local_handle(id, waiting.after_ids.iter().copied());
        // The longer one tells it from the others in the same list, too.
        let own = self.handle_of(id);
        TaskName::Local(if own.to_string().len() < beside.to_string().len() {
            beside
        } else {
            own
        })
    }

    /// Whether Home has not numbered the task `id` yet: it was made on a device, and may not even
    /// be here.
    pub fn is_pending(&self, id: Uuid) -> bool {
        self.get(id).is_none_or(|task| task.number.is_none())
    }

    /// The prerequisites of `task` that it names by id, each with what it is called and whether it
    /// still waits on it.
    pub fn named_prerequisites(&self, task: &Task) -> Vec<(Uuid, TaskName, bool)> {
        let waits = self.waiting_on_ids(task);
        let ids = task.after_ids.iter();
        let named = ids.map(|id| (*id, self.name_beside(*id, task), waits.contains(id)));
        named.collect()
    }

    /// Whether `id`, or a task not created yet for `None`, may run after every task in `ids`: the
    /// rules of [`Self::check_after`], for tasks that may have no number.
    pub fn check_after_ids(&self, id: Option<Uuid>, ids: &[Uuid]) -> Result<(), DomainError> {
        let known = id.and_then(|id| self.get(id));
        for &prerequisite in ids {
            let task = self.get(prerequisite);
            let task = task.filter(|task| !task.soft_deleted && !task.is_notice());
            // By its number as well: it may have got one since it was named here.
            let there = known.is_some_and(|known| {
                let number = task.and_then(|task| task.number);
                known.after_ids.contains(&prerequisite)
                    || number.is_some_and(|number| known.after.contains(&number))
            });
            match task {
                None if there => continue,
                None => return Err(DomainError::AfterIdUnknown(prerequisite)),
                Some(task) if task.status == HumanStatus::Done && !there => {
                    return Err(DomainError::AfterIdDone(prerequisite));
                }
                Some(_) => {}
            }
            if let Some(id) = id.filter(|id| self.runs_after(prerequisite, *id)) {
                return Err(DomainError::AfterIdLoop { id, prerequisite });
            }
        }
        Ok(())
    }

    /// [`Self::set_after_on_create`] for prerequisites that may have no number.
    pub fn set_after_ids_on_create(&mut self, id: Uuid, ids: &[Uuid]) -> Result<(), DomainError> {
        self.check_after_ids(Some(id), ids)?;
        let (numbers, ids) = self.numbered_first(&self.get(id).expect("checked").after, ids);
        let task = self.task_mut(id)?;
        (task.after, task.after_ids) = (numbers, ids);
        Ok(())
    }

    /// `numbers` and `ids` as a task keeps them: each once, by number when it has one.
    fn numbered_first(&self, numbers: &[u64], ids: &[Uuid]) -> (Vec<u64>, Vec<Uuid>) {
        let mut numbers = dedupe(numbers);
        let mut left = Vec::new();
        for id in ids {
            match self.get(*id).and_then(|task| task.number) {
                Some(number) if numbers.contains(&number) => {}
                Some(number) => numbers.push(number),
                None if left.contains(id) => {}
                None => left.push(*id),
            }
        }
        (numbers, left)
    }

    /// The live tasks that run after `number`, by number: the read-only `before` side.
    pub fn before(&self, number: u64) -> Vec<u64> {
        if let Some(index) = self.built_index() {
            let mut numbers = index.dependents_of(number).to_vec();
            numbers.sort_unstable();
            return numbers;
        }
        let mut numbers: Vec<u64> = self
            .tasks()
            .iter()
            .filter(|task| !task.soft_deleted && !task.is_notice() && task.after.contains(&number))
            .filter_map(|task| task.number)
            .collect();
        numbers.sort_unstable();
        numbers
    }

    /// Whether `id` may run after every number in `after`: each names a live task other than
    /// itself, not done (one it already runs after may stay), and none already runs after it,
    /// directly or through other tasks.
    pub fn check_after(&self, id: Uuid, after: &[u64]) -> Result<(), DomainError> {
        let task = self.get(id).ok_or(DomainError::UnknownId(id))?;
        for &number in after {
            if task.number == Some(number) {
                return Err(DomainError::AfterSelf(number));
            }
            let prerequisite = self
                .task_by_number(number)
                .ok_or(DomainError::AfterUnknown(number))?;
            if prerequisite.status == HumanStatus::Done && !task.after.contains(&number) {
                return Err(DomainError::AfterDone(number));
            }
            if self.runs_after(prerequisite.id, id) {
                return Err(match task.number {
                    Some(own) => DomainError::AfterLoop {
                        waiting: number,
                        prerequisite: own,
                    },
                    None => DomainError::AfterIdLoop {
                        id,
                        prerequisite: prerequisite.id,
                    },
                });
            }
        }
        Ok(())
    }

    /// Whether task `from` is task `target` or runs after it, following links by number and by id
    /// transitively.
    fn runs_after(&self, from: Uuid, target: Uuid) -> bool {
        let mut seen = BTreeSet::new();
        let mut stack = vec![from];
        while let Some(id) = stack.pop() {
            if id == target {
                return true;
            }
            if !seen.insert(id) {
                continue;
            }
            if let Some(task) = self.get(id).filter(|task| !task.soft_deleted) {
                let numbered = task.after.iter().filter_map(|n| self.task_by_number(*n));
                stack.extend(numbered.map(|task| task.id));
                stack.extend(&task.after_ids);
            }
        }
        false
    }

    /// Set one task's prerequisites and make the change undoable.
    pub fn set_after(&mut self, id: Uuid, after: &[u64]) -> Result<bool, DomainError> {
        self.set_after_batch(&[id], after)
    }

    /// Set an ordered task set's prerequisites to the same list as one atomic, undoable action.
    /// Every task is checked against the links the earlier ones gain, so the set cannot close a
    /// loop through itself.
    pub fn set_after_batch(&mut self, ids: &[Uuid], after: &[u64]) -> Result<bool, DomainError> {
        self.set_after_named(ids, after, None)
    }

    /// [`Self::set_after_batch`] with every prerequisite that is named by id, too. `None` for
    /// those leaves the ones there are, unless no number is left either.
    pub fn set_after_named(
        &mut self,
        ids: &[Uuid],
        after: &[u64],
        named: Option<&[Uuid]>,
    ) -> Result<bool, DomainError> {
        let ids = self.prevalidate_batch_ids(ids)?;
        if let Some(named) = named {
            for id in &ids {
                self.check_after_ids(Some(*id), named)?;
            }
            let (after, named) = self.numbered_first(after, named);
            let changes = ids.into_iter();
            let changes = changes.map(|id| (id, after.clone(), named.clone()));
            return self.apply_after_changes(changes.collect());
        }
        let after = dedupe(after);
        let changes = ids
            .into_iter()
            .map(|id| {
                let left = self.get(id).map(|task| ids_beside(&after, task));
                (id, after.clone(), left.unwrap_or_default())
            })
            .collect();
        self.apply_after_changes(changes)
    }

    /// Chain `ids` in order: each runs after the one before it, on top of what it already runs
    /// after. One atomic, undoable action. Fewer than two tasks change nothing.
    pub fn chain_after(&mut self, ids: &[Uuid]) -> Result<bool, DomainError> {
        let ids = self.prevalidate_batch_ids(ids)?;
        let mut changes = Vec::new();
        for pair in ids.windows(2) {
            let previous = self.get(pair[0]).ok_or(DomainError::UnknownId(pair[0]))?;
            let task = self.get(pair[1]).ok_or(DomainError::UnknownId(pair[1]))?;
            let (mut after, mut ids) = (task.after.clone(), task.after_ids.clone());
            match previous.number {
                Some(number) if after.contains(&number) => {}
                Some(number) => after.push(number),
                None if ids.contains(&previous.id) => {}
                None => ids.push(previous.id),
            }
            changes.push((pair[1], after, ids));
        }
        self.apply_after_changes(changes)
    }

    /// Check every change against the links the earlier ones made, then apply them as one undo
    /// step. Each is a task with all it runs after from now on, by number and by id. Nothing
    /// changes when any is refused.
    fn apply_after_changes(
        &mut self,
        changes: Vec<(Uuid, Vec<u64>, Vec<Uuid>)>,
    ) -> Result<bool, DomainError> {
        let mut work = self.clone();
        let mut changed = Vec::new();
        for (id, after, after_ids) in changes {
            let current = work.get(id).ok_or(DomainError::UnknownId(id))?;
            if current.soft_deleted {
                return Err(DomainError::SoftDeleted(id));
            }
            if current.after == after && current.after_ids == after_ids {
                continue;
            }
            work.check_after(id, &after)?;
            work.check_after_ids(Some(id), &after_ids)?;
            let task = work.task_mut(id)?;
            task.after.clone_from(&after);
            task.after_ids.clone_from(&after_ids);
            changed.push((id, after, after_ids));
        }
        if changed.is_empty() {
            return Ok(false);
        }
        let at = SystemTime::now();
        let mut entries = Vec::with_capacity(changed.len());
        for (id, after, after_ids) in changed {
            let task = self.task_mut(id)?;
            let previous = std::mem::replace(&mut task.after, after);
            let previous_ids = std::mem::replace(&mut task.after_ids, after_ids);
            record_event(task, TaskEventKind::Edited, at, None, after_detail());
            entries.push(UndoEntry::SetAfter {
                id,
                previous,
                previous_ids,
                expected_revision: task.revision,
            });
        }
        self.undo_stack.push(if entries.len() == 1 {
            entries.pop().expect("one after undo")
        } else {
            UndoEntry::Batch { entries }
        });
        Ok(true)
    }

    /// Whether a task not created yet may run after every number in `after`: each names a live
    /// task that is not done. Nothing runs after a new task, so it cannot close a loop.
    pub fn check_new_after(&self, after: &[u64]) -> Result<(), DomainError> {
        for &number in after {
            let prerequisite = self
                .task_by_number(number)
                .ok_or(DomainError::AfterUnknown(number))?;
            if prerequisite.status == HumanStatus::Done {
                return Err(DomainError::AfterDone(number));
            }
        }
        Ok(())
    }

    /// Give a task created in this same mutation its prerequisites, checked by
    /// [`Self::check_new_after`]. Part of the creation, so no event of its own.
    pub fn set_after_on_create(&mut self, id: Uuid, after: &[u64]) -> Result<(), DomainError> {
        let after = dedupe(after);
        self.check_new_after(&after)?;
        self.task_mut(id)?.after = after;
        Ok(())
    }

    /// Set one task's prerequisites as an edit, with no undo entry (the CLI's `edit --after`).
    pub fn edit_after(&mut self, id: Uuid, after: &[u64]) -> Result<bool, DomainError> {
        self.edit_after_named(id, after, None)
    }

    /// [`Self::edit_after`] with every prerequisite that is named by id, too, as in
    /// [`Self::set_after_named`].
    pub fn edit_after_named(
        &mut self,
        id: Uuid,
        after: &[u64],
        named: Option<&[Uuid]>,
    ) -> Result<bool, DomainError> {
        let task = self.get(id).ok_or(DomainError::UnknownId(id))?;
        if task.soft_deleted {
            return Err(DomainError::SoftDeleted(id));
        }
        let (after, after_ids) = match named {
            Some(named) => {
                self.check_after_ids(Some(id), named)?;
                self.numbered_first(after, named)
            }
            None => {
                let after = dedupe(after);
                let beside = ids_beside(&after, task);
                (after, beside)
            }
        };
        if task.after == after && task.after_ids == after_ids {
            return Ok(false);
        }
        self.check_after(id, &after)?;
        let task = self.task_mut(id)?;
        task.after = after;
        task.after_ids = after_ids;
        record_event(
            task,
            TaskEventKind::Edited,
            SystemTime::now(),
            None,
            after_detail(),
        );
        Ok(true)
    }

    /// Undo's half of [`Self::set_after`]: put back an earlier list.
    pub(crate) fn restore_after(
        &mut self,
        id: Uuid,
        after: Vec<u64>,
        after_ids: Vec<Uuid>,
    ) -> Result<(), DomainError> {
        let task = self.task_mut(id)?;
        task.after = after;
        task.after_ids = after_ids;
        record_event(
            task,
            TaskEventKind::Edited,
            SystemTime::now(),
            None,
            after_detail(),
        );
        Ok(())
    }

    /// Drop the just-deleted `ids` from every other task's `after`, returning the undo entries
    /// that put the links back. A task left with nothing to wait on does not start.
    pub(super) fn unlink_deleted(&mut self, ids: &[Uuid], at: SystemTime) -> Vec<UndoEntry> {
        let numbers: BTreeSet<u64> = ids
            .iter()
            .filter_map(|id| self.get(*id).and_then(|task| task.number))
            .collect();
        let mut entries = Vec::new();
        if numbers.is_empty() {
            return entries;
        }
        // A task already deleted keeps its links: undoing that delete must still match its
        // revision, and trash purge drops them.
        self.update_tasks_where(
            |task| {
                !ids.contains(&task.id)
                    && !task.soft_deleted
                    && task.after.iter().any(|n| numbers.contains(n))
            },
            |task| {
                let previous = task.after.clone();
                task.after.retain(|number| !numbers.contains(number));
                record_event(task, TaskEventKind::Edited, at, None, after_detail());
                entries.push(UndoEntry::SetAfter {
                    id: task.id,
                    previous,
                    previous_ids: task.after_ids.clone(),
                    expected_revision: task.revision,
                });
            },
        );
        entries
    }

    /// Before a delete: the `ready` tasks it would leave with nothing to wait on, each with the
    /// deleted prerequisite it waited on. They stay ready; the board says so.
    pub fn unwaited_by_delete(&self, ids: &[Uuid]) -> Vec<(u64, u64)> {
        let numbers: BTreeSet<u64> = ids
            .iter()
            .filter_map(|id| self.get(*id).and_then(|task| task.number))
            .collect();
        self.tasks()
            .iter()
            .filter(|task| {
                !ids.contains(&task.id)
                    && !task.soft_deleted
                    && task.status == HumanStatus::Ready
                    && task.after.iter().any(|n| numbers.contains(n))
            })
            .filter_map(|task| {
                let left: Vec<u64> = task
                    .after
                    .iter()
                    .copied()
                    .filter(|n| !numbers.contains(n))
                    .collect();
                let waits = left.iter().any(|n| {
                    self.task_by_number(*n)
                        .is_some_and(|prerequisite| prerequisite.status != HumanStatus::Done)
                });
                let gone = task.after.iter().copied().find(|n| numbers.contains(n))?;
                let waits = waits || !self.waiting_on_ids(task).is_empty();
                (!waits && !self.waiting_on(task).is_empty()).then_some((task.number?, gone))
            })
            .collect()
    }

    /// Trash purge: drop the removed tasks, by number and by id, from every task left.
    /// Bookkeeping, not a user action, so undo entries that expected the old revision follow it.
    pub(super) fn unlink_removed(&mut self, ids: &BTreeSet<Uuid>) {
        let numbers: BTreeSet<u64> = self
            .tasks()
            .iter()
            .filter(|task| ids.contains(&task.id))
            .filter_map(|task| task.number)
            .collect();
        if ids.is_empty() {
            return;
        }
        let at = SystemTime::now();
        let mut moved = Vec::new();
        // A task already deleted keeps its links: undoing that delete must still match its
        // revision, and trash purge drops them.
        self.update_tasks_where(
            |task| {
                !ids.contains(&task.id)
                    && !task.soft_deleted
                    && (task.after.iter().any(|n| numbers.contains(n))
                        || task.after_ids.iter().any(|id| ids.contains(id)))
            },
            |task| {
                let before = task.revision;
                task.after.retain(|number| !numbers.contains(number));
                task.after_ids.retain(|id| !ids.contains(id));
                record_event(task, TaskEventKind::Edited, at, None, after_detail());
                moved.push((task.id, before, task.revision));
            },
        );
        for (id, before, after) in moved {
            for entry in &mut self.undo_stack {
                entry.retarget(id, before, after);
            }
        }
    }

    /// The tasks this process completed since the last take, oldest first.
    pub fn take_completed(&mut self) -> Vec<Uuid> {
        std::mem::take(&mut self.completed)
    }

    /// The tasks this process completed, and the paused ones it approved, without taking them.
    pub fn completed_ids(&self) -> (Vec<Uuid>, Vec<Uuid>) {
        (self.completed.clone(), self.approved.clone())
    }

    /// Put back what a failed save took, so a retry decides what that released again.
    pub fn restore_completed(&mut self, (completed, approved): (Vec<Uuid>, Vec<Uuid>)) {
        self.completed = completed;
        self.approved = approved;
    }

    /// Leave `id` ready although `after` released it: the owner has not approved it yet.
    pub fn pause_released(&mut self, id: Uuid, after: u64) -> Result<(), DomainError> {
        if self.task_mut(id)?.paused_after != Some(after) {
            self.task_mut(id)?.paused_after = Some(after);
            self.moved_on(id)?;
        }
        Ok(())
    }

    /// The paused tasks that were approved since the last take and wait for nothing else, each
    /// with the prerequisite that would have started it.
    pub fn take_approved(&mut self) -> Vec<(Uuid, u64)> {
        let approved = std::mem::take(&mut self.approved);
        let released = approved.into_iter().filter_map(|id| {
            let task = self.get(id)?;
            let still = task.status == HumanStatus::Ready
                && !self.is_hidden(task)
                && !task.soft_deleted
                && self.waiting_on(task).is_empty()
                && self.waiting_on_ids(task).is_empty();
            task.paused_after.filter(|_| still).map(|after| (id, after))
        });
        released.collect()
    }

    /// The `ready` tasks whose last prerequisite is among `done` (and still done), each with the
    /// prerequisite that released it, in board order by number.
    pub fn released_by(&self, done: &[Uuid]) -> Vec<(Uuid, u64)> {
        let released = self.released_ids(done).into_iter();
        released
            .filter_map(|(id, by)| Some((id, self.get(by)?.number?)))
            .collect()
    }

    /// [`Self::released_by`], with the prerequisite by its id: it may have no number yet.
    pub fn released_ids(&self, done: &[Uuid]) -> Vec<(Uuid, Uuid)> {
        let done: Vec<&Task> = done
            .iter()
            .filter_map(|id| self.get(*id))
            .filter(|task| task.status == HumanStatus::Done && !task.soft_deleted)
            .collect();
        let mut released: Vec<(Uuid, u64, Uuid)> = self
            .tasks()
            .iter()
            .filter(|task| {
                task.status == HumanStatus::Ready
                    && !task.soft_deleted
                    && !task.archived
                    && !task.is_notice()
                    && self.waiting_on(task).is_empty()
                    && self.waiting_on_ids(task).is_empty()
            })
            .filter_map(|task| {
                let by = done.iter().rev().find(|done| {
                    let number = done.number;
                    number.is_some_and(|number| task.after.contains(&number))
                        || task.after_ids.contains(&done.id)
                })?;
                Some((task.id, task.number.unwrap_or(u64::MAX), by.id))
            })
            .collect();
        released.sort_by_key(|(_, number, _)| *number);
        released.into_iter().map(|(id, _, by)| (id, by)).collect()
    }

    /// Start a task its prerequisite `after` released. When the top undo entry completed that
    /// prerequisite, undoing it also puts this task back.
    pub fn start_released(&mut self, id: Uuid, after: u64) -> Result<(), DomainError> {
        let by = current_actor();
        let at = SystemTime::now();
        let task = self.task_mut(id)?;
        let from = task.status;
        task.status = HumanStatus::Started;
        sync_block_with_status(task, at, &by);
        record_event(
            task,
            TaskEventKind::StatusSet,
            at,
            Some(&by),
            Some(EventDetail {
                after: Some(after),
                ..EventDetail::status(from, HumanStatus::Started)
            }),
        );
        let revision = task.revision;
        self.graft_released_undo(id, from, revision, after);
        Ok(())
    }

    /// Hold `id`, started just now by [`Self::start_released`], for an agent launch once the save
    /// carrying it lands.
    pub fn hold_launch(&mut self, id: Uuid, after: u64) {
        self.pending_launches.push((id, after));
    }

    /// The released tasks waiting on a launch, oldest first.
    pub fn take_pending_launches(&mut self) -> Vec<(Uuid, u64)> {
        std::mem::take(&mut self.pending_launches)
    }

    /// A released task's agent launched and its dispatch was recorded (the task was already
    /// started): name the prerequisite on that event. With `started_revision`, the task's
    /// revision right after the save that started it, also point the done's undo at the task's
    /// new revision, so undoing the done still puts it back to ready.
    pub fn note_released_dispatch(
        &mut self,
        id: Uuid,
        after: u64,
        started_revision: Option<Uuid>,
    ) -> Result<(), DomainError> {
        let task = self.task_mut(id)?;
        if let Some(event) = task
            .history
            .last_mut()
            .filter(|event| event.kind == TaskEventKind::Dispatched)
        {
            event.detail.get_or_insert_with(EventDetail::default).after = Some(after);
        }
        let revision = task.revision;
        for entry in &mut self.undo_stack {
            if let Some(started) = started_revision {
                entry.retarget(id, started, revision);
            }
        }
        Ok(())
    }

    /// A released task whose launch failed goes back to ready, and leaves the done's undo.
    /// `started_revision` is the task's revision right after the save that started it, which
    /// that undo entry expects. An edit since then (the board stays usable while the launch
    /// runs) does not keep it started; a status set since then is the caller's to respect.
    pub fn return_released_to_ready(
        &mut self,
        id: Uuid,
        started_revision: Uuid,
    ) -> Result<(), DomainError> {
        let by = current_actor();
        let at = SystemTime::now();
        let task = self.task_mut(id)?;
        if task.status != HumanStatus::Started {
            return Ok(());
        }
        task.status = HumanStatus::Ready;
        sync_block_with_status(task, at, &by);
        record_event(
            task,
            TaskEventKind::StatusSet,
            at,
            Some(&by),
            Some(EventDetail::status(
                HumanStatus::Started,
                HumanStatus::Ready,
            )),
        );
        for entry in &mut self.undo_stack {
            if let UndoEntry::Batch { entries } = entry {
                entries.retain(|leaf| {
                    !matches!(leaf, UndoEntry::Start { id: target, expected_revision, .. }
                        if *target == id && *expected_revision == started_revision)
                });
            }
        }
        Ok(())
    }

    /// Add `id`'s start to the undo entry that completed prerequisite `after` (found by that
    /// task's id, newest first), so undoing the done also puts this task back.
    fn graft_released_undo(&mut self, id: Uuid, previous: HumanStatus, revision: Uuid, after: u64) {
        let Some(prerequisite) = self.task_by_number(after).map(|task| task.id) else {
            return;
        };
        let Some(entry) = self.undo_stack.iter_mut().rev().find(|entry| {
            entry
                .leaf_entries()
                .into_iter()
                .any(|leaf| matches!(leaf, UndoEntry::Complete { id, .. } if *id == prerequisite))
        }) else {
            return;
        };
        let start = UndoEntry::Start {
            id,
            previous,
            expected_revision: revision,
        };
        match entry {
            UndoEntry::Batch { entries } => entries.push(start),
            other => {
                let first = other.clone();
                *other = UndoEntry::Batch {
                    entries: vec![first, start],
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{ProvenanceOrigin, TaskScope};

    fn project(path: &str) -> TaskScope {
        TaskScope::Project { path: path.into() }
    }

    fn create(state: &mut DomainState, title: &str) -> Uuid {
        let origin = ProvenanceOrigin::Manual;
        let created = state.create(title, None, TaskScope::Global, origin, None);
        created.expect("create")
    }

    /// `count` numbered tasks, alternating between two projects, then the desk.
    fn board(count: usize) -> (DomainState, Vec<Uuid>) {
        let mut state = DomainState::new();
        let ids: Vec<Uuid> = (0..count)
            .map(|index| {
                let scope = match index % 3 {
                    0 => project("/repos/app"),
                    1 => project("/repos/api"),
                    _ => TaskScope::Global,
                };
                state
                    .create(
                        format!("task {index}"),
                        None,
                        scope,
                        ProvenanceOrigin::Manual,
                        None,
                    )
                    .expect("create")
            })
            .collect();
        state.assign_numbers_for_persistence();
        (state, ids)
    }

    fn after(state: &DomainState, id: Uuid) -> Vec<u64> {
        state.get(id).expect("task").after.clone()
    }

    #[test]
    fn a_task_runs_after_tasks_in_any_project_and_waits_until_they_are_done() {
        let (mut state, ids) = board(3);
        assert!(state.set_after(ids[2], &[1, 2, 1]).expect("set"));
        assert_eq!(after(&state, ids[2]), vec![1, 2], "repeats collapse");
        let waiting = state.get(ids[2]).expect("task").clone();
        assert_eq!(state.waiting_on(&waiting), vec![1, 2]);
        assert_eq!(state.before(1), vec![3]);
        state.set_status(ids[0], HumanStatus::Done).expect("done");
        let waiting = state.get(ids[2]).expect("task").clone();
        assert_eq!(state.waiting_on(&waiting), vec![2]);
        assert!(!state.set_after(ids[2], &[1, 2]).expect("same list"));
    }

    #[test]
    fn refuses_itself_unknown_done_and_loops() {
        let (mut state, ids) = board(4);
        assert_eq!(
            state.set_after(ids[0], &[1]),
            Err(DomainError::AfterSelf(1))
        );
        assert_eq!(
            state.set_after(ids[0], &[9]),
            Err(DomainError::AfterUnknown(9))
        );
        state.set_status(ids[3], HumanStatus::Done).expect("done");
        assert_eq!(
            state.set_after(ids[0], &[4]),
            Err(DomainError::AfterDone(4))
        );
        state.set_after(ids[1], &[1]).expect("2 after 1");
        state.set_after(ids[2], &[2]).expect("3 after 2");
        let error = state.set_after(ids[0], &[3]).expect_err("loop through T2");
        assert_eq!(
            error,
            DomainError::AfterLoop {
                waiting: 3,
                prerequisite: 1
            }
        );
        assert_eq!(error.to_string(), "T3 already runs after T1");
        assert!(
            after(&state, ids[0]).is_empty(),
            "a refusal changes nothing"
        );
    }

    #[test]
    fn a_done_prerequisite_already_listed_may_stay() {
        let (mut state, ids) = board(3);
        state.set_after(ids[2], &[1]).expect("set");
        state.set_status(ids[0], HumanStatus::Done).expect("done");
        assert!(state
            .set_after(ids[2], &[1, 2])
            .expect("keeps the done one"));
    }

    #[test]
    fn chain_in_order_links_each_to_the_one_before_as_one_undo() {
        let (mut state, ids) = board(4);
        state.set_after(ids[3], &[1]).expect("existing link");
        let order = [ids[2], ids[0], ids[3]];
        assert!(state.chain_after(&order).expect("chain"));
        assert_eq!(after(&state, ids[0]), vec![3]);
        assert_eq!(after(&state, ids[3]), vec![1], "already after T1");
        state.undo().expect("undo");
        assert!(after(&state, ids[0]).is_empty());
        assert_eq!(after(&state, ids[3]), vec![1]);
        state.undo().expect("undo the earlier set");
        assert!(after(&state, ids[3]).is_empty());
    }

    #[test]
    fn a_chain_that_would_close_a_loop_changes_nothing() {
        let (mut state, ids) = board(3);
        state.set_after(ids[0], &[3]).expect("1 after 3");
        let error = state
            .chain_after(&[ids[0], ids[1], ids[2]])
            .expect_err("3 would run after 2 after 1 after 3");
        assert_eq!(
            error,
            DomainError::AfterLoop {
                waiting: 2,
                prerequisite: 3
            }
        );
        assert!(after(&state, ids[1]).is_empty());
    }

    #[test]
    fn a_set_over_marked_tasks_cannot_loop_through_itself() {
        let (mut state, ids) = board(3);
        let error = state
            .set_after_batch(&[ids[0], ids[1]], &[2])
            .expect_err("T2 cannot run after itself");
        assert_eq!(error, DomainError::AfterSelf(2));
        assert!(after(&state, ids[0]).is_empty(), "nothing applied");
        assert!(state.set_after_batch(&[ids[0], ids[1]], &[3]).expect("set"));
        state.undo().expect("one undo");
        assert!(after(&state, ids[0]).is_empty() && after(&state, ids[1]).is_empty());
    }

    #[test]
    fn deleting_a_prerequisite_unlinks_it_and_undo_restores_the_links() {
        let (mut state, ids) = board(4);
        state.set_after(ids[2], &[1]).expect("set");
        state.set_after(ids[3], &[1, 2]).expect("set");
        state.set_status(ids[2], HumanStatus::Ready).expect("ready");
        assert_eq!(state.unwaited_by_delete(&[ids[0]]), vec![(3, 1)]);
        state.soft_delete(ids[0]).expect("delete");
        assert!(after(&state, ids[2]).is_empty());
        assert_eq!(after(&state, ids[3]), vec![2]);
        assert_eq!(
            state.get(ids[2]).expect("task").status,
            HumanStatus::Ready,
            "no auto-start"
        );
        assert!(state.take_completed().is_empty());
        state.undo().expect("one undo");
        assert!(!state.get(ids[0]).expect("task").soft_deleted);
        assert_eq!(after(&state, ids[2]), vec![1]);
        assert_eq!(after(&state, ids[3]), vec![1, 2]);
    }

    /// A dependent deleted first keeps its link when its prerequisite is deleted after it, so
    /// both deletes undo in turn.
    #[test]
    fn deleting_a_prerequisite_leaves_an_already_deleted_dependent_undoable() {
        let (mut state, ids) = board(3);
        state.set_after(ids[2], &[1]).expect("set");
        state.soft_delete(ids[2]).expect("delete the dependent");
        state.soft_delete(ids[0]).expect("delete the prerequisite");
        state.undo().expect("undo the prerequisite's delete");
        state.undo().expect("undo the dependent's delete");
        assert!(!state.get(ids[0]).expect("task").soft_deleted);
        assert!(!state.get(ids[2]).expect("task").soft_deleted);
        assert_eq!(after(&state, ids[2]), vec![1]);
    }

    #[test]
    fn a_bulk_delete_unlinks_in_the_same_undo_entry() {
        let (mut state, ids) = board(3);
        state.set_after(ids[2], &[1, 2]).expect("set");
        state.soft_delete_batch(&[ids[0], ids[1]]).expect("delete");
        assert!(after(&state, ids[2]).is_empty());
        state.undo().expect("undo");
        assert_eq!(after(&state, ids[2]), vec![1, 2]);
    }

    #[test]
    fn a_delete_with_links_is_not_sent_to_trash_by_its_own_unlinks() {
        let (mut state, ids) = board(2);
        state.set_after(ids[1], &[1]).expect("set");
        state.soft_delete(ids[0]).expect("delete");
        assert!(
            state.trash_eligible(SystemTime::now()).is_empty(),
            "the delete is still the top undo entry"
        );
    }

    #[test]
    fn a_trash_purge_drops_leftover_links() {
        let (mut state, ids) = board(3);
        state.set_after(ids[2], &[1, 2]).expect("set");
        // A link the delete could not see: the task carries it, but trash takes the task.
        state.remove_tasks(&BTreeSet::from([ids[0]]));
        assert_eq!(after(&state, ids[2]), vec![2]);
    }

    #[test]
    fn the_last_prerequisite_done_releases_ready_tasks_only() {
        let (mut state, ids) = board(5);
        for id in &ids[2..] {
            state.set_after(*id, &[1, 2]).expect("set");
        }
        state.set_status(ids[2], HumanStatus::Ready).expect("ready");
        state
            .set_status(ids[3], HumanStatus::Review)
            .expect("review");
        state.complete(ids[0]).expect("done");
        let done = state.take_completed();
        assert!(state.released_by(&done).is_empty(), "T2 is not done yet");
        state
            .set_status(ids[1], HumanStatus::Review)
            .expect("review");
        assert!(state.take_completed().is_empty(), "review is not done");
        state.complete(ids[1]).expect("done");
        let done = state.take_completed();
        assert_eq!(state.released_by(&done), vec![(ids[2], 2)]);
    }

    #[test]
    fn a_released_start_names_its_prerequisite_and_undoes_with_the_done() {
        let (mut state, ids) = board(2);
        state.set_after(ids[1], &[1]).expect("set");
        state.set_status(ids[1], HumanStatus::Ready).expect("ready");
        state
            .set_status(ids[0], HumanStatus::Started)
            .expect("started");
        state.complete(ids[0]).expect("done");
        let done = state.take_completed();
        for (id, after) in state.released_by(&done) {
            state.start_released(id, after).expect("start");
        }
        let task = state.get(ids[1]).expect("task");
        assert_eq!(task.status, HumanStatus::Started);
        let event = task.history.last().expect("event");
        assert_eq!(
            event.detail.as_ref().and_then(|detail| detail.after),
            Some(1)
        );
        assert_eq!(
            crate::activity::event_text(event).as_deref(),
            Some("started · after T1")
        );
        state.undo().expect("undo the done");
        assert_eq!(
            state.get(ids[0]).expect("task").status,
            HumanStatus::Started,
            "the done goes back to the status it left"
        );
        assert_eq!(state.get(ids[1]).expect("task").status, HumanStatus::Ready);
    }

    /// A task waits on what it names by id as on a number, also while that is not here, and
    /// nothing starts it before.
    #[test]
    fn a_prerequisite_named_by_id_holds_a_ready_task_until_it_is_here_and_done() {
        let (mut state, ids) = board(3);
        let (first, waiting) = (ids[0], ids[1]);
        let elsewhere = Uuid::new_v4();
        assert_eq!(state.add_after_id(waiting, elsewhere), Ok(true));
        assert_eq!(state.add_after_id(waiting, elsewhere), Ok(false));
        assert_eq!(state.add_after_id(waiting, first), Ok(true));
        assert_eq!(state.add_after_id(waiting, first), Ok(false));
        let task = state.get(waiting).expect("task");
        assert_eq!(
            (&task.after[..], &task.after_ids[..]),
            (&[1][..], &[elsewhere][..])
        );
        state
            .set_status(waiting, HumanStatus::Ready)
            .expect("ready");

        state.complete(first).expect("done");
        assert_eq!(state.released_by(&[first]), [], "the other is not here");
        let mut arrived = Task::clone(state.get(ids[2]).expect("task"));
        (arrived.id, arrived.number) = (elsewhere, Some(9));
        arrived.after.clear();
        state.tasks_mut().push(std::sync::Arc::new(arrived));
        assert_eq!(state.released_by(&[first]), [], "here, and not done");
        state.complete(elsewhere).expect("done");
        assert_eq!(state.released_by(&[elsewhere]), [(waiting, 9)]);
    }

    #[test]
    fn links_by_id_close_no_loop_and_one_that_would_starts_nothing() {
        let (mut state, ids) = board(3);
        let (a, b, c) = (ids[0], ids[1], ids[2]);
        let looped = |id, prerequisite| Err(DomainError::AfterIdLoop { id, prerequisite });
        assert_eq!(state.add_after_id(a, a), looped(a, a));
        state.set_after(b, &[1]).expect("b after a");
        state.add_after_id(c, b).expect("c after b");
        assert_eq!(state.add_after_id(a, c), looped(a, c));

        // No number anywhere on the way: only the ids can tell.
        let (x, y) = (create(&mut state, "x"), create(&mut state, "y"));
        assert_eq!(state.add_after_id(x, y), Ok(true));
        let task = state.get(x).expect("task");
        assert_eq!((task.number, &task.after_ids[..]), (None, &[y][..]));
        assert_eq!(state.add_after_id(y, x), looped(y, x));
        // Nor on the way of a link by number: T3 -> x -> y -> T1.
        state.task_mut(c).expect("task").after = Vec::new();
        state.task_mut(c).expect("task").after_ids = vec![x];
        state.task_mut(y).expect("task").after_ids = vec![a];
        let error = state.check_after(a, &[3]).expect_err("a loop");
        assert_eq!(error.to_string(), "T3 already runs after T1");
        state.task_mut(c).expect("task").after = vec![2];
        state.task_mut(c).expect("task").after_ids = Vec::new();

        // Made on two machines that did not know of each other's link.
        state.task_mut(a).expect("task").after_ids = vec![c];
        state.settle_after_ids();
        let task = state.get(a).expect("task");
        assert_eq!((task.after.len(), &task.after_ids[..]), (0, &[c][..]));
        state.set_status(a, HumanStatus::Ready).expect("ready");
        assert_eq!(state.waiting_on_ids(state.get(a).expect("task")), [c]);
    }

    #[test]
    fn a_start_is_held_by_name_for_each_prerequisite_named_by_id() {
        let (mut state, ids) = board(2);
        let waiting = ids[1];
        let text = |state: &DomainState| state.waiting_text(state.get(waiting).expect("task"));
        assert_eq!(text(&state), None);
        let unnumbered = create(&mut state, "not saved yet");
        let start = |id: &str| Uuid::parse_str(id).expect("uuid");
        let elsewhere = start("a3f20000-0000-4000-8000-000000000001");
        let near = start("a3f2c000-0000-4000-8000-000000000001");
        state.task_mut(waiting).expect("task").after_ids = vec![elsewhere];
        // The other tasks' ids are random, and may start like any of these.
        let handle = |state: &DomainState, id, named: &[Uuid]| {
            let all = state.tasks().iter().map(|task| task.id);
            crate::domain::local_handle(id, all.chain(named.iter().copied()))
        };
        let pending = handle(&state, elsewhere, &[elsewhere]);
        assert_eq!(
            text(&state),
            Some(format!("T2 runs after {pending} (pending)"))
        );
        state.set_after(waiting, &[1]).expect("after");
        let named = vec![elsewhere, near, unnumbered, ids[0]];
        let [far, near, known] = [elsewhere, near, unnumbered].map(|id| handle(&state, id, &named));
        state.task_mut(waiting).expect("task").after_ids = named;
        assert_eq!(
            text(&state),
            Some(format!(
                "T2 runs after T1 (open), {far} (pending), {near} (pending), {known} (pending), \
                 T1 (open)"
            ))
        );
        state.complete(ids[0]).expect("done");
        state.task_mut(waiting).expect("task").after_ids = vec![ids[0]];
        assert_eq!(text(&state), None);
    }

    #[test]
    fn a_chain_leaves_what_a_task_names_by_id() {
        let (mut state, ids) = board(2);
        let elsewhere = Uuid::new_v4();
        state.add_after_id(ids[1], elsewhere).expect("link");
        assert_eq!(state.chain_after(&ids), Ok(true));
        let links = |state: &DomainState| {
            let task = state.get(ids[1]).expect("task");
            (task.after.clone(), task.after_ids.clone())
        };
        assert_eq!(links(&state), (vec![1], vec![elsewhere]));
        state.undo().expect("undo");
        assert_eq!(links(&state), (vec![], vec![elsewhere]));
    }

    /// What sets the numbers does not show the ids, so it may not lose them, and undo puts both
    /// back.
    #[test]
    fn setting_numbers_keeps_the_ids_and_clearing_takes_both() {
        let (mut state, ids) = board(3);
        let waiting = ids[2];
        let elsewhere = Uuid::new_v4();
        state.add_after_id(waiting, elsewhere).expect("link");
        let links = |state: &DomainState| {
            let task = state.get(waiting).expect("task");
            (task.after.clone(), task.after_ids.clone())
        };
        let kept = vec![elsewhere];
        state.set_after(waiting, &[1]).expect("set");
        assert_eq!(links(&state), (vec![1], kept.clone()));
        state.edit_after(waiting, &[2]).expect("edit");
        assert_eq!(links(&state), (vec![2], kept.clone()));
        assert_eq!(state.edit_after(waiting, &[2]), Ok(false));
        assert_eq!(state.set_after(waiting, &[]), Ok(true));
        assert_eq!(links(&state), (vec![], vec![]));
        state.undo().expect("undo");
        assert_eq!(links(&state), (vec![2], kept));
        assert_eq!(state.edit_after(waiting, &[]), Ok(true));
        assert_eq!(links(&state), (vec![], vec![]));

        // The task page's save does the same.
        let save = |after: &[u64]| crate::domain::TaskEdit {
            after: Some(after.to_vec()),
            ..Default::default()
        };
        state.add_after_id(waiting, elsewhere).expect("link");
        state.edit_task(waiting, &save(&[1])).expect("edit");
        assert_eq!(links(&state), (vec![1], vec![elsewhere]));
        state.edit_task(waiting, &save(&[])).expect("edit");
        assert_eq!(links(&state), (vec![], vec![]));
    }

    /// Nobody waits on a deleted task, and trash takes the id along.
    #[test]
    fn a_deleted_prerequisite_named_by_id_is_waited_on_no_more() {
        let (mut state, ids) = board(2);
        let (gone, waiting) = (ids[0], ids[1]);
        state.task_mut(waiting).expect("task").after_ids = vec![gone];
        let waits = |state: &DomainState| {
            let task = state.get(waiting).expect("task");
            !state.waiting_on_ids(task).is_empty()
        };
        assert!(waits(&state));
        state.soft_delete(gone).expect("delete");
        assert!(!waits(&state));
        state.undo().expect("undo");
        assert!(waits(&state), "it is back");
        state.soft_delete(gone).expect("delete");
        state.remove_tasks(&BTreeSet::from([gone]));
        assert!(!waits(&state));
        assert!(state.get(waiting).expect("task").after_ids.is_empty());
    }

    /// A copy of a board that is out of reach: nothing here is numbered.
    fn away(state: &mut DomainState) {
        state.leave_numbers_to_home();
    }

    #[test]
    fn a_task_made_while_home_is_away_has_a_name_and_no_number() {
        let (mut state, ids) = board(1);
        away(&mut state);
        let new = create(&mut state, "offline");
        assert_eq!(state.get(new).expect("task").name(), None, "not saved yet");
        state.assign_numbers_for_persistence();
        let task = state.get(new).expect("task");
        assert_eq!(task.number, None);
        let handle = task.handle.expect("a handle");
        assert!(handle.begins(new));
        assert_eq!(task.board_identifier(), Some(handle.to_string()));
        assert_eq!(state.new_handles(), [(handle, new)]);
        assert_eq!(state.task_by_handle(handle).map(|task| task.id), Some(new));
        let known = state.get(ids[0]).expect("task");
        assert_eq!(known.board_identifier().as_deref(), Some("T1"));
        // It counts as saved: what is done to it next is a change of it.
        state.clear_merge_bases();
        state.add_step(new, "a step").expect("step");
        let made = state.made();
        assert_eq!((made.new.len(), made.changed.len()), (0, 1));
        assert!(!serde_json::to_string(&state).expect("json").contains("L-"));
    }

    /// Whoever wrote the first one down still means that task.
    #[test]
    fn a_name_that_was_given_stays_when_another_id_starts_alike() {
        let id = |text: &str| Uuid::parse_str(text).expect("uuid");
        let first = id("a3f20000-0000-4000-8000-000000000001");
        let near = id("a3f2c000-0000-4000-8000-000000000001");
        let mut state = DomainState::new();
        away(&mut state);
        let add = |state: &mut DomainState, known_as| {
            let made = create(state, "offline");
            assert!(state.identify_new_task(made, known_as).expect("id"));
            state.assign_numbers_for_persistence();
            state
                .get(known_as)
                .and_then(|task| task.handle)
                .expect("a handle")
        };
        let short = add(&mut state, first);
        assert_eq!(short.to_string(), "L-a3f2");
        state.set_handles([(short, first)].into());
        let long = add(&mut state, near);
        assert_eq!(long.to_string(), "L-a3f2c");
        let of = |state: &DomainState, handle| state.task_by_handle(handle).map(|task| task.id);
        assert_eq!(
            (of(&state, short), of(&state, long)),
            (Some(first), Some(near))
        );
        assert_eq!(
            state.get(first).expect("task").handle,
            Some(short),
            "as it was"
        );
        assert_eq!(state.new_handles(), [(long, near)]);

        // Where nobody was told a name, a short one that fits both names neither.
        state.set_handles(Default::default());
        assert_eq!(of(&state, short), None);
        assert_eq!(of(&state, long), Some(near));
        // Numbered, it is still found by what it was called.
        state.set_handles([(short, first)].into());
        state.task_mut(first).expect("task").number = Some(7);
        let task = state.task_by_handle(short).expect("task");
        assert_eq!(task.board_identifier().as_deref(), Some("T7"));
    }

    /// Said by its id on a device, while Home already knows it by the number that it got since.
    #[test]
    fn a_done_prerequisite_that_got_its_number_since_is_still_there() {
        let (mut state, ids) = board(3);
        let [other, first, second] = [ids[0], ids[1], ids[2]];
        state.set_after(second, &[2]).expect("after");
        state.complete(first).expect("done");
        assert_eq!(state.check_after_ids(Some(second), &[first]), Ok(()));
        let edited = state.edit_after_named(second, &[1], Some(&[first]));
        assert_eq!(edited, Ok(true));
        let task = state.get(second).expect("task");
        assert_eq!(
            (&task.after[..], &task.after_ids[..]),
            (&[1, 2][..], &[][..])
        );
        // Nobody else waits for what is done already.
        let done = Err(DomainError::AfterIdDone(first));
        assert_eq!(state.check_after_ids(Some(other), &[first]), done);
    }

    #[test]
    fn a_chain_goes_through_tasks_without_a_number() {
        let (mut state, ids) = board(1);
        away(&mut state);
        let [x, y] = ["x", "y"].map(|title| create(&mut state, title));
        state.assign_numbers_for_persistence();
        let chain = [ids[0], x, y];
        assert_eq!(state.chain_after(&chain), Ok(true));
        let links = |state: &DomainState, id| {
            let task = state.get(id).expect("task");
            (task.after.clone(), task.after_ids.clone())
        };
        assert_eq!(links(&state, x), (vec![1], vec![]));
        assert_eq!(links(&state, y), (vec![], vec![x]));
        assert_eq!(state.chain_after(&chain), Ok(false), "it is there");
        let looped = Err(DomainError::AfterIdLoop {
            id: x,
            prerequisite: y,
        });
        assert_eq!(state.chain_after(&[y, x]), looped);
        state.undo().expect("undo");
        assert_eq!(links(&state, x), (vec![], vec![]));
        assert_eq!(links(&state, y), (vec![], vec![]));
    }

    #[test]
    fn a_task_without_a_number_can_be_waited_for_by_name() {
        let (mut state, ids) = board(2);
        away(&mut state);
        let [x, y] = ["x", "y"].map(|title| create(&mut state, title));
        state.assign_numbers_for_persistence();
        state
            .set_after_ids_on_create(y, &[x, ids[0], x])
            .expect("after");
        let task = state.get(y).expect("task");
        assert_eq!((&task.after[..], &task.after_ids[..]), (&[1][..], &[x][..]));
        let [x_name, y_name] = [x, y].map(|id| state.get(id).unwrap().name().unwrap());
        let waits = format!("{y_name} runs after T1 (open), {x_name} (pending)");
        assert_eq!(state.waiting_text(task), Some(waits));
        assert_eq!(state.named_prerequisites(task), [(x, x_name, true)]);

        let looped = |id, prerequisite| Err(DomainError::AfterIdLoop { id, prerequisite });
        assert_eq!(state.edit_after_named(x, &[], Some(&[y])), looped(x, y));
        assert_eq!(state.edit_after_named(x, &[], Some(&[x])), looped(x, x));
        state
            .edit_after_named(ids[1], &[], Some(&[y]))
            .expect("after");
        assert_eq!(
            state.edit_after(x, &[2]),
            looped(x, ids[1]),
            "through a number"
        );
        let nobody = Uuid::new_v4();
        let unknown = Err(DomainError::AfterIdUnknown(nobody));
        assert_eq!(state.edit_after_named(x, &[], Some(&[nobody])), unknown);
        state.set_status(x, HumanStatus::Done).expect("done");
        assert_eq!(
            state.named_prerequisites(state.get(y).unwrap()),
            [(x, x_name, false)]
        );
        assert_eq!(
            state.check_after_ids(None, &[x]),
            Err(DomainError::AfterIdDone(x))
        );

        // All of them are named: what is left out goes.
        assert_eq!(
            state.edit_after_named(y, &[2], Some(&[])),
            looped(y, ids[1])
        );
        assert_eq!(state.edit_after_named(y, &[1], Some(&[])), Ok(true));
        let task = state.get(y).expect("task");
        assert_eq!((&task.after[..], task.after_ids.len()), (&[1][..], 0));
        assert_eq!(
            state.set_after_named(&[x, y], &[1], Some(&[y])),
            looped(y, y)
        );
    }
}
