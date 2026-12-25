//! Headless task creation for flag and JSON-plan input.

use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use crate::agents::AgentProfiles;
use crate::cli::common;
use crate::cli::context::InvocationContext;
use crate::cli::parser::FlagAdd;
use crate::dispatch::exec::{BaseChecks, ExecutionRouter};
use crate::domain::{
    normalize_thread, thread_refusal_message, Assignee, DomainState, HumanStatus, ProvenanceOrigin,
    TaskScope,
};
use crate::scope::{adopt_stored_identity, resolve_flag_scope, resolve_project_path};
use crate::store::TaskStore;

/// A flag-add failure after parsing and before presenting an output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddError {
    EmptyTitle,
    InvalidTitle,
    /// An explicit project token did not identify one valid destination.
    UnknownProject(String),
    /// The resolved scope is an archived project (cwd default or explicit `-p`).
    ProjectArchived(String),
    UnknownBase(String),
    /// `--env` names no linked environment.
    UnknownEnvironment(String),
    /// `--due` is not a real `YYYY-MM-DD` day.
    InvalidDue(String),
    /// A `--step` holds a control character.
    InvalidStepText,
    /// A `--step` is empty.
    EmptyStepText,
    /// An `--after` task is not on the board, or already done.
    InvalidAfter(String),
    AgentConfig(String),
    Store(String),
}

impl AddError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::EmptyTitle => "empty-title",
            Self::InvalidTitle => "invalid-title",
            Self::UnknownProject(_) => "unknown-project",
            Self::ProjectArchived(_) => "project-archived",
            Self::UnknownBase(_) => "unknown-base",
            Self::UnknownEnvironment(_) => "unknown-environment",
            Self::InvalidDue(_) => "invalid-due",
            Self::InvalidStepText => "invalid-step-text",
            Self::EmptyStepText => "empty-step-text",
            Self::InvalidAfter(_) => "invalid-after",
            Self::AgentConfig(_) => "agent-config",
            Self::Store(_) => "store-error",
        }
    }
}

/// A machine-readable result from a JSON plan.
#[derive(Debug, Serialize)]
pub struct PlanResult {
    created: Vec<Created>,
    existing: Vec<Existing>,
    failed: Vec<Failed>,
}

impl PlanResult {
    pub fn has_failures(&self) -> bool {
        !self.failed.is_empty()
    }
}

#[derive(Debug, Serialize)]
struct Created {
    i: usize,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    plan_ref: Option<String>,
    id: Uuid,
    number: u64,
    title: String,
}

/// An accepted item that already has a matching non-soft-deleted task.
#[derive(Debug, Serialize)]
struct Existing {
    i: usize,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    plan_ref: Option<String>,
    id: Uuid,
    number: u64,
    title: String,
}

#[derive(Debug, Serialize)]
struct Failed {
    i: usize,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    plan_ref: Option<String>,
    title: Option<String>,
    code: &'static str,
    error: String,
}

#[derive(Clone)]
struct PlanItem {
    i: usize,
    title: String,
    notes: Option<String>,
    /// `None` is omitted, `Some(None)` is JSON null/global.
    project: Option<Option<String>>,
    /// Missing and JSON null both leave the item unthreaded.
    thread: Option<String>,
    /// Missing and JSON null both leave the item unassigned.
    assignee: Option<String>,
    /// Missing and JSON null both use dispatch's default base resolution.
    base: Option<String>,
    /// Missing and JSON null both leave the item undated.
    due: Option<String>,
    /// What the new task runs after: task numbers and `@ref`s to other items of the plan.
    after: Vec<AfterRef>,
    /// The item's `ref`, for other items' `after`.
    plan_ref: Option<String>,
    /// Steps the new task starts with.
    steps: Vec<String>,
    /// `open` (the default) or `ready`.
    status: HumanStatus,
}

/// One `after` entry of a plan item.
#[derive(Clone, Debug, PartialEq, Eq)]
enum AfterRef {
    Number(u64),
    Ref(String),
}

