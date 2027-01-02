//! Queue Section Query: pure derivation of the board sections from a task snapshot.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use uuid::Uuid;

mod all;
pub use all::{
    first_row, merge_boards, nearest_row, AllQueue, AllSection, HomeGroup, HomeQueue, HomeRow,
};

use crate::domain::{BlockOn, EnvId, HumanStatus, Task, TaskScope};
use crate::placement::Placement;
use crate::scope::{
    is_local_project_path, parse_remote_project_key, PathIdentityCache, ProjectNames,
};

/// An assignee as its handle: `@claude`, `@dana`, or `@you` (your configured name).
pub fn assignee_handle(name: &str) -> String {
    format!(
        "@{}",
        crate::text::terminal_text(&crate::domain::display_name(name))
    )
}

/// How far a live task's steps have come, `steps 3/5`, for its row label and its `tsk list`
/// row. Only started, blocked and review tasks with at least one step say it: a count on a
/// task nobody is working on reads as noise.
pub fn step_progress_label(status: HumanStatus, done: usize, total: usize) -> Option<String> {
    let live = matches!(
        status,
        HumanStatus::Started | HumanStatus::Blocked | HumanStatus::Review
    );
    (live && total > 0).then(|| format!("steps {done}/{total}"))
}

/// The board's persistent navigation destinations.
///
/// Tabs never disappear and their digit meanings never shift: `1` desk, `2` the
/// selected project's board, `3` the projects index. Slot 2 with no selected project
/// opens the project picker instead of changing meaning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NavTab {
    #[default]
    Desk,
    ProjectBoard,
    Projects,
}

/// The two tab lenses reachable directly by digit. Slot 2 is a [`NavTab::ProjectBoard`],
/// carried by the model's selected project rather than by this enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BoardTab {
    #[default]
    Desk,
    Projects,
}

impl From<BoardTab> for NavTab {
    fn from(tab: BoardTab) -> Self {
        match tab {
            BoardTab::Desk => NavTab::Desk,
            BoardTab::Projects => NavTab::Projects,
        }
    }
}

/// Which list region a section belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionKind {
    /// Blocked and review tasks that need a human.
    NeedsYou,
    InMotion,
    OnDeck,
    /// Open tasks under ON DECK (header + dim rows, collapsible).
    Inbox,
    Done,
    /// The done drawer's archived group (header + dim rows, collapsible).
    Archived,
}

/// Row id the archived group's header occupies in `visible_task_ids`.
/// Chrome, not a task: `BoardModel::selected_id()` hides it from verbs.
pub const ARCHIVED_HEADER_ROW_ID: Uuid = Uuid::from_u128(0xFFFF_FFFF_FFFF_FFFF_0000_0000_0000_0001);

/// Row id the inbox group's header occupies in `visible_task_ids`.
/// Chrome, not a task: `BoardModel::selected_id()` hides it from verbs.
pub const INBOX_HEADER_ROW_ID: Uuid = Uuid::from_u128(0xFFFF_FFFF_FFFF_FFFF_0000_0000_0000_0002);

/// Session thread filter for the project board. It narrows every status section,
/// done drawer included; `All` is the unfiltered board.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ThreadFilter {
    #[default]
    All,
    /// Only tasks whose normalized thread matches this name (ASCII-case-insensitive).
    Named(String),
    /// Only tasks with no thread at all.
    Without,
}

impl ThreadFilter {
    /// Whether `task` passes this filter.
    pub fn admits(&self, task: &Task) -> bool {
        match self {
            ThreadFilter::All => true,
            ThreadFilter::Named(name) => task
                .thread
                .as_deref()
                .is_some_and(|thread| thread.eq_ignore_ascii_case(name)),
            ThreadFilter::Without => task.thread.is_none(),
        }
    }

    /// The label the board's thread control paints for this filter.
    pub fn label(&self) -> String {
        match self {
            ThreadFilter::All => "all".to_string(),
            ThreadFilter::Named(name) => format!("#{name}"),
            ThreadFilter::Without => "without a thread".to_string(),
        }
    }
}

/// Session assignee filter for the project board. It combines with the thread filter
/// (both must admit a task) and narrows every status section, done drawer included.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AssigneeFilter {
    #[default]
    All,
    /// Only tasks assigned to this name (ASCII-case-insensitive), even when its profile
    /// was removed from `config.toml`.
    Named(String),
    /// Only tasks with no assignee.
    Unassigned,
}

impl AssigneeFilter {
    /// Whether `task` passes this filter.
    fn admits(&self, task: &Task) -> bool {
        match self {
            AssigneeFilter::All => true,
            AssigneeFilter::Named(name) => task
                .assignee
                .as_deref()
                .is_some_and(|assignee| assignee.eq_ignore_ascii_case(name)),
            AssigneeFilter::Unassigned => task.assignee.is_none(),
        }
    }

    /// The label the board's filter control paints for this filter.
    pub fn label(&self) -> String {
        match self {
            AssigneeFilter::All => "all".to_string(),
            AssigneeFilter::Named(name) => assignee_handle(name),
            AssigneeFilter::Unassigned => "unassigned".to_string(),
        }
    }
}

/// Which machine a board that knows several is looked at for: the desk, and the projects that are
/// checked out there with all their tasks. It says what shows and nothing else: where a task runs
/// is the task's own, and what its row says of that stays.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum EnvFilter {
    #[default]
    All,
    /// The board's own machine.
    Local,
    Env(EnvId),
}

impl EnvFilter {
    /// Whether the project at `path` is on the machine.
    pub fn shows_project(&self, path: &str, placement: &Placement) -> bool {
        let env = match self {
            EnvFilter::All => return true,
            EnvFilter::Local => None,
            EnvFilter::Env(env) => Some(env),
        };
        match (placement.places(path), env) {
            (Some(places), None) => places.local.is_some(),
            (Some(places), Some(env)) => places.on.contains_key(env),
            (None, None) => is_local_project_path(path),
            // Where the board was opened, before it knows of that directory.
            (None, Some(env)) => parse_remote_project_key(path).is_some_and(|(on, _)| on == *env),
        }
    }

    pub fn shows(&self, task: &Task, placement: &Placement) -> bool {
        match &task.scope {
            TaskScope::Global => true,
            TaskScope::Project { path } => {
                self.shows_project(path, placement)
                    // At work there, whatever became of the checkout.
                    || matches!(self, EnvFilter::Env(env) if placement.env(task.id) == Some(env))
            }
        }
    }
}

/// The project board's combined filter: a thread choice AND an assignee choice.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BoardFilter {
    pub thread: ThreadFilter,
    pub assignee: AssigneeFilter,
}

impl BoardFilter {
    /// A thread-only filter (assignee `All`).
    pub fn thread(thread: ThreadFilter) -> Self {
        Self {
            thread,
            ..Self::default()
        }
    }

    /// An assignee-only filter (thread `All`).
    pub fn assignee(assignee: AssigneeFilter) -> Self {
        Self {
            assignee,
            ..Self::default()
        }
    }

    pub fn is_all(&self) -> bool {
        *self == Self::default()
    }

    fn admits(&self, task: &Task) -> bool {
        self.thread.admits(task) && self.assignee.admits(task)
    }

    /// [`Self::label_on`] for a board of one machine.
    pub fn label(&self) -> String {
        self.label_on(None)
    }

    /// The chip label: `all`, or the active choices joined by a space (`#release @claude vps`),
    /// the last one the `machine` that is looked at.
    pub fn label_on(&self, machine: Option<String>) -> String {
        filter_label(None, &self.thread, &self.assignee, machine)
    }
}

/// The active choices of a filter joined by a space, or `all`.
fn filter_label(
    project: Option<String>,
    thread: &ThreadFilter,
    assignee: &AssigneeFilter,
    machine: Option<String>,
) -> String {
    let parts: Vec<String> = [
        project,
        (*thread != ThreadFilter::All).then(|| thread.label()),
        (*assignee != AssigneeFilter::All).then(|| assignee.label()),
        machine,
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        "all".to_string()
    } else {
        parts.join(" ")
    }
}

/// Session project filter for the desk's live sections. `All` is the unfiltered desk.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ProjectFilter {
    #[default]
    All,
    /// Only projectless (desk) tasks.
    Desk,
    /// Only tasks of the project at this stored path (path spellings compared by identity).
    Named(String),
}

impl ProjectFilter {
    /// The label the desk's filter control paints for this dimension, `None` when unset.
    pub fn label(&self, names: &ProjectNames<'_>) -> Option<String> {
        match self {
            ProjectFilter::All => None,
            ProjectFilter::Desk => Some("desk".to_string()),
            ProjectFilter::Named(path) => Some(names.name(path).to_string()),
        }
    }
}

/// The desk's session filter: one project, thread, and assignee choice, combined.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeskFilter {
    pub project: ProjectFilter,
    pub thread: ThreadFilter,
    pub assignee: AssigneeFilter,
}

impl DeskFilter {
    pub fn is_all(&self) -> bool {
        *self == Self::default()
    }

    /// [`Self::label_on`] for a board of one machine.
    pub fn label(&self, names: &ProjectNames<'_>) -> String {
        self.label_on(names, None)
    }

    /// The desk filter control's label: `all`, or the active choices, e.g.
    /// `tsk #release @claude vps`, the last one the `machine` that is looked at.
    pub fn label_on(&self, names: &ProjectNames<'_>, machine: Option<String>) -> String {
        let project = self.project.label(names);
        filter_label(project, &self.thread, &self.assignee, machine)
    }

    fn admits(&self, task: &Task, identities: &PathIdentityCache) -> bool {
        let project = match (&self.project, &task.scope) {
            (ProjectFilter::All, _) => true,
            (ProjectFilter::Desk, scope) => matches!(scope, TaskScope::Global),
            (ProjectFilter::Named(wanted), TaskScope::Project { path }) => {
                identities.equivalent(path, wanted)
            }
            (ProjectFilter::Named(_), TaskScope::Global) => false,
        };
        project && self.thread.admits(task) && self.assignee.admits(task)
    }
}

/// One-level grouping inside the live status sections. Session-only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GroupBy {
    #[default]
    None,
    Project,
    Thread,
    Assignee,
}

impl GroupBy {
    pub const ALL: [GroupBy; 4] = [
        GroupBy::None,
        GroupBy::Project,
        GroupBy::Thread,
        GroupBy::Assignee,
    ];

    pub fn word(self) -> &'static str {
        match self {
            GroupBy::None => "none",
            GroupBy::Project => "project",
            GroupBy::Thread => "thread",
            GroupBy::Assignee => "assignee",
        }
    }

    /// The choice a [`Self::word`] names, as `config.toml` spells it.
    pub fn from_word(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|group| group.word() == word)
    }
}

/// Row order inside a group, or inside a section while ungrouped. Session-only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortBy {
    /// Each section's own order (status-change recency, picks, captures).
    #[default]
    Recent,
    Project,
    Thread,
    Title,
    Assignee,
    /// Earliest due day first; tasks with no due day last.
    Due,
}

impl SortBy {
    pub const ALL: [SortBy; 6] = [
        SortBy::Recent,
        SortBy::Project,
        SortBy::Thread,
        SortBy::Title,
        SortBy::Assignee,
        SortBy::Due,
    ];

    pub fn word(self) -> &'static str {
        match self {
            SortBy::Recent => "recent",
            SortBy::Project => "project",
            SortBy::Thread => "thread",
            SortBy::Title => "title",
            SortBy::Assignee => "assignee",
            SortBy::Due => "due",
        }
    }

    /// The choice a [`Self::word`] names, as `config.toml` spells it.
    pub fn from_word(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|sort| sort.word() == word)
    }
}

/// The order of the project lists: the project picker and the Projects view. Session-only,
/// never written to `config.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProjectSort {
    /// By project name, case-insensitive; ties by path.
    #[default]
    NameAsc,
    NameDesc,
    /// By the project's earliest task, newest project first.
    Newest,
    Oldest,
}

impl ProjectSort {
    pub const ALL: [ProjectSort; 4] = [
        ProjectSort::NameAsc,
        ProjectSort::NameDesc,
        ProjectSort::Newest,
        ProjectSort::Oldest,
    ];

    /// The picker's and the picker footer's name for the order.
    pub fn label(self) -> &'static str {
        match self {
            ProjectSort::NameAsc => "name A–Z",
            ProjectSort::NameDesc => "name Z–A",
            ProjectSort::Newest => "newest first",
            ProjectSort::Oldest => "oldest first",
        }
    }

    /// The Projects view header's word (`sort: name ▾`).
    pub fn word(self) -> &'static str {
        match self {
            ProjectSort::NameAsc => "name",
            ProjectSort::NameDesc => "name Z–A",
            ProjectSort::Newest => "newest",
            ProjectSort::Oldest => "oldest",
        }
    }

    /// The order `s` in the project picker steps to.
    pub fn next(self) -> Self {
        let at = Self::ALL.iter().position(|sort| *sort == self).unwrap_or(0);
        Self::ALL[(at + 1) % Self::ALL.len()]
    }
}

/// Put `items` in `sort` order, reading each item's project path with `path_of`. A project's
/// age is its earliest task's creation: tsk keeps no project date. A project with no task
/// yet (the current repository, before its first capture) counts as the newest.
pub fn sort_projects<T: Clone>(
    items: &mut [T],
    path_of: impl Fn(&T) -> String,
    tasks: &[Arc<Task>],
    sort: ProjectSort,
    names: &ProjectNames<'_>,
) {
    let identities = PathIdentityCache::default();
    // Earliest task per stored spelling first, so aliases are matched once per spelling.
    let mut earliest: HashMap<&str, SystemTime> = HashMap::new();
    for task in tasks.iter().filter(|task| !task.soft_deleted) {
        if let TaskScope::Project { path } = &task.scope {
            earliest
                .entry(path.as_str())
                .and_modify(|at| *at = (*at).min(task.created_at))
                .or_insert(task.created_at);
        }
    }
    let mut keyed: Vec<(String, String, Option<SystemTime>, usize)> = items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let path = path_of(item);
            let first = earliest
                .iter()
                .filter(|(spelling, _)| identities.equivalent(spelling, &path))
                .map(|(_, at)| *at)
                .min();
            (names.name(&path).to_lowercase(), path, first, index)
        })
        .collect();
    keyed.sort_by(|a, b| {
        let by_name = || a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1));
        match sort {
            ProjectSort::NameAsc => by_name(),
            ProjectSort::NameDesc => by_name().reverse(),
            // `None` (no task yet) is the newest: it sorts after every time, then reverses.
            ProjectSort::Newest => match (a.2, b.2) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Less,
                (Some(_), None) => Ordering::Greater,
                (Some(a), Some(b)) => b.cmp(&a),
            }
            .then_with(by_name),
            ProjectSort::Oldest => match (a.2, b.2) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(&b),
            }
            .then_with(by_name),
        }
    });
    let sorted: Vec<T> = keyed
        .into_iter()
        .map(|(_, _, _, index)| items[index].clone())
        .collect();
    items.clone_from_slice(&sorted);
}

/// One sub-group of a status section: a dim, foldable sub-header over its rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueGroup {
    /// Painted name: a project basename, `desk`, `#thread`, `no thread`, `@assignee`, or
    /// `unassigned`.
    pub label: String,
    /// Chrome row id of the sub-header. Always selectable; its rows follow unless folded.
    pub header_id: Uuid,
    pub task_ids: Vec<Uuid>,
    /// Where Enter or a double-click on the sub-header goes.
    pub target: GroupTarget,
}

/// The board a group sub-header opens: its project's board, the desk, or its thread's or
/// assignee's cross-project view. `no thread` and `unassigned` open nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupTarget {
    Project(String),
    Desk,
    Thread(String),
    Assignee(String),
    None,
}

impl GroupTarget {
    fn of(task: &Task, group: GroupBy) -> Self {
        match (group, &task.scope, task.thread.as_deref()) {
            (GroupBy::Project, TaskScope::Project { path }, _) => {
                GroupTarget::Project(path.clone())
            }
            (GroupBy::Project, TaskScope::Global, _) => GroupTarget::Desk,
            (GroupBy::Thread, _, Some(thread)) => GroupTarget::Thread(thread.to_string()),
            (GroupBy::Assignee, _, _) => {
                task.assignee.as_deref().map_or(GroupTarget::None, |name| {
                    GroupTarget::Assignee(name.to_string())
                })
            }
            (GroupBy::Thread, _, None) | (GroupBy::None, _, _) => GroupTarget::None,
        }
    }
}

