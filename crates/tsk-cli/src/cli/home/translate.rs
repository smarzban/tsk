//! What was changed on a copy of the board, as the typed changes that Home takes.
//!
//! Every field of a task is named here. One that differs in a way nothing here can say refuses the
//! whole change: it would seem saved, and be lost.

use std::collections::BTreeMap;

use uuid::Uuid;

use crate::cli::serve::rpc::change::{
    Approve, ArtifactChange, Change, ChangeArtifact, ChangeSteps, Changes, EditReply, EditTask,
    HideAssignee, NewReply, NewTask, OldReply, OneTask, ProjectArchive, ProjectTitle, SetArchived,
    SetChecks, SetStatus, StepChange, TaskRef, Words,
};
use crate::domain::{
    is_http_url, normalize_project_title, Artifact, Block, BlockKind, BlockOn, Check, CheckState,
    DomainState, EnvId, HumanStatus, Made, ProjectChange, Reply, Step, Task, TaskScope, OWNER,
};

/// Why a change cannot be sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Untranslated {
    /// The task it was made on is another one by now, or gone.
    Overtaken,
    /// Home has no word for it.
    Unsayable(String),
}

fn unsayable<T>(what: impl Into<String>) -> Result<T, Untranslated> {
    Err(Untranslated::Unsayable(what.into()))
}

/// The changes that make `board`, as Home has it, what `made` says of it. `actor` made them, on
/// the machine `here`.
pub(crate) fn translate(
    board: &DomainState,
    made: &Made,
    actor: &str,
    here: &EnvId,
) -> Result<Changes, Untranslated> {
    let mut expect = BTreeMap::new();
    let mut changes = Vec::new();
    // First, as a changed one may have to wait for them.
    for task in &made.new {
        if board.get(task.id).is_some() {
            return Err(Untranslated::Overtaken);
        }
        let (new, as_added) = add(task)?;
        changes.push(Change::Add(new));
        let mut more = Differences::new(task.id, here);
        // It waits for nobody whom its maker did not see it wait for.
        more.differences(&as_added, task, !task.after.is_empty())?;
        changes.append(&mut more.changes);
    }
    for task in &made.changed {
        let before = board.get(task.id).ok_or(Untranslated::Overtaken)?;
        if Some(before.revision) != task.merge_base_revision {
            return Err(Untranslated::Overtaken);
        }
        expect.insert(task.id, before.revision);
        let mut more = Differences::new(task.id, here);
        let waits = board.waiting_text(before).is_some();
        more.differences(before, task, waits)?;
        changes.append(&mut more.changes);
    }
    for (key, change) in &made.projects {
        let ProjectChange {
            archived,
            title,
            title_was,
            title_change: _,
        } = change;
        let title = title.as_deref().map(normalize_project_title);
        // One that is there needs no saying, and must not be said: it may be changed by then.
        if let Some(title) = title.filter(|title| board.project_title(key) != title.as_deref()) {
            changes.push(Change::ProjectTitle(ProjectTitle {
                project: key.clone(),
                was: title_was.clone(),
                title,
                board_version: None,
            }));
        }
        if let Some(archived) = *archived {
            changes.push(Change::ProjectArchive(ProjectArchive {
                project: key.clone(),
                archived,
            }));
        }
    }
    // Assigning a name shows it again, there as here.
    let hidden = made.hidden.iter().filter(|(_, hidden)| **hidden);
    changes
        .extend(hidden.map(|(name, _)| Change::HideAssignee(HideAssignee { name: name.clone() })));
    Ok(Changes {
        agent: super::session::agent(actor),
        expect,
        changes,
    })
}

/// Whether `board` has all that was `made`, although not as a change of what it was made on. Only
/// for what was sent before and never answered: it may be there by then, in Home's words for when it
/// was, and for who made it, which is `signs` for this device. The same words of anyone else are
/// theirs, also of another device that Home signs the same.
pub(crate) fn is_there(board: &DomainState, made: &Made, here: &EnvId, signs: &str) -> bool {
    let mut made = made.clone();
    made.changed.append(&mut made.new);
    for task in &mut made.changed {
        let Some(there) = board.get(task.id) else {
            return false;
        };
        task.merge_base_revision = Some(there.revision);
        let closed = task.past_blocks.iter_mut().zip(&there.past_blocks);
        let open = task.block.as_mut().into_iter().zip(&there.block);
        for (record, there) in closed.chain(open) {
            as_home_signed(record, there, signs);
        }
    }
    !made.changed.is_empty()
        && translate(board, &made, OWNER, here).is_ok_and(|left| left.changes.is_empty())
}

