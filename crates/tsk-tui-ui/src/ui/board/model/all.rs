//! The list of all Homes. It is a view alone: no board is put into another one. Each Home has a board of
//! its own behind it, which has the cursor while that is on a row of it, and every draft, card and save.
//! What the boards have in common here is only how the list is looked at (`Lens`).

use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;

use uuid::Uuid;

use super::homes::HomeStatus;
use super::*;
use crate::scope::ProjectNames;
use crate::ui::envs::EnvLinks;
use crate::ui::queue::{
    is_fold_header_id, merge_boards, project_row_id, AllQueue, GroupBy, HomeQueue, HomeRow, NavTab,
    QueueView, SectionKind, SortBy,
};
use crate::ui::terminal_text;

/// What the list shows of one Home whose board is open.
#[derive(Debug, Clone)]
pub struct AllHome {
    pub slot: Uuid,
    pub name: String,
    /// What the owner goes by there.
    pub owner: Option<String>,
    pub(in crate::ui::board) snapshot: Arc<BoardSnapshot>,
    pub(in crate::ui::board) links: EnvLinks,
    pub(in crate::ui::board) view: Rc<QueueView>,
    pub(in crate::ui::board) marked: BTreeSet<Uuid>,
    pub(in crate::ui::board) folded: BTreeSet<Uuid>,
    /// There is a change that this Home did not take.
    has_trouble: bool,
}

impl AllHome {
    /// Whether nothing of it changed. Both are held, so the same place is the same thing.
    fn is_as(&self, other: &Self) -> bool {
        self.slot == other.slot
            && self.name == other.name
            && self.owner == other.owner
            && Arc::ptr_eq(&self.snapshot, &other.snapshot)
            && self.links == other.links
            && Rc::ptr_eq(&self.view, &other.view)
            && self.marked == other.marked
            && self.folded == other.folded
            && self.has_trouble == other.has_trouble
    }
}

/// How the list is folded and sorted, for which order it was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Order {
    sort: SortBy,
    archived_collapsed: bool,
    inbox_collapsed: bool,
}

/// The boards of all open Homes as one list.
#[derive(Debug, Clone)]
pub struct AllView {
    homes: Vec<AllHome>,
    order: Order,
    queue: AllQueue,
    /// The rows the cursor may rest on.
    rows: Rc<[HomeRow]>,
}

/// The boards of `homes` in one order. Each goes by its own names.
fn merged(homes: &[AllHome], sort: SortBy) -> AllQueue {
    let names = homes.iter();
    let names = names.map(|home| ProjectNames::new(home.snapshot.project_titles()));
    let names: Vec<_> = names.collect();
    let board = |(home, names)| {
        let home: &AllHome = home;
        HomeQueue {
            home: home.slot,
            view: &home.view,
            tasks: home.snapshot.tasks(),
            names,
        }
    };
    let boards: Vec<_> = homes.iter().zip(&names).map(board).collect();
    merge_boards(&boards, sort)
}

impl AllView {
    /// `homes` as `lens` looks at them. Gives back `last` when that is still so.
    pub fn of(homes: Vec<AllHome>, lens: &BoardModel, last: Option<&Rc<Self>>) -> Rc<Self> {
        let order = Order {
            sort: lens.layout().sort,
            archived_collapsed: lens.archived_collapsed,
            inbox_collapsed: lens.inbox_collapsed,
        };
        let is_same = |last: &&Rc<Self>| {
            last.order == order
                && last.homes.len() == homes.len()
                && last.homes.iter().zip(&homes).all(|(a, b)| a.is_as(b))
        };
        if let Some(last) = last.filter(is_same) {
            return Rc::clone(last);
        }
        let queue = merged(&homes, order.sort);
        let folded = |header: HomeRow| {
            let mut homes = homes.iter();
            homes.any(|home| home.slot == header.home && home.folded.contains(&header.id))
        };
        let rows = queue.visible_rows(order.archived_collapsed, order.inbox_collapsed, folded);
        Rc::new(Self {
            homes,
            order,
            queue,
            rows: rows.into(),
        })
    }

    pub fn homes(&self) -> &[AllHome] {
        &self.homes
    }

    pub(in crate::ui::board) fn queue(&self) -> &AllQueue {
        &self.queue
    }

    /// The rows the cursor may rest on, in order.
    pub fn rows(&self) -> &Rc<[HomeRow]> {
        &self.rows
    }