/// High 64 bits shared by every group sub-header row id (chrome, never a task).
const GROUP_HEADER_ID_PREFIX: u128 = 0xFFFF_FFFF_FFFF_FFFE << 64;
const PROJECT_ROW_ID_PREFIX: u128 = 0xFFFF_FFFF_FFFF_FFFD << 64;

/// Whether `id` is a group sub-header's chrome row id.
pub fn is_group_header_id(id: Uuid) -> bool {
    id.as_u128() >> 64 == GROUP_HEADER_ID_PREFIX >> 64
}

/// Whether `id` is any fold header's chrome row id: a group sub-header, the inbox, or the
/// archived group.
pub fn is_fold_header_id(id: Uuid) -> bool {
    matches!(id, ARCHIVED_HEADER_ROW_ID | INBOX_HEADER_ROW_ID) || is_group_header_id(id)
}

/// Deterministic sub-header id for one group key inside one section kind, so fold state
/// survives repaints and snapshot merges while the group exists.
fn group_header_id(kind: SectionKind, key: &str) -> Uuid {
    let hash = fnv1a(&format!("{kind:?}\u{0}{key}"));
    Uuid::from_u128(GROUP_HEADER_ID_PREFIX | u128::from(hash))
}

/// Names the row of the project at `path`, wherever it is on a list. It is no task's and no header's.
pub fn project_row_id(path: &str) -> Uuid {
    Uuid::from_u128(PROJECT_ROW_ID_PREFIX | u128::from(fnv1a(path)))
}

/// FNV-1a: stable across runs and platforms.
fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Normalized content-search terms. Every term must match, but each may match a
/// different task field.
pub fn search_words(query: &str) -> Vec<String> {
    query.split_whitespace().map(str::to_lowercase).collect()
}

/// Whether a task matches every content-search term in its title, notes, steps,
/// thread, assignee (with or without its `@`), or painted task number. Search is Unicode-case-insensitive substring.
pub fn task_matches(task: &Task, words: &[String]) -> bool {
    task_matches_in(task, words, &Placement::default())
}

/// [`task_matches`], and the name of the machine the task is on when that is not the board's own.
pub fn task_matches_in(task: &Task, words: &[String], placement: &Placement) -> bool {
    if words.is_empty() {
        return true;
    }
    let mut searchable = task.title.to_lowercase();
    if let Some(notes) = task.notes.as_deref() {
        searchable.push('\n');
        searchable.push_str(&notes.to_lowercase());
    }
    for step in &task.steps {
        searchable.push('\n');
        searchable.push_str(&step.text.to_lowercase());
    }
    if let Some(thread) = task.thread.as_deref() {
        searchable.push('\n');
        searchable.push_str(&thread.to_lowercase());
    }
    // `@claude` and `claude` both find the assignee, as the row's `@name` reads.
    if let Some(assignee) = task.assignee.as_deref() {
        searchable.push_str("\n@");
        searchable.push_str(&assignee.to_lowercase());
    }
    if let Some(identifier) = task.board_identifier() {
        searchable.push('\n');
        searchable.push_str(&identifier.to_lowercase());
    }
    for env in placement.env_names(task.id) {
        searchable.push('\n');
        searchable.push_str(&env.to_lowercase());
    }
    words.iter().all(|word| searchable.contains(word))
}

/// How the board query is scoped for one paint/selection pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardLens<'a> {
    Desk,
    Projects,
    Project(&'a Path),
    /// Flat cross-project board for one thread name (the projects index's thread View).
    ThreadView(&'a str),
    /// Flat cross-project board for one assignee (the projects index's `@name` View).
    AssigneeView(&'a str),
    /// Read-only focus on an archived project (AC-41): the same shape as `Project`, but
    /// the project's archived state does not hide its tasks.
    ArchivedProject(&'a Path),
}

/// One selectable row of the projects index: a project and its open-work counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRow {
    /// Stored project scope path.
    pub path: String,
    /// Blocked + review count (live, open tasks only).
    pub needs_you: usize,
    /// Started count.
    pub in_motion: usize,
    /// Ready plus open tasks, matching the project's ON DECK section and inbox.
    pub on_deck: usize,
    /// Live completed tasks, excluding archived tasks and archived projects.
    pub done: usize,
    /// Distinct thread names on this project's open tasks, ordered by the most
    /// recently status-changed task first. Painted as the wide-width THREADS column.
    pub threads: Vec<String>,
    /// True when this is the invocation directory's project.
    pub current: bool,
}

/// One ordered section of the queue board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueSection {
    pub kind: SectionKind,
    /// Project path for a project-group section. `None` for every status section on
    /// the desk, project board, thread view, and drawer.
    pub project_label: Option<String>,
    /// Exact flattening for task-only consumers and selection.
    pub task_ids: Vec<Uuid>,
    pub count: usize,
    /// True when a section has zero tasks (renderer paints the empty hint).
    pub empty_hint: bool,
    /// Sub-groups in paint order while the board is grouped; empty when ungrouped.
    /// `task_ids` stays their exact concatenation.
    pub groups: Vec<QueueGroup>,
}

/// Status-line counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StatusCounts {
    pub in_motion: usize,
    pub done: usize,
    pub need: usize,
}

/// Ordered sections plus status-line counts for one snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct QueueView {
    pub sections: Vec<QueueSection>,
    pub counts: StatusCounts,
    /// The projects index rows, present only for the Projects lens.
    pub projects: Vec<ProjectRow>,
    /// The dimension [`arrange_view`] grouped by. Only sections with `groups` are grouped.
    pub group: GroupBy,
}

/// Shared handles for owned tasks, for callers that hold a plain task list.
pub fn shared_tasks(tasks: &[Task]) -> Vec<Arc<Task>> {
    tasks.iter().cloned().map(Arc::new).collect()
}

/// Derive queue sections for the active board lens.
pub fn query_lens(
    tasks: &[Arc<Task>],
    current_repo: Option<&Path>,
    lens: BoardLens<'_>,
    drawer_open: bool,
) -> QueueView {
    query_board(
        tasks,
        &BTreeSet::new(),
        current_repo,
        lens,
        drawer_open,
        &BoardFilter::default(),
    )
}

/// Derive queue sections with an archived-project set. A task is hidden when it is
/// soft-deleted, archived, or belongs to an archived project: no working lens paints it.
/// `filter` narrows the project board across every status, drawer included.
pub fn query_board(
    tasks: &[Arc<Task>],
    archived_projects: &BTreeSet<String>,
    current_repo: Option<&Path>,
    lens: BoardLens<'_>,
    drawer_open: bool,
    filter: &BoardFilter,
) -> QueueView {
    query_board_search(
        tasks,
        archived_projects,
        current_repo,
        lens,
        drawer_open,
        filter,
        &DeskFilter::default(),
        "",
    )
}

/// Derive queue sections with the same lens rules as [`query_board`], then narrow
/// every task pool by the content query. Project-index rows are filtered separately
/// by the model because they match project names and paths, not task content.
/// `desk_filter` narrows the desk across every status, drawer included.
#[allow(clippy::too_many_arguments)]
pub fn query_board_search(
    tasks: &[Arc<Task>],
    archived_projects: &BTreeSet<String>,
    current_repo: Option<&Path>,
    lens: BoardLens<'_>,
    drawer_open: bool,
    filter: &BoardFilter,
    desk_filter: &DeskFilter,
    query: &str,
) -> QueueView {
    query_board_in(
        tasks,
        archived_projects,
        current_repo,
        lens,
        drawer_open,
        filter,
        desk_filter,
        query,
        &Placement::default(),
        &EnvFilter::All,
    )
}

/// [`query_board_search`] on a board that knows other machines: `placement` says which one each
/// task and project is on, and `viewed` the one it is looked at for.
#[allow(clippy::too_many_arguments)]
pub fn query_board_in(
    tasks: &[Arc<Task>],
    archived_projects: &BTreeSet<String>,
    current_repo: Option<&Path>,
    lens: BoardLens<'_>,
    drawer_open: bool,
    filter: &BoardFilter,
    desk_filter: &DeskFilter,
    query: &str,
    placement: &Placement,
    viewed: &EnvFilter,
) -> QueueView {
    let identities = PathIdentityCache::default();
    let shows = |task: &Task| viewed.shows(task, placement);
    let words = search_words(query);
    let matches = |task: &Task| task_matches_in(task, &words, placement);
    let mut view = match lens {
        BoardLens::Desk => query_desk(
            tasks,
            archived_projects,
            drawer_open,
            |task| desk_filter.admits(task, &identities) && shows(task),
            &identities,
            matches,
        ),
        BoardLens::Projects => query_projects_index(
            tasks,
            archived_projects,
            current_repo,
            &identities,
            placement,
            viewed,
        ),
        BoardLens::Project(path) => query_project_focus(
            tasks,
            archived_projects,
            path,
            drawer_open,
            |task| filter.admits(task) && shows(task),
            &identities,
            matches,
        ),
        BoardLens::ThreadView(name) => query_cross_view(
            tasks,
            archived_projects,
            |task| {
                task.thread
                    .as_deref()
                    .is_some_and(|thread| thread.eq_ignore_ascii_case(name))
                    && shows(task)
            },
            drawer_open,
            &identities,
            matches,
        ),
        BoardLens::AssigneeView(name) => query_cross_view(
            tasks,
            archived_projects,
            |task| {
                task.assignee
                    .as_deref()
                    .is_some_and(|assignee| assignee.eq_ignore_ascii_case(name))
                    && shows(task)
            },
            drawer_open,
            &identities,
            matches,
        ),
        // AC-41/AC-45: the read-only focus is the only lens that paints an archived
        // project's tasks. It is the project focus computed as if the project were live.
        BoardLens::ArchivedProject(path) => query_project_focus(
            tasks,
            &BTreeSet::new(),
            path,
            drawer_open,
            |_| true,
            &identities,
            matches,
        ),
    };
    if !words.is_empty() && !matches!(lens, BoardLens::Projects) {
        view.sections.retain(|section| !section.empty_hint);
    }
    view
}

/// A task survives the working-lens filter: not soft-deleted, not archived, and no
/// archived project owns its scope.
fn is_live(
    task: &Task,
    archived_projects: &BTreeSet<String>,
    identities: &PathIdentityCache,
) -> bool {
    if task.soft_deleted || task.archived {
        return false;
    }
    match &task.scope {
        TaskScope::Global => true,
        TaskScope::Project { path } => !identities.contains(archived_projects, path),
    }
}

/// Whether an archived project owns the task's scope (its own flag is irrelevant here).
fn task_owned_by_archived_project(
    task: &Task,
    archived_projects: &BTreeSet<String>,
    identities: &PathIdentityCache,
) -> bool {
    match &task.scope {
        TaskScope::Global => false,
        TaskScope::Project { path } => identities.contains(archived_projects, path),
    }
}

/// Task ids visible for selection, honoring inbox and archived group collapse.
pub fn visible_task_ids(
    view: &QueueView,
    archived_collapsed: bool,
    inbox_collapsed: bool,
) -> Vec<Uuid> {
    visible_row_ids(view, archived_collapsed, inbox_collapsed, &BTreeSet::new())
}

/// Selectable row ids: [`visible_task_ids`] plus every group sub-header. Each sub-header
/// is a stop of its own (so ←/→ can fold it and Enter can open it); a folded group
/// contributes only its sub-header.
pub fn visible_row_ids(
    view: &QueueView,
    archived_collapsed: bool,
    inbox_collapsed: bool,
    folded: &BTreeSet<Uuid>,
) -> Vec<Uuid> {
    let mut out = Vec::new();
    for section in &view.sections {
        match section.kind {
            SectionKind::Archived => {
                // The archived header is always selectable so ←/→ can fold it;
                // its rows paint only when the group is expanded.
                out.push(ARCHIVED_HEADER_ROW_ID);
                if !archived_collapsed {
                    out.extend(section.task_ids.iter().copied());
                }
            }
            SectionKind::Inbox => {
                out.push(INBOX_HEADER_ROW_ID);
                if inbox_collapsed {
                    continue;
                }
                if section.groups.is_empty() {
                    out.extend(section.task_ids.iter().copied());
                } else {
                    push_group_rows(&mut out, section, folded);
                }
            }
            _ if !section.groups.is_empty() => push_group_rows(&mut out, section, folded),
            _ => out.extend(section.task_ids.iter().copied()),
        }
    }
    out
}

/// A grouped section's selectable rows: each group's header, then its tasks unless folded.
fn push_group_rows(out: &mut Vec<Uuid>, section: &QueueSection, folded: &BTreeSet<Uuid>) {
    for group in &section.groups {
        out.push(group.header_id);
        if !folded.contains(&group.header_id) {
            out.extend(group.task_ids.iter().copied());
        }
    }
}

fn query_desk(
    tasks: &[Arc<Task>],
    archived_projects: &BTreeSet<String>,
    drawer_open: bool,
    admits: impl Fn(&Task) -> bool,
    identities: &PathIdentityCache,
    matches: impl Fn(&Task) -> bool,
) -> QueueView {
    let live: Vec<&Task> = tasks
        .iter()
        .map(Arc::as_ref)
        .filter(|task| {
            is_live(task, archived_projects, identities)
                && admits(task)
                && (matches(task) || (!drawer_open && task.status == HumanStatus::Done))
        })
        .collect();
    // The archived group paints only in an open drawer; a closed one skips the scan.
    let archived_pool: Vec<&Task> = if drawer_open {
        tasks
            .iter()
            .map(Arc::as_ref)
            .filter(|task| {
                task.archived
                    && !task_owned_by_archived_project(task, archived_projects, identities)
                    && admits(task)
                    && matches(task)
            })
            .collect()
    } else {
        Vec::new()
    };

    // NEEDS YOU is the global attention lane: blocked and review across every live
    // scope, desk included. Wide rows label each task's project and thread.
    // ON DECK · desk is the personal backlog: desk-scope ready and open tasks only.
    // Project backlogs live on their project boards, never here.
    let (mut need, mut motion, deck) =
        split_lanes(&live, tasks, |t| matches!(t.scope, TaskScope::Global));
    sort_by_status_change_desc(&mut need);
    sort_by_status_change_desc(&mut motion);

    let mut sections = Vec::new();
    push_needs_you(&mut sections, &need);
    if !motion.is_empty() {
        sections.push(section_from(SectionKind::InMotion, None, &motion));
    }
    push_deck(&mut sections, None, &deck, &need);

    append_done(&mut sections, &live, drawer_open);
    append_archived(&mut sections, &archived_pool, drawer_open);

    QueueView {
        sections,
        counts: status_counts(&live, tasks),
        projects: Vec::new(),
        group: GroupBy::None,
    }
}

/// Per-project tallies gathered while building the index.
#[derive(Debug, Clone)]
struct ProjectCounts {
    needs_you: usize,
    in_motion: usize,
    on_deck: usize,
    done: usize,
    threads: Vec<String>,
}

