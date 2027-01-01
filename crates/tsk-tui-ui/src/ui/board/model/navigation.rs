//! Board model submodule: `navigation`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::scope::{archived_path_contains, paths_equivalent};
use crate::ui::input::{
    BoardIntent, COMMAND_SURFACE_HELP_LINE, HELP_SURFACE_HELP_LINE, LAUNCH_CARD_HELP_LINE,
    SAVE_RECOVERY_HELP_LINE,
};
use crate::ui::queue::{BoardFilter, BoardLens, NavTab, ProjectRow};
use crate::ui::tier::{FocusedSurface, WideStage};

use super::*;

pub(in crate::ui::board) const DIRTY_TASK_SWITCH_REFUSAL: &str =
    "save or cancel edits before switching tasks";

/// Said while the text of a board that closed waits on its card: it is nowhere else.
pub(in crate::ui::board) const TYPED_TEXT_REFUSAL: &str =
    "this text is not saved · c copies it, esc discards it";

/// Session-only board location: the three persistent destinations plus the read-only
/// archived focus. Tab digits never shift meaning; slot 2 carries the selected project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::ui::board) enum BoardLocation {
    /// Tab 1: the global overview plus the desk backlog.
    Desk,
    /// Tab 2: the selected project's board (the old project focus).
    Project(PathBuf),
    /// Tab 3: the projects index, or its cross-project thread View.
    Projects,
    /// Read-only focus on an archived project, opened with Enter from the picker's
    /// archived tab (AC-41). Session-only: leaving it hides those tasks again. It
    /// occupies slot 2 while open.
    ArchivedProject(PathBuf),
}

impl BoardLocation {
    pub(in crate::ui::board) fn lens(&self) -> BoardLens<'_> {
        match self {
            Self::Desk => BoardLens::Desk,
            Self::Project(path) => BoardLens::Project(path.as_path()),
            Self::Projects => BoardLens::Projects,
            Self::ArchivedProject(path) => BoardLens::ArchivedProject(path.as_path()),
        }
    }

    pub(in crate::ui::board) fn at_home(&self) -> bool {
        matches!(self, Self::Desk | Self::Projects)
    }
}

/// The projects index's View control: the project overview (default), one
/// cross-project thread's flat task board, or one assignee's.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ProjectsView {
    #[default]
    Overview,
    Thread(String),
    Assignee(String),
}

/// The tabs of the Filter picker (`t` on a project board) and the overview's View picker
/// (`v`): `threads · @assignees`; the desk filter (`t` on the desk): `threads · projects`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FilterTab {
    #[default]
    Threads,
    Assignees,
    Projects,
    /// The machines tasks are on. Only on a board linked to others.
    Environments,
}

impl FilterTab {
    /// The tab's word in a picker's tab row.
    pub(in crate::ui) fn word(self) -> &'static str {
        match self {
            Self::Threads => "threads",
            Self::Assignees => "@assignees",
            Self::Projects => "projects",
            Self::Environments => "environments",
        }
    }
}

