//! Launch the waiting-on agent profile as an independent reviewer in the task's worktree.
//!
//! Works across Herdr and Rex on Unix and Windows without mutating `tsk.json`. The reviewer
//! runs in its own labelled pane or block (`review-t<n>-<profile>`) with a distinct launcher
//! file so it never collides with the builder's pane, agent label, or launcher script.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::agents::{AgentProfile, AgentProfiles, RenderContext};
use crate::domain::{AgentHost, BlockOn, Dispatch, DomainState, HumanStatus, Task, TaskScope};

use super::{
    launcher::{powershell_launch_line, sh_launch_line},
    naming::{agent_name, rendered_artifacts, rendered_steps},
    route::{other_host, owned_elsewhere},
    system::git::normalize_windows_path,
    AgentNaming, DispatchError, DispatchHost, HostKind, HostPlatform, RootPaneError,
};

/// How long a launcher file still sitting on disk blocks shell reuse before being treated as
/// stale (matches agent-detection timeout so a failed login shell never locks out retry).
pub(super) const LAUNCHER_PENDING_WINDOW: Duration = super::system::AGENT_DETECTION_TIMEOUT;

/// The pane or block label given to a launched reviewer, e.g. `review-t12-pi`.
/// Clean, dot-free names up to 32 characters stay verbatim (no `_`). When sanitization
/// (`.` → `-`) or truncation (>32 characters) is needed, a deterministic 6-hex-character
/// FNV-1a suffix is appended after `_`. Because tsk profile names never contain `_`, hashed
/// labels are disjoint from every verbatim profile name while staying valid for Herdr pane
/// labels and `herdr agent rename`.
/// Never matches [`super::rex::is_agent_label`] (`t<digits>-<profile>`).
pub fn review_label(number: u64, reviewer: &str) -> String {
    const MAX: usize = 32;
    let raw = format!("review-t{number}-{reviewer}");
    if raw.len() <= MAX && !reviewer.contains('.') {
        return raw;
    }
    let hash = short_hash_hex(reviewer);
    let prefix = format!("review-t{number}-");
    let suffix = format!("_{hash}");
    if prefix.len() + suffix.len() < MAX {
        let room = MAX - prefix.len() - suffix.len();
        let profile: String = reviewer.replace('.', "-").chars().take(room).collect();
        let trimmed = profile.trim_end_matches('-');
        if !trimmed.is_empty() {
            return format!("{prefix}{trimmed}{suffix}");
        }
    }
    let head = format!("review-t{number}_");
    let keep = MAX.saturating_sub(head.len()).min(hash.len());
    format!("{head}{}", &hash[..keep])
}

fn short_hash_hex(input: &str) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in input.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("{:06x}", hash & 0x00ff_ffff)
}

/// Whether `label` has the shape [`review_label`] produces: `review-t<digits>-<non-empty>`,
/// `review-t<digits>_<non-empty>`, or `review-t<digits>`.
pub fn is_review_label(label: &str) -> bool {
    let Some(rest) = label.strip_prefix("review-t") else {
        return false;
    };
    let Some(sep) = rest.find(['-', '_']) else {
        return !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit());
    };
    let (number, profile) = (&rest[..sep], &rest[sep + 1..]);
    !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()) && !profile.is_empty()
}

/// Launcher key for a reviewer launch: double-hyphen delimiter separates `session` from
/// `reviewer` so cleanup of `session` removes its review launchers without matching `w10` when
/// cleaning `w1`.
pub(super) fn review_launcher_key(session: &str, reviewer: &str) -> String {
    format!("review-{session}--{reviewer}")
}

