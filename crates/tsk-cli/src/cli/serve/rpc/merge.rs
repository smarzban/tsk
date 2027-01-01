//! A change that a device made while Home was away, against what became of its tasks since: three
//! ways, field by field. What only one side changed is taken. What both changed is a [`Conflict`],
//! which a person settles: no clock decides, and nothing is written over.
//!
//! This says only whether a change still fits. Whether the device may make it is asked before, and
//! what comes of it is judged after, like for any other change.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use super::apply;
use super::change::{Change, Changes, EditTask, NewTask, SetStatus, StepChange, TaskRef};
use super::view::{Seen, TaskView, Viewer};
use crate::domain::{
    AssigneeKind, Block, BlockKind, BlockOn, CheckoutMode, DomainState, EnvId, HumanStatus, Reply,
    Step, Task, TaskScope,
};
use crate::transport::RpcError;

/// One part of a task that is taken from one side or the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Field {
    /// The task itself: it is on the board no more, or not for this device.
    Task,
    Title,
    Status,
    /// The open block or review, with its checks and replies.
    Block,
    Notes,
    Steps,
    After,
    Assignee,
    Base,
    Env,
    /// Where its agent works.
    Checkout,
    Project,
    Thread,
    Due,
    Archived,
}

impl Field {
    /// Every part of a task, but not the task itself.
    pub(crate) const ALL: [Self; 14] = [
        Self::Title,
        Self::Status,
        Self::Block,
        Self::Notes,
        Self::Steps,
        Self::After,
        Self::Assignee,
        Self::Base,
        Self::Env,
        Self::Checkout,
        Self::Project,
        Self::Thread,
        Self::Due,
        Self::Archived,
    ];
}

/// What decides where and with which agent a task is launched. Two sides that each changed one of
/// these would together launch what neither of them chose, so they are one thing.
const SETTINGS: [Field; 5] = [
    Field::Assignee,
    Field::Base,
    Field::Env,
    Field::Checkout,
    Field::Project,
];

/// What an agent that starts by itself would work by: all of it is one thing then.
const LAUNCH: [Field; 10] = [
    Field::Assignee,
    Field::Base,
    Field::Env,
    Field::Checkout,
    Field::Project,
    Field::Title,
    Field::Notes,
    Field::Steps,
    Field::After,
    Field::Status,
];

/// A task as a change found it, or as Home has it: the parts that a change can be made on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TaskBase {
    pub(crate) id: Uuid,
    pub(crate) title: String,
    pub(crate) notes: Option<String>,
    /// The key of its project, absent for the desk.
    pub(crate) project: Option<String>,
    pub(crate) thread: Option<String>,
    pub(crate) assignee: Option<String>,
    pub(crate) assignee_kind: AssigneeKind,
    pub(crate) base: Option<String>,
    pub(crate) machine: Option<EnvId>,
    /// Left out when it is not set, so a Home that does not know it yet takes the change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) checkout: Option<CheckoutMode>,
    pub(crate) due: Option<String>,
    pub(crate) after: Vec<u64>,
    pub(crate) after_ids: Vec<Uuid>,
    pub(crate) status: HumanStatus,
    pub(crate) block: Option<Block>,
    pub(crate) steps: Vec<Step>,
    pub(crate) archived: bool,
}

impl TaskBase {
    pub(crate) fn of(task: &TaskView) -> Self {
        Self {
            id: task.id,
            title: task.title.clone(),
            notes: task.notes.clone(),
            project: match &task.scope {
                TaskScope::Project { path } => Some(path.clone()),
                TaskScope::Global => None,
            },
            thread: task.thread.clone(),
            assignee: task.assignee.clone(),
            assignee_kind: task.assignee_kind,
            base: task.base.clone(),
            machine: task.machine.clone(),
            checkout: task.checkout,
            due: task.due.clone(),
            after: task.after.clone(),
            after_ids: task.after_ids.clone(),
            status: task.status,
            block: task.block.clone(),
            steps: task.steps.clone(),
            archived: task.archived,
        }
    }

