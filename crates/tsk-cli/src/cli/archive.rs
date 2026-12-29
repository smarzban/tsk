//! Headless task archive / unarchive.

use std::path::PathBuf;

use crate::cli::common::{self, MultiTaskLookupError};
use crate::cli::context::InvocationContext;
use crate::cli::home::place::Place;
use crate::cli::parser::TaskAddress;
use crate::domain::{DomainError, DomainState, TaskName};

/// A successful archive/unarchive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveResult {
    pub number: TaskName,
    pub title: String,
    pub archived: bool,
}

/// An archive failure after parsing and before presenting output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchiveCliError {
    /// Well-formed address with no matching task.
    UnknownTask(String),
    /// The addressed task is soft-deleted.
    SoftDeleted(String),
    /// No project with that name has tasks (project verbs).
    UnknownProject(String),
    Store(String),
}

impl ArchiveCliError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownTask(_) => "unknown-task",
            Self::SoftDeleted(_) => "soft-deleted-task",
            Self::UnknownProject(_) => "unknown-project",
            Self::Store(_) => "store-error",
        }
    }
}

/// A successful project archive/unarchive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectResult {
    /// The resolved project's short (basename) name.
    pub name: String,
    pub archived: bool,
}

/// Archive or unarchive one project by `!p` name rules (basename case-insensitive or
/// a `/path` verbatim). Idempotent: the domain verb's bool is the `changed` flag.
pub fn run_project(
    name: String,
    archive: bool,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<ProjectResult, ArchiveCliError> {
    let store = context.store(state_dir);
    context
        .transition(&store, |domain: &mut DomainState| {
            // Project verbs keep the old permissive path contract so outside-Git invocation
            // directories, removed directories, and legacy relative scopes do not alter how an
            // existing project is addressed.
            let resolved = match context.project(&name, domain) {
                Ok(resolved) => resolved,
                Err(error) => {
                    return Ok((
                        Err(ArchiveCliError::UnknownProject(error.message(&name))),
                        false,
                    ))
                }
            };
            let result = if archive {
                domain.archive_project(&resolved)
            } else {
                domain.unarchive_project(&resolved)
            };
            match result {
                Ok(changed) => {
                    let name = domain.project_name(&resolved);
                    Ok((
                        Ok(ProjectResult {
                            name,
                            archived: archive,
                        }),
                        changed,
                    ))
                }
                Err(_) => Ok((
                    Err(ArchiveCliError::UnknownProject(format!(
                        "no project named {name} has tasks"
                    ))),
                    false,
                )),
            }
        })
        .map_err(ArchiveCliError::Store)?
}

/// A successful project title change, or a repeat of one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectTitleResult {
    /// The resolved project's stored path.
    pub path: String,
    /// The title now set, `None` when cleared.
    pub title: Option<String>,
}

/// A `tsk project title` refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectTitleError {
    /// No project of that name, or a name two projects share.
    UnknownProject(String),
    /// Another project already carries the title.
    TitleTaken(String),
    /// The title cannot be a project title.
    InvalidTitle(String),
    Store(String),
}

impl ProjectTitleError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownProject(_) => "unknown-project",
            Self::TitleTaken(_) => "title-taken",
            Self::InvalidTitle(_) => "invalid-title",
            Self::Store(_) => "store-error",
        }
    }
}

/// Set or clear one project's title. The project resolves like `tsk project archive`, its
/// title included. Idempotent: setting the title it already has writes nothing.
pub fn run_project_title(
    name: String,
    title: Option<String>,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<ProjectTitleResult, ProjectTitleError> {
    let store = context.store(state_dir);
    context
        .transition(&store, |domain: &mut DomainState| {
            let resolved = match context.project(&name, domain) {
                Ok(resolved) => resolved,
                Err(error) => {
                    return Ok((
                        Err(ProjectTitleError::UnknownProject(error.message(&name))),
                        false,
                    ))
                }
            };
            let outcome = match domain.set_project_title(&resolved, title.as_deref().unwrap_or(""))
            {
                Ok(changed) => (
                    Ok(ProjectTitleResult {
                        title: domain.project_title(&resolved).map(str::to_string),
                        path: resolved,
                    }),
                    changed,
                ),
                Err(DomainError::UnknownProject(_)) => (
                    Err(ProjectTitleError::UnknownProject(format!(
                        "no project named {name} has tasks"
                    ))),
                    false,
                ),
                Err(error @ DomainError::ProjectTitleTaken { .. }) => {
                    (Err(ProjectTitleError::TitleTaken(error.to_string())), false)
                }
                Err(error) => (
                    Err(ProjectTitleError::InvalidTitle(error.to_string())),
                    false,
                ),
            };
            Ok(outcome)
        })
        .map_err(ProjectTitleError::Store)?
}

/// A project, and a directory of this machine that it is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectCheckout {
    pub name: String,
    pub path: String,
}