/// Built-in prompt template for a launched reviewer.
///
/// Omits the base and `git diff` clauses when `has_base` is false so legacy dispatch records
/// with no recorded base never render a broken `git diff ...HEAD` command.
pub(crate) fn review_prompt_template(has_base: bool) -> String {
    let (base_clause, diff_clause) = if has_base {
        (", based on {base}", " (`git diff {base}...HEAD`)")
    } else {
        ("", "")
    };
    format!(
        "You were asked to review T{{number}} ({{title}}) in worktree {{worktree}} on branch {{branch}}{base_clause}.\n\
         \n\
         1. Read the task: `tsk list {{number}} --json --compact --include last-closed`. The notes are the brief. The open `review` says what was done and lists the `checks` to verify.\n\
         2. Follow the repo's agent instructions: read AGENTS.md or CLAUDE.md, unless it is already in your context.\n\
         3. Review the change on {{branch}}{diff_clause}. Do not edit files, commit, push, merge, or change the task's status.\n\
         4. Run the checks that are safe to run in this worktree.\n\
         5. Mark the checks you verified, counted from 1: `tsk checks {{number}} set 1=passed 2=failed --json`.\n\
         6. Leave each finding as a reply: `tsk reply {{number}} \"…\"` with the file, line, and why it matters. If you found nothing, reply that nothing was found. Each run adds a reply: never repeat one blindly.\n\
         7. Hand the round back when you finish: `tsk edit {{number}} --on {{on}}`, then stop.\n\
         \n\
         These commands are all you need. Exit 1 is a refusal: fix the cause it names. Exit 2 saved nothing: fix the command. Exit 3 is unsure: read the task before you retry."
    )
}

/// State of an existing labelled reviewer pane or block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewPaneState {
    /// An agent or non-shell process runs in the pane (or its state could not be confirmed).
    Busy,
    /// A bare shell is in the foreground, in `cwd` when the host reports it.
    Shell { cwd: Option<PathBuf> },
    /// The pane's previous command exited and left the block open (Rex).
    Exited,
    /// The pane is open, but the host cannot confirm whether it holds a bare shell (Herdr on
    /// Windows ConPTY lacks POSIX process groups).
    Unconfirmed,
}

/// An existing labelled reviewer pane or block found in the task's workspace or tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewPane {
    pub pane_id: String,
    pub state: ReviewPaneState,
}

/// Validated inputs captured before spawning a reviewer launch off the event loop.
#[derive(Debug, Clone)]
pub struct EligibleReview {
    pub number: u64,
    pub reviewer: String,
    pub profile: AgentProfile,
    pub record: Dispatch,
    pub builder_agent: Option<String>,
}

/// Owned snapshot handed to [`DispatchHost::begin_review_launch`].
#[derive(Debug, Clone)]
pub struct ReviewLaunchRequest {
    pub number: u64,
    pub task: Task,
    pub profiles: AgentProfiles,
    /// Where the task's project is on this machine: its settings go by that.
    pub project: Option<PathBuf>,
    pub project_archived: bool,
    pub archived_projects: BTreeSet<String>,
    pub host_kind: HostKind,
    pub reviewer: String,
}

impl ReviewLaunchRequest {
    /// The launch that `eligible` says `task` of `board` may have.
    pub fn new(
        board: &DomainState,
        task: &Task,
        eligible: &EligibleReview,
        profiles: AgentProfiles,
        host_kind: HostKind,
    ) -> Self {
        let archived_projects = board.archived_projects();
        Self {
            number: eligible.number,
            task: task.clone(),
            profiles,
            project: board.checkout_for(&task.scope, None).map(PathBuf::from),
            project_archived: is_archived(&archived_projects, task),
            archived_projects,
            host_kind,
            reviewer: eligible.reviewer.clone(),
        }
    }
}

/// Whether the project of `task` is one of `archived`, by its stored spelling alone.
pub fn is_archived(archived: &BTreeSet<String>, task: &Task) -> bool {
    match &task.scope {
        TaskScope::Global => false,
        TaskScope::Project { path } => archived.contains(path),
    }
}

/// Check whether `request`'s project is archived, including canonical/symlink path equivalence.
/// Runs off the board event loop inside `begin_review_launch` so the UI never calls
/// `fs::canonicalize`.
pub(crate) fn request_project_archived(request: &ReviewLaunchRequest) -> bool {
    request.project_archived
        || matches!(
            &request.task.scope,
            TaskScope::Project { path }
                if request
                    .archived_projects
                    .iter()
                    .any(|stored| crate::scope::paths_equivalent(stored, path))
        )
}

/// Outcome of a completed reviewer launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewLaunch {
    pub reviewer: String,
    pub label: String,
    pub pane_id: String,
    /// Herdr agent naming to run detached after launch; `None` on Rex (labelled at creation).
    pub naming: Option<AgentNaming>,
    /// True when an existing reviewer pane was reused or replaced.
    pub reused: bool,
    /// Optional note when a replaced Rex block could not be closed.
    pub warning: Option<String>,
}