    /// Take `field` as `other` has it.
    pub(crate) fn take(&mut self, field: Field, other: &Self) {
        match field {
            Field::Task => {}
            Field::Title => self.title.clone_from(&other.title),
            Field::Status => self.status = other.status,
            Field::Block => self.block.clone_from(&other.block),
            Field::Notes => self.notes.clone_from(&other.notes),
            Field::Steps => self.steps.clone_from(&other.steps),
            Field::After => {
                self.after.clone_from(&other.after);
                self.after_ids.clone_from(&other.after_ids);
            }
            Field::Assignee => {
                self.assignee.clone_from(&other.assignee);
                self.assignee_kind = other.assignee_kind;
            }
            Field::Base => self.base.clone_from(&other.base),
            Field::Env => self.machine.clone_from(&other.machine),
            Field::Checkout => self.checkout = other.checkout,
            Field::Project => self.project.clone_from(&other.project),
            Field::Thread => self.thread.clone_from(&other.thread),
            Field::Due => self.due.clone_from(&other.due),
            Field::Archived => self.archived = other.archived,
        }
    }

    /// Have `task` say what this does about `field`.
    pub(crate) fn put(&self, field: Field, task: &mut TaskView) {
        match field {
            Field::Task => {}
            Field::Title => task.title.clone_from(&self.title),
            Field::Status => task.status = self.status,
            Field::Block => task.block.clone_from(&self.block),
            Field::Notes => task.notes.clone_from(&self.notes),
            Field::Steps => task.steps.clone_from(&self.steps),
            Field::After => {
                task.after.clone_from(&self.after);
                task.after_ids.clone_from(&self.after_ids);
            }
            Field::Assignee => {
                task.assignee.clone_from(&self.assignee);
                task.assignee_kind = self.assignee_kind;
            }
            Field::Base => task.base.clone_from(&self.base),
            Field::Env => task.machine.clone_from(&self.machine),
            Field::Checkout => task.checkout = self.checkout,
            Field::Project => {
                task.scope = match &self.project {
                    Some(path) => TaskScope::Project { path: path.clone() },
                    None => TaskScope::Global,
                }
            }
            Field::Thread => task.thread.clone_from(&self.thread),
            Field::Due => task.due.clone_from(&self.due),
            Field::Archived => task.archived = self.archived,
        }
    }

    /// How many entries its lists have together.
    pub(crate) fn items(&self) -> usize {
        let record = self.block.as_ref().map_or(0, |record| {
            record.options.len() + record.checks.len() + record.replies.len()
        });
        self.after.len() + self.after_ids.len() + self.steps.len() + record
    }

    /// Whether `field` says the same in both. `ids` tells which task a number is, where that is
    /// known: the same prerequisite may have had no number yet.
    pub(crate) fn same(
        &self,
        field: Field,
        other: &Self,
        ids: impl Fn(u64) -> Option<Uuid>,
    ) -> bool {
        match field {
            Field::Task => self.id == other.id,
            Field::Title => self.title == other.title,
            Field::Status => self.status == other.status,
            Field::Block => match (&self.block, &other.block) {
                (Some(one), Some(two)) => same_record(one, two) && same_replies(one, two),
                (one, two) => one.is_none() && two.is_none(),
            },
            Field::Notes => self.notes == other.notes,
            Field::Steps => self.steps == other.steps,
            Field::After => {
                let named = |task: &Self| -> BTreeSet<Result<Uuid, u64>> {
                    let numbered = task.after.iter().map(|number| ids(*number).ok_or(*number));
                    numbered
                        .chain(task.after_ids.iter().copied().map(Ok))
                        .collect()
                };
                named(self) == named(other)
            }
            Field::Assignee => {
                (&self.assignee, self.assignee_kind) == (&other.assignee, other.assignee_kind)
            }
            Field::Base => self.base == other.base,
            Field::Env => self.machine == other.machine,
            Field::Checkout => self.checkout == other.checkout,
            Field::Project => self.project == other.project,
            Field::Thread => self.thread == other.thread,
            Field::Due => self.due == other.due,
            Field::Archived => self.archived == other.archived,
        }
    }

