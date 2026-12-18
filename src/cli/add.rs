//! Headless task creation for flag and JSON-plan input.

use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use crate::agents::AgentProfiles;
use crate::cli::parser::FlagAdd;
use crate::context::snapshot_from_env;
use crate::domain::{
    normalize_thread, thread_refusal_message, Assignee, DomainState, ProvenanceOrigin, TaskScope,
};
use crate::scope::{adopt_stored_identity, resolve_flag_scope, resolve_project_path};
use crate::store::{default_state_dir, TaskStore};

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
    /// `--due` is not a real `YYYY-MM-DD` day.
    InvalidDue(String),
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
            Self::InvalidDue(_) => "invalid-due",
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
    id: Uuid,
    number: u64,
    title: String,
}

/// An accepted item that already has a matching non-soft-deleted task.
#[derive(Debug, Serialize)]
struct Existing {
    i: usize,
    id: Uuid,
    number: u64,
    title: String,
}

#[derive(Debug, Serialize)]
struct Failed {
    i: usize,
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
    /// Task numbers the new task runs after.
    after: Vec<u64>,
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
    after: Vec<u64>,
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
    },
    Existing {
        id: Uuid,
        number: u64,
        title: String,
        project: Option<String>,
        project_title: Option<String>,
        assignee: Option<Assignee>,
    },
}

/// Create one headless task, or report a non-soft-deleted match without changing it.
pub fn run(input: FlagAdd) -> Result<FlagAddResult, AddError> {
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

    let state_dir = input.state_dir.unwrap_or_else(default_state_dir);
    // The name rule: you, an agent profile, or any other name for a person. Broken profiles
    // refuse rather than guess, so a profile's name never becomes a person by accident.
    let assignee = match input.assignee.as_deref() {
        Some(name) => {
            let profiles = AgentProfiles::load(&state_dir)
                .map_err(|error| AddError::AgentConfig(error.to_string()))?;
            Some(
                profiles
                    .resolve_assignee(name)
                    .map_err(AddError::AgentConfig)?,
            )
        }
        None => None,
    };
    let store = TaskStore::new(state_dir);
    let snapshot = snapshot_from_env();
    let project = input.project;
    let global = input.global;
    let notes = input.notes.filter(|notes| !notes.trim().is_empty());
    let thread = input.thread;
    let base = input.base;
    // Fetch before the lock; the transaction below refuses in its own order, from disk.
    if let Some(base) = base.as_deref() {
        if let Ok(domain) = store.load() {
            let mut snapshot = snapshot.clone();
            adopt_stored_identity(&mut snapshot, &domain);
            if let Ok(scope) = resolve_flag_scope(project.as_deref(), global, &domain, &snapshot) {
                crate::git_base::refresh_task_base(&scope, base);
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
            if let Some(base) = base.as_deref() {
                if let Err(error) = crate::git_base::validate_task_base(&scope, base, false) {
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
                })
            } else {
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
                if let Err(error) = domain.set_due_on_create(id, due) {
                    return Ok((Err(AddError::Store(error.to_string())), false));
                }
                domain.assign_numbers_for_persistence();
                let number = domain
                    .get(id)
                    .and_then(|task| task.number)
                    .expect("new tasks receive a number while the store lock is held");
                Ok(FlagAddResult::Created {
                    id,
                    number,
                    title,
                    project,
                    project_title,
                    assignee: domain.get(id).and_then(crate::domain::Task::assigned),
                })
            };
            let changed = matches!(outcome, Ok(FlagAddResult::Created { .. }));
            Ok((outcome, changed))
        })
        .map_err(AddError::Store)
        .and_then(|outcome| outcome)
}