/// The projects index: one selectable row per live project with open-work counts.
/// This is navigation, not a task list: no expanded task sections.
fn query_projects_index(
    tasks: &[Arc<Task>],
    archived_projects: &BTreeSet<String>,
    current_repo: Option<&Path>,
    identities: &PathIdentityCache,
    placement: &Placement,
    viewed: &EnvFilter,
) -> QueueView {
    let live: Vec<&Task> = tasks
        .iter()
        .map(Arc::as_ref)
        .filter(|task| {
            is_live(task, archived_projects, identities) && viewed.shows(task, placement)
        })
        .collect();

    // One pass buckets every project task under the first-seen spelling of its directory.
    // Aliases of one directory are one row; a spelling met before skips the identity check.
    let mut paths: Vec<String> = Vec::new();
    let mut owned: Vec<Vec<&Task>> = Vec::new();
    let mut bucket_of: HashMap<&str, usize> = HashMap::new();
    for task in &live {
        if let TaskScope::Project { path } = &task.scope {
            let bucket = *bucket_of.entry(path.as_str()).or_insert_with(|| {
                paths
                    .iter()
                    .position(|known| identities.equivalent(known, path))
                    .unwrap_or_else(|| {
                        paths.push(path.clone());
                        owned.push(Vec::new());
                        paths.len() - 1
                    })
            });
            owned[bucket].push(task);
        }
    }
    // The invocation directory's project is listed even when it has no tasks yet, so
    // opening tsk inside an empty repo still offers its board.
    let repo_string = current_repo.map(|repo| repo.to_string_lossy().into_owned());
    if let Some(repo_string) = &repo_string {
        if !identities.contains(archived_projects, repo_string)
            && viewed.shows_project(repo_string, placement)
            && !paths
                .iter()
                .any(|path| identities.equivalent(path, repo_string))
        {
            paths.push(repo_string.clone());
            owned.push(Vec::new());
        }
    }

    // A project on another machine is listed as soon as it is added, before its first task.
    for key in placement.projects() {
        if !identities.contains(archived_projects, key)
            && viewed.shows_project(key, placement)
            && !paths.iter().any(|path| identities.equivalent(path, key))
        {
            paths.push(key.to_string());
            owned.push(Vec::new());
        }
    }

    let counts: Vec<ProjectCounts> = owned
        .iter_mut()
        .map(|owned_tasks| {
            sort_by_status_change_desc(owned_tasks);
            // Insertion order is status-change recency; the set only guards uniqueness.
            let mut seen: BTreeSet<&str> = BTreeSet::new();
            let threads: Vec<String> = owned_tasks
                .iter()
                .filter(|task| task.status != HumanStatus::Done)
                .filter_map(|task| task.thread.as_deref())
                .filter(|thread| seen.insert(thread))
                .map(str::to_string)
                .collect();
            let mut counts = ProjectCounts {
                needs_you: 0,
                in_motion: 0,
                on_deck: 0,
                done: 0,
                threads,
            };
            for task in owned_tasks.iter() {
                counts.needs_you += usize::from(is_needs_you(task, tasks));
                counts.in_motion += usize::from(is_in_motion(task, tasks));
                counts.on_deck += usize::from(is_on_deck_status(task.status));
                counts.done += usize::from(task.status == HumanStatus::Done);
            }
            counts
        })
        .collect();
    let current: Vec<bool> = paths
        .iter()
        .map(|path| {
            repo_string
                .as_deref()
                .is_some_and(|repo| identities.equivalent(path, repo))
        })
        .collect();

    // Current directory first, then alphabetical.
    let mut order: Vec<usize> = (0..paths.len()).collect();
    order.sort_by(|&a, &b| {
        current[b]
            .cmp(&current[a])
            .then_with(|| paths[a].cmp(&paths[b]))
    });

    let mut counts: Vec<Option<ProjectCounts>> = counts.into_iter().map(Some).collect();
    let projects = order
        .iter()
        .map(|&index| {
            let ProjectCounts {
                needs_you,
                in_motion,
                on_deck,
                done,
                threads,
            } = counts[index]
                .take()
                .expect("each project row is taken once");
            ProjectRow {
                path: paths[index].clone(),
                needs_you,
                in_motion,
                on_deck,
                done,
                threads,
                current: current[index],
            }
        })
        .collect();

    QueueView {
        sections: Vec::new(),
        counts: status_counts(&live, tasks),
        projects,
        group: GroupBy::None,
    }
}

/// Flat cross-project board for one thread name or one assignee: matching tasks of every
/// live scope grouped by status only, with project attribution painted beside each row.
/// Desk tasks keep their desk ownership; nothing moves between projects.
fn query_cross_view(
    tasks: &[Arc<Task>],
    archived_projects: &BTreeSet<String>,
    matches_view: impl Fn(&Task) -> bool,
    drawer_open: bool,
    identities: &PathIdentityCache,
    matches: impl Fn(&Task) -> bool,
) -> QueueView {
    let live: Vec<&Task> = tasks
        .iter()
        .map(Arc::as_ref)
        .filter(|task| {
            is_live(task, archived_projects, identities)
                && matches_view(task)
                && (matches(task) || (!drawer_open && task.status == HumanStatus::Done))
        })
        .collect();
    // The archived group paints only in an open drawer; a closed one skips the scan.
    let archived_pool: Vec<&Task> = if drawer_open {
        tasks
            .iter()
            .map(Arc::as_ref)
            .filter(|task| {
                task.archived
                    && !task_owned_by_archived_project(task, archived_projects, identities)
                    && matches_view(task)
                    && matches(task)
            })
            .collect()
    } else {
        Vec::new()
    };

    let (mut need, mut motion, deck) = split_lanes(&live, tasks, |_| true);
    sort_by_status_change_desc(&mut need);
    sort_by_status_change_desc(&mut motion);

    let mut sections = Vec::new();
    push_needs_you(&mut sections, &need);
    if !motion.is_empty() {
        sections.push(section_from(SectionKind::InMotion, None, &motion));
    }
    push_deck(&mut sections, None, &deck, &need);

    append_done(&mut sections, &live, drawer_open);
    append_archived(&mut sections, &archived_pool, drawer_open);

    QueueView {
        sections,
        counts: status_counts(&live, tasks),
        projects: Vec::new(),
        group: GroupBy::None,
    }
}

fn query_project_focus(
    tasks: &[Arc<Task>],
    archived_projects: &BTreeSet<String>,
    path: &Path,
    drawer_open: bool,
    admits: impl Fn(&Task) -> bool,
    identities: &PathIdentityCache,
    matches: impl Fn(&Task) -> bool,
) -> QueueView {
    let live: Vec<&Task> = tasks
        .iter()
        .map(Arc::as_ref)
        .filter(|task| {
            is_live(task, archived_projects, identities)
                && task_matches_scope(task, path, identities)
                && (matches(task) || (!drawer_open && task.status == HumanStatus::Done))
        })
        .collect();
    let path_string = path.to_string_lossy();

    // One pass over the scope's live tasks: the label is the first stored spelling of the
    // directory; the thread filter then narrows lanes, the done drawer and the counts.
    // NEEDS YOU and ON DECK are split here unsorted: NEEDS YOU is re-sorted to
    // status-change recency below and `push_deck` orders its own ready and inbox halves.
    let mut label: Option<String> = None;
    let mut admitted: Vec<&Task> = Vec::new();
    let mut motion: Vec<&Task> = Vec::new();
    let mut need: Vec<&Task> = Vec::new();
    let mut ready: Vec<&Task> = Vec::new();
    for &task in &live {
        if label.is_none() {
            if let TaskScope::Project { path: stored } = &task.scope {
                if identities.equivalent(stored, &path_string) {
                    label = Some(stored.clone());
                }
            }
        }
        if !admits(task) {
            continue;
        }
        admitted.push(task);
        if is_in_motion(task, tasks) {
            motion.push(task);
        } else if task.status != HumanStatus::Done {
            if is_needs_you(task, tasks) {
                need.push(task);
            } else {
                ready.push(task);
            }
        }
    }
    sort_by_status_change_desc(&mut motion);
    sort_by_status_change_desc(&mut need);
    let label = label.unwrap_or_else(|| path_string.into_owned());

    let mut sections = Vec::new();
    push_needs_you(&mut sections, &need);
    if !motion.is_empty() {
        sections.push(section_from(SectionKind::InMotion, None, &motion));
    }
    push_deck(&mut sections, Some(label.clone()), &ready, &need);

    append_done(&mut sections, &admitted, drawer_open);
    // The archived group paints only in an open drawer; a closed one skips the scan.
    let in_scope: Vec<&Task> = if drawer_open {
        tasks
            .iter()
            .map(Arc::as_ref)
            .filter(|task| task.archived && task_matches_scope(task, path, identities))
            .filter(|task| !task_owned_by_archived_project(task, archived_projects, identities))
            .filter(|task| admits(task) && matches(task))
            .collect()
    } else {
        Vec::new()
    };
    append_archived(&mut sections, &in_scope, drawer_open);

    // An empty board (or a filter that hides everything) keeps one hinted section, so
    // the project board always answers with an add affordance instead of a bare pane.
    if !sections.iter().any(|section| {
        !matches!(
            section.kind,
            SectionKind::Done | SectionKind::Archived | SectionKind::Inbox
        )
    }) {
        sections.push(QueueSection {
            kind: SectionKind::OnDeck,
            project_label: Some(label),
            task_ids: Vec::new(),
            count: 0,
            empty_hint: true,
            groups: Vec::new(),
        });
    }

    // Status counts come from the filtered set, so the chrome never advertises work
    // the active thread filter is hiding.
    QueueView {
        sections,
        counts: status_counts(&admitted, tasks),
        projects: Vec::new(),
        group: GroupBy::None,
    }
}

fn append_done(sections: &mut Vec<QueueSection>, live: &[&Task], drawer_open: bool) {
    if !drawer_open {
        return;
    }
    let mut done: Vec<&Task> = live
        .iter()
        .copied()
        .filter(|t| t.status == HumanStatus::Done)
        .collect();
    sort_by_status_change_desc(&mut done);
    if !done.is_empty() {
        sections.push(section_from(SectionKind::Done, None, &done));
    }
}

/// The done drawer's archived group: individually archived tasks the drawer's scope
/// would otherwise show (not soft-deleted, not owned by an archived project), newest
/// status change first. Paints only while the drawer is open, and only when non-empty.
fn append_archived(sections: &mut Vec<QueueSection>, in_scope: &[&Task], drawer_open: bool) {
    if !drawer_open {
        return;
    }
    let mut archived: Vec<&Task> = in_scope
        .iter()
        .copied()
        .filter(|task| task.archived && !task.soft_deleted)
        .collect();
    sort_by_status_change_desc(&mut archived);
    if !archived.is_empty() {
        sections.push(section_from(SectionKind::Archived, None, &archived));
    }
}

fn status_counts(live: &[&Task], tasks: &[Arc<Task>]) -> StatusCounts {
    let mut counts = StatusCounts {
        in_motion: 0,
        done: 0,
        need: 0,
    };
    for task in live {
        // IN MOTION and NEEDS YOU exclude each other: one lookup decides both.
        if is_in_motion(task, tasks) {
            counts.in_motion += 1;
        } else if is_needs_you(task, tasks) {
            counts.need += 1;
        }
        counts.done += usize::from(task.status == HumanStatus::Done);
    }
    counts
}

/// What a blocked task waits on, as the board reads it. A block on another task that is done
/// (or gone) is waiting on you again: the owner decides whether to unblock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockWait {
    /// Blocked on you, or blocked with no recorded block.
    You,
    /// Blocked on a task that is not done yet, or on something else.
    Elsewhere,
    /// Blocked on a task that is now done.
    BlockerDone(u64),
    /// Blocked on a task that is no longer on the board.
    BlockerGone(u64),
}

/// Read a task's block or review round against the whole store. `None` unless the task is
/// blocked or in review.
pub fn block_wait<T: std::borrow::Borrow<Task>>(task: &Task, tasks: &[T]) -> Option<BlockWait> {
    if !matches!(task.status, HumanStatus::Blocked | HumanStatus::Review) {
        return None;
    }
    Some(match task.block.as_ref().map(|block| &block.on) {
        None | Some(BlockOn::You) => BlockWait::You,
        Some(BlockOn::Agent(_) | BlockOn::Other(_)) => BlockWait::Elsewhere,
        Some(BlockOn::Task(number)) => match tasks
            .iter()
            .map(std::borrow::Borrow::borrow)
            .find(|other: &&Task| other.number == Some(*number) && !other.is_notice())
        {
            Some(other) if other.soft_deleted => BlockWait::BlockerGone(*number),
            Some(other) if other.status == HumanStatus::Done => BlockWait::BlockerDone(*number),
            Some(_) => BlockWait::Elsewhere,
            None => BlockWait::BlockerGone(*number),
        },
    })
}

/// NEEDS YOU: blocked or in review, unless the record waits elsewhere.
pub fn is_needs_you<T: std::borrow::Borrow<Task>>(task: &Task, tasks: &[T]) -> bool {
    match task.status {
        HumanStatus::Review | HumanStatus::Blocked => {
            block_wait(task, tasks) != Some(BlockWait::Elsewhere)
        }
        _ => false,
    }
}

/// IN MOTION: started, and blocked or in review on another task, an agent or something else.
pub fn is_in_motion<T: std::borrow::Borrow<Task>>(task: &Task, tasks: &[T]) -> bool {
    task.status == HumanStatus::Started || block_wait(task, tasks) == Some(BlockWait::Elsewhere)
}

fn is_on_deck_status(status: HumanStatus) -> bool {
    matches!(status, HumanStatus::Ready | HumanStatus::Open)
}

/// NEEDS YOU, IN MOTION and ON DECK in one pass over `live`, each in `live` order. The
/// first two exclude each other; `deck_admits` narrows ON DECK only.
fn split_lanes<'a>(
    live: &[&'a Task],
    all: &[Arc<Task>],
    deck_admits: impl Fn(&Task) -> bool,
) -> (Vec<&'a Task>, Vec<&'a Task>, Vec<&'a Task>) {
    let mut need = Vec::new();
    let mut motion = Vec::new();
    let mut deck = Vec::new();
    for &task in live {
        if is_needs_you(task, all) {
            need.push(task);
        } else if is_in_motion(task, all) {
            motion.push(task);
        }
        if is_on_deck_status(task.status) && deck_admits(task) {
            deck.push(task);
        }
    }
    (need, motion, deck)
}

fn push_needs_you(sections: &mut Vec<QueueSection>, need: &[&Task]) {
    if !need.is_empty() {
        sections.push(section_from(SectionKind::NeedsYou, None, need));
    }
}

/// Keep an empty desk/ON DECK header only when NEEDS YOU is also empty.
/// Ready rows sit on ON DECK; open rows follow under a collapsible inbox heading.
fn push_deck(
    sections: &mut Vec<QueueSection>,
    project_label: Option<String>,
    deck: &[&Task],
    need: &[&Task],
) {
    let mut ready: Vec<&Task> = deck
        .iter()
        .copied()
        .filter(|task| task.status == HumanStatus::Ready)
        .collect();
    let mut inbox: Vec<&Task> = deck
        .iter()
        .copied()
        .filter(|task| task.status == HumanStatus::Open)
        .collect();
    sort_ready_by_pick_asc(&mut ready);
    sort_by_created_asc(&mut inbox);
    if ready.is_empty() && inbox.is_empty() && !need.is_empty() {
        return;
    }
    let count = ready.len() + inbox.len();
    sections.push(QueueSection {
        kind: SectionKind::OnDeck,
        project_label,
        task_ids: ready.iter().map(|task| task.id).collect(),
        count,
        empty_hint: count == 0,
        groups: Vec::new(),
    });
    if !inbox.is_empty() {
        sections.push(section_from(SectionKind::Inbox, None, &inbox));
    }
}

/// Whether a task belongs to the project at `path`, tolerating the same directory
/// reached through different path spellings (symlinks, `/tmp` vs `/private/tmp`).
fn task_matches_scope(task: &Task, path: &Path, identities: &PathIdentityCache) -> bool {
    match &task.scope {
        TaskScope::Project { path: stored } => {
            identities.equivalent(stored, &path.to_string_lossy())
        }
        TaskScope::Global => false,
    }
}

/// Section ordering rule. NEEDS YOU, IN MOTION, DONE and ARCHIVED put the most
/// recent status change first (`status_changed_at`: the last `StatusSet`,
/// `Completed` or `Reopened` event, falling back to `created_at`). Ready rows on
/// ON DECK are oldest pick first (`status_changed_at` ascending). Inbox (`open`)
/// stays FIFO by `created_at`. Plain edits, step changes, archive and restore
/// never reorder a section. Ties break by `created_at` then `id` so the order is
/// total and stable across reloads.
fn sort_by_status_change_desc(tasks: &mut [&Task]) {
    tasks.sort_by(|a, b| cmp_status_change_desc(a, b));
}

fn cmp_status_change_desc(a: &Task, b: &Task) -> Ordering {
    b.status_changed_at()
        .cmp(&a.status_changed_at())
        .then_with(|| a.created_at.cmp(&b.created_at))
        .then_with(|| a.id.cmp(&b.id))
}

