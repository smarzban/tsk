//! Board model submodule: `form`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use uuid::Uuid;

use crate::context::InvocationSnapshot;
use crate::domain::{Assignee, Task, TaskScope};
use crate::scope::{archived_path_contains, PathIdentityCache};
use crate::ui::capture::CaptureField;
use crate::ui::edit::{seeded_draft, EditBuffer};

use super::*;

/// The immutable value a board form carries for its whole lifetime.
///
/// Keeping task identity and capture provenance mutually exclusive by construction means a
/// capture can never acquire a mutable selected-task target, and a task form can never reload
/// an invocation snapshot underneath its drafts.
#[derive(Debug, Clone)]
pub(in crate::ui::board) enum BoardFormBinding {
    Task(Uuid),
    Capture(Box<Option<InvocationSnapshot>>),
}

/// A task form mutation staged in the domain but not yet confirmed at the persistence boundary.
#[derive(Debug, Clone)]
pub(in crate::ui::board) struct TaskEditSave {
    pub(in crate::ui::board) id: Uuid,
    pub(in crate::ui::board) title: String,
    pub(in crate::ui::board) notes: Option<String>,
    pub(in crate::ui::board) scope: TaskScope,
    pub(in crate::ui::board) thread: Option<String>,
    pub(in crate::ui::board) assignee: Option<Assignee>,
    pub(in crate::ui::board) base: Option<String>,
    pub(in crate::ui::board) due: Option<String>,
    pub(in crate::ui::board) after: Vec<u64>,
    /// Existing-step names staged alongside the ordinary task fields. They reach the
    /// domain only when the task session is confirmed with Shift+Enter.
    pub(in crate::ui::board) step_renames: BTreeMap<Uuid, String>,
    /// Existing steps staged for removal by the task edit session.
    pub(in crate::ui::board) step_removals: BTreeSet<Uuid>,
    /// Stable identity of the selected step when the save began. Source indices shift after
    /// removals, so the retained page cursor must reanchor through this id after sync.
    pub(in crate::ui::board) selected_step: Option<Uuid>,
}

#[derive(Debug, Clone)]
pub(in crate::ui::board) struct BoardForm {
    pub(in crate::ui::board) title: EditBuffer,
    pub(in crate::ui::board) notes: EditBuffer,
    pub(in crate::ui::board) scope: TaskScope,
    /// Optional thread draft shared by task-page and expanded-capture forms.
    pub(in crate::ui::board) thread: EditBuffer,
    /// Field-local validation feedback, painted by the footer input rather than status chrome.
    pub(in crate::ui::board) thread_refusal: Option<String>,
    /// Optional assignee draft and the defined choices available this session.
    pub(in crate::ui::board) assignee: Option<Assignee>,
    /// Optional explicit dispatch branch. `None` means the repository's remote default.
    pub(in crate::ui::board) base: Option<String>,
    /// Optional due day draft (`YYYY-MM-DD`), checked at save. Empty clears the day.
    pub(in crate::ui::board) due: EditBuffer,
    /// Field-local due day refusal, painted by the footer input like the thread's.
    pub(in crate::ui::board) due_refusal: Option<String>,
    /// The tasks this one runs after, by number, as the task picker last set them.
    pub(in crate::ui::board) after: Vec<u64>,
    pub(in crate::ui::board) assignee_options: Vec<Option<Assignee>>,
    pub(in crate::ui::board) assignee_selected: usize,
    /// A task page starts view-only. Entering any field makes its steps selectable and editable
    /// for the rest of that page session; closing the page drops the state with the form.
    pub(in crate::ui::board) editing: bool,
    pub(in crate::ui::board) focus: CaptureField,
    pub(in crate::ui::board) scope_options: Vec<TaskScope>,
    pub(in crate::ui::board) scope_selected: usize,
    pub(in crate::ui::board) binding: BoardFormBinding,
    /// Editable values as they stood when this task session bound or last saved successfully.
    /// Dirty checks use this immutable baseline rather than the live domain snapshot, which can
    /// advance independently while the user is editing.
    pub(in crate::ui::board) task_snapshot: Option<Box<Task>>,
    /// View-mode scroll of the task page's shared notes-and-steps body, never used by capture.
    pub(in crate::ui::board) title_wrap_width: std::cell::Cell<usize>,
    pub(in crate::ui::board) notes_scroll: usize,
    pub(in crate::ui::board) manual_page_scroll: bool,
    /// Page-session steps state (step cursor, window scroll, delete mark, step
    /// editor). Carried by the form so it lives exactly as long as the page does.
    pub(in crate::ui::board) steps: StepsPageState,
    /// The BLOCKED section's ring stop and reply box. Lives as long as the page does.
    pub(in crate::ui::board) block: super::super::block::BlockPageState,
    /// The furthest shared-content scroll offset the last painted frame can show.
    ///
    /// The scroll bound depends on the wrap width, which only the renderer knows: the model
    /// is deliberately geometry-free and the render path takes `&BoardModel`. Bounding the
    /// intent by `notes.value().lines().count()` instead was wrong in the reachable
    /// direction, because wrapping only ever ADDS rows, so the tail of any wrapping note
    /// was unreachable while the divider still advertised it. A `Cell` lets the immutable
    /// renderer record what it actually laid out, without making the whole render path `&mut`
    /// or pushing geometry into every scroll intent.
    pub(in crate::ui::board) notes_max_scroll: std::cell::Cell<usize>,
    /// The notes wrap width the last painted frame used, recorded by the immutable
    /// renderer for the same reason as `notes_max_scroll`: vertical arrow movement
    /// wraps at the painted width, which only the renderer knows.
    pub(in crate::ui::board) notes_width: std::cell::Cell<usize>,
}