    /// How many projects each Home has, in the order that the list has them.
    pub fn projects(&self) -> impl Iterator<Item = (Uuid, usize)> + '_ {
        let count = |home: &AllHome| (home.slot, home.view.projects.len());
        self.homes.iter().map(count)
    }

    /// The Home that has marked tasks, and how many. Only one ever has.
    pub fn marks(&self) -> Option<(&AllHome, usize)> {
        let mut homes = self.homes.iter();
        let marked = homes.find(|home| !home.marked.is_empty())?;
        Some((marked, marked.marked.len()))
    }

    /// What there is to fold, on all Homes together. `None` when that is nothing.
    pub fn folds(&self) -> Option<AllFolds> {
        let is_there = |kind| {
            self.queue
                .sections
                .iter()
                .any(|section| section.kind == kind)
        };
        let groups = || {
            let sections = self.queue.sections.iter();
            sections.flat_map(|section| section.groups.iter())
        };
        let (has_inbox, has_archived) = (
            is_there(SectionKind::Inbox),
            is_there(SectionKind::Archived),
        );
        let is_folded = |header: HomeRow| {
            let mut homes = self.homes.iter();
            homes.any(|home| home.slot == header.home && home.folded.contains(&header.id))
        };
        let has_any = has_inbox || has_archived || groups().next().is_some();
        has_any.then(|| AllFolds {
            is_open: groups().any(|group| !is_folded(group.header()))
                || has_inbox && !self.order.inbox_collapsed
                || has_archived && !self.order.archived_collapsed,
            has_inbox,
            has_archived,
        })
    }

    /// The Homes that did not take a change, for the palette.
    pub(in crate::ui::board) fn in_trouble(&self) -> impl Iterator<Item = (Uuid, String)> + '_ {
        let homes = self.homes.iter().filter(|home| home.has_trouble);
        homes.map(|home| (home.slot, home.name.clone()))
    }
}

/// What `F` finds to fold on the list of all Homes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AllFolds {
    /// Some of it is open, so all of it is folded next.
    pub is_open: bool,
    has_inbox: bool,
    has_archived: bool,
}

/// How the list is looked at, which is the same for every Home on it.
#[derive(Debug, Clone)]
pub struct Lens {
    location: BoardLocation,
    drawer_open: bool,
    archived_collapsed: bool,
    inbox_collapsed: bool,
    query: String,
    pinned: bool,
    group: GroupBy,
    sort: SortBy,
    project_sort: ProjectSort,
    messages_hidden: bool,
    wide_stage: WideStage,
    frame_wide: bool,
    mark_mode: bool,
    /// Only for the board that gets the cursor.
    is_searching: bool,
    scroll: usize,
    follow: bool,
}

impl Lens {
    /// The same with the keys on the list, as whatever was open beside it or over it closed. A project by
    /// itself is of one Home, and never what the list goes back to.
    pub fn on_the_list(self) -> Self {
        let location = match self.location {
            BoardLocation::Project(_) | BoardLocation::ArchivedProject(_) => BoardLocation::Desk,
            location @ (BoardLocation::Desk | BoardLocation::Projects) => location,
        };
        let wide_stage = match self.wide_stage {
            WideStage::Rail => WideStage::Split,
            WideStage::FullTask => WideStage::FullBoard,
            stage @ (WideStage::FullBoard | WideStage::Split) => stage,
        };
        Self {
            location,
            wide_stage,
            ..self
        }
    }
}

/// What a board said last, to be said on another one that shows from now on.
#[derive(Debug, Clone, Default)]
pub struct Said {
    message: Option<String>,
    message_of: Option<Uuid>,
    expires_at: Option<Instant>,
    restore: Option<String>,
    restore_of: Option<Uuid>,
    delete: Option<chrome_state::DeleteNotice>,
    delete_expires_at: Option<Instant>,
}

