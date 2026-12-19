//! Board model submodule: `task_pickers`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use uuid::Uuid;

use crate::app::worker_hub::WorkerEvent;
use crate::domain::{Assignee, BlockOn, HumanStatus, Task, TaskScope};
use crate::ui::capture::CaptureField;
use crate::ui::terminal_text;

use super::filter_pickers::{after_term_matches, on_choice_label};
use super::*;

impl BoardModel {
    /// Open the assignee picker over `ids`: every defined profile, `@you`, the people already
    /// assigned on the board, `type a name…`, then **none** last. `current` (the cursor task's
    /// assignee) is preselected, else the first row. Nothing changes until Enter.
    pub(in crate::ui::board) fn open_assignee_picker(
        &mut self,
        ids: Vec<Uuid>,
        current: Option<Assignee>,
    ) {
        let options = self.assignee_picker_options();
        // An unassigned task starts on the first row, so Enter right away assigns.
        let selected = current
            .and_then(|current| {
                options.iter().position(|option| {
                    option.value == ListPickerValue::Assignee(Some(current.clone()))
                })
            })
            .unwrap_or(0);
        self.ui.open_picker(
            ListPickerState {
                kind: ListPickerKind::Assignee,
                tab: FilterTab::Threads,
                options,
                selected,
                query: String::new(),
                assignee_target: Some(AssigneePickerTarget { ids }),
                on_target: None,
                base_target: None,
                after_target: None,
                active: None,
                tabs: None,
            },
            PickerReturn::Beneath,
        );
    }

    /// The assignee picker's rows: every profile, `@you`, each person named on a live task
    /// and not removed from the list, `type a name…`, and `none`.
    fn assignee_picker_options(&self) -> Vec<ListPickerOption> {
        let mut choices: Vec<Assignee> = self
            .agent_names
            .iter()
            .map(|name| Assignee::agent(name.clone()))
            .collect();
        choices.push(Assignee::you());
        let people: BTreeSet<String> = self
            .snapshot
            .tasks()
            .iter()
            .filter(|task| !task.soft_deleted && !task.is_notice())
            .filter_map(|task| task.assigned())
            .filter(|assignee| assignee.is_person() && assignee.name != crate::domain::OWNER)
            .map(|assignee| assignee.name)
            .filter(|name| !self.hidden_assignees.contains(name))
            .collect();
        choices.extend(people.into_iter().map(Assignee::person));
        let mut options: Vec<ListPickerOption> = choices
            .into_iter()
            .map(|assignee| ListPickerOption {
                label: crate::ui::render::assignee_handle(&assignee.name),
                count: None,
                value: ListPickerValue::Assignee(Some(assignee)),
            })
            .collect();
        options.push(ListPickerOption {
            label: TYPE_A_NAME.to_string(),
            count: None,
            value: ListPickerValue::TypedName,
        });
        options.push(ListPickerOption {
            label: "none".to_string(),
            count: None,
            value: ListPickerValue::Assignee(None),
        });
        options
    }

    /// The person name under the assignee picker's cursor, the one row `ctrl+x` removes.
    /// `None` on a profile, `@you`, `type a name…`, `none`, or any other picker.
    pub fn assignee_picker_person(&self) -> Option<String> {
        if self.list_picker_kind() != Some(ListPickerKind::Assignee) {
            return None;
        }
        match self.selected_list_picker_option()?.1.value {
            ListPickerValue::Assignee(Some(assignee))
                if assignee.is_person() && assignee.name != crate::domain::OWNER =>
            {
                Some(assignee.name)
            }
            _ => None,
        }
    }

    /// Rebuild the open assignee picker's rows after a name left or rejoined the list. The
    /// cursor stays on the same row number, clamped to the rows left.
    pub(in crate::ui::board) fn refresh_assignee_picker(&mut self) {
        if self.list_picker_kind() != Some(ListPickerKind::Assignee) {
            return;
        }
        let options = self.assignee_picker_options();
        if let Some(picker) = self.ui.picker_state_mut() {
            picker.options = options;
        }
        let last = self.visible_list_picker_options().len().saturating_sub(1);
        if let Some(picker) = self.ui.picker_state_mut() {
            picker.selected = picker.selected.min(last);
        }
    }