impl ReviewLaunch {
    /// Status-row message for a completed reviewer launch.
    pub fn launched_message(&self, number: u64) -> String {
        let base = if self.reused {
            format!(
                "launched @{} to review T{number} in {}",
                self.reviewer, self.label
            )
        } else {
            format!(
                "launched @{} to review T{number} ({})",
                self.reviewer, self.label
            )
        };
        match &self.warning {
            Some(warning) => format!("{base} · {warning}"),
            None => base,
        }
    }
}

/// Why launching a reviewer refused or failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewLaunchError {
    SoftDeleted,
    Archived,
    NotInReview,
    NotAnAgent(String),
    UnknownAgent(String),
    SameAsBuilder(String),
    NoHost,
    NotDispatched,
    Cleaned,
    OtherHost(AgentHost),
    WorktreeMissing(String),
    WorkspaceGone(String),
    AlreadyRunning(String),
    Starting(String),
    CloseToRelaunch(String),
    PaneMoved(String),
    UnsupportedPlatform(String),
    UnsafeStateDir(String),
    AgentConfig(String),
    Host(String),
}

impl ReviewLaunchError {
    /// User-facing status-row message for task `number`.
    pub fn message(&self, number: u64) -> String {
        match self {
            Self::SoftDeleted => format!("T{number} is deleted"),
            Self::Archived => format!("T{number} is archived"),
            Self::NotInReview => format!("T{number} is not in review"),
            Self::NotAnAgent(label) => {
                format!("T{number} is waiting on {label}, not an agent profile")
            }
            Self::UnknownAgent(name) => format!("unknown agent profile {name}"),
            Self::SameAsBuilder(name) => {
                format!(
                    "T{number} was built by @{name}; set waiting on to another agent profile to review it"
                )
            }
            Self::NoHost => "launching a reviewer works inside Herdr or Rex".to_string(),
            Self::NotDispatched => format!("T{number} has no dispatch worktree yet"),
            Self::Cleaned => format!("T{number}'s worktree was cleaned up"),
            Self::OtherHost(host) => other_host(*host, "launch a reviewer"),
            Self::WorktreeMissing(path) => format!("T{number}'s worktree {path} is missing"),
            Self::WorkspaceGone(reason) => reason.clone(),
            Self::AlreadyRunning(label) => format!("reviewer {label} is already running"),
            Self::Starting(label) => {
                format!(
                    "reviewer {label} is still starting; wait a moment or close the pane to relaunch"
                )
            }
            Self::CloseToRelaunch(label) => {
                format!("reviewer pane {label} is still open; close it to relaunch")
            }
            Self::PaneMoved(label) => {
                format!(
                    "reviewer pane {label} is not in the worktree (or its cwd is unknown); close it to relaunch"
                )
            }
            Self::UnsupportedPlatform(reason)
            | Self::UnsafeStateDir(reason)
            | Self::AgentConfig(reason)
            | Self::Host(reason) => reason.clone(),
        }
    }
}

impl From<DispatchError> for ReviewLaunchError {
    fn from(error: DispatchError) -> Self {
        match error {
            DispatchError::UnsupportedPlatform(reason) => Self::UnsupportedPlatform(reason),
            DispatchError::UnsafeStateDir(reason) => Self::UnsafeStateDir(reason),
            DispatchError::AgentConfig(reason) => Self::AgentConfig(reason),
            other => Self::Host(other.to_string()),
        }
    }
}

impl From<RootPaneError> for ReviewLaunchError {
    fn from(error: RootPaneError) -> Self {
        match error {
            RootPaneError::WorkspaceGone(reason) => Self::WorkspaceGone(reason),
            RootPaneError::Failed(reason) => Self::Host(reason),
        }
    }
}

/// Handle for a reviewer launch running off the board's event loop.
#[derive(Debug, Clone, Default)]
pub struct ReviewLaunchJob(Arc<Mutex<Option<Result<ReviewLaunch, ReviewLaunchError>>>>);

impl ReviewLaunchJob {
    pub fn finish(&self, result: Result<ReviewLaunch, ReviewLaunchError>) {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
    }

    pub fn take(&self) -> Option<Result<ReviewLaunch, ReviewLaunchError>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }
}

