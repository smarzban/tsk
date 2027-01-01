//! Board model submodule: `filter_pickers`.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use uuid::Uuid;

use crate::domain::EnvId;
use crate::domain::{
    Assignee, BlockKey, BlockKind, BlockOn, CheckoutMode, HumanStatus, Task, TaskScope,
};
use crate::scope::PathIdentityCache;
use crate::ui::queue::{
    AssigneeFilter, EnvFilter, GroupBy, ProjectFilter, ProjectSort, SortBy, ThreadFilter,
};
use crate::ui::terminal_text;

use super::*;

/// Which searchable list picker is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListPickerKind {
    /// The project board's thread filter (bare `t`).
    ThreadFilter,
    /// The projects index's View selector (bare `v`).
    ProjectsView,
    /// The quick assignee picker (bare `@`, the task-page footer, palette **set assignee**).
    Assignee,
    /// Who an open block or review waits on (`Enter` on the task page's top line, palette
    /// **set waiting on…**).
    WaitingOn,
    /// Explicit dispatch base, including the leading remote-default choice.
    Base,
    /// Where a task's agent works: a worktree, or a branch in the project folder.
    Checkout,
    /// The machine a task runs on, on a board linked to others.
    Env,
    /// The tasks a task runs after: a search box over the tasks, the chosen ones pinned on top.
    After,
    /// The desk's filter (bare `t` on the desk): a threads tab and a projects tab.
    DeskFilter,
    /// The group-by picker (bare `g`).
    GroupBy,
    /// The sort-by picker (bare `s`).
    SortBy,
    /// The Home whose board shows (`shift+H`), where there are several.
    Home,
    /// The Home that a new task is for, asked on the list of all Homes.
    AddTo,
}

/// One choice inside a searchable list picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListPickerOption {
    pub label: String,
    pub count: Option<usize>,
    pub value: ListPickerValue,
}

/// What confirming a list-picker option applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListPickerValue {
    ThreadAll,
    ThreadNamed(String),
    ThreadWithout,
    /// Assignees tab of the project board's Filter picker.
    AssigneeFilterAll,
    AssigneeFilterNamed(String),
    AssigneeFilterUnassigned,
    /// Environments tab of both `t` filters.
    EnvFilterAll,
    EnvFilterLocal,
    EnvFilterOn(EnvId),
    ProjectsOverview,
    ProjectsThread(String),
    ProjectsAssignee(String),
    /// Assign this agent profile or person, or clear the assignee with `None`.
    Assignee(Option<Assignee>),
    /// Wait on this.
    WaitingOn(BlockOn),
    /// The trailing `type a name…` row of the assignee and waiting-on pickers: confirming it
    /// reads the query by the name rule.
    TypedName,
    /// Set this exact branch name, or clear the explicit base with `None`.
    Base(Option<String>),
    /// Work there, or where the settings say with `None`.
    Checkout(Option<CheckoutMode>),
    /// Run on this machine, or wherever the project does with `None`.
    Env(Option<EnvId>),
    /// A task-picker match the target may run after.
    After(AfterKey),
    /// A task the target runs after, pinned on top of the task picker.
    AfterPinned(AfterKey),
    /// Informational row, never a selectable or confirmable value.
    Unavailable,
    DeskProjectAll,
    DeskProjectDesk,
    DeskProject(String),
    Group(GroupBy),
    Sort(SortBy),
    ProjectSort(ProjectSort),
    /// Show the list of all Homes.
    AllHomes,
    /// Show the board of this Home, or add to it.
    Home(Uuid),
}

/// A task that another runs after, as a task keeps it: by its number, or by its id while it has
/// none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterKey {
    Number(u64),
    Id(Uuid),
}

impl AfterKey {
    pub(in crate::ui::board) fn of(task: &Task) -> Self {
        task.number.map_or(Self::Id(task.id), Self::Number)
    }

    /// All of `after` and `after_ids`, as `domain` has them now.
    pub(in crate::ui::board) fn all(
        after: &[u64],
        after_ids: &[Uuid],
        domain: &DomainState,
    ) -> Vec<Self> {
        let numbers = after.iter().copied().map(Self::Number);
        let ids = after_ids.iter().copied().map(Self::Id);
        Self::settled(numbers.chain(ids), domain)
    }

    /// `keys` with the number of each task that got one since it was named by its id, and each
    /// task once. A deleted one stays an id, as it does on a task that runs after it.
    fn settled(keys: impl IntoIterator<Item = Self>, domain: &DomainState) -> Vec<Self> {
        let mut settled = Vec::new();
        for key in keys {
            let key = match key {
                Self::Id(id) => domain
                    .get(id)
                    .filter(|task| !task.soft_deleted)
                    .map_or(key, Self::of),
                Self::Number(_) => key,
            };
            if !settled.contains(&key) {
                settled.push(key);
            }
        }
        settled
    }

    /// The numbers among `all`, and the ids.
    pub(in crate::ui::board) fn apart(all: &[Self]) -> (Vec<u64>, Vec<Uuid>) {
        let (mut numbers, mut ids) = (Vec::new(), Vec::new());
        for prerequisite in all {
            match prerequisite {
                Self::Number(number) => numbers.push(*number),
                Self::Id(id) => ids.push(*id),
            }
        }
        (numbers, ids)
    }
}

/// Whether a task-picker query term names the task called `name` (`202`, `T202`, `L-a3f2`, a
/// prefix of either) or appears in its `text` (its title and project).
pub(super) fn after_term_matches(term: &str, name: &str, text: &str) -> bool {
    let name = name.to_lowercase();
    if name.starts_with("l-") {
        return (term.len() > 1 && name.starts_with(term)) || text.contains(term);
    }
    let number = name.trim_start_matches('t');
    let digits = term.strip_prefix('t').unwrap_or(term);
    (!digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) && number.starts_with(digits))
        || text.contains(term)
}

/// A waiting-on picker row: you as your handle, as in the assignee picker, else the record's
/// own words (`@pi`, `T202`, `coordinator`).
pub(super) fn on_choice_label(on: &BlockOn) -> String {
    match on {
        BlockOn::You => crate::ui::render::assignee_handle(crate::domain::OWNER),
        other => terminal_text(&other.label()),
    }
}