    /// Open on the branches already on disk (bounded local queries, never the network). Unless
    /// origin was fetched inside the fetch window, a background worker fetches and refreshes
    /// the list in place behind a disabled `refreshing…` row.
    pub(in crate::ui::board) fn open_base_picker(
        &mut self,
        ids: Vec<Uuid>,
        current: Option<String>,
        project: &Path,
        edit_draft: bool,
    ) {
        let project = project
            .canonicalize()
            .unwrap_or_else(|_| project.to_path_buf());
        let default = crate::git_base::default_branch_name(&project)
            .unwrap_or_else(|| self.default_branch_name(&project));
        self.open_base_picker_from(
            ids,
            current,
            project,
            edit_draft,
            default,
            |project| crate::git_base::fetch_is_fresh(project, "origin"),
            crate::git_base::list_cached_branches,
        );
    }

    /// Freshness is read before the snapshot: a fetch that lands between the two then leaves
    /// a not-fresh answer and a refresh subscription, never a fresh answer over pre-fetch refs.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn open_base_picker_from(
        &mut self,
        ids: Vec<Uuid>,
        current: Option<String>,
        project: PathBuf,
        edit_draft: bool,
        default: String,
        is_fresh: impl FnOnce(&Path) -> bool,
        cached_branches: impl FnOnce(&Path) -> Result<Vec<String>, String>,
    ) {
        let request = Uuid::new_v4();
        let fresh = is_fresh(&project);
        let cached = cached_branches(&project);
        let mut options = vec![Self::default_base_option(default)];
        let status = match &cached {
            Ok(branches) => {
                options.extend(branches.iter().map(|branch| ListPickerOption {
                    label: branch.clone(),
                    count: None,
                    value: ListPickerValue::Base(Some(branch.clone())),
                }));
                (!fresh).then(|| REFRESHING_BRANCHES.to_string())
            }
            Err(_) if !fresh => Some(REFRESHING_BRANCHES.to_string()),
            Err(message) => Some(message.clone()),
        };
        if let Some(label) = status {
            options.push(ListPickerOption {
                label,
                count: None,
                value: ListPickerValue::Unavailable,
            });
        }
        let preferred = ListPickerValue::Base(current.clone());
        let selected = options
            .iter()
            .position(|option| option.value == preferred)
            .unwrap_or(0);
        self.ui.open_picker(
            ListPickerState {
                kind: ListPickerKind::Base,
                tab: FilterTab::Threads,
                options,
                selected,
                query: String::new(),
                assignee_target: None,
                on_target: None,
                base_target: Some(BasePickerTarget {
                    ids,
                    edit_draft,
                    request,
                    project: project.clone(),
                    current,
                    // A cached list already placed the cursor; the refresh keeps whatever the
                    // user moves it to. Without one, the refresh selects the current base.
                    selection_pending: cached.is_err(),
                }),
                after_target: None,
                active: None,
                tabs: None,
            },
            PickerReturn::Beneath,
        );
        if fresh {
            return;
        }
        // A cancelled picker leaves its bounded lookup running. Reopening subscribes
        // the new request to that project's existing job instead of starting another fetch.
        {
            let mut workers = self
                .base_picker_workers
                .lock()
                .expect("base worker registry");
            if let Some(worker) = workers.get_mut(&project) {
                worker.request = request;
                return;
            }
            workers.insert(
                project.clone(),
                BasePickerWorker {
                    job: request,
                    request,
                },
            );
        }
        let mailbox = Arc::clone(&self.base_picker_results);
        let workers = Arc::clone(&self.base_picker_workers);
        let waker = self.worker_waker.clone();
        std::thread::spawn(move || {
            let branches = crate::git_base::list_branches_with_warning(&project);
            let default =
                crate::git_base::default_branch_name(&project).unwrap_or_else(|| "default".into());
            if let Ok(mut workers) = workers.lock() {
                if workers
                    .get(&project)
                    .is_some_and(|worker| worker.job == request)
                {
                    let subscriber = workers
                        .remove(&project)
                        .expect("completed base worker")
                        .request;
                    if let Ok(mut results) = mailbox.lock() {
                        results.push(BasePickerResult {
                            request: subscriber,
                            project,
                            branches,
                            default,
                        });
                    }
                }
            }
            waker.wake(WorkerEvent::BranchLookup);
        });
    }

    pub(super) fn default_base_option(default: String) -> ListPickerOption {
        ListPickerOption {
            label: if default == "default" {
                default
            } else {
                format!("default ({default})")
            },
            count: None,
            value: ListPickerValue::Base(None),
        }
    }

    pub(in crate::ui::board) fn close_base_picker(&mut self) -> Option<BasePickerTarget> {
        let picker = self.ui.close_picker()?;
        self.ui.close_picker();
        picker.base_target
    }

    /// Open the task picker over `ids` (or the open form's draft): a search box over the tasks
    /// not done, the target's project first. `current` starts pinned, a done or archived
    /// prerequisite too, so every link can be removed. `Enter` pins a match, `shift+Enter` saves.
    pub(in crate::ui::board) fn open_after_picker(
        &mut self,
        ids: Vec<Uuid>,
        current: Vec<u64>,
        scope: &TaskScope,
        edit_draft: bool,
        own: Option<u64>,
    ) {
        let mut candidates: Vec<&Task> = self
            .snapshot
            .tasks()
            .iter()
            .map(Arc::as_ref)
            .filter(|task| {
                !task.soft_deleted
                    && !task.is_notice()
                    && !task.archived
                    && task.status != HumanStatus::Done
                    && task.number.is_some()
                    && task.number != own
                    && !ids.contains(&task.id)
            })
            .collect();
        candidates.sort_by_key(|task| (task.scope != *scope, task.number));
        let label = |task: &Task, number: u64| {
            let place = if task.scope == *scope {
                String::new()
            } else {
                match &task.scope {
                    TaskScope::Project { path } => {
                        format!(" · {}", self.project_name(Path::new(path)))
                    }
                    TaskScope::Global => " · desk".to_string(),
                }
            };
            format!("T{number} {}{place}", terminal_text(&task.title))
        };
        let options: Vec<ListPickerOption> = candidates
            .iter()
            .map(|task| {
                let number = task.number.expect("listed tasks are numbered");
                ListPickerOption {
                    label: label(task, number),
                    count: None,
                    value: ListPickerValue::After(number),
                }
            })
            .collect();
        let listed = |number: u64| {
            options
                .iter()
                .any(|option| option.value == ListPickerValue::After(number))
        };
        let unlisted: Vec<(u64, String)> = current
            .iter()
            .copied()
            .filter(|number| !listed(*number))
            .map(|number| {
                let text = match self
                    .snapshot
                    .tasks()
                    .iter()
                    .find(|task| task.number == Some(number))
                {
                    Some(task) => {
                        let state = if task.soft_deleted {
                            " · deleted"
                        } else if task.status == HumanStatus::Done {
                            " · done"
                        } else if task.archived {
                            " · archived"
                        } else {
                            ""
                        };
                        format!("{}{state}", label(task, number))
                    }
                    None => format!("T{number} · deleted"),
                };
                (number, text)
            })
            .collect();
        let title = match (ids.len(), own) {
            (1, Some(number)) => format!("T{number} runs after"),
            (0 | 1, _) => "new task runs after".to_string(),
            (count, _) => format!("{count} tasks run after"),
        };
        self.ui.open_picker(
            ListPickerState {
                kind: ListPickerKind::After,
                tab: FilterTab::Threads,
                options,
                selected: 0,
                query: String::new(),
                assignee_target: None,
                on_target: None,
                base_target: None,
                after_target: Some(AfterPickerTarget {
                    ids,
                    edit_draft,
                    title,
                    pinned: current,
                    unlisted,
                }),
                active: None,
                tabs: None,
            },
            PickerReturn::Beneath,
        );
    }

    /// The task picker's rows: the pinned tasks (`✓ T202 …`), then the tasks the query
    /// matches. An empty query matches nothing.
    pub(super) fn after_picker_rows(&self) -> Vec<(usize, ListPickerOption)> {
        let Some(picker) = self.ui.picker_state() else {
            return Vec::new();
        };
        let Some(target) = picker.after_target.as_ref() else {
            return Vec::new();
        };
        let mut rows: Vec<ListPickerOption> = target
            .pinned
            .iter()
            .map(|number| {
                let text = picker
                    .options
                    .iter()
                    .find(|option| option.value == ListPickerValue::After(*number))
                    .map(|option| option.label.clone())
                    .or_else(|| {
                        target
                            .unlisted
                            .iter()
                            .find(|(n, _)| n == number)
                            .map(|(_, text)| text.clone())
                    })
                    .unwrap_or_else(|| format!("T{number}"));
                ListPickerOption {
                    label: format!("✓ {text}"),
                    count: None,
                    value: ListPickerValue::AfterPinned(*number),
                }
            })
            .collect();
        let query = picker.query.to_lowercase();
        let terms: Vec<&str> = query.split_whitespace().collect();
        if !terms.is_empty() {
            rows.extend(
                picker
                    .options
                    .iter()
                    .filter(|option| match option.value {
                        ListPickerValue::After(number) => {
                            !target.pinned.contains(&number) && {
                                // The title and project, without the leading `T202 `.
                                let text = option
                                    .label
                                    .split_once(' ')
                                    .map_or("", |(_, rest)| rest)
                                    .to_lowercase();
                                terms
                                    .iter()
                                    .all(|term| after_term_matches(term, number, &text))
                            }
                        }
                        _ => false,
                    })
                    .cloned(),
            );
        }
        rows.into_iter().enumerate().collect()
    }

    /// The task picker's card title, while it is open.
    pub fn after_picker_title(&self) -> Option<&str> {
        self.ui
            .picker_state()?
            .after_target
            .as_ref()
            .map(|target| target.title.as_str())
    }

    /// How many leading task-picker rows are pinned tasks; the matches follow.
    pub fn after_picker_pinned_rows(&self) -> usize {
        self.ui
            .picker_state()
            .and_then(|picker| picker.after_target.as_ref())
            .map_or(0, |target| target.pinned.len())
    }

    /// Put the task-picker cursor on the first match after a query change, or on the first
    /// row when nothing matches.
    pub(super) fn reseat_after_cursor(&mut self) {
        let pinned_rows = self.after_picker_pinned_rows();
        let rows = self.after_picker_rows().len();
        if let Some(picker) = self.ui.picker_state_mut() {
            picker.selected = if rows > pinned_rows { pinned_rows } else { 0 };
        }
    }

    /// `Enter` (or a click) in the task picker: pin the highlighted match and clear the query,
    /// or unpin the highlighted pinned task.
    pub(in crate::ui::board) fn toggle_after_pin(&mut self) {
        let Some((index, option)) = self.selected_list_picker_option() else {
            return;
        };
        let Some(picker) = self.ui.picker_state_mut() else {
            return;
        };
        let Some(target) = picker.after_target.as_mut() else {
            return;
        };
        match option.value {
            ListPickerValue::After(number) => {
                target.pinned.push(number);
                // The query found it; the next search starts empty, cursor on the new pin.
                picker.selected = target.pinned.len() - 1;
                picker.query.clear();
            }
            ListPickerValue::AfterPinned(number) => {
                target.pinned.retain(|n| *n != number);
                let pinned = target.pinned.len();
                let rows = self.after_picker_rows().len();
                if let Some(picker) = self.ui.picker_state_mut() {
                    // The next pinned task, else the first match, else the last pinned task.
                    picker.selected = if index < pinned || rows > pinned {
                        index.min(rows.saturating_sub(1))
                    } else {
                        pinned.saturating_sub(1)
                    };
                }
            }
            _ => {}
        }
    }

    /// `ctrl+x` in the task picker: unpin every task.
    pub(in crate::ui::board) fn clear_after_pins(&mut self) {
        if let Some(target) = self
            .ui
            .picker_state_mut()
            .and_then(|picker| picker.after_target.as_mut())
        {
            target.pinned.clear();
        }
        self.reseat_after_cursor();
    }

    /// What `shift+Enter` in the task picker saves: exactly the pinned tasks. Nothing pinned
    /// runs after nothing.
    pub fn after_picker_choice(&self) -> Option<Vec<u64>> {
        let picker = self.ui.picker_state()?;
        Some(picker.after_target.as_ref()?.pinned.clone())
    }

    pub(in crate::ui::board) fn close_after_picker(&mut self) -> Option<AfterPickerTarget> {
        let picker = self.ui.close_picker()?;
        self.ui.close_picker();
        picker.after_target
    }

    /// Close the assignee picker after its choice was applied (or refused), restoring the
    /// surface it opened over.
    pub(in crate::ui::board) fn close_assignee_picker(&mut self) -> Option<AssigneePickerTarget> {
        let picker = self.ui.close_picker()?;
        self.ui.close_picker();
        picker.assignee_target
    }

    /// Open the waiting-on picker over `target`: you, every defined profile, the record's
    /// current value when it is none of those, then `type a name…` (a task number on a block,
    /// or any text). The current value is preselected and marked `· current`. Nothing changes
    /// until Enter.
    pub(in crate::ui::board) fn open_on_picker(
        &mut self,
        target: OnPickerTarget,
        current: Option<BlockOn>,
    ) {
        let mut choices: Vec<BlockOn> = std::iter::once(BlockOn::You)
            .chain(self.agent_names.iter().cloned().map(BlockOn::Agent))
            .collect();
        if let Some(current) = current.as_ref().filter(|on| !choices.contains(on)) {
            choices.push(current.clone());
        }
        let selected = current
            .as_ref()
            .and_then(|current| choices.iter().position(|on| on == current))
            .unwrap_or(0);
        let mut options: Vec<ListPickerOption> = choices
            .into_iter()
            .map(|on| {
                let label = on_choice_label(&on);
                ListPickerOption {
                    label: if current.as_ref() == Some(&on) {
                        format!("{label} · current")
                    } else {
                        label
                    },
                    count: None,
                    value: ListPickerValue::WaitingOn(on),
                }
            })
            .collect();
        options.push(ListPickerOption {
            label: TYPE_A_NAME.to_string(),
            count: None,
            value: ListPickerValue::TypedName,
        });
        self.ui.open_picker(
            ListPickerState {
                kind: ListPickerKind::WaitingOn,
                tab: FilterTab::Threads,
                options,
                selected,
                query: String::new(),
                assignee_target: None,
                on_target: Some(target),
                base_target: None,
                after_target: None,
                active: None,
                tabs: None,
            },
            PickerReturn::Beneath,
        );
    }

    /// Close the waiting-on picker after its choice was applied, restoring the surface it
    /// opened over.
    pub(in crate::ui::board) fn close_on_picker(&mut self) -> Option<OnPickerTarget> {
        let picker = self.ui.close_picker()?;
        self.ui.close_picker();
        picker.on_target
    }

    /// What the typed row of the open assignee or waiting-on picker would apply: the query
    /// read by the name rule. `None` with an empty query; an invalid name is the refusal.
    pub(in crate::ui::board) fn typed_picker_value(
        &self,
    ) -> Option<Result<ListPickerValue, String>> {
        let picker = self.ui.picker_state()?;
        let query = picker.query.trim();
        if query.is_empty() {
            return None;
        }
        let is_profile = |name: &str| self.agent_names.iter().any(|agent| agent == name);
        match picker.kind {
            ListPickerKind::Assignee => Some(
                crate::domain::resolve_assignee(query, is_profile)
                    .map(|assignee| ListPickerValue::Assignee(Some(assignee)))
                    .map_err(|error| {
                        crate::domain::thread_refusal_message(error)
                            .replacen("thread", "assignee", 1)
                    }),
            ),
            ListPickerKind::WaitingOn => {
                let kind = picker.on_target.as_ref()?.kind();
                Some(Ok(ListPickerValue::WaitingOn(crate::domain::resolve_on(
                    query, kind, is_profile,
                ))))
            }
            _ => None,
        }
    }

    /// Resolve a quick-picker assignment at the persistence boundary. Once it is on disk
    /// (`saved`), an open task form bound to one of its tasks adopts the new assignee, unless
    /// its own assignee draft was already changed; otherwise a later save of that form would
    /// write its stale draft over the assignment. A cancelled save leaves the form alone.
    /// Call after `sync_from_domain`, so the bound task is current.
    pub fn finish_form_assignee_sync(&mut self, saved: bool) {
        let Some(ids) = self.pending_form_assignee_sync.take() else {
            return;
        };
        if !saved {
            return;
        }
        let Some(form) = self.form.as_mut() else {
            return;
        };
        let tasks = self.snapshot.tasks();
        let Some(id) = form.task_id().filter(|id| ids.contains(id)) else {
            return;
        };
        let untouched = form
            .task_snapshot
            .as_ref()
            .is_none_or(|snapshot| snapshot.assigned() == form.assignee);
        if let (true, Some(task)) = (untouched, tasks.iter().find(|task| task.id == id)) {
            form.reset_field_to_saved(CaptureField::Assignee, task);
        }
    }

    /// Resolve a persisted quick Base choice into an open page form without overwriting a base
    /// draft the user changed while the save was in flight.
    pub fn finish_form_base_sync(&mut self, saved: bool) {
        let Some(ids) = self.pending_form_base_sync.take() else {
            return;
        };
        if !saved {
            return;
        }
        let Some(form) = self.form.as_mut() else {
            return;
        };
        let Some(id) = form.task_id().filter(|id| ids.contains(id)) else {
            return;
        };
        let untouched = form
            .task_snapshot
            .as_ref()
            .is_none_or(|snapshot| snapshot.base == form.base);
        if let (true, Some(task)) = (untouched, self.snapshot.task(id)) {
            form.reset_field_to_saved(CaptureField::Base, task);
        }
    }

    /// [`Self::finish_form_base_sync`] for a quick task-picker change.
    pub fn finish_form_after_sync(&mut self, saved: bool) {
        let Some(ids) = self.pending_form_after_sync.take() else {
            return;
        };
        if !saved {
            return;
        }
        let Some(form) = self.form.as_mut() else {
            return;
        };
        let Some(id) = form.task_id().filter(|id| ids.contains(id)) else {
            return;
        };
        let untouched = form
            .task_snapshot
            .as_ref()
            .is_none_or(|snapshot| snapshot.after == form.after);
        if let (true, Some(task)) = (untouched, self.snapshot.task(id)) {
            form.reset_field_to_saved(CaptureField::After, task);
        }
    }
}