/// Check non-IO preconditions for launching a reviewer for `task`.
///
/// The worktree existence check runs inside [`launch_reviewer_with_host`] so the board's event
/// loop never touches disk before handing off to the background worker.
pub fn check_review_launch(
    task: &Task,
    profiles: &AgentProfiles,
    project_archived: bool,
    host_kind: HostKind,
) -> Result<EligibleReview, ReviewLaunchError> {
    if task.soft_deleted {
        return Err(ReviewLaunchError::SoftDeleted);
    }
    if task.archived || project_archived {
        return Err(ReviewLaunchError::Archived);
    }
    if task.status != HumanStatus::Review {
        return Err(ReviewLaunchError::NotInReview);
    }
    let Some(round) = task.block.as_ref().filter(|block| block.is_review()) else {
        return Err(ReviewLaunchError::NotInReview);
    };
    let BlockOn::Agent(reviewer) = &round.on else {
        return Err(ReviewLaunchError::NotAnAgent(round.on.label()));
    };
    let Some(profile) = profiles.get(reviewer) else {
        return Err(ReviewLaunchError::UnknownAgent(reviewer.clone()));
    };
    if task.agent_assignee() == Some(reviewer.as_str()) {
        return Err(ReviewLaunchError::SameAsBuilder(reviewer.clone()));
    }
    if !host_kind.is_hosted() {
        return Err(ReviewLaunchError::NoHost);
    }
    let Some(record) = task.dispatch.as_ref() else {
        return Err(ReviewLaunchError::NotDispatched);
    };
    if record.cleaned {
        return Err(ReviewLaunchError::Cleaned);
    }
    if owned_elsewhere(record, host_kind) {
        return Err(ReviewLaunchError::OtherHost(record.host));
    }
    if record.env.is_some() {
        return Err(ReviewLaunchError::Host(
            "the task's worktree is on another machine; launch the reviewer there by hand".into(),
        ));
    }
    let number = task
        .number
        .ok_or_else(|| ReviewLaunchError::Host("task has no number".into()))?;
    let builder_agent = task
        .agent_assignee()
        .map(|assignee| agent_name(number, assignee));
    Ok(EligibleReview {
        number,
        reviewer: reviewer.clone(),
        profile: profile.clone(),
        record: record.clone(),
        builder_agent,
    })
}

/// Who the reviewer should hand the round back to (`tsk edit <n> --on <on>`).
/// Calls `profiles.project` (which may canonicalize paths), so only run off the event loop.
fn review_hand_back_on(project: Option<&Path>, profiles: &AgentProfiles, reviewer: &str) -> String {
    let project_settings = project.and_then(|project| profiles.project(project));
    // Prevent an infinite self-handback loop when the project's review_on names this reviewer.
    match project_settings {
        Some(settings) if settings.review_on.as_deref() == Some(reviewer) => {
            crate::domain::OWNER.to_string()
        }
        Some(settings) => settings.on().to_string(),
        None => crate::domain::OWNER.to_string(),
    }
}