/// A memoized preview page: see [`BoardModel::preview_task_form`].
#[derive(Debug, Clone)]
pub(super) struct PreviewForm {
    snapshot: u64,
    task: Uuid,
    agent_names: Vec<String>,
    form: BoardForm,
    /// Pages built since the board opened, for tests.
    builds: u64,
}

impl BoardModel {
    /// The page a fresh session on `task` opens, for the wide split's read-only preview.
    ///
    /// Building one scans every task and canonicalizes project paths, so the first build for
    /// a snapshot and task is kept and each frame paints a copy of it: the copy starts with
    /// the scroll and layout cells a fresh page has, whatever the last frame recorded.
    pub(in crate::ui::board) fn preview_task_form(&self, task: &Task) -> BoardForm {
        let snapshot = self.snapshot.id();
        let mut memo = self.preview_form.borrow_mut();
        let fresh = memo.as_ref().is_some_and(|memo| {
            memo.snapshot == snapshot
                && memo.task == task.id
                && memo.agent_names == self.agent_names
        });
        if !fresh {
            let builds = memo.as_ref().map_or(0, |memo| memo.builds) + 1;
            *memo = Some(PreviewForm {
                builds,
                snapshot,
                task: task.id,
                agent_names: self.agent_names.clone(),
                form: BoardForm::task(
                    task,
                    self.this_repo.as_deref(),
                    self.snapshot.tasks(),
                    CaptureField::Title,
                    self.snapshot.archived_projects(),
                    &self.agent_names,
                ),
            });
        }
        let form = memo.as_ref().expect("preview form").form.clone();
        #[cfg(debug_assertions)]
        {
            let built = BoardForm::task(
                task,
                self.this_repo.as_deref(),
                self.snapshot.tasks(),
                CaptureField::Title,
                self.snapshot.archived_projects(),
                &self.agent_names,
            );
            debug_assert_eq!(
                format!("{form:?}"),
                format!("{built:?}"),
                "stale preview page"
            );
        }
        form
    }

    /// Preview pages built so far.
    #[cfg(test)]
    pub(in crate::ui::board) fn preview_form_builds(&self) -> u64 {
        self.preview_form
            .borrow()
            .as_ref()
            .map_or(0, |memo| memo.builds)
    }
}

impl BoardForm {
    pub(in crate::ui::board) fn task(
        task: &Task,
        this_repo: Option<&Path>,
        tasks: &[Arc<Task>],
        focus: CaptureField,
        archived: &BTreeSet<String>,
        agent_names: &[String],
    ) -> Self {
        let mut form = Self::new(
            &task.title,
            task.notes.as_deref().unwrap_or_default(),
            task.scope.clone(),
            focus,
            BoardFormBinding::Task(task.id),
            this_repo,
            tasks,
            archived,
        );
        form.thread = seeded_draft(task.thread.as_deref().unwrap_or_default());
        form.assignee = task.assigned();
        form.base = task.base.clone();
        form.due = seeded_draft(task.due.as_deref().unwrap_or_default());
        form.after = task.after.clone();
        form.set_agent_names(agent_names);
        form.block.fold = super::super::block::CheckFold::fresh(task);
        form.block.target = super::super::block::initial_target(task, form.block.fold.as_ref());
        form.task_snapshot = Some(Box::new(task.clone()));
        form
    }

