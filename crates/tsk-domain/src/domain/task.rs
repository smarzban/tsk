//! Task model and lifecycle commands.
//!
//! Human status remains the source of truth.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::artifact::{attach, ArtifactDraft};
use super::DomainIndex;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::env::{Admission, OperationId};
use super::project::{CheckoutChange, ProjectIntent};
use super::{
    block_text, current_actor, Artifact, ArtifactError, Block, BlockDraft, BlockField, BlockKey,
    BlockKind, BlockOn, BlockPatch, CheckState, Checkout, CleanupOutcome, EditedField, EnvId,
    EnvRecord, EventDetail, ProjectOrigin, ProjectRecord, ProvenanceOrigin, Reply,
    RepositoryOrigin, Resolution, ReviewDraft, ReviewPatch, TaskEvent, TaskEventKind, UndoEntry,
    UNDO_CAP,
};
use crate::scope::{
    is_local_project_path, is_neutral_project_key, neutral_project_key, parse_remote_project_key,
    paths_equivalent, remote_project_key,
};

/// Human-facing task progress. Source of truth for board state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HumanStatus {
    Open,
    Ready,
    Started,
    Blocked,
    Review,
    Done,
}

/// Where a task belongs: global or a project identified by stable path scope key. The key is a
/// local path, for a project that is only on another machine a
/// [remote key](crate::scope::remote_project_key), or for one that belongs to no one machine a
/// [neutral key](crate::scope::neutral_project_key).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskScope {
    Global,
    Project { path: String },
}

/// One step in a task's flat, ordered steps collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    /// Stable identity, addressable by id prefix like a task.
    pub id: Uuid,
    /// One line of text, trimmed at the boundaries.
    pub text: String,
    pub done: bool,
}

/// Marks a human-only notice row. A notice never receives a `T` number; the board
/// paints it as `N{number}` and the CLI never lists or addresses it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Notice {
    /// Stable catalog key the seeder uses to recognise a notice it already delivered.
    pub catalog_id: String,
    /// Board-only public id. Absent until the locked persistence boundary assigns it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
}

/// The terminal host a dispatch launched its agent in. Only that host can ask after the
/// agent, relaunch it, deliver replies to it, or clean up its workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentHost {
    /// A Herdr workspace.
    Herdr,
    /// A Rex tab (or, for a dispatch from before tabs, a whole Rex session).
    Rex,
}

impl AgentHost {
    /// The host a setting names: `herdr` or `rex`, as the store spells them.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "herdr" => Some(Self::Herdr),
            "rex" => Some(Self::Rex),
            _ => None,
        }
    }

    /// The word [`Self::parse`] reads.
    pub fn key(self) -> &'static str {
        match self {
            Self::Herdr => "herdr",
            Self::Rex => "rex",
        }
    }

    /// The host of a record from before the host field (store v6, and the dev formats v7..=v15), from its
    /// `herdr_workspace_id`: Rex dev builds stored a Rex session (`session:…`) or a session
    /// still opening (`rex-pending:…`) there; anything else is a Herdr workspace.
    pub fn of_legacy_id(id: &str) -> Self {
        if id.starts_with("session:") || id.starts_with("rex-pending:") {
            Self::Rex
        } else {
            Self::Herdr
        }
    }

    /// What users call the place an agent of this host runs: a Herdr `workspace` or a Rex
    /// `tab`.
    pub fn noun(self) -> &'static str {
        match self {
            Self::Herdr => "workspace",
            Self::Rex => "tab",
        }
    }

    /// [`Self::noun`] for a recorded workspace or tab id. A bare Rex session id is a dispatch
    /// from before tabs, which had a session of its own.
    pub fn noun_of(id: &str) -> &'static str {
        if id.starts_with("session:") && !id.contains('/') {
            return "session";
        }
        Self::of_legacy_id(id).noun()
    }

    /// The host's name as users see it: `Herdr` or `Rex`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Herdr => "Herdr",
            Self::Rex => "Rex",
        }
    }
}

/// One durable record of an agent launch for a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "DispatchWire")]
pub struct Dispatch {
    /// Fully rendered profile argv, retained for inspection after launch.
    pub argv: Vec<String>,
    pub worktree: String,
    pub branch: String,
    /// Branch or commit the dispatch branch was created from. Older v6 records omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Exact branch namespace, preserved across subsequent remote configuration changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    /// Commit resolved from `base` when the dispatch worktree was created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    /// Exact fetch remote, retained so overlapping remote names cannot change provenance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_remote: Option<String>,
    /// The host the agent was launched in.
    pub host: AgentHost,
    /// The host's handle for the agent's home: a Herdr workspace id, or a Rex session id.
    pub session: String,
    #[serde(with = "super::time_serde")]
    pub at: SystemTime,
    /// The recorded worktree has been removed or was already missing. The record stays
    /// available for inspection and a deliberate relaunch.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cleaned: bool,
    /// The environment the agent was launched on; `None` is the board's own machine. Fixed at
    /// launch, whatever the task's own `env` becomes later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<EnvId>,
    /// The launch request this record answers, so a request sent twice launches once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<Uuid>,
}

/// What a [`Dispatch`] reads from. A record from before the host field (store v6, and the
/// dev formats v7..=v15) has no `host` and keeps its `session` under `herdr_workspace_id`.
/// Trash lines from then never pass through the store migration, and a dispatch dev v7
/// store opens with no transform, so the record itself reads them, deciding the host as the migration does
/// ([`AgentHost::of_legacy_id`]).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DispatchWire {
    argv: Vec<String>,
    worktree: String,
    branch: String,
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    base_ref: Option<String>,
    #[serde(default)]
    base_commit: Option<String>,
    #[serde(default)]
    base_remote: Option<String>,
    #[serde(default)]
    host: Option<AgentHost>,
    #[serde(alias = "herdr_workspace_id")]
    session: String,
    #[serde(with = "super::time_serde")]
    at: SystemTime,
    #[serde(default)]
    cleaned: bool,
    #[serde(default)]
    env: Option<EnvId>,
    #[serde(default)]
    operation_id: Option<Uuid>,
}

impl From<DispatchWire> for Dispatch {
    fn from(wire: DispatchWire) -> Self {
        Self {
            host: wire
                .host
                .unwrap_or_else(|| AgentHost::of_legacy_id(&wire.session)),
            argv: wire.argv,
            worktree: wire.worktree,
            branch: wire.branch,
            base: wire.base,
            base_ref: wire.base_ref,
            base_commit: wire.base_commit,
            base_remote: wire.base_remote,
            session: wire.session,
            at: wire.at,
            cleaned: wire.cleaned,
            env: wire.env,
            operation_id: wire.operation_id,
        }
    }
}

/// One unit of intended work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub id: Uuid,
    /// Store-global human task number. Absent until the locked persistence boundary assigns it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
    /// Present on notice rows only; such a task has no `number`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<Notice>,
    /// Opaque semantic revision used to guard concurrent operations.
    pub revision: Uuid,
    /// Revision observed before an in-memory mutation. It is transient save intent carried to
    /// the locked store merge, never retained after a successful durable write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_base_revision: Option<Uuid>,
    pub title: String,
    pub notes: Option<String>,
    /// Optional normalized thread name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    /// Optional normalized assignee name: an agent profile, `you`, or a person's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    /// What `assignee` names, fixed when it was assigned: an agent profile (a start dispatches
    /// it) or a person (a start only sets started). Agent while unassigned.
    #[serde(default, skip_serializing_if = "AssigneeKind::is_agent")]
    pub assignee_kind: AssigneeKind,
    /// Optional explicit branch from which this task should be dispatched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The environment this task is meant to run on. `None` leaves the choice to its project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<EnvId>,
    /// Optional due date: a calendar day written `YYYY-MM-DD`, checked by [`parse_due`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    /// Last successful dispatch. Status changes never alter this record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch: Option<Dispatch>,
    /// Store-global numbers of the tasks this one runs after, in the order they were added.
    /// The task waits while any of them is not done.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<u64>,
    /// Prerequisites named by id because the board had not numbered them yet. A save moves each
    /// to `after` once its task is on the board; one that is not there yet is waited on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after_ids: Vec<Uuid>,
    pub status: HumanStatus,
    /// The open record: a block while the task is `blocked`, a review round while it is
    /// `review`. A task from an older store may have none; it reads as on you with no reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block: Option<Block>,
    /// Closed blocks and review rounds, oldest first. Read-only history.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub past_blocks: Vec<Block>,
    pub scope: TaskScope,
    pub provenance: ProvenanceOrigin,
    /// Append-only domain event history.
    pub history: Vec<TaskEvent>,
    /// Flat, ordered steps. Only an explicit insert or move changes a step's position.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<Step>,
    /// Named references, in the order they were attached. They outlive the block or review
    /// round they came with.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<Artifact>,
    pub soft_deleted: bool,
    /// Kept, off the radar: hidden from every working lens, visible only in the
    /// archived group of the done drawer. Human status is independent of it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    #[serde(with = "super::time_serde")]
    pub created_at: SystemTime,
    #[serde(with = "super::time_serde")]
    pub updated_at: SystemTime,
}

/// What an assignee name stands for. Decided once, when the task is assigned, and never
/// re-derived from `config.toml`: a removed profile's name stays an agent, so its start still
/// refuses instead of silently starting without a launch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssigneeKind {
    /// An agent profile: starting the task dispatches it.
    #[default]
    Agent,
    /// You (stored as `you`) or a named person: starting the task only sets started.
    Person,
}

impl AssigneeKind {
    pub fn is_agent(&self) -> bool {
        *self == AssigneeKind::Agent
    }

    /// The JSON spelling: `agent` or `person`.
    pub fn name(self) -> &'static str {
        match self {
            AssigneeKind::Agent => "agent",
            AssigneeKind::Person => "person",
        }
    }
}

/// A resolved assignee: the stored name and what it stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignee {
    pub name: String,
    pub kind: AssigneeKind,
}

impl Assignee {
    /// An agent profile, by its exact name.
    pub fn agent(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind: AssigneeKind::Agent,
        }
    }

    /// A person, by their normalized name.
    pub fn person(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind: AssigneeKind::Person,
        }
    }

    /// You, the board's owner.
    pub fn you() -> Self {
        Self::person(super::OWNER)
    }

    pub fn is_person(&self) -> bool {
        self.kind == AssigneeKind::Person
    }
}

/// Read a typed assignee by the name rule: `you`, `me`, or your configured name is you; a name
/// `is_profile` accepts, with or without `@`, is that agent; any other name is a person. Names
/// follow the thread-name rules and are stored lowercase.
pub fn resolve_assignee(
    input: &str,
    is_profile: impl Fn(&str) -> bool,
) -> Result<Assignee, super::ThreadError> {
    let input = input.trim();
    let name = input.strip_prefix('@').unwrap_or(input);
    if !name.is_empty() && super::is_owner_alias(name) {
        return Ok(Assignee::you());
    }
    let name = super::normalize_thread(name)?;
    Ok(if is_profile(&name) {
        Assignee::agent(name)
    } else {
        Assignee::person(name)
    })
}

/// A bare name is an agent profile, as every assignee was before people could be assigned.
impl From<&str> for Assignee {
    fn from(name: &str) -> Self {
        Self::agent(name)
    }
}

impl From<String> for Assignee {
    fn from(name: String) -> Self {
        Self::agent(name)
    }
}

impl Task {
    /// The assignee with its kind, if any.
    pub fn assigned(&self) -> Option<Assignee> {
        self.assignee.as_ref().map(|name| Assignee {
            name: name.clone(),
            kind: self.assignee_kind,
        })
    }

    /// The assignee's name when it is an agent profile: the agent a start dispatches and
    /// replies go to. `None` when unassigned or assigned to a person.
    pub fn agent_assignee(&self) -> Option<&str> {
        self.assignee
            .as_deref()
            .filter(|_| self.assignee_kind == AssigneeKind::Agent)
    }

    fn set_assigned(&mut self, assignee: Option<Assignee>) {
        match assignee {
            Some(Assignee { name, kind }) => {
                self.assignee = Some(name);
                self.assignee_kind = kind;
            }
            None => {
                self.assignee = None;
                self.assignee_kind = AssigneeKind::Agent;
            }
        }
    }
}

/// Domain command failures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomainError {
    /// Title was empty or whitespace-only after trim.
    EmptyTitle,
    /// No task with this id exists in the domain state.
    UnknownId(Uuid),
    /// Command refused because the task is soft-deleted.
    SoftDeleted(Uuid),
    /// Undo target changed after the undoable action was recorded.
    StaleUndo(Uuid),
    /// Step text was empty or whitespace-only after trim.
    EmptyStepText,
    /// No step with this id exists on the task.
    UnknownStep(Uuid),
    /// No project record exists and no task carries this project scope path.
    UnknownProject(String),
    /// Block or reply text is longer than [`super::BLOCK_TEXT_MAX`] bytes.
    TextTooLong(BlockField),
    /// The task has no open block to reply to or edit.
    NotBlocked(Uuid),
    /// No reply at this index, or it is not the owner's to change.
    UnknownReply(usize),
    /// Reply text was empty or whitespace-only after trim.
    EmptyReply,
    /// The task already has an open block; edit it instead.
    AlreadyBlocked(Uuid),
    /// The task has no open review round.
    NotInReview(Uuid),
    /// No check at this index on the open review round.
    UnknownCheck(usize),
    /// A task cannot run after itself.
    AfterSelf(u64),
    /// No live task carries this number (unknown, deleted, or a notice).
    AfterUnknown(u64),
    /// The prerequisite is already done.
    AfterDone(u64),
    /// `waiting` already runs after `prerequisite`, directly or through other tasks.
    AfterLoop { waiting: u64, prerequisite: u64 },
    /// The same between two tasks named by id: `prerequisite` runs after `id`, or is it.
    AfterIdLoop { id: Uuid, prerequisite: Uuid },
    /// Another project already carries this title.
    ProjectTitleTaken { title: String, path: String },
    /// A project title holds a control character or a path separator, reads as the desk,
    /// or is longer than [`PROJECT_TITLE_MAX`] characters; the reason.
    ProjectTitleInvalid(&'static str),
    /// The project's title changed since the undoable title change.
    StaleProjectUndo(String),
    /// A due date that is not a real `YYYY-MM-DD` day.
    InvalidDue(super::DueError),
    /// An artifact target, label, or position that is refused.
    Artifact(ArtifactError),
    /// Command refused because the row is a notice, not a task.
    NoticeTask(Uuid),
    /// No environment is registered under this id.
    UnknownEnvironment(EnvId),
    /// An environment name that breaks the thread-name rules.
    InvalidEnvironmentName(super::ThreadError),
    /// The task's dispatch is not cleaned up yet, so where it runs cannot change.
    ActiveDispatch(Uuid),
    /// A checkout path that is not absolute or holds a control character.
    InvalidCheckout,
    /// A project of an imported store whose path is not absolute, so nothing here can name it.
    UnmappedProject(String),
    /// Another project is already at that path on the environment.
    CheckoutTaken {
        path: String,
        /// The key of the project there.
        project: String,
    },
}

impl std::fmt::Display for DomainError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DomainError::EmptyTitle => write!(f, "title must be non-empty after trim"),
            DomainError::UnknownId(id) => write!(f, "unknown task id {id}"),
            DomainError::SoftDeleted(id) => write!(f, "task {id} is soft-deleted"),
            DomainError::StaleUndo(id) => {
                write!(f, "task {id} changed since the undoable action")
            }
            DomainError::EmptyStepText => write!(f, "step text must be non-empty after trim"),
            DomainError::UnknownStep(id) => write!(f, "unknown step id {id}"),
            DomainError::UnknownProject(path) => write!(f, "unknown project {path}"),
            DomainError::TextTooLong(field) => write!(
                f,
                "{} is longer than {} bytes",
                field.name(),
                super::BLOCK_TEXT_MAX
            ),
            DomainError::NotBlocked(id) => write!(f, "task {id} is not blocked"),
            DomainError::UnknownReply(index) => write!(f, "no reply {index} of yours"),
            DomainError::EmptyReply => write!(f, "reply must be non-empty after trim"),
            DomainError::AlreadyBlocked(id) => write!(f, "task {id} already has an open block"),
            DomainError::NotInReview(id) => write!(f, "task {id} is not in review"),
            DomainError::UnknownCheck(index) => write!(f, "no check {index}"),
            DomainError::AfterSelf(number) => write!(f, "T{number} cannot run after itself"),
            DomainError::AfterUnknown(number) => write!(f, "T{number} is not on the board"),
            DomainError::AfterDone(number) => write!(f, "T{number} is already done"),
            DomainError::AfterLoop {
                waiting,
                prerequisite,
            } => write!(f, "T{waiting} already runs after T{prerequisite}"),
            DomainError::AfterIdLoop { id, prerequisite } => {
                write!(f, "task {prerequisite} already runs after {id}")
            }
            DomainError::ProjectTitleTaken { title, path } => {
                write!(f, "title {title} is used by {path}")
            }
            DomainError::ProjectTitleInvalid(reason) => f.write_str(reason),
            DomainError::StaleProjectUndo(path) => {
                write!(f, "project {path} changed since the title change")
            }
            DomainError::InvalidDue(error) => write!(f, "{error}"),
            DomainError::Artifact(error) => write!(f, "{error}"),
            DomainError::NoticeTask(id) => write!(f, "{id} is a notice, not a task"),
            DomainError::UnknownEnvironment(env) => write!(f, "unknown environment {env}"),
            DomainError::InvalidEnvironmentName(error) => f.write_str(
                &super::thread_refusal_message(error.clone()).replacen("thread", "environment", 1),
            ),
            DomainError::ActiveDispatch(_) => f.write_str(ACTIVE_DISPATCH),
            DomainError::InvalidCheckout => {
                write!(
                    f,
                    "a checkout is an absolute path with no control characters"
                )
            }
            DomainError::UnmappedProject(path) => {
                write!(f, "project {path} there has no absolute path")
            }
            DomainError::CheckoutTaken { path, project } => {
                write!(f, "{path} there is already the project {project}")
            }
        }
    }
}

impl std::error::Error for DomainError {}

/// Why a task whose dispatch is not cleaned up yet cannot be sent elsewhere.
pub const ACTIVE_DISPATCH: &str =
    "clean up the active dispatch before changing where this task runs";

/// Where a task runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetEnv {
    /// The board's own machine.
    Local,
    Remote(EnvId),
    /// Its project is only on other machines, on more than one of them, and nothing says which.
    Ambiguous(Vec<EnvId>),
}

impl From<Option<EnvId>> for TargetEnv {
    fn from(env: Option<EnvId>) -> Self {
        env.map_or(Self::Local, Self::Remote)
    }
}

/// Why a word names no environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvironmentWordError {
    Unknown,
    /// Two environments have that name.
    Ambiguous,
}

/// Keep the open record in step with a status change: entering `blocked` opens an empty
/// block and entering `review` an empty review round when none of that kind is open; a record
/// of any other kind closes into `past_blocks`.
pub(super) fn sync_block_with_status(task: &mut Task, at: SystemTime, by: &str) {
    let want = BlockKind::for_status(task.status);
    if task
        .block
        .as_ref()
        .is_some_and(|block| Some(block.kind) != want)
    {
        close_record(task, at, by);
    }
    if task.block.is_none() {
        match want {
            Some(BlockKind::Blocked) => {
                task.block = Some(Block::open(BlockDraft::default(), by, at));
            }
            Some(BlockKind::Review) => {
                task.block = Some(Block::open_review(
                    ReviewDraft::default(),
                    by,
                    at,
                    next_round(task),
                ));
            }
            None => {}
        }
    }
}

/// Close the open record into `past_blocks`. A review round closed by a start was sent back,
/// one closed by done was approved.
fn close_record(task: &mut Task, at: SystemTime, by: &str) {
    if let Some(mut block) = task.block.take() {
        block.closed_at = Some(at);
        block.closed_by = Some(by.to_string());
        if block.is_review() {
            block.resolution = match task.status {
                HumanStatus::Started => Some(Resolution::SentBack),
                HumanStatus::Done => Some(Resolution::Approved),
                _ => None,
            };
        }
        task.past_blocks.push(block);
    }
}

/// What an agent said as it handed a task back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandBack {
    Blocked(BlockDraft),
    Review(ReviewDraft),
}

/// The number of the next review round: one past the last closed round.
fn next_round(task: &Task) -> u32 {
    task.past_blocks
        .iter()
        .filter(|block| block.is_review())
        .map(|block| block.round)
        .max()
        .unwrap_or(0)
        + 1
}

/// Reopen the last closed record when going back to the status that kept it open, so an undo
/// restores the block or review round rather than an empty one.
fn reopen_last_record(task: &mut Task, previous: HumanStatus) {
    let Some(kind) = BlockKind::for_status(previous) else {
        return;
    };
    if task.block.is_some() || task.past_blocks.last().map(|block| block.kind) != Some(kind) {
        return;
    }
    if let Some(mut block) = task.past_blocks.pop() {
        block.closed_at = None;
        block.closed_by = None;
        block.resolution = None;
        task.block = Some(block);
    }
}

/// Attach `artifacts` to a task whose block or review round just opened (in the revision that
/// opened it), and return the undo leaves that reverse the opening and the attaching.
fn opened_record_undo(
    task: &mut Task,
    previous: HumanStatus,
    artifacts: &[ArtifactDraft],
    by: &str,
    at: SystemTime,
) -> Vec<UndoEntry> {
    let expected_revision = task.revision;
    let mut entries = vec![UndoEntry::Block {
        id: task.id,
        previous,
        expected_revision,
    }];
    let round = task.block.as_ref().map_or(0, |block| block.round);
    let earlier = task.artifacts.clone();
    let events = attach(task, artifacts, round, by, at);
    if !events.is_empty() {
        task.history.extend(events);
        entries.push(UndoEntry::Artifacts {
            id: task.id,
            previous: earlier,
            expected_revision,
        });
    }
    entries
}

fn record_mutation(task: &mut Task, kind: TaskEventKind) {
    record_mutation_at(task, kind, SystemTime::now());
}

fn record_mutation_at(task: &mut Task, kind: TaskEventKind, at: SystemTime) {
    record_event(task, kind, at, None, None);
}

/// Record one mutation: a new revision and an event by `by`, or by this thread's actor.
pub(super) fn record_event(
    task: &mut Task,
    kind: TaskEventKind,
    at: SystemTime,
    by: Option<&str>,
    detail: Option<EventDetail>,
) {
    task.merge_base_revision = Some(task.revision);
    task.revision = Uuid::new_v4();
    task.updated_at = at;
    task.history.push(event(kind, at, by, detail));
}

/// One event by `by`, or by this thread's actor.
fn event(
    kind: TaskEventKind,
    at: SystemTime,
    by: Option<&str>,
    detail: Option<EventDetail>,
) -> TaskEvent {
    TaskEvent {
        kind,
        at,
        by: Some(by.map_or_else(current_actor, str::to_string)),
        detail,
    }
}

/// What one edit changes. A field left `None` keeps whatever the task holds when the edit
/// applies, so writers who change different fields all keep their change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskEdit {
    pub title: Option<String>,
    /// `Some(None)` clears the notes. The other optional fields read the same way.
    pub notes: Option<Option<String>>,
    pub scope: Option<TaskScope>,
    pub thread: Option<Option<String>>,
    pub assignee: Option<Option<Assignee>>,
    pub base: Option<Option<String>>,
    pub due: Option<Option<String>>,
    pub after: Option<Vec<u64>>,
    /// New text for existing steps.
    pub step_renames: Vec<(Uuid, String)>,
    pub step_removals: Vec<Uuid>,
    /// New steps, placed after `step_adds_after` when that step remains, else at the end.
    pub step_adds: Vec<String>,
    pub step_adds_after: Option<Uuid>,
}

impl TaskEdit {
    /// Whether the edit changes nothing.
    pub fn is_empty(&self) -> bool {
        let anchor = self.step_adds_after;
        *self
            == Self {
                step_adds_after: anchor,
                ..Self::default()
            }
    }
}

/// The task fields that differ between `before` and `after`.
fn edited_fields(before: &Task, after: &Task) -> Vec<EditedField> {
    let mut fields = Vec::new();
    if before.title != after.title {
        fields.push(EditedField::Title);
    }
    if before.notes != after.notes {
        fields.push(EditedField::Notes);
    }
    if before.thread != after.thread {
        fields.push(EditedField::Thread);
    }
    if before.scope != after.scope {
        fields.push(EditedField::Project);
    }
    if before.after != after.after || before.after_ids != after.after_ids {
        fields.push(EditedField::After);
    }
    if before.due != after.due {
        fields.push(EditedField::Due);
    }
    fields
}

/// Detail of an `edited` event, or none when no field changed text.
fn edited_detail(fields: Vec<EditedField>) -> Option<EventDetail> {
    Some(EventDetail {
        fields,
        ..EventDetail::default()
    })
}

/// Detail of an `assigned` event.
fn assigned_detail(assignee: &Option<String>) -> Option<EventDetail> {
    Some(EventDetail {
        assignee: assignee.clone(),
        ..EventDetail::default()
    })
}

/// Detail of an `on_set` event.
fn on_detail(from: &BlockOn, to: &BlockOn) -> Option<EventDetail> {
    Some(EventDetail {
        on_from: Some(from.clone()),
        on_to: Some(to.clone()),
        ..EventDetail::default()
    })
}

/// Detail of a `base_set` event.
fn base_detail(base: &Option<String>) -> Option<EventDetail> {
    Some(EventDetail {
        base: base.clone(),
        ..EventDetail::default()
    })
}

/// Detail of an `env_set` event.
fn env_detail(env: &Option<EnvId>) -> Option<EventDetail> {
    Some(EventDetail {
        env: env.clone(),
        ..EventDetail::default()
    })
}

/// Document version written by this binary.
pub const STORE_FORMAT_VERSION: u32 = 10;

fn default_next_notice_number() -> u64 {
    1
}

/// The longest project title, in characters.
pub const PROJECT_TITLE_MAX: usize = 80;

/// Why `title` (already normalised) cannot be a project title, if it cannot.
fn project_title_refusal(title: &str) -> Option<&'static str> {
    if title.chars().any(char::is_control) {
        Some("a project title cannot hold a control character")
    } else if title.chars().any(crate::scope::is_path_separator) {
        Some("a project title cannot hold a path separator")
    } else if ["desk", "global"].contains(&title.to_lowercase().as_str()) {
        Some("desk names the desk, not a project")
    } else if title.chars().count() > PROJECT_TITLE_MAX {
        Some("a project title is at most 80 characters")
    } else {
        None
    }
}

/// Normalise a project title: trimmed, inner whitespace runs collapsed to one space; empty
/// means no title.
pub fn normalize_project_title(title: &str) -> Option<String> {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    (!title.is_empty()).then_some(title)
}

/// A soft-deleted task older than this moves to `trash.jsonl` at the next save
/// even while its undo entry is still the top of the stack.
const TRASH_AFTER: Duration = Duration::from_secs(7 * 24 * 60 * 60);

impl Task {
    pub fn is_notice(&self) -> bool {
        self.notice.is_some()
    }

    /// The painted public id: `N{n}` for a numbered notice, `T{n}` for a numbered
    /// task, none until the persistence boundary assigns one.
    pub fn board_identifier(&self) -> Option<String> {
        match (&self.notice, self.number) {
            (Some(notice), _) => notice.number.map(|number| format!("N{number}")),
            (None, Some(number)) => Some(format!("T{number}")),
            (None, None) => None,
        }
    }

    /// The `at` of the last `soft_deleted` history event, if any.
    pub fn soft_deleted_at(&self) -> Option<SystemTime> {
        self.last_event_at(TaskEventKind::SoftDeleted)
    }

    /// The `at` of the task's most recent status change (`StatusSet`, `Completed`
    /// or `Reopened`), or `created_at` when no such event exists.
    pub fn status_changed_at(&self) -> SystemTime {
        self.history
            .iter()
            .rev()
            .find(|event| {
                matches!(
                    event.kind,
                    TaskEventKind::StatusSet | TaskEventKind::Completed | TaskEventKind::Reopened
                )
            })
            .map(|event| event.at)
            .unwrap_or(self.created_at)
    }