/// What the assignee picker applies to, captured when it opens so a refresh that moves the
/// cursor underneath it can never redirect the assignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::ui::board) struct AssigneePickerTarget {
    pub ids: Vec<Uuid>,
}

/// What the waiting-on picker applies to: each task's open record, captured when it opened, so
/// a record closed or replaced meanwhile refuses instead of moving the new one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::ui::board) struct OnPickerTarget {
    pub records: Vec<(Uuid, BlockKey, BlockKind)>,
}

impl OnPickerTarget {
    /// Task addresses read as tasks only when every target is a block.
    pub(in crate::ui::board) fn kind(&self) -> BlockKind {
        if self
            .records
            .iter()
            .all(|(_, _, kind)| *kind == BlockKind::Blocked)
        {
            BlockKind::Blocked
        } else {
            BlockKind::Review
        }
    }
}

/// The machine an `environments` tab choice looks at.
fn env_filter(value: &ListPickerValue) -> EnvFilter {
    match value {
        ListPickerValue::EnvFilterLocal => EnvFilter::Local,
        ListPickerValue::EnvFilterOn(env) => EnvFilter::Env(env.clone()),
        _ => EnvFilter::All,
    }
}

/// The empty typed row's label in the assignee and waiting-on pickers.
pub(in crate::ui::board) const TYPE_A_NAME: &str = "type a name…";

/// What the branch picker applies to. An edit-ring picker updates only its retained draft;
/// every other picker target is one atomic domain batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::ui::board) struct BasePickerTarget {
    pub ids: Vec<Uuid>,
    pub edit_draft: bool,
    pub(super) request: Uuid,
    pub(super) project: Repository,
    pub(super) current: Option<String>,
    pub(super) selection_pending: bool,
}

/// What the checkout picker applies to, captured when it opened. An edit-ring picker updates only
/// its form's draft; every other target is one atomic, undoable domain batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::ui::board) struct CheckoutPickerTarget {
    pub ids: Vec<Uuid>,
    pub edit_draft: bool,
}

/// What the environment picker applies to, captured when it opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::ui::board) enum EnvPickerTarget {
    /// The open quick-add form's draft.
    Draft,
    Tasks(Vec<Uuid>),
    /// One task whose launch asked which machine it is for, and goes on with the answer. `again`:
    /// it was launched before.
    Launch {
        id: Uuid,
        again: bool,
    },
}

/// What the task picker applies to, captured when it opens. An edit-ring picker updates only
/// its form's draft; every other target is one atomic, undoable domain batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::ui::board) struct AfterPickerTarget {
    pub ids: Vec<Uuid>,
    pub edit_draft: bool,
    /// The card title: `T5 runs after`, `3 tasks run after`, `new task runs after`.
    pub title: String,
    /// The list as it was when the picker opened: what `pinned` is a change to.
    pub opened_with: Vec<AfterKey>,
    /// The chosen tasks, in display order.
    pub pinned: Vec<AfterKey>,
    /// Labels for current links the search never offers (a done or archived prerequisite),
    /// so they still show pinned and can be removed.
    pub unlisted: Vec<(AfterKey, String)>,
}

impl AfterPickerTarget {
    /// `after` and `after_ids` with what the user pinned added and what they unpinned left out.
    /// Another writer may have changed the list under the open picker, which does not show it.
    /// Home may have numbered a task as well: all is compared as `domain` has it now.
    pub fn applied_to(
        &self,
        after: &[u64],
        after_ids: &[Uuid],
        domain: &DomainState,
    ) -> Vec<AfterKey> {
        let current = AfterKey::all(after, after_ids, domain);
        let opened_with = AfterKey::settled(self.opened_with.iter().copied(), domain);
        let pinned = self.pinned_now(domain);
        let kept = current
            .iter()
            .filter(|key| pinned.contains(key) || !opened_with.contains(key));
        let added = pinned
            .iter()
            .filter(|key| !opened_with.contains(key) && !current.contains(key));
        kept.chain(added).copied().collect()
    }

    /// The chosen tasks, as `domain` has them now.
    pub fn pinned_now(&self, domain: &DomainState) -> Vec<AfterKey> {
        AfterKey::settled(self.pinned.iter().copied(), domain)
    }
}

/// An open searchable list picker (thread filter / projects view / assignee / base / after).
/// Session-only.
#[derive(Debug, Clone)]
pub(in crate::ui::board) struct ListPickerState {
    pub kind: ListPickerKind,
    /// The desk filter's active tab; unused by single-list pickers.
    pub tab: FilterTab,
    pub options: Vec<ListPickerOption>,
    pub selected: usize,
    pub query: String,
    pub assignee_target: Option<AssigneePickerTarget>,
    pub on_target: Option<OnPickerTarget>,
    pub base_target: Option<BasePickerTarget>,
    pub after_target: Option<AfterPickerTarget>,
    pub env_target: Option<EnvPickerTarget>,
    pub checkout_target: Option<CheckoutPickerTarget>,
    /// Source index of the option the board currently applies (painted `✓`).
    pub active: Option<usize>,
    /// The tabbed filter pickers keep the inactive tab here; `None` for single lists.
    pub tabs: Option<ListPickerTabs>,
}

/// The other tabs of a tabbed list picker, in the order `Tab` gets to them.
#[derive(Debug, Clone)]
pub(in crate::ui::board) struct ListPickerTabs {
    pub active_tab: FilterTab,
    pub others: Vec<ListPickerTab>,
}

/// One tab that does not show.
#[derive(Debug, Clone)]
pub(in crate::ui::board) struct ListPickerTab {
    pub tab: FilterTab,
    pub options: Vec<ListPickerOption>,
    pub active: Option<usize>,
}

/// Whether two options stand for one choice. A project goes by any spelling of its path.
fn same_choice(a: &ListPickerValue, b: &ListPickerValue, identities: &PathIdentityCache) -> bool {
    match (a, b) {
        (ListPickerValue::DeskProject(a), ListPickerValue::DeskProject(b)) => {
            identities.equivalent(a, b)
        }
        _ => a == b,
    }
}

impl BoardModel {
    /// The searchable list picker is open (thread filter / projects View).
    pub fn list_picker_open(&self) -> bool {
        self.ui.picker.is_some()
    }