    pub(in crate::ui::board) fn capture(
        snapshot: Option<InvocationSnapshot>,
        this_repo: Option<&Path>,
        tasks: &[Arc<Task>],
        archived: &BTreeSet<String>,
    ) -> Self {
        let initial_scope = snapshot
            .as_ref()
            .map(|snapshot| snapshot.default_scope.clone())
            .unwrap_or(TaskScope::Global);
        let title = snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.title_prefill.as_deref())
            .unwrap_or_default()
            .to_string();
        Self::new(
            &title,
            "",
            initial_scope,
            CaptureField::Title,
            BoardFormBinding::Capture(Box::new(snapshot)),
            this_repo,
            tasks,
            archived,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::ui::board) fn new(
        title: &str,
        notes: &str,
        scope: TaskScope,
        focus: CaptureField,
        binding: BoardFormBinding,
        this_repo: Option<&Path>,
        tasks: &[Arc<Task>],
        archived: &BTreeSet<String>,
    ) -> Self {
        let scope_options = board_form_scope_options(&scope, this_repo, tasks, archived);
        let scope_selected = scope_options
            .iter()
            .position(|option| option == &scope)
            .unwrap_or(0);
        Self {
            title: seeded_draft(title),
            notes: seeded_draft(notes),
            scope,
            thread: seeded_draft(""),
            thread_refusal: None,
            assignee: None,
            base: None,
            due: seeded_draft(""),
            due_refusal: None,
            after: Vec::new(),
            assignee_options: vec![None],
            assignee_selected: 0,
            editing: false,
            focus,
            scope_options,
            scope_selected,
            binding,
            task_snapshot: None,
            title_wrap_width: std::cell::Cell::new(0),
            notes_scroll: 0,
            manual_page_scroll: false,
            steps: StepsPageState::default(),
            block: super::super::block::BlockPageState::default(),
            notes_max_scroll: std::cell::Cell::new(0),
            notes_width: std::cell::Cell::new(0),
        }
    }

    pub(in crate::ui::board) fn is_task(&self) -> bool {
        matches!(&self.binding, BoardFormBinding::Task(_))
    }

    pub(in crate::ui::board) fn task_id(&self) -> Option<Uuid> {
        match &self.binding {
            BoardFormBinding::Task(id) => Some(*id),
            BoardFormBinding::Capture(_) => None,
        }
    }

    pub(in crate::ui::board) fn snapshot(&self) -> Option<&InvocationSnapshot> {
        match &self.binding {
            BoardFormBinding::Task(_) => None,
            BoardFormBinding::Capture(snapshot) => snapshot.as_ref().as_ref(),
        }
    }

    /// Restore one field's draft to its bound task's saved value (Esc on the task page).
    pub(in crate::ui::board) fn reset_field_to_saved(&mut self, field: CaptureField, task: &Task) {
        match field {
            CaptureField::Title => self.title = seeded_draft(&task.title),
            CaptureField::Notes => {
                self.notes = seeded_draft(task.notes.as_deref().unwrap_or_default());
            }
            CaptureField::Thread => {
                self.thread = seeded_draft(task.thread.as_deref().unwrap_or_default());
                self.thread_refusal = None;
            }
            CaptureField::Scope => {
                self.scope = task.scope.clone();
                self.select_current_scope();
            }
            CaptureField::Assignee => {
                self.assignee = task.assigned();
                self.select_current_assignee();
            }
            CaptureField::Base => self.base = task.base.clone(),
            CaptureField::Due => {
                self.due = seeded_draft(task.due.as_deref().unwrap_or_default());
                self.due_refusal = None;
            }
            CaptureField::After => self.after = task.after.clone(),
        }
        if let Some(snapshot) = self.task_snapshot.as_mut() {
            match field {
                CaptureField::Title => snapshot.title = task.title.clone(),
                CaptureField::Notes => snapshot.notes = task.notes.clone(),
                CaptureField::Thread => snapshot.thread = task.thread.clone(),
                CaptureField::Scope => snapshot.scope = task.scope.clone(),
                CaptureField::Assignee => {
                    snapshot.assignee = task.assignee.clone();
                    snapshot.assignee_kind = task.assignee_kind;
                }
                CaptureField::Base => snapshot.base = task.base.clone(),
                CaptureField::Due => snapshot.due = task.due.clone(),
                CaptureField::After => snapshot.after = task.after.clone(),
            }
        }
    }

