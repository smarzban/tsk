//! Making changes on a copy of the board, by the rules the commands on Home go by. The copy is
//! thrown away when one of them is refused.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::change::{
    ArtifactChange, Change, EditTask, NewCheckout, NewTask, SetStatus, StepChange, TaskRef, Undo,
    Words,
};
use super::view::{Seen, UndoView, Viewer};
use crate::agents::AgentProfiles;
use crate::cli::add::{existing_task, has_c0_control, shape_new_task, step_text};
use crate::device::Role;
use crate::domain::{
    block_text, normalize_project_title, normalize_thread, parse_due, thread_refusal_message,
    ArtifactDraft, Assignee, BlockDraft, BlockField, BlockKind, BlockOn, BlockPatch, DomainError,
    DomainState, EnvId, EnvironmentWordError, HumanStatus, ProvenanceOrigin, RepositoryOrigin,
    ReviewDraft, ReviewPatch, Task, TaskEdit, TaskScope,
};
use crate::git_base::is_valid_branch_ref;
use crate::transport::RpcError;

/// What a change was made to, for the answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Target {
    Task(Uuid),
    /// By its key.
    Project(String),
    Assignee(String),
    /// What was undone is told by the board.
    Undone,
}

/// Who makes the changes, with what Home knows beside the board.
pub(super) struct Maker<'a> {
    pub(super) viewer: &'a Viewer,
    /// What the device is called.
    pub(super) device: &'a str,
    /// Who the changes are recorded as made by.
    pub(super) actor: &'a str,
    /// The version of the board that they are made on.
    pub(super) version: String,
    /// `None` when `config.toml` does not read.
    pub(super) profiles: Option<&'a AgentProfiles>,
}

type Made = Result<(Target, bool), RpcError>;

fn refused(code: &'static str, why: impl Into<String>) -> RpcError {
    RpcError::new(code, why)
}