    /// The open list picker's kind, when one is open.
    pub fn list_picker_kind(&self) -> Option<ListPickerKind> {
        self.ui.picker_state().map(|picker| picker.kind)
    }

    pub fn list_picker_query(&self) -> Option<&str> {
        self.ui.picker_state().map(|picker| picker.query.as_str())
    }

    /// Open the project board's tabbed Filter picker (bare `t`): the threads tab first,
    /// then `@assignees`, then the environments of a board that has any. Each tab marks its
    /// active choice.
    pub(in crate::ui::board) fn open_thread_filter_picker(&mut self) {
        let BoardLocation::Project(path) = &self.board_location else {
            return;
        };
        let scope = path.to_string_lossy().into_owned();
        let identities = PathIdentityCache::default();
        let in_project = |task: &Task| matches!(&task.scope, TaskScope::Project { path } if identities.equivalent(path, &scope));
        let mut threads: BTreeMap<String, usize> = BTreeMap::new();
        let mut assignees: BTreeMap<String, usize> = BTreeMap::new();
        let mut unthreaded = 0usize;
        let mut unassigned = 0usize;
        let mut open = 0usize;
        let archived = self.archived_projects();
        for task in self.snapshot.tasks() {
            if task.soft_deleted
                || task.status == HumanStatus::Done
                || archived.hides(task)
                || !in_project(task)
            {
                continue;
            }
            open += 1;
            match task.thread.as_deref() {
                Some(name) => *threads.entry(name.to_ascii_lowercase()).or_default() += 1,
                None => unthreaded += 1,
            }
            match task.assignee.as_deref() {
                Some(name) => *assignees.entry(name.to_ascii_lowercase()).or_default() += 1,
                None => unassigned += 1,
            }
        }
        let mut options = vec![ListPickerOption {
            label: "all".to_string(),
            count: Some(open),
            value: ListPickerValue::ThreadAll,
        }];
        let mut named: Vec<(String, usize)> = threads.into_iter().collect();
        named.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        options.extend(named.into_iter().map(|(name, count)| ListPickerOption {
            label: format!("#{name}"),
            count: Some(count),
            value: ListPickerValue::ThreadNamed(name),
        }));
        options.push(ListPickerOption {
            label: "Without a thread".to_string(),
            count: Some(unthreaded),
            value: ListPickerValue::ThreadWithout,
        });
        let thread_active = options.iter().position(|option| match &option.value {
            ListPickerValue::ThreadAll => self.filter.thread == ThreadFilter::All,
            ListPickerValue::ThreadNamed(name) => {
                self.filter.thread == ThreadFilter::Named(name.clone())
            }
            ListPickerValue::ThreadWithout => self.filter.thread == ThreadFilter::Without,
            _ => false,
        });

        let mut assignee_options = vec![ListPickerOption {
            label: "all".to_string(),
            count: Some(open),
            value: ListPickerValue::AssigneeFilterAll,
        }];
        assignee_options.extend(self.assignee_view_names(&mut assignees).into_iter().map(
            |(name, count)| ListPickerOption {
                label: crate::ui::render::assignee_handle(&name),
                count: Some(count),
                value: ListPickerValue::AssigneeFilterNamed(name),
            },
        ));
        assignee_options.push(ListPickerOption {
            label: "unassigned".to_string(),
            count: Some(unassigned),
            value: ListPickerValue::AssigneeFilterUnassigned,
        });
        let assignee_active = assignee_options
            .iter()
            .position(|option| match &option.value {
                ListPickerValue::AssigneeFilterAll => self.filter.assignee == AssigneeFilter::All,
                ListPickerValue::AssigneeFilterNamed(name) => {
                    self.filter.assignee == AssigneeFilter::Named(name.clone())
                }
                ListPickerValue::AssigneeFilterUnassigned => {
                    self.filter.assignee == AssigneeFilter::Unassigned
                }
                _ => false,
            });
        let mut others = vec![ListPickerTab {
            tab: FilterTab::Assignees,
            options: assignee_options,
            active: assignee_active,
        }];
        if !self.filter_envs().is_empty() {
            let (options, active) = self.env_filter_options(in_project);
            others.push(ListPickerTab {
                tab: FilterTab::Environments,
                options,
                active,
            });
        }
        let tabs = ListPickerTabs {
            active_tab: FilterTab::Threads,
            others,
        };
        self.ui.open_picker(
            ListPickerState {
                kind: ListPickerKind::ThreadFilter,
                tab: FilterTab::Threads,
                options,
                selected: thread_active.unwrap_or(0),
                query: String::new(),
                assignee_target: None,
                on_target: None,
                base_target: None,
                after_target: None,
                env_target: None,
                checkout_target: None,
                active: thread_active,
                tabs: Some(tabs),
            },
            PickerReturn::Board,
        );
    }

    /// The assignee names a filter tab lists: you first when any task in view is yours, then
    /// every defined profile in `config.toml` order, then the other names on tasks (people,
    /// and profiles since removed; sorted). `counts` holds the lowercased assignee counts of
    /// the tasks in view; profiles without tasks count zero.
    fn assignee_view_names(&self, counts: &mut BTreeMap<String, usize>) -> Vec<(String, usize)> {
        let mut names: Vec<(String, usize)> = counts
            .remove(crate::domain::OWNER)
            .map(|count| (crate::domain::OWNER.to_string(), count))
            .into_iter()
            .collect();
        names.extend(self.agent_names.iter().map(|name| {
            let count = counts.remove(&name.to_ascii_lowercase()).unwrap_or(0);
            (name.clone(), count)
        }));
        names.extend(std::mem::take(counts));
        names
    }

