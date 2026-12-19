//! Dispatch preconditions, eligibility snapshot, and prompt preview rendering.

use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::agents::{AgentProfiles, RenderContext};
use crate::domain::{AgentHost, Dispatch, DomainState, HumanStatus, Task, TaskScope};

use super::{
    host::worktree_path,
    naming::{free_branch, rendered_steps, DispatchNames},
    route::owned_elsewhere,
    DispatchError, DispatchHost, HostKind,
};

/// A task that passed every dispatch check, with what its launch needs. Owns its data so a
/// launch can run off the board's event loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EligibleDispatch {
    pub id: Uuid,
    pub number: u64,
    pub assignee: String,
    pub(super) task: Task,
    pub(super) profile: crate::agents::AgentProfile,
    pub(super) project: PathBuf,
    /// The `[project."<path>"]` settings for `project`, if `config.toml` has them.
    pub(super) settings: Option<crate::agents::ProjectSettings>,
    pub(super) again: bool,
    /// The host the launch runs in, recorded on the dispatch.
    pub(super) host: AgentHost,
}

impl EligibleDispatch {
    /// The task's explicit dispatch base, `None` for the repository's remote default.
    pub fn base(&self) -> Option<&str> {
        self.task.base.as_deref()
    }

    /// The task's repository.
    pub fn project(&self) -> &Path {
        &self.project
    }

    /// The dispatch record the task held when it was checked: `None` for a first dispatch, the
    /// record a relaunch replaces otherwise.
    pub fn checked_dispatch(&self) -> Option<&Dispatch> {
        self.task.dispatch.as_ref()
    }

    /// Whether a human changed `current`'s status (or archived, deleted, restored it) since this
    /// check, judged from its history rather than the value: blocking and unblocking again
    /// counts. History rewritten under the snapshot (an undo) counts too.
    pub fn status_touched_since(&self, current: &Task) -> bool {
        use crate::domain::TaskEventKind as Kind;
        let before = &self.task.history;
        let Some(added) = current
            .history
            .get(before.len()..)
            .filter(|_| current.history.starts_with(before))
        else {
            return true;
        };
        added.iter().any(|event| {
            matches!(
                event.kind,
                Kind::StatusSet
                    | Kind::Completed
                    | Kind::Reopened
                    | Kind::SoftDeleted
                    | Kind::Restored
                    | Kind::Archived
                    | Kind::Unarchived
            )
        })
    }
}

/// Every refusal a dispatch can give before any worktree or workspace exists. The only host
/// call is the local git-repository check.
pub fn check_with_host(
    state: &DomainState,
    id: Uuid,
    profiles: &AgentProfiles,
    again: bool,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<EligibleDispatch, DispatchError> {
    check_inner(state, id, profiles, again, host_kind, &mut |project| {
        host.is_git_repo(project) == Ok(true)
    })
}

/// The same checks from task state alone, leaving out the git-repository check: the bulk card
/// runs that one off the event loop ([`DispatchHost::begin_git_checks`]), and each bulk launch
/// repeats it before creating anything ([`launch_bulk_job`]).
pub fn check_task(
    state: &DomainState,
    id: Uuid,
    profiles: &AgentProfiles,
    host_kind: HostKind,
) -> Result<EligibleDispatch, DispatchError> {
    check_task_again(state, id, profiles, false, host_kind)
}

/// [`check_task`] for a launch that may be a relaunch (`again`): the board's single dispatch,
/// whose repository check runs with its launch off the event loop ([`launch_bulk_job`]).
pub fn check_task_again(
    state: &DomainState,
    id: Uuid,
    profiles: &AgentProfiles,
    again: bool,
    host_kind: HostKind,
) -> Result<EligibleDispatch, DispatchError> {
    check_inner(state, id, profiles, again, host_kind, &mut |_| true)
}

fn check_inner(
    state: &DomainState,
    id: Uuid,
    profiles: &AgentProfiles,
    again: bool,
    host_kind: HostKind,
    is_git_repo: &mut dyn FnMut(&Path) -> bool,
) -> Result<EligibleDispatch, DispatchError> {
    let task = state.get(id).cloned().ok_or(DispatchError::UnknownTask)?;
    let number = task.number.ok_or(DispatchError::UnknownTask)?;
    // A person (you, or a named one) is never dispatched, even when a profile later takes
    // their name.
    let assignee = task
        .agent_assignee()
        .map(str::to_string)
        .ok_or(DispatchError::NoAssignee)?;
    if !host_kind.is_hosted() {
        return Err(DispatchError::NoHost);
    }
    if task.soft_deleted {
        return Err(DispatchError::SoftDeletedTask);
    }
    if task.archived
        || matches!(
            &task.scope,
            TaskScope::Project { path } if state.is_project_archived(path)
        )
    {
        return Err(DispatchError::ArchivedTask);
    }
    if task.status == HumanStatus::Done {
        return Err(DispatchError::DoneTask);
    }
    let project = match &task.scope {
        TaskScope::Project { path } => PathBuf::from(path),
        TaskScope::Global => return Err(DispatchError::NeedsGitProject),
    };
    if !is_git_repo(&project) {
        return Err(DispatchError::NeedsGitProject);
    }
    let mut profile = profiles
        .get(&assignee)
        .ok_or_else(|| DispatchError::UnknownAgent(assignee.clone()))?
        .clone();
    // The launched agent's `tsk` calls sign blocks and replies with its profile name.
    profile
        .env
        .insert(crate::domain::AGENT_ENV.to_string(), assignee.clone());
    if let Some(existing) = &task.dispatch {
        if !again {
            return Err(DispatchError::AlreadyDispatched(existing.worktree.clone()));
        }
        // A cleaned record left nothing open on its host, so any host may relaunch it.
        if !existing.cleaned && owned_elsewhere(existing, host_kind) {
            return Err(DispatchError::OtherHost(existing.host));
        }
    }
    let host = host_kind.agent_host().ok_or(DispatchError::NoHost)?;
    let settings = profiles.project(&project).cloned();
    Ok(EligibleDispatch {
        id,
        number,
        assignee,
        task,
        profile,
        project,
        settings,
        again,
        host,
    })
}

/// What `tsk dispatch --show-prompt` prints: the launch a dispatch would run now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptPreview {
    pub number: u64,
    pub assignee: String,
    /// The rendered command, with the prompt as its last argument.
    pub argv: Vec<String>,
    /// The names of the profile's `env` variables; their values are never shown.
    pub env_names: Vec<String>,
    /// The task has no dispatch record, so its worktree and branch are predicted.
    pub predicted: bool,
    /// A desk task: nothing dispatches it, and its worktree, branch, and base stay unfilled.
    pub desk: bool,
}