    pub(in crate::ui::board) fn focus_next(&mut self) {
        self.focus = match self.focus {
            CaptureField::Title => CaptureField::Notes,
            CaptureField::Notes => CaptureField::Assignee,
            CaptureField::Assignee => CaptureField::Base,
            CaptureField::Base => CaptureField::Due,
            CaptureField::Due => CaptureField::After,
            CaptureField::After => CaptureField::Thread,
            CaptureField::Thread => CaptureField::Scope,
            CaptureField::Scope => CaptureField::Title,
        };
    }

    pub(in crate::ui::board) fn focus_prev(&mut self) {
        self.focus = match self.focus {
            CaptureField::Title => CaptureField::Scope,
            CaptureField::Notes => CaptureField::Title,
            CaptureField::Assignee => CaptureField::Notes,
            CaptureField::Base => CaptureField::Assignee,
            CaptureField::Due => CaptureField::Base,
            CaptureField::After => CaptureField::Due,
            CaptureField::Thread => CaptureField::After,
            CaptureField::Scope => CaptureField::Thread,
        };
    }

    /// The Assignee field's choices: none, every profile, then you. A person or removed
    /// profile the task already has joins at the end, so cycling never drops it unasked.
    pub(in crate::ui::board) fn set_agent_names(&mut self, names: &[String]) {
        self.assignee_options = std::iter::once(None)
            .chain(names.iter().map(|name| Some(Assignee::agent(name.clone()))))
            .chain(std::iter::once(Some(Assignee::you())))
            .collect();
        self.select_current_assignee();
    }

    pub(in crate::ui::board) fn cycle_assignee(&mut self, forward: bool) {
        if self.assignee_options.is_empty() {
            return;
        }
        self.assignee_selected = if forward {
            (self.assignee_selected + 1) % self.assignee_options.len()
        } else {
            self.assignee_selected
                .checked_sub(1)
                .unwrap_or(self.assignee_options.len() - 1)
        };
        self.assignee = self.assignee_options[self.assignee_selected].clone();
    }

    fn select_current_assignee(&mut self) {
        if !self.assignee_options.contains(&self.assignee) {
            self.assignee_options.push(self.assignee.clone());
        }
        self.assignee_selected = self
            .assignee_options
            .iter()
            .position(|option| option == &self.assignee)
            .unwrap_or(0);
    }

    fn move_assignee_selection(&mut self, forward: bool) {
        if self.assignee_options.is_empty() {
            return;
        }
        self.assignee_selected = if forward {
            (self.assignee_selected + 1) % self.assignee_options.len()
        } else {
            self.assignee_selected
                .checked_sub(1)
                .unwrap_or(self.assignee_options.len() - 1)
        };
    }

    fn apply_assignee_selection(&mut self) {
        if let Some(assignee) = self.assignee_options.get(self.assignee_selected) {
            self.assignee = assignee.clone();
        }
    }

    pub(in crate::ui::board) fn cycle_scope(&mut self) {
        if self.scope_options.is_empty() {
            return;
        }
        let current = self
            .scope_options
            .iter()
            .position(|option| option == &self.scope)
            .unwrap_or(0);
        self.scope_selected = (current + 1) % self.scope_options.len();
        self.scope = self.scope_options[self.scope_selected].clone();
    }

    pub(in crate::ui::board) fn move_scope_selection(&mut self, forward: bool) {
        if self.scope_options.is_empty() {
            return;
        }
        self.scope_selected = if forward {
            (self.scope_selected + 1) % self.scope_options.len()
        } else {
            self.scope_selected
                .checked_sub(1)
                .unwrap_or(self.scope_options.len() - 1)
        };
    }

    pub(in crate::ui::board) fn select_current_scope(&mut self) {
        self.scope_selected = self
            .scope_options
            .iter()
            .position(|option| option == &self.scope)
            .unwrap_or(0);
    }

