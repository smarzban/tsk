//! Dispatch preconditions, eligibility snapshot, and prompt preview rendering.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

use uuid::Uuid;

use crate::agents::{
    AgentProfiles, CheckoutSource, DispatchSettings, RenderContext, RepositoryRemote,
    WorktreeSource,
};
use crate::domain::{
    AgentHost, CheckoutMode, Dispatch, DomainState, EnvId, HumanStatus, TargetEnv, Task, TaskScope,
    BRANCH_ELSEWHERE,
};

use super::{
    exec::AskedLaunch,
    host::worktree_path,
    naming::{free_branch, rendered_artifacts, rendered_steps, DispatchNames},
    route::owned_elsewhere,
    system::in_place::is_project_folder,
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
    /// How to run the agent here. Another machine goes by its own.
    pub(super) profile: crate::agents::AgentProfile,
    /// The repository: its directory on this machine, or for another one what the board calls it.
    pub(super) project: PathBuf,
    /// The `[project."<path>"]` settings for `project`, if `config.toml` has them.
    pub(super) settings: Option<crate::agents::ProjectSettings>,
    /// `[dispatch]` result captured from the same `config.toml` read as `settings`, when
    /// available, so a launch never mixes two revisions of the file across a confirmation pause
    /// or a concurrent repair of an invalid `[dispatch]` table.
    pub(super) dispatch_settings: Option<Result<DispatchSettings, String>>,
    pub(super) again: bool,
    pub(super) on: LaunchOn,
    /// Set when a joined machine's board asked for the launch.
    pub(super) asked: Option<AskedLaunch>,
    /// Set when a done started the task, not a person.
    pub(super) released: Option<Box<ReleasedTurn>>,
}

/// Where a launch runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LaunchOn {
    /// On this machine, in this terminal host, which the dispatch records.
    Here(AgentHost),
    /// On a joined machine, in the terminal host it picks. `here` is the one this process is in,
    /// and `checkouts_here` is where the project is on this machine.
    There {
        env: EnvId,
        here: HostKind,
        checkouts_here: Vec<PathBuf>,
    },
}

/// A launch nobody asked for by hand: what it waits for, and what it was decided on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ReleasedTurn {
    /// How long the launch waits for another launch of its task to end, instead of refusing.
    pub(super) wait: Duration,
    /// The task as the save that started it left it, however long ago.
    pub(super) started: Task,
}

impl EligibleDispatch {
    /// Attach the `[dispatch]` result read from the same `config.toml` snapshot as `settings`.
    pub fn with_dispatch_settings(mut self, settings: Result<DispatchSettings, String>) -> Self {
        self.dispatch_settings = Some(settings);
        self
    }

    /// The task's explicit dispatch base, `None` for the repository's remote default.
    pub fn base(&self) -> Option<&str> {
        self.task.base.as_deref()
    }

    /// The task's repository: its directory here, or what the board calls it for another machine.
    pub fn project(&self) -> &Path {
        &self.project
    }

    /// The joined machine it launches on, `None` for this one.
    pub fn env(&self) -> Option<&EnvId> {
        match &self.on {
            LaunchOn::Here(_) => None,
            LaunchOn::There { env, .. } => Some(env),
        }
    }

    /// The dispatch a relaunch takes its branch and worktree from. One that ran on another
    /// machine left neither where this launch runs, so that starts afresh.
    pub(super) fn relaunches(&self) -> Option<&Dispatch> {
        self.task
            .dispatch
            .as_ref()
            .filter(|record| self.again && record.env.as_ref() == self.env())
    }

    /// The dispatch record the task held when it was checked: `None` for a first dispatch, the
    /// record a relaunch replaces otherwise.
    pub fn checked_dispatch(&self) -> Option<&Dispatch> {
        self.task.dispatch.as_ref()
    }

    /// How long the launch waits for another launch of its task.
    pub(super) fn waits_for_turn(&self) -> Duration {
        self.released
            .as_ref()
            .map_or(Duration::ZERO, |turn| turn.wait)
    }