/// Backlogs are FIFO: oldest capture first, ties by id. Notice rows (the starter tour,
/// release notes) lead regardless: they are seeded once and would otherwise sink under an
/// existing user's backlog, unseen.
fn sort_by_created_asc(tasks: &mut [&Task]) {
    tasks.sort_by(|a, b| cmp_created_asc(a, b));
}

fn cmp_created_asc(a: &Task, b: &Task) -> Ordering {
    b.is_notice()
        .cmp(&a.is_notice())
        .then_with(|| a.created_at.cmp(&b.created_at))
        .then_with(|| a.id.cmp(&b.id))
}

/// Ready picks: oldest `status_changed_at` first. Notices still lead.
fn sort_ready_by_pick_asc(tasks: &mut [&Task]) {
    tasks.sort_by(|a, b| cmp_ready_pick_asc(a, b));
}

fn cmp_ready_pick_asc(a: &Task, b: &Task) -> Ordering {
    b.is_notice()
        .cmp(&a.is_notice())
        .then_with(|| a.status_changed_at().cmp(&b.status_changed_at()))
        .then_with(|| a.created_at.cmp(&b.created_at))
        .then_with(|| a.id.cmp(&b.id))
}

/// The board's order between two tasks of the same status, for surfaces outside the
/// board (`tsk list`) that group by status: ready by oldest pick, open by oldest
/// capture, every other status by most recent status change.
pub fn cmp_within_status(a: &Task, b: &Task) -> Ordering {
    match a.status {
        HumanStatus::Ready => cmp_ready_pick_asc(a, b),
        HumanStatus::Open => cmp_created_asc(a, b),
        _ => cmp_status_change_desc(a, b),
    }
}

fn section_from(kind: SectionKind, project_label: Option<String>, tasks: &[&Task]) -> QueueSection {
    let task_ids: Vec<Uuid> = tasks.iter().map(|t| t.id).collect();
    let count = task_ids.len();
    QueueSection {
        kind,
        project_label,
        task_ids,
        count,
        empty_hint: false,
        groups: Vec::new(),
    }
}

/// Group and sort the live status sections in place. NEEDS YOU, IN MOTION, ON DECK and
/// the inbox group (inbox sub-groups nest under its own fold); the done drawer and
/// archived group keep their own order. Project grouping is a no-op on the desk's ON DECK
/// and inbox, which only ever hold desk tasks. Groups paint hottest first: the group whose
/// newest row changed status most recently leads, ties by label. Sorting is stable over
/// each section's own order, so ties keep recent order; notice rows keep leading.
pub fn arrange_view(
    view: &mut QueueView,
    tasks: &[Arc<Task>],
    lens: BoardLens<'_>,
    group: GroupBy,
    sort: SortBy,
    names: &ProjectNames<'_>,
) {
    view.group = group;
    if group == GroupBy::None && sort == SortBy::Recent {
        return;
    }
    let identities = PathIdentityCache::default();
    let by_id: HashMap<Uuid, &Task> = tasks.iter().map(|task| (task.id, &**task)).collect();
    for section in &mut view.sections {
        let groupable = matches!(
            section.kind,
            SectionKind::NeedsYou
                | SectionKind::InMotion
                | SectionKind::OnDeck
                | SectionKind::Inbox
        );
        if !groupable || section.task_ids.is_empty() {
            continue;
        }
        let mut rows: Vec<&Task> = section
            .task_ids
            .iter()
            .filter_map(|id| by_id.get(id).copied())
            .collect();
        sort_rows(&mut rows, sort, names);
        // The desk's ON DECK and inbox hold desk tasks only: one project, nothing to group.
        let desk_deck = matches!(section.kind, SectionKind::OnDeck | SectionKind::Inbox)
            && matches!(lens, BoardLens::Desk);
        let group = if desk_deck && group == GroupBy::Project {
            GroupBy::None
        } else {
            group
        };
        if group == GroupBy::None {
            section.task_ids = rows.iter().map(|task| task.id).collect();
            continue;
        }
        let buckets = bucket_rows(rows, group, &identities, names);
        section.groups = buckets
            .into_iter()
            .map(|(key, label, rows)| QueueGroup {
                label,
                header_id: group_header_id(section.kind, &key),
                target: rows
                    .first()
                    .map(|task| GroupTarget::of(task, group))
                    .unwrap_or(GroupTarget::None),
                task_ids: rows.iter().map(|task| task.id).collect(),
            })
            .collect();
        section.task_ids = section
            .groups
            .iter()
            .flat_map(|group| group.task_ids.iter().copied())
            .collect();
    }
}

/// Split already-sorted rows into one-level groups, hottest first: the group whose newest
/// row changed status most recently leads, ties by label. Rows keep their order inside a
/// group. Returns `(key, label, rows)`; the board and `tsk list --group` share it.
fn bucket_rows<'a>(
    rows: Vec<&'a Task>,
    group: GroupBy,
    identities: &PathIdentityCache,
    names: &ProjectNames<'_>,
) -> Vec<(String, String, Vec<&'a Task>)> {
    let mut buckets: Vec<(String, String, Vec<&Task>)> = Vec::new();
    for task in rows {
        let (key, label) = group_key(task, group, names);
        // One project, one group: path spellings of the same repository (a trailing
        // slash, `/tmp` vs `/private/tmp`, a symlink) share a bucket, keyed by the
        // smallest spelling so the fold id survives re-sorting.
        let same = |other: &str| match (key.strip_prefix("p:"), other.strip_prefix("p:")) {
            (Some(a), Some(b)) => identities.equivalent(a, b),
            _ => other == key,
        };
        match buckets.iter_mut().find(|bucket| same(&bucket.0)) {
            Some(bucket) => {
                if key < bucket.0 {
                    bucket.0 = key;
                    bucket.1 = label;
                }
                bucket.2.push(task);
            }
            None => buckets.push((key, label, vec![task])),
        }
    }
    let hottest = |rows: &[&Task]| rows.iter().map(|task| task.status_changed_at()).max();
    buckets.sort_by(|a, b| {
        hottest(&b.2)
            .cmp(&hottest(&a.2))
            .then_with(|| a.1.cmp(&b.1))
    });
    buckets
}

/// Sort and group one status's rows the way the board arranges a section, for surfaces
/// outside the board (`tsk list --group/--sort`). Rows arrive in [`cmp_within_status`]
/// order; ungrouped output is one unlabeled group.
pub fn arrange_rows<'a>(
    mut rows: Vec<&'a Task>,
    group: GroupBy,
    sort: SortBy,
    names: &ProjectNames<'_>,
) -> Vec<(Option<String>, Vec<&'a Task>)> {
    sort_rows(&mut rows, sort, names);
    if group == GroupBy::None {
        return vec![(None, rows)];
    }
    bucket_rows(rows, group, &PathIdentityCache::default(), names)
        .into_iter()
        .map(|(_, label, rows)| (Some(label), rows))
        .collect()
}

/// A task's group identity and painted label for one grouping dimension.
fn group_key(task: &Task, group: GroupBy, names: &ProjectNames<'_>) -> (String, String) {
    match (group, &task.scope, task.thread.as_deref()) {
        (GroupBy::Project, TaskScope::Project { path }, _) => (
            format!(
                "p:{}",
                path.trim_end_matches(
                    |character| character == '/' || (cfg!(windows) && character == '\\')
                )
            ),
            names.name(path).to_string(),
        ),
        (GroupBy::Project, TaskScope::Global, _) => ("desk".to_string(), "desk".to_string()),
        (GroupBy::Thread, _, Some(thread)) => {
            let thread = thread.to_ascii_lowercase();
            (format!("t:{thread}"), format!("#{thread}"))
        }
        (GroupBy::Assignee, _, _) => match task.assignee.as_deref() {
            Some(name) => {
                let name = name.to_ascii_lowercase();
                let label = assignee_handle(&name);
                (format!("a:{name}"), label)
            }
            None => ("unassigned".to_string(), "unassigned".to_string()),
        },
        (GroupBy::Thread, _, None) | (GroupBy::None, _, _) => {
            ("none".to_string(), "no thread".to_string())
        }
    }
}

/// Stable in-place sort by the chosen key. Desk tasks sort after projects, unthreaded
/// tasks after threads, and unassigned tasks after assigned ones, with yours first; notice
/// rows lead regardless.
fn sort_rows(rows: &mut [&Task], sort: SortBy, names: &ProjectNames<'_>) {
    if sort == SortBy::Recent {
        return;
    }
    rows.sort_by(|a, b| {
        b.is_notice()
            .cmp(&a.is_notice())
            .then_with(|| sort_key(a, sort, names).cmp(&sort_key(b, sort, names)))
    });
}

/// What `sort` compares of a task. Those without it come last.
fn sort_key(task: &Task, sort: SortBy, names: &ProjectNames<'_>) -> (bool, String) {
    match sort {
        SortBy::Recent => (false, String::new()),
        SortBy::Project => match &task.scope {
            TaskScope::Project { path } => (false, names.name(path).to_lowercase()),
            TaskScope::Global => (true, String::new()),
        },
        SortBy::Thread => match task.thread.as_deref() {
            Some(thread) => (false, thread.to_lowercase()),
            None => (true, String::new()),
        },
        SortBy::Title => (false, task.title.to_lowercase()),
        SortBy::Assignee => match task.assignee.as_deref() {
            // Yours sort first: the empty key precedes every name.
            Some(crate::domain::OWNER) => (false, String::new()),
            Some(assignee) => (false, assignee.to_lowercase()),
            None => (true, String::new()),
        },
        SortBy::Due => match task.due.as_deref() {
            Some(due) => (false, due.to_string()),
            None => (true, String::new()),
        },
    }
}

