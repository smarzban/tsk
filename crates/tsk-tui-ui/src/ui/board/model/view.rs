//! Board model submodule: `view`.

use std::collections::BTreeSet;
use std::rc::Rc;

use uuid::Uuid;

use crate::domain::Task;
use crate::scope::ArchivedProjects;
use crate::ui::capture::CaptureField;
use crate::ui::queue::{
    self, visible_row_ids, AssigneeFilter, BoardFilter, BoardLens, DeskFilter, GroupBy, NavTab,
    ProjectFilter, QueueView, SectionKind, SortBy, ThreadFilter,
};
use crate::ui::selection;
use crate::ui::tier::FocusedSurface;

use super::super::view_cache::{ViewInputsRef, VisibleIds};
use super::*;

pub(super) fn is_header_row(id: Uuid) -> bool {
    queue::is_fold_header_id(id)
}

/// One surface's session group, sort, and folded sub-groups. Never persisted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoardLayout {
    pub group: GroupBy,
    pub sort: SortBy,
    /// Sub-header ids of folded groups. Cleared whenever the grouping changes.
    pub folded: BTreeSet<Uuid>,
}

impl BoardLayout {
    /// The header indicator, e.g. `group: project · sort: thread`; `None` at the default.
    pub fn label(&self) -> Option<String> {
        match (self.group, self.sort) {
            (GroupBy::None, SortBy::Recent) => None,
            (GroupBy::None, sort) => Some(format!("sort: {}", sort.word())),
            (group, SortBy::Recent) => Some(format!("group: {}", group.word())),
            (group, sort) => Some(format!(
                "group: {} \u{b7} sort: {}",
                group.word(),
                sort.word()
            )),
        }
    }
}

/// Which board's layout applies: the desk, project boards, or the cross-project thread View.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::ui::board) enum LayoutSlot {
    Desk,
    Project,
    ThreadView,
    AssigneeView,
}

impl LayoutSlot {
    /// The group / sort word every row of this surface shares, so it is never offered.
    pub(super) fn shared_dimension(self) -> Option<&'static str> {
        match self {
            LayoutSlot::Desk => None,
            LayoutSlot::Project => Some(GroupBy::Project.word()),
            LayoutSlot::ThreadView => Some(GroupBy::Thread.word()),
            LayoutSlot::AssigneeView => Some(GroupBy::Assignee.word()),
        }
    }
}