    /// Whether a human changed `current`'s status (or archived, deleted, restored it) since this
    /// check, judged from its history rather than the value: blocking and unblocking again
    /// counts. History rewritten under the snapshot (an undo) counts too.
    pub fn status_touched_since(&self, current: &Task) -> bool {
        status_touched(&self.task, current)
    }
}

/// [`EligibleDispatch::status_touched_since`], from `before` to `current` of one task.
pub(super) fn status_touched(before: &Task, current: &Task) -> bool {
    use crate::domain::TaskEventKind as Kind;
    let before = &before.history;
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

/// Resolve a task's assignee for dispatch: only `AssigneeKind::Agent` resolves to a profile.
/// A person (you, or a named one) is never silently promoted, even when a profile later takes
/// their name.
fn agent_assignee_for_dispatch(
    task: &Task,
    number: u64,
    profiles: &AgentProfiles,
) -> Result<String, DispatchError> {
    match task.assigned() {
        None => Err(DispatchError::NoAssignee),
        Some(assignee) if assignee.kind == crate::domain::AssigneeKind::Person => {
            Err(DispatchError::AssigneeNotAgent {
                number,
                profile_exists: profiles.get(&assignee.name).is_some(),
                name: assignee.name,
            })
        }
        Some(assignee) => Ok(assignee.name),
    }
}

/// Why nothing launches `number` while its project is on each of `on` and nothing says which.
fn ambiguous(state: &DomainState, number: u64, on: &[EnvId]) -> DispatchError {
    let linked = |env: &&EnvId| state.environments().contains_key(*env);
    let mut names: Vec<String> = on
        .iter()
        .map(|env| {
            let name = state.environment_name(env);
            let away = if linked(&env) { "" } else { " (gone)" };
            format!("{name}{away}")
        })
        .collect();
    names.sort_by_key(|name| name.to_lowercase());
    let which = names.join(" or ");
    let choose = if on.iter().any(|env| linked(&env)) {
        format!("tsk edit T{number} --env <name> chooses")
    } else {
        "none of them has joined this board".to_string()
    };
    DispatchError::AmbiguousEnvironment(format!(
        "nothing says whether T{number} runs on {which}; {choose}"
    ))
}

/// Every directory of this machine the project of `scope` is in.
pub(super) fn checkouts_here(state: &DomainState, scope: &TaskScope) -> Vec<PathBuf> {
    let here = state.checkouts_for(scope, None).into_iter();
    here.map(PathBuf::from).collect()
}

/// What the joined machine `env` is told of the repository of `scope`: what the board calls it. Where
/// that is there, only a person on that machine says.
pub(super) fn project_there(
    state: &DomainState,
    scope: &TaskScope,
    env: &EnvId,
) -> Result<PathBuf, String> {
    let name = state.environment_name(env);
    if !state.environments().contains_key(env) {
        return Err(format!(
            "the task runs on {name}, which has not joined this board"
        ));
    }
    match scope {
        TaskScope::Project { path } => Ok(PathBuf::from(path)),
        TaskScope::Global => Err("a desk task has no repository".into()),
    }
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
    let assignee = agent_assignee_for_dispatch(&task, number, profiles)?;
    let target = state.resolve_target_env(&task);
    if target == TargetEnv::Local && !host_kind.is_hosted() {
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
    if task.scope == TaskScope::Global {
        return Err(DispatchError::NeedsGitProject);
    }
    if let (Some(existing), false) = (&task.dispatch, again) {
        if target != TargetEnv::Local {
            return Err(DispatchError::AlreadyDispatched(existing.worktree.clone()));
        }
    }
    let env = match target {
        TargetEnv::Local => None,
        TargetEnv::Remote(env) => Some(env),
        // Before anything is asked of one of them: none may answer for the others.
        TargetEnv::Ambiguous(on) => return Err(ambiguous(state, number, &on)),
    };
    // The other machine has the repository, the profiles and the host to check.
    if let Some(env) = env {
        if task.checkout == Some(CheckoutMode::Branch) {
            return Err(DispatchError::OtherEnvironment(BRANCH_ELSEWHERE.into()));
        }
        let project =
            project_there(state, &task.scope, &env).map_err(DispatchError::OtherEnvironment)?;
        let checkouts_here = checkouts_here(state, &task.scope);
        return Ok(EligibleDispatch {
            id,
            number,
            assignee,
            task,
            profile: crate::agents::AgentProfile::default(),
            project,
            settings: None,
            dispatch_settings: None,
            again,
            on: LaunchOn::There {
                env,
                here: host_kind,
                checkouts_here,
            },
            asked: None,
            released: None,
        });
    }
    // None for a project that is only on another machine: that path is another directory here.
    let project = state
        .checkout_for(&task.scope, None)
        .map(PathBuf::from)
        .filter(|project| is_git_repo(project))
        .ok_or(DispatchError::NeedsGitProject)?;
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
        dispatch_settings: None,
        again,
        on: LaunchOn::Here(host),
        asked: None,
        released: None,
    })
}