impl Maker<'_> {
    /// Make `change` on `state`, and say what it was made to and whether that is any different.
    pub(super) fn make(&self, state: &mut DomainState, change: &Change) -> Made {
        match change {
            Change::Add(new) => self.add(state, new),
            Change::Edit(edit) => self.edit(state, edit),
            Change::Status(set) => self.status(state, set),
            Change::Steps(change) => {
                let id = self.to_change(state, change.task)?;
                let changed = steps(state, id, &change.step)?;
                Ok((Target::Task(id), changed))
            }
            Change::Checks(checks) => {
                let id = self.to_change(state, checks.task)?;
                let mut changed = false;
                for (position, to) in &checks.set {
                    let index = position
                        .checked_sub(1)
                        .ok_or_else(|| refused("unknown-check", "checks count from 1"))?;
                    changed |= state.set_check(id, index, *to).map_err(why_not)?;
                }
                Ok((Target::Task(id), changed))
            }
            Change::Artifact(change) => {
                let id = self.to_change(state, change.task)?;
                let changed = self.artifact(state, id, &change.artifact)?;
                Ok((Target::Task(id), changed))
            }
            Change::Reply(reply) => {
                let id = self.to_change(state, reply.task)?;
                let index = state.reply(id, &reply.text, self.actor);
                let index = index.map_err(why_not)?;
                if let Some(known_as) = reply.id {
                    let named = state.identify_new_reply(id, index, known_as);
                    if !named.map_err(why_not)? {
                        return Err(id_taken());
                    }
                }
                Ok((Target::Task(id), true))
            }
            Change::Archive(set) => {
                let id = self.to_change(state, set.task)?;
                let changed = found(state, id)?.archived != set.archived;
                if changed {
                    state.file_tasks(&[id], false).map_err(why_not)?;
                }
                Ok((Target::Task(id), changed))
            }
            Change::Checkout(new) => self.checkout(state, new),
            Change::Delete(one) => {
                let id = self.to_change(state, one.task)?;
                state.soft_delete(id).map_err(why_not)?;
                Ok((Target::Task(id), true))
            }
            Change::EditReply(edit) => {
                let id = self.to_change(state, edit.task)?;
                let edited = state.edit_reply(id, edit.reply, &edit.text);
                edited.map_err(why_not)?;
                Ok((Target::Task(id), true))
            }
            Change::DeleteReply(old) => {
                let id = self.to_change(state, old.task)?;
                state.delete_reply(id, old.reply).map_err(why_not)?;
                Ok((Target::Task(id), true))
            }
            Change::ProjectTitle(set) => {
                let key = project(state, &set.project)?;
                let title = set.title.as_deref().unwrap_or_default();
                let now = state.projects().get(&key);
                let now = now.and_then(|record| record.title.clone());
                // One that came through before, without its answer, is there.
                let there = now == normalize_project_title(title);
                let seen = set.board_version.as_ref();
                let moved = seen.is_some_and(|seen| *seen != self.version);
                if !there && (now != set.was || moved) {
                    let name = state.project_name(&key);
                    let why = format!("the project is called {name} by now; look again");
                    return Err(refused("title-changed", why));
                }
                let changed = state.set_project_title(&key, title).map_err(why_not)?;
                Ok((Target::Project(key), changed))
            }
            Change::ProjectArchive(set) => {
                let key = project(state, &set.project)?;
                let changed = match set.archived {
                    true => state.archive_project(&key),
                    false => state.unarchive_project(&key),
                };
                Ok((Target::Project(key), changed.map_err(why_not)?))
            }
            Change::HideAssignee(hide) => {
                let name = thread_name(&hide.name, "assignee")?;
                let changed = state.hide_assignee(&name);
                Ok((Target::Assignee(name), changed))
            }
            Change::Approve(approve) => {
                let id = self.to_change(state, approve.task)?;
                let approval = approve.approval.clone();
                let given = approval.is_some();
                let changed = state.set_approval(id, approval).map_err(why_not)?;
                if given && state.approval_of(id).is_none() {
                    let why = "the task is not what was approved any more; look again";
                    return Err(refused("approval-stale", why));
                }
                Ok((Target::Task(id), changed))
            }
            Change::Undo(Undo { entry }) => {
                let undoable = UndoView::all(state);
                let Some(last) = undoable.last() else {
                    return Err(refused("nothing-to-undo", "there is nothing to undo"));
                };
                if last.entry != *entry {
                    let why = "something else was done on the board meanwhile; look again";
                    return Err(refused("undo-changed", why));
                }
                state.undo().map_err(why_not)?;
                Ok((Target::Undone, true))
            }
        }
    }

    /// The task that `named` is for this device. One it may not see is one that is not there.
    pub(super) fn find(&self, state: &DomainState, named: TaskRef) -> Result<Uuid, RpcError> {
        find(state, &self.viewer.sees(state), named)
    }

    /// [`Self::find`] for a change. What a worker's tasks wait for is there to be read only.
    fn to_change(&self, state: &DomainState, named: TaskRef) -> Result<Uuid, RpcError> {
        let id = self.find(state, named)?;
        if self.viewer.role == Role::Worker {
            let task = found(state, id)?;
            if !self.viewer.works_on(task) {
                let why = "a worker device changes only the tasks that are its own";
                return Err(refused("role-refused", why));
            }
            if task.status == HumanStatus::Done {
                let why = "a worker device changes nothing on a task that is done";
                return Err(refused("role-refused", why));
            }
        }
        Ok(id)
    }

    fn assignee(&self, name: &str) -> Result<Assignee, RpcError> {
        // Without the profiles an agent's name would become a person's.
        let profiles = self.profiles.ok_or_else(|| {
            refused(
                "agent-config",
                "the agent profiles on the board's machine could not be read",
            )
        })?;
        let assignee = profiles.resolve_assignee(name);
        assignee.map_err(|error| refused("invalid-assignee", error))
    }

    fn add(&self, state: &mut DomainState, new: &NewTask) -> Made {
        let NewTask {
            id: known_as,
            number,
            title,
            notes,
            project: key,
            thread,
            assignee,
            base,
            machine: on,
            checkout,
            due,
            after,
            after_ids,
            steps,
            step_ids,
            ready,
            once,
        } = new;
        let title = checked_title(title)?;
        let scope = scope(state, key.as_deref())?;
        let thread = thread.as_deref().map(|name| thread_name(name, "thread"));
        let thread = thread.transpose()?;
        let assignee = assignee.as_deref().map(|name| self.assignee(name));
        let assignee = assignee.transpose()?;
        let base = base.as_deref().map(branch).transpose()?;
        let on = on.as_deref().map(|word| machine(state, word)).transpose()?;
        let due = due.as_deref().map(day).transpose()?;
        let steps = steps.iter().map(|text| step(text));
        let steps: Vec<String> = steps.collect::<Result<_, _>>()?;
        if !step_ids.is_empty() && step_ids.len() != steps.len() {
            let why = "each step has an id, or none has";
            return Err(refused("invalid-params", why));
        }
        if *once {
            let there = existing_task(
                state,
                title,
                &scope,
                thread.as_deref(),
                assignee.as_ref(),
                base.as_deref(),
                on.as_ref(),
                *checkout,
                due.as_deref(),
            );
            if let Some(task) = there {
                return Ok((Target::Task(task.id), false));
            }
        }
        let notes = notes.clone().filter(|notes| !notes.trim().is_empty());
        let status = match ready {
            true => HumanStatus::Ready,
            false => HumanStatus::Open,
        };
        let origin = ProvenanceOrigin::Capture;
        let id = state
            .create_configured(title, notes, scope, origin, thread, assignee, base)
            .map_err(why_not)?;
        let id = match known_as {
            None => id,
            Some(known_as) => {
                let named = state.identify_new_task(id, *known_as);
                if !named.map_err(why_not)? {
                    return Err(id_taken());
                }
                *known_as
            }
        };
        state.set_env_on_create(id, on).map_err(why_not)?;
        state
            .set_checkout_on_create(id, *checkout)
            .map_err(why_not)?;
        state.set_due_on_create(id, due).map_err(why_not)?;
        // The number is the board's from here on: the store is locked.
        state.assign_numbers_for_persistence();
        if number.is_some() && found(state, id)?.number != *number {
            let why = "another task was added meanwhile; look again";
            return Err(refused("task-changed", why));
        }
        let after = (after.clone(), after_ids.clone());
        shape_new_task(state, id, &after, &steps, status).map_err(why_not)?;
        let added: Vec<Uuid> = found(state, id)?.steps.iter().map(|step| step.id).collect();
        for (step, known_as) in added.into_iter().zip(step_ids) {
            identify_step(state, id, step, *known_as)?;
        }
        Ok((Target::Task(id), true))
    }

    fn edit(&self, state: &mut DomainState, edit: &EditTask) -> Made {
        let EditTask {
            task,
            title,
            notes,
            append_notes,
            project: key,
            thread,
            assignee,
            base,
            machine: on,
            checkout,
            due,
            after,
            after_ids,
            on: waits_on,
        } = edit;
        let id = self.to_change(state, *task)?;
        let now = found(state, id)?.clone();
        // Only what is different, so that repeating an edit is none.
        let mut fields = TaskEdit::default();
        if let Some(title) = title {
            let title = checked_title(title)?;
            fields.title = (title != now.title).then(|| title.to_string());
        }
        let mut next = match notes {
            Some(notes) => notes.clone().filter(|notes| !notes.trim().is_empty()),
            None => now.notes.clone(),
        };
        if let Some(more) = append_notes {
            next = Some(match next.filter(|notes| !notes.trim().is_empty()) {
                Some(notes) => format!("{}\n\n{more}", notes.trim_end()),
                None => more.clone(),
            });
        }
        fields.notes = (next != now.notes).then_some(next);
        if let Some(key) = key {
            let to = scope(state, key.as_deref())?;
            fields.scope = (to != now.scope).then_some(to);
        }
        if let Some(name) = thread {
            let name = name.as_deref().map(|name| thread_name(name, "thread"));
            let name = name.transpose()?;
            fields.thread = (name != now.thread).then_some(name);
        }
        if let Some(due) = due {
            let due = due.as_deref().map(day).transpose()?;
            fields.due = (due != now.due).then_some(due);
        }
        let mut changed = !fields.is_empty();
        if changed {
            state.edit_task(id, &fields).map_err(why_not)?;
        }
        if let Some(name) = assignee {
            let to = name
                .as_deref()
                .map(|name| self.assignee(name))
                .transpose()?;
            changed |= state.assign(id, to).map_err(why_not)?;
        }
        if let Some(base) = base {
            let base = base.as_deref().map(branch).transpose()?;
            changed |= state.set_base(id, base).map_err(why_not)?;
        }
        if let Some(checkout) = checkout {
            let set = state.set_checkout_batch(&[id], *checkout);
            changed |= set.map_err(why_not)?;
        }
        if let Some(word) = on {
            let on = word.as_deref().map(|word| machine(state, word));
            changed |= state.set_task_env(id, on.transpose()?).map_err(why_not)?;
        }
        if after.is_some() || after_ids.is_some() {
            let numbers = after.as_ref().unwrap_or(&now.after);
            let set = state.set_after_named(&[id], numbers, after_ids.as_deref());
            changed |= set.map_err(why_not)?;
        }
        if let Some(waits_on) = waits_on {
            let record = now.block.as_ref().map(|record| record.kind);
            let kind = record.ok_or_else(|| why_not(DomainError::NotBlocked(id)))?;
            let on = self.waits_on(state, id, waits_on, kind)?;
            changed |= state.set_on(id, on).map_err(why_not)?;
        }
        Ok((Target::Task(id), changed))
    }

    /// Who a record waits on, as typed. A task it names is one that this device sees.
    fn waits_on(
        &self,
        state: &DomainState,
        id: Uuid,
        word: &str,
        kind: BlockKind,
    ) -> Result<BlockOn, RpcError> {
        // Without the profiles a name is plain text, as it is for `tsk status --on`.
        let nobody = AgentProfiles::default();
        let on = self.profiles.unwrap_or(&nobody).resolve_on(word, kind);
        match &on {
            BlockOn::Task(number) => {
                let other = self.find(state, TaskRef::Number(*number)).ok();
                if other.is_none_or(|other| other == id) {
                    let why = format!("T{number} is not another task on the board");
                    return Err(refused("invalid-blocker", why));
                }
            }
            BlockOn::Other(text) => {
                block_text(Some(text), BlockField::On).map_err(too_long)?;
            }
            BlockOn::You | BlockOn::Agent(_) => {}
        }
        Ok(on)
    }

    /// A plain change of status: nothing is launched or told, on any machine. What a done releases
    /// is settled by the save.
    fn status(&self, state: &mut DomainState, set: &SetStatus) -> Made {
        let id = self.to_change(state, set.task)?;
        let now = found(state, id)?;
        let (was, record) = (now.status, now.block.as_ref().map(|record| record.kind));
        let changed = match (set.status, &set.words) {
            (HumanStatus::Blocked, Some(words)) => {
                let draft = self.block(state, id, words)?;
                match record {
                    Some(BlockKind::Blocked) => state.edit_block(id, block_patch(words, draft)),
                    _ => state.block_batch(&[id], &draft, self.actor),
                }
            }
            (HumanStatus::Review, Some(words)) => {
                let draft = self.review(state, id, words)?;
                match record {
                    Some(BlockKind::Review) => state.edit_review(id, review_patch(words, draft)),
                    _ => state.review_batch(&[id], &draft, self.actor),
                }
            }
            (_, Some(_)) => {
                let why = "only a block and a review say something";
                return Err(refused("invalid-params", why));
            }
            (status, None) if status == was => Ok(false),
            (HumanStatus::Done, None) => state.complete_batch(&[id]).map(|()| true),
            (HumanStatus::Started, None) => {
                let waits = (!set.force).then(|| state.waiting_text(now)).flatten();
                if let Some(waits) = waits {
                    return Err(refused("after-not-done", waits));
                }
                state.change_status(&[id], HumanStatus::Started, false)
            }
            (status, None) => state.change_status(&[id], status, false),
        };
        let changed = changed.map_err(why_not)?;
        let opens = BlockKind::for_status(set.status).filter(|kind| record != Some(*kind));
        if let (Some(known_as), Some(_)) = (set.record, opens) {
            let named = state.identify_new_record(id, known_as);
            if !named.map_err(why_not)? {
                return Err(id_taken());
            }
        }
        Ok((Target::Task(id), changed))
    }

    fn block(&self, state: &DomainState, id: Uuid, words: &Words) -> Result<BlockDraft, RpcError> {
        if words.done.is_some() || words.checks.is_some() || words.next.is_some() {
            return Err(refused("invalid-params", "that is what a review says"));
        }
        let on = self.on(state, id, words, BlockKind::Blocked)?;
        let options = words.options.as_deref().unwrap_or_default();
        let draft =
            BlockDraft::from_input(words.why.as_deref(), words.needs.as_deref(), options, on);
        Ok(BlockDraft {
            artifacts: self.drafts(&words.artifacts)?,
            ..draft.map_err(too_long)?
        })
    }

    fn review(
        &self,
        state: &DomainState,
        id: Uuid,
        words: &Words,
    ) -> Result<ReviewDraft, RpcError> {
        if words.why.is_some() || words.needs.is_some() || words.options.is_some() {
            return Err(refused("invalid-params", "that is what a block says"));
        }
        let on = self.on(state, id, words, BlockKind::Review)?;
        let checks = words.checks.as_deref().unwrap_or_default();
        let draft =
            ReviewDraft::from_input(words.done.as_deref(), checks, words.next.as_deref(), on);
        Ok(ReviewDraft {
            artifacts: self.drafts(&words.artifacts)?,
            ..draft.map_err(too_long)?
        })
    }

    fn on(
        &self,
        state: &DomainState,
        id: Uuid,
        words: &Words,
        kind: BlockKind,
    ) -> Result<BlockOn, RpcError> {
        let on = words.on.as_deref();
        let on = on.map(|word| self.waits_on(state, id, word, kind));
        Ok(on.transpose()?.unwrap_or_default())
    }

    fn drafts(&self, targets: &[String]) -> Result<Vec<ArtifactDraft>, RpcError> {
        let drafts = targets.iter().map(|target| self.draft(target, None));
        drafts.collect()
    }

    /// A path is one of the device's own disk, which is Home's word: nothing on Home's is opened
    /// by it.
    fn draft(&self, target: &str, label: Option<&str>) -> Result<ArtifactDraft, RpcError> {
        ArtifactDraft::on(Some(&self.viewer.machine), target, label)
            .map_err(|error| why_not(DomainError::Artifact(error)))
    }

    fn artifact(
        &self,
        state: &mut DomainState,
        id: Uuid,
        change: &ArtifactChange,
    ) -> Result<bool, RpcError> {
        match change {
            ArtifactChange::Add { target, label } => {
                let draft = self.draft(target, label.as_deref())?;
                let added = state.add_artifact_draft(id, draft, 0, self.actor);
                added.map_err(why_not)
            }
            ArtifactChange::Remove { target, machine } => {
                let artifacts = &found(state, id)?.artifacts;
                let place = artifacts
                    .iter()
                    .position(|artifact| artifact.refers_to(target, machine.as_ref()));
                // Counted from 1. No artifact is at 0.
                let place = place.map_or(0, |place| place + 1);
                let removed = state.remove_artifact(id, place, self.actor);
                removed.map(|_| true).map_err(why_not)
            }
        }
    }

    fn checkout(&self, state: &mut DomainState, new: &NewCheckout) -> Made {
        let NewCheckout {
            path,
            project: said,
            origin,
            title,
            new: only_new,
        } = new;
        let here = &self.viewer.machine;
        let taken = |why: String| Err(refused("checkout-taken", why));
        let mut changed = know_machine(state, here, self.device)?;
        let origin = origin.as_deref().and_then(|text| {
            RepositoryOrigin::parse(text).or_else(|| RepositoryOrigin::of_url(text))
        });
        let known = state.project_at(here, path);
        let key = match (known, said) {
            // A person's word, also when it is that the path is another project's: that is refused.
            (_, Some(said)) => {
                let key = project(state, said)?;
                let added = state.add_checkout(&key, Some(here), path);
                changed |= added.map_err(why_not)?;
                key
            }
            (Some(known), None) if *only_new => {
                return taken(format!("{path} is {} already", state.project_name(&known)));
            }
            (Some(known), None) => known,
            (None, None) => {
                let key = match origin.as_ref().map(|it| state.projects_with_origin(it)) {
                    Some(clones) if *only_new && !clones.is_empty() => {
                        let name = state.project_name(clones[0]);
                        return taken(format!(
                            "{path} is a clone of {name} already; tsk project link says that it is one"
                        ));
                    }
                    Some(clones) if clones.len() == 1 => clones[0].to_string(),
                    Some(clones) if !clones.is_empty() => {
                        let names = clones.iter().map(|key| state.project_name(key));
                        let names: Vec<String> = names.collect();
                        let why = format!(
                            "more than one project is a clone of it: {}; say which",
                            names.join(", ")
                        );
                        return Err(refused("ambiguous-project", why));
                    }
                    _ => {
                        let title = title.as_deref().ok_or_else(|| {
                            refused("unknown-project", "the board has no project of that clone")
                        })?;
                        match *only_new {
                            true => state.add_neutral_project(title),
                            false => add_project_near(state, title),
                        }
                        .map_err(why_not)?
                    }
                };
                let added = state.add_checkout(&key, Some(here), path);
                changed |= added.map_err(why_not)?;
                key
            }
        };
        if let Some(origin) = origin {
            // What the clone says. It never replaces what the board has.
            let record = state.projects().get(&key);
            if record.is_none_or(|record| record.origin.is_none()) {
                let set = state.set_project_origin(&key, origin, false);
                changed |= set.map_err(why_not)?;
            }
        }
        Ok((Target::Project(key), changed))
    }
}

