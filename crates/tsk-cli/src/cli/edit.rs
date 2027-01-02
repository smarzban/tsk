//! Headless edits: title, notes, assignee, thread, base, checkout, environment, due date, after, and who an open
//! block or review waits on.

use std::path::PathBuf;

use crate::agents::AgentProfiles;
use crate::cli::add::has_c0_control;
use crate::cli::common::{self, MultiTaskLookupError};
use crate::cli::context::InvocationContext;
use crate::cli::parser::TaskAddress;
use crate::dispatch::exec::BaseChecks;
use crate::domain::{
    block_text, Assignee, BlockField, BlockKind, BlockOn, CheckoutMode, DomainError, DomainState,
    EnvId, TaskEdit, TaskName, TaskScope,
};
use uuid::Uuid;

/// Parsed field values after the argv boundary. `None` means leave the stored value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditFields {
    pub title: Option<String>,
    pub notes: Option<String>,
    /// Text added below the stored notes, after one blank line.
    pub append_notes: Option<String>,
    /// `None` leaves it unchanged, `Some(None)` clears it. A name is read by the name rule.
    pub assignee: Option<Option<String>>,
    /// `None` leaves it unchanged, `Some(None)` clears it. A name is already normalized.
    pub thread: Option<Option<String>>,
    /// `None` leaves it unchanged, `Some(None)` clears it.
    pub base: Option<Option<String>>,
    /// `None` leaves it unchanged, `Some(None)` leaves it to the settings.
    pub checkout: Option<Option<CheckoutMode>>,
    /// `None` leaves it unchanged, `Some(None)` leaves it to the project. As typed.
    pub env: Option<Option<String>>,
    /// `None` leaves it unchanged, `Some(None)` clears it. A day is `YYYY-MM-DD`.
    pub due: Option<Option<String>>,
    /// `None` leaves it unchanged; `Some` replaces the list (empty clears it).
    pub after: Option<Vec<TaskAddress>>,
    /// Who the open block or review waits on, as typed; `None` leaves it.
    pub on: Option<String>,
}

/// A successful edit, including an idempotent repeat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditResult {
    pub number: TaskName,
    pub title: String,
    /// What `--assignee` resolved to, for the line that names a person.
    pub assignee: Option<Assignee>,
    /// The task's fields after the edit, for `--json`.
    pub after: EditedTask,
}

/// The fields an edit can change, as they stand after it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditedTask {
    pub status: Option<crate::domain::HumanStatus>,
    pub assignee: Option<String>,
    pub thread: Option<String>,
    pub base: Option<String>,
    pub checkout: Option<CheckoutMode>,
    /// The environment it runs on, by name; `None` is this machine.
    pub env: Option<String>,
    pub due: Option<String>,
    pub after: Vec<TaskName>,
    /// Who an open block or review waits on, in its wire spelling.
    pub on: Option<String>,
}

fn edited_task(state: &DomainState, id: Uuid) -> EditedTask {
    state
        .get(id)
        .map_or_else(EditedTask::default, |task| EditedTask {
            status: Some(task.status),
            assignee: task.assignee.clone(),
            thread: task.thread.clone(),
            base: task.base.clone(),
            checkout: task.checkout,
            env: common::env_name(state, task),
            due: task.due.clone(),
            after: common::after_names(state, task),
            on: task.block.as_ref().map(|block| block.on.wire()),
        })
}

/// An edit failure after parsing and before presenting output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditError {
    UnknownTask,
    SoftDeletedTask,
    EmptyTitle,
    InvalidTitle,
    UnknownBase(String),
    /// `--env` names no linked environment.
    UnknownEnvironment(String),
    /// `--env` or `--clear-env` on a task whose dispatch is not cleaned up.
    ActiveDispatch,
    /// `--due` is not a real `YYYY-MM-DD` day.
    InvalidDue(String),
    AgentConfig(String),
    /// An `--after` task is this task, not on the board, or already done.
    InvalidAfter(String),
    /// An `--after` task already runs after this one.
    AfterLoop(String),
    /// `--on` with no open block or review on the task.
    NotBlocked,
    /// `--on` names this task, or a task not on the board.
    InvalidBlocker,
    /// `--on` text is longer than the block text limit.
    TextTooLong,
    Store(String),
}