    /// Open the projects index's tabbed View picker (bare `v`): `Overview` and the
    /// cross-project threads, then one `@name` view per assignee, then the environments of a
    /// board that has any. One view applies at a time, so only one of the first two tabs
    /// carries the active mark.
    pub(in crate::ui::board) fn open_projects_view_picker(&mut self) {
        if !matches!(self.board_location, BoardLocation::Projects) {
            return;
        }
        let mut threads: BTreeMap<String, usize> = BTreeMap::new();
        let mut assignees: BTreeMap<String, usize> = BTreeMap::new();
        let archived = self.archived_projects();
        for task in self.snapshot.tasks() {
            if task.soft_deleted || task.status == HumanStatus::Done || archived.hides(task) {
                continue;
            }
            if let Some(name) = task.thread.as_deref() {
                *threads.entry(name.to_ascii_lowercase()).or_default() += 1;
            }
            if let Some(name) = task.assignee.as_deref() {
                *assignees.entry(name.to_ascii_lowercase()).or_default() += 1;
            }
        }
        let mut options = vec![ListPickerOption {
            label: "Overview".to_string(),
            count: None,
            value: ListPickerValue::ProjectsOverview,
        }];
        let mut named: Vec<(String, usize)> = threads.into_iter().collect();
        named.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        options.extend(named.into_iter().map(|(name, count)| ListPickerOption {
            label: format!("#{name}"),
            count: Some(count),
            value: ListPickerValue::ProjectsThread(name),
        }));
        let assignee_options: Vec<ListPickerOption> = self
            .assignee_view_names(&mut assignees)
            .into_iter()
            .map(|(name, count)| ListPickerOption {
                label: crate::ui::render::assignee_handle(&name),
                count: Some(count),
                value: ListPickerValue::ProjectsAssignee(name),
            })
            .collect();
        let active_in = |options: &[ListPickerOption]| {
            options
                .iter()
                .position(|option| match (&option.value, &self.projects_view) {
                    (ListPickerValue::ProjectsOverview, ProjectsView::Overview) => true,
                    (ListPickerValue::ProjectsThread(name), ProjectsView::Thread(active))
                    | (ListPickerValue::ProjectsAssignee(name), ProjectsView::Assignee(active)) => {
                        name == active
                    }
                    _ => false,
                })
        };
        let thread_active = active_in(&options);
        let assignee_active = active_in(&assignee_options);
        // An `@name` view reopens on its own tab, so Enter right away keeps it.
        let (tab, options, active, other) =
            if matches!(self.projects_view, ProjectsView::Assignee(_)) {
                (
                    FilterTab::Assignees,
                    assignee_options,
                    assignee_active,
                    [ListPickerTab {
                        tab: FilterTab::Threads,
                        options,
                        active: thread_active,
                    }],
                )
            } else {
                (
                    FilterTab::Threads,
                    options,
                    thread_active,
                    [ListPickerTab {
                        tab: FilterTab::Assignees,
                        options: assignee_options,
                        active: assignee_active,
                    }],
                )
            };
        let mut others = Vec::from(other);
        if !self.filter_envs().is_empty() {
            let (options, active) = self.env_filter_options(|_| true);
            let machines = ListPickerTab {
                tab: FilterTab::Environments,
                options,
                active,
            };
            // Last of the three, whichever the ring begins with.
            let at = usize::from(tab == FilterTab::Threads);
            others.insert(at, machines);
        }
        self.ui.open_picker(
            ListPickerState {
                kind: ListPickerKind::ProjectsView,
                tab: FilterTab::Threads,
                options,
                selected: active.unwrap_or(0),
                query: String::new(),
                assignee_target: None,
                on_target: None,
                base_target: None,
                after_target: None,
                env_target: None,
                checkout_target: None,
                active,
                tabs: Some(ListPickerTabs {
                    active_tab: tab,
                    others,
                }),
            },
            PickerReturn::Board,
        );
    }

    /// Open the desk's filter picker (bare `t` on the desk) on `tab`.
    pub(in crate::ui::board) fn open_desk_filter_picker(&mut self, tab: FilterTab) {
        if !matches!(self.board_location, BoardLocation::Desk) {
            return;
        }
        let identities = PathIdentityCache::default();
        let archived = self.archived_projects();
        // Each tab counts only what it lists: an open picker is built again with every change.
        let tasks = self.snapshot.tasks().iter().filter(|task| {
            !(task.soft_deleted || task.status == HumanStatus::Done || archived.hides(task))
        });
        let mut open = 0usize;
        let options = match tab {
            FilterTab::Assignees => {
                let mut assignees: BTreeMap<String, usize> = BTreeMap::new();
                let mut unassigned = 0usize;
                for task in tasks {
                    open += 1;
                    match task.assignee.as_deref() {
                        Some(name) => {
                            *assignees.entry(name.to_ascii_lowercase()).or_default() += 1;
                        }
                        None => unassigned += 1,
                    }
                }
                let mut options = vec![ListPickerOption {
                    label: "All assignees".to_string(),
                    count: Some(open),
                    value: ListPickerValue::AssigneeFilterAll,
                }];
                options.extend(self.assignee_view_names(&mut assignees).into_iter().map(
                    |(name, count)| ListPickerOption {
                        label: crate::ui::render::assignee_handle(&name),
                        count: Some(count),
                        value: ListPickerValue::AssigneeFilterNamed(name),
                    },
                ));
                options.push(ListPickerOption {
                    label: "unassigned".to_string(),
                    count: Some(unassigned),
                    value: ListPickerValue::AssigneeFilterUnassigned,
                });
                options
            }
            FilterTab::Threads => {
                let mut threads: BTreeMap<String, usize> = BTreeMap::new();
                let mut unthreaded = 0usize;
                for task in tasks {
                    open += 1;
                    match task.thread.as_deref() {
                        Some(name) => *threads.entry(name.to_ascii_lowercase()).or_default() += 1,
                        None => unthreaded += 1,
                    }
                }
                let mut options = vec![ListPickerOption {
                    label: "All threads".to_string(),
                    count: Some(open),
                    value: ListPickerValue::ThreadAll,
                }];
                let mut named: Vec<(String, usize)> = threads.into_iter().collect();
                named.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                options.extend(named.into_iter().map(|(name, count)| ListPickerOption {
                    label: format!("#{name}"),
                    count: Some(count),
                    value: ListPickerValue::ThreadNamed(name),
                }));
                options.push(ListPickerOption {
                    label: "Without a thread".to_string(),
                    count: Some(unthreaded),
                    value: ListPickerValue::ThreadWithout,
                });
                options
            }
            FilterTab::Projects => {
                // By what a path is, under the spelling its first task has.
                let mut projects: HashMap<String, (&str, usize)> = HashMap::new();
                let mut desk = 0usize;
                for task in tasks {
                    open += 1;
                    match &task.scope {
                        TaskScope::Project { path } => {
                            let project = projects.entry(identities.identity_key(path));
                            project.or_insert((path, 0)).1 += 1;
                        }
                        TaskScope::Global => desk += 1,
                    }
                }
                let mut options = vec![
                    ListPickerOption {
                        label: "All projects".to_string(),
                        count: Some(open),
                        value: ListPickerValue::DeskProjectAll,
                    },
                    ListPickerOption {
                        label: "desk".to_string(),
                        count: Some(desk),
                        value: ListPickerValue::DeskProjectDesk,
                    },
                ];
                let names = self.project_names();
                let mut named: Vec<(&str, usize)> = projects.into_values().collect();
                named.sort_by(|a, b| {
                    names
                        .name(a.0)
                        .cmp(names.name(b.0))
                        .then_with(|| a.0.cmp(b.0))
                });
                options.extend(named.into_iter().map(|(path, count)| ListPickerOption {
                    label: project_option_label(Path::new(path), &names),
                    count: Some(count),
                    value: ListPickerValue::DeskProject(path.to_string()),
                }));
                options
            }
            FilterTab::Environments => self.env_filter_options(|_| true).0,
        };
        let filter = &self.desk_filter;
        let selected = options
            .iter()
            .position(|option| match &option.value {
                ListPickerValue::ThreadAll => filter.thread == ThreadFilter::All,
                ListPickerValue::ThreadNamed(name) => {
                    filter.thread == ThreadFilter::Named(name.clone())
                }
                ListPickerValue::ThreadWithout => filter.thread == ThreadFilter::Without,
                ListPickerValue::DeskProjectAll => filter.project == ProjectFilter::All,
                ListPickerValue::DeskProjectDesk => filter.project == ProjectFilter::Desk,
                ListPickerValue::DeskProject(path) => {
                    matches!(&filter.project, ProjectFilter::Named(active) if identities.equivalent(active, path))
                }
                ListPickerValue::AssigneeFilterAll => filter.assignee == AssigneeFilter::All,
                ListPickerValue::AssigneeFilterNamed(name) => {
                    filter.assignee == AssigneeFilter::Named(name.clone())
                }
                ListPickerValue::AssigneeFilterUnassigned => {
                    filter.assignee == AssigneeFilter::Unassigned
                }
                ListPickerValue::EnvFilterAll
                | ListPickerValue::EnvFilterLocal
                | ListPickerValue::EnvFilterOn(_) => env_filter(&option.value) == self.viewed,
                _ => false,
            })
            .unwrap_or(0);
        self.ui.open_picker(
            ListPickerState {
                kind: ListPickerKind::DeskFilter,
                tab,
                options,
                selected,
                query: String::new(),
                assignee_target: None,
                on_target: None,
                base_target: None,
                after_target: None,
                env_target: None,
                checkout_target: None,
                active: Some(selected),
                tabs: None,
            },
            PickerReturn::Board,
        );
    }