/// A new project called `title`, or `title-2` and so on while others have the name.
fn add_project_near(state: &mut DomainState, title: &str) -> Result<String, DomainError> {
    let mut number = 1;
    loop {
        let made = match number {
            1 => state.add_neutral_project(title),
            _ => state.add_neutral_project(&format!("{title}-{number}")),
        };
        match made {
            Err(DomainError::ProjectTitleTaken { .. }) => number += 1,
            made => return made,
        }
    }
}

pub(super) fn find(state: &DomainState, seen: &Seen, named: TaskRef) -> Result<Uuid, RpcError> {
    let task = match named {
        TaskRef::Number(number) => state.task_by_number(number),
        TaskRef::Id(id) => state.get(id),
    };
    task.filter(|task| seen.has(task))
        .map(|task| task.id)
        .ok_or_else(|| refused("unknown-task", format!("{named} is not on the board")))
}

fn found(state: &DomainState, id: Uuid) -> Result<&Task, RpcError> {
    let task = state.get(id);
    task.ok_or_else(|| why_not(DomainError::UnknownId(id)))
}

fn steps(state: &mut DomainState, id: Uuid, change: &StepChange) -> Result<bool, RpcError> {
    let before = found(state, id)?.steps.clone();
    let text = match change {
        StepChange::Add { text, .. } | StepChange::Rename { text, .. } => Some(step(text)?),
        _ => None,
    };
    let text = text.unwrap_or_default();
    if let StepChange::Add { id: Some(new), .. } = change {
        if before.iter().any(|step| step.id == *new) {
            return Err(id_taken());
        }
    }
    let mut added = None;
    let done = state.with_steps_undo(id, |state| match change {
        StepChange::Check { steps, done } => {
            for step in steps {
                let there = before.iter().find(|known| known.id == *step);
                let known = there.ok_or(DomainError::UnknownStep(*step))?;
                let now = state.get(id).and_then(|task| {
                    let step = task.steps.iter().find(|step| step.id == known.id);
                    step.map(|step| step.done)
                });
                if now != Some(*done) {
                    state.toggle_step(id, *step)?;
                }
            }
            Ok(())
        }
        StepChange::Toggle { step } => state.toggle_step(id, *step),
        StepChange::Add { at, .. } => {
            added = Some(state.insert_step(id, &text, at.unwrap_or(usize::MAX))?);
            Ok(())
        }
        StepChange::Rename { step, .. } => {
            let same = |known: &&crate::domain::Step| known.id == *step && known.text == text;
            match before.iter().find(same) {
                Some(_) => Ok(()),
                None => state.rename_step(id, *step, &text),
            }
        }
        StepChange::Move { step, to } => state.move_step(id, *step, *to).map(drop),
        StepChange::Remove { step } => state.remove_step(id, *step),
    });
    done.map_err(why_not)?;
    if let (StepChange::Add { id: Some(new), .. }, Some(step)) = (change, added) {
        identify_step(state, id, step, *new)?;
    }
    Ok(found(state, id)?.steps != before)
}