impl BoardModel {
    /// The board of the same Home on the list of all of them. It begins with the settings of this one,
    /// and shows nothing of where this one was opened.
    pub fn on_all(&self) -> Self {
        let mut model = Self::from_snapshot(Arc::clone(&self.snapshot), self.this_repo.clone());
        model.selected_project = None;
        model.homes = self.homes.clone();
        model.homes.is_on_all = true;
        model.hidden_assignees = self.hidden_assignees.clone();
        model.agent_names = self.agent_names.clone();
        model.session_default_scope = self.session_default_scope.clone();
        model.clock = self.clock;
        model.of_the_owner = self.of_the_owner;
        model.env_links = self.env_links.clone();
        model.linked_branches = self.linked_branches.clone();
        model.chrome.update_notice = self.chrome.update_notice.clone();
        model.chrome.store_trouble = self.chrome.store_trouble.clone();
        model.chrome.home_standing = self.chrome.home_standing.clone();
        model.chrome.sync_trouble = self.chrome.sync_trouble.clone();
        model.update_check = self.update_check.clone();
        model.launch_card_shown = true;
        model.set_layout_defaults(self.layout_defaults);
        model
    }

    /// Whether this is the board of one Home on the list of all of them.
    pub fn is_on_all(&self) -> bool {
        self.homes.is_on_all
    }

    /// The same, for a board that is only the place of one that is not open.
    pub fn set_on_all(&mut self, is_on_all: bool) {
        self.homes.is_on_all = is_on_all;
    }

    /// The list of all Homes, on the board that has the cursor.
    pub fn all_view(&self) -> Option<&Rc<AllView>> {
        self.homes.all.as_ref()
    }

    /// Show `view` in the place of this board's own list, or no such list any more.
    pub fn set_all_view(&mut self, view: Option<Rc<AllView>>) {
        // The project beside the list has a palette of its own, and keeps nothing of a Home that closed.
        if let Some(right) = self.right_seat.as_deref_mut() {
            right.set_all_view(view.clone());
        }
        let is_same = match (&self.homes.all, &view) {
            (Some(last), Some(view)) => Rc::ptr_eq(last, view),
            (None, None) => true,
            _ => false,
        };
        if !is_same {
            self.homes.all = view;
            self.request_repaint();
        }
    }

    /// What `ctrl+u` does on the list of all Homes, by the very choice that the key goes by.
    pub fn set_undo_told(&mut self, undo: Option<String>) {
        if let Some(right) = self.right_seat.as_deref_mut() {
            right.set_undo_told(undo.clone());
        }
        if self.homes.undo != undo {
            self.homes.undo = undo;
            self.request_repaint();
        }
    }

    pub(in crate::ui::board) fn undo_told(&self) -> Option<&str> {
        self.homes.undo.as_deref()
    }

    /// Where the project that `row` names is on the list of this Home now. It may have moved, or be gone.
    pub fn project_at(&self, row: HomeRow) -> Option<usize> {
        let view = self.queue_view();
        let mut projects = view.projects.iter();
        projects.position(|project| project_row_id(&project.path) == row.id)
    }

    /// What the list of all Homes shows of this one, which is `name` here. Its own names have to be in use.
    pub fn as_part_of_all(&self, slot: Uuid, name: &str, owner: Option<String>) -> AllHome {
        AllHome {
            slot,
            // It is painted as it is.
            name: terminal_text(name),
            owner,
            snapshot: Arc::clone(&self.snapshot),
            links: self.env_links.now(),
            view: self.queue_view(),
            marked: self.marked_ids.clone(),
            folded: self.layout().folded.clone(),
            has_trouble: self.chrome.sync_trouble.is_some(),
        }
    }

    pub fn lens(&self) -> Lens {
        Lens {
            location: self.board_location.clone(),
            drawer_open: self.drawer_open,
            archived_collapsed: self.archived_collapsed,
            inbox_collapsed: self.inbox_collapsed,
            query: self.search_query.clone(),
            pinned: self.search_pinned,
            group: self.desk_layout.group,
            sort: self.desk_layout.sort,
            project_sort: self.project_sort,
            messages_hidden: self.messages_hidden,
            wide_stage: self.wide_stage,
            frame_wide: self.frame_wide(),
            mark_mode: self.mark_mode,
            is_searching: self.ui.base_mode() == BoardInputMode::Search,
            scroll: self.list_scroll.get(),
            follow: self.follow_list.get(),
        }
    }