/// What `tsk dispatch --show-prompt` prints: the launch a dispatch would run now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptPreview {
    pub number: u64,
    pub assignee: String,
    /// The rendered command, with the prompt as its last argument.
    pub argv: Vec<String>,
    /// The names of the profile's `env` variables; their values are never shown.
    pub env_names: Vec<String>,
    /// The worktree path: recorded for an active dispatch, or predicted from the current root
    /// for a first dispatch or cleaned relaunch. `None` on the desk or when no root is known.
    pub worktree: Option<String>,
    /// Which `config.toml` setting (or the default) supplied `worktree`. Meaningful when
    /// `predicted` is `true`.
    pub worktree_source: WorktreeSource,
    /// Whether the agent works in a worktree or on a branch in the project's own folder, which
    /// `worktree` then names.
    pub checkout: CheckoutMode,
    /// What decided `checkout`. Meaningful when `predicted` is `true`.
    pub checkout_source: CheckoutSource,
    /// The worktree is predicted from the current root (no dispatch record, or a cleaned one).
    pub predicted: bool,
    /// The task's previous dispatch was cleaned: branch and base come from its record, while
    /// the worktree path is predicted from the current root.
    pub cleaned: bool,
    /// A desk task: nothing dispatches it, and its worktree, branch, and base stay unfilled.
    pub desk: bool,
}