fn identify_step(
    state: &mut DomainState,
    task: Uuid,
    step: Uuid,
    known_as: Uuid,
) -> Result<(), RpcError> {
    let named = state.identify_new_step(task, step, known_as);
    match named.map_err(why_not)? {
        true => Ok(()),
        false => Err(id_taken()),
    }
}

/// An id is made once. One that is here came with a request whose answer was lost, as a rule.
pub(super) fn id_taken() -> RpcError {
    refused("id-taken", "that is on the board already")
}

fn block_patch(words: &Words, draft: BlockDraft) -> BlockPatch {
    BlockPatch {
        why: words.why.is_some().then_some(draft.why),
        needs: words.needs.is_some().then_some(draft.needs),
        options: words.options.is_some().then_some(draft.options),
        on: words.on.is_some().then_some(draft.on),
        artifacts: draft.artifacts,
    }
}

fn review_patch(words: &Words, draft: ReviewDraft) -> ReviewPatch {
    ReviewPatch {
        done: words.done.is_some().then_some(draft.done),
        checks: words.checks.is_some().then_some(draft.checks),
        next: words.next.is_some().then_some(draft.next),
        on: words.on.is_some().then_some(draft.on),
        artifacts: draft.artifacts,
    }
}

/// The key of the project `named`, as the board has it. Never a path that the board does not
/// know: that would be one of Home's disk, picked from another machine.
fn project(state: &DomainState, named: &str) -> Result<String, RpcError> {
    let of_task = |task: &Task| {
        matches!(&task.scope, TaskScope::Project { path } if path == named) && !task.soft_deleted
    };
    if state.projects().contains_key(named) || state.tasks().iter().any(|task| of_task(task)) {
        return Ok(named.to_string());
    }
    Err(refused(
        "unknown-project",
        "there is no such project on the board",
    ))
}