impl EditError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownTask => "unknown-task",
            Self::SoftDeletedTask => "soft-deleted-task",
            Self::EmptyTitle => "empty-title",
            Self::InvalidTitle => "invalid-title",
            Self::UnknownBase(_) => "unknown-base",
            Self::UnknownEnvironment(_) => "unknown-environment",
            Self::ActiveDispatch => "active-dispatch",
            Self::InvalidDue(_) => "invalid-due",
            Self::AgentConfig(_) => "agent-config",
            Self::InvalidAfter(_) => "invalid-after",
            Self::AfterLoop(_) => "after-loop",
            Self::NotBlocked => "not-blocked",
            Self::InvalidBlocker => "invalid-blocker",
            Self::TextTooLong => "text-too-long",
            Self::Store(_) => "store-error",
        }
    }
}

/// Replace the supplied fields, keeping scope.
///
/// Whitespace-only notes clear the field. Repeating the stored values writes nothing; a
/// repeated append adds its text again.
pub fn run(
    target: TaskAddress,
    mut fields: EditFields,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<EditResult, EditError> {
    if let Some(title) = fields.title.as_deref() {
        if has_c0_control(title) {
            return Err(EditError::InvalidTitle);
        }
        if title.trim().is_empty() {
            return Err(EditError::EmptyTitle);
        }
    }
    if let Some(Some(text)) = fields.due.as_mut() {
        *text = crate::domain::parse_due(text)
            .map_err(|error| EditError::InvalidDue(format!("{text:?}: {error}")))?;
    }
    let state_dir = context.state_dir(state_dir);
    // The name rule: you, an agent profile, or any other name for a person. Broken profiles
    // refuse rather than guess, so a profile's name never becomes a person by accident.
    let assignee = match fields.assignee.as_ref() {
        Some(Some(name)) => Some(Some(
            context
                .assignee(&state_dir, name)
                .map_err(EditError::AgentConfig)?,
        )),
        Some(None) => Some(None),
        None => None,
    };
    // Like `tsk status … --on`: a broken profile file reads as no profiles.
    let profiles = fields
        .on
        .as_ref()
        .map(|_| context.profiles(&state_dir).unwrap_or_default());
    let edit = Edit {
        title: fields.title,
        notes: fields.notes,
        append_notes: fields.append_notes,
        assignee,
        thread: fields.thread,
        base: fields.base,
        checkout: fields.checkout,
        env: fields.env,
        due: fields.due,
        after: fields.after,
        on: fields.on.zip(profiles),
    };
    let mut bases = context.base_checks(&state_dir);
    let store = context.store(Some(state_dir));
    // Before the lock; the transaction below refuses in its own order, from what this finds.
    if let Some(Some(base)) = edit.base.as_ref() {
        if let Ok(state) = context.load(&store) {
            if let Some(task) = common::find_task(&state, target) {
                if let Ok(env) = resolve_env(&state, edit.env.as_ref()) {
                    let env = env.as_ref().unwrap_or(&task.env);
                    bases.prepare(&state, &task.scope, env.as_ref(), base);
                }
            }
        }
    }
    context
        .transition(&store, |state: &mut DomainState| {
            let found = common::find_task(state, target).map(|task| Found {
                id: task.id,
                number: task.name(),
                title: task.title.clone(),
                notes: task.notes.clone(),
                scope: task.scope.clone(),
                thread: task.thread.clone(),
                assignee: task.assigned(),
                base: task.base.clone(),
                checkout: task.checkout,
                env: task.env.clone(),
                due: task.due.clone(),
                after: task.after.clone(),
                after_ids: task.after_ids.clone(),
                soft_deleted: task.soft_deleted,
            });
            Ok(apply(state, found, &edit, &bases))
        })
        .map_err(EditError::Store)?
}

/// The edit after the boundary resolved its names.
struct Edit {
    title: Option<String>,
    notes: Option<String>,
    append_notes: Option<String>,
    assignee: Option<Option<Assignee>>,
    thread: Option<Option<String>>,
    base: Option<Option<String>>,
    checkout: Option<Option<CheckoutMode>>,
    env: Option<Option<String>>,
    due: Option<Option<String>>,
    after: Option<Vec<TaskAddress>>,
    /// The typed `--on` value and the profiles it is read against.
    on: Option<(String, AgentProfiles)>,
}

struct Found {
    id: Uuid,
    number: Option<TaskName>,
    title: String,
    notes: Option<String>,
    scope: TaskScope,
    thread: Option<String>,
    assignee: Option<Assignee>,
    base: Option<String>,
    checkout: Option<CheckoutMode>,
    env: Option<EnvId>,
    due: Option<String>,
    after: Vec<u64>,
    after_ids: Vec<Uuid>,
    soft_deleted: bool,
}

fn apply(
    state: &mut DomainState,
    found: Option<Found>,
    fields: &Edit,
    bases: &BaseChecks,
) -> (Result<EditResult, EditError>, bool) {
    let Some(found) = found else {
        return (Err(EditError::UnknownTask), false);
    };
    let Some(number) = found.number else {
        return (Err(EditError::UnknownTask), false);
    };
    if found.soft_deleted {
        return (Err(EditError::SoftDeletedTask), false);
    }
    let next_title = fields
        .title
        .as_deref()
        .map(str::trim)
        .unwrap_or(found.title.as_str())
        .to_string();
    let next_notes = match fields.notes.as_deref() {
        Some(value) if value.trim().is_empty() => None,
        Some(value) => Some(value.to_string()),
        None => found.notes.clone(),
    };
    // Appended under the lock, to the notes as stored now, so a concurrent edit is kept.
    let next_notes = match (fields.append_notes.as_deref(), next_notes) {
        (Some(text), Some(notes)) if !notes.trim().is_empty() => {
            Some(format!("{}\n\n{text}", notes.trim_end()))
        }
        (Some(text), _) => Some(text.to_string()),
        (None, notes) => notes,
    };
    let next_assignee = fields
        .assignee
        .clone()
        .unwrap_or_else(|| found.assignee.clone());
    let next_thread = fields
        .thread
        .clone()
        .unwrap_or_else(|| found.thread.clone());
    let next_base = fields.base.clone().unwrap_or_else(|| found.base.clone());
    let next_checkout = fields.checkout.unwrap_or(found.checkout);
    let env = match resolve_env(state, fields.env.as_ref()) {
        Ok(env) => env,
        Err(error) => return (Err(error), false),
    };
    if let Some(base) = fields.base.as_ref().and_then(|value| value.as_deref()) {
        let env = env.as_ref().unwrap_or(&found.env);
        if let Err(error) = bases.check(state, &found.scope, env.as_ref(), base) {
            return (Err(EditError::UnknownBase(error)), false);
        }
    }
    let after = fields.after.as_deref();
    let after = match after
        .map(|after| Prerequisites::find(state, after))
        .transpose()
    {
        Ok(after) => after,
        Err(error) => return (Err(error), false),
    };
    let next_due = fields.due.clone().unwrap_or_else(|| found.due.clone());
    let changed_due = next_due != found.due;
    let after = after.filter(|after| {
        after.numbers != found.after
            || after
                .ids
                .as_ref()
                .is_some_and(|ids| *ids != found.after_ids)
    });
    if let Some(after) = &after {
        let checked = state.check_after(found.id, &after.numbers);
        let ids = after.ids.as_deref().unwrap_or_default();
        let checked = checked.and_then(|()| state.check_after_ids(Some(found.id), ids));
        if let Err(error) = checked {
            return (Err(after_error(error)), false);
        }
    }
    let changed_env = env
        .as_ref()
        .is_some_and(|env| state.get(found.id).is_some_and(|task| task.env != *env));
    let on = match fields.on.as_ref() {
        Some((value, profiles)) => match waiting_on(state, found.id, number, value, profiles) {
            Ok(on) => Some(on),
            Err(error) => return (Err(error), false),
        },
        None => None,
    };
    let changed_on = on.as_ref().is_some_and(|on| {
        state
            .get(found.id)
            .and_then(|task| task.block.as_ref())
            .is_some_and(|block| block.on != *on)
    });
    let assignee = fields.assignee.clone().flatten();
    if next_title == found.title
        && next_notes == found.notes
        && next_thread == found.thread
        && next_assignee == found.assignee
        && next_base == found.base
        && next_checkout == found.checkout
        && !changed_env
        && after.is_none()
        && !changed_due
        && !changed_on
    {
        return (
            Ok(EditResult {
                number,
                title: found.title,
                assignee,
                after: edited_task(state, found.id),
            }),
            false,
        );
    }
    let fields_changed = next_title != found.title
        || next_notes != found.notes
        || next_thread != found.thread
        || next_assignee != found.assignee
        || next_base != found.base
        || next_checkout != found.checkout;
    let edited = if fields_changed {
        state.edit_task(
            found.id,
            &TaskEdit {
                title: Some(next_title.clone()),
                notes: Some(next_notes),
                thread: Some(next_thread),
                assignee: Some(next_assignee),
                base: Some(next_base),
                checkout: Some(next_checkout),
                ..TaskEdit::default()
            },
        )
    } else {
        Ok(())
    };
    let edited = edited.and_then(|()| {
        let Some(after) = &after else {
            return Ok(());
        };
        let ids = after.ids.as_deref();
        let edited = state.edit_after_named(found.id, &after.numbers, ids);
        edited.map(|_| ())
    });
    let edited = edited.and_then(|()| match env {
        Some(env) if changed_env => state.edit_env(found.id, env).map(|_| ()),
        _ => Ok(()),
    });
    let edited = edited.and_then(|()| match on {
        Some(on) if changed_on => state.set_on(found.id, on).map(|_| ()),
        _ => Ok(()),
    });
    let edited = edited.and_then(|()| {
        if changed_due {
            state.edit_due(found.id, next_due.clone()).map(|_| ())
        } else {
            Ok(())
        }
    });
    match edited {
        Ok(()) => (
            Ok(EditResult {
                number,
                title: next_title,
                assignee,
                after: edited_task(state, found.id),
            }),
            true,
        ),
        Err(DomainError::EmptyTitle) => (Err(EditError::EmptyTitle), false),
        Err(DomainError::UnknownId(_)) => (Err(EditError::UnknownTask), false),
        Err(DomainError::ActiveDispatch(_)) => (Err(EditError::ActiveDispatch), false),
        Err(
            error @ (DomainError::AfterSelf(_)
            | DomainError::AfterUnknown(_)
            | DomainError::AfterDone(_)
            | DomainError::AfterLoop { .. }
            | DomainError::AfterIdUnknown(_)
            | DomainError::AfterIdDone(_)
            | DomainError::AfterIdLoop { .. }),
        ) => (Err(after_error(error)), false),
        Err(other) => (Err(EditError::Store(other.to_string())), false),
    }
}

/// What `--after` names. With numbers alone nothing is said of the prerequisites that have none:
/// whoever gives numbers may not know of them. Nothing at all takes every one away.
struct Prerequisites {
    numbers: Vec<u64>,
    ids: Option<Vec<Uuid>>,
}

impl Prerequisites {
    fn find(state: &DomainState, after: &[TaskAddress]) -> Result<Self, EditError> {
        let (numbers, ids) = common::find_after(state, after).map_err(EditError::InvalidAfter)?;
        Ok(Self {
            numbers,
            ids: (after.is_empty() || !ids.is_empty()).then_some(ids),
        })
    }
}

/// The environment an `--env` or `--clear-env` sets, `None` when neither was given.
fn resolve_env(
    state: &DomainState,
    env: Option<&Option<String>>,
) -> Result<Option<Option<EnvId>>, EditError> {
    match env {
        None => Ok(None),
        Some(None) => Ok(Some(None)),
        Some(Some(word)) => common::find_environment(state, word)
            .map(|env| Some(Some(env)))
            .map_err(EditError::UnknownEnvironment),
    }
}

/// Read `--on` for the task's open record by the name rule: on a block a task address names
/// another live task; on a review it is text. No open record refuses with `not-blocked`.
fn waiting_on(
    state: &DomainState,
    id: Uuid,
    number: TaskName,
    value: &str,
    profiles: &AgentProfiles,
) -> Result<BlockOn, EditError> {
    let kind = state
        .get(id)
        .and_then(|task| task.block.as_ref())
        .map(|block| block.kind)
        .ok_or(EditError::NotBlocked)?;
    match profiles.resolve_on(value, kind) {
        BlockOn::Task(task) => {
            let exists = state.tasks().iter().any(|other| {
                other.number == Some(task) && !other.soft_deleted && !other.is_notice()
            });
            if number == task || !exists || kind != BlockKind::Blocked {
                return Err(EditError::InvalidBlocker);
            }
            Ok(BlockOn::Task(task))
        }
        BlockOn::Other(text) => match block_text(Some(&text), BlockField::On) {
            Ok(Some(text)) => Ok(BlockOn::Other(text)),
            Ok(None) => Ok(BlockOn::You),
            Err(_) => Err(EditError::TextTooLong),
        },
        on => Ok(on),
    }
}

fn after_error(error: DomainError) -> EditError {
    match error {
        DomainError::AfterLoop { .. } => EditError::AfterLoop(error.to_string()),
        DomainError::AfterIdLoop { id, prerequisite } if id != prerequisite => {
            EditError::AfterLoop(error.to_string())
        }
        DomainError::UnknownId(_) => EditError::UnknownTask,
        other => EditError::InvalidAfter(other.to_string()),
    }
}

/// Edit several tasks as one set: `assignee`, `base`, `checkout`, `env`, `after` and `on` only, since those are
/// the fields one undo can put back. Every address and value is checked first; the changes
/// land in one save with one undo entry. A refusal names the task it came from.
pub fn run_many(
    targets: &[TaskAddress],
    fields: EditFields,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<Vec<EditResult>, (EditError, TaskAddress)> {
    let first = targets[0];
    let state_dir = context.state_dir(state_dir);
    let assignee = match fields.assignee.as_ref() {
        Some(Some(name)) => Some(Some(
            context
                .assignee(&state_dir, name)
                .map_err(|error| (EditError::AgentConfig(error), first))?,
        )),
        Some(None) => Some(None),
        None => None,
    };
    let profiles = fields
        .on
        .as_ref()
        .map(|_| context.profiles(&state_dir).unwrap_or_default());
    let mut bases = context.base_checks(&state_dir);
    let store = context.store(Some(state_dir));
    // Before the lock; the transaction below refuses in its own order, from what this finds.
    if let Some(Some(base)) = fields.base.as_ref() {
        if let Ok(state) = context.load(&store) {
            if let Ok(env) = resolve_env(&state, fields.env.as_ref()) {
                for target in targets {
                    if let Some(task) = common::find_task(&state, *target) {
                        let env = env.as_ref().unwrap_or(&task.env);
                        bases.prepare(&state, &task.scope, env.as_ref(), base);
                    }
                }
            }
        }
    }
    context
        .transition(&store, |state: &mut DomainState| {
            Ok(apply_many(
                state,
                targets,
                &assignee,
                &fields,
                profiles.as_ref(),
                &bases,
            ))
        })
        .map_err(|error| (EditError::Store(error), first))?
}

type ManyOutcome = (Result<Vec<EditResult>, (EditError, TaskAddress)>, bool);

fn apply_many(
    state: &mut DomainState,
    targets: &[TaskAddress],
    assignee: &Option<Option<Assignee>>,
    fields: &EditFields,
    profiles: Option<&AgentProfiles>,
    bases: &BaseChecks,
) -> ManyOutcome {
    let tasks = match common::find_tasks_unique(state, targets) {
        Ok(tasks) => tasks,
        Err(MultiTaskLookupError::Unknown(target)) => {
            return (Err((EditError::UnknownTask, target)), false);
        }
        Err(MultiTaskLookupError::SoftDeleted(target)) => {
            return (Err((EditError::SoftDeletedTask, target)), false);
        }
    };
    let found: Vec<(Uuid, TaskName, String, TaskScope, TaskAddress)> = tasks
        .into_iter()
        .map(|(task, target)| {
            (
                task.id,
                task.name().expect("find_tasks_unique guarantees a name"),
                task.title.clone(),
                task.scope.clone(),
                target,
            )
        })
        .collect();
    let env = match resolve_env(state, fields.env.as_ref()) {
        Ok(env) => env,
        Err(error) => return (Err((error, targets[0])), false),
    };
    let mut on_changes = Vec::new();
    for (id, number, _, scope, target) in &found {
        if let Some(base) = fields.base.as_ref().and_then(|value| value.as_deref()) {
            let own = state.get(*id).and_then(|task| task.env.clone());
            let env = env.as_ref().unwrap_or(&own);
            if let Err(error) = bases.check(state, scope, env.as_ref(), base) {
                return (Err((EditError::UnknownBase(error), *target)), false);
            }
        }
        if let (Some(value), Some(profiles)) = (fields.on.as_ref(), profiles) {
            match waiting_on(state, *id, *number, value, profiles) {
                Ok(on) => on_changes.push((*id, on)),
                Err(error) => return (Err((error, *target)), false),
            }
        }
    }
    let ids: Vec<Uuid> = found.iter().map(|(id, ..)| *id).collect();
    let after = fields.after.as_deref();
    let after = match after
        .map(|after| Prerequisites::find(state, after))
        .transpose()
    {
        Ok(after) => after,
        Err(error) => return (Err((error, targets[0])), false),
    };
    let applied = state.as_one_undo(|state| {
        let mut changed = false;
        if let Some(assignee) = assignee {
            changed |= state.assign_batch(&ids, assignee.clone())?;
        }
        if let Some(base) = fields.base.as_ref() {
            changed |= state.set_base_batch(&ids, base.clone())?;
        }
        if let Some(checkout) = fields.checkout {
            changed |= state.set_checkout_batch(&ids, checkout)?;
        }
        if let Some(env) = &env {
            changed |= state.set_env_batch(&ids, env.clone())?;
        }
        if let Some(after) = &after {
            changed |= state.set_after_named(&ids, &after.numbers, after.ids.as_deref())?;
        }
        if !on_changes.is_empty() {
            changed |= state.set_on_batch(&on_changes)?;
        }
        Ok(changed)
    });
    let changed = match applied {
        Ok(changed) => changed,
        Err(error @ DomainError::UnknownId(_)) | Err(error @ DomainError::SoftDeleted(_)) => {
            return (
                Err((EditError::Store(error.to_string()), targets[0])),
                false,
            )
        }
        Err(DomainError::ActiveDispatch(id)) => {
            let busy = found.iter().find(|(found, ..)| *found == id);
            let target = busy.map_or(targets[0], |(.., target)| *target);
            return (Err((EditError::ActiveDispatch, target)), false);
        }
        Err(error) => return (Err((after_error(error), targets[0])), false),
    };
    let named = assignee.clone().flatten();
    let results = found
        .into_iter()
        .map(|(id, number, title, ..)| EditResult {
            number,
            title,
            assignee: named.clone(),
            after: edited_task(state, id),
        })
        .collect();
    (Ok(results), changed)
}