/// Render the launch the task's assignee would get, without launching or writing anything.
/// Any status works, and Herdr is not needed. A dispatched task renders from its record; any
/// other project task from the branch and base a first dispatch would take, resolved the same
/// way from refs already fetched. A desk task keeps the placeholders it cannot fill.
pub fn preview_prompt(
    state: &DomainState,
    id: Uuid,
    profiles: &AgentProfiles,
    base_override: Option<&str>,
    host: &mut impl DispatchHost,
) -> Result<PromptPreview, DispatchError> {
    let task = state.get(id).ok_or(DispatchError::UnknownTask)?;
    let number = task.number.ok_or(DispatchError::UnknownTask)?;
    let assignee = task
        .agent_assignee()
        .map(str::to_string)
        .ok_or(DispatchError::NoAssignee)?;
    let profile = profiles
        .get(&assignee)
        .ok_or_else(|| DispatchError::UnknownAgent(assignee.clone()))?;
    let project = match &task.scope {
        TaskScope::Project { path } => Some(PathBuf::from(path)),
        TaskScope::Global => None,
    };
    let settings = project
        .as_deref()
        .and_then(|project| profiles.project(project));
    let (worktree, branch, base) = match &task.dispatch {
        Some(record) => (
            record.worktree.clone(),
            record.branch.clone(),
            record
                .base
                .as_deref()
                .map(|base| {
                    crate::git_base::short_name_for_remote(base, record.base_remote.as_deref())
                })
                .unwrap_or_default(),
        ),
        None => match &project {
            Some(project) => {
                // The same choices `launch_with_host` makes for a first dispatch.
                let explicit = base_override.or(task.base.as_deref());
                let choice = host
                    .resolve_base_cached(project, explicit)
                    .map_err(|reason| {
                        if explicit.is_some() {
                            DispatchError::UnknownBase(reason)
                        } else {
                            DispatchError::NoDefaultBase(reason)
                        }
                    })?;
                let base = crate::git_base::short_name_for_remote(
                    &choice.reference,
                    choice.remote.as_deref(),
                );
                let root = host
                    .worktree_root(project)
                    .map_err(DispatchError::AgentConfig)?;
                let names = DispatchNames::new(number, &task.title);
                let branch = free_branch(host, project, &names, number)?;
                let worktree = root
                    .and_then(|root| worktree_path(&root, project, &branch))
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "{worktree}".into());
                (worktree, branch, base)
            }
            None => ("{worktree}".into(), "{branch}".into(), "{base}".into()),
        },
    };
    let steps = rendered_steps(task);
    let rendered = profile.render(
        &RenderContext {
            number,
            title: &task.title,
            notes: task.notes.as_deref().unwrap_or_default(),
            steps: &steps,
            worktree: &worktree,
            branch: &branch,
            base: &base,
        },
        settings,
    );
    let mut env_names = rendered.env.keys().cloned().collect::<Vec<_>>();
    env_names.push(crate::domain::AGENT_ENV.to_string());
    env_names.sort();
    Ok(PromptPreview {
        number,
        assignee,
        argv: rendered.argv,
        env_names,
        predicted: task.dispatch.is_none() && project.is_some(),
        desk: project.is_none(),
    })
}