struct ResolvedPlanItem {
    i: usize,
    title: String,
    notes: Option<String>,
    scope: TaskScope,
    thread: Option<String>,
    assignee: Option<Assignee>,
    base: Option<String>,
    due: Option<String>,
    after: Vec<AfterRef>,
    plan_ref: Option<String>,
    steps: Vec<String>,
    status: HumanStatus,
}

/// What a created or matched task holds after the add: its status, prerequisites, and steps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedShape {
    pub status: HumanStatus,
    pub after: Vec<u64>,
    /// The environment it runs on, by name; `None` is this machine.
    pub env: Option<String>,
    /// Each step as `(short_id, text, done)`.
    pub steps: Vec<(String, String, bool)>,
}

impl AddedShape {
    fn of(domain: &DomainState, task: &crate::domain::Task) -> Self {
        Self {
            status: task.status,
            after: task.after.clone(),
            env: common::env_name(domain, task),
            steps: crate::cli::steps::step_lines(&task.steps)
                .into_iter()
                .map(|line| (line.short_id, line.text, line.done))
                .collect(),
        }
    }
}

/// Result of one accepted flag add.
#[derive(Debug)]
pub enum FlagAddResult {
    Created {
        id: Uuid,
        number: u64,
        title: String,
        project: Option<String>,
        project_title: Option<String>,
        assignee: Option<Assignee>,
        shape: AddedShape,
    },
    Existing {
        id: Uuid,
        number: u64,
        title: String,
        project: Option<String>,
        project_title: Option<String>,
        assignee: Option<Assignee>,
        shape: AddedShape,
    },
}