    /// Look at this board as the one with the cursor is looked at.
    pub fn look_through(&mut self, lens: &Lens) {
        if self.board_location != lens.location {
            self.right_seat = None;
            self.board_location = lens.location.clone();
        }
        if self.search_query != lens.query {
            self.search_query.clone_from(&lens.query);
            self.projects_selected = 0;
        }
        self.search_pinned = lens.pinned;
        self.drawer_open = lens.drawer_open;
        self.archived_collapsed = lens.archived_collapsed;
        self.inbox_collapsed = lens.inbox_collapsed;
        if self.desk_layout.group != lens.group {
            self.desk_layout.group = lens.group;
            self.desk_layout.folded.clear();
        }
        self.desk_layout.sort = lens.sort;
        self.project_sort = lens.project_sort;
        self.messages_hidden = lens.messages_hidden;
        self.wide_stage = lens.wide_stage;
        self.frame_wide.set(lens.frame_wide);
        if !lens.mark_mode {
            self.clear_marks();
        }
        self.mark_mode = lens.mark_mode;
        // A mark rests on a row that shows, as on any board.
        let visible = self.visible_ids();
        self.marked_ids.retain(|id| visible.contains(id));
        let marked = &self.marked_ids;
        self.mark_order.retain(|id| marked.contains(id));
    }

    /// Have the cursor from now on, where the board that had it left off.
    pub fn take_cursor(&mut self, lens: &Lens) {
        self.look_through(lens);
        self.list_scroll.set(lens.scroll);
        self.follow_list.set(lens.follow);
        if lens.is_searching {
            self.ui.set_search();
        }
        if self.projects_preview_active() {
            self.bind_project_preview();
        }
    }

    /// The cursor is on the row of another Home: nothing here is selected or open, and no verb finds a
    /// task to act on. What somebody typed holds the cursor, so there is nothing to lose.
    pub fn rest(&mut self) {
        self.selection_id = None;
        self.detail_open = None;
        self.form = None;
        self.right_seat = None;
        self.stage_origin = None;
        self.gesture.clear_all();
        self.ui.picker = None;
        self.ui.set_board();
        self.ui.close_help();
        self.ui.close_palette();
        self.chrome.clear_pending_delete();
        self.chrome.saved_task = None;
        self.set_all_view(None);
    }

    /// Take what the status row says of the last thing that was done.
    /// It goes on with whose it is.
    pub fn take_said(&mut self) -> Said {
        let own = self.homes.shown;
        let of = |of: Option<Uuid>| Some(of.unwrap_or(own));
        let delete = self.chrome.delete.take();
        Said {
            message: self.chrome.message.take(),
            message_of: of(self.chrome.message_of.take()),
            expires_at: self.chrome.expires_at.take(),
            restore: self.chrome.restore.take(),
            restore_of: of(self.chrome.restore_of.take()),
            delete: delete.map(|notice| chrome_state::DeleteNotice {
                of: of(notice.of),
                ..notice
            }),
            delete_expires_at: self.chrome.delete_expires_at.take(),
        }
    }

    /// What it said of something that was done, and not how its Home is doing. Nor what the list of all
    /// Homes said here, of this one or of another.
    pub fn message_of_its_own(&self) -> Option<String> {
        let is_own = self.chrome.message_of.is_none();
        self.chrome.message.clone().filter(|_| is_own)
    }

    /// Say here what another board said, unless there was nothing.
    pub fn say_too(&mut self, said: Said) {
        if said.message.is_some() {
            self.chrome.message = said.message;
            self.chrome.message_of = said.message_of;
            self.chrome.expires_at = said.expires_at;
            self.chrome.restore = said.restore;
            self.chrome.restore_of = said.restore_of;
        }
        if said.delete.is_some() {
            self.chrome.delete = said.delete;
            self.chrome.delete_expires_at = said.delete_expires_at;
        }
        self.request_repaint();
    }

    /// The row under the cursor, a header included.
    pub fn cursor_row(&self) -> Option<Uuid> {
        self.selection_id
    }

    /// Whether only the list has the keys, so the cursor may go anywhere. A search over it is part of that.
    pub fn list_rests(&self) -> bool {
        let is_list = matches!(
            self.input_mode_local(),
            BoardInputMode::Normal | BoardInputMode::Search
        );
        is_list && self.focused_surface() == FocusedSurface::Board
    }

    /// Put the cursor on the project at `index` of this Home.
    pub fn select_project(&mut self, index: usize) -> bool {
        let before = std::mem::replace(&mut self.projects_selected, index);
        if self.projects_preview_active() && !self.bind_project_preview() {
            self.projects_selected = before;
            return false;
        }
        true
    }