/// Create every valid item from a parsed JSON plan in one durable write.
pub fn run_plan(
    values: Vec<Value>,
    state_dir: Option<std::path::PathBuf>,
) -> Result<PlanResult, AddError> {
    let mut valid = Vec::new();
    let mut failed = Vec::new();
    for (i, value) in values.into_iter().enumerate() {
        match parse_plan_item(i, value) {
            Ok(item) => valid.push(item),
            Err(item_failure) => failed.push(item_failure),
        }
    }

    if valid.is_empty() {
        return Ok(PlanResult {
            created: Vec::new(),
            existing: Vec::new(),
            failed,
        });
    }

    let state_dir = state_dir.unwrap_or_else(default_state_dir);
    let profiles = if valid.iter().any(|item| item.assignee.is_some()) {
        AgentProfiles::load(&state_dir).map_err(|error| AddError::AgentConfig(error.to_string()))?
    } else {
        AgentProfiles::default()
    };
    let store = TaskStore::new(state_dir);
    let snapshot = snapshot_from_env();
    // Fetch each distinct base before the lock; the transaction below refuses in its own
    // order, from disk.
    if valid.iter().any(|item| item.base.is_some()) {
        if let Ok(domain) = store.load() {
            let mut snapshot = snapshot.clone();
            adopt_stored_identity(&mut snapshot, &domain);
            let (resolved, _) = resolve_plan_items(valid.clone(), &domain, &snapshot, &profiles);
            let mut refreshed: Vec<(TaskScope, String)> = Vec::new();
            for item in resolved {
                let Some(base) = item.base else { continue };
                if !refreshed.contains(&(item.scope.clone(), base.clone())) {
                    crate::git_base::refresh_task_base(&item.scope, &base);
                    refreshed.push((item.scope, base));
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
            let mut created = Vec::with_capacity(resolved.len());
            let mut existing = Vec::new();
            for item in resolved {
                if let TaskScope::Project { path } = &item.scope {
                    if domain.is_project_archived(path) {
                        failed.push(fail_item(
                            item.i,
                            Some(item.title),
                            "project-archived",
                            "project is archived: use --desk, -p, or tsk project unarchive",
                        ));
                        continue;
                    }
                }
                if let Some(base) = item.base.as_deref() {
                    if let Err(error) =
                        crate::git_base::validate_task_base(&item.scope, base, false)
                    {
                        failed.push(fail_item(item.i, Some(item.title), "unknown-base", error));
                        continue;
                    }
                }
                if let Err(error) = domain.check_new_after(&item.after) {
                    failed.push(fail_item(
                        item.i,
                        Some(item.title),
                        "invalid-after",
                        error.to_string(),
                    ));
                    continue;
                }
                if let Some(task) = existing_task(
                    domain,
                    &item.title,
                    &item.scope,
                    item.thread.as_deref(),
                    item.assignee.as_ref(),
                    item.base.as_deref(),
                    item.due.as_deref(),
                ) {
                    existing.push(Existing {
                        i: item.i,
                        id: task.id,
                        number: task
                            .number
                            .expect("loaded tasks receive a number before CLI presentation"),
                        title: item.title,
                    });
                    continue;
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
                domain
                    .set_after_on_create(id, &item.after)
                    .expect("plan item after links are validated before domain creation");
                let number = domain
                    .get(id)
                    .and_then(|task| task.number)
                    .expect("new tasks receive a number while the store lock is held");
                created.push(Created {
                    i: item.i,
                    id,
                    number,
                    title: item.title,
                });
            }
            let changed = !created.is_empty();
            // Resolution and archived-project refusals join parse failures inside the
            // transaction, so restore item order before reporting.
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
                    failed.push(fail_item(
                        item.i,
                        Some(item.title),
                        "unknown-project",
                        error.message(project),
                    ));
                    continue;
                }
            },
            None => snapshot.default_scope.clone(),
        };
        let assignee = match item.assignee.as_deref() {
            Some(name) => match profiles.resolve_assignee(name) {
                Ok(assignee) => Some(assignee),
                Err(error) => {
                    failed.push(fail_item(
                        item.i,
                        Some(item.title),
                        "invalid-assignee",
                        error,
                    ));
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

fn existing_task<'a>(
    domain: &'a DomainState,
    title: &str,
    scope: &TaskScope,
    thread: Option<&str>,
    assignee: Option<&Assignee>,
    base: Option<&str>,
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
                && task.due.as_deref() == due
        })
        .map(|task| &**task)
}

fn parse_plan_item(i: usize, value: Value) -> Result<PlanItem, Failed> {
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
                let number = match value {
                    Value::Number(number) => number.as_u64().filter(|number| *number > 0),
                    Value::String(text) => crate::cli::parser::parse_after_number(text).ok(),
                    _ => None,
                };
                match number {
                    Some(number) => after.push(number),
                    None => {
                        return Err(fail_item(
                            i,
                            Some(trimmed_title),
                            "invalid-item",
                            "after must list task numbers",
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
            due: None,
            global: false,
            json: false,
            state_dir: None,
            file: None,
            has_item_flags: true,
            help: false,
            compact: false,
        };
        assert_eq!(run(input).unwrap_err().code(), "invalid-title");
    }
}