    /// What `field` says, as JSON.
    pub(crate) fn value(&self, field: Field) -> Value {
        match field {
            Field::Task => Value::Null,
            Field::Title => json!(self.title),
            Field::Status => json!(self.status),
            Field::Block => json!(self.block),
            Field::Notes => json!(self.notes),
            Field::Steps => json!(self.steps),
            Field::After => {
                let numbers = self.after.iter().map(|number| json!(number));
                let ids = self.after_ids.iter().map(|id| json!(id));
                numbers.chain(ids).collect()
            }
            Field::Assignee => json!(self.assignee),
            Field::Base => json!(self.base),
            Field::Env => json!(self.machine),
            Field::Checkout => json!(self.checkout),
            Field::Project => json!(self.project),
            Field::Thread => json!(self.thread),
            Field::Due => json!(self.due),
            Field::Archived => json!(self.archived),
        }
    }

    /// Whether its agent starts by itself once the tasks before it are done.
    fn is_armed(&self) -> bool {
        self.status == HumanStatus::Ready
            && !(self.after.is_empty() && self.after_ids.is_empty())
            && self.assignee.is_some()
            && self.assignee_kind.is_agent()
    }
}

/// Whether both are the same record and say the same. Who made it and when is Home's word for one
/// that was made on a device, which knows it by the id it gave it.
pub(crate) fn same_record(one: &Block, two: &Block) -> bool {
    is_record(one, two)
        && one.on == two.on
        && one.checks == two.checks
        && (&one.why, &one.needs, &one.options) == (&two.why, &two.needs, &two.options)
        && (&one.done, &one.next) == (&two.done, &two.next)
}

/// Whether both are the same record, whatever it says by now.
pub(crate) fn is_record(one: &Block, two: &Block) -> bool {
    let known = match (one.id, two.id) {
        (Some(one), Some(two)) => one == two,
        (None, None) => one.key() == two.key(),
        _ => false,
    };
    known && (one.kind, one.round) == (two.kind, two.round)
}

/// `changes`, made on the task `was`, so that they say the same of the task `now`: checks and replies
/// go by their place on the open record. `is_it` tells which changes are about the task. `None` when
/// they would be about something else there.
pub(crate) fn on_record_of(
    changes: &Changes,
    is_it: impl Fn(TaskRef) -> bool,
    was: &TaskBase,
    now: &TaskBase,
) -> Option<Changes> {
    let records = was.block.as_ref().zip(now.block.as_ref());
    let records = records.filter(|(was, now)| is_record(was, now));
    let mut moved = changes.clone();
    let mut has_new_checks = false;
    for change in &mut moved.changes {
        match change {
            Change::Status(set) if is_it(set.task) => {
                let kind = BlockKind::for_status(set.status);
                let open = was.block.as_ref().map(|record| record.kind);
                if open.is_none() || open != kind {
                    // What comes after it is said of the record that it opens.
                    break;
                }
                if let Some(words) = &set.words {
                    records?;
                    has_new_checks |= words.checks.is_some();
                }
            }
            Change::Checks(checks) if is_it(checks.task) => {
                let (was, now) = records?;
                let texts = |of: &Block| -> Vec<String> {
                    of.checks.iter().map(|check| check.text.clone()).collect()
                };
                if !has_new_checks && texts(was) != texts(now) {
                    return None;
                }
            }
            Change::EditReply(edit) if is_it(edit.task) => {
                edit.reply = place_of(edit.reply, records?)?;
            }
            Change::DeleteReply(old) if is_it(old.task) => {
                old.reply = place_of(old.reply, records?)?;
            }
            Change::Reply(reply) if is_it(reply.task) => {
                records?;
            }
            Change::Edit(edit) if is_it(edit.task) && edit.on.is_some() => {
                records?;
            }
            _ => {}
        }
    }
    Some(moved)
}