    /// Take an open filter picker along with the board: the choices it lists come and go with
    /// the tasks and the links. Its query stays, and the cursor stays on its choice. A tab that
    /// is gone gives way to the first one.
    pub(in crate::ui::board) fn refresh_filter_picker(&mut self) {
        let (Some(kind), Some(tab)) = (self.list_picker_kind(), self.list_picker_tab()) else {
            return;
        };
        let query = self.list_picker_query().unwrap_or_default().to_string();
        let position = self.list_picker_selected();
        let choice = self.selected_list_picker_option();
        let gone = tab == FilterTab::Environments && self.filter_envs().is_empty();
        let shown = if gone { FilterTab::Threads } else { tab };
        match kind {
            ListPickerKind::DeskFilter => self.open_desk_filter_picker(shown),
            ListPickerKind::ThreadFilter => self.open_thread_filter_picker(),
            ListPickerKind::ProjectsView => self.open_projects_view_picker(),
            _ => return,
        }
        self.switch_list_picker_tab(Some(shown), true);
        if gone {
            return;
        }
        if let Some(picker) = self.ui.picker_state_mut() {
            picker.query = query;
        }
        let visible = self.visible_list_picker_options();
        let identities = PathIdentityCache::default();
        let kept = choice.and_then(|(_, choice)| {
            let mut options = visible.iter().map(|(_, option)| &option.value);
            options.position(|value| same_choice(value, &choice.value, &identities))
        });
        let selected = kept.unwrap_or(position.min(visible.len().saturating_sub(1)));
        if let Some(picker) = self.ui.picker_state_mut() {
            picker.selected = selected;
        }
    }

    /// The `environments` tab of a filter picker: every machine with the open tasks it would
    /// show among those `counted` takes, and the row of the choice in force.
    fn env_filter_options(
        &self,
        counted: impl Fn(&Task) -> bool,
    ) -> (Vec<ListPickerOption>, Option<usize>) {
        let placement = self.snapshot.placement();
        let paint = self.env_paint();
        let archived = self.archived_projects();
        let mut choices = vec![
            (
                "all".to_string(),
                ListPickerValue::EnvFilterAll,
                EnvFilter::All,
                0,
            ),
            (
                terminal_text(paint.links.own()),
                ListPickerValue::EnvFilterLocal,
                EnvFilter::Local,
                0,
            ),
        ];
        choices.extend(self.filter_envs().into_iter().map(|env| {
            let label = terminal_text(&paint.label(env));
            let value = ListPickerValue::EnvFilterOn(env.clone());
            (label, value, EnvFilter::Env(env.clone()), 0)
        }));
        for task in self.snapshot.tasks() {
            if task.soft_deleted
                || task.status == HumanStatus::Done
                || archived.hides(task)
                || !counted(task)
            {
                continue;
            }
            for (.., machine, count) in &mut choices {
                *count += usize::from(machine.shows(task, placement));
            }
        }
        let active = choices
            .iter()
            .position(|(.., machine, _)| *machine == self.viewed);
        let options = choices.into_iter();
        let options = options
            .map(|(label, value, _, count)| ListPickerOption {
                label,
                count: Some(count),
                value,
            })
            .collect();
        (options, active)
    }