/// Create one headless task, or report a non-soft-deleted match without changing it.
pub fn run(input: FlagAdd, context: &InvocationContext) -> Result<FlagAddResult, AddError> {
    let title = input.title.ok_or(AddError::EmptyTitle)?;
    // AC-21 rejects any C0 control, including one that end trimming would remove.
    if has_c0_control(&title) {
        return Err(AddError::InvalidTitle);
    }
    let title = title.trim().to_string();
    if title.is_empty() {
        return Err(AddError::EmptyTitle);
    }
    let due = match input.due.as_deref() {
        Some(text) => Some(
            crate::domain::parse_due(text)
                .map_err(|error| AddError::InvalidDue(format!("{text:?}: {error}")))?,
        ),
        None => None,
    };
    let steps = input
        .steps
        .iter()
        .map(|text| {
            step_text(text).map_err(|code| match code {
                "invalid-step-text" => AddError::InvalidStepText,
                _ => AddError::EmptyStepText,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let after = input.after;
    let status = input.status.unwrap_or(HumanStatus::Open);

    let state_dir = context.state_dir(input.state_dir);
    // The name rule: you, an agent profile, or any other name for a person. Broken profiles
    // refuse rather than guess, so a profile's name never becomes a person by accident.
    let assignee = match input.assignee.as_deref() {
        Some(name) => {
            Some(common::resolve_assignee(&state_dir, name).map_err(AddError::AgentConfig)?)
        }
        None => None,
    };
    let mut bases = BaseChecks::through(ExecutionRouter::linked(&state_dir));
    let store = TaskStore::new(state_dir);
    let snapshot = context.snapshot();
    let project = input.project;
    let global = input.global;
    let notes = input.notes.filter(|notes| !notes.trim().is_empty());
    let thread = input.thread;
    let base = input.base;
    let env = input.env;
    // Before the lock; the transaction below refuses in its own order, from what this finds.
    if let Some(base) = base.as_deref() {
        if let Ok(domain) = store.load() {
            let mut snapshot = snapshot.clone();
            adopt_stored_identity(&mut snapshot, &domain);
            let env = env
                .as_deref()
                .and_then(|word| common::find_environment(&domain, word));
            if let Ok(scope) = resolve_flag_scope(project.as_deref(), global, &domain, &snapshot) {
                bases.prepare(&domain, &scope, env.as_ref(), base);
            }
        }
    }
    store
        .locked_transition_if_changed(|domain| {
            let mut snapshot = snapshot.clone();
            adopt_stored_identity(&mut snapshot, domain);
            let scope = match resolve_flag_scope(project.as_deref(), global, domain, &snapshot) {
                Ok(scope) => scope,
                Err(error) => {
                    return Ok((
                        Err(AddError::UnknownProject(error.message(
                            project.as_deref().expect("only project flags can fail"),
                        ))),
                        false,
                    ));
                }
            };
            if let TaskScope::Project { path } = &scope {
                if domain.is_project_archived(path) {
                    let name = domain.project_name(path);
                    return Ok((Err(AddError::ProjectArchived(name)), false));
                }
            }
            let env = match env.as_deref() {
                Some(word) => match common::find_environment(domain, word) {
                    Some(env) => Some(env),
                    None => {
                        let reason = common::unknown_environment(word);
                        return Ok((Err(AddError::UnknownEnvironment(reason)), false));
                    }
                },
                None => None,
            };
            if let Some(base) = base.as_deref() {
                if let Err(error) = bases.check(domain, &scope, env.as_ref(), base) {
                    return Ok((Err(AddError::UnknownBase(error)), false));
                }
            }
            let outcome = if let Some(task) = existing_task(
                domain,
                &title,
                &scope,
                thread.as_deref(),
                assignee.as_ref(),
                base.as_deref(),
                env.as_ref(),
                due.as_deref(),
            ) {
                Ok(FlagAddResult::Existing {
                    id: task.id,
                    number: task
                        .number
                        .expect("loaded tasks receive a number before CLI presentation"),
                    title: task.title.clone(),
                    project: scope_project(&task.scope),
                    project_title: scope_title(domain, &task.scope),
                    assignee: task.assigned(),
                    shape: AddedShape::of(domain, task),
                })
            } else {
                if let Err(error) = domain.check_new_after(&after) {
                    return Ok((Err(AddError::InvalidAfter(error.to_string())), false));
                }
                let project = scope_project(&scope);
                let project_title = scope_title(domain, &scope);
                let id = match domain.create_configured(
                    &title,
                    notes,
                    scope,
                    ProvenanceOrigin::Capture,
                    thread,
                    assignee,
                    base,
                ) {
                    Ok(id) => id,
                    Err(error) => {
                        return Ok((Err(AddError::Store(error.to_string())), false));
                    }
                };
                if let Err(error) = domain.set_env_on_create(id, env) {
                    return Ok((Err(AddError::Store(error.to_string())), false));
                }
                if let Err(error) = domain.set_due_on_create(id, due) {
                    return Ok((Err(AddError::Store(error.to_string())), false));
                }
                domain.assign_numbers_for_persistence();
                if let Err(error) = shape_new_task(domain, id, &after, &steps, status) {
                    return Ok((Err(AddError::Store(error.to_string())), false));
                }
                let task = domain.get(id).expect("the new task exists");
                let number = task
                    .number
                    .expect("new tasks receive a number while the store lock is held");
                Ok(FlagAddResult::Created {
                    id,
                    number,
                    title,
                    project,
                    project_title,
                    assignee: task.assigned(),
                    shape: AddedShape::of(domain, task),
                })
            };
            let changed = matches!(outcome, Ok(FlagAddResult::Created { .. }));
            Ok((outcome, changed))
        })
        .map_err(AddError::Store)
        .and_then(|outcome| outcome)
}

/// Create every valid item from a parsed JSON plan in one durable write. An item runs after
/// task numbers and `@ref`s to other items, so items are created once what they name exists;
/// an item whose `@ref` failed, is unknown, or closes a loop fails with `invalid-after`.
pub fn run_plan(
    values: Vec<Value>,
    state_dir: Option<std::path::PathBuf>,
    context: &InvocationContext,
) -> Result<PlanResult, AddError> {
    let mut valid = Vec::new();
    let mut failed = Vec::new();
    for (i, value) in values.into_iter().enumerate() {
        match parse_plan_item(i, value) {
            Ok(item) => valid.push(item),
            Err(item_failure) => failed.push(item_failure),
        }
    }
    // A ref two items share names neither: both fail, and so does what runs after it.
    let mut seen: Vec<String> = Vec::new();
    let mut shared: Vec<String> = Vec::new();
    for plan_ref in valid
        .iter()
        .filter_map(|item| item.plan_ref.as_ref())
        .chain(
            failed
                .iter()
                .filter_map(|failure| failure.plan_ref.as_ref()),
        )
    {
        if seen.contains(plan_ref) {
            if !shared.contains(plan_ref) {
                shared.push(plan_ref.clone());
            }
        } else {
            seen.push(plan_ref.clone());
        }
    }
    let (valid, duplicated): (Vec<PlanItem>, Vec<PlanItem>) = valid
        .into_iter()
        .partition(|item| item.plan_ref.as_ref().is_none_or(|r| !shared.contains(r)));
    for item in duplicated {
        let plan_ref = item.plan_ref.clone().expect("a duplicated item has a ref");
        failed.push(Failed {
            i: item.i,
            plan_ref: Some(plan_ref.clone()),
            title: Some(item.title),
            code: "invalid-ref",
            error: format!("ref {plan_ref} is used by more than one item"),
        });
    }
    let all_refs = seen;

    if valid.is_empty() {
        failed.sort_by_key(|failure| failure.i);
        return Ok(PlanResult {
            created: Vec::new(),
            existing: Vec::new(),
            failed,
        });
    }

    let state_dir = context.state_dir(state_dir);
    let profiles = if valid.iter().any(|item| item.assignee.is_some()) {
        AgentProfiles::load(&state_dir).map_err(|error| AddError::AgentConfig(error.to_string()))?
    } else {
        AgentProfiles::default()
    };
    let mut bases = BaseChecks::through(ExecutionRouter::linked(&state_dir));
    let store = TaskStore::new(state_dir);
    let snapshot = context.snapshot();
    // Before the lock; the transaction below refuses in its own order, from what this finds.
    if valid.iter().any(|item| item.base.is_some()) {
        if let Ok(domain) = store.load() {
            let mut snapshot = snapshot.clone();
            adopt_stored_identity(&mut snapshot, &domain);
            let (resolved, _) = resolve_plan_items(valid.clone(), &domain, &snapshot, &profiles);
            for item in resolved {
                if let Some(base) = &item.base {
                    bases.prepare(&domain, &item.scope, None, base);
                }
            }
        }
    }
    store
        .locked_transition_if_changed(|domain| {
            let mut snapshot = snapshot.clone();
            adopt_stored_identity(&mut snapshot, domain);
            let (resolved, resolution_failures) =
                resolve_plan_items(valid, domain, &snapshot, &profiles);
            failed.extend(resolution_failures);
            let mut failed_refs: Vec<String> = failed
                .iter()
                .filter_map(|failure| failure.plan_ref.clone())
                .collect();
            let mut numbers: Vec<(String, u64)> = Vec::new();
            let mut created = Vec::with_capacity(resolved.len());
            let mut existing = Vec::new();
            let mut pending = resolved;
            loop {
                let mut progressed = false;
                let mut waiting = Vec::new();
                for item in pending {
                    let refs: Vec<&String> = item
                        .after
                        .iter()
                        .filter_map(|after| match after {
                            AfterRef::Ref(name) => Some(name),
                            AfterRef::Number(_) => None,
                        })
                        .collect();
                    let refused = refs.iter().find_map(|name| {
                        if item.plan_ref.as_ref() == Some(*name) {
                            Some(format!(
                                "@{name} is this item; a task cannot run after itself"
                            ))
                        } else if !all_refs.contains(*name) {
                            Some(format!("@{name} names no item of this plan"))
                        } else if failed_refs.contains(*name) {
                            Some(format!("@{name} failed, so this item cannot run after it"))
                        } else {
                            None
                        }
                    });
                    if let Some(error) = refused {
                        progressed = true;
                        failed_refs.extend(item.plan_ref.clone());
                        failed.push(fail_ref_item(&item, "invalid-after", error));
                        continue;
                    }
                    if !refs
                        .iter()
                        .all(|name| numbers.iter().any(|(known, _)| known == *name))
                    {
                        waiting.push(item);
                        continue;
                    }
                    progressed = true;
                    let after: Vec<u64> = item
                        .after
                        .iter()
                        .map(|after| match after {
                            AfterRef::Number(number) => *number,
                            AfterRef::Ref(name) => numbers
                                .iter()
                                .find(|(known, _)| known == name)
                                .map(|(_, number)| *number)
                                .expect("every ref resolved above"),
                        })
                        .collect();
                    match create_plan_item(domain, item, &after, &bases) {
                        Ok(PlanOutcome::Created(entry)) => {
                            if let Some(plan_ref) = &entry.plan_ref {
                                numbers.push((plan_ref.clone(), entry.number));
                            }
                            created.push(entry);
                        }
                        Ok(PlanOutcome::Existing(entry)) => {
                            if let Some(plan_ref) = &entry.plan_ref {
                                numbers.push((plan_ref.clone(), entry.number));
                            }
                            existing.push(entry);
                        }
                        Err(failure) => {
                            failed_refs.extend(failure.plan_ref.clone());
                            failed.push(failure);
                        }
                    }
                }
                pending = waiting;
                if pending.is_empty() || !progressed {
                    break;
                }
            }
            // What still waits names only items that wait too: a loop of refs.
            for item in pending {
                failed.push(fail_ref_item(
                    &item,
                    "invalid-after",
                    "its @refs form a loop: no item in it can be created first",
                ));
            }
            let changed = !created.is_empty();
            // Items land in dependency order, and refusals join from several passes, so
            // restore item order before reporting.
            created.sort_by_key(|entry| entry.i);
            existing.sort_by_key(|entry| entry.i);
            failed.sort_by_key(|failure| failure.i);
            Ok((
                PlanResult {
                    created,
                    existing,
                    failed,
                },
                changed,
            ))
        })
        .map_err(AddError::Store)
}

enum PlanOutcome {
    Created(Created),
    Existing(Existing),
}

/// Create one resolved plan item that runs after `after`, or match it to an existing task.
fn create_plan_item(
    domain: &mut DomainState,
    item: ResolvedPlanItem,
    after: &[u64],
    bases: &BaseChecks,
) -> Result<PlanOutcome, Failed> {
    if let TaskScope::Project { path } = &item.scope {
        if domain.is_project_archived(path) {
            return Err(fail_ref_item(
                &item,
                "project-archived",
                "project is archived: use --desk, -p, or tsk project unarchive",
            ));
        }
    }
    if let Some(base) = item.base.as_deref() {
        if let Err(error) = bases.check(domain, &item.scope, None, base) {
            return Err(fail_ref_item(&item, "unknown-base", error));
        }
    }
    if let Some(task) = existing_task(
        domain,
        &item.title,
        &item.scope,
        item.thread.as_deref(),
        item.assignee.as_ref(),
        item.base.as_deref(),
        None,
        item.due.as_deref(),
    ) {
        return Ok(PlanOutcome::Existing(Existing {
            i: item.i,
            plan_ref: item.plan_ref,
            id: task.id,
            number: task
                .number
                .expect("loaded tasks receive a number before CLI presentation"),
            title: item.title,
        }));
    }
    // A matched task keeps its links, so only a new task checks its prerequisites, as in `run`.
    if let Err(error) = domain.check_new_after(after) {
        return Err(fail_ref_item(&item, "invalid-after", error.to_string()));
    }
    let id = domain
        .create_configured(
            &item.title,
            item.notes,
            item.scope,
            ProvenanceOrigin::Capture,
            item.thread,
            item.assignee,
            item.base,
        )
        .expect("plan item titles and threads are validated before domain creation");
    domain
        .set_due_on_create(id, item.due)
        .expect("plan item due dates are validated before domain creation");
    domain.assign_numbers_for_persistence();
    shape_new_task(domain, id, after, &item.steps, item.status)
        .expect("plan item after links, steps and status are validated before domain creation");
    let number = domain
        .get(id)
        .and_then(|task| task.number)
        .expect("new tasks receive a number while the store lock is held");
    Ok(PlanOutcome::Created(Created {
        i: item.i,
        plan_ref: item.plan_ref,
        id,
        number,
        title: item.title,
    }))
}

fn fail_ref_item(item: &ResolvedPlanItem, code: &'static str, error: impl Into<String>) -> Failed {
    Failed {
        i: item.i,
        plan_ref: item.plan_ref.clone(),
        title: Some(item.title.clone()),
        code,
        error: error.into(),
    }
}

/// Give a task created in this same mutation its prerequisites, its steps in order, and a
/// `ready` status.
fn shape_new_task(
    domain: &mut DomainState,
    id: Uuid,
    after: &[u64],
    steps: &[String],
    status: HumanStatus,
) -> Result<(), crate::domain::DomainError> {
    domain.set_after_on_create(id, after)?;
    for step in steps {
        domain.add_step(id, step)?;
    }
    if status != HumanStatus::Open {
        domain.set_status(id, status)?;
    }
    Ok(())
}

/// One step's text: a control character refuses before trimming, like a title; empty refuses.
fn step_text(text: &str) -> Result<String, &'static str> {
    if has_c0_control(text) {
        return Err("invalid-step-text");
    }
    let text = text.trim();
    if text.is_empty() {
        return Err("empty-step-text");
    }
    Ok(text.to_string())
}

fn resolve_plan_items(
    items: Vec<PlanItem>,
    domain: &DomainState,
    snapshot: &crate::context::InvocationSnapshot,
    profiles: &AgentProfiles,
) -> (Vec<ResolvedPlanItem>, Vec<Failed>) {
    let mut resolved = Vec::with_capacity(items.len());
    let mut failed = Vec::new();
    for item in items {
        let scope = match item.project.as_ref() {
            Some(None) => TaskScope::Global,
            Some(Some(project)) => match resolve_project_path(project, domain, Some(snapshot)) {
                Ok(path) => TaskScope::Project { path },
                Err(error) => {
                    let mut failure = fail_item(
                        item.i,
                        Some(item.title),
                        "unknown-project",
                        error.message(project),
                    );
                    failure.plan_ref = item.plan_ref;
                    failed.push(failure);
                    continue;
                }
            },
            None => snapshot.default_scope.clone(),
        };
        let assignee = match item.assignee.as_deref() {
            Some(name) => match profiles.resolve_assignee(name) {
                Ok(assignee) => Some(assignee),
                Err(error) => {
                    let mut failure =
                        fail_item(item.i, Some(item.title), "invalid-assignee", error);
                    failure.plan_ref = item.plan_ref;
                    failed.push(failure);
                    continue;
                }
            },
            None => None,
        };
        resolved.push(ResolvedPlanItem {
            i: item.i,
            title: item.title,
            notes: item.notes,
            scope,
            thread: item.thread,
            assignee,
            base: item.base,
            due: item.due,
            after: item.after,
            plan_ref: item.plan_ref,
            steps: item.steps,
            status: item.status,
        });
    }
    (resolved, failed)
}

fn scope_project(scope: &TaskScope) -> Option<String> {
    match scope {
        TaskScope::Global => None,
        TaskScope::Project { path } => Some(path.clone()),
    }
}

fn scope_title(domain: &DomainState, scope: &TaskScope) -> Option<String> {
    match scope {
        TaskScope::Global => None,
        TaskScope::Project { path } => domain.project_title(path).map(str::to_string),
    }
}

#[allow(clippy::too_many_arguments)]
fn existing_task<'a>(
    domain: &'a DomainState,
    title: &str,
    scope: &TaskScope,
    thread: Option<&str>,
    assignee: Option<&Assignee>,
    base: Option<&str>,
    env: Option<&crate::domain::EnvId>,
    due: Option<&str>,
) -> Option<&'a crate::domain::Task> {
    // Notice rows are board-only (no CLI address reaches them, not even their UUID) and
    // deliberately carry no T number, so a title collision with a seeded guide or the
    // announcement must never resolve as existing: the add creates an ordinary task.
    domain
        .tasks()
        .iter()
        .find(|task| {
            !task.soft_deleted
                && !task.is_notice()
                && task.title == title
                && &task.scope == scope
                && task.thread.as_deref() == thread
                && task.assigned().as_ref() == assignee
                && task.base.as_deref() == base
                && task.env.as_ref() == env
                && task.due.as_deref() == due
        })
        .map(|task| &**task)
}

fn parse_plan_item(i: usize, value: Value) -> Result<PlanItem, Failed> {
    let title = || {
        value
            .get("title")
            .and_then(Value::as_str)
            .map(|title| title.trim().to_string())
    };
    let plan_ref = match value.get("ref") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) if valid_ref(name) => Some(name.clone()),
        Some(_) => {
            return Err(fail_item(
                i,
                title(),
                "invalid-ref",
                "ref must be letters, digits, - or _",
            ))
        }
    };
    match parse_plan_fields(i, &value) {
        Ok(mut item) => {
            item.plan_ref = plan_ref;
            Ok(item)
        }
        Err(mut failure) => {
            failure.plan_ref = plan_ref;
            Err(failure)
        }
    }
}