/// Where the reply is on the second record that is at `place` on the first.
fn place_of(place: usize, (was, now): (&Block, &Block)) -> Option<usize> {
    let Some(reply) = was.replies.get(place) else {
        // One that the same changes write first, below all that are there.
        return Some(now.replies.len() + (place - was.replies.len()));
    };
    let is_it = |it: &Reply| match reply.id {
        Some(id) => it.id == Some(id),
        // One of an older store. It is never moved.
        None => it.id.is_none() && (&it.by, it.at) == (&reply.by, reply.at),
    };
    match reply.id {
        Some(_) => now.replies.iter().position(is_it),
        None => now.replies.get(place).filter(|it| is_it(it)).map(|_| place),
    }
}

fn same_replies(one: &Block, two: &Block) -> bool {
    let told = |reply: &Reply| (reply.id, reply.text.clone(), reply.deleted);
    one.replies
        .iter()
        .map(told)
        .eq(two.replies.iter().map(told))
}

/// What both sides changed, and what Home has there. What the device made of it, it knows itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Conflict {
    /// One line for people.
    pub(crate) why: String,
    pub(crate) tasks: Vec<Conflicting>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Conflicting {
    pub(crate) id: Uuid,
    pub(crate) fields: Vec<Field>,
    /// Absent when the task is not on the board, as far as the device may know.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) home: Option<TaskBase>,
}

/// Why a change is not made.
pub(super) enum Stop {
    Conflict(Conflict),
    Refused(RpcError),
}

impl From<RpcError> for Stop {
    fn from(error: RpcError) -> Self {
        Self::Refused(error)
    }
}

/// The task that `change` is made on, when that is there already.
fn named(change: &Change) -> Option<TaskRef> {
    Some(match change {
        Change::Edit(edit) => edit.task,
        Change::Status(set) => set.task,
        Change::Steps(change) => change.task,
        Change::Checks(checks) => checks.task,
        Change::Artifact(change) => change.task,
        Change::Reply(reply) => reply.task,
        Change::Archive(set) => set.task,
        Change::Delete(one) => one.task,
        Change::EditReply(edit) => edit.task,
        Change::DeleteReply(old) => old.task,
        Change::Approve(approve) => approve.task,
        Change::Add(_)
        | Change::Checkout(_)
        | Change::ProjectTitle(_)
        | Change::ProjectArchive(_)
        | Change::HideAssignee(_)
        | Change::Undo(_) => return None,
    })
}

/// The parts that `edit` says something new about.
fn edited(edit: &EditTask) -> impl Iterator<Item = Field> {
    let EditTask {
        task: _,
        title,
        notes,
        append_notes,
        project,
        thread,
        assignee,
        base,
        machine,
        checkout,
        due,
        after,
        after_ids,
        on,
    } = edit;
    [
        (title.is_some(), Field::Title),
        (notes.is_some() || append_notes.is_some(), Field::Notes),
        (project.is_some(), Field::Project),
        (thread.is_some(), Field::Thread),
        (assignee.is_some(), Field::Assignee),
        (base.is_some(), Field::Base),
        (machine.is_some(), Field::Env),
        (checkout.is_some(), Field::Checkout),
        (due.is_some(), Field::Due),
        (after.is_some() || after_ids.is_some(), Field::After),
        (on.is_some(), Field::Block),
    ]
    .into_iter()
    .filter_map(|(is_said, field)| is_said.then_some(field))
}

/// The parts of the task that `change` is made on that it says something new about. Artifacts are
/// each a thing of their own, and stand beside those of anyone else.
fn touched(change: &Change) -> Vec<Field> {
    match change {
        Change::Edit(edit) => edited(edit).collect(),
        // A status opens and closes records.
        Change::Status(_) => vec![Field::Status, Field::Block],
        Change::Steps(_) => vec![Field::Steps],
        Change::Checks(_) | Change::Reply(_) | Change::EditReply(_) | Change::DeleteReply(_) => {
            vec![Field::Block]
        }
        Change::Archive(_) => vec![Field::Archived],
        _ => Vec::new(),
    }
}