/// Where a task goes that is said to be in `key`.
fn scope(state: &DomainState, key: Option<&str>) -> Result<TaskScope, RpcError> {
    let Some(key) = key else {
        return Ok(TaskScope::Global);
    };
    let path = project(state, key)?;
    if state.is_project_archived(&path) {
        let why = format!("{} is archived", state.project_name(&path));
        return Err(refused("project-archived", why));
    }
    Ok(TaskScope::Project { path })
}

fn machine(state: &DomainState, word: &str) -> Result<EnvId, RpcError> {
    state.find_environment(word).map_err(|error| {
        let why = match error {
            EnvironmentWordError::Unknown => format!("the board knows no machine {word}"),
            EnvironmentWordError::Ambiguous => format!("more than one machine is called {word}"),
        };
        refused("unknown-environment", why)
    })
}

fn checked_title(title: &str) -> Result<&str, RpcError> {
    if has_c0_control(title) {
        let why = "a title holds no control characters";
        return Err(refused("invalid-title", why));
    }
    match title.trim() {
        "" => Err(why_not(DomainError::EmptyTitle)),
        title => Ok(title),
    }
}

fn step(text: &str) -> Result<String, RpcError> {
    step_text(text).map_err(|code| {
        refused(
            code,
            "a step is one line of text without control characters",
        )
    })
}