/// Why `tsk project link` or `add` changed nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectCheckoutError {
    /// Exit 1, with a stable code.
    Refused {
        code: &'static str,
        message: String,
    },
    Store(String),
}

impl ProjectCheckoutError {
    fn refused(code: &'static str, message: impl Into<String>) -> Self {
        Self::Refused {
            code,
            message: message.into(),
        }
    }

    fn of(error: DomainError) -> Self {
        let code = match &error {
            DomainError::InvalidCheckout => "invalid-path",
            DomainError::CheckoutTaken { .. } => "checkout-taken",
            DomainError::UnknownProject(_) => "unknown-project",
            DomainError::ProjectTitleTaken { .. } => "title-taken",
            DomainError::ProjectTitleInvalid(_) => "invalid-title",
            _ => return Self::Store(error.to_string()),
        };
        Self::refused(code, error.to_string())
    }
}

/// Which project a directory is.
enum Checkout<'a> {
    Of(&'a str),
    OfNew(&'a str),
}

/// Record that `path`, or the repository the command was given in, is the project `name`.
pub fn link_project(
    name: &str,
    path: Option<&str>,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<ProjectCheckout, ProjectCheckoutError> {
    check_out(Checkout::Of(name), path, state_dir, context)
}

/// Make a new project of `path`, or of the repository the command was given in.
pub fn add_project(
    title: &str,
    path: Option<&str>,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<ProjectCheckout, ProjectCheckoutError> {
    if crate::domain::normalize_project_title(title).is_none() {
        let why = "the project title is empty";
        return Err(ProjectCheckoutError::refused("invalid-title", why));
    }
    check_out(Checkout::OfNew(title), path, state_dir, context)
}

fn check_out(
    of: Checkout<'_>,
    path: Option<&str>,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<ProjectCheckout, ProjectCheckoutError> {
    let place = Place::named(path.unwrap_or(".")).ok_or_else(|| {
        let why = format!("no directory at {}", path.unwrap_or("."));
        ProjectCheckoutError::refused("invalid-path", why)
    })?;
    let store = context.store(state_dir);
    let known = |name: &str, board: &DomainState| {
        let project = context.project(name, board).ok();
        let project = project.filter(|project| {
            board.projects().contains_key(project) || board.project_here(project).is_some()
        });
        project.ok_or_else(|| {
            let why = format!("project {name} is not on the board");
            ProjectCheckoutError::refused("unknown-project", why)
        })
    };
    let done = |board: &DomainState, project: &str| ProjectCheckout {
        name: board.project_name(project),
        path: place.path.clone(),
    };
    if let Some(home) = context.home() {
        let (project, title, new) = match of {
            Checkout::Of(name) => (Some(known(name, &home.state())?), None, false),
            Checkout::OfNew(title) => (None, Some(title.to_string()), true),
        };
        let project = home
            .check_out(&place, path.is_some(), project, title, new)
            .map_err(ProjectCheckoutError::Store)?;
        return Ok(done(&home.state(), &project));
    }
    let made = context.transition(&store, |board| {
        let project = match of {
            Checkout::Of(name) => known(name, board),
            Checkout::OfNew(title) => match board.project_here(&place.path) {
                Some(there) => {
                    let why = format!("{} is {} already", place.path, board.project_name(&there));
                    Err(ProjectCheckoutError::refused("checkout-taken", why))
                }
                None => board
                    .add_neutral_project(title)
                    .map_err(ProjectCheckoutError::of),
            },
        };
        let checked_out = project.and_then(|project| {
            let mut changed = board
                .add_checkout(&project, None, &place.path)
                .map_err(ProjectCheckoutError::of)?;
            if let Some(origin) = place.origin.clone() {
                let record = board.projects().get(&project);
                if record.is_none_or(|record| record.origin.is_none()) {
                    changed |= board
                        .set_project_origin(&project, origin, false)
                        .map_err(ProjectCheckoutError::of)?;
                }
            }
            Ok((done(board, &project), changed))
        });
        Ok(match checked_out {
            Ok((done, changed)) => (Ok(done), changed),
            Err(refused) => (Err(refused), false),
        })
    });
    made.map_err(ProjectCheckoutError::Store)?
}

/// Archive or unarchive one task by address.
///
/// The decision is resolved under the store lock; the domain verb's own bool is the
/// `changed` flag, so repeating an archive on an already-archived task reports the same
/// output and writes nothing.
pub fn run_task(
    target: TaskAddress,
    archive: bool,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<ArchiveResult, ArchiveCliError> {
    let store = context.store(state_dir);
    let display = target.display();
    context
        .transition(&store, |state: &mut DomainState| {
            let found = common::find_task(state, target)
                .map(|task| (task.id, task.name(), task.title.clone(), task.soft_deleted));
            let (outcome, changed) = match found {
                None => (
                    Err(ArchiveCliError::UnknownTask(format!(
                        "{display} is not on the board"
                    ))),
                    false,
                ),
                Some((id, number, title, soft_deleted)) => {
                    if soft_deleted {
                        (
                            Err(ArchiveCliError::SoftDeleted(format!(
                                "{display} is deleted"
                            ))),
                            false,
                        )
                    } else {
                        let Some(number) = number else {
                            return Ok((
                                Err(ArchiveCliError::UnknownTask(format!(
                                    "{display} is not on the board"
                                ))),
                                false,
                            ));
                        };
                        let result = if archive {
                            state.archive_task(id)
                        } else {
                            state.unarchive_task(id)
                        };
                        match result {
                            Ok(changed) => (
                                Ok(ArchiveResult {
                                    number,
                                    title,
                                    archived: archive,
                                }),
                                changed,
                            ),
                            Err(DomainError::SoftDeleted(_)) => (
                                Err(ArchiveCliError::SoftDeleted(format!(
                                    "{display} is deleted"
                                ))),
                                false,
                            ),
                            Err(_) => (
                                Err(ArchiveCliError::UnknownTask(format!(
                                    "{display} is not on the board"
                                ))),
                                false,
                            ),
                        }
                    }
                }
            };
            Ok((outcome, changed))
        })
        .map_err(ArchiveCliError::Store)?
}

/// Archive or unarchive several tasks as one set: every address is checked first, then the
/// tasks whose flag differs change in one save with one undo entry. Results keep the order
/// given; a task named twice reports once.
pub fn run_tasks(
    targets: &[TaskAddress],
    archive: bool,
    state_dir: Option<PathBuf>,
    context: &InvocationContext,
) -> Result<Vec<ArchiveResult>, ArchiveCliError> {
    let store = context.store(state_dir);
    context
        .transition(&store, |state: &mut DomainState| {
            let tasks = match common::find_tasks_unique(state, targets) {
                Ok(tasks) => tasks,
                Err(MultiTaskLookupError::Unknown(target)) => {
                    return Ok((
                        Err(ArchiveCliError::UnknownTask(format!(
                            "{} is not on the board",
                            target.display()
                        ))),
                        false,
                    ));
                }
                Err(MultiTaskLookupError::SoftDeleted(target)) => {
                    return Ok((
                        Err(ArchiveCliError::SoftDeleted(format!(
                            "{} is deleted",
                            target.display()
                        ))),
                        false,
                    ));
                }
            };
            let found: Vec<(uuid::Uuid, ArchiveResult, bool)> = tasks
                .into_iter()
                .map(|(task, _)| {
                    (
                        task.id,
                        ArchiveResult {
                            number: task.name().expect("find_tasks_unique guarantees a name"),
                            title: task.title.clone(),
                            archived: archive,
                        },
                        task.archived != archive,
                    )
                })
                .collect();
            // `file_tasks` flips each flag, so only the tasks not already there go in.
            let flip: Vec<uuid::Uuid> = found
                .iter()
                .filter(|(_, _, flip)| *flip)
                .map(|(id, _, _)| *id)
                .collect();
            let changed = match state.file_tasks(&flip, true) {
                Ok(changed) => changed,
                Err(error) => return Ok((Err(ArchiveCliError::Store(error.to_string())), false)),
            };
            let results = found.into_iter().map(|(_, result, _)| result).collect();
            Ok((Ok(results), changed))
        })
        .map_err(ArchiveCliError::Store)?
}