/// What `changes` say something new about, for each task that is there already. `find` says which
/// one is named.
pub(crate) fn touches(
    changes: &Changes,
    find: impl Fn(TaskRef) -> Option<Uuid>,
) -> BTreeMap<Uuid, BTreeSet<Field>> {
    let new = added(changes);
    let mut touches: BTreeMap<Uuid, BTreeSet<Field>> = BTreeMap::new();
    for change in &changes.changes {
        let id = named(change).and_then(&find);
        if let Some(id) = id.filter(|id| !new.contains(id)) {
            touches.entry(id).or_default().extend(touched(change));
        }
    }
    touches
}

/// The ids of the tasks that `changes` add.
pub(crate) fn added(changes: &Changes) -> BTreeSet<Uuid> {
    let new = changes.changes.iter().filter_map(|change| match change {
        Change::Add(new) => new.id,
        _ => None,
    });
    new.collect()
}

/// The parts of `now` that `change` leaves as they are there: both sides did the same.
fn done_already(change: &Change, now: &TaskBase) -> BTreeSet<Field> {
    let same: Vec<Field> = match change {
        Change::Edit(edit) => {
            let key = |project: &Option<String>| *project == now.project;
            let env =
                |word: &Option<String>| word.as_deref() == now.machine.as_ref().map(EnvId::as_str);
            [
                (edit.title.as_ref() == Some(&now.title), Field::Title),
                (
                    edit.append_notes.is_none() && edit.notes.as_ref() == Some(&now.notes),
                    Field::Notes,
                ),
                (edit.project.as_ref().is_some_and(key), Field::Project),
                (edit.thread.as_ref() == Some(&now.thread), Field::Thread),
                (
                    edit.assignee.as_ref() == Some(&now.assignee),
                    Field::Assignee,
                ),
                (edit.base.as_ref() == Some(&now.base), Field::Base),
                (edit.machine.as_ref().is_some_and(env), Field::Env),
                (edit.checkout == Some(now.checkout), Field::Checkout),
                (edit.due.as_ref() == Some(&now.due), Field::Due),
            ]
            .into_iter()
            .filter_map(|(same, field)| same.then_some(field))
            .collect()
        }
        // One that says something is another record, whatever the status is.
        Change::Status(SetStatus {
            status,
            words: None,
            ..
        }) if *status == now.status => vec![Field::Status, Field::Block],
        Change::Steps(change) => match &change.step {
            StepChange::Check { steps, done } => {
                let is_so = |id: &Uuid| {
                    let mut there = now.steps.iter();
                    there.any(|step| step.id == *id && step.done == *done)
                };
                match steps.iter().all(is_so) {
                    true => vec![Field::Steps],
                    false => Vec::new(),
                }
            }
            _ => Vec::new(),
        },
        Change::Archive(set) if set.archived == now.archived => vec![Field::Archived],
        _ => Vec::new(),
    };
    same.into_iter().collect()
}

/// Whether the record that a reply was written on is still open and says the same. Replies of
/// others beside it are in nobody's way.
fn may_reply(base: &TaskBase, now: &TaskBase) -> bool {
    matches!((&base.block, &now.block), (Some(one), Some(two)) if same_record(one, two))
}

/// What goes by the board of Home, for [`merge`].
pub(super) struct Board<'a> {
    pub(super) state: &'a DomainState,
    pub(super) viewer: &'a Viewer,
    pub(super) seen: &'a Seen,
    /// The tasks among the new ones that are in the trash.
    pub(super) in_trash: &'a HashSet<Uuid>,
    /// Whether an assignee is an agent.
    pub(super) is_agent: &'a dyn Fn(&str) -> bool,
}