    pub(in crate::ui::board) fn apply_scope_selection(&mut self) {
        if let Some(scope) = self.scope_options.get(self.scope_selected) {
            self.scope = scope.clone();
        }
    }
}

/// Scope choices shared by capture and task forms.
///
/// The order is intentional: the form's initial scope, the current repository, project scopes
/// represented by non-soft-deleted tasks, then Global. `TaskScope` has no all-projects value,
/// so an editor can never accidentally adopt the board selector's session-only `All` choice.
fn board_form_scope_options(
    initial_scope: &TaskScope,
    this_repo: Option<&Path>,
    tasks: &[Arc<Task>],
    archived: &BTreeSet<String>,
) -> Vec<TaskScope> {
    let mut options = Vec::new();
    // Aliases of one directory (`/tmp/x` and `/private/tmp/x`) are one choice; the first
    // spelling pushed wins, so the form's own scope keeps its exact value.
    let identities = PathIdentityCache::default();
    let push = |scope: TaskScope, options: &mut Vec<TaskScope>| {
        let known = options.iter().any(|option| match (option, &scope) {
            (TaskScope::Project { path: known }, TaskScope::Project { path }) => {
                identities.equivalent(known, path)
            }
            (known, scope) => known == scope,
        });
        if !known {
            options.push(scope);
        }
    };
    // AC-39: no dropdown offers an archived project. The form's own initial scope is
    // exempt: a task already sitting in an archived project keeps it as its value.
    let filed = |scope: &TaskScope| match scope {
        TaskScope::Project { path } => archived_path_contains(archived, path),
        TaskScope::Global => false,
    };
    push(initial_scope.clone(), &mut options);
    if let Some(repo) = this_repo {
        let scope = TaskScope::Project {
            path: repo.to_string_lossy().into_owned(),
        };
        if !filed(&scope) {
            push(scope, &mut options);
        }
    }
    for task in tasks {
        if !task.soft_deleted {
            if let TaskScope::Project { path } = &task.scope {
                let scope = TaskScope::Project { path: path.clone() };
                if !filed(&scope) {
                    push(scope, &mut options);
                }
            }
        }
    }
    push(TaskScope::Global, &mut options);
    options
}

impl BoardModel {
    pub(super) fn finish_task_edit_save(&mut self) {
        if self.hold_task_edit_save {
            return;
        }
        let Some(pending) = self.task_edit_save.take() else {
            return;
        };
        let landed = self.snapshot.tasks().iter().any(|task| {
            task.id == pending.id
                && task.title == pending.title
                && task.notes == pending.notes
                && task.scope == pending.scope
                && task.thread == pending.thread
                && task.assigned() == pending.assignee
                && task.base == pending.base
                && task.due == pending.due
                && task.after == pending.after
                && pending.step_renames.iter().all(|(step_id, text)| {
                    task.steps
                        .iter()
                        .any(|step| step.id == *step_id && step.text == *text)
                })
                && pending
                    .step_removals
                    .iter()
                    .all(|step_id| !task.steps.iter().any(|step| step.id == *step_id))
        });
        if !landed {
            self.task_edit_save = Some(pending);
            return;
        }
        let saved_snapshot = self.snapshot.task(pending.id).cloned();
        let selected_step_cursor = pending.selected_step.and_then(|selected_step| {
            saved_snapshot
                .as_ref()
                .and_then(|task| task.steps.iter().position(|step| step.id == selected_step))
        });
        if let Some(form) = self.form.as_mut().filter(|form| form.is_task()) {
            // Domain normalization (notably title trimming) is now durable. Refresh the
            // retained drafts so the page never paints a value that was not saved.
            form.title = seeded_draft(&pending.title);
            form.notes = seeded_draft(pending.notes.as_deref().unwrap_or_default());
            form.scope = pending.scope;
            form.scope_selected = form
                .scope_options
                .iter()
                .position(|option| option == &form.scope)
                .unwrap_or(0);
            form.thread = seeded_draft(pending.thread.as_deref().unwrap_or_default());
            form.thread_refusal = None;
            form.assignee = pending.assignee;
            form.base = pending.base;
            form.due = seeded_draft(pending.due.as_deref().unwrap_or_default());
            form.due_refusal = None;
            form.after = pending.after;
            form.select_current_assignee();
            form.editing = false;
            form.steps.editor = None;
            form.steps.drafts.clear();
            form.steps.removals.clear();
            form.steps.cursor = selected_step_cursor;
            form.steps.add_selected = false;
            form.task_snapshot = saved_snapshot.map(Box::new);
        }
        self.ui.set_page(PageFocus::View);
        self.clear_message();
    }

