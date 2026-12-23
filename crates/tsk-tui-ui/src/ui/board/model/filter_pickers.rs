//! Board model submodule: `filter_pickers`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::domain::{Assignee, BlockKey, BlockKind, BlockOn, HumanStatus, Task, TaskScope};
use crate::scope::{paths_equivalent, PathIdentityCache};
use crate::ui::queue::{AssigneeFilter, GroupBy, ProjectFilter, ProjectSort, SortBy, ThreadFilter};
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
    /// The tasks a task runs after: a search box over the tasks, the chosen ones pinned on top.
    After,
    /// The desk's filter (bare `t` on the desk): a threads tab and a projects tab.
    DeskFilter,
    /// The group-by picker (bare `g`).
    GroupBy,
    /// The sort-by picker (bare `s`).
    SortBy,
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
    /// A task-picker match the target may run after, by number.
    After(u64),
    /// A task the target runs after, pinned on top of the task picker.
    AfterPinned(u64),
    /// Informational row, never a selectable or confirmable value.
    Unavailable,
    DeskProjectAll,
    DeskProjectDesk,
    DeskProject(String),
    Group(GroupBy),
    Sort(SortBy),
    ProjectSort(ProjectSort),
}

/// Whether a task-picker query term names `number` (`202`, `T202`, a prefix of either) or
/// appears in the task's `text` (its title and project).
pub(super) fn after_term_matches(term: &str, number: u64, text: &str) -> bool {
    let digits = term.strip_prefix('t').unwrap_or(term);
    (!digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit())
        && number.to_string().starts_with(digits))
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

/// The empty typed row's label in the assignee and waiting-on pickers.
pub(in crate::ui::board) const TYPE_A_NAME: &str = "type a name…";

/// What the branch picker applies to. An edit-ring picker updates only its retained draft;
/// every other picker target is one atomic domain batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::ui::board) struct BasePickerTarget {
    pub ids: Vec<Uuid>,
    pub edit_draft: bool,
    pub(super) request: Uuid,
    pub(super) project: PathBuf,
    pub(super) current: Option<String>,
    pub(super) selection_pending: bool,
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
    pub opened_with: Vec<u64>,
    /// The chosen numbers, in display order.
    pub pinned: Vec<u64>,
    /// Labels for current links the search never offers (a done or archived prerequisite),
    /// so they still show pinned and can be removed.
    pub unlisted: Vec<(u64, String)>,
}