/// Have `record` say of what was done to it here, by whom and when it was, what the record `there`
/// in its place does. That is only what `signs` did there, and of what is said only what has the id
/// it was given here. Anything of someone else stays different.
fn as_home_signed(record: &mut Block, there: &Block, signs: &str) {
    let same = |id: Option<Uuid>, there: Option<Uuid>| id.is_some() && id == there;
    if there.by == signs && same(record.id, there.id) {
        record.by.clone_from(&there.by);
        record.at = there.at;
        record.edited_at = there.edited_at;
    }
    if there.closed_by.as_deref() == Some(signs) {
        record.closed_by.clone_from(&there.closed_by);
        record.closed_at = there.closed_at;
        record.resolution.clone_from(&there.resolution);
    }
    let replies = record.replies.iter_mut().zip(&there.replies);
    for (reply, there) in
        replies.filter(|(reply, there)| there.by == signs && same(reply.id, there.id))
    {
        reply.by.clone_from(&there.by);
        reply.at = there.at;
        reply.edited = there.edited;
    }
}

/// How to add `task`, and what Home has once it did.
fn add(task: &Task) -> Result<(NewTask, Task), Untranslated> {
    if task.notice.is_some() {
        return unsayable("a notice");
    }
    let ready = !matches!(task.status, HumanStatus::Open);
    let new = NewTask {
        id: Some(task.id),
        number: task.number,
        title: task.title.clone(),
        notes: task.notes.clone(),
        project: project_key(&task.scope),
        thread: task.thread.clone(),
        assignee: task.assignee.clone(),
        base: task.base.clone(),
        machine: task.env.as_ref().map(EnvId::to_string),
        checkout: task.checkout,
        due: task.due.clone(),
        after: task.after.clone(),
        after_ids: task.after_ids.clone(),
        steps: task.steps.iter().map(|step| step.text.clone()).collect(),
        step_ids: task.steps.iter().map(|step| step.id).collect(),
        ready,
        once: false,
    };
    let mut there = task.clone();
    there.status = match ready {
        true => HumanStatus::Ready,
        false => HumanStatus::Open,
    };
    there.block = None;
    there.past_blocks.clear();
    there.artifacts.clear();
    there.dispatch = None;
    there.archived = false;
    there.soft_deleted = false;
    for step in &mut there.steps {
        step.done = false;
    }
    Ok((new, there))
}

fn project_key(scope: &TaskScope) -> Option<String> {
    match scope {
        TaskScope::Project { path } => Some(path.clone()),
        TaskScope::Global => None,
    }
}

/// The changes to one task, in the order they have to be made.
struct Differences<'a> {
    task: TaskRef,
    here: &'a EnvId,
    changes: Vec<Change>,
}

impl<'a> Differences<'a> {
    fn new(id: Uuid, here: &'a EnvId) -> Self {
        Self {
            task: TaskRef::Id(id),
            here,
            changes: Vec::new(),
        }
    }