    /// Hold a task form through the reducer's pre-persist sync.
    pub fn hold_task_edit_save(&mut self) {
        self.hold_task_edit_save = true;
    }

    /// Whether a task form is held through an unresolved save.
    pub fn task_edit_save_held(&self) -> bool {
        self.hold_task_edit_save
    }

    /// The task page form's title draft, if a task form is open.
    pub fn task_form_title(&self) -> Option<&str> {
        self.form
            .as_ref()
            .filter(|form| form.is_task())
            .map(|form| form.title.value())
    }

    /// Release a held form only after Retry or the initial persistence succeeds.
    pub fn release_task_edit_save(&mut self) {
        self.hold_task_edit_save = false;
    }

    /// Focused field of the shared board form, if one is open.
    pub fn form_focus(&self) -> Option<CaptureField> {
        self.form.as_ref().map(|form| form.focus)
    }

    /// Chosen scope draft of the shared board form.
    pub fn form_scope(&self) -> Option<&TaskScope> {
        self.form.as_ref().map(|form| &form.scope)
    }

    /// The shared form's choices. It never includes the board selector's all-projects option.
    pub fn form_scope_options(&self) -> Vec<TaskScope> {
        self.form
            .as_ref()
            .map(|form| form.scope_options.clone())
            .unwrap_or_default()
    }

    /// The currently highlighted scope choice while the form dropdown is open.
    pub fn form_scope_dropdown_choice(&self) -> Option<&TaskScope> {
        let form = self.form.as_ref()?;
        form.scope_options.get(form.scope_selected)
    }

    /// Apply the shared cursor-window origin contract whenever form focus enters Notes.
    fn set_form_focus(form: &mut BoardForm, focus: CaptureField) {
        form.focus = focus;
        form.manual_page_scroll = false;
        // Notes drafts are cursor-windowed rather than a full copy of the shared
        // content stream. Entering the editor therefore returns its window to the
        // visible origin, so a prior reading scroll cannot hide the draft or put
        // the terminal caret on a step row.
        if focus == CaptureField::Notes && form.is_task() {
            form.notes_scroll = 0;
        }
    }

    /// Enter field edit on the page's own focused field (Tab from view mode).
    pub(in crate::ui::board) fn enter_page_field_focus(&mut self) {
        let Some(form) = self.form.as_mut().filter(|form| form.is_task()) else {
            return;
        };
        form.editing = true;
        Self::set_form_focus(form, form.focus);
        let focus = PageFocus::from_form_parent(form);
        self.ui.set_page(focus);
    }

    pub(in crate::ui::board) fn move_form_focus(&mut self, forward: bool) {
        let Some(form) = self.form.as_mut() else {
            return;
        };
        if forward {
            form.focus_next();
        } else {
            form.focus_prev();
        }
        if form.is_task() {
            form.editing = true;
        }
        Self::set_form_focus(form, form.focus);
        let focus = PageFocus::from_form_parent(form);
        self.ui.set_page(focus);
    }

    /// Focus one already-painted field without reopening or rebinding the shared form.
    pub(in crate::ui::board) fn focus_form_field(&mut self, focus: CaptureField) {
        if !self.park_rename_step_draft() {
            return;
        }
        let Some(form) = self.form.as_mut() else {
            return;
        };
        if self.ui.base_mode() == BoardInputMode::FormDropdown {
            return;
        }
        if form.is_task() {
            form.editing = true;
        }
        Self::set_form_focus(form, focus);
        let page_focus = PageFocus::from_form_parent(form);
        self.ui.set_page(page_focus);
    }

    /// Toggle the selected task-page Thread control into or out of its text editor without
    /// closing the encompassing task edit session or discarding its draft.
    pub(in crate::ui::board) fn toggle_thread_editing(&mut self) {
        let Some(form) = self.form.as_ref().filter(|form| form.is_task()) else {
            return;
        };
        if form.focus != CaptureField::Thread {
            return;
        }
        match self.ui.surface {
            ActiveSurface::Page(PageFocus::Field(CaptureField::Thread, FieldState::Select)) => {
                self.ui
                    .set_page(PageFocus::Field(CaptureField::Thread, FieldState::Edit));
            }
            ActiveSurface::Page(PageFocus::Field(CaptureField::Thread, FieldState::Edit)) => {
                self.ui
                    .set_page(PageFocus::Field(CaptureField::Thread, FieldState::Select));
            }
            _ => {}
        }
    }