/// Launch the waiting-on agent profile as an independent reviewer without mutating `tsk.json`.
/// `project` is the directory of the task's project on this machine.
pub fn launch_reviewer_with_host(
    task: &Task,
    profiles: &AgentProfiles,
    project: Option<&Path>,
    project_archived: bool,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Result<ReviewLaunch, ReviewLaunchError> {
    let eligible = check_review_launch(task, profiles, project_archived, host_kind)?;
    let worktree = Path::new(&eligible.record.worktree);
    if !worktree.is_dir() {
        return Err(ReviewLaunchError::WorktreeMissing(
            eligible.record.worktree.clone(),
        ));
    }
    if let Some(project) = project {
        host.confirm_branch(project, &eligible.record)
            .map_err(ReviewLaunchError::Host)?;
    }
    let platform = host.platform();
    let label = review_label(eligible.number, &eligible.reviewer);
    let launcher_key = review_launcher_key(&eligible.record.session, &eligible.reviewer);
    let base = review_base(&eligible.record);
    let steps = rendered_steps(task);
    let artifacts = rendered_artifacts(task);
    let hand_back_on = review_hand_back_on(project, profiles, &eligible.reviewer);
    let template = review_prompt_template(base.is_some());
    let mut rendered = eligible.profile.render_with_prompt(
        &template,
        &RenderContext {
            number: eligible.number,
            title: &task.title,
            notes: task.notes.as_deref().unwrap_or_default(),
            steps: &steps,
            artifacts: &artifacts,
            worktree: &eligible.record.worktree,
            branch: &eligible.record.branch,
            base: base.unwrap_or_default(),
        },
        &hand_back_on,
    );
    if platform == HostPlatform::Windows {
        // Strip case-insensitive aliases (e.g. `tsk_agent`) so nothing overwrites `TSK_AGENT`.
        rendered
            .env
            .retain(|key, _| !key.eq_ignore_ascii_case(crate::domain::AGENT_ENV));
    }
    rendered.env.insert(
        crate::domain::AGENT_ENV.to_string(),
        eligible.reviewer.clone(),
    );

    // Validate platform, launcher path, and program before touching any pane or writing files.
    let powershell = if platform == HostPlatform::Windows {
        let powershell = host
            .powershell_path()
            .map_err(ReviewLaunchError::UnsupportedPlatform)?;
        let launcher = host
            .launcher_path(&launcher_key)
            .map_err(ReviewLaunchError::Host)?;
        powershell_launch_line(&powershell, &launcher)?;
        if let Some(program) = eligible
            .profile
            .command
            .first()
            .filter(|name| !name.contains('{'))
        {
            if let Some(batch) = host.batch_only_program(program, &rendered.env) {
                return Err(ReviewLaunchError::AgentConfig(
                    crate::agents::batch_only_refusal(program, &batch),
                ));
            }
        }
        Some(powershell)
    } else {
        let launcher = host
            .launcher_path(&launcher_key)
            .map_err(ReviewLaunchError::Host)?;
        sh_launch_line(&launcher)?;
        if let Some(refusal) = crate::agents::unix_env_refusal(&rendered.env) {
            return Err(ReviewLaunchError::AgentConfig(refusal));
        }
        None
    };

    // Snapshot pending state BEFORE inspecting the pane to seal the TOCTOU window where the
    // launcher deletes itself and starts the agent while `labelled_review_pane` runs.
    let pending_before = host.launcher_pending(&launcher_key);
    let existing = host.labelled_review_pane(&eligible.record.session, &label)?;
    match existing {
        Some(ReviewPane {
            state: ReviewPaneState::Busy,
            ..
        }) => Err(ReviewLaunchError::AlreadyRunning(label)),
        Some(ReviewPane {
            state: ReviewPaneState::Unconfirmed,
            ..
        }) => Err(ReviewLaunchError::CloseToRelaunch(label)),
        Some(ReviewPane {
            pane_id,
            state: ReviewPaneState::Shell { cwd },
        }) => {
            if pending_before || host.launcher_pending(&launcher_key) {
                return Err(ReviewLaunchError::Starting(label));
            }
            if !cwd
                .as_deref()
                .is_some_and(|dir| same_worktree_dir(dir, worktree, platform))
            {
                return Err(ReviewLaunchError::PaneMoved(label));
            }
            let line = write_review_launch_line(
                host,
                platform,
                powershell.as_deref(),
                &launcher_key,
                &rendered,
            )?;
            if let Err(error) = host.run_in_pane(&pane_id, &line) {
                host.remove_launcher(&launcher_key);
                return Err(ReviewLaunchError::Host(error));
            }
            let naming = (!host.launches_as_command()).then(|| AgentNaming {
                pane_id: pane_id.clone(),
                name: label.clone(),
            });
            Ok(ReviewLaunch {
                reviewer: eligible.reviewer,
                label,
                pane_id,
                naming,
                reused: true,
                warning: None,
            })
        }
        Some(ReviewPane {
            pane_id,
            state: ReviewPaneState::Exited,
        }) => {
            let command = write_review_launch_command(
                host,
                platform,
                powershell.as_deref(),
                &launcher_key,
                &rendered,
            )?;
            match host.replace_agent_pane(&pane_id, &label, worktree, &command) {
                Ok((new_pane, warning)) => Ok(ReviewLaunch {
                    reviewer: eligible.reviewer,
                    label,
                    pane_id: new_pane,
                    naming: None,
                    reused: true,
                    warning,
                }),
                Err(error) => {
                    host.remove_launcher(&launcher_key);
                    Err(ReviewLaunchError::Host(error))
                }
            }
        }
        None if host.launches_as_command() => {
            let command = write_review_launch_command(
                host,
                platform,
                powershell.as_deref(),
                &launcher_key,
                &rendered,
            )?;
            match host.open_review_pane_beside(
                &eligible.record.session,
                eligible.builder_agent.as_deref(),
                &label,
                worktree,
                Some(&command),
            ) {
                Ok(pane_id) => Ok(ReviewLaunch {
                    reviewer: eligible.reviewer,
                    label,
                    pane_id,
                    naming: None,
                    reused: false,
                    warning: None,
                }),
                Err(error) => {
                    host.remove_launcher(&launcher_key);
                    Err(error.into())
                }
            }
        }
        None => {
            let pane_id = host.open_review_pane_beside(
                &eligible.record.session,
                eligible.builder_agent.as_deref(),
                &label,
                worktree,
                None,
            )?;
            let line = match write_review_launch_line(
                host,
                platform,
                powershell.as_deref(),
                &launcher_key,
                &rendered,
            ) {
                Ok(line) => line,
                Err(error) => {
                    let _ = host.close_review_pane(&pane_id);
                    return Err(error);
                }
            };
            if let Err(error) = host.run_in_pane(&pane_id, &line) {
                host.remove_launcher(&launcher_key);
                let _ = host.close_review_pane(&pane_id);
                return Err(ReviewLaunchError::Host(error));
            }
            Ok(ReviewLaunch {
                reviewer: eligible.reviewer,
                label: label.clone(),
                pane_id: pane_id.clone(),
                naming: Some(AgentNaming {
                    pane_id,
                    name: label,
                }),
                reused: false,
                warning: None,
            })
        }
    }
}

fn review_base(record: &Dispatch) -> Option<&str> {
    record
        .base_ref
        .as_deref()
        .filter(|raw| !raw.trim().is_empty())
        .or(record.base.as_deref())
        .map(|raw| {
            raw.strip_prefix("refs/heads/")
                .or_else(|| raw.strip_prefix("refs/remotes/"))
                .unwrap_or(raw)
                .trim()
        })
        .filter(|base| !base.is_empty())
}

pub(super) fn same_worktree_dir(dir: &Path, worktree: &Path, platform: HostPlatform) -> bool {
    same_worktree_dir_on(dir, worktree, platform == HostPlatform::Windows)
}

pub(super) fn same_worktree_dir_on(dir: &Path, worktree: &Path, windows: bool) -> bool {
    let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let (dir, worktree) = (canonical(dir), canonical(worktree));
    if windows {
        normalize_windows_path(&dir.to_string_lossy())
            == normalize_windows_path(&worktree.to_string_lossy())
    } else {
        dir == worktree
    }
}

fn write_review_script(
    host: &mut impl DispatchHost,
    platform: HostPlatform,
    launcher_key: &str,
    rendered: &crate::agents::RenderedLaunch,
) -> Result<PathBuf, ReviewLaunchError> {
    let script = match platform {
        HostPlatform::Unix => {
            let launcher = host
                .launcher_path(launcher_key)
                .map_err(ReviewLaunchError::Host)?;
            rendered.shell_script(&launcher.to_string_lossy())
        }
        HostPlatform::Windows => rendered.powershell_script(),
    };
    host.write_launcher(launcher_key, &script).map_err(|error| {
        host.remove_launcher(launcher_key);
        ReviewLaunchError::Host(error)
    })
}

fn write_review_launch_line(
    host: &mut impl DispatchHost,
    platform: HostPlatform,
    powershell: Option<&Path>,
    launcher_key: &str,
    rendered: &crate::agents::RenderedLaunch,
) -> Result<String, ReviewLaunchError> {
    let launcher = write_review_script(host, platform, launcher_key, rendered)?;
    let line = match platform {
        HostPlatform::Unix => sh_launch_line(&launcher),
        HostPlatform::Windows => {
            let powershell = powershell.expect("checked before launch");
            powershell_launch_line(powershell, &launcher)
        }
    };
    line.map_err(|error| {
        host.remove_launcher(launcher_key);
        error.into()
    })
}

fn write_review_launch_command(
    host: &mut impl DispatchHost,
    platform: HostPlatform,
    powershell: Option<&Path>,
    launcher_key: &str,
    rendered: &crate::agents::RenderedLaunch,
) -> Result<Vec<String>, ReviewLaunchError> {
    let launcher = write_review_script(host, platform, launcher_key, rendered)?;
    Ok(match platform {
        HostPlatform::Unix => vec![
            "/bin/sh".to_string(),
            launcher.to_string_lossy().into_owned(),
        ],
        HostPlatform::Windows => {
            let powershell = powershell.expect("checked before launch");
            vec![
                powershell.to_string_lossy().into_owned(),
                "-NoProfile".to_string(),
                "-ExecutionPolicy".to_string(),
                "Bypass".to_string(),
                "-File".to_string(),
                launcher.to_string_lossy().into_owned(),
            ]
        }
    })
}