/// Render the launch the task's assignee would get, without launching or writing anything.
/// Any status works, and Herdr is not needed. An active dispatch renders from its record; a
/// cleaned dispatch keeps its recorded branch and base and predicts its worktree from the
/// current root; any other project task uses the branch and base a first dispatch would take,
/// resolved the same way from refs already fetched. A desk task keeps the placeholders it
/// cannot fill.
pub fn preview_prompt(
    state: &DomainState,
    id: Uuid,
    profiles: &AgentProfiles,
    base_override: Option<&str>,
    host: &mut impl DispatchHost,
) -> Result<PromptPreview, DispatchError> {
    let task = state.get(id).ok_or(DispatchError::UnknownTask)?;
    let number = task.number.ok_or(DispatchError::UnknownTask)?;
    let assignee = agent_assignee_for_dispatch(task, number, profiles)?;
    match state.resolve_target_env(task) {
        TargetEnv::Local => {}
        TargetEnv::Remote(env) => {
            return Err(DispatchError::OtherEnvironment(format!(
                "the task runs on {}, which builds the prompt from its own config.toml",
                state.environment_name(&env)
            )));
        }
        TargetEnv::Ambiguous(on) => return Err(ambiguous(state, number, &on)),
    }
    let profile = profiles
        .get(&assignee)
        .ok_or_else(|| DispatchError::UnknownAgent(assignee.clone()))?;
    // Validate and load `[dispatch]` (and per-project `worktrees`) for desk tasks too.
    let dispatch_settings = host
        .dispatch_settings()
        .map_err(DispatchError::AgentConfig)?;
    let project = match &task.scope {
        TaskScope::Project { .. } => {
            let here = state.checkout_for(&task.scope, None);
            Some(
                here.map(PathBuf::from)
                    .ok_or(DispatchError::NeedsGitProject)?,
            )
        }
        TaskScope::Global => None,
    };
    let settings = project
        .as_deref()
        .and_then(|project| profiles.project(project));
    let mut worktree_source = WorktreeSource::Default;
    let mut cleaned = false;
    let live = task.dispatch.as_ref().filter(|record| !record.cleaned);
    let (mut checkout, checkout_source) =
        dispatch_settings.checkout_for(task.checkout, profile, settings);
    if let (Some(project), Some(record)) = (&project, live) {
        checkout = match is_project_folder(project, Path::new(&record.worktree)) {
            true => CheckoutMode::Branch,
            false => CheckoutMode::Worktree,
        };
    }
    // Where a launch would work, `None` when no root is known.
    let place = |root: Option<PathBuf>, project: &Path, branch: &str| {
        let path = match checkout {
            CheckoutMode::Branch => Some(project.to_path_buf()),
            CheckoutMode::Worktree => root.and_then(|root| worktree_path(&root, project, branch)),
        };
        path.map(|path| path.to_string_lossy().into_owned())
    };
    let (worktree, preview_worktree, branch, base, predicted) = match (&task.dispatch, &project) {
        (Some(record), Some(project)) if record.cleaned => {
            // Matches `launch_with_host`: a cleaned record keeps its branch and base, while
            // `--again` recreates the checkout under today's root.
            let root = host
                .worktree_root_with_source(project)
                .map_err(DispatchError::AgentConfig)?;
            worktree_source = root
                .as_ref()
                .map_or(WorktreeSource::Default, |(_, source)| *source);
            let computed = place(root.map(|(root, _)| root), project, &record.branch);
            let worktree = computed.clone().unwrap_or_else(|| "{worktree}".into());
            let base = record
                .base
                .as_deref()
                .map(|base| {
                    crate::git_base::short_name_for_remote(base, record.base_remote.as_deref())
                })
                .unwrap_or_default();
            cleaned = true;
            (worktree, computed, record.branch.clone(), base, true)
        }
        (Some(record), None) if record.cleaned => (
            "{worktree}".into(),
            None,
            "{branch}".into(),
            "{base}".into(),
            false,
        ),
        (Some(record), _) => {
            let base = record
                .base
                .as_deref()
                .map(|base| {
                    crate::git_base::short_name_for_remote(base, record.base_remote.as_deref())
                })
                .unwrap_or_default();
            (
                record.worktree.clone(),
                Some(record.worktree.clone()),
                record.branch.clone(),
                base,
                false,
            )
        }
        (None, Some(project)) => {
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
            let base =
                crate::git_base::short_name_for_remote(&choice.reference, choice.remote.as_deref());
            let root = host
                .worktree_root_with_source(project)
                .map_err(DispatchError::AgentConfig)?;
            worktree_source = root
                .as_ref()
                .map_or(WorktreeSource::Default, |(_, source)| *source);
            let names = DispatchNames::new(number, &task.title);
            let branch = free_branch(host, project, &names, number)?;
            let computed = place(root.map(|(root, _)| root), project, &branch);
            let worktree = computed.clone().unwrap_or_else(|| "{worktree}".into());
            (worktree, computed, branch, base, true)
        }
        (None, None) => (
            "{worktree}".into(),
            None,
            "{branch}".into(),
            "{base}".into(),
            false,
        ),
    };
    let steps = rendered_steps(task);
    let artifacts = rendered_artifacts(task);
    let remote = if !profile.needs_remote_probe(settings, Some(&dispatch_settings)) {
        RepositoryRemote::Absent
    } else if project
        .as_deref()
        .is_none_or(|project| host.has_remote(project))
    {
        RepositoryRemote::Present
    } else {
        RepositoryRemote::Absent
    };
    let rendered = profile.render(
        &RenderContext {
            number,
            title: &task.title,
            notes: task.notes.as_deref().unwrap_or_default(),
            steps: &steps,
            artifacts: &artifacts,
            worktree: &worktree,
            branch: &branch,
            base: &base,
        },
        settings,
        Some(&dispatch_settings),
        remote,
    );
    let mut env_names = rendered.env.keys().cloned().collect::<Vec<_>>();
    env_names.push(crate::domain::AGENT_ENV.to_string());
    env_names.sort();
    Ok(PromptPreview {
        number,
        assignee,
        argv: rendered.argv,
        env_names,
        worktree: preview_worktree,
        worktree_source,
        checkout,
        checkout_source,
        predicted,
        cleaned,
        desk: project.is_none(),
    })
}