    /// Show one of the desk filter picker's `threads · projects · @assignees` tabs, or step
    /// to the next (`forward`) or previous one when `tab` is `None`, wrapping.
    pub(in crate::ui::board) fn switch_desk_filter_tab(
        &mut self,
        tab: Option<FilterTab>,
        forward: bool,
    ) {
        let Some(picker) = self.ui.picker_state() else {
            return;
        };
        if picker.kind != ListPickerKind::DeskFilter {
            return;
        }
        let order = self.list_picker_tabs();
        let next = tab.unwrap_or_else(|| {
            let at = order.iter().position(|tab| *tab == picker.tab).unwrap_or(0);
            let step = if forward { 1 } else { order.len() - 1 };
            order[(at + step) % order.len()]
        });
        self.open_desk_filter_picker(next);
    }

    /// Open the checkout picker with `current` under the cursor: what clears the choice first.
    pub(in crate::ui::board) fn open_checkout_picker(
        &mut self,
        target: CheckoutPickerTarget,
        current: Option<CheckoutMode>,
    ) {
        let option = |checkout: Option<CheckoutMode>| ListPickerOption {
            label: match checkout {
                None => "default (config.toml)",
                Some(CheckoutMode::Worktree) => "worktree",
                Some(CheckoutMode::Branch) => "branch in the project folder",
            }
            .to_string(),
            count: None,
            value: ListPickerValue::Checkout(checkout),
        };
        let choices = CheckoutMode::ALL.map(Some);
        let options: Vec<_> = [None].into_iter().chain(choices).map(option).collect();
        let selected = options
            .iter()
            .position(|option| option.value == ListPickerValue::Checkout(current))
            .unwrap_or(0);
        self.ui.open_picker(
            ListPickerState {
                kind: ListPickerKind::Checkout,
                tab: FilterTab::Threads,
                options,
                selected,
                query: String::new(),
                assignee_target: None,
                on_target: None,
                base_target: None,
                after_target: None,
                env_target: None,
                checkout_target: Some(target),
                active: None,
                tabs: None,
            },
            PickerReturn::Beneath,
        );
    }

    /// Open the group-by picker (bare `g`) on any task board.
    pub(in crate::ui::board) fn open_group_picker(&mut self) {
        if self.projects_overview() {
            return;
        }
        let current = self.layout().group;
        let options: Vec<ListPickerOption> = self
            .group_choices()
            .into_iter()
            .map(|group| ListPickerOption {
                label: group.word().to_string(),
                count: None,
                value: ListPickerValue::Group(group),
            })
            .collect();
        let selected = options
            .iter()
            .position(|option| option.value == ListPickerValue::Group(current))
            .unwrap_or(0);
        self.ui.open_picker(
            ListPickerState {
                kind: ListPickerKind::GroupBy,
                tab: FilterTab::Threads,
                options,
                selected,
                query: String::new(),
                assignee_target: None,
                on_target: None,
                base_target: None,
                after_target: None,
                env_target: None,
                checkout_target: None,
                active: Some(selected),
                tabs: None,
            },
            PickerReturn::Board,
        );
    }

    /// Open the sort-by picker (bare `s`) on any task board, or the project orders on the
    /// Projects view.
    pub(in crate::ui::board) fn open_sort_picker(&mut self) {
        let (options, current): (Vec<ListPickerOption>, ListPickerValue) =
            if self.projects_overview() {
                let options = ProjectSort::ALL
                    .into_iter()
                    .map(|sort| ListPickerOption {
                        label: sort.label().to_string(),
                        count: None,
                        value: ListPickerValue::ProjectSort(sort),
                    })
                    .collect();
                (options, ListPickerValue::ProjectSort(self.project_sort))
            } else {
                let options = self
                    .sort_choices()
                    .into_iter()
                    .map(|sort| ListPickerOption {
                        label: sort.word().to_string(),
                        count: None,
                        value: ListPickerValue::Sort(sort),
                    })
                    .collect();
                (options, ListPickerValue::Sort(self.layout().sort))
            };
        let selected = options
            .iter()
            .position(|option| option.value == current)
            .unwrap_or(0);
        self.ui.open_picker(
            ListPickerState {
                kind: ListPickerKind::SortBy,
                tab: FilterTab::Threads,
                options,
                selected,
                query: String::new(),
                assignee_target: None,
                on_target: None,
                base_target: None,
                after_target: None,
                env_target: None,
                checkout_target: None,
                active: Some(selected),
                tabs: None,
            },
            PickerReturn::Board,
        );
    }

    /// The open list picker's tab: the desk filter's `threads · projects`, or the project
    /// Filter / View picker's `threads · @assignees`. `None` for an untabbed picker.
    pub fn list_picker_tab(&self) -> Option<FilterTab> {
        let picker = self.ui.picker_state()?;
        if picker.kind == ListPickerKind::DeskFilter {
            return Some(picker.tab);
        }
        picker.tabs.as_ref().map(|tabs| tabs.active_tab)
    }