    /// What makes `before` into `after`. `waits` says that `before` was seen to wait for others:
    /// whoever started it knew.
    fn differences(
        &mut self,
        before: &Task,
        after: &Task,
        waits: bool,
    ) -> Result<(), Untranslated> {
        let Task {
            id: _,
            number: _,
            // Whoever has the task makes it of the id.
            handle: _,
            notice,
            // Home makes these for itself.
            revision: _,
            merge_base_revision: _,
            history: _,
            created_at: _,
            updated_at: _,
            title,
            notes,
            thread,
            assignee,
            assignee_kind,
            base,
            env,
            checkout,
            due,
            dispatch,
            after: runs_after,
            after_ids,
            status,
            block,
            past_blocks,
            scope,
            // How it was made says nothing about it now.
            provenance: _,
            steps,
            artifacts,
            soft_deleted,
            archived,
            // Home counts for itself.
            execution_generation: _,
            // Only a save at Home pauses.
            paused_after: _,
            approval,
        } = after;
        if *dispatch != before.dispatch {
            return unsayable("a dispatch");
        }
        if *notice != before.notice {
            return unsayable("a notice");
        }
        if assignee_kind != &before.assignee_kind && *assignee == before.assignee {
            return unsayable("who an assignee is");
        }
        if *approval != before.approval {
            self.changes.push(Change::Approve(Approve {
                task: self.task,
                approval: approval.clone(),
            }));
        }
        let waits_for_others = (runs_after, after_ids) != (&before.after, &before.after_ids);
        let record = self.record(before, after)?;
        self.changes.extend(record.answers);
        let edit = EditTask {
            task: self.task,
            title: (*title != before.title).then(|| title.clone()),
            notes: (*notes != before.notes).then(|| notes.clone()),
            append_notes: None,
            project: (*scope != before.scope).then(|| project_key(scope)),
            thread: (*thread != before.thread).then(|| thread.clone()),
            assignee: (*assignee != before.assignee).then(|| assignee.clone()),
            base: (*base != before.base).then(|| base.clone()),
            machine: (*env != before.env).then(|| env.as_ref().map(EnvId::to_string)),
            checkout: (*checkout != before.checkout).then_some(*checkout),
            due: (*due != before.due).then(|| due.clone()),
            after: waits_for_others.then(|| runs_after.clone()),
            after_ids: waits_for_others.then(|| after_ids.clone()),
            on: record.on,
        };
        if !is_empty(&edit) {
            self.changes.push(Change::Edit(edit));
        }
        self.steps(&before.steps, steps)?;
        let handed_over = record.words.is_some();
        let with_words = self.artifacts(&before.artifacts, artifacts, handed_over)?;
        let words = match (record.words, with_words) {
            (None, with) if with.is_empty() => None,
            (words, artifacts) => Some(Words {
                artifacts,
                ..words.unwrap_or_default()
            }),
        };
        if words.is_some() || *status != before.status {
            let words = words.filter(|words| *words != Words::default());
            self.changes.push(Change::Status(SetStatus {
                task: self.task,
                status: *status,
                force: *status == HumanStatus::Started && waits,
                record: record.opened,
                words,
                again: false,
                clean: false,
                merge: false,
            }));
        }
        self.changes.extend(record.after);
        // Told by what became of the open record. An earlier one is never written again.
        let kept = past_blocks.get(..before.past_blocks.len());
        let closed = usize::from(before.block.is_some() && !same_record(before, block.as_ref()));
        if kept != Some(&before.past_blocks[..])
            || past_blocks.len() != before.past_blocks.len() + closed
        {
            return unsayable("a record that is closed");
        }
        if *archived != before.archived {
            self.changes.push(Change::Archive(SetArchived {
                task: self.task,
                archived: *archived,
            }));
        }
        match (before.soft_deleted, *soft_deleted) {
            (false, true) => self
                .changes
                .push(Change::Delete(OneTask { task: self.task })),
            (true, false) => return unsayable("a deleted task that is back"),
            _ => {}
        }
        Ok(())
    }

    /// What became of the open block or review, and what a new one says.
    fn record(&self, before: &Task, after: &Task) -> Result<Record, Untranslated> {
        let mut made = Record::default();
        let mut now = after.block.as_ref();
        if let Some(was) = &before.block {
            let stays = same_record(before, now);
            let is = match stays {
                true => now,
                false => after.past_blocks.get(before.past_blocks.len()),
            };
            let Some(is) = is.filter(|is| is.key() == was.key()) else {
                return unsayable("a record that is gone");
            };
            let edited = self.same_record(was, is, &mut made)?;
            if !stays && (edited.is_some() || made.on.is_some()) {
                return unsayable("new words on a record that is closed");
            }
            made.words = edited;
            if stays {
                now = None;
            }
        }
        if let Some(new) = now {
            if BlockKind::for_status(after.status) != Some(new.kind) {
                return unsayable("a record that is not what the task waits for");
            }
            made.words = Some(words_of(new));
            made.opened = new.id;
            for reply in &new.replies {
                made.after.push(self.reply(reply)?);
            }
            let states = new.checks.iter().map(|check| check.state);
            let ticked = states.map(|state| (CheckState::Open, state));
            made.after.extend(self.checks(ticked));
        }
        Ok(made)
    }

    /// What is different about one record, but for its words: these come back when they are.
    fn same_record(
        &self,
        was: &Block,
        is: &Block,
        made: &mut Record,
    ) -> Result<Option<Words>, Untranslated> {
        let Block {
            id,
            kind,
            why,
            needs,
            options,
            done,
            checks,
            next,
            round,
            on,
            // Which one it is.
            by: _,
            at: _,
            // Home says when, and who closed it how.
            edited_at: _,
            closed_at: _,
            closed_by: _,
            resolution: _,
            replies,
        } = is;
        if (*id, *kind, *round) != (was.id, was.kind, was.round) {
            return unsayable("another kind of record");
        }
        let texts = |checks: &[Check]| -> Vec<String> {
            let texts = checks.iter().map(|check| check.text.clone());
            texts.collect()
        };
        let given = |is: &Option<String>, was: &Option<String>| {
            (is != was).then(|| is.clone().unwrap_or_default())
        };
        let same_checks = texts(checks) == texts(&was.checks);
        let words = Words {
            why: given(why, &was.why),
            needs: given(needs, &was.needs),
            options: (*options != was.options).then(|| options.clone()),
            done: given(done, &was.done),
            checks: (!same_checks).then(|| texts(checks)),
            next: given(next, &was.next),
            on: None,
            artifacts: Vec::new(),
        };
        if same_checks {
            let states = was.checks.iter().zip(checks);
            made.answers
                .extend(self.checks(states.map(|(was, is)| (was.state, is.state))));
        } else if checks.iter().any(|check| check.state != CheckState::Open) {
            // New texts start over at Home.
            let ticked = checks.iter().map(|check| (CheckState::Open, check.state));
            made.after.extend(self.checks(ticked));
        }
        made.on = (*on != was.on).then(|| word(on));
        self.replies(&was.replies, replies, &mut made.answers)?;
        Ok((words != Words::default()).then_some(words))
    }