impl BoardModel {
    /// Presenter / pane title string.
    pub fn title(&self) -> &'static str {
        BOARD_TITLE
    }

    /// Resolved invocation repository used for scope-changing task edits.
    /// The directory this board was opened in was the project `from` and is `to` now: follow it
    /// wherever the session stands on it.
    pub fn project_became(&mut self, from: &str, to: &str) {
        let moved = |path: &mut PathBuf| {
            if path.as_os_str() == from {
                *path = PathBuf::from(to);
            }
        };
        self.this_repo.iter_mut().for_each(moved);
        self.selected_project.iter_mut().for_each(moved);
        if let BoardLocation::Project(path) = &mut self.board_location {
            moved(path);
        }
        if let Some(TaskScope::Project { path }) = &mut self.session_default_scope {
            if path == from {
                *path = to.to_string();
            }
        }
        if let Some(right) = self.right_seat.as_deref_mut() {
            right.project_became(from, to);
        }
    }

    pub fn this_repo(&self) -> Option<&Path> {
        self.this_repo.as_deref()
    }

    /// Whether the persistent tabs read as "home" surfaces (quick-add scope defaults).
    pub fn at_home(&self) -> bool {
        self.board_location.at_home()
    }

    /// Which navigation tab is active right now.
    pub fn nav_tab(&self) -> NavTab {
        match &self.board_location {
            BoardLocation::Desk => NavTab::Desk,
            BoardLocation::Project(_) | BoardLocation::ArchivedProject(_) => NavTab::ProjectBoard,
            BoardLocation::Projects => NavTab::Projects,
        }
    }

    /// Switch to a navigation tab. `NavTab::ProjectBoard` with no selected project is
    /// answered by the caller (the project picker opens instead — the slot never
    /// changes meaning). Returns whether the board moved.
    pub(in crate::ui::board) fn select_nav_tab(&mut self, tab: NavTab) -> bool {
        let target = match tab {
            NavTab::Desk => BoardLocation::Desk,
            NavTab::Projects => BoardLocation::Projects,
            NavTab::ProjectBoard => {
                let Some(path) = self.selected_project.clone() else {
                    return false;
                };
                BoardLocation::Project(path)
            }
        };
        if self.board_location == target {
            return false;
        }
        // AC-45: `1`/`3` from the read-only archived focus leave it, which hides that
        // project's tasks again. (`2` stays put: the archived focus already occupies
        // slot 2.)
        if self.focus_is_archived() {
            let previous_visible = self.visible_ids();
            self.search_query.clear();
            self.search_pinned = false;
            self.board_location = target;
            self.reanchor_selection(None, &previous_visible);
            self.seed_selection();
            return true;
        }
        self.switch_location(target);
        true
    }

    /// Whether the projects overview owns the wide slider's project-preview stages.
    pub fn projects_overview(&self) -> bool {
        matches!(self.board_location, BoardLocation::Projects)
            && matches!(self.projects_view, ProjectsView::Overview)
    }

    /// Whether the projects overview owns a transient preview seat.
    pub(crate) fn projects_preview_active(&self) -> bool {
        self.frame_wide()
            && self.projects_overview()
            && matches!(self.wide_stage, WideStage::Split | WideStage::Rail)
    }

    /// Record whether the app's current frame paints a wide split presentation.
    /// The stage and right-seat session remain parked when this is false.
    pub fn set_frame_wide(&self, wide: bool) {
        self.frame_wide.set(wide);
    }

    pub fn frame_wide(&self) -> bool {
        self.frame_wide.get()
    }

    /// Whether the right project board is the active input seat.
    pub fn project_right_seat_focused(&self) -> bool {
        self.frame_wide()
            && self.projects_overview()
            && matches!(self.wide_stage, WideStage::Rail)
            && self.right_seat.is_some()
    }

    /// The project-board session currently painted in the right column, if one is bound.
    pub fn right_seat(&self) -> Option<&BoardModel> {
        self.right_seat.as_deref()
    }

    /// Mutable board session that owns keyboard, mouse, and modal dispatch.
    // Public only so tests/demo_parity.rs can drive the project preview seat.
    #[doc(hidden)]
    pub fn input_target_mut(&mut self) -> &mut BoardModel {
        if self.project_right_seat_focused() {
            self.right_seat
                .as_deref_mut()
                .expect("focused project rail has a right seat")
        } else {
            self
        }
    }

    /// The retained project preview, whether or not it currently owns input.
    pub fn preview_seat_mut(&mut self) -> Option<&mut BoardModel> {
        self.right_seat.as_deref_mut()
    }

    /// Rebuild the right project board for the index cursor. A same-project seat keeps its
    /// selection, scroll, drawer, peek, and page session; a changed project refuses when that
    /// seat owns unsaved work rather than dropping the form behind the cursor.
    pub fn bind_project_preview(&mut self) -> bool {
        if !self.projects_overview() {
            self.right_seat = None;
            return false;
        }
        let Some(row) = self.selected_project_row() else {
            self.right_seat = None;
            return false;
        };
        let path = PathBuf::from(row.path);
        let same = self.right_seat.as_ref().is_some_and(|right| {
            right.active_project().is_some_and(|active| {
                paths_equivalent(&active.to_string_lossy(), &path.to_string_lossy())
            })
        });
        if same {
            return true;
        }
        if self
            .right_seat
            .as_ref()
            .is_some_and(|right| right.has_unsaved_work())
        {
            self.set_message(DIRTY_TASK_SWITCH_REFUSAL);
            return false;
        }
        // A rebind shares the snapshot. The same-path fast return above still matters:
        // cursor movement and background syncs keep the existing seat's session.
        let mut right =
            BoardModel::from_snapshot(Arc::clone(&self.snapshot), self.this_repo.clone());
        right.hidden_assignees = self.hidden_assignees.clone();
        right.agent_names = self.agent_names.clone();
        right.set_layout_defaults(self.layout_defaults);
        right.messages_hidden = self.messages_hidden;
        right.viewed = self.viewed.clone();
        right.board_location = BoardLocation::Project(path.clone());
        right.selected_project = Some(path);
        right.preview_seat = true;
        right.clock = self.clock;
        right.selection_id = None;
        right.chrome.update_notice = self.chrome.update_notice.clone();
        right.chrome.store_trouble = self.chrome.store_trouble.clone();
        right.chrome.home_standing = self.chrome.home_standing.clone();
        right.chrome.sync_trouble = self.chrome.sync_trouble.clone();
        right.bulk_dispatch = self.bulk_dispatch.clone();
        right.replies = self.replies.clone();
        right.workspace_closes = self.workspace_closes.clone();
        right.review_launch = self.review_launch.clone();
        right.focus = self.focus.clone();
        right.cleanup_run = self.cleanup_run.clone();
        right.linked_branches = self.linked_branches.clone();
        right.env_links = self.env_links.clone();
        right.homes = self.homes.clone();
        right.of_the_owner = self.of_the_owner;
        right.attach_worker_waker(self.worker_waker.clone());
        right.seed_selection();
        self.right_seat = Some(Box::new(right));
        true
    }

    /// Open the first project preview when a project row is selected from the full index.
    pub fn open_project_preview(&mut self) -> bool {
        if !self.projects_overview() || self.wide_stage != WideStage::FullBoard {
            return false;
        }
        if !self.bind_project_preview() {
            return false;
        }
        self.wide_stage = WideStage::Split;
        true
    }

    /// Clear right-seat chrome that belongs to a focused Rail visit, while retaining the
    /// same-project board session (selection, scroll, drawer, peek, and page form).
    pub(crate) fn clear_project_preview_ephemeral_state(&mut self) {
        let Some(right) = self.right_seat.as_deref_mut() else {
            return;
        };
        right.chrome.clear_ephemeral_for_preview_exit();
        if let Some(recovery) = right.ui.recovery.as_mut() {
            recovery.suspended = None;
        }
        right.clear_marks();
        right.gesture.clear_all();
    }

    /// Drop the projects overview's transient right-column session.
    pub fn drop_project_preview(&mut self) {
        self.right_seat = None;
    }

    /// Move to `target` through the one shared guarded transition: reanchor by the
    /// previous visible order, clear a project-scoped thread filter when the project
    /// changes, and never touch open forms or save-recovery state.
    pub(in crate::ui::board) fn switch_location(&mut self, target: BoardLocation) {
        if self.board_location == target {
            return;
        }
        let previous_visible = self.visible_ids();
        let previous = self.selection_id;
        self.search_query.clear();
        self.search_pinned = false;
        if self.ui.base_mode() == BoardInputMode::Search {
            self.ui.set_board();
        }
        let same_project = matches!(
            (&self.board_location, &target),
            (BoardLocation::Project(a), BoardLocation::Project(b))
                if paths_equivalent(&a.to_string_lossy(), &b.to_string_lossy())
        );
        if same_project {
            // Equivalent spellings are the same stored project identity. Do not rewrite the
            // selected path merely because a host supplied an alias. The transition still
            // clears its local thread filter.
            self.filter = BoardFilter::default();
            return;
        }
        self.filter = BoardFilter::default();
        let preview_transition = self.right_seat.is_some()
            || matches!(self.board_location, BoardLocation::Projects)
            || matches!(target, BoardLocation::Projects);
        if preview_transition {
            self.right_seat = None;
            self.wide_stage = WideStage::FullBoard;
            self.stage_origin = None;
        }
        self.board_location = target;
        self.reanchor_selection(previous, &previous_visible);
    }

    /// The selected project scope carried by slot 2, independent of the active surface.
    pub fn selected_project(&self) -> Option<&Path> {
        self.selected_project.as_deref()
    }

    pub fn active_project(&self) -> Option<&Path> {
        match &self.board_location {
            BoardLocation::Project(path) | BoardLocation::ArchivedProject(path) => {
                Some(path.as_path())
            }
            BoardLocation::Desk | BoardLocation::Projects => None,
        }
    }

    pub(super) fn is_archived_project_path(&self, path: &Path) -> bool {
        let path = path.to_string_lossy();
        archived_path_contains(self.snapshot.archived_projects(), &path)
    }

    /// The names projects show under on this board: title, else folder name.
    pub fn project_names(&self) -> crate::scope::ProjectNames<'_> {
        crate::scope::ProjectNames::new(self.snapshot.project_titles())
    }

    /// The name the project at `path` shows under: its title, else its folder name.
    pub fn project_name(&self, path: &Path) -> String {
        let path = path.to_string_lossy();
        self.project_names().name(&path).to_string()
    }

    /// Whether a layered Escape has reached the visible main board root.
    ///
    /// A task form parked behind `FullBoard` does not stop this from being a root Escape: the
    /// application quit guard sees that retained draft and refuses before the reducer can leave.
    pub fn root_escape_requests_quit(&self) -> bool {
        // Resizing parks the slider session without painting its right column. A narrow
        // board (or projects index) is already at its visible root, not one Esc away.
        let parked_board =
            !self.frame_wide() && (self.wide_stage == WideStage::Split || self.projects_overview());
        !self.preview_seat
            && !self.focus_is_archived()
            && self.input_mode_local() == BoardInputMode::Normal
            && (self.wide_stage == WideStage::FullBoard || parked_board)
            && self.ui.overrides.palette.is_none()
            && self.ui.recovery.is_none()
            && self.ui.modal.is_none()
            && self.ui.picker.is_none()
            && self.detail_open.is_none()
            && self.search_query.is_empty()
            && !self.inbox_header_selected()
            && !self.archived_header_selected()
    }

    /// Present the existing draft-preservation refusal when quitting would lose work.
    pub fn refuse_quit_with_unsaved_work(&mut self) -> bool {
        if !self.has_unsaved_work() {
            return false;
        }
        self.set_message(match self.typed_card() {
            Some(_) => TYPED_TEXT_REFUSAL,
            None => DIRTY_TASK_SWITCH_REFUSAL,
        });
        true
    }

    /// Whether leaving the current surface would discard or hide an unsaved draft.
    pub fn has_unsaved_work(&self) -> bool {
        if self
            .right_seat
            .as_ref()
            .is_some_and(|right| right.has_unsaved_work())
        {
            return true;
        }
        if self.task_session_dirty()
            || self.ui.row_reply().is_some()
            || self.quick_add_save.is_some()
            || self.task_edit_save.is_some()
            || self.typed_card().is_some()
        {
            return true;
        }
        let underlying_mode = self.ui.base_mode_without_help_or_search();
        if self.form.is_some() && underlying_mode != BoardInputMode::TaskPage {
            return true;
        }
        self.quick_add
            .as_ref()
            .is_some_and(|quick_add| !quick_add.title.value().is_empty())
    }

    /// True while the board is in the read-only focus on an archived project (AC-41).
    pub fn focus_is_archived(&self) -> bool {
        matches!(self.board_location, BoardLocation::ArchivedProject(_))
    }

    /// The archived project this session is focused on, if any.
    pub fn archived_focus(&self) -> Option<&Path> {
        match &self.board_location {
            BoardLocation::ArchivedProject(path) => Some(path.as_path()),
            _ => None,
        }
    }

    /// The refusal every mutating verb paints in read-only focus (AC-42).
    pub(in crate::ui::board) fn archived_focus_refusal(&self) -> Option<String> {
        let name = self.project_name(self.archived_focus()?);
        Some(format!(
            "project {name} is archived \u{b7} ctrl+u unarchive"
        ))
    }

    /// Leave the read-only archived focus for the desk (AC-45).
    pub(in crate::ui::board) fn leave_archived_focus(&mut self) {
        let previous_visible = self.visible_ids();
        self.clear_marks();
        self.search_query.clear();
        self.search_pinned = false;
        self.board_location = BoardLocation::Desk;
        self.reanchor_selection(None, &previous_visible);
        self.seed_selection();
        self.clear_message();
    }

    /// Turn a read-only focus into the ordinary project focus on the same project
    /// (AC-43), keeping the selection where the user left it.
    pub(in crate::ui::board) fn enter_project_focus(&mut self, path: PathBuf) {
        self.selected_project = Some(path.clone());
        let previous_visible = self.visible_ids();
        let previous = self.selection_id;
        self.search_query.clear();
        self.search_pinned = false;
        self.board_location = BoardLocation::Project(path);
        self.reanchor_selection(previous, &previous_visible);
    }

    /// Open the read-only focus on `path` (AC-41). Session-only: nothing persists.
    pub(in crate::ui::board) fn open_archived_focus(&mut self, path: PathBuf) {
        self.selected_project = None;
        self.close_popup();
        let previous_visible = self.visible_ids();
        let previous = self.selection_id;
        self.search_query.clear();
        self.search_pinned = false;
        self.board_location = BoardLocation::ArchivedProject(path);
        self.reanchor_selection(previous, &previous_visible);
        if self.selection_id.is_none() {
            self.seed_selection();
        }
    }

    /// The active destination's right-side control kind, when one is painted.
    pub fn nav_chip_kind(&self) -> Option<crate::ui::render::NavChipKind> {
        Some(match (&self.board_location, self.projects_view()) {
            (BoardLocation::Project(_) | BoardLocation::Desk, _) => {
                crate::ui::render::NavChipKind::ThreadFilter
            }
            (BoardLocation::Projects, _) => crate::ui::render::NavChipKind::ProjectsView,
            _ => return None,
        })
    }

    /// Surface that currently owns keyboard and pointer routing, derived from the stage.
    pub fn focused_surface(&self) -> FocusedSurface {
        self.wide_stage.focused_surface()
    }

    /// Focused surface inside the seat that currently owns input. The outer projects Rail remains
    /// task-shaped for layout, while its right board can still be a board-shaped surface.
    pub fn input_focused_surface(&self) -> FocusedSurface {
        self.right_seat
            .as_deref()
            .filter(|_| self.project_right_seat_focused())
            .map_or_else(|| self.focused_surface(), BoardModel::focused_surface)
    }

    /// Whether a capture draft (quick-add expanded with `Tab`) owns the frame. The draft is
    /// neither the board nor a task, so the wide slider has no column for it: while it is open
    /// the frame is painted and pointer-routed as a single surface at every width.
    pub fn capture_draft_open(&self) -> bool {
        self.form.as_ref().is_some_and(|form| !form.is_task())
    }

    /// Live responsive geometry for `area`: the slider stage, unless a capture draft owns the
    /// frame (see [`Self::capture_draft_open`]).
    pub fn responsive_geometry(
        &self,
        area: ratatui_core::layout::Rect,
    ) -> crate::ui::tier::ResponsiveGeometry {
        use crate::ui::tier::{
            resolve, resolve_responsive, ResponsiveGeometry, ResponsivePresentation,
        };
        if self.capture_draft_open() {
            return ResponsiveGeometry {
                presentation: ResponsivePresentation::SingleBoard,
                board: area,
                rule: ratatui_core::layout::Rect::default(),
                task: ratatui_core::layout::Rect::default(),
                density: resolve(area.width, area.height).tier,
            };
        }
        resolve_responsive(area.width, area.height, self.wide_stage)
    }

    /// Session-only wide-slider stage. The board always opens in `FullBoard`.
    pub fn wide_stage(&self) -> WideStage {
        self.wide_stage
    }

    /// Wide stage of the seat that currently owns keyboard input. The outer stage remains the
    /// layout stage, while a focused project preview may be in its own FullTask page.
    pub fn input_stage(&self) -> WideStage {
        if self.preview_seat {
            return if self.wide_stage == WideStage::FullTask
                && self.input_mode_local() == BoardInputMode::TaskPage
            {
                WideStage::FullTask
            } else {
                WideStage::Rail
            };
        }
        self.right_seat
            .as_deref()
            .filter(|_| self.project_right_seat_focused())
            .map_or(self.wide_stage, |right| right.input_stage())
    }

    pub(super) fn project_right_board_at_root(&self) -> bool {
        self.project_right_seat_focused()
            && self.right_seat.as_ref().is_some_and(|right| {
                matches!(right.wide_stage, WideStage::FullBoard | WideStage::Rail)
                    && right.input_mode() == BoardInputMode::Normal
                    && right.ui.overrides.palette.is_none()
                    && right.ui.recovery.is_none()
                    && right.ui.modal.is_none()
                    && right.detail_open.is_none()
            })
    }

    /// Whether an otherwise-unhandled Escape on the nested project board should return focus to
    /// the projects index. A pinned search consumes Escape before the stage transition.
    pub fn project_right_board_leave_requested(&self) -> bool {
        self.project_right_board_at_root()
            && self
                .right_seat
                .as_ref()
                .is_some_and(|right| !right.search_pinned)
    }

    /// Whether the left stage arrow should return from the nested project board to its index.
    /// Unlike Escape, stage arrows do not clear a pinned search first.
    pub fn project_right_board_arrow_leave_requested(&self) -> bool {
        self.project_right_board_at_root()
    }

    /// Stage the full task page returns to on `Esc`, while one is remembered.
    pub fn stage_origin(&self) -> Option<WideStage> {
        self.stage_origin
    }

    /// Open one thread's cross-project view, as picking it in the projects tab does.
    pub(in crate::ui::board) fn open_thread_view(&mut self, name: String) {
        self.open_projects_view(ProjectsView::Thread(name));
    }

    /// Open one assignee's cross-project `@name` view, as picking it in the projects tab does.
    pub(in crate::ui::board) fn open_assignee_view(&mut self, name: String) {
        self.open_projects_view(ProjectsView::Assignee(name));
    }

    fn open_projects_view(&mut self, view: ProjectsView) {
        let previous_visible = self.visible_ids();
        let previous = self.selection_id;
        self.switch_location(BoardLocation::Projects);
        self.projects_view = view;
        self.search_query.clear();
        self.search_pinned = false;
        self.projects_selected = 0;
        self.wide_stage = WideStage::FullBoard;
        self.stage_origin = None;
        self.drop_project_preview();
        self.reanchor_selection(previous, &previous_visible);
    }

    /// Follow what the preview seat found out on its own: a `z` pressed there, a machine chosen
    /// there, and whether the store could be read. The outer board and the next seat then say the same, and one read
    /// that succeeds clears every copy. The outer board's own changes already reached the seat.
    pub fn adopt_seat_messages(&mut self) {
        if let Some(right) = self.right_seat.as_deref() {
            self.messages_hidden = right.messages_hidden;
            self.viewed.clone_from(&right.viewed);
            self.chrome
                .store_trouble
                .clone_from(&right.chrome.store_trouble);
        }
    }

    /// Take the preview seat's pending request for this (outer) board.
    pub fn take_outer_request(&mut self) -> Option<BoardIntent> {
        self.right_seat
            .as_mut()
            .and_then(|right| right.outer_request.take())
    }

    /// The projects index's current View control.
    pub fn projects_view(&self) -> &ProjectsView {
        &self.projects_view
    }

    /// The help card's focused search query.
    pub fn help_query(&self) -> &str {
        self.ui.help().map_or("", |help| help.query.as_str())
    }

    /// The help card's scroll offset.
    pub fn help_scroll(&self) -> usize {
        self.ui.help().map_or(0, |help| help.scroll)
    }

    /// Compact key legend for a modal surface; the board itself has its verb bar instead.
    pub fn help_line(&self) -> &'static str {
        match self.input_mode() {
            BoardInputMode::Palette => COMMAND_SURFACE_HELP_LINE,
            BoardInputMode::SaveRecovery => SAVE_RECOVERY_HELP_LINE,
            BoardInputMode::LaunchCard => LAUNCH_CARD_HELP_LINE,
            BoardInputMode::Help => HELP_SURFACE_HELP_LINE,
            BoardInputMode::Search => crate::ui::input::SEARCH_HELP_LINE,
            _ => "",
        }
    }

    /// The active lens's search query.
    pub fn search_query(&self) -> &str {
        &self.search_query
    }

    /// Whether the current query is pinned while normal board keys own input.
    pub fn search_pinned(&self) -> bool {
        self.search_pinned
    }

    /// The index rows the current query leaves visible (owned copy: rows are small).
    pub fn project_rows(&self) -> Vec<ProjectRow> {
        self.queue_view().projects.clone()
    }

    /// The index cursor, clamped to the rows the current query leaves visible.
    pub fn projects_cursor(&self) -> usize {
        let len = self.queue_view().projects.len();
        self.projects_selected.min(len.saturating_sub(1))
    }

    /// The index row the cursor rests on.
    pub fn selected_project_row(&self) -> Option<ProjectRow> {
        let view = self.queue_view();
        let cursor = self
            .projects_selected
            .min(view.projects.len().saturating_sub(1));
        view.projects.get(cursor).cloned()
    }

    pub(in crate::ui::board) fn move_projects_cursor(&mut self, forward: bool) -> bool {
        let len = self.queue_view().projects.len();
        if len == 0 {
            self.projects_selected = 0;
            return false;
        }
        let previous = self.projects_selected;
        self.projects_selected = if forward {
            (self.projects_selected + 1) % len
        } else {
            self.projects_selected.checked_sub(1).unwrap_or(len - 1)
        };
        // Preview opening is presentation-dependent and belongs to the app input boundary,
        // where the responsive width is known. A model cursor move must stay harmless on a
        // narrow frame; an already-open wide preview still rebinds its seat here.
        if self.projects_preview_active() && !self.bind_project_preview() {
            self.projects_selected = previous;
            return false;
        }
        true
    }

    /// Set the session destination through the picker. `None` (the desk choice) goes
    /// to tab 1, never to the index.
    pub fn set_selected_project(&mut self, project: Option<PathBuf>) {
        self.set_board_scope(match project {
            None => ProjectScopeOption::Home,
            Some(path) => ProjectScopeOption::Project(path),
        });
    }

    pub(in crate::ui::board) fn set_board_scope(&mut self, scope: ProjectScopeOption) {
        self.close_popup();
        self.search_query.clear();
        self.search_pinned = false;
        if self.ui.base_mode() == BoardInputMode::Search {
            self.ui.set_board();
        }
        match scope {
            ProjectScopeOption::Home => {
                self.selected_project = None;
                self.switch_location(BoardLocation::Desk);
            }
            ProjectScopeOption::Project(path) => {
                self.selected_project = Some(path.clone());
                self.switch_location(BoardLocation::Project(path));
            }
        }
    }
}