    /// The open list picker's tabs as they are painted; empty for an untabbed one.
    pub(in crate::ui::board) fn list_picker_tabs(&self) -> &'static [FilterTab] {
        const DESK: [FilterTab; 4] = [
            FilterTab::Threads,
            FilterTab::Projects,
            FilterTab::Assignees,
            FilterTab::Environments,
        ];
        const BOARD: [FilterTab; 3] = [
            FilterTab::Threads,
            FilterTab::Assignees,
            FilterTab::Environments,
        ];
        match self.ui.picker_state() {
            Some(picker) if picker.kind == ListPickerKind::DeskFilter => {
                &DESK[..DESK.len() - usize::from(self.filter_envs().is_empty())]
            }
            Some(ListPickerState {
                tabs: Some(tabs), ..
            }) => &BOARD[..=tabs.others.len()],
            _ => &[],
        }
    }

    /// Source index of the option the board currently applies in the open picker's tab.
    pub fn list_picker_active(&self) -> Option<usize> {
        self.ui.picker_state().and_then(|picker| picker.active)
    }

    /// Show `target` in a tabbed picker, or step to the next (`forward`) or previous tab when
    /// `None`, wrapping. The query
    /// clears and the cursor lands on that tab's active choice. Returns false for an
    /// untabbed picker.
    pub(in crate::ui::board) fn switch_list_picker_tab(
        &mut self,
        target: Option<FilterTab>,
        forward: bool,
    ) -> bool {
        if self
            .ui
            .picker_state()
            .is_some_and(|picker| picker.kind == ListPickerKind::DeskFilter)
        {
            self.switch_desk_filter_tab(target, forward);
            return true;
        }
        let Some(picker) = self.ui.picker_state_mut() else {
            return false;
        };
        let Some(tabs) = picker.tabs.as_mut() else {
            return false;
        };
        let next = match target {
            Some(tab) => tabs.others.iter().position(|other| other.tab == tab),
            None if forward => Some(0),
            None => tabs.others.len().checked_sub(1),
        };
        let Some(next) = next.filter(|next| *next < tabs.others.len()) else {
            return true;
        };
        // The tabs are a ring: what is before the next one comes after it from here on.
        let shown = ListPickerTab {
            tab: tabs.active_tab,
            options: std::mem::take(&mut picker.options),
            active: picker.active,
        };
        let mut others = tabs.others.split_off(next + 1);
        let shows = tabs.others.pop().expect("the next tab");
        others.push(shown);
        others.append(&mut tabs.others);
        tabs.others = others;
        (tabs.active_tab, picker.options, picker.active) = (shows.tab, shows.options, shows.active);
        picker.query.clear();
        picker.selected = picker.active.unwrap_or(0);
        true
    }

    /// Options the open picker shows after its search query, as (source index, option).
    ///
    /// The typed row of the assignee and waiting-on pickers stays under any query and paints
    /// what Enter would apply (`@dana`, `T202`), unless a listed row already offers it.
    pub fn visible_list_picker_options(&self) -> Vec<(usize, ListPickerOption)> {
        let Some(picker) = self.ui.picker_state() else {
            return Vec::new();
        };
        if picker.kind == ListPickerKind::After {
            return self.after_picker_rows();
        }
        let query = picker.query.trim().to_ascii_lowercase();
        let typed = self.typed_picker_value();
        let mut visible: Vec<_> = picker
            .options
            .iter()
            .enumerate()
            .filter(|(_, option)| {
                option.value == ListPickerValue::Unavailable
                    || option.value == ListPickerValue::TypedName
                    || query.is_empty()
                    || option.label.to_ascii_lowercase().contains(&query)
            })
            .map(|(index, option)| (index, option.clone()))
            .collect();
        let listed = |value: &ListPickerValue| {
            visible
                .iter()
                .any(|(_, option): &(usize, ListPickerOption)| option.value == *value)
        };
        let typed_label = match &typed {
            Some(Ok(value)) if listed(value) => None,
            Some(Ok(ListPickerValue::Assignee(Some(assignee)))) => {
                Some(Some(crate::ui::render::assignee_handle(&assignee.name)))
            }
            Some(Ok(ListPickerValue::WaitingOn(on))) => Some(Some(on_choice_label(on))),
            Some(_) => Some(Some(terminal_text(picker.query.trim()))),
            None => Some(None),
        };
        match typed_label {
            None => visible.retain(|(_, option)| option.value != ListPickerValue::TypedName),
            Some(Some(label)) => {
                for (_, option) in &mut visible {
                    if option.value == ListPickerValue::TypedName {
                        option.label = label.clone();
                    }
                }
            }
            Some(None) => {}
        }
        // With only a loading/error row matching, retain the real default choice rather than
        // putting a highlight on an informational row.
        if picker.kind == ListPickerKind::Base
            && !visible
                .iter()
                .any(|(_, option)| option.value != ListPickerValue::Unavailable)
        {
            if let Some(option) = picker.options.first() {
                visible.insert(0, (0, option.clone()));
            }
        }
        visible
    }

    /// The picker row the cursor rests on, in the visible (filtered) order.
    pub fn list_picker_selected(&self) -> usize {
        self.ui
            .picker_state()
            .map(|picker| picker.selected)
            .unwrap_or(0)
    }

    pub fn selected_list_picker_option(&self) -> Option<(usize, ListPickerOption)> {
        self.visible_list_picker_options()
            .into_iter()
            .nth(self.list_picker_selected())
            .filter(|(_, option)| option.value != ListPickerValue::Unavailable)
    }

    pub(in crate::ui::board) fn select_list_picker_option(&mut self, index: usize) -> bool {
        if self
            .visible_list_picker_options()
            .get(index)
            .is_none_or(|(_, option)| option.value == ListPickerValue::Unavailable)
        {
            return false;
        }
        if let Some(picker) = self.ui.picker_state_mut() {
            picker.selected = index;
            if let Some(target) = picker.base_target.as_mut() {
                target.selection_pending = false;
            }
        }
        true
    }

    pub(in crate::ui::board) fn move_list_picker(&mut self, forward: bool) {
        let visible = self.visible_list_picker_options();
        let len = visible.len();
        if let Some(picker) = self.ui.picker_state_mut() {
            if let Some(target) = picker.base_target.as_mut() {
                target.selection_pending = false;
            }
            // The list may have become shorter under the cursor.
            picker.selected = picker.selected.min(len.saturating_sub(1));
            for _ in 0..len {
                picker.selected = if forward {
                    (picker.selected + 1) % len
                } else {
                    picker.selected.checked_sub(1).unwrap_or(len - 1)
                };
                if visible[picker.selected].1.value != ListPickerValue::Unavailable {
                    break;
                }
            }
        }
    }

    pub(in crate::ui::board) fn list_picker_query_insert(&mut self, character: char) {
        self.list_picker_query_insert_text(&character.to_string());
    }

    pub(in crate::ui::board) fn list_picker_query_backspace(&mut self) {
        if let Some(picker) = self.ui.picker_state_mut() {
            picker.query.pop();
            picker.selected = 0;
            if let Some(target) = picker.base_target.as_mut() {
                target.selection_pending = false;
            }
        }
        self.reseat_after_query();
    }

    pub(in crate::ui::board) fn list_picker_query_delete_word(&mut self) {
        if let Some(picker) = self.ui.picker_state_mut() {
            crate::ui::edit::delete_last_word(&mut picker.query);
            picker.selected = 0;
        }
        self.reseat_after_query();
    }

    pub(in crate::ui::board) fn list_picker_query_insert_text(&mut self, text: &str) {
        if let Some(picker) = self.ui.picker_state_mut() {
            picker.query.push_str(text);
            picker.selected = 0;
            if let Some(target) = picker.base_target.as_mut() {
                target.selection_pending = false;
            }
        }
        self.reseat_after_query();
    }

    /// A task-picker query change lands the cursor on the first match, past the pinned rows.
    fn reseat_after_query(&mut self) {
        if self.list_picker_kind() == Some(ListPickerKind::After) {
            self.reseat_after_cursor();
        }
    }

    /// Confirm the highlighted picker option: apply its value, close the picker, and
    /// report what was applied so the reducer can reanchor. `None` leaves the picker open
    /// (no visible option, a kind/value mismatch, or a filter the board no longer has).
    pub(in crate::ui::board) fn confirm_list_picker(&mut self) -> Option<ListPickerValue> {
        let (_, option) = self.selected_list_picker_option()?;
        let value = option.value.clone();
        // A filter nothing lists any more could not be seen, nor taken off again.
        self.refresh_filter_picker();
        let (_, now) = self.selected_list_picker_option()?;
        if !same_choice(&now.value, &value, &PathIdentityCache::default()) {
            return None;
        }
        let kind = self.ui.picker_state()?.kind;
        let applied = match (kind, &value) {
            (ListPickerKind::ThreadFilter, ListPickerValue::ThreadAll) => {
                self.filter.thread = ThreadFilter::All;
                true
            }
            (ListPickerKind::ThreadFilter, ListPickerValue::ThreadNamed(name)) => {
                self.filter.thread = ThreadFilter::Named(name.clone());
                true
            }
            (ListPickerKind::ThreadFilter, ListPickerValue::ThreadWithout) => {
                self.filter.thread = ThreadFilter::Without;
                true
            }
            (ListPickerKind::ThreadFilter, ListPickerValue::AssigneeFilterAll) => {
                self.filter.assignee = AssigneeFilter::All;
                true
            }
            (ListPickerKind::ThreadFilter, ListPickerValue::AssigneeFilterNamed(name)) => {
                self.filter.assignee = AssigneeFilter::Named(name.clone());
                true
            }
            (ListPickerKind::ThreadFilter, ListPickerValue::AssigneeFilterUnassigned) => {
                self.filter.assignee = AssigneeFilter::Unassigned;
                true
            }
            (
                ListPickerKind::ThreadFilter
                | ListPickerKind::DeskFilter
                | ListPickerKind::ProjectsView,
                ListPickerValue::EnvFilterAll
                | ListPickerValue::EnvFilterLocal
                | ListPickerValue::EnvFilterOn(_),
            ) => {
                self.view_machine(env_filter(&value));
                self.projects_selected = 0;
                true
            }
            (ListPickerKind::ProjectsView, ListPickerValue::ProjectsOverview) => {
                self.projects_view = ProjectsView::Overview;
                self.search_query.clear();
                self.search_pinned = false;
                self.projects_selected = 0;
                true
            }
            (ListPickerKind::ProjectsView, ListPickerValue::ProjectsThread(name)) => {
                self.projects_view = ProjectsView::Thread(name.clone());
                self.search_query.clear();
                self.search_pinned = false;
                self.projects_selected = 0;
                true
            }
            (ListPickerKind::ProjectsView, ListPickerValue::ProjectsAssignee(name)) => {
                self.projects_view = ProjectsView::Assignee(name.clone());
                self.search_query.clear();
                self.search_pinned = false;
                self.projects_selected = 0;
                true
            }
            (ListPickerKind::DeskFilter, ListPickerValue::ThreadAll) => {
                self.desk_filter.thread = ThreadFilter::All;
                true
            }
            (ListPickerKind::DeskFilter, ListPickerValue::ThreadNamed(name)) => {
                self.desk_filter.thread = ThreadFilter::Named(name.clone());
                true
            }
            (ListPickerKind::DeskFilter, ListPickerValue::ThreadWithout) => {
                self.desk_filter.thread = ThreadFilter::Without;
                true
            }
            (ListPickerKind::DeskFilter, ListPickerValue::DeskProjectAll) => {
                self.desk_filter.project = ProjectFilter::All;
                true
            }
            (ListPickerKind::DeskFilter, ListPickerValue::DeskProjectDesk) => {
                self.desk_filter.project = ProjectFilter::Desk;
                true
            }
            (ListPickerKind::DeskFilter, ListPickerValue::DeskProject(path)) => {
                self.desk_filter.project = ProjectFilter::Named(path.clone());
                true
            }
            (ListPickerKind::DeskFilter, ListPickerValue::AssigneeFilterAll) => {
                self.desk_filter.assignee = AssigneeFilter::All;
                true
            }
            (ListPickerKind::DeskFilter, ListPickerValue::AssigneeFilterNamed(name)) => {
                self.desk_filter.assignee = AssigneeFilter::Named(name.clone());
                true
            }
            (ListPickerKind::DeskFilter, ListPickerValue::AssigneeFilterUnassigned) => {
                self.desk_filter.assignee = AssigneeFilter::Unassigned;
                true
            }
            (ListPickerKind::GroupBy, ListPickerValue::Group(group)) => {
                let layout = self.layout_mut();
                if layout.group != *group {
                    layout.group = *group;
                    layout.folded.clear();
                }
                true
            }
            (ListPickerKind::SortBy, ListPickerValue::Sort(sort)) => {
                self.layout_mut().sort = *sort;
                true
            }
            (ListPickerKind::SortBy, ListPickerValue::ProjectSort(sort)) => {
                self.set_project_sort(*sort);
                true
            }
            _ => false,
        };
        if applied {
            self.ui.close_picker();
            Some(value)
        } else {
            None
        }
    }

    pub(in crate::ui::board) fn cancel_list_picker(&mut self) {
        let _ = self.ui.close_picker();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ProvenanceOrigin;

    #[test]
    fn a_task_named_by_its_number_and_by_its_id_counts_once() {
        let mut domain = DomainState::new();
        let origin = ProvenanceOrigin::Manual;
        let made = domain.create("dig", None, TaskScope::Global, origin, None);
        let dig = made.expect("task");
        domain.assign_numbers_for_persistence();
        let elsewhere = Uuid::from_u128(7);
        assert_eq!(
            AfterKey::all(&[1], &[dig, elsewhere], &domain),
            [AfterKey::Number(1), AfterKey::Id(elsewhere)]
        );
    }
}