impl AfterPickerTarget {
    /// `current` with what the user pinned added and what they unpinned left out. Another
    /// writer may have changed the list under the open picker, which does not show it.
    pub fn applied_to(&self, current: &[u64]) -> Vec<u64> {
        let kept = current
            .iter()
            .filter(|number| self.pinned.contains(number) || !self.opened_with.contains(number));
        let added = self
            .pinned
            .iter()
            .filter(|number| !self.opened_with.contains(number) && !current.contains(number));
        kept.chain(added).copied().collect()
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
    /// Source index of the option the board currently applies (painted `✓`).
    pub active: Option<usize>,
    /// The tabbed filter pickers keep the inactive tab here; `None` for single lists.
    pub tabs: Option<ListPickerTabs>,
}

/// The inactive tab of a tabbed list picker, swapped in by `Tab`.
#[derive(Debug, Clone)]
pub(in crate::ui::board) struct ListPickerTabs {
    pub active_tab: FilterTab,
    pub other_options: Vec<ListPickerOption>,
    pub other_active: Option<usize>,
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
    /// then `@assignees`. Each tab marks its active choice.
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
                active: thread_active,
                tabs: Some(ListPickerTabs {
                    active_tab: FilterTab::Threads,
                    other_options: assignee_options,
                    other_active: assignee_active,
                }),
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
    /// cross-project threads, then one `@name` view per assignee. One view applies at a
    /// time, so only one tab carries the active mark.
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
        let (tab, options, active, other_options, other_active) =
            if matches!(self.projects_view, ProjectsView::Assignee(_)) {
                (
                    FilterTab::Assignees,
                    assignee_options,
                    assignee_active,
                    options,
                    thread_active,
                )
            } else {
                (
                    FilterTab::Threads,
                    options,
                    thread_active,
                    assignee_options,
                    assignee_active,
                )
            };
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
                active,
                tabs: Some(ListPickerTabs {
                    active_tab: tab,
                    other_options,
                    other_active,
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
        let mut threads: BTreeMap<String, usize> = BTreeMap::new();
        let mut unthreaded = 0usize;
        let mut projects: BTreeMap<String, usize> = BTreeMap::new();
        let identities = PathIdentityCache::default();
        let mut desk = 0usize;
        let mut assignees: BTreeMap<String, usize> = BTreeMap::new();
        let mut unassigned = 0usize;
        let mut open = 0usize;
        let archived = self.archived_projects();
        for task in self.snapshot.tasks() {
            if task.soft_deleted || task.status == HumanStatus::Done || archived.hides(task) {
                continue;
            }
            open += 1;
            match task.thread.as_deref() {
                Some(name) => *threads.entry(name.to_ascii_lowercase()).or_default() += 1,
                None => unthreaded += 1,
            }
            match &task.scope {
                TaskScope::Project { path } => {
                    let key = projects
                        .keys()
                        .find(|known| identities.equivalent(known, path))
                        .cloned()
                        .unwrap_or_else(|| path.clone());
                    *projects.entry(key).or_default() += 1;
                }
                TaskScope::Global => desk += 1,
            }
            match task.assignee.as_deref() {
                Some(name) => *assignees.entry(name.to_ascii_lowercase()).or_default() += 1,
                None => unassigned += 1,
            }
        }
        let options = match tab {
            FilterTab::Assignees => {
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
                let mut named: Vec<(String, usize)> = projects.into_iter().collect();
                named.sort_by(|a, b| {
                    names
                        .name(&a.0)
                        .cmp(names.name(&b.0))
                        .then_with(|| a.0.cmp(&b.0))
                });
                options.extend(named.into_iter().map(|(path, count)| ListPickerOption {
                    label: project_option_label(Path::new(&path), &names),
                    count: Some(count),
                    value: ListPickerValue::DeskProject(path),
                }));
                options
            }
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
                    matches!(&filter.project, ProjectFilter::Named(active) if paths_equivalent(active, path))
                }
                ListPickerValue::AssigneeFilterAll => filter.assignee == AssigneeFilter::All,
                ListPickerValue::AssigneeFilterNamed(name) => {
                    filter.assignee == AssigneeFilter::Named(name.clone())
                }
                ListPickerValue::AssigneeFilterUnassigned => {
                    filter.assignee == AssigneeFilter::Unassigned
                }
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
                active: Some(selected),
                tabs: None,
            },
            PickerReturn::Board,
        );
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
        const ORDER: [FilterTab; 3] = [
            FilterTab::Threads,
            FilterTab::Projects,
            FilterTab::Assignees,
        ];
        let next = tab.unwrap_or_else(|| {
            let at = ORDER.iter().position(|tab| *tab == picker.tab).unwrap_or(0);
            let step = if forward { 1 } else { ORDER.len() - 1 };
            ORDER[(at + step) % ORDER.len()]
        });
        self.open_desk_filter_picker(next);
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

    /// Source index of the option the board currently applies in the open picker's tab.
    pub fn list_picker_active(&self) -> Option<usize> {
        self.ui.picker_state().and_then(|picker| picker.active)
    }

    /// Show `target` in a tabbed picker, or step to the next (`forward`) or previous tab when
    /// `None`: the desk filter cycles three tabs, the others flip between two. The query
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
        if target.is_some_and(|tab| tab == tabs.active_tab) {
            return true;
        }
        tabs.active_tab = match tabs.active_tab {
            FilterTab::Threads => FilterTab::Assignees,
            _ => FilterTab::Threads,
        };
        std::mem::swap(&mut picker.options, &mut tabs.other_options);
        std::mem::swap(&mut picker.active, &mut tabs.other_active);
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
    /// report what was applied so the reducer can reanchor. `None` leaves the picker
    /// untouched (no visible option, or a kind/value mismatch).
    pub(in crate::ui::board) fn confirm_list_picker(&mut self) -> Option<ListPickerValue> {
        let (_, option) = self.selected_list_picker_option()?;
        let value = option.value.clone();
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