impl Board<'_> {
    fn as_shown(&self, task: &Task) -> TaskBase {
        TaskBase::of(&TaskView::of(task, self.viewer, self.state, self.seen))
    }

    fn shown(&self, id: Uuid) -> Option<TaskBase> {
        let task = self.state.get(id).filter(|task| self.seen.has(task));
        task.map(|task| self.as_shown(task))
    }

    /// What people call a task that this device may see.
    fn name(&self, id: Uuid) -> String {
        let task = self.state.get(id).filter(|task| self.seen.has(task));
        let name = task.and_then(|task| task.board_identifier());
        name.unwrap_or_else(|| "a task".into())
    }

    /// The conflict that `tasks` are in. `None` when none of them is.
    fn conflict(&self, tasks: Vec<Conflicting>) -> Option<Conflict> {
        let first = tasks.first()?;
        let more = match tasks.len() {
            1 => String::new(),
            count => format!(", and {} more", count - 1),
        };
        let why = match first.home {
            None => format!("a task it is made on is not on the board any more{more}"),
            Some(_) => {
                let fields = first.fields.iter().map(|field| field.word());
                let fields: Vec<_> = fields.collect();
                let name = self.name(first.id);
                format!(
                    "{name} was changed on both sides: {}{more}",
                    fields.join(", ")
                )
            }
        };
        Some(Conflict { why, tasks })
    }

    /// The conflict that `changes` are in about whom their tasks run after, for the reason `why`
    /// that the board gives.
    pub(super) fn about_after(&self, changes: &[Change], why: &str) -> Conflict {
        let find = |of: TaskRef| apply::find(self.state, self.seen, of).ok();
        let set = changes.iter().filter_map(|change| match change {
            Change::Add(new) if !(new.after.is_empty() && new.after_ids.is_empty()) => new.id,
            Change::Edit(edit) if edited(edit).any(|field| field == Field::After) => {
                find(edit.task).or(match edit.task {
                    TaskRef::Id(id) => Some(id),
                    TaskRef::Number(_) => None,
                })
            }
            _ => None,
        });
        let set: BTreeSet<Uuid> = set.collect();
        let tasks = set.into_iter().map(|id| Conflicting {
            id,
            fields: vec![Field::After],
            home: self.shown(id),
        });
        Conflict {
            why: why.to_string(),
            tasks: tasks.collect(),
        }
    }
}

impl Field {
    /// What it is called in a message.
    pub(crate) fn word(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Title => "title",
            Self::Status => "status",
            Self::Block => "block",
            Self::Notes => "notes",
            Self::Steps => "steps",
            Self::After => "after",
            Self::Assignee => "assignee",
            Self::Base => "base",
            Self::Env => "env",
            Self::Checkout => "checkout",
            Self::Project => "project",
            Self::Thread => "thread",
            Self::Due => "due",
            Self::Archived => "archived",
        }
    }
}

/// What is left to be made of `changes` on `board`. They were made on `bases`, which has every task
/// that they change.
pub(super) fn merge(
    board: &Board<'_>,
    bases: &[TaskBase],
    changes: &Changes,
) -> Result<Vec<Change>, Stop> {
    let invalid = |why: &str| Stop::Refused(RpcError::new("invalid-params", why));
    let bases: BTreeMap<Uuid, &TaskBase> = bases.iter().map(|base| (base.id, base)).collect();
    let unnamed = |change: &Change| matches!(change, Change::Add(NewTask { id: None, .. }));
    if changes.changes.iter().any(unnamed) {
        return Err(invalid("a new task has no id"));
    }
    let new = added(changes);
    let id_of = |of: TaskRef| match of {
        TaskRef::Id(id) => Some(id),
        TaskRef::Number(_) => apply::find(board.state, board.seen, of).ok(),
    };
    let mut conflicts = Vec::new();
    let mut there = BTreeSet::new();
    for change in &changes.changes {
        let Change::Add(add) = change else { continue };
        let id = add.id.expect("each has one");
        let gone = || Conflicting {
            id,
            fields: vec![Field::Task],
            home: None,
        };
        if board.in_trash.contains(&id) {
            conflicts.push(gone());
        } else if board.state.get(id).is_some() {
            // It came through before by another way, and nobody else has its id.
            let Some(home) = board.shown(id) else {
                conflicts.push(gone());
                continue;
            };
            let fields = differs_from(add, &home);
            if fields.is_empty() {
                there.insert(id);
            } else {
                let home = Some(home);
                conflicts.push(Conflicting { id, fields, home });
            }
        }
    }
    let mut made: BTreeMap<Uuid, Vec<&Change>> = BTreeMap::new();
    for change in &changes.changes {
        let Some(of) = named(change) else { continue };
        let id = id_of(of);
        if id.is_some_and(|id| new.contains(&id)) {
            continue;
        }
        let id = id.ok_or_else(|| {
            Stop::Refused(RpcError::new(
                "unknown-task",
                format!("{of} is not on the board"),
            ))
        })?;
        made.entry(id).or_default().push(change);
    }
    for (id, made) in made {
        let Some(home) = board.shown(id) else {
            conflicts.push(Conflicting {
                id,
                fields: vec![Field::Task],
                home: None,
            });
            continue;
        };
        let Some(base) = bases.get(&id) else {
            // One that says which revision it was made on is made on that alone.
            let now = board.state.get(id).map(|task| task.revision);
            match changes.expect.get(&id) {
                Some(expected) if Some(*expected) == now => continue,
                Some(_) => {
                    let why = "a task changed on the board meanwhile; look again";
                    return Err(RpcError::new("task-changed", why).into());
                }
                None => return Err(invalid("a task is changed without what it was before")),
            }
        };
        let fields = in_conflict(board, base, &home, &made);
        if !fields.is_empty() {
            let home = Some(home);
            conflicts.push(Conflicting { id, fields, home });
        }
    }
    if let Some(conflict) = board.conflict(conflicts) {
        return Err(Stop::Conflict(conflict));
    }
    let left = changes.changes.iter().filter(|change| match change {
        Change::Add(new) => !new.id.is_some_and(|id| there.contains(&id)),
        change => !named(change)
            .and_then(id_of)
            .is_some_and(|id| there.contains(&id)),
    });
    Ok(left.cloned().collect())
}