/// Basename of a project path, for labels and search.
pub fn short_project_name(path: &str) -> &str {
    crate::scope::project_basename(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    use crate::domain::{HumanStatus, ProvenanceOrigin, Step, TaskEvent, TaskEventKind, TaskScope};

    fn task(
        id: u128,
        status: HumanStatus,
        scope: TaskScope,
        soft_deleted: bool,
        updated_secs: u64,
    ) -> Task {
        task_with_thread(id, status, scope, soft_deleted, updated_secs, None)
    }

    fn task_with_thread(
        id: u128,
        status: HumanStatus,
        scope: TaskScope,
        soft_deleted: bool,
        updated_secs: u64,
        thread: Option<&str>,
    ) -> Task {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(updated_secs);
        Task {
            id: Uuid::from_u128(id),
            number: None,
            handle: None,
            notice: None,
            revision: Uuid::from_u128(id),
            merge_base_revision: None,
            title: format!("task-{id}"),
            notes: None,
            thread: thread.map(str::to_string),
            assignee: None,
            assignee_kind: Default::default(),
            base: None,
            env: None,
            checkout: None,
            due: None,
            dispatch: None,
            after: Vec::new(),
            after_ids: Vec::new(),
            status,
            block: None,
            past_blocks: Vec::new(),
            scope,
            provenance: ProvenanceOrigin::Manual,
            history: vec![TaskEvent::new(TaskEventKind::Created, at)],
            steps: Vec::new(),
            artifacts: Vec::new(),
            soft_deleted,
            execution_generation: 0,
            paused_after: None,
            approval: None,
            archived: false,
            created_at: at,
            updated_at: at,
        }
    }

    fn project(path: &str) -> TaskScope {
        TaskScope::Project {
            path: path.to_string(),
        }
    }

    /// Appends a status-change event at `at_secs`, the only history kind that may
    /// reorder a section.
    fn with_status_event(task: Task, kind: TaskEventKind, at_secs: u64) -> Task {
        let mut task = task;
        task.history.push(TaskEvent::new(
            kind,
            SystemTime::UNIX_EPOCH + Duration::from_secs(at_secs),
        ));
        task
    }

    /// Simulates `record_mutation` for a non-status mutation (edit, step tick):
    /// `updated_at` moves and a non-status event lands, but the task's
    /// status-change time does not.
    fn mutated(task: Task, kind: TaskEventKind, at_secs: u64) -> Task {
        let mut task = task;
        task.updated_at = SystemTime::UNIX_EPOCH + Duration::from_secs(at_secs);
        task.history.push(TaskEvent::new(kind, task.updated_at));
        task
    }

    fn ids(section: &QueueSection) -> Vec<Uuid> {
        section.task_ids.clone()
    }

    #[cfg(windows)]
    #[test]
    fn project_name_accepts_windows_separators() {
        assert_eq!(short_project_name(r"C:\work\tsk"), "tsk");
        assert_eq!(short_project_name(r"C:\work\tsk\"), "tsk");
        assert_eq!(short_project_name("/work/tsk/"), "tsk");
    }

    #[cfg(unix)]
    #[test]
    fn project_name_keeps_a_literal_unix_backslash() {
        assert_eq!(short_project_name(r"/work/tsk\name"), r"tsk\name");
    }

    #[test]
    fn task_search_requires_every_word_across_content_fields_and_number() {
        let mut candidate = task_with_thread(
            52,
            HumanStatus::Started,
            project("/repos/app"),
            false,
            10,
            Some("auth"),
        );
        candidate.title = "Ship Login flow".into();
        candidate.notes = Some("Handle OAuth callback".into());
        candidate.steps = vec![Step {
            id: Uuid::from_u128(99),
            text: "Rotate TOKEN".into(),
            done: false,
        }];
        candidate.number = Some(52);

        let words = search_words("LOGIN callback token AUTH t52");
        assert!(task_matches(&candidate, &words));
        assert!(!task_matches(&candidate, &search_words("login billing")));
    }

    #[test]
    fn task_search_combines_with_project_and_thread_lenses() {
        let mut project_auth = task_with_thread(
            1,
            HumanStatus::Started,
            project("/repos/app"),
            false,
            30,
            Some("auth"),
        );
        project_auth.title = "login callback".into();
        let mut project_api = task_with_thread(
            2,
            HumanStatus::Started,
            project("/repos/app"),
            false,
            20,
            Some("api"),
        );
        project_api.title = "login endpoint".into();
        let mut other_auth = task_with_thread(
            3,
            HumanStatus::Started,
            project("/repos/other"),
            false,
            10,
            Some("auth"),
        );
        other_auth.title = "login session".into();
        let tasks = vec![project_auth, project_api, other_auth];

        let project_view = query_board_search(
            &shared_tasks(&tasks),
            &BTreeSet::new(),
            None,
            BoardLens::Project(Path::new("/repos/app")),
            false,
            &BoardFilter::thread(ThreadFilter::Named("auth".into())),
            &DeskFilter::default(),
            "login",
        );
        assert_eq!(project_view.sections[0].task_ids, vec![Uuid::from_u128(1)]);

        let thread_view = query_board_search(
            &shared_tasks(&tasks),
            &BTreeSet::new(),
            None,
            BoardLens::ThreadView("auth"),
            false,
            &BoardFilter::default(),
            &DeskFilter::default(),
            "login",
        );
        assert_eq!(
            thread_view.sections[0].task_ids,
            vec![Uuid::from_u128(1), Uuid::from_u128(3)]
        );
    }

    #[test]
    fn task_search_narrows_the_open_drawers_archived_group_in_every_lens() {
        let archived = |id: u128, scope: TaskScope, title: &str| {
            let mut task = task_with_thread(id, HumanStatus::Done, scope, false, 10, Some("auth"));
            task.title = title.into();
            task.archived = true;
            task
        };
        let tasks = shared_tasks(&[
            archived(1, TaskScope::Global, "login shelved"),
            archived(2, TaskScope::Global, "unrelated shelved"),
            archived(3, project("/repos/app"), "login parked"),
            archived(4, project("/repos/app"), "unrelated parked"),
        ]);
        let search = |lens: BoardLens<'_>| {
            let view = query_board_search(
                &tasks,
                &BTreeSet::new(),
                None,
                lens,
                true,
                &BoardFilter::default(),
                &DeskFilter::default(),
                "login",
            );
            section_ids(&view, SectionKind::Archived)
        };

        assert_eq!(
            search(BoardLens::Desk),
            vec![Uuid::from_u128(1), Uuid::from_u128(3)]
        );
        assert_eq!(
            search(BoardLens::Project(Path::new("/repos/app"))),
            vec![Uuid::from_u128(3)]
        );
        assert_eq!(
            search(BoardLens::ThreadView("auth")),
            vec![Uuid::from_u128(1), Uuid::from_u128(3)]
        );

        // The project's thread filter narrows its archived group too.
        let mut other_thread = archived(5, project("/repos/app"), "login elsewhere");
        other_thread.thread = Some("api".into());
        let tasks = shared_tasks(&[
            archived(3, project("/repos/app"), "login parked"),
            other_thread,
        ]);
        let filtered = query_board_search(
            &tasks,
            &BTreeSet::new(),
            None,
            BoardLens::Project(Path::new("/repos/app")),
            true,
            &BoardFilter::thread(ThreadFilter::Named("auth".into())),
            &DeskFilter::default(),
            "",
        );
        assert_eq!(
            section_ids(&filtered, SectionKind::Archived),
            vec![Uuid::from_u128(3)]
        );
    }

    #[test]
    fn task_search_prunes_empty_sections_and_recounts_hidden_done_work() {
        let mut tasks = vec![
            task(1, HumanStatus::Started, TaskScope::Global, false, 40),
            task(2, HumanStatus::Started, TaskScope::Global, false, 30),
            task(3, HumanStatus::Done, TaskScope::Global, false, 20),
            task(4, HumanStatus::Done, TaskScope::Global, false, 10),
        ];
        tasks[0].title = "login motion".into();
        tasks[1].title = "unrelated motion".into();
        tasks[2].title = "login completed".into();
        tasks[3].title = "unrelated completed".into();

        let closed = query_board_search(
            &shared_tasks(&tasks),
            &BTreeSet::new(),
            None,
            BoardLens::Desk,
            false,
            &BoardFilter::default(),
            &DeskFilter::default(),
            "login",
        );
        assert_eq!(
            section_ids(&closed, SectionKind::InMotion),
            vec![Uuid::from_u128(1)]
        );
        assert_eq!(closed.counts.in_motion, 1);
        assert_eq!(closed.counts.done, 2, "closed drawer is not searched");
        assert!(
            closed.sections.iter().all(|section| !section.empty_hint),
            "content search hides empty section hints"
        );

        let open = query_board_search(
            &shared_tasks(&tasks),
            &BTreeSet::new(),
            None,
            BoardLens::Desk,
            true,
            &BoardFilter::default(),
            &DeskFilter::default(),
            "login",
        );
        assert_eq!(
            section_ids(&open, SectionKind::Done),
            vec![Uuid::from_u128(3)]
        );
    }

    fn section_ids(view: &QueueView, kind: SectionKind) -> Vec<Uuid> {
        view.sections
            .iter()
            .filter(|s| s.kind == kind)
            .flat_map(|s| s.task_ids.iter().copied())
            .collect()
    }

    fn all_listed_ids(view: &QueueView) -> Vec<Uuid> {
        view.sections
            .iter()
            .flat_map(|s| s.task_ids.iter().copied())
            .collect()
    }

    #[test]
    fn archived_group_follows_the_drawer_scope() {
        let mut gone = BTreeSet::new();
        gone.insert("/repos/gone".to_string());
        let mut tasks = vec![
            task(1, HumanStatus::Done, project("/repos/a"), false, 10),
            task(2, HumanStatus::Done, TaskScope::Global, false, 20),
            task(3, HumanStatus::Done, project("/repos/gone"), false, 30),
        ];
        for task in &mut tasks {
            task.archived = true;
        }

        // Desk drawer: every scope's archived tasks, newest status change first. A task whose
        // project is archived stays hidden (task 3).
        let home = query_board(
            &shared_tasks(&tasks),
            &gone,
            None,
            BoardLens::Desk,
            true,
            &BoardFilter::default(),
        );
        let group = home
            .sections
            .iter()
            .find(|s| s.kind == SectionKind::Archived)
            .expect("archived group at desk");
        assert_eq!(
            ids(group),
            vec![Uuid::from_u128(2), Uuid::from_u128(1)],
            "newest status change first, archived project's task excluded"
        );
        assert_eq!(group.count, 2);

        // Project focus: only that project's archived tasks.
        let focus = query_board(
            &shared_tasks(&tasks),
            &gone,
            None,
            BoardLens::Project(Path::new("/repos/a")),
            true,
            &BoardFilter::default(),
        );
        let group = focus
            .sections
            .iter()
            .find(|s| s.kind == SectionKind::Archived)
            .expect("archived group in project focus");
        assert_eq!(ids(group), vec![Uuid::from_u128(1)]);
    }

    #[test]
    fn an_archived_only_thread_paints_no_filter_match_anywhere() {
        let mut tasks = vec![task_with_thread(
            1,
            HumanStatus::Ready,
            project("/repos/a"),
            false,
            30,
            Some("release"),
        )];
        tasks[0].archived = true;

        // Project board: the thread's only open task is archived, so the filter
        // offers no match and the deck shows the empty hint instead.
        let deck = query_board(
            &shared_tasks(&tasks),
            &BTreeSet::new(),
            None,
            BoardLens::Project(Path::new("/repos/a")),
            false,
            &BoardFilter::thread(ThreadFilter::Named("release".to_string())),
        );
        let on_deck = deck
            .sections
            .iter()
            .find(|s| s.kind == SectionKind::OnDeck)
            .expect("project board on deck");
        assert!(
            on_deck.empty_hint,
            "an archived-only thread paints the hint"
        );

        // Thread view: no sections for the thread at all beyond the hint.
        let view = query_board(
            &shared_tasks(&tasks),
            &BTreeSet::new(),
            None,
            BoardLens::ThreadView("release"),
            false,
            &BoardFilter::default(),
        );
        assert!(
            !view.sections.iter().any(|s| !s.empty_hint),
            "an archived-only thread must not paint on the thread view"
        );
    }

    #[test]
    fn archived_project_hides_its_tasks_from_index_threadview_and_desk() {
        let mut archived = BTreeSet::new();
        archived.insert("/repos/gone".to_string());
        let tasks = vec![
            task(1, HumanStatus::Started, project("/repos/gone"), false, 50),
            task(2, HumanStatus::Ready, project("/repos/gone"), false, 40),
            task_with_thread(
                3,
                HumanStatus::Ready,
                project("/repos/gone"),
                false,
                30,
                Some("release"),
            ),
            task(4, HumanStatus::Started, TaskScope::Global, false, 20),
            task(5, HumanStatus::Ready, project("/repos/here"), false, 10),
        ];

        // Projects index: the archived project paints no row, the live one stays.
        let index = query_board(
            &shared_tasks(&tasks),
            &archived,
            None,
            BoardLens::Projects,
            false,
            &BoardFilter::default(),
        );
        assert!(
            !index.projects.iter().any(|row| row.path == "/repos/gone"),
            "archived project must not paint an index row"
        );
        assert!(index.projects.iter().any(|row| row.path == "/repos/here"));

        // Thread view: the archived project's thread contributes nothing.
        let view = query_board(
            &shared_tasks(&tasks),
            &archived,
            None,
            BoardLens::ThreadView("release"),
            false,
            &BoardFilter::default(),
        );
        assert!(
            !view
                .sections
                .iter()
                .any(|s| s.task_ids.contains(&Uuid::from_u128(3))),
            "an archived project's thread must not paint on the thread view"
        );

        // Desk IN MOTION: the archived project's started task is gone, the global one stays.
        let desk = query_board(
            &shared_tasks(&tasks),
            &archived,
            None,
            BoardLens::Desk,
            false,
            &BoardFilter::default(),
        );
        let motion = section_ids(&desk, SectionKind::InMotion);
        assert!(!motion.contains(&Uuid::from_u128(1)));
        assert!(motion.contains(&Uuid::from_u128(4)));
    }

    #[test]
    fn desk_in_motion_is_global_started_sorted_by_status_change_desc() {
        // created_at order (90, 50, 10) is the reverse of status-change order
        // (60, 80, 100): the newest status change leads, not the newest edit.
        let tasks = vec![
            with_status_event(
                task(1, HumanStatus::Started, TaskScope::Global, false, 90),
                TaskEventKind::StatusSet,
                60,
            ),
            with_status_event(
                task(2, HumanStatus::Started, project("/repos/a"), false, 10),
                TaskEventKind::StatusSet,
                100,
            ),
            task(3, HumanStatus::Started, TaskScope::Global, true, 40),
            task(4, HumanStatus::Ready, TaskScope::Global, false, 50),
            with_status_event(
                task(5, HumanStatus::Started, project("/repos/b"), false, 50),
                TaskEventKind::StatusSet,
                80,
            ),
        ];

        let view = query_lens(&shared_tasks(&tasks), None, BoardLens::Desk, false);

        let motion: Vec<_> = view
            .sections
            .iter()
            .filter(|s| s.kind == SectionKind::InMotion)
            .collect();
        assert_eq!(motion.len(), 1);
        assert_eq!(
            ids(motion[0]),
            vec![Uuid::from_u128(2), Uuid::from_u128(5), Uuid::from_u128(1),],
            "newest status change first across every live scope"
        );

        let desk: Vec<_> = view
            .sections
            .iter()
            .filter(|s| s.kind == SectionKind::OnDeck && s.project_label.is_none())
            .collect();
        assert_eq!(desk.len(), 1);
        assert_eq!(ids(desk[0]), vec![Uuid::from_u128(4)]);
        assert!(!section_ids(&view, SectionKind::OnDeck).contains(&Uuid::from_u128(2)));
    }

    #[test]
    fn ticking_a_step_on_the_older_started_task_does_not_reorder_in_motion() {
        let older = with_status_event(
            task(1, HumanStatus::Started, TaskScope::Global, false, 10),
            TaskEventKind::StatusSet,
            20,
        );
        let newer = with_status_event(
            task(2, HumanStatus::Started, TaskScope::Global, false, 30),
            TaskEventKind::StatusSet,
            50,
        );
        // The step tick lands long after both status changes and bumps updated_at
        // past the newer task's; the section order must not move.
        let tasks = vec![mutated(older, TaskEventKind::StepChecked, 200), newer];

        let view = query_lens(&shared_tasks(&tasks), None, BoardLens::Desk, false);

        assert_eq!(
            section_ids(&view, SectionKind::InMotion),
            vec![Uuid::from_u128(2), Uuid::from_u128(1)],
            "a step tick never reorders IN MOTION"
        );
    }

    #[test]
    fn setting_status_moves_a_task_to_the_top_of_its_new_section() {
        let tasks = vec![
            with_status_event(
                task(1, HumanStatus::Started, TaskScope::Global, false, 10),
                TaskEventKind::StatusSet,
                20,
            ),
            with_status_event(
                task(2, HumanStatus::Started, TaskScope::Global, false, 30),
                TaskEventKind::StatusSet,
                40,
            ),
            // Task 3 is the oldest created but was just started at 100.
            with_status_event(
                task(3, HumanStatus::Started, TaskScope::Global, false, 5),
                TaskEventKind::StatusSet,
                100,
            ),
        ];

        let view = query_lens(&shared_tasks(&tasks), None, BoardLens::Desk, false);

        assert_eq!(
            section_ids(&view, SectionKind::InMotion),
            vec![Uuid::from_u128(3), Uuid::from_u128(2), Uuid::from_u128(1)],
            "the freshly started task leads IN MOTION"
        );
    }

    #[test]
    fn on_deck_is_oldest_first_and_an_edit_does_not_move_a_row() {
        let tasks = vec![
            task(1, HumanStatus::Ready, TaskScope::Global, false, 10),
            // Task 2 is edited at 90, past both neighbours: it stays in FIFO place.
            mutated(
                task(2, HumanStatus::Ready, TaskScope::Global, false, 20),
                TaskEventKind::Edited,
                90,
            ),
            task(3, HumanStatus::Ready, TaskScope::Global, false, 30),
        ];

        let view = query_lens(&shared_tasks(&tasks), None, BoardLens::Desk, false);

        assert_eq!(
            section_ids(&view, SectionKind::OnDeck),
            vec![Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3)],
            "ON DECK is the backlog: oldest created first, edits never reorder"
        );
    }

    #[test]
    fn notices_lead_on_deck_ahead_of_an_older_backlog() {
        // A starter guide seeded today (created 90) on a desk with tasks from 10 and 20:
        // FIFO alone would bury it, so notices lead and the backlog keeps its own order.
        let mut guide = task(3, HumanStatus::Ready, TaskScope::Global, false, 90);
        guide.notice = Some(crate::domain::Notice {
            catalog_id: "guide.welcome".into(),
            number: None,
        });
        let tasks = vec![
            task(1, HumanStatus::Ready, TaskScope::Global, false, 10),
            task(2, HumanStatus::Ready, TaskScope::Global, false, 20),
            guide,
        ];

        let view = query_lens(&shared_tasks(&tasks), None, BoardLens::Desk, false);

        assert_eq!(
            section_ids(&view, SectionKind::OnDeck),
            vec![Uuid::from_u128(3), Uuid::from_u128(1), Uuid::from_u128(2)],
        );
    }

    #[test]
    fn a_task_without_a_status_event_sorts_by_created_among_status_changed_ones() {
        // Task 1: status set at 50. Task 2: no status event, updated_at bumped to
        // 99 by an edit, so only its created_at (20) may order it. Task 3: no
        // status event, created at 30.
        let tasks = vec![
            with_status_event(
                task(1, HumanStatus::Blocked, TaskScope::Global, false, 10),
                TaskEventKind::StatusSet,
                50,
            ),
            mutated(
                task(2, HumanStatus::Blocked, TaskScope::Global, false, 20),
                TaskEventKind::Edited,
                99,
            ),
            task(3, HumanStatus::Blocked, TaskScope::Global, false, 30),
        ];

        let view = query_lens(&shared_tasks(&tasks), None, BoardLens::Desk, false);

        assert_eq!(
            section_ids(&view, SectionKind::NeedsYou),
            vec![Uuid::from_u128(1), Uuid::from_u128(3), Uuid::from_u128(2)],
            "no status event falls back to created_at, never updated_at"
        );
    }

    fn blocked_on(id: u128, number: u64, on: crate::domain::BlockOn) -> Task {
        let mut blocked = task(id, HumanStatus::Blocked, TaskScope::Global, false, 10);
        blocked.number = Some(number);
        blocked.block = Some(crate::domain::Block::open(
            crate::domain::BlockDraft {
                on,
                ..Default::default()
            },
            "claude",
            SystemTime::UNIX_EPOCH,
        ));
        blocked
    }

    #[test]
    fn a_block_waiting_elsewhere_rides_in_motion_until_its_blocker_is_done() {
        let mut blocker = task(1, HumanStatus::Started, TaskScope::Global, false, 10);
        blocker.number = Some(1);
        let on_task = blocked_on(2, 2, crate::domain::BlockOn::Task(1));
        let on_other = blocked_on(3, 3, crate::domain::BlockOn::Other("legal".into()));
        let on_you = blocked_on(4, 4, crate::domain::BlockOn::You);
        let legacy = task(5, HumanStatus::Blocked, TaskScope::Global, false, 10);
        let mut tasks = vec![blocker, on_task, on_other, on_you, legacy];

        let view = query_lens(&shared_tasks(&tasks), None, BoardLens::Desk, false);
        let mut motion = section_ids(&view, SectionKind::InMotion);
        motion.sort();
        assert_eq!(
            motion,
            vec![Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3)]
        );
        let mut need = section_ids(&view, SectionKind::NeedsYou);
        need.sort();
        assert_eq!(need, vec![Uuid::from_u128(4), Uuid::from_u128(5)]);
        assert_eq!((view.counts.in_motion, view.counts.need), (3, 2));

        tasks[0].status = HumanStatus::Done;
        let view = query_lens(&shared_tasks(&tasks), None, BoardLens::Desk, false);
        assert!(
            section_ids(&view, SectionKind::NeedsYou).contains(&Uuid::from_u128(2)),
            "a done blocker hands the task back to you"
        );
        assert_eq!(
            block_wait(&tasks[1], &tasks),
            Some(BlockWait::BlockerDone(1))
        );
        assert_eq!(tasks[1].status, HumanStatus::Blocked, "tsk never unblocks");
    }

    #[test]
    fn a_block_on_a_trashed_or_missing_task_comes_back_to_you() {
        let mut blocker = task(1, HumanStatus::Started, TaskScope::Global, false, 10);
        blocker.number = Some(1);
        blocker.soft_deleted = true;
        let on_trashed = blocked_on(2, 2, crate::domain::BlockOn::Task(1));
        let on_missing = blocked_on(3, 3, crate::domain::BlockOn::Task(9));
        let tasks = vec![blocker, on_trashed, on_missing];

        assert_eq!(
            block_wait(&tasks[1], &tasks),
            Some(BlockWait::BlockerGone(1)),
            "a started blocker in the trash is gone, not still in motion"
        );
        assert_eq!(
            block_wait(&tasks[2], &tasks),
            Some(BlockWait::BlockerGone(9))
        );
        let view = query_lens(&shared_tasks(&tasks), None, BoardLens::Desk, false);
        let mut need = section_ids(&view, SectionKind::NeedsYou);
        need.sort();
        assert_eq!(need, vec![Uuid::from_u128(2), Uuid::from_u128(3)]);
        assert!(section_ids(&view, SectionKind::InMotion).is_empty());
        assert_eq!((view.counts.in_motion, view.counts.need), (0, 2));
        assert!(
            tasks[1..]
                .iter()
                .all(|task| task.status == HumanStatus::Blocked),
            "tsk never unblocks"
        );
    }

    #[test]
    fn project_board_puts_a_block_on_another_task_in_motion_not_on_deck() {
        let mut on_task = blocked_on(2, 2, crate::domain::BlockOn::Other("vendor".into()));
        on_task.scope = project("/repos/a");
        let mut on_you = blocked_on(3, 3, crate::domain::BlockOn::You);
        on_you.scope = project("/repos/a");
        let tasks = vec![on_task, on_you];
        let view = query_lens(
            &shared_tasks(&tasks),
            None,
            BoardLens::Project(Path::new("/repos/a")),
            false,
        );
        assert_eq!(
            section_ids(&view, SectionKind::InMotion),
            vec![Uuid::from_u128(2)]
        );
        assert_eq!(
            section_ids(&view, SectionKind::NeedsYou),
            vec![Uuid::from_u128(3)]
        );
        assert!(section_ids(&view, SectionKind::OnDeck).is_empty());
    }

    #[test]
    fn desk_needs_you_is_global_across_every_live_scope() {
        let tasks = vec![
            task(1, HumanStatus::Blocked, TaskScope::Global, false, 10),
            task(2, HumanStatus::Review, project("/repos/a"), false, 30),
            task(3, HumanStatus::Ready, TaskScope::Global, false, 20),
            task(4, HumanStatus::Blocked, project("/repos/b"), false, 40),
            task(5, HumanStatus::Review, project("/repos/a"), false, 50),
            task(6, HumanStatus::Blocked, project("/repos/gone"), false, 60),
        ];
        let mut gone = BTreeSet::new();
        gone.insert("/repos/gone".to_string());

        let view = query_board(
            &shared_tasks(&tasks),
            &gone,
            None,
            BoardLens::Desk,
            false,
            &BoardFilter::default(),
        );
        assert_eq!(
            section_ids(&view, SectionKind::NeedsYou),
            vec![
                Uuid::from_u128(5),
                Uuid::from_u128(4),
                Uuid::from_u128(2),
                Uuid::from_u128(1),
            ],
            "blocked/review from every live project plus desk, newest status change first"
        );
        assert_eq!(
            section_ids(&view, SectionKind::OnDeck),
            vec![Uuid::from_u128(3)],
            "project ready tasks never leak into the desk backlog"
        );
        assert_eq!(view.sections[0].kind, SectionKind::NeedsYou);
    }

    #[test]
    fn project_board_puts_blocked_and_review_in_needs_you() {
        let tasks = vec![
            task(1, HumanStatus::Started, project("/repos/a"), false, 100),
            task(2, HumanStatus::Blocked, project("/repos/a"), false, 80),
            task(3, HumanStatus::Review, project("/repos/a"), false, 90),
            task(4, HumanStatus::Ready, project("/repos/a"), false, 70),
            task(5, HumanStatus::Blocked, project("/repos/b"), false, 60),
        ];

        let view = query_board(
            &shared_tasks(&tasks),
            &BTreeSet::new(),
            None,
            BoardLens::Project(Path::new("/repos/a")),
            false,
            &BoardFilter::default(),
        );
        assert_eq!(
            section_ids(&view, SectionKind::NeedsYou),
            vec![Uuid::from_u128(3), Uuid::from_u128(2)]
        );
        assert_eq!(
            section_ids(&view, SectionKind::OnDeck),
            vec![Uuid::from_u128(4)]
        );
        assert!(!all_listed_ids(&view).contains(&Uuid::from_u128(5)));
        assert_eq!(view.sections[0].kind, SectionKind::NeedsYou);
    }

    #[test]
    fn empty_deck_is_omitted_when_needs_you_has_rows() {
        let desk_tasks = vec![task(1, HumanStatus::Blocked, TaskScope::Global, false, 10)];
        let desk = query_lens(&shared_tasks(&desk_tasks), None, BoardLens::Desk, false);
        assert!(desk.sections.iter().all(|s| s.kind != SectionKind::OnDeck));
        assert!(!desk.sections.iter().any(|s| s.empty_hint));

        let project_tasks = vec![task(2, HumanStatus::Review, project("/repos/a"), false, 10)];
        let project = query_board(
            &shared_tasks(&project_tasks),
            &BTreeSet::new(),
            None,
            BoardLens::Project(Path::new("/repos/a")),
            false,
            &BoardFilter::default(),
        );
        assert!(project
            .sections
            .iter()
            .all(|s| s.kind != SectionKind::OnDeck));
        assert!(!project.sections.iter().any(|s| s.empty_hint));
    }

    #[test]
    fn empty_project_board_keeps_one_hinted_deck_section() {
        let tasks = vec![task(9, HumanStatus::Ready, project("/repos/b"), false, 10)];
        let view = query_board(
            &shared_tasks(&tasks),
            &BTreeSet::new(),
            None,
            BoardLens::Project(Path::new("/repos/a")),
            false,
            &BoardFilter::default(),
        );
        let deck = view
            .sections
            .iter()
            .find(|s| s.kind == SectionKind::OnDeck)
            .expect("empty project keeps the deck section");
        assert!(deck.empty_hint);
        assert!(deck.task_ids.is_empty());
    }

    #[test]
    fn board_search_matches_the_assignee_with_or_without_its_at() {
        let mut assigned = task(1, HumanStatus::Ready, TaskScope::Global, false, 0);
        assigned.assignee = Some("claude".to_string());
        let other = task(2, HumanStatus::Ready, TaskScope::Global, false, 0);
        for query in ["claude", "@claude", "@CLA"] {
            let view = query_board_search(
                &shared_tasks(&[assigned.clone(), other.clone()]),
                &BTreeSet::new(),
                None,
                BoardLens::Desk,
                false,
                &BoardFilter::default(),
                &DeskFilter::default(),
                query,
            );
            assert_eq!(
                visible_task_ids(&view, false, false)
                    .into_iter()
                    .filter(|id| *id != INBOX_HEADER_ROW_ID)
                    .collect::<Vec<_>>(),
                vec![assigned.id],
                "{query}"
            );
        }
        assert!(!task_matches(&other, &search_words("@")));
    }

    #[test]
    fn thread_filter_narrows_every_project_status_and_the_drawer() {
        let tasks = vec![
            task_with_thread(
                1,
                HumanStatus::Blocked,
                project("/a"),
                false,
                50,
                Some("nav"),
            ),
            task_with_thread(
                2,
                HumanStatus::Started,
                project("/a"),
                false,
                40,
                Some("nav"),
            ),
            task_with_thread(3, HumanStatus::Ready, project("/a"), false, 30, Some("nav")),
            task_with_thread(4, HumanStatus::Done, project("/a"), false, 20, Some("nav")),
            task_with_thread(
                5,
                HumanStatus::Blocked,
                project("/a"),
                false,
                60,
                Some("docs"),
            ),
            task_with_thread(6, HumanStatus::Ready, project("/a"), false, 70, None),
        ];
        let lens = BoardLens::Project(Path::new("/a"));

        let nav = query_board(
            &shared_tasks(&tasks),
            &BTreeSet::new(),
            None,
            lens,
            true,
            &BoardFilter::thread(ThreadFilter::Named("nav".to_string())),
        );
        assert_eq!(
            section_ids(&nav, SectionKind::NeedsYou),
            vec![Uuid::from_u128(1)]
        );
        assert_eq!(
            section_ids(&nav, SectionKind::InMotion),
            vec![Uuid::from_u128(2)]
        );
        assert_eq!(
            section_ids(&nav, SectionKind::OnDeck),
            vec![Uuid::from_u128(3)]
        );
        assert_eq!(
            section_ids(&nav, SectionKind::Done),
            vec![Uuid::from_u128(4)]
        );
        assert_eq!(nav.counts.need, 1, "status counts reflect the filtered set");

        let without = query_board(
            &shared_tasks(&tasks),
            &BTreeSet::new(),
            None,
            lens,
            false,
            &BoardFilter::thread(ThreadFilter::Without),
        );
        assert_eq!(
            section_ids(&without, SectionKind::OnDeck),
            vec![Uuid::from_u128(6)],
            "unthreaded tasks are the Without-a-thread filter's matches"
        );
        assert!(section_ids(&without, SectionKind::NeedsYou).is_empty());
    }

    #[test]
    fn thread_view_is_flat_across_projects_and_desk_with_no_nesting() {
        let tasks = vec![
            task_with_thread(
                1,
                HumanStatus::Started,
                project("/repos/a"),
                false,
                30,
                Some("release"),
            ),
            task_with_thread(
                2,
                HumanStatus::Ready,
                TaskScope::Global,
                false,
                20,
                Some("release"),
            ),
            task_with_thread(
                3,
                HumanStatus::Review,
                project("/repos/b"),
                false,
                10,
                Some("release"),
            ),
            task_with_thread(
                4,
                HumanStatus::Ready,
                project("/repos/a"),
                false,
                5,
                Some("other"),
            ),
            task_with_thread(
                5,
                HumanStatus::Blocked,
                project("/repos/a"),
                false,
                8,
                Some("release"),
            ),
        ];

        let view = query_board(
            &shared_tasks(&tasks),
            &BTreeSet::new(),
            None,
            BoardLens::ThreadView("release"),
            false,
            &BoardFilter::default(),
        );
        assert_eq!(
            section_ids(&view, SectionKind::NeedsYou),
            vec![Uuid::from_u128(3), Uuid::from_u128(5)]
        );
        assert_eq!(
            section_ids(&view, SectionKind::InMotion),
            vec![Uuid::from_u128(1)]
        );
        assert_eq!(
            section_ids(&view, SectionKind::OnDeck),
            vec![Uuid::from_u128(2)]
        );
        assert!(
            view.sections.iter().all(|s| s.project_label.is_none()),
            "thread view sections are plain status groups, no thread/project nesting"
        );
        assert!(!all_listed_ids(&view).contains(&Uuid::from_u128(4)));
    }

    #[test]
    fn thread_view_matches_names_ascii_case_insensitively_and_includes_done() {
        let tasks = vec![
            task_with_thread(
                1,
                HumanStatus::Ready,
                project("/a"),
                false,
                10,
                Some("Release"),
            ),
            task_with_thread(
                2,
                HumanStatus::Done,
                project("/a"),
                false,
                30,
                Some("RELEASE"),
            ),
        ];
        let view = query_board(
            &shared_tasks(&tasks),
            &BTreeSet::new(),
            None,
            BoardLens::ThreadView("release"),
            true,
            &BoardFilter::default(),
        );
        assert_eq!(
            section_ids(&view, SectionKind::OnDeck),
            vec![Uuid::from_u128(1)]
        );
        assert_eq!(
            section_ids(&view, SectionKind::Done),
            vec![Uuid::from_u128(2)]
        );
    }

    #[test]
    fn projects_index_lists_counts_current_first_and_keeps_same_named_projects() {
        let tasks = vec![
            task(1, HumanStatus::Blocked, project("/w/launch"), false, 10),
            task(2, HumanStatus::Started, project("/w/launch"), false, 20),
            task(3, HumanStatus::Ready, project("/w/launch"), false, 30),
            task(4, HumanStatus::Ready, project("/w/launch"), false, 35),
            task(9, HumanStatus::Open, project("/w/launch"), false, 36),
            task(5, HumanStatus::Review, project("/w/herdr"), false, 40),
            task(6, HumanStatus::Done, project("/w/herdr"), false, 50),
            task(7, HumanStatus::Ready, project("/x/site"), false, 60),
            task(8, HumanStatus::Ready, project("/y/site"), false, 70),
        ];

        let view = query_board(
            &shared_tasks(&tasks),
            &BTreeSet::new(),
            Some(Path::new("/w/herdr")),
            BoardLens::Projects,
            false,
            &BoardFilter::default(),
        );

        let names: Vec<&str> = view.projects.iter().map(|row| row.path.as_str()).collect();
        assert_eq!(
            names,
            vec!["/w/herdr", "/w/launch", "/x/site", "/y/site"],
            "the invocation project leads, the rest sort by path"
        );
        assert!(view.projects[0].current);
        assert!(!view.projects[1].current);

        let launch = &view.projects[1];
        assert_eq!(launch.needs_you, 1, "blocked counts as needs-you");
        assert_eq!(launch.in_motion, 1);
        assert_eq!(
            launch.on_deck, 3,
            "ready and open tasks share the project's ON DECK tally"
        );
        assert_eq!(
            view.projects[0].done, 1,
            "live done tasks have their own tally"
        );

        assert!(
            view.sections.is_empty(),
            "the index is navigation, never an expanded task list"
        );
    }

    #[test]
    fn projects_index_lists_the_invocation_project_even_with_no_tasks() {
        let tasks = vec![task(1, HumanStatus::Ready, project("/w/other"), false, 10)];
        let view = query_board(
            &shared_tasks(&tasks),
            &BTreeSet::new(),
            Some(Path::new("/w/fresh")),
            BoardLens::Projects,
            false,
            &BoardFilter::default(),
        );
        assert_eq!(view.projects.len(), 2);
        assert_eq!(view.projects[0].path, "/w/fresh");
        assert!(view.projects[0].current);
        assert_eq!(
            (
                view.projects[0].needs_you,
                view.projects[0].in_motion,
                view.projects[0].on_deck,
                view.projects[0].done
            ),
            (0, 0, 0, 0)
        );
    }

    #[test]
    fn projects_index_done_excludes_archived_tasks_and_archived_projects() {
        let mut archived_task = task(2, HumanStatus::Done, project("/w/live"), false, 20);
        archived_task.archived = true;
        let tasks = vec![
            task(1, HumanStatus::Done, project("/w/live"), false, 10),
            archived_task,
            task(3, HumanStatus::Done, project("/w/gone"), false, 30),
        ];
        let archived_projects = BTreeSet::from(["/w/gone".to_string()]);
        let view = query_board(
            &shared_tasks(&tasks),
            &archived_projects,
            None,
            BoardLens::Projects,
            false,
            &BoardFilter::default(),
        );

        assert_eq!(
            view.projects.len(),
            1,
            "archived projects paint no index row"
        );
        assert_eq!(view.projects[0].path, "/w/live");
        assert_eq!(view.projects[0].done, 1, "only live done tasks count");
    }

    #[cfg(unix)]
    #[test]
    fn project_board_matches_tasks_across_path_spellings() {
        use std::fs;

        // The stored scope was captured through one spelling of the directory; the
        // invocation resolved the same directory through a symlink (the /tmp vs
        // /private/tmp mismatch). The lens must still match, without rewriting the
        // stored identity.
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "tsk-path-spelling-{}-{seq}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("mkdir");
        let link = std::env::temp_dir().join(format!(
            "tsk-path-spelling-link-{}-{seq}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let _ = fs::remove_file(&link);
        std::os::unix::fs::symlink(&dir, &link).expect("symlink");

        let stored = dir.to_string_lossy().into_owned();
        let invoked = link.to_string_lossy().into_owned();
        let tasks = vec![task(1, HumanStatus::Ready, project(&stored), false, 10)];
        let view = query_board(
            &shared_tasks(&tasks),
            &BTreeSet::new(),
            None,
            BoardLens::Project(Path::new(&invoked)),
            false,
            &BoardFilter::default(),
        );
        let matched = section_ids(&view, SectionKind::OnDeck) == vec![Uuid::from_u128(1)];
        fs::remove_file(&link).ok();
        fs::remove_dir_all(&dir).ok();
        assert!(
            matched,
            "equivalent path spellings must match the stored project scope"
        );
    }

    #[test]
    fn done_drawer_lists_non_deleted_done_by_status_change_desc() {
        let tasks = vec![
            task(1, HumanStatus::Done, TaskScope::Global, false, 10),
            task(2, HumanStatus::Done, project("/repos/a"), false, 30),
            task(3, HumanStatus::Done, TaskScope::Global, true, 40),
            task(4, HumanStatus::Ready, TaskScope::Global, false, 50),
        ];

        let closed = query_lens(&shared_tasks(&tasks), None, BoardLens::Desk, false);
        assert!(closed.sections.iter().all(|s| s.kind != SectionKind::Done));

        let open = query_lens(&shared_tasks(&tasks), None, BoardLens::Desk, true);
        let done: Vec<_> = open
            .sections
            .iter()
            .filter(|s| s.kind == SectionKind::Done)
            .collect();
        assert_eq!(done.len(), 1);
        assert_eq!(ids(done[0]), vec![Uuid::from_u128(2), Uuid::from_u128(1),]);
    }

    #[test]
    fn project_board_filters_sections_to_matching_project() {
        let tasks = vec![
            task(1, HumanStatus::Started, project("/repos/a"), false, 100),
            task(2, HumanStatus::Started, project("/repos/b"), false, 90),
            task(10, HumanStatus::Ready, project("/repos/a"), false, 70),
            task(20, HumanStatus::Done, project("/repos/a"), false, 40),
        ];

        let view = query_board(
            &shared_tasks(&tasks),
            &BTreeSet::new(),
            None,
            BoardLens::Project(Path::new("/repos/a")),
            true,
            &BoardFilter::default(),
        );

        assert_eq!(
            section_ids(&view, SectionKind::InMotion),
            vec![Uuid::from_u128(1)]
        );
        assert_eq!(
            section_ids(&view, SectionKind::Done),
            vec![Uuid::from_u128(20)]
        );
        assert!(!all_listed_ids(&view).contains(&Uuid::from_u128(2)));
    }

    #[test]
    fn visible_task_ids_keeps_done_drawer_rows_selectable() {
        let tasks = vec![
            task(1, HumanStatus::Ready, project("/repos/a"), false, 10),
            task(2, HumanStatus::Done, project("/repos/a"), false, 40),
        ];
        let view = query_board(
            &shared_tasks(&tasks),
            &BTreeSet::new(),
            None,
            BoardLens::Project(Path::new("/repos/a")),
            true,
            &BoardFilter::default(),
        );
        assert_eq!(
            section_ids(&view, SectionKind::Done),
            vec![Uuid::from_u128(2)]
        );

        // No archived tasks: the drawer paints DONE rows only.
        let visible = visible_task_ids(&view, false, false);
        assert_eq!(
            visible,
            vec![Uuid::from_u128(1), Uuid::from_u128(2)],
            "painted DONE drawer rows must stay in the selectable set"
        );

        // With an archived task present, the header row is always selectable so ←/→
        // can fold the group; the collapsed group paints only its header.
        let mut tasks = tasks.clone();
        let mut archived =
            task_with_thread(3, HumanStatus::Ready, project("/repos/a"), false, 50, None);
        archived.archived = true;
        tasks.push(archived);
        let view = query_board(
            &shared_tasks(&tasks),
            &BTreeSet::new(),
            None,
            BoardLens::Project(Path::new("/repos/a")),
            true,
            &BoardFilter::default(),
        );
        let expanded = visible_task_ids(&view, false, false);
        assert!(
            expanded.contains(&ARCHIVED_HEADER_ROW_ID) && expanded.contains(&Uuid::from_u128(3))
        );
        let collapsed = visible_task_ids(&view, true, false);
        assert_eq!(
            collapsed,
            vec![
                Uuid::from_u128(1),
                Uuid::from_u128(2),
                ARCHIVED_HEADER_ROW_ID
            ],
            "the collapsed archived group paints only its header"
        );
    }

    #[test]
    fn on_deck_puts_ready_picks_above_inbox_open_rows() {
        let tasks = vec![
            with_status_event(
                task(1, HumanStatus::Ready, TaskScope::Global, false, 10),
                TaskEventKind::StatusSet,
                80,
            ),
            with_status_event(
                task(2, HumanStatus::Ready, TaskScope::Global, false, 20),
                TaskEventKind::StatusSet,
                40,
            ),
            task(3, HumanStatus::Open, TaskScope::Global, false, 30),
            task(4, HumanStatus::Open, TaskScope::Global, false, 5),
        ];
        let view = query_lens(&shared_tasks(&tasks), None, BoardLens::Desk, false);
        assert_eq!(
            section_ids(&view, SectionKind::OnDeck),
            vec![Uuid::from_u128(2), Uuid::from_u128(1)],
            "ready rows are oldest pick first"
        );
        assert_eq!(
            section_ids(&view, SectionKind::Inbox),
            vec![Uuid::from_u128(4), Uuid::from_u128(3)],
            "inbox is oldest created first"
        );
        let deck = view
            .sections
            .iter()
            .find(|section| section.kind == SectionKind::OnDeck)
            .expect("on deck");
        assert_eq!(deck.count, 4, "ON DECK totals ready plus open");
    }

    #[test]
    fn inbox_heading_is_absent_without_open_and_present_without_ready() {
        let ready_only = vec![task(1, HumanStatus::Ready, TaskScope::Global, false, 10)];
        let ready_view = query_lens(&shared_tasks(&ready_only), None, BoardLens::Desk, false);
        assert!(
            ready_view
                .sections
                .iter()
                .all(|section| section.kind != SectionKind::Inbox),
            "no open tasks means no inbox heading"
        );

        let open_only = vec![task(2, HumanStatus::Open, TaskScope::Global, false, 10)];
        let open_view = query_lens(&shared_tasks(&open_only), None, BoardLens::Desk, false);
        let deck = open_view
            .sections
            .iter()
            .find(|section| section.kind == SectionKind::OnDeck)
            .expect("on deck still paints");
        assert!(deck.task_ids.is_empty());
        assert_eq!(deck.count, 1);
        assert!(!deck.empty_hint);
        assert_eq!(
            section_ids(&open_view, SectionKind::Inbox),
            vec![Uuid::from_u128(2)]
        );
    }

    #[test]
    fn folded_inbox_hides_open_rows() {
        let tasks = vec![
            task(1, HumanStatus::Ready, TaskScope::Global, false, 10),
            task(2, HumanStatus::Open, TaskScope::Global, false, 20),
        ];
        let view = query_lens(&shared_tasks(&tasks), None, BoardLens::Desk, false);
        let expanded = visible_task_ids(&view, false, false);
        assert_eq!(
            expanded,
            vec![Uuid::from_u128(1), INBOX_HEADER_ROW_ID, Uuid::from_u128(2)]
        );
        let collapsed = visible_task_ids(&view, false, true);
        assert_eq!(
            collapsed,
            vec![Uuid::from_u128(1), INBOX_HEADER_ROW_ID],
            "a folded inbox paints only its heading"
        );
        assert!(
            !collapsed.contains(&Uuid::from_u128(2)),
            "selection cannot rest on a folded inbox row"
        );
    }

    #[test]
    fn desk_on_deck_excludes_project_ready_and_open() {
        let tasks = vec![
            task(1, HumanStatus::Ready, TaskScope::Global, false, 10),
            task(2, HumanStatus::Open, TaskScope::Global, false, 20),
            task(3, HumanStatus::Ready, project("/repos/a"), false, 30),
            task(4, HumanStatus::Open, project("/repos/a"), false, 40),
        ];
        let view = query_lens(&shared_tasks(&tasks), None, BoardLens::Desk, false);
        assert_eq!(
            section_ids(&view, SectionKind::OnDeck),
            vec![Uuid::from_u128(1)]
        );
        assert_eq!(
            section_ids(&view, SectionKind::Inbox),
            vec![Uuid::from_u128(2)]
        );
        assert!(!all_listed_ids(&view).contains(&Uuid::from_u128(3)));
        assert!(!all_listed_ids(&view).contains(&Uuid::from_u128(4)));
    }

    fn desk_view(tasks: &[Arc<Task>], filter: &DeskFilter) -> QueueView {
        query_board_search(
            tasks,
            &BTreeSet::new(),
            None,
            BoardLens::Desk,
            false,
            &BoardFilter::default(),
            filter,
            "",
        )
    }

    fn section(view: &QueueView, kind: SectionKind) -> &QueueSection {
        view.sections
            .iter()
            .find(|section| section.kind == kind)
            .expect("section present")
    }

    fn labels(section: &QueueSection) -> Vec<&str> {
        section
            .groups
            .iter()
            .map(|group| group.label.as_str())
            .collect()
    }

    #[test]
    fn grouping_by_project_orders_groups_hottest_first_and_keeps_the_section_total() {
        let tasks = vec![
            task(1, HumanStatus::Started, project("/r/alpha"), false, 10),
            task(2, HumanStatus::Started, project("/r/beta"), false, 30),
            task(3, HumanStatus::Started, TaskScope::Global, false, 20),
            task(4, HumanStatus::Started, project("/r/alpha"), false, 5),
        ];
        let mut view = desk_view(&shared_tasks(&tasks), &DeskFilter::default());
        arrange_view(
            &mut view,
            &shared_tasks(&tasks),
            BoardLens::Desk,
            GroupBy::Project,
            SortBy::Recent,
            &ProjectNames::untitled(),
        );
        let motion = section(&view, SectionKind::InMotion);
        assert_eq!(labels(motion), vec!["beta", "desk", "alpha"]);
        assert_eq!(motion.count, 4, "the section header keeps its total");
        assert_eq!(
            motion.task_ids,
            vec![2, 3, 1, 4]
                .into_iter()
                .map(Uuid::from_u128)
                .collect::<Vec<_>>(),
            "task_ids is the exact concatenation of the groups"
        );
        assert!(motion
            .groups
            .iter()
            .all(|group| is_group_header_id(group.header_id)));
    }

    #[test]
    fn grouping_by_thread_names_unthreaded_rows_and_sort_ties_keep_recent_order() {
        let tasks = vec![
            task_with_thread(
                1,
                HumanStatus::Blocked,
                TaskScope::Global,
                false,
                40,
                Some("ship"),
            ),
            task_with_thread(2, HumanStatus::Review, project("/r/a"), false, 30, None),
            task_with_thread(
                3,
                HumanStatus::Blocked,
                project("/r/b"),
                false,
                20,
                Some("ship"),
            ),
            task_with_thread(
                4,
                HumanStatus::Review,
                project("/r/a"),
                false,
                10,
                Some("api"),
            ),
        ];
        let mut view = desk_view(&shared_tasks(&tasks), &DeskFilter::default());
        arrange_view(
            &mut view,
            &shared_tasks(&tasks),
            BoardLens::Desk,
            GroupBy::Thread,
            SortBy::Project,
            &ProjectNames::untitled(),
        );
        let need = section(&view, SectionKind::NeedsYou);
        assert_eq!(labels(need), vec!["#ship", "no thread", "#api"]);
        // Inside #ship, sort by project: `b` before the desk row (desk sorts last).
        assert_eq!(
            need.groups[0].task_ids,
            vec![Uuid::from_u128(3), Uuid::from_u128(1)]
        );
    }

    #[test]
    fn desk_on_deck_and_inbox_ignore_project_grouping() {
        let mut ready_b = task(1, HumanStatus::Ready, TaskScope::Global, false, 10);
        ready_b.title = "b ready".into();
        let mut ready_a = task(2, HumanStatus::Ready, TaskScope::Global, false, 20);
        ready_a.title = "a ready".into();
        let mut open_z = task(3, HumanStatus::Open, TaskScope::Global, false, 30);
        open_z.title = "z open".into();
        let mut open_y = task(4, HumanStatus::Open, TaskScope::Global, false, 40);
        open_y.title = "y open".into();
        let tasks = vec![ready_b, ready_a, open_z, open_y];
        let mut view = desk_view(&shared_tasks(&tasks), &DeskFilter::default());
        arrange_view(
            &mut view,
            &shared_tasks(&tasks),
            BoardLens::Desk,
            GroupBy::Project,
            SortBy::Title,
            &ProjectNames::untitled(),
        );
        let deck = section(&view, SectionKind::OnDeck);
        assert!(
            deck.groups.is_empty(),
            "every desk ON DECK row is a desk task"
        );
        assert_eq!(deck.task_ids, vec![Uuid::from_u128(2), Uuid::from_u128(1)]);
        let inbox = section(&view, SectionKind::Inbox);
        assert!(
            inbox.groups.is_empty(),
            "every desk inbox row is a desk task"
        );
        assert_eq!(inbox.task_ids, vec![Uuid::from_u128(4), Uuid::from_u128(3)]);
    }

    #[test]
    fn the_inbox_groups_like_on_deck() {
        let tasks = vec![
            task_with_thread(
                1,
                HumanStatus::Open,
                TaskScope::Global,
                false,
                10,
                Some("ship"),
            ),
            task_with_thread(2, HumanStatus::Open, TaskScope::Global, false, 20, None),
            task_with_thread(
                3,
                HumanStatus::Open,
                TaskScope::Global,
                false,
                30,
                Some("ship"),
            ),
        ];
        let mut view = desk_view(&shared_tasks(&tasks), &DeskFilter::default());
        arrange_view(
            &mut view,
            &shared_tasks(&tasks),
            BoardLens::Desk,
            GroupBy::Thread,
            SortBy::Recent,
            &ProjectNames::untitled(),
        );
        let inbox = section(&view, SectionKind::Inbox);
        assert_eq!(labels(inbox), vec!["#ship", "no thread"]);
        let mut ship = inbox.groups[0].task_ids.clone();
        ship.sort();
        assert_eq!(ship, vec![Uuid::from_u128(1), Uuid::from_u128(3)]);
        let folded = BTreeSet::from([inbox.groups[0].header_id]);
        let visible = visible_row_ids(&view, false, false, &folded);
        assert!(visible.contains(&inbox.groups[0].header_id));
        assert!(!visible.contains(&Uuid::from_u128(1)));
        assert!(visible.contains(&Uuid::from_u128(2)));
        let collapsed = visible_row_ids(&view, false, true, &folded);
        assert!(!collapsed.contains(&inbox.groups[0].header_id));
    }

    #[test]
    fn the_done_drawer_and_archived_group_stay_ungrouped() {
        let mut archived = task(3, HumanStatus::Done, project("/r/a"), false, 5);
        archived.archived = true;
        let tasks = vec![
            task(1, HumanStatus::Done, project("/r/a"), false, 10),
            task(2, HumanStatus::Done, project("/r/b"), false, 20),
            archived,
        ];
        let mut view = query_board(
            &shared_tasks(&tasks),
            &BTreeSet::new(),
            None,
            BoardLens::Desk,
            true,
            &BoardFilter::default(),
        );
        arrange_view(
            &mut view,
            &shared_tasks(&tasks),
            BoardLens::Desk,
            GroupBy::Project,
            SortBy::Title,
            &ProjectNames::untitled(),
        );
        for kind in [SectionKind::Done, SectionKind::Archived] {
            let section = section(&view, kind);
            assert!(section.groups.is_empty(), "{kind:?} stays ungrouped");
        }
        assert_eq!(
            section(&view, SectionKind::Done).task_ids,
            vec![Uuid::from_u128(2), Uuid::from_u128(1)],
            "and keeps its own order (newest status change first), not title order"
        );
    }

    #[test]
    fn sub_headers_are_always_selectable_and_folding_hides_their_rows() {
        let tasks = vec![
            task(1, HumanStatus::Started, project("/r/a"), false, 10),
            task(2, HumanStatus::Started, project("/r/b"), false, 20),
        ];
        let mut view = desk_view(&shared_tasks(&tasks), &DeskFilter::default());
        arrange_view(
            &mut view,
            &shared_tasks(&tasks),
            BoardLens::Desk,
            GroupBy::Project,
            SortBy::Recent,
            &ProjectNames::untitled(),
        );
        let groups = section(&view, SectionKind::InMotion).groups.clone();
        assert_eq!(
            visible_row_ids(&view, true, false, &BTreeSet::new()),
            vec![
                groups[0].header_id,
                Uuid::from_u128(2),
                groups[1].header_id,
                Uuid::from_u128(1)
            ],
            "an unfolded sub-header is a stop of its own, so ← can fold it"
        );
        let folded: BTreeSet<Uuid> = [groups[0].header_id].into();
        assert_eq!(
            visible_row_ids(&view, true, false, &folded),
            vec![groups[0].header_id, groups[1].header_id, Uuid::from_u128(1)]
        );
    }

    #[test]
    fn the_desk_filter_combines_project_and_thread_across_every_status() {
        let tasks = vec![
            task_with_thread(
                1,
                HumanStatus::Started,
                project("/r/a"),
                false,
                10,
                Some("ship"),
            ),
            task_with_thread(2, HumanStatus::Started, project("/r/a"), false, 20, None),
            task_with_thread(
                3,
                HumanStatus::Blocked,
                project("/r/b"),
                false,
                30,
                Some("ship"),
            ),
            task_with_thread(
                4,
                HumanStatus::Ready,
                TaskScope::Global,
                false,
                40,
                Some("ship"),
            ),
            task_with_thread(
                5,
                HumanStatus::Done,
                project("/r/a"),
                false,
                50,
                Some("ship"),
            ),
            task_with_thread(
                6,
                HumanStatus::Done,
                project("/r/b"),
                false,
                60,
                Some("ship"),
            ),
        ];
        let filter = DeskFilter {
            project: ProjectFilter::Named("/r/a".into()),
            thread: ThreadFilter::Named("ship".into()),
            assignee: AssigneeFilter::All,
        };
        assert_eq!(filter.label(&ProjectNames::untitled()), "a #ship");
        let view = desk_view(&shared_tasks(&tasks), &filter);
        assert_eq!(all_listed_ids(&view), vec![Uuid::from_u128(1)]);
        assert_eq!(view.counts.in_motion, 1);
        assert_eq!(view.counts.need, 0);
        assert_eq!(view.counts.done, 1, "the drawer count narrows too");

        let desk_only = DeskFilter {
            project: ProjectFilter::Desk,
            thread: ThreadFilter::All,
            assignee: AssigneeFilter::All,
        };
        assert_eq!(
            all_listed_ids(&desk_view(&shared_tasks(&tasks), &desk_only)),
            vec![Uuid::from_u128(4)]
        );
        assert_eq!(
            DeskFilter::default().label(&ProjectNames::untitled()),
            "all"
        );
    }

    /// The projects index as it was built before the one-pass bucketing: a quadratic
    /// identity scan per row. Kept as the oracle the bucketed build must match.
    fn reference_projects_index(
        tasks: &[Arc<Task>],
        archived_projects: &BTreeSet<String>,
        current_repo: Option<&Path>,
        identities: &PathIdentityCache,
    ) -> QueueView {
        let live: Vec<&Task> = tasks
            .iter()
            .map(Arc::as_ref)
            .filter(|task| is_live(task, archived_projects, identities))
            .collect();

        let mut paths: Vec<String> = Vec::new();
        for task in &live {
            if let TaskScope::Project { path } = &task.scope {
                // Aliases of one directory are one row; counts already match by equivalence.
                if !paths.iter().any(|known| identities.equivalent(known, path)) {
                    paths.push(path.clone());
                }
            }
        }
        paths.sort();
        // The invocation directory's project is listed even when it has no tasks yet, so
        // opening tsk inside an empty repo still offers its board.
        if let Some(repo) = current_repo {
            let repo_string = repo.to_string_lossy().into_owned();
            if !identities.contains(archived_projects, &repo_string)
                && !paths
                    .iter()
                    .any(|path| identities.equivalent(path, &repo_string))
            {
                paths.push(repo_string);
                paths.sort();
            }
        }

        let counts_of = |paths: &[String]| -> Vec<ProjectCounts> {
            paths
                .iter()
                .map(|path| {
                    let owned = |task: &&Task| {
                        matches!(&task.scope, TaskScope::Project { path: p } if identities.equivalent(p, path))
                    };
                    let mut owned_tasks: Vec<&Task> =
                        live.iter().copied().filter(|task| owned(task)).collect();
                    sort_by_status_change_desc(&mut owned_tasks);
                    // Insertion order is status-change recency; the set only guards uniqueness.
                    let mut seen: BTreeSet<&str> = BTreeSet::new();
                    let threads: Vec<String> = owned_tasks
                        .iter()
                        .filter(|task| task.status != HumanStatus::Done)
                        .filter_map(|task| task.thread.as_deref())
                        .filter(|thread| seen.insert(thread))
                        .map(str::to_string)
                        .collect();
                    ProjectCounts {
                        needs_you: owned_tasks
                            .iter()
                            .filter(|task| is_needs_you(task, tasks))
                            .count(),
                        in_motion: owned_tasks
                            .iter()
                            .filter(|task| is_in_motion(task, tasks))
                            .count(),
                        on_deck: owned_tasks
                            .iter()
                            .filter(|task| is_on_deck_status(task.status))
                            .count(),
                        done: owned_tasks
                            .iter()
                            .filter(|task| task.status == HumanStatus::Done)
                            .count(),
                        threads,
                    }
                })
                .collect()
        };
        let counts = counts_of(&paths);

        // Current directory first, then alphabetical.
        let mut order: Vec<usize> = (0..paths.len()).collect();
        order.sort_by_key(|&index| {
            (
                usize::from(current_repo.is_some_and(|repo| {
                    !identities.equivalent(&paths[index], &repo.to_string_lossy())
                })),
                paths[index].clone(),
            )
        });

        let projects = order
            .iter()
            .map(|index| {
                let ProjectCounts {
                    needs_you,
                    in_motion,
                    on_deck,
                    done,
                    threads,
                } = counts[*index].clone();
                ProjectRow {
                    path: paths[*index].clone(),
                    needs_you,
                    in_motion,
                    on_deck,
                    done,
                    threads,
                    current: current_repo.is_some_and(|repo| {
                        identities.equivalent(&paths[*index], &repo.to_string_lossy())
                    }),
                }
            })
            .collect();

        QueueView {
            sections: Vec::new(),
            counts: status_counts(&live, tasks),
            projects,
            group: GroupBy::None,
        }
    }

    #[test]
    fn bucketed_projects_index_matches_the_per_row_identity_scan() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "tsk-queue-index-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        let real = root.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let alias = root.join("alias");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        #[cfg(windows)]
        std::fs::create_dir_all(&alias).unwrap();
        let real = real.to_string_lossy().into_owned();
        let alias = alias.to_string_lossy().into_owned();

        let spellings = [
            alias.clone(),
            real.clone(),
            format!("{real}/"),
            "/repos/zeta".to_string(),
            "/repos/alpha".to_string(),
            "/repos/alpha/".to_string(),
            "/repos/gone".to_string(),
        ];
        let statuses = [
            HumanStatus::Open,
            HumanStatus::Ready,
            HumanStatus::Started,
            HumanStatus::Blocked,
            HumanStatus::Review,
            HumanStatus::Done,
        ];
        let threads = [None, Some("ui"), Some("api"), Some("ui")];
        let mut tasks: Vec<Arc<Task>> = Vec::new();
        for i in 0..120u64 {
            let scope = if i % 11 == 0 {
                TaskScope::Global
            } else {
                project(&spellings[(i as usize * 5) % spellings.len()])
            };
            let mut task = task_with_thread(
                u128::from(i) + 1,
                statuses[(i as usize * 7) % statuses.len()],
                scope,
                i % 13 == 0,
                1_000 + (i * 37) % 97,
                threads[i as usize % threads.len()],
            );
            task.archived = i % 17 == 0;
            tasks.push(Arc::new(task));
        }
        let archived_projects: BTreeSet<String> = ["/repos/gone".to_string()].into();

        let repos: Vec<Option<String>> = vec![
            None,
            Some(alias.clone()),
            Some(format!("{real}/")),
            Some("/repos/alpha".to_string()),
            Some("/repos/new".to_string()),
            Some("/repos/gone".to_string()),
        ];
        for repo in &repos {
            let repo = repo.as_deref().map(Path::new);
            let identities = PathIdentityCache::default();
            let bucketed = query_projects_index(
                &tasks,
                &archived_projects,
                repo,
                &identities,
                &Placement::default(),
                &EnvFilter::All,
            );
            let identities = PathIdentityCache::default();
            let scanned = reference_projects_index(&tasks, &archived_projects, repo, &identities);
            assert_eq!(bucketed, scanned, "current repo {repo:?}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A board with one task here and one on `vps`, in a project that is on both.
    fn placed() -> (crate::domain::DomainState, EnvId, [Uuid; 2]) {
        let mut state = crate::domain::DomainState::new();
        let vps = EnvId::parse("vps-1").expect("id");
        state.register_environment(&vps, "vps").expect("env");
        state
            .add_checkout("/w/app", Some(&vps), "/srv/app")
            .expect("checkout");
        let ids = ["here", "there"].map(|title| {
            let scope = TaskScope::Project {
                path: "/w/app".into(),
            };
            let origin = crate::domain::ProvenanceOrigin::Manual;
            let id = state.create(title, None, scope, origin, None);
            let id = id.expect("task");
            state.set_status(id, HumanStatus::Started).expect("start");
            id
        });
        state.set_task_env(ids[1], Some(vps.clone())).expect("env");
        (state, vps, ids)
    }

    #[test]
    fn a_machine_shows_the_desk_and_all_tasks_of_the_projects_checked_out_there() {
        let (mut state, vps, [here, there]) = placed();
        let gpu = EnvId::parse("gpu-2").expect("id");
        state.register_environment(&gpu, "gpu").expect("env");
        let mut add = |title: &str, scope| {
            let origin = crate::domain::ProvenanceOrigin::Manual;
            let id = state.create(title, None, scope, origin, None);
            let id = id.expect("task");
            state.set_status(id, HumanStatus::Started).expect("start");
            id
        };
        let desk = add("desk", TaskScope::Global);
        let project = |path: &str| TaskScope::Project { path: path.into() };
        let only_here = add("only here", project("/w/other"));
        // At work on a machine that its project is not known to be on.
        let lent = add("lent", project("/w/other"));
        state.set_task_env(lent, Some(gpu.clone())).expect("env");
        let before = state.clone();
        let placement = Placement::of(&state);
        let shown = |filter: &BoardFilter, lens, viewed: &EnvFilter| {
            let view = query_board_in(
                state.tasks(),
                &BTreeSet::new(),
                None,
                lens,
                false,
                filter,
                &DeskFilter::default(),
                "",
                &placement,
                viewed,
            );
            let ids = view.sections.into_iter().flat_map(|s| s.task_ids);
            let rows = view.projects.into_iter().map(|row| row.path);
            (ids.collect::<BTreeSet<Uuid>>(), rows.collect::<Vec<_>>())
        };
        let all = BoardFilter::default();
        for (viewed, tasks, rows, label) in [
            (
                EnvFilter::All,
                vec![here, there, desk, only_here, lent],
                vec!["/w/app", "/w/other"],
                "all",
            ),
            (
                EnvFilter::Local,
                vec![here, there, desk, only_here, lent],
                vec!["/w/app", "/w/other"],
                "local",
            ),
            (
                EnvFilter::Env(vps.clone()),
                vec![here, there, desk],
                vec!["/w/app"],
                "vps",
            ),
            (
                EnvFilter::Env(gpu),
                vec![desk, lent],
                vec!["/w/other"],
                "gpu",
            ),
        ] {
            let tasks: BTreeSet<Uuid> = tasks.into_iter().collect();
            assert_eq!(shown(&all, BoardLens::Desk, &viewed).0, tasks, "{label}");
            let (_, index) = shown(&all, BoardLens::Projects, &viewed);
            assert_eq!(index, rows, "{label}");
            let app = BoardLens::Project(Path::new("/w/app"));
            let expected = [here, there].into_iter().filter(|id| tasks.contains(id));
            assert_eq!(shown(&all, app, &viewed).0, expected.collect(), "{label}");
        }
        assert_eq!(state.tasks(), before.tasks(), "a view changes no task");

        // It combines with the other filters.
        let scope = project("/w/app");
        let edited = state.edit(there, "there", None, scope, Some("ship".into()));
        edited.expect("thread");
        let ship = BoardFilter::thread(ThreadFilter::Named("ship".into()));
        let view = |viewed: &EnvFilter| {
            let threads = BoardLens::ThreadView("ship");
            let view = |lens| {
                query_board_in(
                    state.tasks(),
                    &BTreeSet::new(),
                    None,
                    lens,
                    false,
                    &ship,
                    &DeskFilter::default(),
                    "",
                    &placement,
                    viewed,
                )
            };
            let ids = |view: QueueView| -> Vec<Uuid> {
                view.sections.into_iter().flat_map(|s| s.task_ids).collect()
            };
            let app = BoardLens::Project(Path::new("/w/app"));
            (ids(view(app)), ids(view(threads)))
        };
        assert_eq!(view(&EnvFilter::Env(vps)), (vec![there], vec![there]));
        let away = EnvId::parse("away-3").expect("id");
        assert_eq!(view(&EnvFilter::Env(away)), (vec![], vec![]));
        assert_eq!(ship.label_on(Some("vps".into())), "#ship vps");
    }

    #[test]
    fn search_finds_the_name_of_the_machine_a_task_is_on() {
        let (state, _, [here, there]) = placed();
        let placement = Placement::of(&state);
        let words = search_words("vps");
        let found = |id| task_matches_in(state.get(id).expect("task"), &words, &placement);
        assert!(found(there) && !found(here));
        assert!(!task_matches(state.get(there).expect("task"), &words));
    }

    #[test]
    fn a_task_that_may_go_to_two_machines_is_under_both_and_found_by_both_names() {
        let (mut state, vps, _) = placed();
        let gpu = EnvId::parse("gpu-2").expect("id");
        state.register_environment(&gpu, "gpu").expect("env");
        let path = crate::scope::remote_project_key(&gpu, "/mnt/train").expect("key");
        let scope = TaskScope::Project { path: path.clone() };
        let origin = crate::domain::ProvenanceOrigin::Manual;
        let task = state.create("train it", None, scope, origin, None);
        let task = task.expect("task");
        let checkout = state.add_checkout(&path, Some(&vps), "/srv/train");
        checkout.expect("checkout");
        let placement = Placement::of(&state);
        let row = state.get(task).expect("task");
        for (one, shows) in [
            (EnvFilter::All, true),
            (EnvFilter::Local, false),
            (EnvFilter::Env(gpu), true),
            (EnvFilter::Env(vps.clone()), true),
        ] {
            assert_eq!(one.shows(row, &placement), shows, "{one:?}");
        }
        for name in ["gpu", "vps"] {
            let words = search_words(name);
            assert!(task_matches_in(row, &words, &placement), "{name}");
        }
        state.set_task_env(task, Some(vps.clone())).expect("env");
        let placement = Placement::of(&state);
        let row = state.get(task).expect("task");
        assert!(EnvFilter::Env(vps).shows(row, &placement));
        assert!(!task_matches_in(row, &search_words("gpu"), &placement));
    }

    #[test]
    fn a_project_on_another_machine_is_listed_once_and_before_its_first_task() {
        let (mut state, vps, _) = placed();
        let key = state.add_neutral_project("Train").expect("project");
        let added = state.add_checkout(&key, Some(&vps), "/srv/train");
        added.expect("checkout");
        let rows = |state: &crate::domain::DomainState, placement: &Placement| -> Vec<String> {
            let view = query_projects_index(
                state.tasks(),
                &state.archived_projects(),
                None,
                &PathIdentityCache::default(),
                placement,
                &EnvFilter::All,
            );
            view.projects.into_iter().map(|row| row.path).collect()
        };
        assert_eq!(rows(&state, &Placement::default()), ["/w/app"]);
        assert_eq!(rows(&state, &Placement::of(&state)), ["/w/app", &key]);
        state.archive_project(&key).expect("archive");
        assert_eq!(rows(&state, &Placement::of(&state)), ["/w/app"]);
    }
}