    fn checks(&self, states: impl Iterator<Item = (CheckState, CheckState)>) -> Option<Change> {
        let changed = states.enumerate().filter(|(_, (was, is))| was != is);
        let set: Vec<_> = changed.map(|(at, (_, is))| (at + 1, is)).collect();
        (!set.is_empty()).then_some(Change::Checks(SetChecks {
            task: self.task,
            set,
        }))
    }

    fn replies(
        &self,
        was: &[Reply],
        is: &[Reply],
        made: &mut Vec<Change>,
    ) -> Result<(), Untranslated> {
        if is.len() < was.len() {
            return unsayable("a reply that is gone");
        }
        for (at, (was, is)) in was.iter().zip(is).enumerate() {
            let Reply {
                id,
                by,
                at: when,
                text,
                edited: _,
                deleted,
                // Only where agents run can one be sent.
                sent,
            } = is;
            if (id, by, when, sent) != (&was.id, &was.by, &was.at, &was.sent)
                || (was.deleted && !deleted)
            {
                return unsayable("a reply that is another one");
            }
            if *deleted && !was.deleted {
                made.push(Change::DeleteReply(OldReply {
                    task: self.task,
                    reply: at,
                }));
            } else if *text != was.text {
                made.push(Change::EditReply(EditReply {
                    task: self.task,
                    reply: at,
                    text: text.clone(),
                }));
            }
        }
        for reply in &is[was.len()..] {
            made.push(self.reply(reply)?);
        }
        Ok(())
    }

    fn reply(&self, reply: &Reply) -> Result<Change, Untranslated> {
        if reply.sent || reply.deleted {
            return unsayable("a reply that was sent");
        }
        Ok(Change::Reply(NewReply {
            task: self.task,
            id: reply.id,
            text: reply.text.clone(),
            send: false,
        }))
    }

    fn steps(&mut self, was: &[Step], is: &[Step]) -> Result<(), Untranslated> {
        let mut now: Vec<Step> = was.to_vec();
        let mut made = Vec::new();
        for gone in was.iter().filter(|step| position(is, step.id).is_none()) {
            made.push(StepChange::Remove { step: gone.id });
        }
        now.retain(|step| position(is, step.id).is_some());
        for step in is {
            let known = now.iter_mut().find(|known| known.id == step.id);
            if let Some(known) = known.filter(|known| known.text != step.text) {
                known.text.clone_from(&step.text);
                made.push(StepChange::Rename {
                    step: step.id,
                    text: step.text.clone(),
                });
            }
        }
        if let Some((step, to)) = one_move(&now, is) {
            let moved = now.remove(position(&now, step).expect("it is there"));
            now.insert(to, moved);
            made.push(StepChange::Move { step, to });
        }
        for (at, step) in is.iter().enumerate() {
            match position(&now, step.id) {
                Some(there) if there == at => {}
                Some(there) => {
                    let moved = now.remove(there);
                    now.insert(at, moved);
                    made.push(StepChange::Move {
                        step: step.id,
                        to: at,
                    });
                }
                None => {
                    now.insert(
                        at,
                        Step {
                            done: false,
                            ..step.clone()
                        },
                    );
                    made.push(StepChange::Add {
                        text: step.text.clone(),
                        at: Some(at),
                        id: Some(step.id),
                    });
                }
            }
        }
        for done in [true, false] {
            let ticked = now.iter().zip(is).filter(|(was, is)| was.done != is.done);
            let ticked = ticked.filter(|(_, is)| is.done == done);
            let steps: Vec<Uuid> = ticked.map(|(_, is)| is.id).collect();
            if !steps.is_empty() {
                made.push(StepChange::Check { steps, done });
            }
        }
        if now.len() != is.len() {
            return unsayable("two steps that are one");
        }
        let task = self.task;
        let steps = made.into_iter();
        self.changes
            .extend(steps.map(|step| Change::Steps(ChangeSteps { task, step })));
        Ok(())
    }