pub(super) fn nearest_surviving_task(
    previous: Uuid,
    previous_visible: &[Uuid],
    new_visible: &[Uuid],
) -> Option<Uuid> {
    let index = previous_visible.iter().position(|&id| id == previous)?;
    (1..=index.max(previous_visible.len().saturating_sub(index + 1))).find_map(|distance| {
        let before = index
            .checked_sub(distance)
            .and_then(|i| previous_visible.get(i))
            .copied()
            .filter(|id| !is_header_row(*id))
            .filter(|id| new_visible.contains(id));
        before.or_else(|| {
            previous_visible
                .get(index + distance)
                .copied()
                .filter(|id| !is_header_row(*id))
                .filter(|id| new_visible.contains(id))
        })
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SelectionRetarget {
    Explicit,
    Reanchor,
}

impl BoardModel {
    /// The inputs [`Self::queue_view`] reads besides the snapshot's tasks and projects.
    fn view_inputs(&self) -> ViewInputsRef<'_> {
        let layout = self.layout();
        ViewInputsRef {
            snapshot: self.snapshot.id(),
            this_repo: self.this_repo.as_ref(),
            location: &self.board_location,
            projects_view: &self.projects_view,
            drawer_open: self.drawer_open,
            filter: &self.filter,
            desk_filter: &self.desk_filter,
            viewed: &self.viewed,
            search_query: &self.search_query,
            group: layout.group,
            sort: layout.sort,
            project_sort: self.project_sort,
            is_on_all: self.is_on_all(),
        }
    }

    /// Queue sections + counts for the current session destination, built once per change
    /// of its inputs and shared between callers.
    pub fn queue_view(&self) -> Rc<QueueView> {
        self.view_cache
            .view(self.view_inputs(), || self.build_queue_view())
    }

    /// How many queue views this board has built: a cache hit builds none.
    #[cfg(test)]
    pub(crate) fn queue_view_builds(&self) -> u64 {
        self.view_cache.view_builds()
    }

    pub(super) fn build_queue_view(&self) -> QueueView {
        // What tsk itself says on a board is not said once for each Home.
        let told: Vec<_>;
        let tasks = match self.is_on_all() {
            true => {
                let all = self.snapshot.tasks().iter();
                told = all.filter(|task| !task.is_notice()).cloned().collect();
                told.as_slice()
            }
            false => self.snapshot.tasks(),
        };
        let mut view = if self.projects_overview() {
            queue::query_board_in(
                tasks,
                self.snapshot.archived_projects(),
                self.this_repo.as_deref(),
                self.effective_lens(),
                self.drawer_open,
                &self.filter,
                &DeskFilter::default(),
                "",
                self.snapshot.placement(),
                &self.viewed,
            )
        } else {
            queue::query_board_in(
                tasks,
                self.snapshot.archived_projects(),
                self.this_repo.as_deref(),
                self.effective_lens(),
                self.drawer_open,
                &self.filter,
                &self.desk_filter,
                &self.search_query,
                self.snapshot.placement(),
                &self.viewed,
            )
        };
        let layout = self.layout();
        let names = self.project_names();
        queue::arrange_view(
            &mut view,
            self.snapshot.tasks(),
            self.effective_lens(),
            layout.group,
            layout.sort,
            &names,
        );
        if self.projects_overview() {
            // The current repository's row stays first ("here"); the rest take the sort.
            queue::sort_projects(
                &mut view.projects,
                |row| row.path.clone(),
                self.snapshot.tasks(),
                self.project_sort,
                &names,
            );
            view.projects.sort_by_key(|row| !row.current);
            // Overview rows search their painted name, folder name, and path, and the
            // machines the project is on.
            let envs = self.env_paint();
            let query = self.search_query.trim().to_lowercase();
            if !query.is_empty() {
                view.projects.retain(|row| {
                    names.name(&row.path).to_lowercase().contains(&query)
                        || queue::short_project_name(&row.path)
                            .to_lowercase()
                            .contains(&query)
                        || row.path.to_lowercase().contains(&query)
                        || envs.project_matches(&row.path, &query)
                });
            }
        }
        view
    }

    /// The lens the current destination and its view control resolve to.
    pub(in crate::ui::board) fn effective_lens(&self) -> BoardLens<'_> {
        match (&self.board_location, &self.projects_view) {
            (BoardLocation::Projects, ProjectsView::Thread(name)) => BoardLens::ThreadView(name),
            (BoardLocation::Projects, ProjectsView::Assignee(name)) => {
                BoardLens::AssigneeView(name)
            }
            (location, _) => location.lens(),
        }
    }

    /// The thread filter active on slot 2's board.
    pub fn thread_filter(&self) -> &ThreadFilter {
        &self.filter.thread
    }

    /// The assignee filter active on slot 2's board.
    pub fn assignee_filter(&self) -> &AssigneeFilter {
        &self.filter.assignee
    }

    /// The combined (thread AND assignee) filter active on slot 2's board.
    pub fn board_filter(&self) -> &BoardFilter {
        &self.filter
    }

    /// The desk's session project + thread filter.
    pub fn desk_filter(&self) -> &DeskFilter {
        &self.desk_filter
    }

    pub(in crate::ui::board) fn layout_slot(&self) -> LayoutSlot {
        match self.effective_lens() {
            BoardLens::Desk | BoardLens::Projects => LayoutSlot::Desk,
            BoardLens::Project(_) | BoardLens::ArchivedProject(_) => LayoutSlot::Project,
            BoardLens::ThreadView(_) => LayoutSlot::ThreadView,
            BoardLens::AssigneeView(_) => LayoutSlot::AssigneeView,
        }
    }

    /// The active surface's group / sort / fold state.
    pub fn layout(&self) -> &BoardLayout {
        match self.layout_slot() {
            LayoutSlot::Desk => &self.desk_layout,
            LayoutSlot::Project => &self.project_layout,
            LayoutSlot::ThreadView => &self.thread_view_layout,
            LayoutSlot::AssigneeView => &self.assignee_view_layout,
        }
    }

    pub(in crate::ui::board) fn layout_mut(&mut self) -> &mut BoardLayout {
        match self.layout_slot() {
            LayoutSlot::Desk => &mut self.desk_layout,
            LayoutSlot::Project => &mut self.project_layout,
            LayoutSlot::ThreadView => &mut self.thread_view_layout,
            LayoutSlot::AssigneeView => &mut self.assignee_view_layout,
        }
    }

    /// Group choices this surface offers: a project board never groups by project, the
    /// thread View never by thread, and an `@name` View never by assignee (every row shares
    /// that value).
    pub fn group_choices(&self) -> Vec<GroupBy> {
        let shared = self.layout_slot().shared_dimension();
        GroupBy::ALL
            .into_iter()
            .filter(|group| Some(group.word()) != shared)
            .collect()
    }

    /// Sort choices this surface offers, with the same dimension rule as [`Self::group_choices`].
    pub fn sort_choices(&self) -> Vec<SortBy> {
        let shared = self.layout_slot().shared_dimension();
        SortBy::ALL
            .into_iter()
            .filter(|sort| Some(sort.word()) != shared)
            .collect()
    }

    /// Whether wide rows label their thread / project: a dimension is omitted where the
    /// surface or its filter already says it. Grouping drops its dimension per section,
    /// only in sections that actually group (the renderer decides from the view).
    pub fn row_label_dimensions(&self) -> (bool, bool) {
        match self.effective_lens() {
            BoardLens::Desk => (
                !matches!(self.desk_filter.thread, ThreadFilter::Named(_)),
                self.desk_filter.project == ProjectFilter::All,
            ),
            BoardLens::Project(_) | BoardLens::ArchivedProject(_) => {
                (!matches!(self.filter.thread, ThreadFilter::Named(_)), false)
            }
            BoardLens::ThreadView(_) => (false, true),
            BoardLens::AssigneeView(_) => (true, true),
            BoardLens::Projects => (false, false),
        }
    }

    /// Whether board rows paint without their `└─` message lines (`z`).
    pub fn messages_hidden(&self) -> bool {
        self.messages_hidden
    }

    /// `z`: hide or show every board row's message line, here and in the preview seat.
    /// Returns the new state.
    pub(in crate::ui::board) fn toggle_messages_hidden(&mut self) -> bool {
        self.messages_hidden = !self.messages_hidden;
        let hidden = self.messages_hidden;
        if let Some(right) = self.right_seat.as_deref_mut() {
            right.messages_hidden = hidden;
        }
        hidden
    }

    /// Whether the peek's closing line names the assignee: not where an assignee filter or
    /// the `@name` View already says it.
    pub fn assignee_label_shown(&self) -> bool {
        match self.effective_lens() {
            BoardLens::Desk => !matches!(self.desk_filter.assignee, AssigneeFilter::Named(_)),
            BoardLens::Project(_) | BoardLens::ArchivedProject(_) => {
                !matches!(self.filter.assignee, AssigneeFilter::Named(_))
            }
            BoardLens::AssigneeView(_) => false,
            BoardLens::ThreadView(_) | BoardLens::Projects => true,
        }
    }

    /// The sub-group whose header is `id`, or whose rows include `id`, in the current view.
    pub(in crate::ui::board) fn group_at(&self, id: Uuid) -> Option<queue::QueueGroup> {
        self.queue_view()
            .sections
            .iter()
            .flat_map(|section| &section.groups)
            .find(|group| group.header_id == id || group.task_ids.contains(&id))
            .cloned()
    }

    /// Whether the selection rests on a group sub-header.
    pub fn group_header_selected(&self) -> bool {
        self.selection_id.is_some_and(queue::is_group_header_id)
    }

    /// The fold state of the header the selection rests on (a group sub-header, the inbox,
    /// or the archived group): `Some(folded)`, or `None` off a fold header.
    pub fn selected_header_folded(&self) -> Option<bool> {
        let id = self.selection_id?;
        if id == queue::INBOX_HEADER_ROW_ID {
            return Some(self.inbox_collapsed);
        }
        if id == queue::ARCHIVED_HEADER_ROW_ID {
            return Some(self.archived_collapsed);
        }
        queue::is_group_header_id(id).then(|| self.layout().folded.contains(&id))
    }

    /// `←` / `→` on a fold header: fold or unfold it, leaving the selection on it. Returns
    /// whether anything changed.
    pub(in crate::ui::board) fn set_selected_header_folded(&mut self, fold: bool) -> bool {
        if self.selected_header_folded() != Some(!fold) {
            return false;
        }
        let Some(id) = self.selection_id else {
            return false;
        };
        if id == queue::INBOX_HEADER_ROW_ID {
            self.inbox_collapsed = fold;
        } else if id == queue::ARCHIVED_HEADER_ROW_ID {
            self.archived_collapsed = fold;
        } else {
            self.toggle_group_folded(id);
        }
        true
    }

    /// Where a group sub-header opens, or `None` for any other row.
    pub fn group_header_target(&self, header_id: Uuid) -> Option<queue::GroupTarget> {
        if !queue::is_group_header_id(header_id) {
            return None;
        }
        self.group_at(header_id).map(|group| group.target)
    }

    /// Whether `target` would change the board: `no thread` and `unassigned` open nothing,
    /// and the desk's
    /// own `desk` sub-header is already open on the desk.
    pub fn group_target_opens(&self, target: &queue::GroupTarget) -> bool {
        match target {
            queue::GroupTarget::None => false,
            queue::GroupTarget::Desk => self.nav_tab() != NavTab::Desk,
            _ => true,
        }
    }

    /// Fold or unfold one sub-group. Session-only.
    pub(in crate::ui::board) fn toggle_group_folded(&mut self, header_id: Uuid) {
        let folded = &mut self.layout_mut().folded;
        if !folded.remove(&header_id) {
            folded.insert(header_id);
        }
    }

    /// `F`: fold every group in view (sub-groups, inbox, and the archived group while the
    /// drawer shows it) when any is open; otherwise unfold them all. Returns whether
    /// anything foldable exists.
    pub(in crate::ui::board) fn toggle_all_folds(&mut self) -> bool {
        let view = self.queue_view();
        let headers: Vec<Uuid> = view
            .sections
            .iter()
            .flat_map(|section| section.groups.iter().map(|group| group.header_id))
            .collect();
        let has_inbox = view
            .sections
            .iter()
            .any(|section| section.kind == SectionKind::Inbox);
        let has_archived = view
            .sections
            .iter()
            .any(|section| section.kind == SectionKind::Archived);
        if headers.is_empty() && !has_inbox && !has_archived {
            return false;
        }
        let folded = &self.layout().folded;
        let any_open = headers.iter().any(|id| !folded.contains(id))
            || (has_inbox && !self.inbox_collapsed)
            || (has_archived && !self.archived_collapsed);
        let layout = self.layout_mut();
        if any_open {
            layout.folded.extend(headers);
        } else {
            for id in &headers {
                layout.folded.remove(id);
            }
        }
        if has_inbox {
            self.inbox_collapsed = any_open;
        }
        if has_archived {
            self.archived_collapsed = any_open;
        }
        true
    }

    /// `f`: fold or unfold the group the cursor is in: its sub-group, else the inbox or
    /// archived group it belongs to. Returns the row the selection should land on (the
    /// folded header, or an unfolded group's first row), `None` when nothing folds here.
    pub(in crate::ui::board) fn fold_cursor_group(&mut self) -> Option<Uuid> {
        let id = self.selection_id?;
        if id == queue::INBOX_HEADER_ROW_ID {
            self.inbox_collapsed = !self.inbox_collapsed;
            return Some(id);
        }
        if id == queue::ARCHIVED_HEADER_ROW_ID {
            self.archived_collapsed = !self.archived_collapsed;
            return Some(id);
        }
        if let Some(group) = self.group_at(id) {
            return Some(self.toggle_group(&group));
        }
        let kind = self
            .queue_view()
            .sections
            .iter()
            .find(|section| section.task_ids.contains(&id))
            .map(|section| section.kind)?;
        match kind {
            SectionKind::Inbox => {
                self.inbox_collapsed = true;
                Some(queue::INBOX_HEADER_ROW_ID)
            }
            SectionKind::Archived => {
                self.archived_collapsed = true;
                Some(queue::ARCHIVED_HEADER_ROW_ID)
            }
            _ => None,
        }
    }

    /// Flip one sub-group and name where the selection lands: the header once folded,
    /// the group's first row once unfolded.
    pub(in crate::ui::board) fn toggle_group(&mut self, group: &queue::QueueGroup) -> Uuid {
        self.toggle_group_folded(group.header_id);
        if self.layout().folded.contains(&group.header_id) {
            group.header_id
        } else {
            group.task_ids.first().copied().unwrap_or(group.header_id)
        }
    }

    /// Shift+M on a sub-header: unfold the group, enter mark mode, and add every row of it
    /// to the marked set. Marks only ever rest on painted rows.
    pub(in crate::ui::board) fn mark_group(&mut self, header_id: Uuid) -> bool {
        let Some(group) = self.group_at(header_id) else {
            return false;
        };
        self.layout_mut().folded.remove(&group.header_id);
        if !self.mark_mode {
            self.marked_ids.clear();
        }
        self.marked_ids.extend(group.task_ids.iter().copied());
        self.mark_mode = true;
        if let Some(first) = group.task_ids.first().copied() {
            self.retarget_selection(Some(first), SelectionRetarget::Explicit);
        }
        true
    }

    /// Where a row hidden by a fold hands the selection: its sub-group's header, else the
    /// inbox or archived header of its section. An inbox sub-group under a collapsed inbox
    /// lands on the inbox header, the one row of it still painted.
    pub(in crate::ui::board) fn fold_landing(&self, id: Uuid) -> Option<Uuid> {
        if let Some(group) = self.group_at(id) {
            let in_inbox = self.queue_view().sections.iter().any(|section| {
                section.kind == SectionKind::Inbox
                    && section
                        .groups
                        .iter()
                        .any(|g| g.header_id == group.header_id)
            });
            return Some(if in_inbox && self.inbox_collapsed {
                queue::INBOX_HEADER_ROW_ID
            } else {
                group.header_id
            });
        }
        let kind = self
            .queue_view()
            .sections
            .iter()
            .find(|section| section.task_ids.contains(&id))
            .map(|section| section.kind)?;
        match kind {
            SectionKind::Inbox => Some(queue::INBOX_HEADER_ROW_ID),
            SectionKind::Archived => Some(queue::ARCHIVED_HEADER_ROW_ID),
            _ => None,
        }
    }

    /// Pin the selection on `id` (a visible task or header row) as an explicit move.
    pub(in crate::ui::board) fn select_row(&mut self, id: Uuid) -> bool {
        self.retarget_selection(Some(id), SelectionRetarget::Explicit)
    }

    /// Whether the done drawer is open (session-only).
    pub fn drawer_open(&self) -> bool {
        self.drawer_open
    }

    /// Toggle the archived group's collapse. Session-only; never persisted.
    pub(in crate::ui::board) fn toggle_archived_collapsed(&mut self) {
        self.archived_collapsed = !self.archived_collapsed;
    }

    /// Toggle the inbox group's collapse. Session-only; never persisted.
    pub(in crate::ui::board) fn toggle_inbox_collapsed(&mut self) {
        self.inbox_collapsed = !self.inbox_collapsed;
    }

    /// Whether the inbox group's header row holds the selection.
    pub fn inbox_header_selected(&self) -> bool {
        self.selection_id == Some(queue::INBOX_HEADER_ROW_ID)
    }

    /// Pin the selection onto the inbox header row (chrome, not a task).
    pub(in crate::ui::board) fn select_inbox_header(&mut self) -> bool {
        self.retarget_selection(
            Some(queue::INBOX_HEADER_ROW_ID),
            SelectionRetarget::Explicit,
        )
    }

    /// Whether the archived group's header row holds the selection.
    pub fn archived_header_selected(&self) -> bool {
        self.selection_id == Some(queue::ARCHIVED_HEADER_ROW_ID)
    }

    /// Pin the selection onto the archived header row (chrome, not a task).
    pub(in crate::ui::board) fn select_archived_header(&mut self) -> bool {
        self.retarget_selection(
            Some(queue::ARCHIVED_HEADER_ROW_ID),
            SelectionRetarget::Explicit,
        )
    }

    /// Task id whose accordion/takeover detail is open, if any (session-only).
    pub fn detail_open(&self) -> Option<Uuid> {
        self.detail_open
    }

    /// Close the session-only detail layer.
    pub fn close_detail(&mut self) {
        self.detail_open = None;
    }

    /// Visible task ids from the queue section query (flat section order).
    pub fn visible_ids(&self) -> VisibleIds {
        let folded = &self.layout().folded;
        self.view_cache.rows(
            self.view_inputs(),
            self.archived_collapsed,
            self.inbox_collapsed,
            folded,
            || {
                visible_row_ids(
                    &self.queue_view(),
                    self.archived_collapsed,
                    self.inbox_collapsed,
                    folded,
                )
            },
        )
    }

    /// Visible tasks in queue section order.
    pub fn visible_tasks(&self) -> Vec<&Task> {
        self.visible_ids()
            .iter()
            .filter_map(|&id| self.snapshot.task(id))
            .collect()
    }

    /// Selected index into the visible list (derived from the id pin).
    pub fn selected_index(&self) -> Option<usize> {
        let id = self.selection_id?;
        self.visible_ids().position(id)
    }

    /// Selected task id, if any. Header rows are chrome, not a task: with one
    /// selected every task verb refuses with `select a task first`.
    pub fn selected_id(&self) -> Option<Uuid> {
        if self.selection_id.is_some_and(is_header_row) {
            None
        } else {
            self.selection_id
        }
    }

    /// Whether the explicit task marking mode is active on this board surface.
    pub fn mark_mode_active(&self) -> bool {
        self.mark_mode
    }

    /// Session-only marked task ids in stable id order.
    pub fn marked_ids(&self) -> &BTreeSet<Uuid> {
        &self.marked_ids
    }

    /// The marked tasks in the order they were marked.
    pub fn marked_in_order(&self) -> Vec<Uuid> {
        self.mark_order
            .iter()
            .copied()
            .filter(|id| self.marked_ids.contains(id))
            .collect()
    }

    /// Number of tasks the next bulk verb will target.
    pub fn marked_count(&self) -> usize {
        self.marked_ids.len()
    }

    pub(in crate::ui::board) fn toggle_selected_mark(&mut self) -> bool {
        let Some(id) = self.selected_id() else {
            return false;
        };
        if !self.visible_ids().contains(&id) {
            return false;
        }
        if self.marked_ids.remove(&id) {
            self.mark_order.retain(|marked| *marked != id);
        } else {
            self.marked_ids.insert(id);
            self.mark_order.push(id);
        }
        true
    }

    pub(in crate::ui::board) fn mark_selected(&mut self) -> bool {
        let Some(id) = self.selected_id() else {
            return false;
        };
        if !self.visible_ids().contains(&id) {
            return false;
        }
        let inserted = self.marked_ids.insert(id);
        if inserted {
            self.mark_order.push(id);
        }
        inserted
    }

    pub(in crate::ui::board) fn toggle_mark_mode(&mut self) {
        if self.mark_mode {
            self.clear_marks();
        } else {
            self.mark_mode = true;
        }
    }

    pub fn clear_marks(&mut self) -> bool {
        let had_mark_state = self.mark_mode || !self.marked_ids.is_empty();
        self.mark_mode = false;
        self.marked_ids.clear();
        self.mark_order.clear();
        had_mark_state
    }

    /// Whether the task list owns input under any open palette or Help card: the palette
    /// offers list-only commands (group, sort, fold) on this, never over a task page.
    pub(in crate::ui::board) fn task_list_under_surfaces(&self) -> bool {
        let list_mode = self.ui.base_mode() == BoardInputMode::Normal
            || (self.focused_surface() == FocusedSurface::Board
                && self.ui.base_mode() == BoardInputMode::TaskPage);
        list_mode && self.ui.project_picker().is_none() && !self.projects_overview()
    }

    /// Whether the Projects view's project rows take the keys: no layer, picker, or form over them.
    pub(crate) fn projects_index_owns_input(&self) -> bool {
        self.input_mode_local() == BoardInputMode::Normal && self.projects_overview()
    }

    /// Whether this model's task list owns resolved input, including while a task page is parked.
    pub fn task_list_owns_input(&self) -> bool {
        self.input_mode_local() == BoardInputMode::Normal && !self.projects_overview()
    }

    /// Whether a status verb currently targets the marked set rather than the cursor.
    pub fn bulk_verb_active(&self) -> bool {
        self.task_list_owns_input() && self.mark_mode && !self.marked_ids.is_empty()
    }

    /// Marked tasks a palette command would act on: the task list under an open palette owns
    /// the marks exactly as [`Self::bulk_verb_active`] would once the palette closes.
    pub(in crate::ui::board) fn marks_under_palette(&self) -> usize {
        let list_underneath = self.ui.base_mode() == BoardInputMode::Normal
            && self.ui.recovery.is_none()
            && self.ui.modal.is_none()
            && !self.projects_overview();
        if list_underneath && self.mark_mode {
            self.marked_ids.len()
        } else {
            0
        }
    }

    /// Mark targets when the task list owns input, otherwise the cursor target.
    pub fn verb_target_ids(&self) -> Vec<Uuid> {
        if self.task_list_owns_input() && self.mark_mode && !self.marked_ids.is_empty() {
            self.marked_ids.iter().copied().collect()
        } else {
            self.selected_id().into_iter().collect()
        }
    }

    /// Current list viewport offset.
    pub fn list_scroll(&self) -> usize {
        self.list_scroll.get()
    }

    pub(in crate::ui::board) fn set_list_scroll(&mut self, offset: usize) {
        self.list_scroll.set(offset);
        self.follow_list.set(false);
    }

    /// This board's archived projects, for one pass over its tasks.
    pub(super) fn archived_projects(&self) -> ArchivedProjects<'_> {
        ArchivedProjects::new(self.snapshot.archived_projects())
    }

    /// Start the desk and project boards from `config.toml`'s `[board]` group, sort, and
    /// message lines, and seed the cursor on the arranged rows. Called once at open (and for
    /// a fresh preview seat); the session's own changes are never written back.
    pub fn set_layout_defaults(&mut self, defaults: crate::agents::BoardDefaults) {
        self.layout_defaults = defaults;
        self.messages_hidden = defaults.messages_hidden;
        self.desk_layout = BoardLayout {
            group: defaults.group,
            sort: defaults.sort,
            folded: BTreeSet::new(),
        };
        self.project_layout = BoardLayout {
            group: defaults.project_group,
            sort: defaults.project_sort,
            folded: BTreeSet::new(),
        };
        if let Some(right) = self.right_seat.as_mut() {
            right.set_layout_defaults(defaults);
        }
        // The open seeded the cursor on the ungrouped order; re-seed it on the arranged
        // rows so a configured group or sort opens at the top.
        self.seed_selection();
    }

    /// Names removed from the assignee picker, as this board last synced them, for tests.
    #[doc(hidden)]
    pub fn hidden_assignee_names(&self) -> &BTreeSet<String> {
        &self.hidden_assignees
    }

    /// Seed selection on open: first visible NEEDS YOU id, else IN MOTION, else ON DECK.
    ///
    /// Honors collapse state via [`Self::visible_ids`]: a seeded row must be one the
    /// renderer painted, or verbs would mutate a task the user cannot see.
    pub(in crate::ui::board) fn seed_selection(&mut self) {
        let visible = self.visible_ids();
        let view = self.queue_view();
        for kind in [
            SectionKind::NeedsYou,
            SectionKind::InMotion,
            SectionKind::OnDeck,
            SectionKind::Inbox,
        ] {
            if let Some(id) = view
                .sections
                .iter()
                .filter(|section| section.kind == kind)
                .flat_map(|section| section.task_ids.iter().copied())
                .find(|id| visible.contains(id))
            {
                self.retarget_selection(Some(id), SelectionRetarget::Reanchor);
                self.follow_list.set(true);
                return;
            }
        }
        if view
            .sections
            .iter()
            .any(|section| section.kind == SectionKind::Inbox)
            && self.inbox_collapsed
        {
            self.retarget_selection(
                Some(queue::INBOX_HEADER_ROW_ID),
                SelectionRetarget::Reanchor,
            );
        } else {
            // Every live row may sit in folded groups: their sub-headers are the only
            // selectable rows left, so rest on the first rather than on nothing.
            let first_header = self
                .visible_ids()
                .iter()
                .copied()
                .find(|id| queue::is_group_header_id(*id));
            self.retarget_selection(first_header, SelectionRetarget::Reanchor);
        }
        self.follow_list.set(true);
    }

    /// The only boundary that may replace the selected task while a task form is retained.
    /// A dirty form keeps both its selection and immutable binding on the same task.
    pub(super) fn retarget_selection(
        &mut self,
        requested: Option<Uuid>,
        source: SelectionRetarget,
    ) -> bool {
        let bound = self.edit_target();
        let bound_is_visible = bound.is_some_and(|id| self.visible_ids().contains(&id));
        let must_keep_dirty_binding = source == SelectionRetarget::Explicit || bound_is_visible;
        if self.task_session_dirty() && must_keep_dirty_binding && requested != bound {
            if bound_is_visible {
                self.selection_id = bound;
            }
            if self.ui.recovery.is_none() {
                self.set_message(DIRTY_TASK_SWITCH_REFUSAL);
            }
            return false;
        }
        if source == SelectionRetarget::Explicit
            && requested != bound
            && self.form.as_ref().is_some_and(BoardForm::is_task)
        {
            let archived = self.snapshot.archived_projects().clone();
            self.form = requested.and_then(|id| {
                self.snapshot.task(id).map(|task| {
                    BoardForm::task(
                        task,
                        self.this_repo.as_deref(),
                        self.snapshot.tasks(),
                        CaptureField::Title,
                        &archived,
                        &self.agent_names,
                    )
                })
            });
            if self.form.is_some() {
                self.set_page(PageFocus::View);
            } else {
                self.ui.set_board();
            }
        }
        self.selection_id = requested;
        true
    }

    /// Re-pin selection after the visible set changes through the shared retarget boundary.
    pub(in crate::ui::board) fn reanchor_selection(
        &mut self,
        previous: Option<Uuid>,
        previous_visible: &[Uuid],
    ) {
        let new_visible = self.visible_ids();
        if self
            .detail_open
            .is_some_and(|id| !new_visible.contains(&id))
        {
            self.close_detail();
        }
        let requested = selection::reanchor(previous, previous_visible, &new_visible);
        // Group headers are selectable chrome, but when a task leaves the view and a
        // real task survives, keep the selection on that task instead of landing on
        // the inbox/archived heading merely because it was nearest by row index.
        let requested = if let (Some(previous), Some(candidate)) = (previous, requested) {
            if !is_header_row(previous)
                && is_header_row(candidate)
                && new_visible.iter().any(|id| !is_header_row(*id))
            {
                nearest_surviving_task(previous, previous_visible, &new_visible).or(Some(candidate))
            } else {
                Some(candidate)
            }
        } else {
            requested
        };
        if !self.retarget_selection(requested, SelectionRetarget::Reanchor) {
            return;
        }
        self.follow_list.set(true);
        // `reanchor` defers when `previous` was `None`; if rows exist again (e.g. CancelSave
        // restored a completed task into the deck), seed rather than leave the pin empty.
        if self.selection_id.is_none() && !new_visible.is_empty() {
            self.seed_selection();
        }
    }

    pub(in crate::ui::board) fn select_next(&mut self) -> bool {
        let ids = self.visible_ids();
        let requested = if ids.is_empty() {
            None
        } else {
            Some(match self.selection_id.and_then(|id| ids.position(id)) {
                Some(i) => ids[(i + 1) % ids.len()],
                None => ids[0],
            })
        };
        if !self.retarget_selection(requested, SelectionRetarget::Explicit) {
            return false;
        }
        self.close_popup();
        self.follow_list.set(true);
        true
    }

    pub(in crate::ui::board) fn select_prev(&mut self) -> bool {
        let ids = self.visible_ids();
        let requested = if ids.is_empty() {
            None
        } else {
            Some(match self.selection_id.and_then(|id| ids.position(id)) {
                Some(0) | None => ids[ids.len() - 1],
                Some(i) => ids[i - 1],
            })
        };
        if !self.retarget_selection(requested, SelectionRetarget::Explicit) {
            return false;
        }
        self.close_popup();
        self.follow_list.set(true);
        true
    }

    pub(in crate::ui::board) fn select_index(&mut self, idx: usize) -> bool {
        let Some(&requested) = self.visible_ids().get(idx) else {
            return false;
        };
        if !self.retarget_selection(Some(requested), SelectionRetarget::Explicit) {
            return false;
        }
        self.close_popup();
        // Nudge only if this row is off-screen; a click on a visible row stays put.
        self.follow_list.set(true);
        true
    }
}