    /// The `at` of the last history event of `kind`, if any.
    pub(crate) fn last_event_at(&self, kind: TaskEventKind) -> Option<SystemTime> {
        self.history
            .iter()
            .rev()
            .find(|event| event.kind == kind)
            .map(|event| event.at)
    }
}

/// Identity of the live document on disk, cheap to stat.
///
/// Every save renames a fresh temp file over the live one, so its filesystem identity changes
/// on every replace: two saves inside one mtime tick with equal length stay distinguishable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(unix)]
pub struct StoreSignature {
    pub dev: u64,
    pub ino: u64,
    pub modified: SystemTime,
    pub len: u64,
}

/// Windows exposes a volume serial and file index, the filesystem identity corresponding to
/// Unix's device and inode pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(windows)]
pub struct StoreSignature {
    pub volume: Option<u32>,
    pub file_index: Option<u64>,
    pub modified: SystemTime,
    pub len: u64,
}

/// Conservative fallback for platforms outside the supported Unix and Windows set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(not(any(unix, windows)))]
pub struct StoreSignature {
    pub modified: SystemTime,
    pub len: u64,
}

/// In-memory task set. Persistence is Task Store.
///
/// SHORTCUT: Vec scan by id; fine until store loads many tasks.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainState {
    /// Store document version.
    format_version: u32,
    /// The next store-global task number, allocated only while holding the store lock.
    pub next_task_number: u64,
    /// The next `N` number for notice rows. Absent from v2 documents, so it defaults.
    #[serde(default = "default_next_notice_number")]
    pub next_notice_number: u64,
    /// Shared copy-on-write: cloning the state shares every task, and a mutation copies only
    /// the task it changes. Reached through [`Self::tasks`] and the mutable accessors, which
    /// drop the index.
    tasks: Vec<Arc<Task>>,
    /// Per-project records keyed by scope path. Always serialized: an empty map
    /// writes `"projects": {}` so the v2 wire shape is pinned.
    #[serde(default)]
    projects: BTreeMap<String, ProjectRecord>,
    /// This process's not-yet-confirmed project archive, unarchive, and title intents,
    /// per field. Transient: skipped in serialization, cleared with the merge bases, and
    /// re-applied after every disk merge so a plain union can never resurrect a record this
    /// process just removed, nor drop a field another writer set.
    #[serde(skip)]
    project_intents: BTreeMap<String, ProjectIntent>,
    /// Person names removed from the assignee picker. Tasks keep them; only the picker's
    /// list skips them. Absent before v6, and left out of the document while empty.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    hidden_assignees: BTreeSet<String>,
    /// This process's not-yet-saved hide (true) and unhide (false) intents, re-applied after
    /// every disk merge the way `project_intents` are.
    #[serde(skip)]
    hidden_intents: BTreeMap<String, bool>,
    /// The other machines this board knows, by id. Absent before v9, and left out of the
    /// document while empty.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    environments: BTreeMap<EnvId, EnvRecord>,
    /// Which history of this board the document is part of. A whole-store restore gives it another
    /// one, so whoever queued changes for the board before it can tell. Absent until something
    /// asks for it (`TaskStore::ensure_board_generation`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    board_generation: Option<Uuid>,
    /// The names this process gave environments and has not saved yet (`None`: it removed
    /// one), re-applied after every disk merge the way `project_intents` are.
    #[serde(skip)]
    env_intents: BTreeMap<EnvId, Option<String>>,
    /// LIFO undo records for soft-delete and complete.
    pub(super) undo_stack: Vec<UndoEntry>,
    /// Tasks this process moved to `done` since the caller last took them, oldest first.
    /// Transient: the board and CLI take them before saving to start what was waiting.
    #[serde(skip)]
    pub(super) completed: Vec<Uuid>,
    /// Released tasks started in the save that carries their prerequisite's done, whose agent
    /// launches once that save lands: (task, the prerequisite that released it). Transient, and
    /// kept with a failed save so Retry still launches them.
    #[serde(skip)]
    pub(super) pending_launches: Vec<(Uuid, u64)>,
    /// The store's restore token when this state was loaded; `None` for a state never loaded
    /// from a store. Transient: a merge-save refuses a state loaded before a whole-store restore.
    #[serde(skip)]
    restore_token: Option<String>,
    /// The live document's signature right after this state was merge-saved: a store watch
    /// that finds it on disk is looking at this state's own write. Transient.
    #[serde(skip)]
    merge_saved: Option<StoreSignature>,
    /// Whether a saved document held this state: it was read from one, merged with one, or
    /// written as one. Transient.
    #[serde(skip)]
    was_saved: bool,
    /// Lookups over `tasks` and `projects`, built on first use and dropped by every mutable
    /// access to either. Transient.
    #[serde(skip)]
    index: std::sync::OnceLock<Arc<DomainIndex>>,
    /// Bumped by every mutable access to `tasks` or `projects`. Transient.
    #[serde(skip)]
    version: u64,
}

/// What [`DomainState::of_parts`] is made from.
#[derive(Debug, Clone)]
pub struct BoardParts {
    /// The number the next new task gets.
    pub next_number: u64,
    pub tasks: Vec<Task>,
    pub projects: BTreeMap<String, ProjectRecord>,
    /// The machines the board knows, with what they are called.
    pub environments: BTreeMap<EnvId, String>,
    pub hidden_assignees: BTreeSet<String>,
    pub generation: Uuid,
}

impl Default for DomainState {
    fn default() -> Self {
        Self::new()
    }
}

impl DomainState {
    pub fn new() -> Self {
        Self {
            format_version: STORE_FORMAT_VERSION,
            next_task_number: 1,
            next_notice_number: 1,
            tasks: Vec::new(),
            projects: BTreeMap::new(),
            project_intents: BTreeMap::new(),
            hidden_assignees: BTreeSet::new(),
            hidden_intents: BTreeMap::new(),
            environments: BTreeMap::new(),
            board_generation: None,
            env_intents: BTreeMap::new(),
            undo_stack: Vec::new(),
            completed: Vec::new(),
            pending_launches: Vec::new(),
            restore_token: None,
            merge_saved: None,
            was_saved: false,
            index: std::sync::OnceLock::new(),
            version: 0,
        }
    }

    /// A board that another machine holds, to work on in memory. It counts as saved, and its
    /// [`Self::changes`] are what was done to it since.
    pub fn of_parts(parts: BoardParts) -> Self {
        let BoardParts {
            next_number,
            tasks,
            projects,
            environments,
            hidden_assignees,
            generation,
        } = parts;
        let record = |name| EnvRecord {
            name,
            applied_seq: 0,
            link: None,
        };
        Self {
            next_task_number: next_number,
            tasks: tasks.into_iter().map(Arc::new).collect(),
            projects,
            environments: environments
                .into_iter()
                .map(|(id, name)| (id, record(name)))
                .collect(),
            hidden_assignees,
            board_generation: Some(generation),
            was_saved: true,
            ..Self::new()
        }
    }

    /// The number the next new task gets.
    pub fn next_task_number(&self) -> u64 {
        let last = self.tasks.iter().filter_map(|task| task.number).max();
        self.next_task_number.max(last.map_or(1, |last| last + 1))
    }

    pub fn format_version(&self) -> u32 {
        self.format_version
    }

    /// Which history of the board this is, once something asked for it.
    pub fn board_generation(&self) -> Option<Uuid> {
        self.board_generation
    }

    /// Begin another history. The store does this, under its lock.
    pub fn set_board_generation(&mut self, generation: Uuid) {
        self.board_generation = Some(generation);
    }

    /// The store's restore token when this state was loaded (see `TaskStore::load`).
    pub fn restore_token(&self) -> Option<&str> {
        self.restore_token.as_deref()
    }

    pub fn set_restore_token(&mut self, token: String) {
        self.restore_token = Some(token);
    }

    /// The live document's signature right after this state's last merge-save, taken under the
    /// store lock. `None` when this state was never merge-saved.
    pub fn merge_saved_signature(&self) -> Option<StoreSignature> {
        self.merge_saved
    }

    pub fn set_merge_saved_signature(&mut self, signature: Option<StoreSignature>) {
        self.merge_saved = signature;
    }

    /// Whether a saved document held this state, an empty one included. Only such a state may
    /// write back a document that went missing (see `TaskStore::reload_merge_save`).
    pub fn was_saved(&self) -> bool {
        self.was_saved
    }

    pub fn mark_saved(&mut self) {
        self.was_saved = true;
    }

    /// Inspect the top undo entry without consuming it.
    pub fn last_undo(&self) -> Option<&UndoEntry> {
        self.undo_stack.last()
    }

    /// The undo stack, oldest first.
    pub fn undo_entries(&self) -> &[UndoEntry] {
        &self.undo_stack
    }