    /// Attach and take away. What came with a hand-back goes with its words, so that it is noted
    /// as part of it: those are given back.
    fn artifacts(
        &mut self,
        was: &[Artifact],
        is: &[Artifact],
        handed_over: bool,
    ) -> Result<Vec<String>, Untranslated> {
        let mut with_words = Vec::new();
        let same = |a: &Artifact, b: &Artifact| (&a.target, &a.env) == (&b.target, &b.env);
        for gone in was
            .iter()
            .filter(|old| !is.iter().any(|new| same(old, new)))
        {
            self.artifact(ArtifactChange::Remove {
                target: gone.target.clone(),
                machine: gone.env.clone(),
            });
        }
        for artifact in is {
            let Artifact {
                target,
                label,
                env,
                round,
                // Home says who and when.
                by: _,
                at: _,
            } = artifact;
            let known = was.iter().find(|old| same(old, artifact));
            if known.is_some_and(|known| known.label == *label && known.round == *round) {
                continue;
            }
            let elsewhere = match env {
                Some(env) => env != self.here,
                // A path with no machine is one of Home's.
                None => !is_http_url(target),
            };
            if elsewhere {
                return unsayable("a file of another machine");
            }
            if label.is_none() && (handed_over || *round > 0) {
                with_words.push(target.clone());
            } else {
                self.artifact(ArtifactChange::Add {
                    target: target.clone(),
                    label: label.clone(),
                });
            }
        }
        Ok(with_words)
    }

    fn artifact(&mut self, artifact: ArtifactChange) {
        self.changes.push(Change::Artifact(ChangeArtifact {
            task: self.task,
            artifact,
        }));
    }
}

/// What became of the records of a task.
#[derive(Default)]
struct Record {
    /// On the record that was open, while it still is.
    answers: Vec<Change>,
    /// Who it waits on now.
    on: Option<String>,
    /// What the open one says that is new.
    words: Option<Words>,
    /// The id of the open one, when it is new.
    opened: Option<Uuid>,
    /// On the record that the new status opens.
    after: Vec<Change>,
}

fn same_record(before: &Task, now: Option<&Block>) -> bool {
    let key = |record: Option<&Block>| record.map(Block::key);
    before.block.is_some() && key(before.block.as_ref()) == key(now)
}

fn words_of(record: &Block) -> Words {
    let some = |list: Vec<String>| (!list.is_empty()).then_some(list);
    let checks = record.checks.iter().map(|check| check.text.clone());
    Words {
        why: record.why.clone(),
        needs: record.needs.clone(),
        options: some(record.options.clone()),
        done: record.done.clone(),
        checks: some(checks.collect()),
        next: record.next.clone(),
        on: (!record.on.is_you()).then(|| word(&record.on)),
        artifacts: Vec::new(),
    }
}

/// Who a record waits on, as a person types it.
fn word(on: &BlockOn) -> String {
    match on {
        BlockOn::You => OWNER.to_string(),
        BlockOn::Task(number) => format!("T{number}"),
        BlockOn::Agent(name) => name.clone(),
        BlockOn::Other(text) => text.clone(),
    }
}

fn is_empty(edit: &EditTask) -> bool {
    let nothing = EditTask {
        task: edit.task,
        title: None,
        notes: None,
        append_notes: None,
        project: None,
        thread: None,
        assignee: None,
        base: None,
        machine: None,
        checkout: None,
        due: None,
        after: None,
        after_ids: None,
        on: None,
    };
    *edit == nothing
}

fn position(steps: &[Step], id: Uuid) -> Option<usize> {
    steps.iter().position(|step| step.id == id)
}

/// The one step that is in another place, and which, when moving it alone puts all of them right.
fn one_move(was: &[Step], is: &[Step]) -> Option<(Uuid, usize)> {
    let ids = |steps: &[Step]| -> Vec<Uuid> { steps.iter().map(|step| step.id).collect() };
    let (was, is) = (ids(was), ids(is));
    if was.len() != is.len() {
        return None;
    }
    let first = was.iter().zip(&is).position(|(a, b)| a != b)?;
    let last = was.iter().zip(&is).rposition(|(a, b)| a != b)?;
    [(first, last), (last, first)]
        .into_iter()
        .find_map(|(from, to)| {
            let mut moved = was.clone();
            let step = moved.remove(from);
            moved.insert(to, step);
            (moved == is).then_some((step, to))
        })
}