/// Which parts of the task `home` both sides changed since it was `base`, when `made` is what the
/// device did to it.
fn in_conflict(
    board: &Board<'_>,
    base: &TaskBase,
    home: &TaskBase,
    made: &[&Change],
) -> Vec<Field> {
    let ids = |number| board.state.task_by_number(number).map(|task| task.id);
    // Once for all of `made`: the lists of a task may be long.
    let moved = Field::ALL.into_iter();
    let moved: BTreeSet<Field> = moved
        .filter(|field| !home.same(*field, base, ids))
        .collect();
    let has_moved = |field: Field| moved.contains(&field);
    let may_reply = may_reply(base, home);
    let mut mine = BTreeSet::new();
    let mut both = BTreeSet::new();
    for change in made {
        let same = done_already(change, home);
        for field in touched(change) {
            if same.contains(&field) {
                continue;
            }
            mine.insert(field);
            let fits = matches!(change, Change::Reply(_)) && may_reply;
            if has_moved(field) && !fits {
                both.insert(field);
            }
        }
    }
    let mut together = |group: &[Field]| {
        let mine: Vec<Field> = group
            .iter()
            .copied()
            .filter(|it| mine.contains(it))
            .collect();
        let theirs = group.iter().copied().filter(|field| has_moved(*field));
        let theirs: Vec<Field> = theirs.collect();
        if !mine.is_empty() && !theirs.is_empty() {
            both.extend(mine);
            both.extend(theirs);
        }
    };
    together(&SETTINGS);
    let merged = with_words_of(home, made, board.is_agent);
    if [base, home, &merged].into_iter().any(TaskBase::is_armed) {
        together(&LAUNCH);
    }
    both.into_iter().collect()
}

/// `home` with what `made` says about when and by whom it is worked on.
fn with_words_of(home: &TaskBase, made: &[&Change], is_agent: &dyn Fn(&str) -> bool) -> TaskBase {
    let mut merged = home.clone();
    for change in made {
        match change {
            Change::Status(set) => merged.status = set.status,
            Change::Edit(edit) => {
                if let Some(name) = &edit.assignee {
                    merged.assignee_kind = match name.as_deref().is_some_and(is_agent) {
                        true => AssigneeKind::Agent,
                        false => AssigneeKind::Person,
                    };
                    merged.assignee.clone_from(name);
                }
                if let Some(after) = &edit.after {
                    merged.after.clone_from(after);
                }
                if let Some(after) = &edit.after_ids {
                    merged.after_ids.clone_from(after);
                }
            }
            _ => {}
        }
    }
    merged
}