/// A plan `ref`: one or more ASCII letters, digits, `-` or `_`.
fn valid_ref(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Every key a plan item may hold.
const PLAN_FIELDS: [&str; 11] = [
    "title", "notes", "project", "thread", "assignee", "base", "due", "steps", "status", "after",
    "ref",
];

fn parse_plan_fields(i: usize, value: &Value) -> Result<PlanItem, Failed> {
    let Some(object) = value.as_object() else {
        return Err(fail_item(i, None, "invalid-item", "item must be an object"));
    };
    let title = match object.get("title") {
        None => return Err(fail_item(i, None, "empty-title", "title is required")),
        Some(Value::String(title)) => title,
        Some(_) => return Err(fail_item(i, None, "invalid-item", "title must be a string")),
    };
    let trimmed_title = title.trim().to_string();
    if has_c0_control(title) {
        return Err(fail_item(
            i,
            Some(trimmed_title),
            "invalid-title",
            "title contains a control character",
        ));
    }
    if trimmed_title.is_empty() {
        return Err(fail_item(
            i,
            Some(trimmed_title),
            "empty-title",
            "title is empty",
        ));
    }
    // A key tsk does not know holds something its writer meant to save.
    if let Some(unknown) = object
        .keys()
        .find(|key| !PLAN_FIELDS.contains(&key.as_str()))
    {
        return Err(fail_item(
            i,
            Some(trimmed_title),
            "invalid-item",
            format!(
                "unknown field {unknown:?}; the fields are {}",
                PLAN_FIELDS.join(", ")
            ),
        ));
    }

    let notes = match object.get("notes") {
        None | Some(Value::Null) => None,
        Some(Value::String(notes)) if notes.trim().is_empty() => None,
        Some(Value::String(notes)) => Some(notes.clone()),
        Some(_) => {
            return Err(fail_item(
                i,
                Some(trimmed_title),
                "invalid-item",
                "notes must be a string or null",
            ));
        }
    };
    let project = match object.get("project") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(project)) => Some(Some(project.clone())),
        Some(_) => {
            return Err(fail_item(
                i,
                Some(trimmed_title),
                "invalid-item",
                "project must be a string or null",
            ));
        }
    };
    let thread = match object.get("thread") {
        None | Some(Value::Null) => None,
        Some(Value::String(thread)) => normalize_thread(thread).map(Some).map_err(|error| {
            fail_item(
                i,
                Some(trimmed_title.clone()),
                "invalid-thread",
                thread_refusal_message(error),
            )
        })?,
        Some(_) => {
            return Err(fail_item(
                i,
                Some(trimmed_title),
                "invalid-thread",
                "thread must be a string or null",
            ));
        }
    };

    let assignee = match object.get("assignee") {
        None | Some(Value::Null) => None,
        Some(Value::String(assignee)) => {
            let name = assignee.strip_prefix('@').unwrap_or(assignee);
            normalize_thread(name).map(Some).map_err(|error| {
                fail_item(
                    i,
                    Some(trimmed_title.clone()),
                    "invalid-assignee",
                    thread_refusal_message(error).replacen("thread", "assignee", 1),
                )
            })?
        }
        Some(_) => {
            return Err(fail_item(
                i,
                Some(trimmed_title),
                "invalid-item",
                "assignee must be a string or null",
            ));
        }
    };
    let base = match object.get("base") {
        None | Some(Value::Null) => None,
        Some(Value::String(base)) => Some(base.clone()),
        Some(_) => {
            return Err(fail_item(
                i,
                Some(trimmed_title),
                "invalid-item",
                "base must be a string or null",
            ));
        }
    };
    let due = match object.get("due") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => match crate::domain::parse_due(text) {
            Ok(day) => Some(day),
            Err(error) => {
                return Err(fail_item(
                    i,
                    Some(trimmed_title),
                    "invalid-due",
                    format!("{text:?}: {error}"),
                ));
            }
        },
        Some(_) => {
            return Err(fail_item(
                i,
                Some(trimmed_title),
                "invalid-item",
                "due must be a string or null",
            ));
        }
    };

    let after = match object.get("after") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(values)) => {
            let mut after = Vec::with_capacity(values.len());
            for value in values {
                let entry = match value {
                    Value::Number(number) => number
                        .as_u64()
                        .filter(|number| *number > 0)
                        .map(AfterRef::Number),
                    Value::String(text) => match text.strip_prefix('@') {
                        Some(name) if valid_ref(name) => Some(AfterRef::Ref(name.to_string())),
                        Some(_) => None,
                        None => crate::cli::parser::parse_after_number(text)
                            .ok()
                            .map(AfterRef::Number),
                    },
                    _ => None,
                };
                match entry {
                    Some(entry) => {
                        if !after.contains(&entry) {
                            after.push(entry);
                        }
                    }
                    None => {
                        return Err(fail_item(
                            i,
                            Some(trimmed_title),
                            "invalid-item",
                            "after must list task numbers or @refs",
                        ));
                    }
                }
            }
            after
        }
        Some(_) => {
            return Err(fail_item(
                i,
                Some(trimmed_title),
                "invalid-item",
                "after must be an array of task numbers or null",
            ));
        }
    };
    let steps = match object.get("steps") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(values)) => {
            let mut steps = Vec::with_capacity(values.len());
            for value in values {
                let Value::String(text) = value else {
                    return Err(fail_item(
                        i,
                        Some(trimmed_title),
                        "invalid-item",
                        "steps must be an array of strings",
                    ));
                };
                match step_text(text) {
                    Ok(text) => steps.push(text),
                    Err(code) => {
                        let error = if code == "invalid-step-text" {
                            "a step contains a control character"
                        } else {
                            "a step is empty"
                        };
                        return Err(fail_item(i, Some(trimmed_title), code, error));
                    }
                }
            }
            steps
        }
        Some(_) => {
            return Err(fail_item(
                i,
                Some(trimmed_title),
                "invalid-item",
                "steps must be an array of strings or null",
            ));
        }
    };
    let status = match object.get("status") {
        None | Some(Value::Null) => HumanStatus::Open,
        Some(Value::String(text)) if text == "open" => HumanStatus::Open,
        Some(Value::String(text)) if text == "ready" => HumanStatus::Ready,
        Some(_) => {
            return Err(fail_item(
                i,
                Some(trimmed_title),
                "invalid-item",
                "status must be open or ready",
            ));
        }
    };

    Ok(PlanItem {
        i,
        title: trimmed_title,
        notes,
        project,
        thread,
        assignee,
        base,
        due,
        after,
        plan_ref: None,
        steps,
        status,
    })
}

fn fail_item(
    i: usize,
    title: Option<String>,
    code: &'static str,
    error: impl Into<String>,
) -> Failed {
    Failed {
        i,
        plan_ref: None,
        title,
        code,
        error: error.into(),
    }
}

pub(crate) fn has_c0_control(value: &str) -> bool {
    value.chars().any(|character| character <= '\u{001f}')
}

#[cfg(test)]
mod tests {
    use super::run;
    use crate::cli::parser::FlagAdd;

    #[test]
    fn title_controls_are_rejected_before_end_trimming() {
        let input = FlagAdd {
            title: Some("hello\n".into()),
            notes: None,
            project: None,
            thread: None,
            assignee: None,
            unassign: false,
            base: None,
            clear_base: false,
            env: None,
            clear_env: false,
            due: None,
            steps: Vec::new(),
            after: Vec::new(),
            status: None,
            global: false,
            json: false,
            state_dir: None,
            file: None,
            has_item_flags: true,
            help: false,
            compact: false,
        };
        assert_eq!(
            run(input, &crate::cli::context::InvocationContext::of("you"))
                .unwrap_err()
                .code(),
            "invalid-title"
        );
    }
}