fn thread_name(name: &str, what: &str) -> Result<String, RpcError> {
    normalize_thread(name).map_err(|error| {
        let why = thread_refusal_message(error).replacen("thread", what, 1);
        refused("invalid-name", why)
    })
}

/// Whether the branch is there is not asked: a request from elsewhere runs no git here.
fn branch(name: &str) -> Result<String, RpcError> {
    match is_valid_branch_ref(name) {
        true => Ok(name.to_string()),
        false => Err(refused("unknown-base", "that is no branch name")),
    }
}

fn day(text: &str) -> Result<String, RpcError> {
    parse_due(text).map_err(|error| refused("invalid-due", error.to_string()))
}

fn too_long(field: BlockField) -> RpcError {
    why_not(DomainError::TextTooLong(field))
}

/// The refusal of the domain, with the code the commands on Home give it.
fn why_not(error: DomainError) -> RpcError {
    let code = match &error {
        DomainError::EmptyTitle => "empty-title",
        DomainError::UnknownId(_) | DomainError::NoticeTask(_) => "unknown-task",
        DomainError::SoftDeleted(_) => "soft-deleted-task",
        DomainError::StaleUndo(_) | DomainError::StaleProjectUndo(_) => "stale-undo",
        DomainError::EmptyStepText => "empty-step-text",
        DomainError::UnknownStep(_) => "unknown-step",
        DomainError::UnknownProject(_) | DomainError::UnmappedProject(_) => "unknown-project",
        DomainError::TextTooLong(_) => "text-too-long",
        DomainError::NotBlocked(_) | DomainError::AlreadyBlocked(_) => "not-blocked",
        DomainError::UnknownReply(_) => "unknown-reply",
        DomainError::EmptyReply => "empty-reply",
        DomainError::NotInReview(_) => "not-in-review",
        DomainError::UnknownCheck(_) => "unknown-check",
        DomainError::AfterSelf(_)
        | DomainError::AfterUnknown(_)
        | DomainError::AfterDone(_)
        | DomainError::AfterIdUnknown(_)
        | DomainError::AfterIdDone(_) => "invalid-after",
        DomainError::AfterLoop { .. } | DomainError::AfterIdLoop { .. } => "after-loop",
        DomainError::ProjectTitleTaken { .. } => "title-taken",
        DomainError::ProjectTitleInvalid(_) => "invalid-title",
        DomainError::InvalidDue(_) => "invalid-due",
        DomainError::Artifact(error) => error.code(),
        DomainError::UnknownEnvironment(_) => "unknown-environment",
        DomainError::InvalidEnvironmentName(_) => "invalid-name",
        DomainError::ActiveDispatch(_) => "active-dispatch",
        DomainError::InvalidCheckout => "invalid-path",
        DomainError::CheckoutTaken { .. } => "checkout-taken",
    };
    refused(code, error.to_string())
}

/// Have the board know the machine of a device by its name, or by the start of its id when another
/// machine has that name already: a name that means two is of no use for either.
pub(super) fn know_machine(
    state: &mut DomainState,
    machine: &EnvId,
    name: &str,
) -> Result<bool, RpcError> {
    let other = state
        .environment_named(name)
        .is_some_and(|id| id != machine);
    let own: String = machine.as_str().chars().take("device-".len() + 8).collect();
    let name = if other { own.as_str() } else { name };
    state.register_environment(machine, name).map_err(why_not)
}