    /// How many undo entries the stack holds.
    #[doc(hidden)]
    pub fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }

    /// Pop the top undo entry after its revision guard has passed.
    pub fn pop_undo(&mut self) -> Option<UndoEntry> {
        self.undo_stack.pop()
    }

    pub fn tasks(&self) -> &[Arc<Task>] {
        &self.tasks
    }

    /// This state with no index built, so every lookup scans.
    #[cfg(test)]
    pub(super) fn clone_without_index(&self) -> Self {
        let mut copy = self.clone();
        copy.index = std::sync::OnceLock::new();
        copy
    }

    /// Owned copies of every task, for a view that keeps its own list.
    pub fn cloned_tasks(&self) -> Vec<Task> {
        self.tasks.iter().map(|task| Task::clone(task)).collect()
    }

    /// The task list for a change: drops the index, so every later lookup sees the change.
    pub(super) fn tasks_mut(&mut self) -> &mut Vec<Arc<Task>> {
        self.invalidate_index();
        &mut self.tasks
    }

    /// One task for a change, copied first when another state still shares it.
    pub(super) fn task_at_mut(&mut self, position: usize) -> &mut Task {
        self.invalidate_index();
        Arc::make_mut(&mut self.tasks[position])
    }

    /// Changes each task `change` reports changed, copying only those. `change` gets a read-only
    /// view first, then the copy to change, so a pass that leaves most tasks alone copies none
    /// of them.
    pub(super) fn update_tasks_where(
        &mut self,
        mut wants: impl FnMut(&Task) -> bool,
        mut change: impl FnMut(&mut Task),
    ) {
        let mut changed = false;
        for task in &mut self.tasks {
            if wants(task) {
                change(Arc::make_mut(task));
                changed = true;
            }
        }
        if changed {
            self.invalidate_index();
        }
    }

    fn invalidate_index(&mut self) {
        self.note_change();
        self.index.take();
    }

    /// Move the change counter for a change the task index does not read (hidden names).
    fn note_change(&mut self) {
        self.version = self.version.wrapping_add(1);
    }

    /// A counter that moves on every change to the tasks, projects or hidden assignee names,
    /// for caches keyed on it.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Lookups by id, by number, and of what waits on each number, built on first use after a
    /// change and shared by every clone of this state until either changes.
    pub fn index(&self) -> Arc<DomainIndex> {
        Arc::clone(self.index.get_or_init(|| {
            let archived = self.projects.values().any(|record| record.archived);
            Arc::new(DomainIndex::build(&self.tasks, archived))
        }))
    }

    /// The index when one is already built. Lookups that run between changes use it when it
    /// is there and scan otherwise, so a loop that changes and reads in turn never rebuilds it
    /// on every step; read-heavy callers build it first with [`Self::index`].
    pub(super) fn built_index(&self) -> Option<&DomainIndex> {
        self.index.get().map(|index| &**index)
    }

    /// A task's position in `tasks`, through the index when one is built.
    fn position(&self, id: Uuid) -> Option<usize> {
        match self.index.get() {
            Some(index) => index.by_id.get(&id).copied(),
            None => self.tasks.iter().position(|task| task.id == id),
        }
    }

    /// Per-project records keyed by scope path.
    pub fn projects(&self) -> &BTreeMap<String, ProjectRecord> {
        &self.projects
    }

    /// Whether the project record for `path` carries the archived flag.
    pub fn is_project_archived(&self, path: &str) -> bool {
        self.projects
            .iter()
            .any(|(stored, record)| record.archived && paths_equivalent(stored, path))
    }

    /// Scope paths of every archived project, sorted.
    pub fn archived_projects(&self) -> BTreeSet<String> {
        self.projects
            .iter()
            .filter(|(_, record)| record.archived)
            .map(|(path, _)| path.clone())
            .collect()
    }

    /// The one hidden predicate every working lens filters on: the task is archived,
    /// or its project is archived.
    pub fn is_hidden(&self, task: &Task) -> bool {
        match &task.scope {
            TaskScope::Global => task.archived,
            TaskScope::Project { path } => task.archived || self.is_project_archived(path),
        }
    }

    /// Archive a project: set the archived flag on its lazy record. Tasks are untouched;
    /// their own archived flags are independent of this. A record exists only while it carries
    /// something ([`ProjectRecord`]), so unarchiving a project with nothing else removes it.
    ///
    /// Returns `Ok(false)` when the requested state already holds: no record change,
    /// no intent. Unknown when no task (any status, soft-deleted included) carries the
    /// scope and no record exists. Neither verb touches tasks, history, or undo.
    pub fn archive_project(&mut self, path: &str) -> Result<bool, DomainError> {
        if self.is_project_archived(path) {
            return Ok(false);
        }
        let stored = self.stored_project_key(path);
        if !self.has_project_task(path) && stored.is_none() {
            return Err(DomainError::UnknownProject(path.to_string()));
        }
        let stored_path = stored.unwrap_or_else(|| path.to_string());
        self.update_project_record(&stored_path, |record| record.archived = true);
        self.project_intents
            .entry(stored_path)
            .or_default()
            .archived = Some(true);
        Ok(true)
    }

    /// Unarchive a project: clear the archived flag, dropping a record that carries nothing
    /// else. `Ok(false)` when the project is known but not archived (a task carries the
    /// scope, or a record exists); unknown when neither.
    pub fn unarchive_project(&mut self, path: &str) -> Result<bool, DomainError> {
        if let Some(stored_path) = self.stored_project_key(path) {
            if !self.projects[&stored_path].archived {
                return Ok(false);
            }
            self.update_project_record(&stored_path, |record| record.archived = false);
            self.project_intents
                .entry(stored_path)
                .or_default()
                .archived = Some(false);
            return Ok(true);
        }
        if self.has_project_task(path) {
            return Ok(false);
        }
        Err(DomainError::UnknownProject(path.to_string()))
    }

    /// The stored record key equivalent to `path`, exact spelling first.
    fn stored_project_key(&self, path: &str) -> Option<String> {
        if self.projects.contains_key(path) {
            return Some(path.to_string());
        }
        self.projects
            .keys()
            .find(|stored| paths_equivalent(stored, path))
            .cloned()
    }

    /// Change one project record in place, creating it when absent and dropping it when
    /// it ends up carrying nothing.
    fn update_project_record(&mut self, key: &str, change: impl FnOnce(&mut ProjectRecord)) {
        self.invalidate_index();
        let mut record = self.projects.remove(key).unwrap_or_default();
        change(&mut record);
        if !record.is_empty() {
            self.projects.insert(key.to_string(), record);
        }
    }

    /// The title of the project at `path`, if it has one.
    pub fn project_title(&self, path: &str) -> Option<&str> {
        if let Some(record) = self.projects.get(path) {
            return record.title.as_deref();
        }
        self.projects
            .iter()
            .find(|(stored, _)| paths_equivalent(stored, path))
            .and_then(|(_, record)| record.title.as_deref())
    }

    /// The name the project at `path` shows under: its title, else its folder name.
    pub fn project_name(&self, path: &str) -> String {
        self.project_title(path)
            .unwrap_or_else(|| crate::scope::project_basename(path))
            .to_string()
    }

    /// Every titled project: stored path to title.
    pub fn project_titles(&self) -> BTreeMap<String, String> {
        self.projects
            .iter()
            .filter_map(|(path, record)| Some((path.clone(), record.title.clone()?)))
            .collect()
    }

    /// The stored path of a project other than `except` whose title matches `title`,
    /// ignoring case.
    pub fn project_with_title(&self, title: &str, except: Option<&str>) -> Option<&str> {
        self.projects_with_title(title)
            .into_iter()
            .find(|stored| except.is_none_or(|except| !paths_equivalent(stored, except)))
    }

    /// The stored paths of every project whose title matches `title`, ignoring case, in path
    /// order. Titles are unique, but two writers saving at once can both land one; a caller
    /// resolving a name refuses rather than pick one.
    pub fn projects_with_title(&self, title: &str) -> Vec<&str> {
        let Some(wanted) = normalize_project_title(title).map(|title| title.to_lowercase()) else {
            return Vec::new();
        };
        self.projects
            .iter()
            .filter(|(_, record)| {
                record
                    .title
                    .as_deref()
                    .is_some_and(|title| title.to_lowercase() == wanted)
            })
            .map(|(stored, _)| stored.as_str())
            .collect()
    }

    /// Set or clear a project's title, undoably. `title` is normalised first; empty clears.
    ///
    /// `Ok(false)` when the title already holds. Refuses a project no task or record names,
    /// a title another project already carries, one with a path separator, one that reads
    /// as the desk, and one longer than [`PROJECT_TITLE_MAX`] characters.
    pub fn set_project_title(&mut self, path: &str, title: &str) -> Result<bool, DomainError> {
        let key = self.stored_project_key(path);
        if key.is_none() && !self.has_project_task(path) {
            return Err(DomainError::UnknownProject(path.to_string()));
        }
        let title = normalize_project_title(title);
        if let Some(title) = &title {
            self.check_project_title(title, Some(path))?;
        }
        let key = key.unwrap_or_else(|| path.to_string());
        let previous = self
            .projects
            .get(&key)
            .and_then(|record| record.title.clone());
        if previous == title {
            return Ok(false);
        }
        self.write_project_title(&key, title.clone());
        self.undo_stack.push(UndoEntry::ProjectTitle {
            path: key,
            previous,
            title,
        });
        Ok(true)
    }

    /// Whether the normalised `title` may name the project at `path` (`None`: a new one).
    pub(super) fn check_project_title(
        &self,
        title: &str,
        path: Option<&str>,
    ) -> Result<(), DomainError> {
        if let Some(reason) = project_title_refusal(title) {
            return Err(DomainError::ProjectTitleInvalid(reason));
        }
        match self.project_with_title(title, path) {
            Some(other) => Err(DomainError::ProjectTitleTaken {
                title: title.to_string(),
                path: other.to_string(),
            }),
            None => Ok(()),
        }
    }

    /// Put a project title back without recording undo (the undo of a title change).
    pub(crate) fn restore_project_title(&mut self, path: &str, title: Option<String>) {
        let key = self
            .stored_project_key(path)
            .unwrap_or_else(|| path.to_string());
        self.write_project_title(&key, title);
    }

    fn write_project_title(&mut self, key: &str, title: Option<String>) {
        self.update_project_record(key, |record| record.title = title.clone());
        self.project_intents
            .entry(key.to_string())
            .or_default()
            .title = Some(title);
    }

    /// The other machines this board knows, by id.
    pub fn environments(&self) -> &BTreeMap<EnvId, EnvRecord> {
        &self.environments
    }

    /// Add an environment, or give a known one a new name, keeping what the board has applied
    /// from it. `Ok(false)` when it already has that name.
    pub fn register_environment(&mut self, id: &EnvId, name: &str) -> Result<bool, DomainError> {
        let name =
            super::normalize_thread(name.trim()).map_err(DomainError::InvalidEnvironmentName)?;
        if self
            .environments
            .get(id)
            .is_some_and(|record| record.name == name)
        {
            return Ok(false);
        }
        self.name_environment(id, &name);
        self.env_intents.insert(id.clone(), Some(name));
        self.note_change();
        Ok(true)
    }

    /// Forget an environment. Tasks, checkouts, dispatch records and artifacts that name it
    /// keep its id: they mean that machine and no other, and registering it again brings them
    /// back. False when it is not registered.
    pub fn unregister_environment(&mut self, id: &EnvId) -> bool {
        if self.environments.remove(id).is_none() {
            return false;
        }
        self.env_intents.insert(id.clone(), None);
        self.note_change();
        true
    }

    /// The registered environment people call `name`.
    pub fn environment_named(&self, name: &str) -> Option<&EnvId> {
        self.environments
            .iter()
            .find(|(_, record)| record.name.eq_ignore_ascii_case(name))
            .map(|(id, _)| id)
    }

    /// What people call an environment: its name, or its id once it is no longer registered.
    pub fn environment_name<'a>(&'a self, id: &'a EnvId) -> &'a str {
        self.environments
            .get(id)
            .map_or(id.as_str(), |record| &record.name)
    }

    /// The environment `task` runs on: its own, else its project's. `None` is the board's own
    /// machine.
    pub fn env_of(&self, task: &Task) -> Option<EnvId> {
        self.env_for(&task.scope, task.env.as_ref())
    }

    /// The environment a task in `scope` runs on when its own is `env`.
    pub fn env_for(&self, scope: &TaskScope, env: Option<&EnvId>) -> Option<EnvId> {
        if env.is_some() {
            return env.cloned();
        }
        let TaskScope::Project { path } = scope else {
            return None;
        };
        // Only records that say something: comparing local paths asks the disk.
        self.projects
            .iter()
            .filter_map(|(key, record)| Some((key, record.default_env.as_ref()?)))
            .find(|(key, _)| paths_equivalent(key, path))
            .map(|(_, env)| env.clone())
            .or_else(|| self.env_of_key(path))
    }

    /// The other machine the tasks of the project `path` run on by where it is. Of several it is
    /// the one that a remote key names, else the first: never the board's own by mistake.
    /// [`Self::target_for`] says that nothing chose it.
    fn env_of_key(&self, path: &str) -> Option<EnvId> {
        // A local path is compared with nothing here: that would ask the disk.
        if is_local_project_path(path) {
            return None;
        }
        let record = self.project_record(path);
        match Self::project_target(path, record) {
            TargetEnv::Local => None,
            TargetEnv::Remote(env) => Some(env),
            TargetEnv::Ambiguous(on) => parse_remote_project_key(path)
                .map(|(owner, _)| owner)
                .or_else(|| on.into_iter().next()),
        }
    }

    /// The environment `task` is on now: where its dispatch is until that is cleaned up, else
    /// where it is sent ([`Self::env_of`]). `None` is the board's own machine.
    pub fn effective_env(&self, task: &Task) -> Option<EnvId> {
        match &task.dispatch {
            Some(run) if !run.cleaned => run.env.clone(),
            _ => self.env_of(task),
        }
    }

    /// [`Self::effective_env`], or the machines to choose from when nothing says which one.
    pub fn resolve_target_env(&self, task: &Task) -> TargetEnv {
        match &task.dispatch {
            Some(run) if !run.cleaned => run.env.clone().into(),
            _ => self.target_for(&task.scope, task.env.as_ref()),
        }
    }

    /// Where a task in `scope` runs when its own environment is `env`.
    pub fn target_for(&self, scope: &TaskScope, env: Option<&EnvId>) -> TargetEnv {
        if let Some(env) = env {
            return TargetEnv::Remote(env.clone());
        }
        let TaskScope::Project { path } = scope else {
            return TargetEnv::Local;
        };
        // Where else a project of this machine is says nothing about where its tasks run, and
        // comparing its path would ask the disk.
        let elsewhere = !is_local_project_path(path);
        let record = self
            .placed_projects()
            .into_iter()
            .filter(|(_, record)| elsewhere || record.default_env.is_some())
            .find(|(key, _)| paths_equivalent(key, path))
            .map(|(_, record)| record);
        Self::project_target(path, record)
    }

    /// The project records that say something about other machines, those with a default first:
    /// it is the one that counts. Comparing any other local path would ask the disk for nothing.
    pub(crate) fn placed_projects(&self) -> Vec<(&str, &ProjectRecord)> {
        let says = |key: &str, record: &ProjectRecord| {
            record.default_env.is_some()
                || !record.checkouts.is_empty()
                || (!record.local_checkouts.is_empty() && !is_local_project_path(key))
        };
        let mut placed: Vec<(&str, &ProjectRecord)> = self
            .projects
            .iter()
            .filter(|(key, record)| says(key, record))
            .map(|(key, record)| (key.as_str(), record))
            .collect();
        placed.sort_by_key(|(_, record)| record.default_env.is_none());
        placed
    }

    /// Where a task of the project `path` runs when it names no machine itself, by the `record`
    /// the board has of that project.
    pub(crate) fn project_target(path: &str, record: Option<&ProjectRecord>) -> TargetEnv {
        if let Some(env) = record.and_then(|record| record.default_env.as_ref()) {
            return TargetEnv::Remote(env.clone());
        }
        // One that is on the board's own machine too stays there.
        if is_local_project_path(path)
            || record.is_some_and(|record| !record.local_checkouts.is_empty())
        {
            return TargetEnv::Local;
        }
        let checkouts = record
            .into_iter()
            .flat_map(|record| record.checkouts.keys());
        let mut on: BTreeSet<EnvId> = checkouts.cloned().collect();
        on.extend(parse_remote_project_key(path).map(|(owner, _)| owner));
        let mut on: Vec<EnvId> = on.into_iter().collect();
        match on.len() {
            // Nowhere yet. It has no directory here either, so nothing launches.
            0 => TargetEnv::Local,
            1 => TargetEnv::Remote(on.remove(0)),
            _ => TargetEnv::Ambiguous(on),
        }
    }

    /// Whether `id` is registered or still referenced by any task, dispatch, artifact, or project
    /// on the board (including an unlinked machine whose tasks stay behind).
    pub fn references_environment(&self, id: &EnvId) -> bool {
        if self.environments.contains_key(id) {
            return true;
        }
        let remote_key =
            |path: &str| parse_remote_project_key(path).is_some_and(|(owner, _)| owner == *id);
        self.projects.iter().any(|(key, record)| {
            remote_key(key)
                || record.default_env.as_ref() == Some(id)
                || record.checkouts.contains_key(id)
        }) || self.tasks.iter().any(|task| {
            task.env.as_ref() == Some(id)
                || task
                    .dispatch
                    .as_ref()
                    .is_some_and(|run| run.env.as_ref() == Some(id))
                || task
                    .artifacts
                    .iter()
                    .any(|artifact| artifact.env.as_ref() == Some(id))
                || matches!(&task.scope, TaskScope::Project { path } if remote_key(path))
        }) || self.undo_stack.iter().any(|entry| {
            entry.leaf_entries().into_iter().any(|leaf| match leaf {
                UndoEntry::SetEnv { previous, .. } => previous.as_ref() == Some(id),
                UndoEntry::Artifacts { previous, .. } => previous
                    .iter()
                    .any(|artifact| artifact.env.as_ref() == Some(id)),
                _ => false,
            })
        })
    }

    /// The registered environment `word` names: by its name, in any case, or by its id.
    pub fn find_environment(&self, word: &str) -> Result<EnvId, EnvironmentWordError> {
        let mut matches: BTreeSet<EnvId> = self
            .environments
            .iter()
            .filter(|(_, record)| record.name.eq_ignore_ascii_case(word))
            .map(|(id, _)| id.clone())
            .collect();
        if let Ok(id) = EnvId::parse(word) {
            if self.environments.contains_key(&id) {
                matches.insert(id);
            }
        }
        match matches.len() {
            0 => Err(EnvironmentWordError::Unknown),
            1 => Ok(matches.into_iter().next().expect("one match")),
            _ => Err(EnvironmentWordError::Ambiguous),
        }
    }

    /// Tasks whose dispatch was not cleaned up yet, deleted ones too: each has a worktree, and
    /// maybe a running agent, on the machine its record names.
    pub fn uncleaned_dispatches(&self) -> impl Iterator<Item = &Task> {
        self.tasks
            .iter()
            .map(|task| &**task)
            .filter(|task| task.dispatch.as_ref().is_some_and(|run| !run.cleaned))
    }

    fn name_environment(&mut self, id: &EnvId, name: &str) {
        self.environments
            .entry(id.clone())
            .or_insert_with(|| EnvRecord {
                name: String::new(),
                applied_seq: 0,
                link: None,
            })
            .name = name.to_string();
    }

    /// Count the changes of `id` from the start of the link `link`. False when that link is
    /// counted already, or the environment is not registered. Call it on the state a locked
    /// save loaded: a merge takes the disk's count.
    pub fn begin_link(&mut self, id: &EnvId, link: Uuid) -> bool {
        match self.environments.get_mut(id) {
            Some(record) if record.link != Some(link) => {
                record.link = Some(link);
                record.applied_seq = 0;
                self.note_change();
                true
            }
            _ => false,
        }
    }

    /// Whether to apply the change `operation`, counting it as applied when so. Like
    /// [`Self::begin_link`], for the state a locked save loaded: the count and the change must
    /// land in one save. A machine sends its oldest change first, so everything up to the count
    /// is done with.
    pub fn admit(&mut self, operation: &OperationId) -> Admission {
        match self.environments.get_mut(&operation.env) {
            Some(record) if record.link == Some(operation.link) => {
                if operation.seq <= record.applied_seq {
                    return Admission::Applied;
                }
                record.applied_seq = operation.seq;
                self.note_change();
                Admission::New
            }
            _ => Admission::OtherLink,
        }
    }

    /// What `env` needs to work while this board is out of reach: the live tasks that run there
    /// or have a worktree there, every task those wait on, and their projects. Nothing else of
    /// the board is in it, and it has nothing to undo.
    pub fn mirror_for(&self, env: &EnvId) -> DomainState {
        let live = |task: &Task| !task.soft_deleted && !task.is_notice();
        let there = |task: &Task| matches!(self.resolve_target_env(task), TargetEnv::Remote(on) if &on == env);
        let mut wanted: Vec<&Task> = self
            .tasks
            .iter()
            .map(|task| &**task)
            .filter(|task| live(task) && there(task))
            .collect();
        let mut kept: BTreeSet<Uuid> = wanted.iter().map(|task| task.id).collect();
        while let Some(task) = wanted.pop() {
            for number in &task.after {
                let waited_on = self.task_by_number(*number).filter(|task| live(task));
                wanted.extend(waited_on.filter(|task| kept.insert(task.id)));
            }
            for id in &task.after_ids {
                let waited_on = self.get(*id).filter(|task| live(task));
                wanted.extend(waited_on.filter(|task| kept.insert(task.id)));
            }
        }
        let mut mirror = self.clone();
        mirror.tasks_mut().retain(|task| kept.contains(&task.id));
        let scopes: BTreeSet<String> = mirror
            .tasks
            .iter()
            .filter_map(|task| match &task.scope {
                TaskScope::Project { path } => Some(path.clone()),
                TaskScope::Global => None,
            })
            .collect();
        mirror.projects.retain(|key, record| {
            let keep = record.checkouts.contains_key(env)
                || record.default_env.as_ref() == Some(env)
                || scopes.iter().any(|path| paths_equivalent(key, path));
            if keep {
                Self::hide_other_checkouts(key, record, env);
            }
            keep
        });
        mirror.environments.retain(|id, _| id == env);
        mirror.hidden_assignees.clear();
        // It gives out no numbers, and what it holds must not move with every task added.
        let numbers = mirror.tasks.iter().filter_map(|task| task.number);
        mirror.next_task_number = numbers.max().unwrap_or(0) + 1;
        mirror.next_notice_number = 1;
        mirror.undo_stack.clear();
        mirror.completed.clear();
        mirror.pending_launches.clear();
        mirror.clear_merge_bases();
        mirror
    }

    /// Leave in `record`, the project `key`'s, where it is on `env`. Of the other machines stays
    /// only as much as says the same about where its tasks run, and never a path.
    fn hide_other_checkouts(key: &str, record: &mut ProjectRecord, env: &EnvId) {
        let was = Self::project_target(key, Some(record));
        let says_so = |record: &ProjectRecord| {
            let now = Self::project_target(key, Some(record));
            now == was
                || matches!(
                    (&now, &was),
                    (TargetEnv::Ambiguous(_), TargetEnv::Ambiguous(_))
                )
        };
        let owner = parse_remote_project_key(key).map(|(owner, _)| owner);
        let others: Vec<EnvId> = record
            .checkouts
            .keys()
            .filter(|on| *on != env && Some(*on) != owner.as_ref())
            .cloned()
            .collect();
        record.checkouts.retain(|on, _| on == env);
        let here = !record.local_checkouts.is_empty() && !is_local_project_path(key);
        record.local_checkouts = here.then(Checkout::default).into_iter().collect();
        for other in others {
            if says_so(record) {
                break;
            }
            record.checkouts.insert(other, vec![Checkout::default()]);
        }
    }

    fn check_environment(&self, env: &EnvId) -> Result<(), DomainError> {
        if self.environments.contains_key(env) {
            Ok(())
        } else {
            Err(DomainError::UnknownEnvironment(env.clone()))
        }
    }

    /// Record where the project at `project` is checked out on `env`: an absolute path there,
    /// never looked up here. The project needs no task yet. Its tasks run there from now on, in
    /// place of the checkout they used on `env`; [`Self::add_checkout`] keeps both. `Ok(false)`
    /// when they do already.
    pub fn register_checkout(
        &mut self,
        project: &str,
        env: &EnvId,
        path: &str,
    ) -> Result<bool, DomainError> {
        let (key, known) = self.check_checkout(project, Some(env), path)?;
        let first = self
            .projects
            .get(&key)
            .and_then(|record| record.checkouts.get(env)?.first())
            .map(|first| first.path.clone());
        if known && first.as_deref() == Some(path) {
            return Ok(false);
        }
        let change = CheckoutChange::Set {
            env: env.clone(),
            path: path.to_string(),
            replaces: first,
        };
        self.change_checkouts(key, change);
        Ok(true)
    }

    /// Record one more directory `project` is checked out in on `env`, `None` being the board's
    /// own machine. The first one of a machine is where its tasks run there. `Ok(false)` when it
    /// is known already.
    pub fn add_checkout(
        &mut self,
        project: &str,
        env: Option<&EnvId>,
        path: &str,
    ) -> Result<bool, DomainError> {
        let (key, known) = self.check_checkout(project, env, path)?;
        if !known {
            self.change_checkouts(key, CheckoutChange::Add(env.cloned(), path.to_string()));
        }
        Ok(!known)
    }

    /// The key of `project`, and whether it is known to be at `path` on `env`. Refuses a path that
    /// is no checkout, or another project's.
    fn check_checkout(
        &self,
        project: &str,
        env: Option<&EnvId>,
        path: &str,
    ) -> Result<(String, bool), DomainError> {
        if let Some(env) = env {
            self.check_environment(env)?;
        }
        if !super::is_absolute_somewhere(path) || path.chars().any(char::is_control) {
            return Err(DomainError::InvalidCheckout);
        }
        let key = match self.known_project_key(project) {
            Some(key) => key,
            // Nothing but the board says what such a key is.
            None if is_neutral_project_key(project) => {
                return Err(DomainError::UnknownProject(project.to_string()));
            }
            None => project.to_string(),
        };
        let there = match env {
            Some(env) => self.project_at(env, path),
            None => self.project_here(path),
        };
        match there {
            Some(other) if other != key => Err(DomainError::CheckoutTaken {
                path: path.to_string(),
                project: other,
            }),
            there => Ok((key, there.is_some())),
        }
    }

    fn change_checkouts(&mut self, key: String, change: CheckoutChange) {
        self.update_project_record(&key, |record| change.apply(record));
        let intent = self.project_intents.entry(key).or_default();
        intent.checkouts.push(change);
    }

    /// How the board spells the project `project`, when it has a record or a task of it.
    fn known_project_key(&self, project: &str) -> Option<String> {
        self.stored_project_key(project)
            .or_else(|| self.task_project_key(project))
    }

    /// The known project at `path` on `env`: the one checked out there, else the one that is
    /// only there.
    pub fn project_at(&self, env: &EnvId, path: &str) -> Option<String> {
        let wanted = remote_project_key(env, path)?;
        self.project_checked_out(Some(env), path)
            .or_else(|| self.known_project_key(&wanted))
    }

    /// The known project at `path` on the board's own machine: the one of that path, else the one
    /// with a checkout there.
    pub fn project_here(&self, path: &str) -> Option<String> {
        self.known_project_key(path)
            .or_else(|| self.project_checked_out(None, path))
    }

    pub(crate) fn project_checked_out(&self, env: Option<&EnvId>, path: &str) -> Option<String> {
        self.projects
            .iter()
            .find(|(_, record)| record.is_at(env, path))
            .map(|(key, _)| key.clone())
    }

    /// Add a project that belongs to no one machine, under `title`: its key says nothing else a
    /// person could read. Returns the key. [`Self::add_checkout`] says where it is.
    pub fn add_neutral_project(&mut self, title: &str) -> Result<String, DomainError> {
        let title = normalize_project_title(title).ok_or(DomainError::ProjectTitleInvalid(
            "a project of several machines needs a title",
        ))?;
        self.check_project_title(&title, None)?;
        let key = neutral_project_key(Uuid::new_v4());
        self.write_project_title(&key, Some(title));
        Ok(key)
    }

    /// Record what the repository of `project` is a clone of. What a person said (`by_hand`)
    /// stays until they say otherwise. `Ok(false)` when nothing changes.
    pub fn set_project_origin(
        &mut self,
        project: &str,
        repository: RepositoryOrigin,
        by_hand: bool,
    ) -> Result<bool, DomainError> {
        let key = self
            .known_project_key(project)
            .ok_or_else(|| DomainError::UnknownProject(project.to_string()))?;
        let intent = ProjectIntent {
            origin: Some(ProjectOrigin {
                repository,
                by_hand,
            }),
            ..ProjectIntent::default()
        };
        let before = self.projects.get(&key).and_then(|it| it.origin.clone());
        self.update_project_record(&key, |record| intent.apply(record));
        let after = self.projects.get(&key).and_then(|it| it.origin.clone());
        if before == after {
            return Ok(false);
        }
        self.project_intents.entry(key).or_default().origin = after;
        Ok(true)
    }

    /// The projects that are clones of `repository`, in key order. A hint: with more than one a
    /// person has to choose, and one alone still allows nothing by itself.
    pub fn projects_with_origin(&self, repository: &RepositoryOrigin) -> Vec<&str> {
        let is_one = |record: &ProjectRecord| {
            let origin = record.origin.as_ref();
            origin.is_some_and(|origin| origin.repository == *repository)
        };
        self.projects
            .iter()
            .filter(|(_, record)| is_one(record))
            .map(|(key, _)| key.as_str())
            .collect()
    }

    /// Add the project at `path` on `env` that is on no other machine this board knows, so its
    /// tasks run there, under `title`. Returns its key, and false when it was already added
    /// under that title.
    pub fn register_remote_project(
        &mut self,
        env: &EnvId,
        path: &str,
        title: &str,
    ) -> Result<(String, bool), DomainError> {
        self.check_environment(env)?;
        let key = remote_project_key(env, path).ok_or(DomainError::InvalidCheckout)?;
        let title = normalize_project_title(title);
        if let Some(there) = self.project_at(env, path) {
            return if there == key && self.project_title(&key) == title.as_deref() {
                Ok((key, false))
            } else {
                Err(DomainError::CheckoutTaken {
                    path: path.to_string(),
                    project: self.project_name(&there),
                })
            };
        }
        if let Some(title) = &title {
            self.check_project_title(title, None)?;
        }
        self.settle_remote_project(&key, env, title);
        Ok((key, true))
    }

    /// Make the project under the remote `key` run on `env`, titled `title` when it has one.
    pub(crate) fn settle_remote_project(&mut self, key: &str, env: &EnvId, title: Option<String>) {
        self.update_project_record(key, |record| record.default_env = Some(env.clone()));
        self.project_intents
            .entry(key.to_string())
            .or_default()
            .default_env = Some(env.clone());
        if title.is_some() {
            self.write_project_title(key, title);
        }
    }

    /// Where tasks of the project of `scope` run on `env`, `None` being the board's own machine:
    /// the first of [`Self::checkouts_for`].
    pub fn checkout_for<'a>(
        &'a self,
        scope: &'a TaskScope,
        env: Option<&EnvId>,
    ) -> Option<&'a str> {
        if let (TaskScope::Project { path }, None) = (scope, env) {
            // Its own path comes first, and finding its record would ask the disk.
            if is_local_project_path(path) {
                return Some(path);
            }
        }
        self.checkouts_for(scope, env).into_iter().next()
    }

    /// Every directory the project of `scope` is in on `env`, `None` being the board's own
    /// machine. None for the desk, for a project with no checkout there, and on the board's own
    /// machine for a project that is only on others.
    pub fn checkouts_for<'a>(&'a self, scope: &'a TaskScope, env: Option<&EnvId>) -> Vec<&'a str> {
        let TaskScope::Project { path } = scope else {
            return Vec::new();
        };
        let recorded = |record: &'a ProjectRecord| match env {
            Some(env) => record.checkouts.get(env).map_or(&[][..], Vec::as_slice),
            None => &record.local_checkouts,
        };
        let recorded = self.project_record(path).map_or(&[][..], recorded);
        // A copy for another machine knows of some without their path.
        let mut there: Vec<&str> = recorded
            .iter()
            .map(|checkout| checkout.path.as_str())
            .filter(|path| !path.is_empty())
            .collect();
        match (env, parse_remote_project_key(path)) {
            (None, _) if is_local_project_path(path) => there.insert(0, path),
            (Some(env), Some((owner, path))) if owner == *env && !there.contains(&path) => {
                there.push(path);
            }
            _ => {}
        }
        there
    }

    fn project_record(&self, path: &str) -> Option<&ProjectRecord> {
        self.stored_project_key(path)
            .and_then(|key| self.projects.get(&key))
    }

    /// Person names the assignee picker leaves out.
    pub fn hidden_assignees(&self) -> &BTreeSet<String> {
        &self.hidden_assignees
    }

    /// Remove a person name from the assignee picker, undoably. Tasks keep the name.
    /// `false` when it was already hidden.
    pub fn hide_assignee(&mut self, name: &str) -> bool {
        if !self.set_assignee_hidden(name, true) {
            return false;
        }
        self.undo_stack.push(UndoEntry::HideAssignee {
            name: name.to_string(),
        });
        true
    }

    /// Put a hidden name back on the assignee picker. `false` when it was not hidden.
    pub(crate) fn unhide_assignee(&mut self, name: &str) -> bool {
        self.set_assignee_hidden(name, false)
    }

    /// Hide a name again when the assignment that showed it is undone.
    pub(crate) fn rehide_assignee(&mut self, name: &str) {
        self.set_assignee_hidden(name, true);
    }

    /// Assigning a person names them again: the name goes back on the picker. The intent is
    /// recorded even when this copy shows the name already, so a hide another writer saved
    /// meanwhile does not survive this assignment's merge. When this copy had it hidden, the
    /// returned entry hides it again on undo, inside the assignment's own undo entry.
    fn show_assigned(&mut self, assignee: Option<&Assignee>) -> Option<UndoEntry> {
        let name = assignee
            .filter(|assignee| assignee.is_person() && assignee.name != super::OWNER)?
            .name
            .clone();
        let was_hidden = self.hidden_assignees.remove(&name);
        if was_hidden {
            self.note_change();
        }
        self.hidden_intents.insert(name.clone(), false);
        was_hidden.then_some(UndoEntry::ShowAssignee { name })
    }

    /// Whether a name entry still describes the hidden set: a removal while the name is hidden,
    /// a re-show while it is not. Entries about tasks are always live here.
    pub(crate) fn name_leaf_is_live(&self, leaf: &UndoEntry) -> bool {
        match leaf {
            UndoEntry::HideAssignee { name } => self.hidden_assignees.contains(name),
            UndoEntry::ShowAssignee { name } => !self.hidden_assignees.contains(name),
            // A title step is live while the project still carries the title it set and the
            // title it would restore is still free: undoing it never makes a duplicate.
            UndoEntry::ProjectTitle {
                path,
                previous,
                title,
            } => {
                self.project_title(path) == title.as_deref()
                    && previous.as_deref().is_none_or(|previous| {
                        self.project_with_title(previous, Some(path)).is_none()
                    })
            }
            _ => true,
        }
    }

    fn set_assignee_hidden(&mut self, name: &str, hidden: bool) -> bool {
        let changed = if hidden {
            self.hidden_assignees.insert(name.to_string())
        } else {
            self.hidden_assignees.remove(name)
        };
        if changed {
            self.hidden_intents.insert(name.to_string(), hidden);
            self.note_change();
        }
        changed
    }

    /// This process's unsaved project archives and titles, by project.
    pub(super) fn project_changes(&self) -> BTreeMap<String, super::ProjectChange> {
        self.project_intents
            .iter()
            .map(|(key, intent)| {
                let title = intent.title.clone();
                let change = super::ProjectChange {
                    archived: intent.archived,
                    title: title.map(Option::unwrap_or_default),
                };
                (key.clone(), change)
            })
            .filter(|(_, change)| *change != super::ProjectChange::default())
            .collect()
    }

    pub(super) fn put_project_change(&mut self, key: &str, change: super::ProjectChange) {
        if let Some(archived) = change.archived {
            self.update_project_record(key, |record| record.archived = archived);
            let intent = self.project_intents.entry(key.to_string()).or_default();
            intent.archived = Some(archived);
        }
        if let Some(title) = change.title {
            self.write_project_title(key, normalize_project_title(&title));
        }
    }

    /// This process's unsaved hides (true) and shows of assignee names.
    pub(super) fn hidden_changes(&self) -> &BTreeMap<String, bool> {
        &self.hidden_intents
    }

    pub(super) fn put_hidden_change(&mut self, name: String, hidden: bool) {
        if hidden {
            self.hidden_assignees.insert(name.clone());
        } else {
            self.hidden_assignees.remove(&name);
        }
        self.hidden_intents.insert(name, hidden);
        self.note_change();
    }

    /// `task` in place of the one with its id, or as a new one.
    pub fn put_task(&mut self, task: Task) {
        match self.position(task.id) {
            Some(position) => *self.task_at_mut(position) = task,
            None => self.tasks_mut().push(Arc::new(task)),
        }
    }

    fn has_project_task(&self, path: &str) -> bool {
        self.task_project_key(path).is_some()
    }

    /// The spelling of `path` that the first task in that project carries.
    fn task_project_key(&self, path: &str) -> Option<String> {
        self.tasks.iter().find_map(|task| match &task.scope {
            TaskScope::Project { path: stored } if paths_equivalent(stored, path) => {
                Some(stored.clone())
            }
            _ => None,
        })
    }

    /// Lookup by id. Soft-deleted tasks remain findable.
    pub fn get(&self, id: Uuid) -> Option<&Task> {
        self.position(id).map(|position| &*self.tasks[position])
    }

    /// Create a task with human status `open`, provenance, and an optional normalized thread.
    ///
    /// Rejects empty/whitespace-only titles. On success, stores exactly one task with the
    /// trimmed title and optional notes, and appends a `Created` event.
    pub fn create(
        &mut self,
        title: impl AsRef<str>,
        notes: Option<String>,
        scope: TaskScope,
        provenance: ProvenanceOrigin,
        thread: Option<String>,
    ) -> Result<Uuid, DomainError> {
        let title = title.as_ref().trim();
        if title.is_empty() {
            return Err(DomainError::EmptyTitle);
        }

        let now = SystemTime::now();
        let id = Uuid::new_v4();
        self.tasks_mut().push(Arc::new(Task {
            id,
            number: None,
            notice: None,
            revision: Uuid::new_v4(),
            merge_base_revision: None,
            title: title.to_string(),
            notes,
            thread,
            assignee: None,
            assignee_kind: AssigneeKind::Agent,
            base: None,
            env: None,
            due: None,
            dispatch: None,
            after: Vec::new(),
            after_ids: Vec::new(),
            status: HumanStatus::Open,
            block: None,
            past_blocks: Vec::new(),
            scope,
            provenance,
            history: vec![event(TaskEventKind::Created, now, None, None)],
            steps: Vec::new(),
            artifacts: Vec::new(),
            soft_deleted: false,
            archived: false,
            created_at: now,
            updated_at: now,
        }));
        Ok(id)
    }

    /// Give the task that was just created as `id` the id it has where it was made. False, and
    /// nothing changes, when that one is taken.
    pub fn identify_new_task(&mut self, id: Uuid, known_as: Uuid) -> Result<bool, DomainError> {
        if self.position(known_as).is_some() {
            return Ok(false);
        }
        self.task_mut(id)?.id = known_as;
        Ok(true)
    }

    /// [`Self::identify_new_task`] for the step of `task_id` that was just added as `step_id`.
    pub fn identify_new_step(
        &mut self,
        task_id: Uuid,
        step_id: Uuid,
        known_as: Uuid,
    ) -> Result<bool, DomainError> {
        let task = self.task_mut(task_id)?;
        if task.steps.iter().any(|step| step.id == known_as) {
            return Ok(false);
        }
        let step = task.steps.iter_mut().find(|step| step.id == step_id);
        step.ok_or(DomainError::UnknownStep(step_id))?.id = known_as;
        Ok(true)
    }

    /// Create with an optional validated assignee in the same creation mutation.
    pub fn create_assigned(
        &mut self,
        title: impl AsRef<str>,
        notes: Option<String>,
        scope: TaskScope,
        provenance: ProvenanceOrigin,
        thread: Option<String>,
        assignee: Option<Assignee>,
    ) -> Result<Uuid, DomainError> {
        self.create_configured(title, notes, scope, provenance, thread, assignee, None)
    }

    /// Create with optional validated assignment and base in the same creation mutation.
    #[allow(clippy::too_many_arguments)]
    pub fn create_configured(
        &mut self,
        title: impl AsRef<str>,
        notes: Option<String>,
        scope: TaskScope,
        provenance: ProvenanceOrigin,
        thread: Option<String>,
        assignee: Option<Assignee>,
        base: Option<String>,
    ) -> Result<Uuid, DomainError> {
        let id = self.create(title, notes, scope, provenance, thread)?;
        self.show_assigned(assignee.as_ref());
        let task = self.task_mut(id)?;
        task.set_assigned(assignee);
        task.base = base;
        Ok(id)
    }

    /// Seeder-only create for a human notice row. Marks the task as a notice with the
    /// given status and steps (text, checked, no step events); history is the single
    /// `Created` event, as for `create`. The `N` number is assigned only under the
    /// store lock in [`Self::assign_numbers_for_persistence`], the same boundary that
    /// numbers tasks.
    pub fn create_notice(
        &mut self,
        catalog_id: impl Into<String>,
        title: impl AsRef<str>,
        notes: Option<String>,
        status: HumanStatus,
        scope: TaskScope,
        steps: Vec<(String, bool)>,
    ) -> Result<Uuid, DomainError> {
        let id = self.create(title, notes, scope, ProvenanceOrigin::Manual, None)?;
        let task = self.task_mut(id).expect("the notice was just pushed");
        task.notice = Some(Notice {
            catalog_id: catalog_id.into(),
            number: None,
        });
        task.status = status;
        task.steps = steps
            .into_iter()
            .map(|(text, done)| Step {
                id: Uuid::new_v4(),
                text,
                done,
            })
            .collect();
        Ok(id)
    }

    /// Set human status. Human status is truth; callers are user commands only.
    pub fn set_status(&mut self, id: Uuid, status: HumanStatus) -> Result<(), DomainError> {
        self.apply_status(id, status, TaskEventKind::StatusSet)
    }

    /// [`Self::set_status`] on behalf of `by` (`you` or an agent profile), who opens or
    /// closes the block the change implies.
    pub fn set_status_by(
        &mut self,
        id: Uuid,
        status: HumanStatus,
        by: &str,
    ) -> Result<(), DomainError> {
        self.apply_status_by(id, status, TaskEventKind::StatusSet, by)
    }

    /// Block a task with reasons. A task that is not blocked becomes blocked with a new
    /// block; a blocked task without an open block (an older store's) gains one. A task that
    /// already has an open block is refused: edit it with [`Self::edit_block`]. A draft with
    /// artifacts attaches them in the same change.
    ///
    /// No undo entry: this is how an agent hands a task back, and an entry of its own would
    /// take over the person's `ctrl+u` and let their last delete move to trash.
    pub fn block(&mut self, id: Uuid, draft: BlockDraft, by: &str) -> Result<(), DomainError> {
        self.open_block(id, draft, by).map(drop)
    }

    /// [`Self::block`], returning the undo leaves that reverse it.
    fn open_block(
        &mut self,
        id: Uuid,
        mut draft: BlockDraft,
        by: &str,
    ) -> Result<Vec<UndoEntry>, DomainError> {
        let artifacts = std::mem::take(&mut draft.artifacts);
        if !artifacts.is_empty() {
            self.check_takes_artifacts(id)?;
        }
        let task = self.task_mut(id)?;
        if task.block.as_ref().is_some_and(|block| !block.is_review()) {
            return Err(DomainError::AlreadyBlocked(id));
        }
        let at = SystemTime::now();
        close_record(task, at, by);
        let from = task.status;
        let (kind, detail) = if from == HumanStatus::Blocked {
            (TaskEventKind::BlockEdited, None)
        } else {
            (
                TaskEventKind::StatusSet,
                Some(EventDetail::status(from, HumanStatus::Blocked)),
            )
        };
        task.status = HumanStatus::Blocked;
        task.block = Some(Block::open(draft, by, at));
        record_event(task, kind, at, Some(by), detail);
        Ok(opened_record_undo(task, from, &artifacts, by, at))
    }

    /// Block an ordered set with one draft as one atomic, undoable action. Tasks that
    /// already have an open block are left as they are. Duplicate ids keep their first
    /// position. Returns whether any task changed.
    pub fn block_batch(
        &mut self,
        ids: &[Uuid],
        draft: &BlockDraft,
        by: &str,
    ) -> Result<bool, DomainError> {
        let ids: Vec<_> = self
            .prevalidate_batch_ids(ids)?
            .into_iter()
            .filter(|id| {
                self.get(*id)
                    .is_some_and(|task| task.block.as_ref().is_none_or(Block::is_review))
            })
            .collect();
        if ids.is_empty() {
            return Ok(false);
        }
        let mut entries = Vec::with_capacity(ids.len());
        for id in ids {
            entries.extend(self.open_block(id, draft.clone(), by)?);
        }
        self.undo_stack.push(UndoEntry::Batch { entries });
        Ok(true)
    }

    /// Reverse [`Self::block_batch`] or [`Self::review_batch`] for one task: drop the record
    /// it opened and restore the earlier status, reopening the record that status had.
    pub(crate) fn restore_unblocked(
        &mut self,
        id: Uuid,
        previous: HumanStatus,
    ) -> Result<(), DomainError> {
        let task = self.task_mut(id)?;
        let from = task.status;
        task.block = None;
        task.status = previous;
        reopen_last_record(task, previous);
        record_event(
            task,
            TaskEventKind::StatusSet,
            SystemTime::now(),
            None,
            Some(EventDetail::status(from, previous)),
        );
        Ok(())
    }

    /// Put a task up for review with what was done, what to check and what is next. A task
    /// not in review enters it with a new round; one in review without an open round (an older
    /// store's) gains one. An open round is refused: edit it with [`Self::edit_review`]. A
    /// draft with artifacts attaches them under the new round in the same change. No undo
    /// entry, for the reason [`Self::block`] gives.
    pub fn review(&mut self, id: Uuid, draft: ReviewDraft, by: &str) -> Result<(), DomainError> {
        self.open_review(id, draft, by).map(drop)
    }

    /// [`Self::review`], returning the undo leaves that reverse it.
    fn open_review(
        &mut self,
        id: Uuid,
        mut draft: ReviewDraft,
        by: &str,
    ) -> Result<Vec<UndoEntry>, DomainError> {
        let artifacts = std::mem::take(&mut draft.artifacts);
        if !artifacts.is_empty() {
            self.check_takes_artifacts(id)?;
        }
        let task = self.task_mut(id)?;
        if task.block.as_ref().is_some_and(Block::is_review) {
            return Err(DomainError::AlreadyBlocked(id));
        }
        let at = SystemTime::now();
        close_record(task, at, by);
        let from = task.status;
        let (kind, detail) = if from == HumanStatus::Review {
            (TaskEventKind::ReviewEdited, None)
        } else {
            (
                TaskEventKind::StatusSet,
                Some(EventDetail::status(from, HumanStatus::Review)),
            )
        };
        task.status = HumanStatus::Review;
        task.block = Some(Block::open_review(draft, by, at, next_round(task)));
        record_event(task, kind, at, Some(by), detail);
        Ok(opened_record_undo(task, from, &artifacts, by, at))
    }

    /// Keep what an agent handed back for a task a person moved on meanwhile: the record goes
    /// to the paper trail closed, and the status and any open record stay the person's. No undo
    /// entry, like the hand-back it stands for.
    pub fn record_overtaken(
        &mut self,
        id: Uuid,
        handed_back: HandBack,
        by: &str,
    ) -> Result<(), DomainError> {
        let artifacts = match &handed_back {
            HandBack::Blocked(draft) => draft.artifacts.clone(),
            HandBack::Review(draft) => draft.artifacts.clone(),
        };
        if !artifacts.is_empty() {
            self.check_takes_artifacts(id)?;
        }
        let at = SystemTime::now();
        let task = self.task_mut(id)?;
        let open_round = u32::from(task.block.as_ref().is_some_and(Block::is_review));
        let (mut record, kind) = match handed_back {
            HandBack::Blocked(draft) => (Block::open(draft, by, at), TaskEventKind::BlockEdited),
            HandBack::Review(draft) => (
                Block::open_review(draft, by, at, next_round(task) + open_round),
                TaskEventKind::ReviewEdited,
            ),
        };
        record.closed_at = Some(at);
        record.closed_by = Some(by.to_string());
        let round = record.round;
        task.past_blocks.push(record);
        record_event(task, kind, at, Some(by), None);
        let events = attach(task, &artifacts, round, by, at);
        task.history.extend(events);
        Ok(())
    }

    /// Put an ordered set up for review with one draft as one atomic, undoable action. Tasks
    /// that already have an open round are left as they are. Returns whether any changed.
    pub fn review_batch(
        &mut self,
        ids: &[Uuid],
        draft: &ReviewDraft,
        by: &str,
    ) -> Result<bool, DomainError> {
        let ids: Vec<_> = self
            .prevalidate_batch_ids(ids)?
            .into_iter()
            .filter(|id| {
                self.get(*id)
                    .is_some_and(|task| !task.block.as_ref().is_some_and(Block::is_review))
            })
            .collect();
        if ids.is_empty() {
            return Ok(false);
        }
        let mut entries = Vec::with_capacity(ids.len());
        for id in ids {
            entries.extend(self.open_review(id, draft.clone(), by)?);
        }
        self.undo_stack.push(UndoEntry::Batch { entries });
        Ok(true)
    }

    /// Change the open review round's content and mark it edited: re-running review while the
    /// task is in review updates the same round. A replaced check list keeps the state of each
    /// check whose text is unchanged. An empty patch changes nothing. Artifacts attach under
    /// the open round, with no undo entry ([`Self::block`] says why).
    pub fn edit_review(&mut self, id: Uuid, patch: ReviewPatch) -> Result<bool, DomainError> {
        let artifacts = patch.artifacts.clone();
        self.edit_open_record(id, &artifacts, |state| state.edit_review_text(id, patch))
    }

    /// Run `edit` on the open record of `id`, then attach `artifacts` under its round, as one
    /// change. Returns whether either changed anything.
    fn edit_open_record(
        &mut self,
        id: Uuid,
        artifacts: &[ArtifactDraft],
        edit: impl FnOnce(&mut Self) -> Result<bool, DomainError>,
    ) -> Result<bool, DomainError> {
        if artifacts.is_empty() {
            return edit(self);
        }
        self.check_takes_artifacts(id)?;
        self.as_one_change(id, |state| {
            let edited = edit(state)?;
            let round = state
                .get(id)
                .and_then(|task| task.block.as_ref())
                .map_or(0, |block| block.round);
            let by = current_actor();
            let attached = state.attach_as_one_change(id, artifacts, round, &by)?;
            Ok(edited || attached > 0)
        })
    }

    /// Undo of a text edit on the open record: put `previous` back. The replies stay as they
    /// are now: marking one sent is no new revision, and an older copy would send it twice.
    pub(crate) fn restore_record(&mut self, id: Uuid, previous: Block) -> Result<(), DomainError> {
        let task = self.task_mut(id)?;
        let block = task.block.as_mut().ok_or(DomainError::NotBlocked(id))?;
        let replies = std::mem::take(&mut block.replies);
        let kind = if previous.is_review() {
            TaskEventKind::ReviewEdited
        } else {
            TaskEventKind::BlockEdited
        };
        *block = Block {
            replies,
            ..previous
        };
        record_mutation(task, kind);
        Ok(())
    }

    fn edit_review_text(&mut self, id: Uuid, patch: ReviewPatch) -> Result<bool, DomainError> {
        let task = self.task_mut(id)?;
        let block = task
            .block
            .as_mut()
            .filter(|block| block.is_review())
            .ok_or(DomainError::NotInReview(id))?;
        let mut next = block.clone();
        if let Some(done) = patch.done {
            next.done = done;
        }
        if let Some(checks) = patch.checks {
            next.checks = checks
                .into_iter()
                .map(|mut check| {
                    if let Some(old) = block.checks.iter().find(|old| old.text == check.text) {
                        check.state = old.state;
                    }
                    check
                })
                .collect();
        }
        if let Some(value) = patch.next {
            next.next = value;
        }
        if let Some(on) = patch.on {
            next.on = on;
        }
        if next == *block {
            return Ok(false);
        }
        let at = SystemTime::now();
        next.edited_at = Some(at);
        *block = next;
        record_mutation_at(task, TaskEventKind::ReviewEdited, at);
        Ok(true)
    }

    /// Set one check of the open review round. Returns whether it changed.
    pub fn set_check(
        &mut self,
        id: Uuid,
        index: usize,
        state: CheckState,
    ) -> Result<bool, DomainError> {
        let task = self.task_mut(id)?;
        let block = task
            .block
            .as_mut()
            .filter(|block| block.is_review())
            .ok_or(DomainError::NotInReview(id))?;
        let check = block
            .checks
            .get_mut(index)
            .ok_or(DomainError::UnknownCheck(index))?;
        if check.state == state {
            return Ok(false);
        }
        check.state = state;
        record_mutation(task, TaskEventKind::CheckSet);
        Ok(true)
    }

    /// Change the open block's content and mark it edited. An empty patch changes nothing.
    /// Artifacts attach to the task, with no undo entry ([`Self::block`] says why).
    pub fn edit_block(&mut self, id: Uuid, patch: BlockPatch) -> Result<bool, DomainError> {
        let artifacts = patch.artifacts.clone();
        self.edit_open_record(id, &artifacts, |state| state.edit_block_text(id, patch))
    }

    fn edit_block_text(&mut self, id: Uuid, patch: BlockPatch) -> Result<bool, DomainError> {
        let task = self.task_mut(id)?;
        let block = task
            .block
            .as_mut()
            .filter(|block| !block.is_review())
            .ok_or(DomainError::NotBlocked(id))?;
        let mut next = block.clone();
        if let Some(why) = patch.why {
            next.why = why;
        }
        if let Some(needs) = patch.needs {
            next.needs = needs;
        }
        if let Some(options) = patch.options {
            next.options = options;
        }
        if let Some(on) = patch.on {
            next.on = on;
        }
        if next == *block {
            return Ok(false);
        }
        let at = SystemTime::now();
        next.edited_at = Some(at);
        *block = next;
        record_mutation_at(task, TaskEventKind::BlockEdited, at);
        Ok(true)
    }

    /// Change who the open block or review round waits on, and nothing else: the record, its
    /// round, text, checks and replies stay. One `on_set` event and one undo entry. Returns
    /// whether it changed.
    pub fn set_on(&mut self, id: Uuid, on: BlockOn) -> Result<bool, DomainError> {
        self.set_on_batch(&[(id, on)])
    }

    /// [`Self::set_on`] for an ordered set, as one atomic action with one undo entry. Every
    /// task needs an open record; one without refuses the whole set (`NotBlocked`) before any
    /// change. Tasks already waiting on their value are left as they are.
    pub fn set_on_batch(&mut self, changes: &[(Uuid, BlockOn)]) -> Result<bool, DomainError> {
        let ids: Vec<Uuid> = changes.iter().map(|(id, _)| *id).collect();
        self.prevalidate_batch_ids(&ids)?;
        for (id, _) in changes {
            if self.get(*id).and_then(|task| task.block.as_ref()).is_none() {
                return Err(DomainError::NotBlocked(*id));
            }
        }
        let at = SystemTime::now();
        let mut entries = Vec::new();
        let mut seen = BTreeSet::new();
        for (id, on) in changes {
            if !seen.insert(*id) {
                continue;
            }
            let task = self.task_mut(*id)?;
            let Some(block) = task.block.as_mut() else {
                continue;
            };
            if block.on == *on {
                continue;
            }
            let previous = std::mem::replace(&mut block.on, on.clone());
            record_event(
                task,
                TaskEventKind::OnSet,
                at,
                None,
                on_detail(&previous, on),
            );
            entries.push(UndoEntry::SetOn {
                id: *id,
                previous,
                expected_revision: task.revision,
            });
        }
        if entries.is_empty() {
            return Ok(false);
        }
        self.undo_stack.push(if entries.len() == 1 {
            entries.pop().expect("one waiting-on undo")
        } else {
            UndoEntry::Batch { entries }
        });
        Ok(true)
    }

    /// Undo of [`Self::set_on`]: put `on` back on the same open record.
    pub(crate) fn restore_on(&mut self, id: Uuid, on: BlockOn) -> Result<(), DomainError> {
        let task = self.task_mut(id)?;
        let block = task.block.as_mut().ok_or(DomainError::NotBlocked(id))?;
        let previous = std::mem::replace(&mut block.on, on.clone());
        record_event(
            task,
            TaskEventKind::OnSet,
            SystemTime::now(),
            None,
            on_detail(&previous, &on),
        );
        Ok(())
    }

    /// Add a reply by `by` to the open block. Returns its index.
    pub fn reply(&mut self, id: Uuid, text: &str, by: &str) -> Result<usize, DomainError> {
        let text = block_text(Some(text), BlockField::Reply)
            .map_err(DomainError::TextTooLong)?
            .ok_or(DomainError::EmptyReply)?;
        let task = self.task_mut(id)?;
        let block = task.block.as_mut().ok_or(DomainError::NotBlocked(id))?;
        let at = SystemTime::now();
        block.replies.push(Reply {
            by: by.to_string(),
            at,
            text,
            edited: false,
            deleted: false,
            sent: false,
        });
        let index = block.replies.len() - 1;
        record_mutation_at(task, TaskEventKind::Replied, at);
        Ok(index)
    }

    /// Run several mutations of one task as one transaction: on success the task keeps the
    /// merge base it had before the first, so the locked save merges them as one change; on
    /// failure the task is restored.
    pub fn as_one_change<T>(
        &mut self,
        id: Uuid,
        change: impl FnOnce(&mut Self) -> Result<T, DomainError>,
    ) -> Result<T, DomainError> {
        let baseline = self.task_mut(id)?.clone();
        match change(self) {
            Ok(value) => {
                let task = self.task_mut(id)?;
                if task.revision != baseline.revision {
                    task.merge_base_revision =
                        baseline.merge_base_revision.or(Some(baseline.revision));
                }
                Ok(value)
            }
            Err(error) => {
                *self.task_mut(id)? = baseline;
                Err(error)
            }
        }
    }

    /// Rewrite one of the owner's live replies on the open block.
    pub fn edit_reply(&mut self, id: Uuid, index: usize, text: &str) -> Result<(), DomainError> {
        let text = block_text(Some(text), BlockField::Reply)
            .map_err(DomainError::TextTooLong)?
            .ok_or(DomainError::EmptyReply)?;
        let reply = self.owner_reply_mut(id, index)?;
        if reply.text == text {
            return Ok(());
        }
        reply.text = text;
        reply.edited = true;
        // The agent has not seen this text: the record's close sends it.
        reply.sent = false;
        record_mutation(self.task_mut(id)?, TaskEventKind::ReplyEdited);
        Ok(())
    }

    /// Soft-delete one of the owner's replies on the open block; a stub stays in place.
    pub fn delete_reply(&mut self, id: Uuid, index: usize) -> Result<(), DomainError> {
        self.owner_reply_mut(id, index)?.deleted = true;
        record_mutation(self.task_mut(id)?, TaskEventKind::ReplyDeleted);
        Ok(())
    }

    /// Mark your reply `index` on the open record as delivered to its agent on its own
    /// (`tsk reply --send`), so the record's close does not send it again. Only while that
    /// record is still `record` and the reply still reads `text`: a record closed and reopened
    /// since the reply was stored, or an edit since the send, leaves it unsent. Delivery bookkeeping, not a user
    /// action: no event, and undo entries follow the new revision. Returns whether it marked.
    pub fn mark_reply_sent(
        &mut self,
        id: Uuid,
        record: &BlockKey,
        index: usize,
        text: &str,
    ) -> Result<bool, DomainError> {
        let task = self.task_mut(id)?;
        let before = task.revision;
        let Some(reply) = task
            .block
            .as_mut()
            .filter(|block| block.key() == *record)
            .and_then(|block| block.replies.get_mut(index))
            .filter(|reply| {
                reply.is_owner() && !reply.deleted && !reply.sent && reply.text == text
            })
        else {
            return Ok(false);
        };
        reply.sent = true;
        task.merge_base_revision = Some(task.revision);
        task.revision = Uuid::new_v4();
        let after = task.revision;
        for entry in &mut self.undo_stack {
            entry.retarget(id, before, after);
        }
        Ok(true)
    }

    fn owner_reply_mut(&mut self, id: Uuid, index: usize) -> Result<&mut Reply, DomainError> {
        let task = self.task_mut(id)?;
        let block = task.block.as_mut().ok_or(DomainError::NotBlocked(id))?;
        block
            .replies
            .get_mut(index)
            .filter(|reply| reply.is_owner() && !reply.deleted)
            .ok_or(DomainError::UnknownReply(index))
    }

    /// Complete: set human status to `done`. Pushes an undo entry.
    pub fn complete(&mut self, id: Uuid) -> Result<(), DomainError> {
        let previous = self.task_mut(id)?.status;
        self.apply_status(id, HumanStatus::Done, TaskEventKind::Completed)?;
        let expected_revision = self.get(id).expect("completed task exists").revision;
        self.undo_stack.push(UndoEntry::Complete {
            id,
            previous,
            expected_revision,
        });
        Ok(())
    }

    /// Complete after cleanup mutated the same task in this unsaved transaction.
    ///
    /// The cleanup revision must keep its original durable merge base across the completion,
    /// while the completion alone remains the undoable part.
    pub fn complete_after_cleanup(&mut self, id: Uuid) -> Result<(), DomainError> {
        let cleanup_merge_base = self.task_mut(id)?.merge_base_revision;
        self.complete(id)?;
        if cleanup_merge_base.is_some() {
            self.task_mut(id)?.merge_base_revision = cleanup_merge_base;
        }
        Ok(())
    }

    /// Complete an ordered set of tasks as one atomic, undoable action.
    /// Duplicate ids keep their first position. Empty input is a no-op.
    pub fn complete_batch(&mut self, ids: &[Uuid]) -> Result<(), DomainError> {
        let ids: Vec<_> = self
            .prevalidate_batch_ids(ids)?
            .into_iter()
            .filter(|id| {
                self.get(*id)
                    .is_some_and(|task| task.status != HumanStatus::Done)
            })
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        let at = SystemTime::now();
        let mut entries = Vec::with_capacity(ids.len());
        for id in ids {
            let by = current_actor();
            let task = self.task_mut(id)?;
            let from = task.status;
            task.status = HumanStatus::Done;
            sync_block_with_status(task, at, &by);
            record_event(
                task,
                TaskEventKind::Completed,
                at,
                Some(&by),
                Some(EventDetail::status(from, HumanStatus::Done)),
            );
            entries.push(UndoEntry::Complete {
                id,
                previous: from,
                expected_revision: task.revision,
            });
            self.completed.push(id);
        }
        self.undo_stack.push(UndoEntry::Batch { entries });
        Ok(())
    }

    /// [`Self::complete_batch`] after cleanup mutated some of the same tasks in this unsaved
    /// transaction: each cleanup revision keeps its original durable merge base, and the
    /// completion of the whole set stays the one undoable part.
    pub fn complete_batch_after_cleanup(&mut self, ids: &[Uuid]) -> Result<(), DomainError> {
        let merge_bases = ids
            .iter()
            .filter_map(|id| self.get(*id).map(|task| (*id, task.merge_base_revision)))
            .collect::<Vec<_>>();
        self.complete_batch(ids)?;
        for (id, merge_base) in merge_bases {
            if merge_base.is_some() {
                self.task_mut(id)?.merge_base_revision = merge_base;
            }
        }
        Ok(())
    }

    /// Reopen a `done` task to `open` (inbox).
    pub fn reopen(&mut self, id: Uuid) -> Result<(), DomainError> {
        self.apply_status(id, HumanStatus::Open, TaskEventKind::Reopened)
    }

    /// Reverse a done: restore the status it left, reopening the block or review round that
    /// status had. Recorded as a reopen.
    pub(crate) fn restore_uncompleted(
        &mut self,
        id: Uuid,
        previous: HumanStatus,
    ) -> Result<(), DomainError> {
        self.restore_status_as(id, previous, TaskEventKind::Reopened)
    }

    /// Soft-delete: mark excluded from board views until restore. Stays in store.
    /// Pushes an undo entry so `undo` can restore.
    pub fn soft_delete(&mut self, id: Uuid) -> Result<(), DomainError> {
        // One moment for the delete and the links it drops, so the unlinks never read as a
        // later undoable action that would send the deleted task to trash at once.
        let at = SystemTime::now();
        let expected_revision = {
            let task = self.task_mut(id)?;
            task.soft_deleted = true;
            record_mutation_at(task, TaskEventKind::SoftDeleted, at);
            task.revision
        };
        let mut entries = vec![UndoEntry::SoftDelete {
            id,
            expected_revision,
        }];
        entries.extend(self.unlink_deleted(&[id], at));
        self.undo_stack.push(if entries.len() == 1 {
            entries.pop().expect("one delete undo")
        } else {
            UndoEntry::Batch { entries }
        });
        Ok(())
    }

    /// Soft-delete an ordered set of tasks as one atomic, undoable action.
    /// Duplicate ids keep their first position. Empty input is a no-op.
    pub fn soft_delete_batch(&mut self, ids: &[Uuid]) -> Result<(), DomainError> {
        let ids: Vec<_> = self
            .prevalidate_batch_ids(ids)?
            .into_iter()
            .filter(|id| self.get(*id).is_some_and(|task| !task.soft_deleted))
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        let at = SystemTime::now();
        let mut entries = Vec::with_capacity(ids.len());
        for id in ids.iter().copied() {
            let task = self.task_mut(id)?;
            task.soft_deleted = true;
            record_mutation_at(task, TaskEventKind::SoftDeleted, at);
            entries.push(UndoEntry::SoftDelete {
                id,
                expected_revision: task.revision,
            });
        }
        entries.extend(self.unlink_deleted(&ids, at));
        self.undo_stack.push(UndoEntry::Batch { entries });
        Ok(())
    }

    /// Clear soft-delete so the task can reappear in views.
    pub fn restore(&mut self, id: Uuid) -> Result<(), DomainError> {
        let task = self.task_mut(id)?;
        task.soft_deleted = false;
        record_mutation(task, TaskEventKind::Restored);
        Ok(())
    }

    /// Archive: keep the task but off every working lens. Human status is untouched
    /// and no undo entry is pushed. Returns `Ok(false)` when the flag already has the
    /// requested value: no event, no revision change.
    pub fn archive_task(&mut self, id: Uuid) -> Result<bool, DomainError> {
        self.set_archived(id, true, TaskEventKind::Archived)
    }

    /// Clear the archived flag. Same contract as [`DomainState::archive_task`].
    pub fn unarchive_task(&mut self, id: Uuid) -> Result<bool, DomainError> {
        self.set_archived(id, false, TaskEventKind::Unarchived)
    }

    /// Archive each of `ids` that is not archived and unarchive each that is, as one undoable
    /// action: one [`UndoEntry::Archive`] for a single task, an [`UndoEntry::Batch`] for a
    /// marked set. All or nothing. Returns whether any task changed.
    pub fn file_tasks(&mut self, ids: &[Uuid], marked: bool) -> Result<bool, DomainError> {
        let ids = self.prevalidate_batch_ids(ids)?;
        let baseline = self.clone();
        let mut entries = Vec::new();
        for id in ids {
            let previous = self.task_mut(id)?.archived;
            let changed = if previous {
                self.unarchive_task(id)
            } else {
                self.archive_task(id)
            };
            match changed {
                Ok(true) => entries.push(UndoEntry::Archive {
                    id,
                    previous,
                    expected_revision: self.task_mut(id)?.revision,
                }),
                Ok(false) => {}
                Err(error) => {
                    *self = baseline;
                    return Err(error);
                }
            }
        }
        if entries.is_empty() {
            return Ok(false);
        }
        self.undo_stack.push(if marked {
            UndoEntry::Batch { entries }
        } else {
            entries.pop().expect("one archive undo")
        });
        Ok(true)
    }

    /// Reverse an archive or unarchive: put the `previous` flag back.
    pub(crate) fn restore_archived(&mut self, id: Uuid, previous: bool) -> Result<(), DomainError> {
        let kind = if previous {
            TaskEventKind::Archived
        } else {
            TaskEventKind::Unarchived
        };
        self.set_archived(id, previous, kind).map(|_| ())
    }

    fn set_archived(
        &mut self,
        id: Uuid,
        archived: bool,
        kind: TaskEventKind,
    ) -> Result<bool, DomainError> {
        let task = self.task_mut(id)?;
        if task.soft_deleted {
            return Err(DomainError::SoftDeleted(id));
        }
        if task.archived == archived {
            return Ok(false);
        }
        task.archived = archived;
        record_mutation(task, kind);
        Ok(true)
    }

    /// Assign one task and make the change undoable.
    pub fn assign(&mut self, id: Uuid, assignee: Option<Assignee>) -> Result<bool, DomainError> {
        self.assign_batch(&[id], assignee)
    }

    /// Assign an ordered set as one atomic, undoable action. The same name with another kind
    /// counts as a change.
    pub fn assign_batch(
        &mut self,
        ids: &[Uuid],
        assignee: Option<Assignee>,
    ) -> Result<bool, DomainError> {
        let ids = self.prevalidate_batch_ids(ids)?;
        // Assigning a removed name again puts it back on the picker, undone with the assignment.
        let shown = self.show_assigned(assignee.as_ref());
        let changed = ids
            .into_iter()
            .filter(|id| {
                self.get(*id)
                    .is_some_and(|task| task.assigned() != assignee)
            })
            .collect::<Vec<_>>();
        if changed.is_empty() {
            // Nothing to reassign: only the name came back, and that alone is the undo.
            return Ok(shown.map(|entry| self.undo_stack.push(entry)).is_some());
        }
        let at = SystemTime::now();
        let name = assignee.as_ref().map(|assignee| assignee.name.clone());
        let mut entries = Vec::with_capacity(changed.len());
        for id in changed {
            let task = self.task_mut(id)?;
            let previous = task.assignee.clone();
            let previous_kind = task.assignee_kind;
            task.set_assigned(assignee.clone());
            record_event(
                task,
                TaskEventKind::Assigned,
                at,
                None,
                assigned_detail(&name),
            );
            entries.push(UndoEntry::Assign {
                id,
                previous,
                previous_kind,
                expected_revision: task.revision,
            });
        }
        entries.extend(shown);
        self.undo_stack.push(if entries.len() == 1 {
            entries.pop().expect("one assignment undo")
        } else {
            UndoEntry::Batch { entries }
        });
        Ok(true)
    }

    pub(crate) fn restore_assignee(
        &mut self,
        id: Uuid,
        assignee: Option<String>,
        kind: AssigneeKind,
    ) -> Result<(), DomainError> {
        let task = self.task_mut(id)?;
        let detail = assigned_detail(&assignee);
        task.set_assigned(assignee.map(|name| Assignee { name, kind }));
        record_event(
            task,
            TaskEventKind::Assigned,
            SystemTime::now(),
            None,
            detail,
        );
        Ok(())
    }

    /// Set one task's explicit dispatch base and make the change undoable.
    pub fn set_base(&mut self, id: Uuid, base: Option<String>) -> Result<bool, DomainError> {
        self.set_base_batch(&[id], base)
    }

    /// Set an ordered task set's explicit dispatch base as one atomic, undoable action.
    pub fn set_base_batch(
        &mut self,
        ids: &[Uuid],
        base: Option<String>,
    ) -> Result<bool, DomainError> {
        let ids = self.prevalidate_batch_ids(ids)?;
        let changed = ids
            .into_iter()
            .filter(|id| self.get(*id).is_some_and(|task| task.base != base))
            .collect::<Vec<_>>();
        if changed.is_empty() {
            return Ok(false);
        }
        let at = SystemTime::now();
        let mut entries = Vec::with_capacity(changed.len());
        for id in changed {
            let task = self.task_mut(id)?;
            let previous = task.base.clone();
            task.base = base.clone();
            record_event(task, TaskEventKind::BaseSet, at, None, base_detail(&base));
            entries.push(UndoEntry::SetBase {
                id,
                previous,
                expected_revision: task.revision,
            });
        }
        self.undo_stack.push(if entries.len() == 1 {
            entries.pop().expect("one base undo")
        } else {
            UndoEntry::Batch { entries }
        });
        Ok(true)
    }

    pub(crate) fn restore_base(
        &mut self,
        id: Uuid,
        base: Option<String>,
    ) -> Result<(), DomainError> {
        let task = self.task_mut(id)?;
        let detail = base_detail(&base);
        task.base = base;
        record_event(
            task,
            TaskEventKind::BaseSet,
            SystemTime::now(),
            None,
            detail,
        );
        Ok(())
    }

    /// Set the environment a task runs on, or clear it, and make the change undoable.
    /// `Ok(false)` when it already holds. A task whose dispatch is not cleaned up refuses.
    pub fn set_task_env(&mut self, id: Uuid, env: Option<EnvId>) -> Result<bool, DomainError> {
        self.set_env_batch(&[id], env)
    }

    /// [`Self::set_task_env`] for an ordered task set, as one atomic, undoable action: one task
    /// that refuses leaves every other as it was.
    pub fn set_env_batch(&mut self, ids: &[Uuid], env: Option<EnvId>) -> Result<bool, DomainError> {
        let mut changed = Vec::new();
        for id in self.prevalidate_batch_ids(ids)? {
            if self.env_changes(id, &env)? {
                changed.push(id);
            }
        }
        let mut entries = Vec::with_capacity(changed.len());
        for id in changed {
            let previous = self.task_mut(id)?.env.clone();
            self.restore_env(id, env.clone())?;
            entries.push(UndoEntry::SetEnv {
                id,
                previous,
                expected_revision: self.task_mut(id)?.revision,
            });
        }
        let entry = match entries.len() {
            0 => return Ok(false),
            1 => entries.pop().expect("one environment undo"),
            _ => UndoEntry::Batch { entries },
        };
        self.undo_stack.push(entry);
        Ok(true)
    }

    /// Set or clear the environment a task runs on as an edit, with no undo entry (the CLI's
    /// `edit --env`). `Ok(false)` when it already holds. A task whose dispatch is not cleaned up
    /// refuses.
    pub fn edit_env(&mut self, id: Uuid, env: Option<EnvId>) -> Result<bool, DomainError> {
        if !self.env_changes(id, &env)? {
            return Ok(false);
        }
        self.restore_env(id, env).map(|()| true)
    }

    /// Whether sending the task to `env` changes it. Its agent works where it was launched, so
    /// until that dispatch is cleaned up the task cannot say otherwise.
    fn env_changes(&self, id: Uuid, env: &Option<EnvId>) -> Result<bool, DomainError> {
        if let Some(env) = env {
            self.check_environment(env)?;
        }
        let task = self.get(id).ok_or(DomainError::UnknownId(id))?;
        if task.env == *env {
            return Ok(false);
        }
        if task.dispatch.as_ref().is_some_and(|run| !run.cleaned) {
            return Err(DomainError::ActiveDispatch(id));
        }
        Ok(true)
    }

    /// Give a task created in this same mutation the environment it runs on. Part of the
    /// creation, so no event of its own.
    pub fn set_env_on_create(&mut self, id: Uuid, env: Option<EnvId>) -> Result<(), DomainError> {
        if let Some(env) = &env {
            self.check_environment(env)?;
        }
        self.task_mut(id)?.env = env;
        Ok(())
    }

    /// Put `env` on a task without recording undo.
    pub(crate) fn restore_env(&mut self, id: Uuid, env: Option<EnvId>) -> Result<(), DomainError> {
        let task = self.task_mut(id)?;
        let detail = env_detail(&env);
        task.env = env;
        record_event(task, TaskEventKind::EnvSet, SystemTime::now(), None, detail);
        Ok(())
    }

    /// Record one successful launch and set human status to started as one mutation.
    /// Dispatch is external and deliberately creates no undo entry.
    pub fn record_dispatch(&mut self, id: Uuid, dispatch: Dispatch) -> Result<(), DomainError> {
        self.record_dispatch_with_status(id, dispatch, true)
    }

    /// Record a dispatch, and start the task only when `start` is set: a bulk launch landing
    /// after the human changed the task's status records the agent but keeps that status.
    pub fn record_dispatch_with_status(
        &mut self,
        id: Uuid,
        mut dispatch: Dispatch,
        start: bool,
    ) -> Result<(), DomainError> {
        let by = current_actor();
        let task = self.task_mut(id)?;
        dispatch.cleaned = false;
        let at = dispatch.at;
        let from = task.status;
        if start {
            task.status = HumanStatus::Started;
            sync_block_with_status(task, at, &by);
        }
        let detail = EventDetail {
            from: (task.status != from).then_some(from),
            to: (task.status != from).then_some(task.status),
            base: dispatch.base.clone(),
            branch: Some(dispatch.branch.clone()),
            sha: dispatch
                .base_commit
                .as_deref()
                .map(|commit| commit.chars().take(7).collect()),
            relaunch: task.dispatch.is_some(),
            env: dispatch.env.clone(),
            ..EventDetail::default()
        };
        task.dispatch = Some(dispatch);
        record_event(task, TaskEventKind::Dispatched, at, Some(&by), Some(detail));
        Ok(())
    }

    /// Record a dispatch on a task someone changed while its agent launched, status untouched.
    /// The launch is not their action: undo entries that expected the revision before it follow
    /// it, so undo still reverses what they did, and a delete stays out of trash.
    pub fn record_dispatch_keeping_undo(
        &mut self,
        id: Uuid,
        dispatch: Dispatch,
    ) -> Result<(), DomainError> {
        let before = self.task_mut(id)?.revision;
        self.record_dispatch_with_status(id, dispatch, false)?;
        let after = self.task_mut(id)?.revision;
        for entry in &mut self.undo_stack {
            entry.retarget(id, before, after);
        }
        Ok(())
    }

    /// Make a start that dispatched undoable: call right after the launch is recorded. Undo
    /// restores `previous` only; the agent keeps running and the record stays.
    pub fn push_start_undo(&mut self, id: Uuid, previous: HumanStatus) -> Result<(), DomainError> {
        let expected_revision = self.task_mut(id)?.revision;
        self.undo_stack.push(UndoEntry::Start {
            id,
            previous,
            expected_revision,
        });
        Ok(())
    }

    /// Start `ids` (plain, no launch) as one undo step: one [`UndoEntry::Start`] per task in an
    /// [`UndoEntry::Batch`]. Tasks already started are skipped. Returns whether any changed.
    pub fn start_batch(&mut self, ids: &[Uuid]) -> Result<bool, DomainError> {
        let ids: Vec<_> = self
            .prevalidate_batch_ids(ids)?
            .into_iter()
            .filter(|id| {
                self.get(*id)
                    .is_some_and(|task| task.status != HumanStatus::Started)
            })
            .collect();
        if ids.is_empty() {
            return Ok(false);
        }
        let mut entries = Vec::with_capacity(ids.len());
        for id in ids {
            let previous = self.task_mut(id)?.status;
            self.set_status(id, HumanStatus::Started)?;
            entries.push(UndoEntry::Start {
                id,
                previous,
                expected_revision: self.task_mut(id)?.revision,
            });
        }
        self.undo_stack.push(UndoEntry::Batch { entries });
        Ok(true)
    }

    /// Reverse a start or a plain status change: restore the earlier status. A change out of
    /// `blocked` or `review` closed that record, so going back reopens it rather than an empty
    /// one. Undoing a reopen puts a task back to done without releasing what runs after it:
    /// the release belonged to the original done, and nothing here could undo it.
    pub(crate) fn restore_status(
        &mut self,
        id: Uuid,
        previous: HumanStatus,
    ) -> Result<(), DomainError> {
        self.restore_status_as(id, previous, TaskEventKind::StatusSet)
    }

    fn restore_status_as(
        &mut self,
        id: Uuid,
        previous: HumanStatus,
        kind: TaskEventKind,
    ) -> Result<(), DomainError> {
        let by = current_actor();
        let task = self.task_mut(id)?;
        let from = task.status;
        task.status = previous;
        reopen_last_record(task, previous);
        let at = SystemTime::now();
        sync_block_with_status(task, at, &by);
        record_event(
            task,
            kind,
            at,
            Some(&by),
            Some(EventDetail::status(from, previous)),
        );
        Ok(())
    }

    /// Set `ids` to `status` as one undoable action: one [`UndoEntry::Status`] for a single
    /// task, an [`UndoEntry::Batch`] for a marked set. Tasks already there are skipped; a done
    /// going back to open is recorded as a reopen. All or nothing. Returns whether any changed.
    pub fn change_status(
        &mut self,
        ids: &[Uuid],
        status: HumanStatus,
        marked: bool,
    ) -> Result<bool, DomainError> {
        let ids = self.prevalidate_batch_ids(ids)?;
        let baseline = self.clone();
        let mut entries = Vec::new();
        for id in ids {
            let previous = self.task_mut(id)?.status;
            if previous == status {
                continue;
            }
            let kind = if previous == HumanStatus::Done && status == HumanStatus::Open {
                TaskEventKind::Reopened
            } else {
                TaskEventKind::StatusSet
            };
            if let Err(error) = self.apply_status(id, status, kind) {
                *self = baseline;
                return Err(error);
            }
            entries.push(UndoEntry::Status {
                id,
                previous,
                expected_revision: self.task_mut(id)?.revision,
            });
        }
        if entries.is_empty() {
            return Ok(false);
        }
        self.undo_stack.push(if marked {
            UndoEntry::Batch { entries }
        } else {
            entries.pop().expect("one status undo")
        });
        Ok(true)
    }

    /// Run `change` on task `id` and make what it did to the steps undoable as one
    /// [`UndoEntry::Steps`]. A change that leaves the steps as they were pushes nothing.
    pub fn with_steps_undo<T>(
        &mut self,
        id: Uuid,
        change: impl FnOnce(&mut Self) -> Result<T, DomainError>,
    ) -> Result<T, DomainError> {
        let previous = self.task_mut(id)?.steps.clone();
        let value = change(self)?;
        let task = self.task_mut(id)?;
        if task.steps != previous {
            let expected_revision = task.revision;
            self.undo_stack.push(UndoEntry::Steps {
                id,
                previous,
                expected_revision,
            });
        }
        Ok(value)
    }

    /// Reverse a steps change: put `previous` back, journaling each step it adds back, removes,
    /// renames, or ticks.
    pub(crate) fn restore_steps(
        &mut self,
        id: Uuid,
        previous: Vec<Step>,
    ) -> Result<(), DomainError> {
        let task = self.task_mut(id)?;
        let mut kinds = Vec::new();
        for step in &previous {
            match task.steps.iter().find(|current| current.id == step.id) {
                None => kinds.push(TaskEventKind::StepAdded),
                Some(current) => {
                    if current.text != step.text {
                        kinds.push(TaskEventKind::StepRenamed);
                    }
                    if current.done != step.done {
                        kinds.push(if step.done {
                            TaskEventKind::StepChecked
                        } else {
                            TaskEventKind::StepUnchecked
                        });
                    }
                }
            }
        }
        kinds.extend(
            task.steps
                .iter()
                .filter(|current| !previous.iter().any(|step| step.id == current.id))
                .map(|_| TaskEventKind::StepRemoved),
        );
        task.steps = previous;
        let mut kinds = kinds.into_iter();
        record_mutation(task, kinds.next().unwrap_or(TaskEventKind::Edited));
        let at = task.updated_at;
        task.history
            .extend(kinds.map(|kind| event(kind, at, None, None)));
        Ok(())
    }

    /// Mark the retained dispatch record cleaned without changing human status, recording what
    /// the cleanup did.
    pub fn record_dispatch_cleaned(
        &mut self,
        id: Uuid,
        outcome: CleanupOutcome,
    ) -> Result<(), DomainError> {
        let task = self.task_mut(id)?;
        let dispatch = task.dispatch.as_mut().ok_or(DomainError::UnknownId(id))?;
        dispatch.cleaned = true;
        record_event(
            task,
            TaskEventKind::Cleaned,
            SystemTime::now(),
            None,
            Some(EventDetail {
                outcome: Some(outcome),
                ..EventDetail::default()
            }),
        );
        Ok(())
    }

    /// [`Self::record_dispatch_cleaned`] for a cleanup that landed after its task's completion
    /// was saved (the board cleans off the event loop). Cleaned is host bookkeeping, not a user
    /// action: undo entries that expected the pre-cleanup revision follow it, so undo still
    /// reverses the completion.
    pub fn record_dispatch_cleaned_keeping_undo(
        &mut self,
        id: Uuid,
        outcome: CleanupOutcome,
    ) -> Result<(), DomainError> {
        let before = self.task_mut(id)?.revision;
        self.record_dispatch_cleaned(id, outcome)?;
        let after = self.task_mut(id)?.revision;
        for entry in &mut self.undo_stack {
            entry.retarget(id, before, after);
        }
        Ok(())
    }

    /// Edit title, notes, scope, and thread together. Title uses the same non-empty trim rule as create.
    pub fn edit(
        &mut self,
        id: Uuid,
        title: impl AsRef<str>,
        notes: Option<String>,
        scope: TaskScope,
        thread: Option<String>,
    ) -> Result<(), DomainError> {
        self.edit_task(
            id,
            &TaskEdit {
                title: Some(title.as_ref().to_string()),
                notes: Some(notes),
                scope: Some(scope),
                thread: Some(thread),
                ..TaskEdit::default()
            },
        )
    }

    /// Edit ordinary fields, assignee, and base without creating a standalone undo entry.
    #[allow(clippy::too_many_arguments)]
    pub fn edit_with_assignee_and_base(
        &mut self,
        id: Uuid,
        title: impl AsRef<str>,
        notes: Option<String>,
        scope: TaskScope,
        thread: Option<String>,
        assignee: Option<Assignee>,
        base: Option<String>,
    ) -> Result<(), DomainError> {
        self.edit_task(
            id,
            &TaskEdit {
                title: Some(title.as_ref().to_string()),
                notes: Some(notes),
                scope: Some(scope),
                thread: Some(thread),
                assignee: Some(assignee),
                base: Some(base),
                ..TaskEdit::default()
            },
        )
    }

    /// Atomically apply the fields, prerequisites, and step changes `edit` names, leaving every
    /// other field as the task has it.
    ///
    /// All input is validated before the task changes. The edit takes one revision based on
    /// the pre-edit task, which keeps a locked store save mergeable instead of making each
    /// staged step point at the previous staged revision. Duplicate changes collapse to one;
    /// removal wins over a rename of the same step, and unchanged text is not journaled.
    pub fn edit_task(&mut self, id: Uuid, edit: &TaskEdit) -> Result<(), DomainError> {
        let title = edit.title.as_deref().map(str::trim);
        if title.is_some_and(str::is_empty) {
            return Err(DomainError::EmptyTitle);
        }
        if edit
            .step_renames
            .iter()
            .map(|(_, text)| text)
            .chain(&edit.step_adds)
            .any(|text| text.trim().is_empty())
        {
            return Err(DomainError::EmptyStepText);
        }
        let due = edit.due.clone().map(super::due::stored_due).transpose()?;
        let after = edit.after.as_deref().map(super::after::dedupe);
        let current = self.get(id).ok_or(DomainError::UnknownId(id))?;
        if let Some(after) = after.as_ref().filter(|after| **after != current.after) {
            self.check_after(id, after)?;
        }
        let task = self.task_mut(id)?;
        let removals = edit.step_removals.iter().copied().collect::<BTreeSet<_>>();
        let renames = edit
            .step_renames
            .iter()
            .map(|(step_id, text)| (*step_id, text.trim().to_string()))
            .collect::<BTreeMap<_, _>>();
        for step_id in renames.keys().chain(removals.iter()) {
            if !task.steps.iter().any(|step| step.id == *step_id) {
                return Err(DomainError::UnknownStep(*step_id));
            }
        }
        let actual_renames = renames
            .into_iter()
            .filter(|(step_id, text)| {
                !removals.contains(step_id)
                    && task
                        .steps
                        .iter()
                        .any(|step| step.id == *step_id && step.text != *text)
            })
            .collect::<Vec<_>>();
        let actual_removals = task
            .steps
            .iter()
            .filter(|step| removals.contains(&step.id))
            .map(|step| step.id)
            .collect::<Vec<_>>();

        let before = task.clone();
        if let Some(title) = title {
            task.title = title.to_string();
        }
        if let Some(notes) = &edit.notes {
            task.notes.clone_from(notes);
        }
        if let Some(scope) = &edit.scope {
            task.scope = scope.clone();
        }
        if let Some(thread) = &edit.thread {
            task.thread.clone_from(thread);
        }
        if let Some(assignee) = &edit.assignee {
            task.set_assigned(assignee.clone());
        }
        if let Some(base) = &edit.base {
            task.base.clone_from(base);
        }
        if let Some(due) = due {
            task.due = due;
        }
        if let Some(after) = after {
            task.after_ids = super::after::ids_beside(&after, task);
            task.after = after;
        }
        task.steps.retain(|step| !removals.contains(&step.id));
        for (step_id, text) in &actual_renames {
            if let Some(step) = task.steps.iter_mut().find(|step| step.id == *step_id) {
                step.text.clone_from(text);
            }
        }
        let added: Vec<Step> = edit
            .step_adds
            .iter()
            .map(|text| Step {
                id: Uuid::new_v4(),
                text: text.trim().to_string(),
                done: false,
            })
            .collect();
        let added_count = added.len();
        // Adds land after their anchor step, or at the end when it is absent or removed.
        let insert_at = edit
            .step_adds_after
            .and_then(|anchor| task.steps.iter().position(|step| step.id == anchor))
            .map_or(task.steps.len(), |anchor| anchor + 1);
        task.steps.splice(insert_at..insert_at, added);
        let fields = edited_fields(&before, task);
        record_event(
            task,
            TaskEventKind::Edited,
            SystemTime::now(),
            None,
            edited_detail(fields),
        );
        let at = task.updated_at;
        let changed_assignee = task.assigned() != before.assigned();
        if changed_assignee {
            let detail = assigned_detail(&task.assignee);
            task.history
                .push(event(TaskEventKind::Assigned, at, None, detail));
        }
        if task.base != before.base {
            let detail = base_detail(&task.base);
            task.history
                .push(event(TaskEventKind::BaseSet, at, None, detail));
        }
        task.history.extend(
            actual_renames
                .iter()
                .map(|_| event(TaskEventKind::StepRenamed, at, None, None)),
        );
        task.history.extend(
            actual_removals
                .iter()
                .map(|_| event(TaskEventKind::StepRemoved, at, None, None)),
        );
        task.history
            .extend((0..added_count).map(|_| event(TaskEventKind::StepAdded, at, None, None)));
        let shown = task.assigned();
        if changed_assignee {
            self.show_assigned(shown.as_ref());
        }
        Ok(())
    }

    /// Add one step at the end of the task's steps.
    ///
    /// Trims text and refuses empty-after-trim. Returns the new step's id.
    /// Never touches status, scope, or notes.
    pub fn add_step(&mut self, task_id: Uuid, text: impl AsRef<str>) -> Result<Uuid, DomainError> {
        self.insert_step(task_id, text, usize::MAX)
    }

    /// Insert one step at `index` in the task's steps; an index past the end appends.
    ///
    /// Trims text and refuses empty-after-trim. Returns the new step's id.
    /// Never touches status, scope, or notes.
    pub fn insert_step(
        &mut self,
        task_id: Uuid,
        text: impl AsRef<str>,
        index: usize,
    ) -> Result<Uuid, DomainError> {
        let text = text.as_ref().trim();
        if text.is_empty() {
            return Err(DomainError::EmptyStepText);
        }
        let task = self.task_mut(task_id)?;
        let step = Step {
            id: Uuid::new_v4(),
            text: text.to_string(),
            done: false,
        };
        let step_id = step.id;
        let index = index.min(task.steps.len());
        task.steps.insert(index, step);
        record_mutation(task, TaskEventKind::StepAdded);
        Ok(step_id)
    }

    /// Move one step so it ends at `index` in the task's steps (clamped to the last slot).
    ///
    /// The step keeps its id, text, and done flag, so its short id never changes. Returns
    /// whether the order changed; a move onto its own slot records nothing. A move journals
    /// as a plain `Edited`: `StepRenamed` would read as a rename, and a dedicated event kind
    /// would be a store format change.
    pub fn move_step(
        &mut self,
        task_id: Uuid,
        step_id: Uuid,
        index: usize,
    ) -> Result<bool, DomainError> {
        let task = self.task_mut(task_id)?;
        let from = task
            .steps
            .iter()
            .position(|step| step.id == step_id)
            .ok_or(DomainError::UnknownStep(step_id))?;
        let to = index.min(task.steps.len() - 1);
        if from == to {
            return Ok(false);
        }
        let step = task.steps.remove(from);
        task.steps.insert(to, step);
        record_mutation(task, TaskEventKind::Edited);
        Ok(true)
    }

    /// Flip one step's done flag.
    ///
    /// Journals `StepChecked` when the step turns done and `StepUnchecked`
    /// when it turns open. Never touches status, scope, or notes; completing
    /// the steps never completes the task.
    pub fn toggle_step(&mut self, task_id: Uuid, step_id: Uuid) -> Result<(), DomainError> {
        let task = self.task_mut(task_id)?;
        let step = task
            .steps
            .iter_mut()
            .find(|step| step.id == step_id)
            .ok_or(DomainError::UnknownStep(step_id))?;
        step.done = !step.done;
        let kind = if step.done {
            TaskEventKind::StepChecked
        } else {
            TaskEventKind::StepUnchecked
        };
        record_mutation(task, kind);
        Ok(())
    }

    /// Rename one step. Trims text and refuses empty-after-trim.
    /// Never touches status, scope, or notes.
    pub fn rename_step(
        &mut self,
        task_id: Uuid,
        step_id: Uuid,
        text: impl AsRef<str>,
    ) -> Result<(), DomainError> {
        let text = text.as_ref().trim();
        if text.is_empty() {
            return Err(DomainError::EmptyStepText);
        }
        let task = self.task_mut(task_id)?;
        let step = task
            .steps
            .iter_mut()
            .find(|step| step.id == step_id)
            .ok_or(DomainError::UnknownStep(step_id))?;
        step.text = text.to_string();
        record_mutation(task, TaskEventKind::StepRenamed);
        Ok(())
    }

    /// Remove one step by id. Never touches status, scope, or notes.
    pub fn remove_step(&mut self, task_id: Uuid, step_id: Uuid) -> Result<(), DomainError> {
        let task = self.task_mut(task_id)?;
        let index = task
            .steps
            .iter()
            .position(|step| step.id == step_id)
            .ok_or(DomainError::UnknownStep(step_id))?;
        task.steps.remove(index);
        record_mutation(task, TaskEventKind::StepRemoved);
        Ok(())
    }

    fn apply_status(
        &mut self,
        id: Uuid,
        status: HumanStatus,
        kind: TaskEventKind,
    ) -> Result<(), DomainError> {
        self.apply_status_by(id, status, kind, &current_actor())
    }

    fn apply_status_by(
        &mut self,
        id: Uuid,
        status: HumanStatus,
        kind: TaskEventKind,
        by: &str,
    ) -> Result<(), DomainError> {
        let task = self.task_mut(id)?;
        let at = SystemTime::now();
        let from = task.status;
        task.status = status;
        sync_block_with_status(task, at, by);
        record_event(
            task,
            kind,
            at,
            Some(by),
            Some(EventDetail::status(from, status)),
        );
        if status == HumanStatus::Done && from != HumanStatus::Done {
            self.completed.push(id);
        }
        Ok(())
    }

    pub(super) fn prevalidate_batch_ids(&self, ids: &[Uuid]) -> Result<Vec<Uuid>, DomainError> {
        let mut seen = BTreeSet::new();
        let mut ordered = Vec::with_capacity(ids.len());
        for id in ids.iter().copied() {
            if seen.insert(id) {
                if self.get(id).is_none() {
                    return Err(DomainError::UnknownId(id));
                }
                ordered.push(id);
            }
        }
        Ok(ordered)
    }

    pub(super) fn task_mut(&mut self, id: Uuid) -> Result<&mut Task, DomainError> {
        let position = self.position(id).ok_or(DomainError::UnknownId(id))?;
        Ok(self.task_at_mut(position))
    }

    /// Each task's position by id, for a pass that looks up many tasks while it changes them.
    fn positions(&self) -> std::collections::HashMap<Uuid, usize> {
        self.tasks
            .iter()
            .enumerate()
            .map(|(position, task)| (task.id, position))
            .collect()
    }

    /// Merge a fresh disk snapshot into local presentation state. Disk wins divergent tasks
    /// because this method has no mutation baseline and must not guess with wall-clock
    /// timestamps.
    pub fn merge_tasks_from_disk(&mut self, other: &DomainState) {
        self.was_saved |= other.was_saved;
        self.board_generation = other.board_generation;
        let mut positions = self.positions();
        let tasks = self.tasks_mut();
        for incoming in &other.tasks {
            match positions.get(&incoming.id) {
                // Settling a prerequisite named by id takes no revision.
                Some(&position)
                    if tasks[position].revision != incoming.revision
                        || tasks[position].after_ids != incoming.after_ids =>
                {
                    tasks[position] = Arc::clone(incoming);
                }
                Some(_) => {}
                None => {
                    positions.insert(incoming.id, tasks.len());
                    tasks.push(Arc::clone(incoming));
                }
            }
        }
        self.merge_project_records(&other.projects);
        self.merge_hidden_assignees(&other.hidden_assignees);
        self.merge_environments(&other.environments);
        self.drop_tasks_trashed_elsewhere(other);
        self.merge_undo_entries(other);
    }

    /// Merge one local save intent under the store lock without using wall-clock ordering.
    /// A locally changed task is accepted only when the disk still has the revision it changed
    /// from; otherwise the caller receives a typed save failure instead of overwriting a newer
    /// concurrent mutation.
    pub fn merge_for_save(&mut self, disk: &DomainState) -> Result<(), String> {
        let mut positions = self.positions();
        let tasks = self.tasks_mut();
        for incoming in &disk.tasks {
            let Some(&position) = positions.get(&incoming.id) else {
                positions.insert(incoming.id, tasks.len());
                tasks.push(Arc::clone(incoming));
                continue;
            };
            let local = &mut tasks[position];
            if local.revision == incoming.revision || local.merge_base_revision.is_none() {
                // This local copy did not mutate the task, so fresh disk state wins.
                *local = Arc::clone(incoming);
            } else if local.merge_base_revision == Some(incoming.revision) {
                // The disk still holds exactly the version this local mutation was based on.
            } else {
                return Err(format!("task {} changed during save", local.id));
            }
        }
        self.next_task_number = self.next_task_number.max(disk.next_task_number);
        self.next_notice_number = self.next_notice_number.max(disk.next_notice_number);
        self.board_generation = disk.board_generation;
        self.merge_project_records(&disk.projects);
        self.merge_hidden_assignees(&disk.hidden_assignees);
        self.merge_environments(&disk.environments);
        self.drop_tasks_trashed_elsewhere(disk);
        self.merge_undo_entries(disk);
        Ok(())
    }

    /// Replace the local project map with the disk map, then re-apply this process's
    /// own recorded intents. Last writer wins for the map, but an intent this process
    /// has not confirmed through a save yet must survive the merge: a plain union would
    /// resurrect a record the process just removed (and an archive could be lost).
    fn merge_project_records(&mut self, disk: &BTreeMap<String, ProjectRecord>) {
        self.invalidate_index();
        self.projects = disk.clone();
        let intents = std::mem::take(&mut self.project_intents);
        for (path, intent) in &intents {
            self.update_project_record(path, |record| intent.apply(record));
        }
        self.project_intents = intents;
    }

    /// Take the disk's hidden names, then re-apply this process's unsaved hides and unhides,
    /// as [`Self::merge_project_records`] does for archived projects.
    fn merge_hidden_assignees(&mut self, disk: &BTreeSet<String>) {
        self.hidden_assignees = disk.clone();
        for (name, hidden) in &self.hidden_intents {
            if *hidden {
                self.hidden_assignees.insert(name.clone());
            } else {
                self.hidden_assignees.remove(name);
            }
        }
    }

    /// Take the disk's environments, then re-apply the names this process gave and the ones it
    /// removed: another writer's registration and how far it applied each one's changes both stay.
    fn merge_environments(&mut self, disk: &BTreeMap<EnvId, EnvRecord>) {
        self.environments = disk.clone();
        for (id, name) in std::mem::take(&mut self.env_intents) {
            match &name {
                Some(name) => self.name_environment(&id, name),
                None => drop(self.environments.remove(&id)),
            }
            self.env_intents.insert(id, name);
        }
    }

    /// Drop each local task another process (or an earlier save of this one) moved to trash,
    /// instead of bringing it back on the next write: it is absent from disk, unchanged here,
    /// and either soft-deleted or once [on that disk](Self::has_numbered). A local creation the
    /// disk never held stays, and so does a task with an unsaved change (a
    /// `merge_base_revision`), one an undo restored included.
    fn drop_tasks_trashed_elsewhere(&mut self, disk: &DomainState) {
        let disk_ids: BTreeSet<Uuid> = disk.tasks.iter().map(|task| task.id).collect();
        let trashed = |task: &Task| {
            !disk_ids.contains(&task.id)
                && task.merge_base_revision.is_none()
                && (task.soft_deleted || disk.has_numbered(task))
        };
        let before = self.tasks.len();
        if self.tasks.iter().any(|task| trashed(task)) {
            self.tasks_mut().retain(|task| !trashed(task));
        }
        if self.tasks.len() != before {
            self.undo_stack.retain(|entry| {
                entry
                    .targets()
                    .into_iter()
                    .all(|(id, _)| self.tasks.iter().any(|task| task.id == id))
            });
        }
    }

    /// Whether a save of this document gave `task` its number. Counters only grow, so one below
    /// the counter was handed out, while an empty document standing in for a lost one vouches
    /// for nothing.
    fn has_numbered(&self, task: &Task) -> bool {
        let notice = task.notice.as_ref().and_then(|notice| notice.number);
        task.number.is_some_and(|n| n < self.next_task_number)
            || notice.is_some_and(|n| n < self.next_notice_number)
    }

    /// Assign missing `T` and `N` numbers in deterministic creation order. The store
    /// calls this only under its exclusive lock, immediately before the durable
    /// replacement. Notice rows never receive a `T` number.
    pub fn assign_numbers_for_persistence(&mut self) {
        let next_after_existing = self
            .tasks
            .iter()
            .filter_map(|task| task.number)
            .max()
            .and_then(|number| number.checked_add(1))
            .unwrap_or(1);
        self.next_task_number = self.next_task_number.max(next_after_existing);
        let mut missing: Vec<usize> = self
            .tasks
            .iter()
            .enumerate()
            .filter_map(|(index, task)| {
                (task.number.is_none() && !task.is_notice()).then_some(index)
            })
            .collect();
        missing.sort_by_key(|&index| (self.tasks[index].created_at, self.tasks[index].id));
        for index in missing {
            let number = self.next_task_number;
            self.task_at_mut(index).number = Some(number);
            self.next_task_number = self
                .next_task_number
                .checked_add(1)
                .expect("task number exhausted");
        }

        let next_after_existing_notices = self
            .tasks
            .iter()
            .filter_map(|task| task.notice.as_ref().and_then(|notice| notice.number))
            .max()
            .and_then(|number| number.checked_add(1))
            .unwrap_or(1);
        self.next_notice_number = self.next_notice_number.max(next_after_existing_notices);
        let mut missing_notices: Vec<usize> = self
            .tasks
            .iter()
            .enumerate()
            .filter_map(|(index, task)| {
                task.notice
                    .as_ref()
                    .is_some_and(|notice| notice.number.is_none())
                    .then_some(index)
            })
            .collect();
        missing_notices.sort_by_key(|&index| (self.tasks[index].created_at, self.tasks[index].id));
        for index in missing_notices {
            let number = self.next_notice_number;
            let notice = self
                .task_at_mut(index)
                .notice
                .as_mut()
                .expect("missing-notice index was filtered for notice rows");
            notice.number = Some(number);
            self.next_notice_number = self
                .next_notice_number
                .checked_add(1)
                .expect("notice number exhausted");
        }
        self.settle_after_ids();
    }

    pub fn sync_numbers_from_persisted(&mut self, persisted: &DomainState) {
        self.next_task_number = persisted.next_task_number;
        self.next_notice_number = persisted.next_notice_number;
        let index = persisted.index();
        let persisted_task = |id: Uuid| {
            index
                .by_id
                .get(&id)
                .map(|&position| &*persisted.tasks[position])
        };
        self.update_tasks_where(
            |task| {
                let persisted_task = persisted_task(task.id);
                task.number != persisted_task.and_then(|persisted_task| persisted_task.number)
                    || persisted_task.is_some_and(|saved| saved.after_ids != task.after_ids)
                    || task.notice.as_ref()
                        != persisted_task.and_then(|persisted_task| persisted_task.notice.as_ref())
            },
            |task| {
                let persisted_task = persisted_task(task.id);
                task.number = persisted_task.and_then(|persisted_task| persisted_task.number);
                // Numbering settles what a task named by id.
                if let Some(saved) =
                    persisted_task.filter(|saved| saved.after_ids != task.after_ids)
                {
                    task.after.clone_from(&saved.after);
                    task.after_ids.clone_from(&saved.after_ids);
                }
                task.notice =
                    persisted_task.and_then(|persisted_task| persisted_task.notice.clone());
            },
        );
    }

    pub fn clear_merge_bases(&mut self) {
        self.update_tasks_where(
            |task| task.merge_base_revision.is_some(),
            |task| task.merge_base_revision = None,
        );
        self.project_intents.clear();
        self.hidden_intents.clear();
        self.env_intents.clear();
    }

    fn merge_undo_entries(&mut self, other: &DomainState) {
        for incoming in &other.undo_stack {
            // An entry expecting the very revision this local copy mutated from can never
            // succeed after this save (the local revision wins the merge). Unioning it back
            // would bury a live local entry, such as a completion whose cleaned marker landed
            // after it, under a stale one.
            let superseded = incoming.targets().into_iter().any(|(id, expected)| {
                self.get(id).is_some_and(|task| {
                    task.merge_base_revision == Some(expected) && task.revision != expected
                })
            });
            // A name-only entry undone here (or by an assignment) no longer matches the merged
            // hidden set: importing it back would let `ctrl+u` replay it. Inside an assignment
            // a stale name step is a harmless no-op, so the assignment still comes back.
            let leaves = incoming.leaf_entries();
            let stale_name = leaves.iter().all(|leaf| leaf.targets().is_empty())
                && leaves.iter().any(|leaf| !self.name_leaf_is_live(leaf));
            if superseded || stale_name {
                continue;
            }
            let incoming_leaves = incoming.leaf_entries();
            let already_present = incoming_leaves.iter().all(|incoming_leaf| {
                self.undo_stack.iter().any(|existing| {
                    existing
                        .leaf_entries()
                        .into_iter()
                        .any(|existing_leaf| existing_leaf == *incoming_leaf)
                })
            });
            if !already_present {
                self.undo_stack.push(incoming.clone());
            }
        }
    }

    /// Soft-deleted tasks eligible to move to `trash.jsonl`, with each task's
    /// `deleted_at` (the last `soft_deleted` event). A soft-deleted task moves when:
    ///
    /// - it was deleted more than [`TRASH_AFTER`] ago (even as the top undo entry), or
    /// - no undo entry on the stack targets it, or
    /// - a later undoable action exists: some live undo entry's recorded action is
    ///   timestamped after this task's delete. A concurrent or earlier action (e.g. a
    ///   sibling writer's completion merged in from disk) does not finalize the delete.
    ///
    /// Stale entries are pruned at the persistence boundary before this runs, so a live
    /// entry's target task carries exactly the event that entry records.
    pub fn trash_eligible(&self, now: SystemTime) -> Vec<(SystemTime, Task)> {
        let entry_times: Vec<SystemTime> = self
            .undo_stack
            .iter()
            .filter_map(|entry| {
                entry
                    .leaf_entries()
                    .into_iter()
                    .filter_map(|leaf| {
                        let (id, _) = leaf.targets().into_iter().next()?;
                        let task = self.tasks.iter().find(|task| task.id == id)?;
                        match leaf {
                            UndoEntry::SoftDelete { .. } => task.soft_deleted_at(),
                            UndoEntry::Complete { .. } => {
                                task.last_event_at(TaskEventKind::Completed)
                            }
                            UndoEntry::Assign { .. } => task.last_event_at(TaskEventKind::Assigned),
                            UndoEntry::SetBase { .. } => task.last_event_at(TaskEventKind::BaseSet),
                            UndoEntry::SetEnv { .. } => task.last_event_at(TaskEventKind::EnvSet),
                            UndoEntry::Block { .. } => task.block.as_ref().map(|block| block.at),
                            // A start that launched records `Dispatched`; a plain or
                            // released start records `StatusSet`. The newer one is the start.
                            UndoEntry::Start { .. } => task
                                .last_event_at(TaskEventKind::Dispatched)
                                .max(task.last_event_at(TaskEventKind::StatusSet)),
                            UndoEntry::SetAfter { .. } => task.last_event_at(TaskEventKind::Edited),
                            UndoEntry::SetOn { .. } => task.last_event_at(TaskEventKind::OnSet),
                            UndoEntry::HideAssignee { .. }
                            | UndoEntry::ShowAssignee { .. }
                            | UndoEntry::ProjectTitle { .. } => None,
                            // A live entry's target was last changed by the action it records.
                            UndoEntry::Status { .. }
                            | UndoEntry::Steps { .. }
                            | UndoEntry::Artifacts { .. }
                            | UndoEntry::EditRecord { .. }
                            | UndoEntry::Archive { .. } => Some(task.updated_at),
                            UndoEntry::Batch { .. } => unreachable!("batches are flattened"),
                        }
                    })
                    .max()
            })
            .collect();
        let targeted: BTreeSet<Uuid> = self
            .undo_stack
            .iter()
            .flat_map(UndoEntry::targets)
            .map(|(id, _)| id)
            .collect();
        self.tasks
            .iter()
            .filter(|task| task.soft_deleted)
            .filter_map(|task| {
                let deleted_at = task.soft_deleted_at().unwrap_or(task.updated_at);
                let aged = now
                    .duration_since(deleted_at)
                    .is_ok_and(|age| age > TRASH_AFTER);
                let later_action = entry_times.iter().any(|time| *time > deleted_at);
                (aged || !targeted.contains(&task.id) || later_action)
                    .then(|| (deleted_at, Task::clone(task)))
            })
            .collect()
    }

    /// Take a trash purge another copy of this state saved: drop `trashed`, and take `saved`'s
    /// copy of every task whose revision differs and its undo stack, so a link the purge
    /// unlinked keeps the revision that went to disk instead of being unlinked again.
    pub fn adopt_trash_purge(&mut self, saved: &DomainState, trashed: &BTreeSet<Uuid>) {
        let index = saved.index();
        let tasks = self.tasks_mut();
        tasks.retain(|task| !trashed.contains(&task.id));
        for task in tasks.iter_mut() {
            if let Some(&position) = index.by_id.get(&task.id) {
                let persisted = &saved.tasks[position];
                if persisted.revision != task.revision {
                    *task = Arc::clone(persisted);
                }
            }
        }
        self.undo_stack = saved.undo_stack.clone();
    }

    /// Remove the given tasks and every undo entry targeting one of them.
    pub fn remove_tasks(&mut self, ids: &BTreeSet<Uuid>) {
        self.unlink_removed(ids);
        self.tasks_mut().retain(|task| !ids.contains(&task.id));
        self.undo_stack.retain(|entry| {
            entry
                .targets()
                .into_iter()
                .all(|(id, _)| !ids.contains(&id))
        });
    }

    /// Re-insert one task restored from trash: `soft_deleted` cleared, a `restored`
    /// history event, a new revision, `updated_at` now. Number and history are kept.
    pub fn insert_restored(&mut self, task: Task) {
        let id = task.id;
        self.tasks_mut().push(Arc::new(task));
        self.restore(id).expect("the task was just inserted");
    }

    /// Persistence-boundary prune, run at the same locked boundary as number
    /// assignment so every save path and `locked_transition` gets it.
    ///
    /// 1. Drop entries whose target task is missing, or whose `expected_revision`
    ///    no longer matches the task's current revision (stale, can never succeed), and
    ///    name entries the hidden set no longer matches.
    /// 2. Evict the oldest entries until the stack fits [`UNDO_CAP`].
    ///
    /// Order matters: stale entries go first so the cap never evicts a live entry
    /// to keep a dead one. `merge_undo_entries` still unions; this runs after it.
    /// In-memory `undo()` on a stale top entry is unchanged (refuse, retain)
    /// because pruning happens only at save.
    pub fn prune_undo_for_persistence(&mut self) {
        let stack = std::mem::take(&mut self.undo_stack);
        // A removal that a later assignment undid comes live again once that assignment's
        // entry is undone, so it stays while that entry does.
        let shown_later = |index: usize, name: &str| {
            stack[index + 1..].iter().any(|later| {
                later.leaf_entries().into_iter().any(
                    |leaf| matches!(leaf, UndoEntry::ShowAssignee { name: shown } if shown == name),
                )
            })
        };
        let keep: Vec<bool> = stack
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let leaves = entry.leaf_entries();
                // Name steps decide only for an entry that is nothing else: inside an
                // assignment a stale one reverses as a no-op and never drops the assignment.
                let name_only = leaves.iter().all(|leaf| leaf.targets().is_empty());
                !leaves.is_empty()
                    && leaves.into_iter().all(|leaf| match leaf {
                        UndoEntry::HideAssignee { name } => {
                            !name_only || self.name_leaf_is_live(leaf) || shown_later(index, name)
                        }
                        UndoEntry::ShowAssignee { .. } | UndoEntry::ProjectTitle { .. } => {
                            !name_only || self.name_leaf_is_live(leaf)
                        }
                        leaf => leaf.targets().into_iter().all(|(id, expected_revision)| {
                            self.tasks
                                .iter()
                                .find(|task| task.id == id)
                                .is_some_and(|task| task.revision == expected_revision)
                        }),
                    })
            })
            .collect();
        self.undo_stack = stack
            .into_iter()
            .zip(keep)
            .filter_map(|(entry, keep)| keep.then_some(entry))
            .collect();
        if self.undo_stack.len() > UNDO_CAP {
            let excess = self.undo_stack.len() - UNDO_CAP;
            self.undo_stack.drain(..excess);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_sample(state: &mut DomainState) -> Uuid {
        state
            .create(
                "Fix flake",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("valid title creates a task")
    }

    /// Move every event of `id` back by `by`, so a later action is strictly later.
    fn age_history(state: &mut DomainState, id: Uuid, by: Duration) {
        let task = state.task_mut(id).expect("task");
        for event in &mut task.history {
            event.at -= by;
        }
    }

    /// A plain start (no launch) records `StatusSet`, not `Dispatched`. Undoable and later
    /// than a delete, it finalizes that delete like any later action, also for a task whose
    /// last dispatch is older than the delete.

    #[test]
    fn a_hidden_name_change_moves_the_change_counter() {
        let mut state = DomainState::new();
        let id = state
            .create(
                "named",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("task");
        state
            .assign(id, Some(Assignee::person("dana")))
            .expect("assign");

        let before = state.version();
        assert!(state.hide_assignee("dana"));
        let hidden = state.version();
        assert_ne!(hidden, before, "hiding a name is a change");
        assert!(!state.hide_assignee("dana"));
        assert_eq!(state.version(), hidden, "hiding it again is not");

        assert!(state.unhide_assignee("dana"));
        assert_ne!(state.version(), hidden, "showing it again is a change");
        let shown = state.version();
        state.rehide_assignee("dana");
        assert_ne!(
            state.version(),
            shown,
            "an undo that hides it again is a change"
        );
    }
    #[test]
    fn a_plain_start_after_a_delete_sends_the_delete_to_trash() {
        for dispatched_before in [false, true] {
            let mut state = DomainState::new();
            let gone = create_sample(&mut state);
            let started = create_sample(&mut state);
            if dispatched_before {
                let task = state.task_mut(started).expect("task");
                let at = task.created_at;
                record_event(task, TaskEventKind::Dispatched, at, None, None);
            }
            state.soft_delete(gone).expect("delete");
            age_history(&mut state, gone, Duration::from_secs(60));
            age_history(&mut state, started, Duration::from_secs(120));
            assert!(
                state.trash_eligible(SystemTime::now()).is_empty(),
                "the delete is still the top undo entry"
            );
            state.start_batch(&[started]).expect("plain start");
            let eligible: Vec<Uuid> = state
                .trash_eligible(SystemTime::now())
                .into_iter()
                .map(|(_, task)| task.id)
                .collect();
            assert_eq!(
                eligible,
                vec![gone],
                "dispatched before: {dispatched_before}"
            );
        }
    }

    #[test]
    fn create_rejects_whitespace_only_title_and_adds_no_task() {
        let mut state = DomainState::new();
        let err = state
            .create(
                "   \t\n  ",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect_err("whitespace-only title must fail");
        assert_eq!(err, DomainError::EmptyTitle);
        assert!(state.tasks().is_empty());
    }

    #[test]
    fn create_with_title_yields_one_todo_task_without_notes() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        assert_eq!(state.tasks().len(), 1);
        let task = &state.tasks()[0];
        assert_eq!(task.id, id);
        assert_eq!(task.title, "Fix flake");
        assert_eq!(task.status, HumanStatus::Open);
        assert_eq!(task.notes, None);
        assert!(!task.soft_deleted);
        assert_eq!(task.scope, TaskScope::Global);
    }

    #[test]
    fn create_with_notes_stores_notes() {
        let mut state = DomainState::new();
        state
            .create(
                "Fix flake",
                Some("flaky under load".into()),
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("valid title creates a task");
        assert_eq!(state.tasks()[0].notes.as_deref(), Some("flaky under load"));
    }

    #[test]
    fn create_with_capture_origin_stores_capture() {
        let mut state = DomainState::new();
        let id = state
            .create(
                "From capture",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Capture,
                None,
            )
            .expect("valid title creates a task");
        assert_eq!(
            state.get(id).expect("task exists").provenance,
            ProvenanceOrigin::Capture
        );
    }

    #[test]
    fn create_with_selection_origin_stores_selection() {
        let mut state = DomainState::new();
        let id = state
            .create(
                "From selection",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Selection,
                None,
            )
            .expect("valid title creates a task");
        assert_eq!(
            state.get(id).expect("task exists").provenance,
            ProvenanceOrigin::Selection
        );
    }

    #[test]
    fn status_changed_at_tracks_status_events_not_edits() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);

        // Only a `Created` event exists: fall back to created_at.
        let created = state.get(id).expect("task").created_at;
        assert_eq!(
            state.get(id).expect("task").status_changed_at(),
            created,
            "no status event yet: status_changed_at falls back to created_at"
        );

        state
            .set_status(id, HumanStatus::Started)
            .expect("set_status");
        let after_status = state.get(id).expect("task").status_changed_at();
        assert!(after_status >= created, "a status change is recorded");

        state
            .edit(id, "Edited title", None, TaskScope::Global, None)
            .expect("edit");
        assert_eq!(
            state.get(id).expect("task").status_changed_at(),
            after_status,
            "an edit must not move the status-change time"
        );

        state.complete(id).expect("complete");
        let after_complete = state.get(id).expect("task").status_changed_at();
        assert!(
            after_complete >= after_status,
            "completing is also a status change"
        );

        // A step tick is a mutation but not a status change.
        state.add_step(id, "a step").expect("add_step");
        assert_eq!(
            state.get(id).expect("task").status_changed_at(),
            after_complete,
            "a step change must not move the status-change time"
        );
    }

    #[test]
    fn mutations_append_matching_events() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);

        let kinds = |state: &DomainState| -> Vec<TaskEventKind> {
            state
                .get(id)
                .expect("task exists")
                .history
                .iter()
                .map(|e| e.kind)
                .collect()
        };

        assert_eq!(kinds(&state), vec![TaskEventKind::Created]);

        state
            .edit(id, "Edited title", None, TaskScope::Global, None)
            .expect("edit");
        assert!(kinds(&state).contains(&TaskEventKind::Edited));

        state
            .set_status(id, HumanStatus::Started)
            .expect("set_status");
        assert!(kinds(&state).contains(&TaskEventKind::StatusSet));

        state.complete(id).expect("complete");
        assert!(kinds(&state).contains(&TaskEventKind::Completed));

        state.reopen(id).expect("reopen");
        assert!(kinds(&state).contains(&TaskEventKind::Reopened));

        state.soft_delete(id).expect("soft_delete");
        assert!(kinds(&state).contains(&TaskEventKind::SoftDeleted));

        state.restore(id).expect("restore");
        assert!(kinds(&state).contains(&TaskEventKind::Restored));

        // Full ordered history for the sequence above.
        assert_eq!(
            kinds(&state),
            vec![
                TaskEventKind::Created,
                TaskEventKind::Edited,
                TaskEventKind::StatusSet,
                TaskEventKind::Completed,
                TaskEventKind::Reopened,
                TaskEventKind::SoftDeleted,
                TaskEventKind::Restored,
            ]
        );
    }

    #[test]
    fn every_semantic_mutation_refreshes_the_opaque_revision() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        let mut previous = state.get(id).expect("task").revision;

        let mut assert_refreshed = |state: &DomainState| {
            let current = state.get(id).expect("task").revision;
            assert_ne!(current, previous);
            previous = current;
        };

        state
            .edit(id, "Edited", None, TaskScope::Global, None)
            .expect("edit");
        assert_refreshed(&state);
        state.set_status(id, HumanStatus::Started).expect("status");
        assert_refreshed(&state);
        state.complete(id).expect("complete");
        assert_refreshed(&state);
        state.reopen(id).expect("reopen");
        assert_refreshed(&state);
        state.soft_delete(id).expect("soft delete");
        assert_refreshed(&state);
        state.restore(id).expect("restore");
        assert_refreshed(&state);
    }

    #[test]
    fn restore_clears_soft_deleted() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        state.soft_delete(id).expect("soft_delete");
        assert!(state.get(id).expect("task exists").soft_deleted);
        state.restore(id).expect("restore");
        assert!(!state.get(id).expect("task exists").soft_deleted);
    }

    #[test]
    fn archive_task_sets_the_flag_keeps_status_journals_archived_and_pushes_no_undo() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        state
            .set_status(id, HumanStatus::Blocked)
            .expect("blocked status");
        let undo_before = state.last_undo().cloned();

        // Archive: the flag is set, human status is untouched, one Archived event is
        // journaled, and no undo entry appears.
        assert_eq!(state.archive_task(id), Ok(true));
        {
            let task = state.get(id).expect("task exists");
            assert!(task.archived);
            assert_eq!(task.status, HumanStatus::Blocked);
            assert_eq!(
                task.history.last().map(|event| event.kind),
                Some(TaskEventKind::Archived)
            );
        }
        assert_eq!(state.last_undo(), undo_before.as_ref());

        // Unarchive clears the flag with an Unarchived event.
        assert_eq!(state.unarchive_task(id), Ok(true));
        {
            let task = state.get(id).expect("task exists");
            assert!(!task.archived);
            assert_eq!(
                task.history.last().map(|event| event.kind),
                Some(TaskEventKind::Unarchived)
            );
        }

        // Re-archiving journals again, and a second call is a no-op: Ok(false), no event,
        // no revision change.
        assert_eq!(state.archive_task(id), Ok(true));
        let history_len = state.get(id).expect("task exists").history.len();
        assert_eq!(state.archive_task(id), Ok(false));
        assert_eq!(
            state.get(id).expect("task exists").history.len(),
            history_len,
            "an already-archived task gains no event"
        );
        assert_eq!(
            state.last_undo(),
            undo_before.as_ref(),
            "archive never touches the undo stack"
        );

        // Soft-deleted tasks are refused by both verbs.
        let gone = state
            .create(
                "gone",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        state.soft_delete(gone).expect("soft delete");
        assert_eq!(
            state.archive_task(gone),
            Err(DomainError::SoftDeleted(gone))
        );
        assert_eq!(
            state.unarchive_task(gone),
            Err(DomainError::SoftDeleted(gone))
        );
    }

    #[test]
    fn archive_project_writes_one_record_and_unarchive_removes_it() {
        let mut state = DomainState::new();
        let id = state
            .create(
                "In a",
                None,
                TaskScope::Project {
                    path: "/repos/a".into(),
                },
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        assert!(state.projects().is_empty());

        assert_eq!(state.archive_project("/repos/a"), Ok(true));
        let records = state.projects();
        assert_eq!(
            records.len(),
            1,
            "exactly one record for one archived project"
        );
        assert!(records.get("/repos/a").expect("record").archived);
        assert!(state.is_project_archived("/repos/a"));
        assert!(
            state.is_hidden(state.get(id).expect("task exists")),
            "a task of an archived project is hidden"
        );

        // Already archived: a no-op.
        assert_eq!(state.archive_project("/repos/a"), Ok(false));

        assert_eq!(state.unarchive_project("/repos/a"), Ok(true));
        assert!(state.projects().is_empty());
        assert!(!state.is_project_archived("/repos/a"));
        assert!(!state.is_hidden(state.get(id).expect("task exists")));
        // No record but tasks exist: a no-op, not an error.
        assert_eq!(state.unarchive_project("/repos/a"), Ok(false));

        // No task in the scope and no record: unknown.
        assert_eq!(
            state.archive_project("/nowhere"),
            Err(DomainError::UnknownProject("/nowhere".into()))
        );
        assert_eq!(
            state.unarchive_project("/nowhere"),
            Err(DomainError::UnknownProject("/nowhere".into()))
        );
        assert!(state.projects().is_empty(), "refusals write no record");
    }

    fn env(id: &str) -> EnvId {
        EnvId::parse(id).expect("env id")
    }

    #[test]
    fn a_task_environment_is_journaled_and_undone_and_must_be_known() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        let linux = env("linux");
        assert_eq!(
            state.set_task_env(id, Some(linux.clone())),
            Err(DomainError::UnknownEnvironment(linux.clone()))
        );
        assert_eq!(state.register_environment(&linux, " Linux "), Ok(true));
        assert_eq!(state.register_environment(&linux, "linux"), Ok(false));
        assert!(matches!(
            state.register_environment(&linux, "my box"),
            Err(DomainError::InvalidEnvironmentName(_))
        ));

        assert_eq!(state.set_task_env(id, None), Ok(false));
        assert_eq!(state.undo_len(), 0, "no change leaves nothing to undo");
        assert_eq!(state.set_task_env(id, Some(linux.clone())), Ok(true));
        assert_eq!(state.set_task_env(id, Some(linux.clone())), Ok(false));
        let last = |state: &DomainState| {
            let event = state.get(id).unwrap().history.last().unwrap().clone();
            (event.kind, event.detail.unwrap().env)
        };
        assert_eq!(last(&state), (TaskEventKind::EnvSet, Some(linux)));
        state.undo().expect("undo");
        assert_eq!(state.get(id).unwrap().env, None);
        assert_eq!(last(&state), (TaskEventKind::EnvSet, None));
        assert_eq!(state.undo_len(), 0);

        // Where a launch ran is the record's own, on the trail and whatever the task says.
        let record = Dispatch {
            argv: vec!["claude".into()],
            worktree: "/srv/w/t1".into(),
            branch: "tsk/t1".into(),
            base: None,
            base_ref: None,
            base_commit: None,
            base_remote: None,
            host: AgentHost::Herdr,
            session: "w1".into(),
            at: SystemTime::now(),
            cleaned: false,
            env: Some(env("linux")),
            operation_id: Some(Uuid::new_v4()),
        };
        state.record_dispatch(id, record.clone()).expect("dispatch");
        assert_eq!(
            last(&state),
            (TaskEventKind::Dispatched, record.env.clone())
        );
        let task = state.get(id).unwrap();
        assert_eq!((&task.env, &task.dispatch), (&None, &Some(record)));
    }

    fn run_on(on: Option<EnvId>) -> Dispatch {
        Dispatch {
            argv: vec!["pi".into()],
            worktree: "/wt".into(),
            branch: "t".into(),
            base: None,
            base_ref: None,
            base_commit: None,
            base_remote: None,
            host: AgentHost::Herdr,
            session: "w1".into(),
            at: SystemTime::now(),
            cleaned: false,
            env: on,
            operation_id: None,
        }
    }

    fn dispatched_on(state: &mut DomainState, id: Uuid, on: Option<EnvId>) {
        state.record_dispatch(id, run_on(on)).expect("dispatch");
    }

    #[test]
    fn a_target_is_resolved_in_order_and_asks_only_when_nothing_says_which() {
        let mut state = DomainState::new();
        let (linux, win) = (env("linux"), env("win"));
        for id in [&linux, &win] {
            state.register_environment(id, id.as_str()).expect("env");
        }
        let key = remote_project_key(&linux, "/srv/app").expect("key");
        let scope = |path: &str| TaskScope::Project { path: path.into() };
        let add = |state: &mut DomainState, scope: TaskScope| {
            let origin = ProvenanceOrigin::Manual;
            state.create("t", None, scope, origin, None).expect("task")
        };
        let (desk, here, there) = (
            add(&mut state, TaskScope::Global),
            add(&mut state, scope("/w/app")),
            add(&mut state, scope(&key)),
        );
        let target = |state: &DomainState, id| {
            let task = state.get(id).expect("task");
            let target = state.resolve_target_env(task);
            // Whatever launches goes by the same rule.
            match &target {
                TargetEnv::Local => assert_eq!(state.effective_env(task), None),
                TargetEnv::Remote(env) => assert_eq!(state.effective_env(task).as_ref(), Some(env)),
                TargetEnv::Ambiguous(_) => {}
            }
            target
        };
        let remote = |env: &EnvId| TargetEnv::Remote(env.clone());
        assert_eq!(target(&state, desk), TargetEnv::Local);
        assert_eq!(target(&state, here), TargetEnv::Local);
        assert_eq!(target(&state, there), remote(&linux), "its only checkout");

        // A second checkout makes a remote-only project ask. One that is here too stays here.
        for (project, path) in [("/w/app", "/c/here"), (key.as_str(), "/c/app")] {
            state.register_checkout(project, &win, path).expect("path");
        }
        assert_eq!(target(&state, here), TargetEnv::Local);
        let both = TargetEnv::Ambiguous(vec![linux.clone(), win.clone()]);
        assert_eq!(target(&state, there), both);

        // The project's default answers, the task's own choice wins over it, and an agent that
        // is still out there over both.
        state.settle_remote_project(&key, &win, None);
        assert_eq!(target(&state, there), remote(&win));
        state.set_task_env(there, Some(linux.clone())).expect("set");
        assert_eq!(target(&state, there), remote(&linux));
        dispatched_on(&mut state, there, Some(win.clone()));
        assert_eq!(target(&state, there), remote(&win));
        dispatched_on(&mut state, there, None);
        assert_eq!(target(&state, there), TargetEnv::Local);
    }

    #[test]
    fn a_task_with_an_agent_out_there_keeps_its_target_until_it_is_cleaned_up() {
        let mut state = DomainState::new();
        let linux = env("linux");
        state.register_environment(&linux, "linux").expect("env");
        let (busy, free) = (create_sample(&mut state), create_sample(&mut state));
        dispatched_on(&mut state, busy, None);
        let events = |state: &DomainState| state.get(free).expect("task").history.len();
        let before = events(&state);
        let refused = Err(DomainError::ActiveDispatch(busy));
        assert_eq!(state.set_task_env(busy, Some(linux.clone())), refused);
        assert_eq!(state.edit_env(busy, Some(linux.clone())), refused);
        let set = state.set_env_batch(&[free, busy], Some(linux.clone()));
        assert_eq!(set, refused);
        assert_eq!(events(&state), before, "nothing of the set moved");
        assert_eq!(state.set_task_env(busy, None), Ok(false), "no change");

        let task = state.task_mut(busy).expect("task");
        task.dispatch.as_mut().expect("run").cleaned = true;
        let set = state.set_env_batch(&[free, busy], Some(linux.clone()));
        assert_eq!(set, Ok(true));
        for id in [free, busy] {
            assert_eq!(state.get(id).expect("task").env, Some(linux.clone()));
        }
        state.undo().expect("one undo for the set");
        for id in [free, busy] {
            assert_eq!(state.get(id).expect("task").env, None);
        }
    }

    /// A launch that landed after the change keeps the entry live, so its revision says nothing.
    #[test]
    fn undo_sends_no_task_elsewhere_while_its_agent_is_out() {
        let linux = env("linux");
        for set in [false, true] {
            let mut state = DomainState::new();
            state.register_environment(&linux, "linux").expect("env");
            let (busy, free) = (create_sample(&mut state), create_sample(&mut state));
            let ids = if set { vec![free, busy] } else { vec![busy] };
            let sent = state.set_env_batch(&ids, Some(linux.clone()));
            assert_eq!(sent, Ok(true));
            let run = run_on(Some(linux.clone()));
            let kept = state.record_dispatch_keeping_undo(busy, run);
            kept.expect("dispatch");

            let before = serde_json::to_value(&state).expect("state");
            assert_eq!(state.undo(), Err(DomainError::ActiveDispatch(busy)));
            assert!(!state.top_undo_is_live());
            let after = serde_json::to_value(&state).expect("state");
            assert_eq!(after, before, "set {set}: no task moved, no entry gone");

            // Once its worktree is gone the task may go anywhere again.
            let task = state.task_mut(busy).expect("task");
            task.dispatch.as_mut().expect("run").cleaned = true;
            state.undo().expect("undo");
            for id in ids {
                assert_eq!(state.get(id).expect("task").env, None);
            }
        }
    }

    #[test]
    fn an_environment_is_found_by_name_in_any_case_or_by_id() {
        let mut state = DomainState::new();
        let (linux, win) = (env("linux-1"), env("win-2"));
        state.register_environment(&linux, "devbox").expect("env");
        assert_eq!(state.find_environment("DevBox"), Ok(linux.clone()));
        assert_eq!(state.find_environment("linux-1"), Ok(linux.clone()));
        let unknown = Err(EnvironmentWordError::Unknown);
        assert_eq!(state.find_environment("win-2"), unknown);
        assert_eq!(state.find_environment("a/b"), unknown);
        state.register_environment(&win, "devbox").expect("env");
        let ambiguous = Err(EnvironmentWordError::Ambiguous);
        assert_eq!(state.find_environment("devbox"), ambiguous);
        assert_eq!(state.find_environment("win-2"), Ok(win));

        // A machine named after another machine's stable id cannot silently shadow that id.
        let mut shadowed = DomainState::new();
        let (gpu, other) = (env("gpu-12345678"), env("other-99999999"));
        shadowed.register_environment(&gpu, "gpu").expect("gpu");
        shadowed
            .register_environment(&other, "gpu-12345678")
            .expect("shadow");
        assert_eq!(shadowed.find_environment("gpu-12345678"), ambiguous);
        assert_eq!(shadowed.find_environment("other-99999999"), Ok(other));

        // An unlinked machine id held only in the undo stack is still treated as referenced.
        let mut undone = DomainState::new();
        let old = env("old-12345678");
        undone.register_environment(&old, "old").expect("old");
        let task = create_sample(&mut undone);
        undone.set_task_env(task, Some(old.clone())).expect("set");
        undone.set_task_env(task, None).expect("clear");
        undone.unregister_environment(&old);
        assert!(undone.references_environment(&old));
    }

    #[test]
    fn mirror_follows_resolved_target_and_skips_ambiguous_tasks() {
        let mut state = DomainState::new();
        let (box_env, gpu) = (env("box-1"), env("gpu-2"));
        state.register_environment(&box_env, "box").expect("box");
        state.register_environment(&gpu, "gpu").expect("gpu");

        // Task with an active remote dispatch on `box` after its own `env` was cleared.
        let dispatched = state
            .create(
                "running on box",
                None,
                TaskScope::Project {
                    path: "/w/app".into(),
                },
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("task");
        state
            .record_dispatch(
                dispatched,
                Dispatch {
                    argv: vec!["claude".into()],
                    worktree: "/wt".into(),
                    branch: "tsk/t1".into(),
                    base: None,
                    base_ref: None,
                    base_commit: None,
                    base_remote: None,
                    host: AgentHost::Herdr,
                    session: "w1".into(),
                    at: SystemTime::now(),
                    cleaned: false,
                    env: Some(box_env.clone()),
                    operation_id: None,
                },
            )
            .expect("dispatch");

        // Ambiguous remote project present on both `gpu` and `box` without a default.
        let key = "tsk-env://gpu-2/mnt/train";
        state
            .register_checkout(key, &box_env, "/srv/train")
            .expect("checkout");
        let ambiguous = state
            .create(
                "ambiguous train",
                None,
                TaskScope::Project { path: key.into() },
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("task");
        state.assign_numbers_for_persistence();

        let box_mirror = state.mirror_for(&box_env);
        assert!(box_mirror.get(dispatched).is_some());
        assert!(box_mirror.get(ambiguous).is_none());

        let gpu_mirror = state.mirror_for(&gpu);
        assert!(gpu_mirror.get(dispatched).is_none());
        assert!(gpu_mirror.get(ambiguous).is_none());

        // An ambiguous prerequisite owned by `box` (with a second checkout on `gpu`) stays
        // ambiguous in `box`'s mirror when retained via `after`, without leaking `gpu`'s path.
        let box_owned_key = "tsk-env://box-1/mnt/shared";
        state
            .register_checkout(box_owned_key, &gpu, "/gpu/secret/shared")
            .expect("gpu checkout");
        let prereq = state
            .create(
                "ambiguous prereq",
                None,
                TaskScope::Project {
                    path: box_owned_key.into(),
                },
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("prereq");
        state.assign_numbers_for_persistence();
        let prereq_num = state.get(prereq).expect("prereq").number.expect("num");
        state
            .set_after_on_create(dispatched, &[prereq_num])
            .expect("after");

        let box_mirror = state.mirror_for(&box_env);
        let kept_prereq = box_mirror.get(prereq).expect("prerequisite retained");
        assert_eq!(
            box_mirror.resolve_target_env(kept_prereq),
            TargetEnv::Ambiguous(vec![box_env.clone(), gpu.clone()])
        );
        assert_eq!(
            box_mirror.projects()[box_owned_key].checkouts.get(&gpu),
            Some(&vec![Checkout::at("")]),
            "foreign checkout path is redacted"
        );
    }

    #[test]
    fn a_later_environment_change_lets_an_earlier_delete_go_to_trash() {
        let mut state = DomainState::new();
        let (deleted, kept) = (create_sample(&mut state), create_sample(&mut state));
        state.register_environment(&env("linux"), "linux").unwrap();
        state.soft_delete(deleted).expect("delete");
        assert!(state.trash_eligible(SystemTime::now()).is_empty());
        age_history(&mut state, deleted, Duration::from_secs(1));
        state.set_task_env(kept, Some(env("linux"))).expect("env");
        let eligible = state.trash_eligible(SystemTime::now());
        assert_eq!(eligible.len(), 1);
        assert_eq!(eligible[0].1.id, deleted);
    }

    #[test]
    fn a_checkout_is_found_by_environment_for_shared_and_remote_only_projects() {
        let mut state = two_projects();
        let (linux, win) = (env("linux"), env("win"));
        let shared = state.tasks()[0].scope.clone();
        let TaskScope::Project { path: shared_path } = shared.clone() else {
            panic!("a project task");
        };
        assert_eq!(
            state.register_checkout(&shared_path, &linux, "/srv/a"),
            Err(DomainError::UnknownEnvironment(linux.clone()))
        );
        for id in [&linux, &win] {
            state.register_environment(id, id.as_str()).expect("env");
        }
        for path in ["", "srv/a", "~/a", "/srv/a\nb"] {
            assert_eq!(
                state.register_checkout(&shared_path, &linux, path),
                Err(DomainError::InvalidCheckout),
                "{path:?}"
            );
        }
        assert_eq!(
            state.register_checkout(&shared_path, &linux, "/srv/a"),
            Ok(true)
        );
        assert_eq!(
            state.register_checkout(&shared_path, &linux, "/srv/a"),
            Ok(false)
        );
        let before = crate::scope::disk_lookups();
        assert_eq!(state.checkout_for(&shared, None), Some(&*shared_path));
        assert_eq!(crate::scope::disk_lookups(), before);
        assert_eq!(state.checkout_for(&shared, Some(&linux)), Some("/srv/a"));
        assert_eq!(state.checkout_for(&shared, Some(&win)), None);

        // On one other machine only: its key says where, with or without a record.
        let remote = TaskScope::Project {
            path: crate::scope::remote_project_key(&win, r"C:\work\b").expect("key"),
        };
        assert_eq!(state.checkout_for(&remote, None), None);
        assert_eq!(state.checkout_for(&remote, Some(&win)), Some(r"C:\work\b"));
        assert_eq!(state.checkout_for(&remote, Some(&linux)), None);
        assert_eq!(state.checkout_for(&TaskScope::Global, None), None);
        assert_eq!(state.checkout_for(&TaskScope::Global, Some(&win)), None);

        // The record outlives an archive and the last task.
        state.archive_project(&shared_path).expect("archive");
        state.unarchive_project(&shared_path).expect("unarchive");
        let ids = state.tasks().iter().map(|task| task.id).collect();
        state.remove_tasks(&ids);
        assert_eq!(state.checkout_for(&shared, Some(&linux)), Some("/srv/a"));
    }

    #[test]
    fn a_machine_can_have_several_checkouts_and_one_of_them_runs_the_tasks() {
        let mut state = two_projects();
        let (linux, win) = (env("linux"), env("win"));
        for id in [&linux, &win] {
            state.register_environment(id, id.as_str()).expect("env");
        }
        let scopes = [0, 1].map(|task: usize| state.tasks()[task].scope.clone());
        let [TaskScope::Project { path: first }, TaskScope::Project { path: other }] = &scopes
        else {
            panic!("project tasks");
        };
        let there = |state: &DomainState| -> Vec<String> {
            let all = state.checkouts_for(&scopes[0], Some(&linux));
            all.into_iter().map(str::to_string).collect()
        };
        assert_eq!(state.add_checkout(first, Some(&linux), "/srv/a"), Ok(true));
        assert_eq!(state.add_checkout(first, Some(&linux), "/srv/b"), Ok(true));
        assert_eq!(
            state.add_checkout(first, Some(&linux), "/srv/b/"),
            Ok(false)
        );
        assert_eq!(there(&state), ["/srv/a", "/srv/b"]);

        // Saying where its tasks run picks a known one, or replaces the one they ran in.
        assert_eq!(state.register_checkout(first, &linux, "/srv/b"), Ok(true));
        assert_eq!(state.register_checkout(first, &linux, "/srv/b"), Ok(false));
        assert_eq!(there(&state), ["/srv/b", "/srv/a"]);
        assert_eq!(state.register_checkout(first, &linux, "/srv/c"), Ok(true));
        assert_eq!(there(&state), ["/srv/c", "/srv/a"]);

        // Any of them is taken, on that machine alone.
        let taken = |path: &str| DomainError::CheckoutTaken {
            path: path.into(),
            project: first.clone(),
        };
        let added = state.add_checkout(other, Some(&linux), "/srv/a");
        assert_eq!(added, Err(taken("/srv/a")));
        assert_eq!(state.add_checkout(other, Some(&win), "/srv/a"), Ok(true));
        assert_eq!(state.add_checkout(first, None, "/nowhere/again"), Ok(true));
        let added = state.add_checkout(other, None, "/nowhere/again");
        assert_eq!(added, Err(taken("/nowhere/again")));
        assert_eq!(state.add_checkout(other, None, first), Err(taken(first)));
        assert_eq!(state.project_here("/nowhere/again").as_ref(), Some(first));
        let here = state.checkouts_for(&scopes[0], None);
        assert_eq!(here, [first.as_str(), "/nowhere/again"]);
        assert_eq!(
            state.resolve_target_env(&state.tasks()[0]),
            TargetEnv::Local
        );
    }

    /// A neutral project is where its record says: never on the board's own machine by default,
    /// which would run its tasks in a directory named like its key.
    #[test]
    fn a_neutral_project_runs_only_where_it_is_checked_out() {
        let mut state = DomainState::new();
        let (linux, win) = (env("linux"), env("win"));
        for id in [&linux, &win] {
            state.register_environment(id, id.as_str()).expect("env");
        }
        assert!(state.add_neutral_project(" ").is_err(), "it needs a name");
        let key = state.add_neutral_project("App").expect("project");
        assert!(
            state.add_neutral_project("app").is_err(),
            "one of that name"
        );
        let unknown = neutral_project_key(Uuid::new_v4());
        assert_eq!(
            state.add_checkout(&unknown, Some(&linux), "/srv/x"),
            Err(DomainError::UnknownProject(unknown.clone()))
        );
        let scope = TaskScope::Project { path: key.clone() };
        let origin = ProvenanceOrigin::Manual;
        let created = state.create("t", None, scope.clone(), origin, None);
        let id = created.expect("task");
        let before = crate::scope::disk_lookups();
        let at = |state: &DomainState| {
            let task = state.get(id).expect("task");
            let target = state.resolve_target_env(task);
            // What paints it and what launches it go by the same rule.
            let placement = crate::placement::Placement::of(state);
            let painted = placement.task_target(id).cloned();
            assert_eq!(painted.unwrap_or(TargetEnv::Local), target);
            match &target {
                TargetEnv::Local => assert_eq!(state.env_of(task), None),
                TargetEnv::Remote(on) => assert_eq!(state.env_of(task).as_ref(), Some(on)),
                TargetEnv::Ambiguous(on) => assert!(on.contains(&state.env_of(task).expect("one"))),
            }
            target
        };
        assert_eq!(state.checkouts_for(&scope, None), [""; 0], "nowhere yet");

        state
            .add_checkout(&key, Some(&linux), "/srv/app")
            .expect("path");
        assert_eq!(at(&state), TargetEnv::Remote(linux.clone()));
        state
            .add_checkout(&key, Some(&win), r"C:\app")
            .expect("path");
        let both = TargetEnv::Ambiguous(vec![linux.clone(), win.clone()]);
        assert_eq!(at(&state), both);
        assert_eq!(state.checkout_for(&scope, None), None);
        assert_eq!(crate::scope::disk_lookups(), before, "no key asks the disk");

        // A copy for one machine says as much, without the other's path.
        state.set_task_env(id, Some(linux.clone())).expect("set");
        let mut mirror = state.mirror_for(&linux);
        mirror.task_mut(id).expect("task").env = None;
        assert_eq!(at(&mirror), both);
        assert_eq!(mirror.checkouts_for(&scope, Some(&win)), [""; 0]);
        state.set_task_env(id, None).expect("clear");

        state
            .add_checkout(&key, None, "/nowhere/app")
            .expect("path");
        assert_eq!(at(&state), TargetEnv::Local);
        assert_eq!(state.checkout_for(&scope, None), Some("/nowhere/app"));
        state.set_task_env(id, Some(linux.clone())).expect("set");
        let mut mirror = state.mirror_for(&linux);
        mirror.task_mut(id).expect("task").env = None;
        assert_eq!(at(&mirror), TargetEnv::Local, "on the board's own machine");
        assert_eq!(mirror.checkout_for(&scope, None), None);
    }

    #[test]
    fn what_a_person_says_a_project_is_a_clone_of_stays() {
        let mut state = two_projects();
        let TaskScope::Project { path } = state.tasks()[0].scope.clone() else {
            panic!("a project task");
        };
        let origin = |url: &str| RepositoryOrigin::of_url(url).expect("origin");
        let alias = origin("git@work:Sam/App.git");
        let real = origin("git@example.com:Sam/App.git");
        let set = |state: &mut DomainState, to: &RepositoryOrigin, by_hand| {
            state.set_project_origin(&path, to.clone(), by_hand)
        };
        assert!(state
            .set_project_origin("/w/unknown", real.clone(), true)
            .is_err());
        assert_eq!(set(&mut state, &alias, false), Ok(true));
        assert_eq!(set(&mut state, &alias, false), Ok(false));
        let mut disk = state.clone();
        disk.clear_merge_bases();
        assert_eq!(set(&mut disk, &real, true), Ok(true));
        assert_eq!(set(&mut disk, &alias, false), Ok(false), "the clone's own");
        assert_eq!(disk.projects_with_origin(&real), [path.as_str()]);
        assert!(disk.projects_with_origin(&alias).is_empty());

        // Nor does a writer that had not seen it.
        assert_eq!(
            set(&mut state, &origin("https://b.example/c"), false),
            Ok(true)
        );
        state.merge_for_save(&disk).expect("merge");
        assert_eq!(state.projects_with_origin(&real), [path.as_str()]);
        assert_eq!(set(&mut state, &alias, true), Ok(true), "a person may");
    }

    #[test]
    fn a_removed_environment_stays_removed_through_a_save_and_its_references_keep_its_id() {
        let mut disk = DomainState::new();
        let id = create_sample(&mut disk);
        let linux = env("linux");
        disk.register_environment(&linux, "devbox").expect("env");
        disk.set_task_env(id, Some(linux.clone())).expect("set");
        disk.clear_merge_bases();
        assert_eq!(disk.environment_named("DevBox"), Some(&linux));
        assert_eq!(disk.environment_name(&linux), "devbox");

        let mut local = disk.clone();
        assert!(local.unregister_environment(&linux));
        assert!(!local.unregister_environment(&linux));
        local.merge_for_save(&disk).expect("merge");
        assert!(local.environments().is_empty());
        assert_eq!(local.environment_named("devbox"), None);
        let task = local.get(id).expect("task");
        assert_eq!(task.env, Some(linux.clone()));
        assert_eq!(local.environment_name(&linux), "linux");
    }

    #[test]
    fn a_change_from_elsewhere_applies_once_and_only_under_the_current_link() {
        let mut state = DomainState::new();
        let linux = env("linux");
        let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
        let change = |link, seq| OperationId {
            env: env("linux"),
            link,
            seq,
        };
        assert_eq!(state.admit(&change(first, 1)), Admission::OtherLink);
        assert!(!state.begin_link(&linux, first), "nothing is registered");
        state.register_environment(&linux, "devbox").expect("env");
        assert_eq!(state.admit(&change(first, 1)), Admission::OtherLink);
        assert!(state.begin_link(&linux, first));
        assert_eq!(state.admit(&change(first, 1)), Admission::New);
        // A number the other machine gave to a change it never sent.
        assert_eq!(state.admit(&change(first, 3)), Admission::New);
        for seq in [1, 2, 3] {
            assert_eq!(state.admit(&change(first, seq)), Admission::Applied);
        }

        assert!(!state.begin_link(&linux, first), "the same link counts on");
        assert_eq!(state.environments()[&linux].applied_seq, 3);
        assert!(state.begin_link(&linux, second));
        assert_eq!(state.admit(&change(first, 4)), Admission::OtherLink);
        assert_eq!(state.admit(&change(second, 1)), Admission::New);

        // A board that was open all along saves without taking the count back.
        let mut open = state.clone();
        let disk = {
            let mut disk = state.clone();
            disk.admit(&change(second, 2));
            disk
        };
        open.merge_for_save(&disk).expect("merge");
        assert_eq!(open.admit(&change(second, 2)), Admission::Applied);
    }

    #[test]
    fn a_mirror_holds_the_environments_tasks_what_they_wait_on_and_nothing_else() {
        let mut state = DomainState::new();
        let (linux, win) = (env("linux"), env("win"));
        state.register_environment(&linux, "devbox").expect("env");
        state.register_environment(&win, "pc").expect("env");
        let mut add = |title: &str, scope: TaskScope| {
            let id = state
                .create(title, None, scope, ProvenanceOrigin::Manual, None)
                .expect("create");
            state.assign_numbers_for_persistence();
            (id, state.get(id).expect("task").number.expect("number"))
        };
        let project = |path: &str| TaskScope::Project { path: path.into() };
        let (deep, deep_number) = add("deep", project("/mac/secret"));
        let (near, near_number) = add("near", TaskScope::Global);
        let (work, _) = add("work", project("/mac/app"));
        let (gone, _) = add("gone", TaskScope::Global);
        add("private", project("/mac/private"));
        state.set_after(near, &[deep_number]).expect("after");
        state.set_after(work, &[near_number]).expect("after");
        for id in [work, gone] {
            state.set_task_env(id, Some(linux.clone())).expect("env");
        }
        state.soft_delete(gone).expect("delete");
        for (on, path) in [(&linux, "/srv/app"), (&win, "/pc/app")] {
            state
                .register_checkout("/mac/app", on, path)
                .expect("checkout");
        }
        state
            .set_project_title("/mac/private", "Private")
            .expect("title");
        state.hide_assignee("dana");

        let mirror = state.mirror_for(&linux);
        let mut ids: Vec<Uuid> = mirror.tasks().iter().map(|task| task.id).collect();
        let mut expected = vec![deep, near, work];
        ids.sort();
        expected.sort();
        assert_eq!(ids, expected);
        assert_eq!(mirror.environments().keys().collect::<Vec<_>>(), [&linux]);
        assert_eq!(
            mirror.projects().keys().collect::<Vec<_>>(),
            ["/mac/app"],
            "no other project, by name or by checkout"
        );
        assert_eq!(
            mirror.projects()["/mac/app"].checkouts,
            BTreeMap::from([(linux.clone(), vec![Checkout::at("/srv/app")])])
        );
        assert!(mirror.hidden_assignees().is_empty());
        assert_eq!(mirror.undo_len(), 0);

        // The same for one that is only named by id, and what that waits on.
        state.set_after(work, &[]).expect("after");
        assert_eq!(state.mirror_for(&linux).tasks().len(), 1);
        state.task_mut(work).expect("task").after_ids = vec![near];
        let mirror = state.mirror_for(&linux);
        let mut ids: Vec<Uuid> = mirror.tasks().iter().map(|task| task.id).collect();
        ids.sort();
        assert_eq!(ids, expected);
        assert_eq!(mirror.get(work).expect("work").after_ids, [near]);
    }

    #[test]
    fn a_hand_back_a_person_overtook_is_kept_closed_and_changes_nothing_else() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        state.set_status(id, HumanStatus::Done).expect("done");
        let undo = state.undo_len();
        let done = ReviewDraft::from_input(Some("built it"), &[], None, BlockOn::default());
        let done = done.expect("draft");
        state
            .record_overtaken(id, HandBack::Review(done), "claude")
            .expect("keep");
        let why = BlockDraft::from_input(Some("which db?"), None, &[], BlockOn::default());
        let why = why.expect("draft");
        state
            .record_overtaken(id, HandBack::Blocked(why), "claude")
            .expect("keep");
        let task = state.get(id).expect("task");
        assert_eq!(task.status, HumanStatus::Done);
        assert_eq!(task.block, None);
        assert_eq!(state.undo_len(), undo);
        let [review, block] = task.past_blocks.as_slice() else {
            panic!("two records: {:?}", task.past_blocks);
        };
        assert_eq!(review.done.as_deref(), Some("built it"));
        assert_eq!((review.round, review.resolution), (1, None));
        assert_eq!(block.why.as_deref(), Some("which db?"));
        assert!(task.past_blocks.iter().all(|record| {
            record.closed_at.is_some() && record.closed_by.as_deref() == Some("claude")
        }));
    }

    #[test]
    fn a_remote_project_runs_its_tasks_there_and_no_two_projects_share_a_checkout() {
        let mut state = two_projects();
        let linux = env("linux");
        let TaskScope::Project { path: local } = state.tasks()[0].scope.clone() else {
            panic!("a project task");
        };
        assert_eq!(
            state.register_remote_project(&linux, "/srv/api", "Api"),
            Err(DomainError::UnknownEnvironment(linux.clone()))
        );
        state.register_environment(&linux, "devbox").expect("env");
        assert_eq!(
            state.register_remote_project(&linux, "srv/api", "Api"),
            Err(DomainError::InvalidCheckout)
        );
        let key = "tsk-env://linux/srv/api".to_string();
        assert_eq!(
            state.register_remote_project(&linux, "/srv/api/", "Api"),
            Ok((key.clone(), true))
        );
        assert_eq!(state.undo_len(), 0);
        assert_eq!(
            state.register_remote_project(&linux, "/srv/api", " Api "),
            Ok((key.clone(), false))
        );
        for refused in [
            state
                .register_remote_project(&linux, "/srv/api", "Other")
                .map(drop),
            state
                .register_checkout(&local, &linux, "/srv/api")
                .map(drop),
        ] {
            assert!(matches!(refused, Err(DomainError::CheckoutTaken { .. })));
        }
        assert!(matches!(
            state.register_remote_project(&linux, "/srv/other", "api"),
            Err(DomainError::ProjectTitleTaken { .. })
        ));

        let id = state
            .create(
                "there",
                None,
                TaskScope::Project { path: key.clone() },
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        let env_of = |state: &DomainState, id| state.env_of(state.get(id).expect("task"));
        assert_eq!(env_of(&state, id), Some(linux.clone()));
        let local_id = state.tasks()[0].id;
        assert_eq!(env_of(&state, local_id), None);
        state
            .set_env_on_create(local_id, Some(linux.clone()))
            .expect("env");
        assert_eq!(env_of(&state, local_id), Some(linux));

        // Another process's save in between keeps this one's unsaved project.
        state.merge_tasks_from_disk(&two_projects());
        assert!(state.projects()[&key].default_env.is_some());
        assert_eq!(state.project_title(&key), Some("Api"));
    }

    fn two_projects() -> DomainState {
        let mut state = DomainState::new();
        for path in ["/w/site-a/wp-content", "/w/site-b/wp-content"] {
            state
                .create(
                    "seed",
                    None,
                    TaskScope::Project { path: path.into() },
                    ProvenanceOrigin::Manual,
                    None,
                )
                .expect("create");
        }
        state
    }

    #[test]
    fn project_titles_are_unique_ignoring_case_and_refuse_desk_slashes_and_controls() {
        let mut state = two_projects();
        let a = "/w/site-a/wp-content";
        let b = "/w/site-b/wp-content";
        assert_eq!(state.set_project_title(a, "  Site   A "), Ok(true));
        assert_eq!(state.project_title(a), Some("Site A"), "normalised");
        assert_eq!(state.project_name(a), "Site A");
        assert_eq!(
            state.project_name(b),
            "wp-content",
            "untitled keeps the folder"
        );
        assert_eq!(
            state.set_project_title(a, "Site A"),
            Ok(false),
            "already so"
        );
        assert_eq!(
            state.set_project_title(b, "site a"),
            Err(DomainError::ProjectTitleTaken {
                title: "site a".into(),
                path: a.into()
            })
        );
        // A project may keep its own title in another case.
        assert_eq!(state.set_project_title(a, "SITE A"), Ok(true));
        for bad in ["Desk", "global", "a/b", "tab\u{7}bell", &"x".repeat(81)] {
            assert!(
                matches!(
                    state.set_project_title(b, bad),
                    Err(DomainError::ProjectTitleInvalid(_))
                ),
                "{bad:?} refuses"
            );
        }
        assert_eq!(
            state.set_project_title("/nowhere", "Nope"),
            Err(DomainError::UnknownProject("/nowhere".into()))
        );
        assert_eq!(state.project_titles().len(), 1, "refusals write nothing");
    }

    #[test]
    fn a_project_record_lives_while_archived_or_titled() {
        let mut state = two_projects();
        let a = "/w/site-a/wp-content";
        state.set_project_title(a, "Site A").expect("title");
        state.archive_project(a).expect("archive");
        assert_eq!(state.unarchive_project(a), Ok(true));
        assert_eq!(
            state.project_title(a),
            Some("Site A"),
            "unarchive keeps the title"
        );
        assert_eq!(state.unarchive_project(a), Ok(false), "already unarchived");
        state.archive_project(a).expect("archive again");
        state.set_project_title(a, "").expect("clear");
        assert!(state.is_project_archived(a), "clearing keeps the archive");
        state.unarchive_project(a).expect("unarchive");
        assert!(state.projects().is_empty(), "nothing left: no record");
    }

    #[test]
    fn a_title_change_undoes_once_and_a_stale_one_refuses() {
        let mut state = two_projects();
        let a = "/w/site-a/wp-content";
        state.set_project_title(a, "Site A").expect("title");
        state.set_project_title(a, "Alpha").expect("rename");
        state.undo().expect("undo rename");
        assert_eq!(state.project_title(a), Some("Site A"));
        state.undo().expect("undo title");
        assert_eq!(state.project_title(a), None);
        assert!(state.projects().is_empty());

        // Another writer's change since the entry: the undo refuses and keeps it.
        state.set_project_title(a, "Site A").expect("title");
        state.restore_project_title(a, Some("Theirs".into()));
        assert!(!state.top_undo_is_live());
        assert_eq!(state.undo(), Err(DomainError::StaleProjectUndo(a.into())));
        assert_eq!(state.project_title(a), Some("Theirs"));
        assert_eq!(state.undo_len(), 1, "a refused undo keeps its entry");
        state.prune_undo_for_persistence();
        assert_eq!(state.undo_len(), 0, "the save drops the stale entry");

        // A rename whose old title another project has since taken refuses too: the undo
        // would leave two projects with one title.
        let b = "/w/site-b/wp-content";
        state.set_project_title(a, "Alpha").expect("rename");
        state.set_project_title(a, "Beta").expect("rename again");
        // Another writer gives B the title A's last rename freed.
        state.restore_project_title(b, Some("Alpha".into()));
        assert_eq!(
            state.undo(),
            Err(DomainError::StaleProjectUndo(a.into())),
            "Alpha belongs to B now"
        );
        assert_eq!(state.project_title(a), Some("Beta"));
    }

    #[test]
    fn task_and_project_flags_are_independent() {
        let mut state = DomainState::new();
        let scope = TaskScope::Project {
            path: "/repos/p".into(),
        };
        let t = state
            .create("T", None, scope.clone(), ProvenanceOrigin::Manual, None)
            .expect("create");
        let other = state
            .create("Other", None, scope, ProvenanceOrigin::Manual, None)
            .expect("create");

        state.archive_task(t).expect("archive task T");
        state
            .archive_project("/repos/p")
            .expect("archive project P");
        state
            .unarchive_project("/repos/p")
            .expect("unarchive project P");

        let task_t = state.get(t).expect("task exists");
        let task_other = state.get(other).expect("task exists");
        assert!(
            task_t.archived,
            "T is still archived after the project round-trip"
        );
        assert!(!task_other.archived, "P's other task is untouched");
        assert!(state.is_hidden(task_t), "T is hidden by its own flag");
        assert!(!state.is_hidden(task_other));
        assert!(state.projects().is_empty());
    }

    #[test]
    fn set_status_accepts_each_human_status() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        for status in [
            HumanStatus::Open,
            HumanStatus::Ready,
            HumanStatus::Started,
            HumanStatus::Blocked,
            HumanStatus::Review,
            HumanStatus::Done,
        ] {
            state
                .set_status(id, status)
                .expect("set_status must accept every human status");
            assert_eq!(state.get(id).expect("task exists").status, status);
        }
    }

    #[test]
    fn complete_sets_status_done() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        state.complete(id).expect("complete known id");
        assert_eq!(
            state.get(id).expect("task exists").status,
            HumanStatus::Done
        );
    }

    #[test]
    fn reopen_on_done_sets_status_open() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        state.complete(id).expect("complete known id");
        state.reopen(id).expect("reopen known id");
        assert_eq!(
            state.get(id).expect("task exists").status,
            HumanStatus::Open
        );
    }

    #[test]
    fn soft_delete_flags_task_but_keeps_it_in_store() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        state.soft_delete(id).expect("soft_delete known id");
        assert_eq!(state.tasks().len(), 1);
        let task = state.get(id).expect("soft-deleted task still gettable");
        assert!(task.soft_deleted);
    }

    #[test]
    fn edit_updates_title_notes_and_scope() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        let project = TaskScope::Project {
            path: "/home/me/proj".into(),
        };
        state
            .edit(
                id,
                "  New title  ",
                Some("updated notes".into()),
                project.clone(),
                None,
            )
            .expect("edit known id");
        let task = state.get(id).expect("task exists");
        assert_eq!(task.title, "New title");
        assert_eq!(task.notes.as_deref(), Some("updated notes"));
        assert_eq!(task.scope, project);
    }

    /// An edit changes the fields it names and nothing else, all under one revision.
    #[test]
    fn an_edit_leaves_the_fields_it_does_not_name() {
        let mut state = DomainState::new();
        let first = state
            .create(
                "First",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        let id = state
            .create(
                "Kept title",
                Some("kept notes".into()),
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                Some("kept-thread".into()),
            )
            .expect("create");
        state.assign_numbers_for_persistence();
        let number = state
            .get(first)
            .and_then(|task| task.number)
            .expect("number");
        let step = state.add_step(id, "kept step").expect("step");
        state
            .assign(id, Some(Assignee::person("sam")))
            .expect("assign");
        let before = state.get(id).expect("task").clone();

        assert!(TaskEdit::default().is_empty());
        let due = TaskEdit {
            due: Some(Some("2026-11-30".into())),
            after: Some(vec![number, number]),
            ..TaskEdit::default()
        };
        assert!(!due.is_empty());
        state.edit_task(id, &due).expect("edit");
        let task = state.get(id).expect("task").clone();
        assert_eq!(task.due.as_deref(), Some("2026-11-30"));
        assert_eq!(task.after, [number]);
        assert_eq!(
            (
                &task.title,
                &task.notes,
                &task.thread,
                &task.scope,
                &task.steps
            ),
            (
                &before.title,
                &before.notes,
                &before.thread,
                &before.scope,
                &before.steps
            )
        );
        assert_eq!(task.assigned(), before.assigned());
        assert_eq!(task.history.len(), before.history.len() + 1);
        assert_eq!(
            task.history
                .last()
                .and_then(|event| event.detail.as_ref())
                .map(|d| d.fields.clone()),
            Some(vec![EditedField::After, EditedField::Due])
        );

        // One bad part refuses the whole edit.
        let itself = state.get(id).and_then(|task| task.number).expect("number");
        for refused in [
            TaskEdit {
                after: Some(vec![itself]),
                ..TaskEdit::default()
            },
            TaskEdit {
                step_renames: vec![(step, " ".into())],
                ..TaskEdit::default()
            },
            TaskEdit {
                step_removals: vec![Uuid::new_v4()],
                ..TaskEdit::default()
            },
        ] {
            let refused = TaskEdit {
                title: Some("Changed".into()),
                ..refused
            };
            assert!(state.edit_task(id, &refused).is_err(), "{refused:?}");
            assert_eq!(state.get(id), Some(&task), "{refused:?}");
        }
        // Clearing is a change too.
        let cleared = TaskEdit {
            notes: Some(None),
            due: Some(None),
            ..TaskEdit::default()
        };
        state.edit_task(id, &cleared).expect("clear");
        let task = state.get(id).expect("task");
        assert_eq!((&task.notes, &task.due), (&None, &None));
        assert_eq!(task.title, "Kept title");
    }

    #[test]
    fn task_session_edit_renames_steps_on_one_revision() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        let first = state.add_step(id, "first").expect("first step");
        let second = state.add_step(id, "second").expect("second step");
        let before = state.get(id).expect("task").clone();

        state
            .edit_task(
                id,
                &TaskEdit {
                    title: Some("Edited title".into()),
                    notes: Some(Some("edited notes".into())),
                    step_renames: vec![
                        (first, "first revised".into()),
                        (second, "second revised".into()),
                    ],
                    ..TaskEdit::default()
                },
            )
            .expect("atomic session edit");

        let task = state.get(id).expect("task");
        assert_eq!(task.title, "Edited title");
        assert_eq!(task.steps[0].text, "first revised");
        assert_eq!(task.steps[1].text, "second revised");
        assert_eq!(task.merge_base_revision, Some(before.revision));
        assert_ne!(task.revision, before.revision);
        assert_eq!(
            task.history
                .iter()
                .rev()
                .take(3)
                .map(|event| &event.kind)
                .collect::<Vec<_>>(),
            vec![
                &TaskEventKind::StepRenamed,
                &TaskEventKind::StepRenamed,
                &TaskEventKind::Edited,
            ]
        );
    }

    #[test]
    fn task_session_edit_ignores_unchanged_and_removed_step_renames() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        let unchanged = state.add_step(id, "unchanged").expect("unchanged step");
        let removed = state.add_step(id, "removed").expect("removed step");
        let before = state.get(id).expect("task").history.len();

        state
            .edit_task(
                id,
                &TaskEdit {
                    step_renames: vec![
                        (unchanged, " unchanged ".into()),
                        (removed, "renamed but removed".into()),
                    ],
                    step_removals: vec![removed, removed],
                    ..TaskEdit::default()
                },
            )
            .expect("normalize overlapping changes");

        let task = state.get(id).expect("task");
        assert_eq!(task.steps.len(), 1);
        assert_eq!(task.steps[0].text, "unchanged");
        assert_eq!(
            task.history[before..]
                .iter()
                .map(|event| event.kind)
                .collect::<Vec<_>>(),
            vec![TaskEventKind::Edited, TaskEventKind::StepRemoved]
        );
    }

    #[test]
    fn edit_carrying_thread_journals_one_event_and_bumps_revision_once() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        let before = state.get(id).expect("task").clone();

        state
            .edit(
                id,
                "Edited title",
                Some("edited notes".into()),
                TaskScope::Project {
                    path: "/repos/threads".into(),
                },
                Some("release-2026".into()),
            )
            .expect("edit carrying thread");

        let task = state.get(id).expect("task");
        assert_eq!(task.title, "Edited title");
        assert_eq!(task.notes.as_deref(), Some("edited notes"));
        assert_eq!(task.thread.as_deref(), Some("release-2026"));
        assert_eq!(
            task.scope,
            TaskScope::Project {
                path: "/repos/threads".into(),
            }
        );
        assert_eq!(task.history.len(), before.history.len() + 1);
        assert_eq!(
            task.history.last().map(|event| event.kind),
            Some(TaskEventKind::Edited)
        );
        assert_ne!(task.revision, before.revision);
    }

    #[test]
    fn commands_reject_unknown_id() {
        let mut state = DomainState::new();
        let missing = Uuid::new_v4();
        assert_eq!(
            state.set_status(missing, HumanStatus::Started),
            Err(DomainError::UnknownId(missing))
        );
        assert_eq!(
            state.complete(missing),
            Err(DomainError::UnknownId(missing))
        );
        assert_eq!(state.reopen(missing), Err(DomainError::UnknownId(missing)));
        assert_eq!(
            state.soft_delete(missing),
            Err(DomainError::UnknownId(missing))
        );
        assert_eq!(state.restore(missing), Err(DomainError::UnknownId(missing)));
        assert_eq!(
            state.edit(missing, "x", None, TaskScope::Global, None),
            Err(DomainError::UnknownId(missing))
        );
    }

    #[test]
    fn steps_mutations_journal_events_and_bump_revision() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        let mut previous_revision = state.get(id).expect("task").revision;
        let mut previous_len = state.get(id).expect("task").history.len();

        let mut assert_journaled = |state: &DomainState, kind: TaskEventKind| {
            let task = state.get(id).expect("task exists");
            let revision = task.revision;
            assert_ne!(revision, previous_revision, "revision must change");
            previous_revision = revision;
            assert_eq!(
                task.history.len(),
                previous_len + 1,
                "exactly one history event must be appended"
            );
            previous_len = task.history.len();
            assert_eq!(task.history.last().expect("event").kind, kind);
        };

        let step = state.add_step(id, "  First step  ").expect("add step");
        assert_journaled(&state, TaskEventKind::StepAdded);
        assert_eq!(
            state.get(id).expect("task").steps,
            vec![Step {
                id: step,
                text: "First step".into(),
                done: false,
            }],
            "add must trim and append at the end"
        );

        state.toggle_step(id, step).expect("toggle on");
        assert_journaled(&state, TaskEventKind::StepChecked);
        assert!(state.get(id).expect("task").steps[0].done);

        state.toggle_step(id, step).expect("toggle off");
        assert_journaled(&state, TaskEventKind::StepUnchecked);
        assert!(!state.get(id).expect("task").steps[0].done);

        state
            .rename_step(id, step, "  Renamed step  ")
            .expect("rename steps step");
        assert_journaled(&state, TaskEventKind::StepRenamed);
        assert_eq!(
            state.get(id).expect("task").steps[0].text,
            "Renamed step",
            "rename must trim"
        );

        state.remove_step(id, step).expect("remove step");
        assert_journaled(&state, TaskEventKind::StepRemoved);
        assert!(state.get(id).expect("task").steps.is_empty());
    }

    #[test]
    fn insert_and_move_steps_keep_identity_and_done() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        let a = state.add_step(id, "a").expect("a");
        let c = state.add_step(id, "c").expect("c");
        let b = state.insert_step(id, "b", 1).expect("insert b");
        let tail = state.insert_step(id, "tail", 99).expect("insert past end");
        let order = |state: &DomainState| {
            state
                .get(id)
                .expect("task")
                .steps
                .iter()
                .map(|step| step.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(order(&state), vec![a, b, c, tail]);

        state.toggle_step(id, c).expect("check c");
        let revision = state.get(id).expect("task").revision;
        assert_eq!(state.move_step(id, c, 0), Ok(true));
        assert_eq!(order(&state), vec![c, a, b, tail]);
        let task = state.get(id).expect("task");
        assert!(task.steps[0].done, "a moved step keeps its done flag");
        assert_eq!(task.steps[0].text, "c");
        assert_ne!(task.revision, revision);
        assert_eq!(
            task.history.last().map(|event| event.kind),
            Some(TaskEventKind::Edited),
            "a move journals as an edit, never as a rename"
        );

        assert_eq!(
            state.move_step(id, c, 99),
            Ok(true),
            "clamps to the last slot"
        );
        assert_eq!(order(&state), vec![a, b, tail, c]);
        let history = state.get(id).expect("task").history.len();
        assert_eq!(state.move_step(id, c, 3), Ok(false), "own slot is a no-op");
        assert_eq!(state.get(id).expect("task").history.len(), history);
        let missing = Uuid::new_v4();
        assert_eq!(
            state.move_step(id, missing, 0),
            Err(DomainError::UnknownStep(missing))
        );
    }

    #[test]
    fn task_session_edit_places_new_steps_after_their_anchor() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        let first = state.add_step(id, "first").expect("first");
        let second = state.add_step(id, "second").expect("second");
        state
            .edit_task(
                id,
                &TaskEdit {
                    step_adds: vec!["between".into()],
                    step_adds_after: Some(first),
                    ..TaskEdit::default()
                },
            )
            .expect("anchored add");
        let texts = |state: &DomainState| {
            state
                .get(id)
                .expect("task")
                .steps
                .iter()
                .map(|step| step.text.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(texts(&state), vec!["first", "between", "second"]);
        // A removed anchor falls back to the end.
        state
            .edit_task(
                id,
                &TaskEdit {
                    step_removals: vec![first],
                    step_adds: vec!["last".into()],
                    step_adds_after: Some(first),
                    ..TaskEdit::default()
                },
            )
            .expect("anchor removed");
        assert_eq!(texts(&state), vec!["between", "second", "last"]);
        assert_eq!(state.get(id).expect("task").steps[1].id, second);
    }

    #[test]
    fn toggle_step_keeps_human_status_including_completing_last_step() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        state
            .set_status(id, HumanStatus::Started)
            .expect("set_status");
        let step = state.add_step(id, "Only step").expect("add step");
        state
            .toggle_step(id, step)
            .expect("toggle the only step done");
        let task = state.get(id).expect("task exists");
        assert!(task.steps[0].done, "the only step is now done");
        assert_eq!(
            task.status,
            HumanStatus::Started,
            "completing the steps must never change human status"
        );
    }

    #[test]
    fn step_commands_reject_unknown_ids_and_empty_text() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        let step = state.add_step(id, "Step").expect("add step");
        let missing_task = Uuid::new_v4();
        let missing_item = Uuid::new_v4();

        assert_eq!(
            state.add_step(missing_task, "x"),
            Err(DomainError::UnknownId(missing_task))
        );
        assert_eq!(
            state.toggle_step(missing_task, step),
            Err(DomainError::UnknownId(missing_task))
        );
        assert_eq!(
            state.rename_step(missing_task, step, "x"),
            Err(DomainError::UnknownId(missing_task))
        );
        assert_eq!(
            state.remove_step(missing_task, step),
            Err(DomainError::UnknownId(missing_task))
        );
        assert_eq!(
            state.toggle_step(id, missing_item),
            Err(DomainError::UnknownStep(missing_item))
        );
        assert_eq!(
            state.rename_step(id, missing_item, "x"),
            Err(DomainError::UnknownStep(missing_item))
        );
        assert_eq!(
            state.remove_step(id, missing_item),
            Err(DomainError::UnknownStep(missing_item))
        );
        assert_eq!(state.add_step(id, "   "), Err(DomainError::EmptyStepText));
        assert_eq!(
            state.rename_step(id, step, "  "),
            Err(DomainError::EmptyStepText)
        );

        let task = state.get(id).expect("task exists");
        assert_eq!(
            task.steps,
            vec![Step {
                id: step,
                text: "Step".into(),
                done: false,
            }],
            "refused commands must not mutate the steps"
        );
        assert_eq!(
            task.history.len(),
            2,
            "no journal writes for refused commands"
        );
    }

    #[test]
    fn create_notice_defers_n_until_persistence_and_never_gets_a_t_number() {
        let mut state = DomainState::new();
        let first = state
            .create_notice(
                "welcome",
                "  Welcome to tsk  ",
                Some("read me".into()),
                HumanStatus::Ready,
                TaskScope::Global,
                vec![("open the board".into(), false), ("press ?".into(), true)],
            )
            .expect("notice");
        let second = state
            .create_notice(
                "whats-new",
                "What's new",
                None,
                HumanStatus::Started,
                TaskScope::Global,
                Vec::new(),
            )
            .expect("notice");
        assert_eq!(
            state.create_notice(
                "empty",
                "  ",
                None,
                HumanStatus::Ready,
                TaskScope::Global,
                Vec::new()
            ),
            Err(DomainError::EmptyTitle)
        );
        assert_eq!(state.next_notice_number, 1);
        assert_eq!(state.next_task_number, 1);

        let task = state.get(first).expect("first notice");
        assert_eq!(task.title, "Welcome to tsk");
        assert_eq!(task.notes.as_deref(), Some("read me"));
        assert_eq!(task.number, None);
        assert_eq!(
            task.notice,
            Some(Notice {
                catalog_id: "welcome".into(),
                number: None,
            })
        );
        assert_eq!(task.board_identifier(), None);
        assert_eq!(
            task.steps
                .iter()
                .map(|step| (step.text.as_str(), step.done))
                .collect::<Vec<_>>(),
            vec![("open the board", false), ("press ?", true)]
        );
        assert_eq!(
            task.history
                .iter()
                .map(|event| event.kind)
                .collect::<Vec<_>>(),
            vec![TaskEventKind::Created]
        );
        let task = state.get(second).expect("second notice");
        assert_eq!(task.status, HumanStatus::Started);
        assert_eq!(task.notice.as_ref().map(|notice| notice.number), Some(None));

        state.assign_numbers_for_persistence();
        assert_eq!(
            state
                .get(first)
                .expect("notice")
                .notice
                .as_ref()
                .and_then(|notice| notice.number),
            Some(1)
        );
        assert_eq!(
            state
                .get(second)
                .expect("notice")
                .notice
                .as_ref()
                .and_then(|notice| notice.number),
            Some(2)
        );
        assert_eq!(state.next_notice_number, 3);

        let ordinary = create_sample(&mut state);
        state.assign_numbers_for_persistence();
        assert_eq!(state.get(first).expect("notice").number, None);
        assert_eq!(state.get(second).expect("notice").number, None);
        assert_eq!(state.get(ordinary).expect("task").number, Some(1));
        assert_eq!(state.next_task_number, 2);
    }

    #[test]
    fn concurrent_notice_creates_get_distinct_n_numbers_under_merge_and_assign() {
        let mut left = DomainState::new();
        let mut right = DomainState::new();
        let left_id = left
            .create_notice(
                "left",
                "Left notice",
                None,
                HumanStatus::Ready,
                TaskScope::Global,
                Vec::new(),
            )
            .expect("left");
        let right_id = right
            .create_notice(
                "right",
                "Right notice",
                None,
                HumanStatus::Ready,
                TaskScope::Global,
                Vec::new(),
            )
            .expect("right");

        left.merge_for_save(&right).expect("merge");
        left.assign_numbers_for_persistence();

        let left_n = left
            .get(left_id)
            .expect("left")
            .notice
            .as_ref()
            .and_then(|notice| notice.number);
        let right_n = left
            .get(right_id)
            .expect("right")
            .notice
            .as_ref()
            .and_then(|notice| notice.number);
        assert_eq!(left_n, Some(1));
        assert_eq!(right_n, Some(2));
        assert_ne!(left_n, right_n);
        assert_eq!(left.next_notice_number, 3);
        assert_eq!(
            left.get(left_id)
                .expect("left")
                .board_identifier()
                .as_deref(),
            Some("N1")
        );
        assert_eq!(
            left.get(right_id)
                .expect("right")
                .board_identifier()
                .as_deref(),
            Some("N2")
        );
    }

    #[test]
    fn board_identifier_paints_n_for_notices_and_t_for_numbered_tasks() {
        let mut state = DomainState::new();
        let notice = state
            .create_notice(
                "welcome",
                "Welcome",
                None,
                HumanStatus::Ready,
                TaskScope::Global,
                Vec::new(),
            )
            .expect("notice");
        let draft = create_sample(&mut state);
        assert_eq!(state.get(notice).expect("notice").board_identifier(), None);
        assert_eq!(state.get(draft).expect("draft").board_identifier(), None);
        state.assign_numbers_for_persistence();
        assert_eq!(
            state.get(notice).expect("notice").board_identifier(),
            Some("N1".to_string())
        );
        assert_eq!(
            state.get(draft).expect("task").board_identifier(),
            Some("T1".to_string())
        );
        assert!(state.get(notice).expect("notice").is_notice());
        assert!(!state.get(draft).expect("task").is_notice());
    }

    #[test]
    fn edit_status_scope_thread_complete_soft_delete_leave_number_unchanged() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        state.assign_numbers_for_persistence();
        let number = state.get(id).and_then(|task| task.number);
        state
            .edit(
                id,
                "edited",
                None,
                TaskScope::Project {
                    path: "/project".into(),
                },
                Some("thread".into()),
            )
            .expect("edit");
        state.set_status(id, HumanStatus::Started).expect("status");
        state.complete(id).expect("complete");
        state.soft_delete(id).expect("delete");
        assert_eq!(state.get(id).and_then(|task| task.number), number);
    }

    #[test]
    fn undo_of_complete_and_of_soft_delete_keeps_the_same_number() {
        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        state.assign_numbers_for_persistence();
        let number = state.get(id).and_then(|task| task.number);
        state.complete(id).expect("complete");
        state.undo().expect("undo complete");
        state.soft_delete(id).expect("delete");
        state.undo().expect("undo delete");
        assert_eq!(state.get(id).and_then(|task| task.number), number);
    }

    #[test]
    fn removed_status_and_step_wire_names_are_rejected() {
        assert!(serde_json::from_str::<HumanStatus>("\"todo\"").is_err());
        assert!(serde_json::from_str::<HumanStatus>("\"doing\"").is_err());
        assert!(serde_json::from_str::<TaskEventKind>("\"checklist_item_added\"").is_err());

        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        let mut document = serde_json::to_value(&state).expect("serialize current task");
        document["tasks"][0]["checklist"] = serde_json::json!([]);
        let error = serde_json::from_value::<DomainState>(document)
            .expect_err("old checklist field must be rejected");
        assert!(error.to_string().contains("checklist"));
        assert_eq!(state.get(id).expect("task").steps, Vec::<Step>::new());
    }

    #[test]
    fn current_schema_requires_counter_task_revision_and_undo_revision() {
        let mut document = serde_json::to_value(DomainState::new()).expect("serialize state");
        document
            .as_object_mut()
            .expect("state object")
            .remove("next_task_number");
        assert!(serde_json::from_value::<DomainState>(document).is_err());

        let mut state = DomainState::new();
        let id = create_sample(&mut state);
        let mut document = serde_json::to_value(&state).expect("serialize task");
        document["tasks"][0]
            .as_object_mut()
            .expect("task object")
            .remove("revision");
        assert!(serde_json::from_value::<DomainState>(document).is_err());

        state.complete(id).expect("complete");
        let mut document = serde_json::to_value(state).expect("serialize undo");
        let variant = document["undo_stack"][0]
            .as_object_mut()
            .expect("undo variant")
            .values_mut()
            .next()
            .expect("variant payload")
            .as_object_mut()
            .expect("undo payload");
        variant.remove("expected_revision");
        assert!(serde_json::from_value::<DomainState>(document).is_err());
    }

    #[test]
    fn removed_dark_engine_fields_are_rejected() {
        let mut state = DomainState::new();
        create_sample(&mut state);
        let document = serde_json::to_value(state).expect("serialize current task");

        for field in ["capsule", "agent_meta", "last_observed"] {
            let mut with_removed_field = document.clone();
            with_removed_field["tasks"][0][field] = serde_json::Value::Null;
            assert!(
                serde_json::from_value::<DomainState>(with_removed_field).is_err(),
                "removed task field {field} must be rejected"
            );
        }

        let mut with_attempts = document;
        with_attempts["active_attempts"] = serde_json::json!([]);
        assert!(serde_json::from_value::<DomainState>(with_attempts).is_err());
    }
}