    /// Toggle the selected task-page Due control into or out of its text editor, the way
    /// [`Self::toggle_thread_editing`] does for Thread.
    pub(in crate::ui::board) fn toggle_due_editing(&mut self) {
        let Some(form) = self.form.as_ref().filter(|form| form.is_task()) else {
            return;
        };
        if form.focus != CaptureField::Due {
            return;
        }
        match self.ui.surface {
            ActiveSurface::Page(PageFocus::Field(CaptureField::Due, FieldState::Select)) => {
                self.ui
                    .set_page(PageFocus::Field(CaptureField::Due, FieldState::Edit));
            }
            ActiveSurface::Page(PageFocus::Field(CaptureField::Due, FieldState::Edit)) => {
                self.ui
                    .set_page(PageFocus::Field(CaptureField::Due, FieldState::Select));
            }
            _ => {}
        }
    }

    /// Whether the current task page has entered its edit session.
    pub fn task_editing(&self) -> bool {
        self.form
            .as_ref()
            .filter(|form| form.is_task())
            .is_some_and(|form| form.editing)
    }

    /// Whether the bound task session contains an unsaved user change.
    ///
    /// Geometry and editor presence are deliberately absent: opening an editor is clean. Only
    /// field values that differ from the bound snapshot, staged existing-step changes or removals,
    /// and a non-empty new-step draft make the session dirty.
    pub fn task_session_dirty(&self) -> bool {
        let Some(form) = self.form.as_ref().filter(|form| form.is_task()) else {
            return false;
        };
        let Some(snapshot) = form.task_snapshot.as_deref() else {
            return false;
        };
        if form.title.value() != snapshot.title
            || form.notes.value() != snapshot.notes.as_deref().unwrap_or_default()
            || form.thread.value() != snapshot.thread.as_deref().unwrap_or_default()
            || form.assignee != snapshot.assigned()
            || form.base != snapshot.base
            || form.due.value() != snapshot.due.as_deref().unwrap_or_default()
            || form.after != snapshot.after
            || form.scope != snapshot.scope
            || !form.steps.removals.is_empty()
        {
            return true;
        }
        let changed_existing_step = |id: Uuid, value: &str| {
            snapshot
                .steps
                .iter()
                .find(|step| step.id == id)
                .is_none_or(|step| step.text != value)
        };
        if form
            .steps
            .drafts
            .iter()
            .any(|(id, draft)| changed_existing_step(*id, draft.value()))
        {
            return true;
        }
        form.steps.editor.as_ref().is_some_and(|editor| {
            editor.rename.map_or_else(
                || !editor.buffer.value().is_empty(),
                |id| changed_existing_step(id, editor.buffer.value()),
            )
        })
    }

    pub(in crate::ui::board) fn cycle_form_assignee(&mut self, forward: bool) {
        if let Some(form) = self.form.as_mut() {
            form.cycle_assignee(forward);
        }
    }

    pub fn set_agent_profiles(&mut self, profiles: &crate::agents::AgentProfiles) {
        self.agent_names = profiles.names().map(str::to_string).collect();
        if let Some(form) = self.form.as_mut() {
            form.set_agent_names(&self.agent_names);
        }
        if let Some(right) = self.right_seat.as_mut() {
            right.set_agent_profiles(profiles);
        }
    }

    pub(in crate::ui::board) fn cycle_form_scope(&mut self) {
        if let Some(form) = self.form.as_mut() {
            form.cycle_scope();
        }
    }

    pub(in crate::ui::board) fn open_form_dropdown(&mut self, field: CaptureField) {
        if !matches!(field, CaptureField::Scope | CaptureField::Assignee)
            || !self.park_rename_step_draft()
        {
            return;
        }
        let Some(form) = self.form.as_mut() else {
            return;
        };
        form.focus = field;
        match field {
            CaptureField::Scope => form.select_current_scope(),
            CaptureField::Assignee => form.select_current_assignee(),
            _ => unreachable!(),
        }
        self.ui.set_page(PageFocus::Dropdown);
    }