    /// Whether the list shows nothing on this destination but one Home alone: a project or a view of
    /// the projects. Such a board is never one of several.
    pub fn is_past_all(&self) -> bool {
        let is_list = match &self.board_location {
            BoardLocation::Desk => true,
            BoardLocation::Projects => self.projects_view == ProjectsView::Overview,
            BoardLocation::Project(_) | BoardLocation::ArchivedProject(_) => false,
        };
        self.is_on_all() && !is_list
    }

    /// Show what `on_all` was led to, on the Home's own board. That one goes back to `tab`.
    pub fn go_on_from(&mut self, on_all: &mut Self, tab: NavTab) {
        let to = on_all.board_location.clone();
        let view = std::mem::replace(&mut on_all.projects_view, ProjectsView::Overview);
        on_all.selected_project = None;
        on_all.right_seat = None;
        on_all.board_location = match tab {
            NavTab::Projects => BoardLocation::Projects,
            NavTab::Desk | NavTab::ProjectBoard => BoardLocation::Desk,
        };
        self.say_too(on_all.take_said());
        match (to, view) {
            (BoardLocation::Project(path), _) => {
                self.set_board_scope(ProjectScopeOption::Project(path));
            }
            (BoardLocation::ArchivedProject(path), _) => self.open_archived_focus(path),
            (BoardLocation::Projects, ProjectsView::Thread(name)) => self.open_thread_view(name),
            (BoardLocation::Projects, ProjectsView::Assignee(name)) => {
                self.open_assignee_view(name);
            }
            (BoardLocation::Desk | BoardLocation::Projects, _) => {}
        }
    }

    /// Fold or unfold every group of this board, as `F` does for all Homes at once.
    pub fn fold_all(&mut self, folds: AllFolds) {
        let view = self.queue_view();
        let headers = view.sections.iter().flat_map(|section| &section.groups);
        let headers: Vec<Uuid> = headers.map(|group| group.header_id).collect();
        let folded = &mut self.layout_mut().folded;
        folded.clear();
        if folds.is_open {
            folded.extend(headers);
        }
        if folds.has_inbox {
            self.inbox_collapsed = folds.is_open;
        }
        if folds.has_archived {
            self.archived_collapsed = folds.is_open;
        }
        self.clear_marks();
        // A row that the fold hid hands the cursor to its header.
        let hidden = self.selection_id;
        let hidden = hidden.filter(|id| !self.visible_ids().contains(id));
        if let Some(header) = hidden.and_then(|id| self.fold_landing(id)) {
            self.selection_id = Some(header);
        }
    }

    /// Put the cursor on the row `id`, as the one before it went away. What the status row says stays.
    pub fn put_cursor(&mut self, id: Uuid) -> bool {
        self.follow_list.set(true);
        self.retarget_selection(Some(id), SelectionRetarget::Reanchor)
    }

    /// Mark the task under the cursor.
    pub fn mark_cursor(&mut self) {
        self.mark_selected();
        self.clear_message();
    }

    /// How the Homes are doing that are not as usual, for the status row of the list.
    pub(in crate::ui::board) fn homes_standing(&self) -> String {
        let mut out = String::new();
        for entry in self.homes.entries() {
            let trouble = match entry.status {
                HomeStatus::Online => None,
                HomeStatus::Offline => Some("offline"),
                HomeStatus::Opening => Some("opening"),
                HomeStatus::Closed => Some("closed"),
            };
            let mut in_trouble = self.all_view().into_iter().flat_map(|all| all.in_trouble());
            let has_conflict = in_trouble.any(|(slot, _)| slot == entry.slot);
            let mut told: Vec<String> = trouble.map(str::to_string).into_iter().collect();
            if entry.waiting > 0 {
                told.push(format!("{} waiting", entry.waiting));
            }
            if has_conflict {
                told.push("one to settle with :".into());
            }
            if !told.is_empty() {
                out.push_str(&format!(
                    " · {} {}",
                    terminal_text(&entry.name),
                    told.join(", ")
                ));
            }
        }
        out
    }

    /// Whether `row` is a header that is one for all Homes, and has another one's rows first now.
    pub fn same_header(row: HomeRow, rows: &[HomeRow]) -> Option<HomeRow> {
        let is_shared = is_fold_header_id(row.id) && !crate::ui::queue::is_group_header_id(row.id);
        let mut rows = rows.iter().copied();
        rows.find(|other| is_shared && other.id == row.id)
    }
}