/// What `add` says otherwise than the task that has its id by now.
fn differs_from(add: &NewTask, home: &TaskBase) -> Vec<Field> {
    let steps = home.steps.iter().map(|step| &step.text);
    [
        (add.title.trim() == home.title, Field::Title),
        (add.notes == home.notes, Field::Notes),
        (add.project == home.project, Field::Project),
        (add.thread == home.thread, Field::Thread),
        (add.assignee == home.assignee, Field::Assignee),
        (add.base == home.base, Field::Base),
        (add.checkout == home.checkout, Field::Checkout),
        (add.due == home.due, Field::Due),
        (add.steps.iter().eq(steps), Field::Steps),
    ]
    .into_iter()
    .filter_map(|(same, field)| (!same).then_some(field))
    .collect()
}

/// What `field` of `task` says, for people. `name` tells what a task is called that has no number.
pub(crate) fn told(task: &TaskBase, field: Field, name: impl Fn(Uuid) -> String) -> String {
    let or = |text: &Option<String>, none: &str| text.clone().unwrap_or_else(|| none.into());
    match field {
        Field::Task => task.title.clone(),
        Field::Title => task.title.clone(),
        Field::Status => crate::domain::status_word(task.status).to_lowercase(),
        Field::Block => task.block.as_ref().map_or("none".into(), told_record),
        Field::Notes => or(&task.notes, "none"),
        Field::Steps => {
            let steps = task.steps.iter().map(|step| {
                let mark = if step.done { "x" } else { " " };
                format!("[{mark}] {}", step.text)
            });
            let steps: Vec<_> = steps.collect();
            match steps.is_empty() {
                true => "none".into(),
                false => steps.join("\n"),
            }
        }
        Field::After => {
            let numbers = task.after.iter().map(|number| format!("T{number}"));
            let names = task.after_ids.iter().map(|id| name(*id));
            let all: Vec<_> = numbers.chain(names).collect();
            match all.is_empty() {
                true => "none".into(),
                false => all.join(", "),
            }
        }
        Field::Assignee => or(&task.assignee, "nobody"),
        Field::Base => or(&task.base, "none"),
        Field::Env => task.machine.as_ref().map_or("any".into(), EnvId::to_string),
        Field::Checkout => task
            .checkout
            .map_or("default".into(), |checkout| checkout.name().into()),
        Field::Project => or(&task.project, "desk"),
        Field::Thread => or(&task.thread, "none"),
        Field::Due => or(&task.due, "none"),
        Field::Archived => if task.archived { "yes" } else { "no" }.into(),
    }
}

/// All that a record says: none of it is to be lost.
fn told_record(record: &Block) -> String {
    let mut lines = vec![match record.kind {
        BlockKind::Blocked => "blocked".to_string(),
        BlockKind::Review => format!("review, round {}", record.round),
    }];
    let texts = [
        ("why", &record.why),
        ("needs", &record.needs),
        ("done", &record.done),
        ("next", &record.next),
    ];
    let said = texts.into_iter();
    let said = said.filter_map(|(what, text)| Some(format!("{what}: {}", text.as_ref()?)));
    lines.extend(said);
    lines.extend(
        record
            .options
            .iter()
            .map(|option| format!("option: {option}")),
    );
    let checks = record.checks.iter().map(|check| {
        let state = json!(check.state);
        format!(
            "check: {} ({})",
            check.text,
            state.as_str().unwrap_or_default()
        )
    });
    lines.extend(checks);
    match &record.on {
        BlockOn::You => {}
        BlockOn::Task(number) => lines.push(format!("on: T{number}")),
        BlockOn::Agent(name) | BlockOn::Other(name) => lines.push(format!("on: {name}")),
    }
    let replies = record.replies.iter().filter(|reply| !reply.deleted);
    lines.extend(replies.map(|reply| format!("{}: {}", reply.by, reply.text)));
    lines.join("\n")
}