    pub(in crate::ui::board) fn close_form_dropdown(&mut self, apply: bool) -> bool {
        let Some(form) = self.form.as_mut() else {
            return false;
        };
        match (form.focus, apply) {
            (CaptureField::Scope, true) => form.apply_scope_selection(),
            (CaptureField::Scope, false) => form.select_current_scope(),
            (CaptureField::Assignee, true) => form.apply_assignee_selection(),
            (CaptureField::Assignee, false) => form.select_current_assignee(),
            _ => return false,
        }
        let focus = PageFocus::from_form_parent(form);
        self.ui.set_page(focus);
        true
    }

    pub(in crate::ui::board) fn move_form_dropdown(&mut self, forward: bool) {
        if self.ui.base_mode() != BoardInputMode::FormDropdown {
            return;
        }
        if let Some(form) = self.form.as_mut() {
            match form.focus {
                CaptureField::Scope => form.move_scope_selection(forward),
                CaptureField::Assignee => form.move_assignee_selection(forward),
                _ => {}
            }
        }
    }

    /// Apply a clicked source option exactly as keyboard navigation plus Enter would.
    pub(in crate::ui::board) fn select_form_dropdown_option(&mut self, index: usize) -> bool {
        if self.ui.base_mode() != BoardInputMode::FormDropdown {
            return false;
        }
        let Some(form) = self.form.as_mut() else {
            return false;
        };
        match form.focus {
            CaptureField::Scope if index < form.scope_options.len() => {
                form.scope_selected = index;
                form.apply_scope_selection();
            }
            CaptureField::Assignee if index < form.assignee_options.len() => {
                form.assignee_selected = index;
                form.apply_assignee_selection();
            }
            _ => return false,
        }
        let focus = PageFocus::from_form_parent(form);
        self.ui.set_page(focus);
        true
    }

    /// Edit buffer contents for the focused board-page text field.
    pub fn edit_buffer(&self) -> &str {
        let Some(form) = self.form.as_ref() else {
            return "";
        };
        match form.focus {
            CaptureField::Title
            | CaptureField::Scope
            | CaptureField::Base
            | CaptureField::After => form.title.value(),
            CaptureField::Notes => form.notes.value(),
            CaptureField::Thread => form.thread.value(),
            CaptureField::Due => form.due.value(),
            CaptureField::Assignee => "",
        }
    }

    /// Cursor position in the focused board-page text buffer, counted in Unicode scalar values.
    pub fn edit_cursor(&self) -> usize {
        let Some(form) = self.form.as_ref() else {
            return 0;
        };
        match form.focus {
            CaptureField::Title
            | CaptureField::Scope
            | CaptureField::Base
            | CaptureField::After => form.title.cursor(),
            CaptureField::Notes => form.notes.cursor(),
            CaptureField::Thread => form.thread.cursor(),
            CaptureField::Due => form.due.cursor(),
            CaptureField::Assignee => 0,
        }
    }

    /// Whether a board form currently owns keyboard input. The app loop uses this one predicate
    /// to route expanded quick-add and task-form keys through the same mapper.
    pub fn board_form_open(&self) -> bool {
        self.form.is_some()
    }

    /// The task an open field edit is bound to, or `None` outside an edit session.
    ///
    /// Read-only, and deliberately so: [`apply_board_intent_with_save_recovery`] needs the bound
    /// identity to judge availability against the durable record before a confirm mutates
    /// anything, and that judgment must never be able to *change* the
    /// binding. Open is still the only writer.
    ///
    /// [`apply_board_intent_with_save_recovery`]: crate::app::apply_board_intent_with_save_recovery
    pub fn edit_target(&self) -> Option<Uuid> {
        self.form.as_ref().and_then(BoardForm::task_id)
    }

    pub fn open_field_edit(&self) -> Option<BoardInputMode> {
        match self.ui.base_mode() {
            mode @ (BoardInputMode::EditTitle
            | BoardInputMode::EditNotes
            | BoardInputMode::SelectThread
            | BoardInputMode::EditThread
            | BoardInputMode::SelectDue
            | BoardInputMode::EditDue
            | BoardInputMode::EditScope
            | BoardInputMode::EditStep) => Some(mode),
            _ => None,
        }
    }
}
