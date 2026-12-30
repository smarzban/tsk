//! The list of all Homes, over the boards of their seats. One of them has the cursor: it is the only one
//! that takes a key, and a verb is done on its own tasks with its own names. The others only show their
//! rows. Nothing of a board gets to another one but how the list is looked at.

use std::io;
use std::rc::Rc;
use std::time::Duration;

use uuid::Uuid;

use super::intents::{on_list, For, Marking};
use super::HomeShell;
use crate::app::backend::{Past, NOT_THAT_DELETE};
use crate::app::orchestrator::NO_LONGER_HERE;
use crate::app::routing::{open_projects_preview_if_wide, BoardDispatchRoute, BoardIntentTarget};
use crate::cli::home::place::Launch;
use crate::cli::home::{link, route};
use crate::homes::ClientRoot;
use crate::scope::with_projects_elsewhere;
use crate::ui::board::{AllHome, AllView, BoardModel, Lens};
use crate::ui::input::{BoardIntent, HomePress, MarkDirection};
use crate::ui::queue::{first_row, is_fold_header_id, nearest_row, HomeRow, NavTab};
use crate::ui::terminal_text;

/// How long the list says what a Home without the cursor said, or that it closed.
const HEARD_TTL: Duration = Duration::from_secs(8);

/// Where a new task is asked for, which says whose it is.
pub(in crate::app) struct AddsFrom {
    pub(in crate::app) root: ClientRoot,
    pub(in crate::app) launch: Option<Launch>,
}

/// The list while it shows, and what is kept of it while the board of one Home does.
#[derive(Default)]
pub(super) struct AllHomes {
    /// It shows, and not the board of one Home.
    pub(super) shows: bool,
    pub(super) adds_from: Option<AddsFrom>,
    view: Option<Rc<AllView>>,
    /// How the list was looked at as somebody went to the board of one Home.
    lens: Option<Lens>,
    /// The row under the cursor, with the rows around it as it was last there.
    cursor: Option<(HomeRow, Rc<[HomeRow]>)>,
    /// The cursor went to its row by itself, as the one before it went away. Nobody chose that one.
    is_led: bool,
    /// Somebody did something here. Until then the cursor is on the first task, whoever's board opens last.
    is_used: bool,
    /// What `ctrl+u` takes back, the latest last.
    done: Vec<Done>,
    /// Where the cursor was before a new task was begun on the board of another Home.
    left: Option<HomeRow>,
    /// How often the row for the cursor was looked for.
    #[cfg(test)]
    pub(super) looked: usize,
}

/// Something that was done from here.
struct Done {
    /// The slot of the Home where it was done.
    home: Uuid,
    /// Its entry in the history there, if anybody can say which that is.
    entry: Option<String>,
    /// It is a delete, and nothing was done or taken back in that Home since: a notice of a delete there
    /// is about this one.
    has_notice: bool,
}

/// What `ctrl+u` is for on the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UndoTarget {
    /// The archived task that somebody went to.
    Restore,
    /// The last thing that was done, on the board at this place.
    Entry(usize),
    /// The same, where that board is closed.
    Closed(usize),
    Nothing,
}

impl AllHomes {
    pub(super) fn new(shows: bool) -> Self {
        Self {
            shows,
            ..Self::default()
        }
    }
}

/// Where the cursor goes on a board that it comes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum To {
    Row(Uuid),
    Project(usize),
    /// Nowhere on the list: what opens there is about no row.
    Nowhere,
}

impl HomeShell {
    /// Have the board with the cursor do `work`.
    fn with<R>(&mut self, work: impl FnOnce(&mut BoardModel) -> R) -> R {
        self.seats[self.shown].with(work)
    }

    fn at(&self, slot: Uuid) -> Option<usize> {
        self.seats.iter().position(|seat| seat.home.slot == slot)
    }

    fn slot(&self) -> Uuid {
        self.seats[self.shown].home.slot
    }

    /// Show the list of all Homes, unless something here is not done.
    pub(super) fn show_all(&mut self) {
        if self.all.shows || self.with(|it| it.refuse_home_switch()) {
            return;
        }
        self.all.shows = true;
        for seat in &mut self.seats {
            seat.turn_over(true);
        }
        if let Some(lens) = self.all.lens.take() {
            // The board that shows may have opened since, and knows nothing of it.
            self.with(|it| it.look_through(&lens));
        }
        self.keep_list(None);
    }

    pub(super) fn lens(&mut self) -> Lens {
        self.with(|it| it.lens())
    }

    /// Show the board of the Home at `at`, by itself.
    pub(super) fn show_one(&mut self, at: usize) {
        if self.all.shows {
            // Marks end with the list.
            self.with(|it| it.clear_marks());
            self.all.lens = Some(self.lens().on_the_list());
        }
        self.with(|it| it.set_all_view(None));
        self.all.shows = false;
        for seat in &mut self.seats {
            seat.turn_over(false);
        }
        self.show(at);
    }

    /// Bring the list up to date with every board, before anything is painted. A Home that closed since is
    /// not on it any more. `before` is how it was looked at until then.
    pub(super) fn keep_list(&mut self, before: Option<Lens>) {
        self.leave_closed(before);
        let lens = self.lens();
        let shown = self.shown;
        let mut heard = None;
        for (at, seat) in self.seats.iter_mut().enumerate() {
            if at != shown && seat.is_open {
                // It may be the answer to something that was asked while the cursor was there.
                let said = seat.with(|it| {
                    let said = it.message_of_its_own();
                    it.clear_message();
                    // The board may have found itself a row as it was brought up to date.
                    it.rest();
                    it.look_through(&lens);
                    said
                });
                if let Some(said) = said {
                    let name = terminal_text(seat.home.name.as_str());
                    heard = Some((seat.home.slot, format!("{name} · {said}")));
                }
            }
        }
        if let Some((slot, heard)) = heard {
            self.with(|it| it.say_of(slot, heard, Some(HEARD_TTL)));
        }
        self.make_view();
        self.keep_cursor();
        let view = self.all.view.clone();
        let undo = self.undo_told();
        self.with(|it| {
            it.set_all_view(view);
            it.set_undo_told(undo);
        });
    }

    fn make_view(&mut self) {
        let parts: Vec<AllHome> = self
            .seats
            .iter_mut()
            .filter_map(super::Seat::part)
            .collect();
        let lens = &self.seats[self.shown].session.model;
        // A project of another machine is a text here, also for the order of them.
        let view =
            with_projects_elsewhere(true, || AllView::of(parts, lens, self.all.view.as_ref()));
        self.all.view = Some(view);
    }

    /// The cursor does not stay on a board that closed, unless a text is there that somebody typed.
    fn leave_closed(&mut self, before: Option<Lens>) {
        let seat = &self.seats[self.shown];
        if seat.is_open || seat.session.model.typed_card().is_some() {
            return;
        }
        let Some(open) = self.seats.iter().position(|seat| seat.is_open) else {
            return;
        };
        let lens = before.unwrap_or_else(|| self.lens()).on_the_list();
        self.with(|it| it.rest());
        self.show(open);
        self.with(|it| it.take_cursor(&lens));
    }

    /// Say on the board that shows that the one of `name` closed.
    pub(super) fn tell_closed(&mut self, slot: Uuid, name: &str, why: &str) {
        let told = format!("{name} closed · {}", terminal_text(why));
        self.with(|it| it.say_of(slot, told, Some(HEARD_TTL)));
    }

    /// Have the cursor on a row that shows. It stays where it is as long as that is there.
    fn keep_cursor(&mut self) {
        let Some(view) = self.all.view.clone() else {
            return;
        };
        if !self.seats[self.shown].is_open || !self.with(|it| it.list_rests()) {
            return;
        }
        if self.with(|it| it.projects_overview()) {
            return self.keep_project(&view);
        }
        if let Some(left) = self.all.left.take() {
            // A new task that shows keeps the cursor. After any other it is where it was.
            let is_new = self.with(|it| it.has_saved_task());
            let slot = self.slot();
            let own = self
                .with(|it| it.cursor_row())
                .map(|id| HomeRow { home: slot, id });
            let stays = is_new && own.is_some_and(|own| view.rows().contains(&own));
            if !stays && view.rows().contains(&left) {
                self.go_to(left.home, To::Row(left.id), true);
            }
        }
        let slot = self.slot();
        let own = self
            .with(|it| it.cursor_row())
            .map(|id| HomeRow { home: slot, id });
        if let Some((last, rows)) = &self.all.cursor {
            // Nothing changed since that was the row.
            if own == Some(*last) && Rc::ptr_eq(rows, view.rows()) {
                return;
            }
        }
        #[cfg(test)]
        {
            self.all.looked += 1;
        }
        let own = own.filter(|own| view.rows().contains(own));
        let is_there = |row: &HomeRow| view.rows().contains(row);
        let last = self.all.cursor.as_ref().filter(|_| self.all.is_used);
        let next = match last {
            // What the board itself chose holds as long as nobody took a row away.
            Some((last, _)) if is_there(last) => own.unwrap_or(*last),
            Some((last, around)) => match BoardModel::same_header(*last, view.rows()) {
                Some(header) => header,
                None => match nearest_row(*last, around, view.rows()) {
                    Some(row) => row,
                    None => return self.all.cursor = None,
                },
            },
            // The first task of all, whoever has it.
            None => match first_row(view.rows()) {
                Some(row) => row,
                None => return,
            },
        };
        let was_there = last.is_some_and(|(last, _)| is_there(last));
        if own != Some(next) && !self.go_to(next.home, To::Row(next.id), true) {
            return;
        }
        self.all.is_led |= !was_there;
        self.all.cursor = Some((next, Rc::clone(view.rows())));
    }

    /// The same for the list of projects.
    fn keep_project(&mut self, view: &AllView) {
        let slot = self.slot();
        let mut with_some = view.projects().filter(|(_, count)| *count > 0);
        if with_some.any(|(home, _)| home == slot) {
            return;
        }
        let first = view.projects().find(|(_, count)| *count > 0);
        if let Some((home, _)) = first {
            self.go_to(home, To::Project(0), true);
        }
    }

    /// Put the cursor on the board of the Home in `slot`. Refuses while something is not done where it is.
    /// `carries`: what that board said last is said there.
    fn go_to(&mut self, slot: Uuid, to: To, carries: bool) -> bool {
        let Some(at) = self.at(slot).filter(|at| self.seats[*at].is_open) else {
            self.with(|it| it.set_message(NO_LONGER_HERE));
            return false;
        };
        if at != self.shown {
            if self.with(|it| it.refuse_home_switch()) {
                return false;
            }
            let lens = self.with(|it| it.lens());
            let said = self.with(|it| it.take_said());
            let first_click = self.seats[self.shown].session.take_first_click();
            self.with(|it| it.rest());
            self.show(at);
            let view = self.all.view.clone();
            let seat = &mut self.seats[at];
            seat.session.set_first_click(first_click);
            seat.with(|it| {
                it.take_cursor(&lens);
                it.set_all_view(view);
                if carries {
                    it.say_too(said);
                }
            });
        }
        self.all.is_led &= carries;
        match to {
            To::Row(id) => {
                let is_there = self.with(|it| it.visible_ids()).contains(&id);
                if !is_there {
                    self.with(|it| it.set_message(NO_LONGER_HERE));
                }
                // The delete notice of another row stays only where the cursor did not go by itself.
                match carries {
                    true => is_there && self.with(|it| it.put_cursor(id)),
                    false => is_there && self.run(BoardIntent::GoToRow(id)).is_ok(),
                }
            }
            To::Project(index) => {
                let area = self.seats[self.shown].session.area();
                let session = &mut self.seats[self.shown].session;
                session.scoped(|it| {
                    let is_there = it.model.select_project(index);
                    open_projects_preview_if_wide(area, &mut it.model);
                    is_there
                })
            }
            To::Nowhere => true,
        }
    }

    fn route(&self) -> BoardDispatchRoute {
        BoardDispatchRoute {
            area: self.seats[self.shown].session.area(),
            target: BoardIntentTarget::Outer,
        }
    }

    /// Have the board with the cursor do `intent`.
    fn run(&mut self, intent: BoardIntent) -> io::Result<bool> {
        self.run_at(self.shown, self.route(), intent)
    }

    /// Note what the boards did that can be taken back, and what they took back. Also what was done on the
    /// board of one Home by itself: it is the same terminal.
    pub(super) fn note_undo(&mut self) {
        for at in 0..self.seats.len() {
            let seat = &self.seats[at];
            let home = seat.home.slot;
            for past in seat.session.store.take_history() {
                let is_delete = matches!(past, Past::Done { is_delete, .. } if is_delete);
                self.end_notices(home, is_delete.then_some(at));
                match past {
                    Past::Done { entry, is_delete } => self.all.done.push(Done {
                        home,
                        entry,
                        has_notice: is_delete,
                    }),
                    // `ctrl+u` goes past it.
                    Past::Changed => {}
                    Past::Undone(entry) => {
                        let is_it =
                            |done: &Done| done.home == home && done.entry.as_ref() == Some(&entry);
                        let at = self.all.done.iter().rposition(is_it);
                        at.map(|at| self.all.done.remove(at));
                    }
                }
            }
        }
    }

    /// The last change of the Home in `slot` is another one now, so what a notice of a delete there offers to
    /// undo is not that delete any more. It goes from every view, but for the one that shows on the board at
    /// `but`: that says what was deleted just now.
    fn end_notices(&mut self, slot: Uuid, but: Option<usize>) {
        for done in self.all.done.iter_mut().filter(|done| done.home == slot) {
            done.has_notice = false;
        }
        for (at, seat) in self.seats.iter_mut().enumerate() {
            if but != Some(at) {
                seat.session.model.clear_delete_notice_for(slot);
            }
            if let Some(other) = &mut seat.other {
                other.clear_delete_notice_for(slot);
            }
        }
    }

    /// Have the board at `at` do `intent`.
    fn run_at(
        &mut self,
        at: usize,
        route: BoardDispatchRoute,
        intent: BoardIntent,
    ) -> io::Result<bool> {
        let quit = self.seats[at].session.run(route, intent)?;
        self.note_undo();
        Ok(quit)
    }

    /// Do what was asked for on the list. Returns whether that ends the session.
    pub(super) fn do_asked(&mut self) -> io::Result<bool> {
        for (route, intent) in self.seats[self.shown].session.take_asked() {
            self.all.is_used = true;
            let tab = self.with(|it| it.nav_tab());
            if self.do_one(route, intent)? {
                return Ok(true);
            }
            self.seats[self.shown].session.mark_dirty();
            self.leave_for_one(tab);
            if let Some(slot) = self.with(|it| it.take_where_to_add()) {
                self.add_to(slot)?;
            }
            if !self.all.shows {
                // It is the board of one Home now, and the rest was for the list.
                return Ok(false);
            }
        }
        Ok(false)
    }

    /// A project, a thread or a person is shown by the Home that has it, on its own board.
    fn leave_for_one(&mut self, tab: NavTab) {
        if !self.with(|it| it.is_past_all()) {
            return;
        }
        let at = self.shown;
        self.show_one(at);
        let seat = &mut self.seats[at];
        if let Some(on_all) = &mut seat.other {
            seat.session.scoped(|it| it.model.go_on_from(on_all, tab));
            // Until then it was where it led to, which is not on the list.
            self.all.lens = Some(on_all.lens().on_the_list());
        }
    }

    fn do_one(&mut self, route: BoardDispatchRoute, intent: BoardIntent) -> io::Result<bool> {
        let is_preview = self.with(|it| it.project_right_seat_focused())
            && route.target == BoardIntentTarget::Focused;
        let what = on_list(&intent);
        // A project beside the list is a board by itself, of the Home that the cursor is in.
        let goes_on = match what {
            For::Projects | For::Undo | For::UndoDelete(_) | For::Add | For::Project(_) => false,
            _ => is_preview,
        };
        let list_has_keys = self.with(|it| it.list_rests());
        if goes_on {
            return self.run_at(self.shown, route, intent);
        }
        match what {
            For::Here => {
                let quit = self.run_at(self.shown, route, intent)?;
                // A fold puts the cursor on its header, which is where it is from now on.
                self.adopt_cursor();
                Ok(quit)
            }
            For::Next | For::Prev if !list_has_keys => self.run_at(self.shown, route, intent),
            For::Next => self.step_cursor(true),
            For::Prev => self.step_cursor(false),
            For::Row(row, press) => self.press(row, press),
            For::Header(id) => {
                let rows = self.all.view.as_ref().map(|view| view.rows().to_vec());
                let mut rows = rows.unwrap_or_default().into_iter();
                match rows.find(|row| row.id == id) {
                    Some(row) => self.press(row, HomePress::Header),
                    None => Ok(false),
                }
            }
            For::Project(project) => {
                // It may have another place by now than where it was clicked.
                let at = self.at(project.home);
                let index = at.and_then(|at| self.seats[at].with(|it| it.project_at(project)));
                let Some(index) = index else {
                    self.with(|it| it.set_message("that project is no longer here"));
                    return Ok(false);
                };
                let is_it = project.home == self.slot();
                if !is_it && !self.go_to(project.home, To::Project(index), false) {
                    return Ok(false);
                }
                self.run(BoardIntent::SelectProjectRow(index))
            }
            For::Marked if list_has_keys => match self.marked_at() {
                Err(why) => {
                    self.with(|it| it.set_message(why));
                    Ok(false)
                }
                Ok(Some(at)) => self.verb_on_marks(at, intent),
                Ok(None) => self.verb_on_row(route, intent),
            },
            For::Task if list_has_keys => self.verb_on_row(route, intent),
            For::Marked | For::Task => self.run_at(self.shown, route, intent),
            For::Mark(marking) => self.mark(marking),
            For::Undo => self.undo(route),
            For::UndoDelete(home) => {
                let home = home.unwrap_or_else(|| self.slot());
                self.undo_delete(home, route)
            }
            For::Add => self.add(),
            For::Conflict(slot) => {
                if self.go_to(slot, To::Nowhere, false) {
                    return self.run(BoardIntent::OpenSyncCard);
                }
                Ok(false)
            }
            For::Folds => {
                let folds = self.all.view.as_ref().and_then(|view| view.folds());
                match folds.filter(|_| !self.with(|it| it.projects_overview())) {
                    Some(folds) => {
                        for seat in self.seats.iter_mut().filter(|seat| seat.is_open) {
                            seat.session.scoped(|it| it.model.fold_all(folds));
                        }
                        self.adopt_cursor();
                    }
                    None => self.with(|it| it.set_message("nothing to fold here")),
                }
                Ok(false)
            }
            For::Projects => self.run(BoardIntent::SelectNavTab(NavTab::Projects)),
            For::Nobody(why) => {
                self.with(|it| it.close_command_surface());
                self.with(|it| it.set_message(why));
                Ok(false)
            }
        }
    }

    /// The cursor is where the board has it, as far as that shows.
    fn adopt_cursor(&mut self) {
        let slot = self.slot();
        let Some(id) = self.with(|it| it.cursor_row()) else {
            return;
        };
        if let Some((cursor, _)) = self.all.cursor.as_mut().filter(|_| is_fold_header_id(id)) {
            *cursor = HomeRow { home: slot, id };
        }
    }

    /// The next row of the list, or the one before.
    fn step_cursor(&mut self, forward: bool) -> io::Result<bool> {
        if self.with(|it| it.projects_overview()) {
            return self.step_project(forward);
        }
        if let Some(row) = self.row_beside(forward) {
            self.go_to(row.home, To::Row(row.id), false);
        }
        Ok(false)
    }

    fn row_beside(&mut self, forward: bool) -> Option<HomeRow> {
        let slot = self.slot();
        let own = self
            .with(|it| it.cursor_row())
            .map(|id| HomeRow { home: slot, id });
        let rows = self.all.view.as_ref()?.rows();
        let last = rows.len().checked_sub(1)?;
        let at = own.and_then(|own| rows.iter().position(|row| *row == own));
        let next = match (at, forward) {
            (Some(at), true) if at < last => at + 1,
            (_, true) => 0,
            (None | Some(0), false) => last,
            (Some(at), false) => at - 1,
        };
        rows.get(next).copied()
    }

    fn step_project(&mut self, forward: bool) -> io::Result<bool> {
        let slot = self.slot();
        let index = self.with(|it| it.projects_cursor());
        let Some(view) = &self.all.view else {
            return Ok(false);
        };
        let of = |(home, count): (Uuid, usize)| (0..count).map(move |index| (home, index));
        let all: Vec<(Uuid, usize)> = view.projects().flat_map(of).collect();
        let at = all.iter().position(|project| *project == (slot, index));
        let next = match (at, forward) {
            (Some(at), true) => (at + 1) % all.len(),
            (Some(at), false) => at.checked_sub(1).unwrap_or(all.len() - 1),
            (None, _) if all.is_empty() => return Ok(false),
            (None, _) => 0,
        };
        let (home, index) = all[next];
        self.go_to(home, To::Project(index), false);
        Ok(false)
    }

    /// A click on `row`. It names its Home, and is looked for on that board alone.
    fn press(&mut self, row: HomeRow, press: HomePress) -> io::Result<bool> {
        if press == HomePress::CopyNumber {
            let Some(at) = self.at(row.home).filter(|at| self.seats[*at].is_open) else {
                return Ok(false);
            };
            let route = self.route();
            let quit = self.run_at(at, route, BoardIntent::CopyTaskNumber(row.id))?;
            if at != self.shown {
                let said = self.seats[at].session.model.take_said();
                self.with(|it| it.say_too(said));
            }
            return Ok(quit);
        }
        if press == HomePress::Mark {
            if let Some(why) = self.other_marks(row.home) {
                self.with(|it| it.set_message(why));
                return Ok(false);
            }
        }
        if press == HomePress::LeaveQuickAdd {
            self.run(BoardIntent::QuickAddDiscard)?;
            self.all.left = None;
        }
        let is_other = row.home != self.slot();
        if is_other && !self.go_to(row.home, To::Nowhere, false) {
            return Ok(false);
        }
        let Some(index) = self.with(|it| it.visible_ids()).position(row.id) else {
            self.with(|it| it.set_message(NO_LONGER_HERE));
            return Ok(false);
        };
        let quit = self.run(match press {
            HomePress::Select => BoardIntent::SelectIndex(index),
            HomePress::Focus => BoardIntent::FocusBoardAndSelectIndex(index),
            HomePress::Mark => BoardIntent::MarkToggleAt(index),
            HomePress::Header => BoardIntent::ClickHeader(row.id),
            HomePress::LeaveQuickAdd | HomePress::CopyNumber => BoardIntent::GoToRow(row.id),
        })?;
        // Somebody chose this one, also where the cursor was on it by itself.
        self.all.is_led = false;
        self.adopt_cursor();
        Ok(quit)
    }

    /// The Home with the marked tasks. No verb is ever for those of two.
    fn marked_at(&self) -> Result<Option<usize>, String> {
        let is_marked = |at: &usize| self.seats[*at].session.model.marked_count() > 0;
        let marked: Vec<usize> = (0..self.seats.len()).filter(is_marked).collect();
        match marked.as_slice() {
            [] => Ok(None),
            [only] => Ok(Some(*only)),
            _ => Err("the marked tasks are of several Homes · esc clears them".into()),
        }
    }

    /// Why a task of the Home in `slot` is not marked now.
    fn other_marks(&self, slot: Uuid) -> Option<String> {
        let mut seats = self.seats.iter();
        let marked = seats.find(|seat| seat.session.model.marked_count() > 0)?;
        (marked.home.slot != slot).then(|| {
            format!(
                "the marked tasks are in {} · one verb works on one Home",
                terminal_text(marked.home.name.as_str())
            )
        })
    }

    fn mark(&mut self, marking: Marking) -> io::Result<bool> {
        let slot = self.slot();
        let refused = match marking {
            // Off is for all, and on for none yet. On a header it marks the group.
            Marking::Mode if !self.with(|it| it.group_header_selected()) => None,
            Marking::Mode | Marking::Toggle | Marking::Extend(_) => self.other_marks(slot),
        };
        if let Some(why) = refused {
            self.with(|it| it.set_message(why));
            return Ok(false);
        }
        let quit = match marking {
            Marking::Mode => self.run(BoardIntent::ToggleMarkMode)?,
            Marking::Toggle => self.run(BoardIntent::MarkToggle)?,
            Marking::Extend(direction) => {
                if !self.with(|it| it.mark_mode_active())
                    || !self.with(|it| it.task_list_owns_input())
                {
                    return Ok(false);
                }
                self.with(|it| it.mark_cursor());
                let next = self.row_beside(direction == MarkDirection::Down);
                match next {
                    Some(next) if next.home == slot || self.with(|it| it.marked_count()) == 0 => {
                        self.go_to(next.home, To::Row(next.id), false);
                    }
                    Some(next) => {
                        if let Some(why) = self.other_marks(next.home) {
                            self.with(|it| it.set_message(why));
                        }
                    }
                    None => {}
                }
                false
            }
        };
        Ok(quit)
    }

    /// `intent` for the marked tasks, which are all of the Home at `at`. The cursor may be in another one.
    fn verb_on_marks(&mut self, at: usize, intent: BoardIntent) -> io::Result<bool> {
        if at != self.shown {
            // The first one that shows. A group is marked without an order.
            let first = self.seats[at].with(|it| {
                let visible = it.visible_ids();
                let mut marked = visible.iter().filter(|id| it.marked_ids().contains(id));
                marked.next().copied()
            });
            let Some(first) = first else {
                return Ok(false);
            };
            let slot = self.seats[at].home.slot;
            if !self.go_to(slot, To::Row(first), false) {
                return Ok(false);
            }
        }
        self.run(intent)
    }

    /// `intent` for the row under the cursor, if that is a task that is still there.
    fn verb_on_row(&mut self, route: BoardDispatchRoute, intent: BoardIntent) -> io::Result<bool> {
        if let Some(id) = self.with(|it| it.selected_id()) {
            let task = self.seats[self.shown].session.domain.get(id);
            if task.is_none_or(|task| task.soft_deleted) {
                self.with(|it| it.set_message(NO_LONGER_HERE));
                return Ok(false);
            }
        }
        self.run_at(self.shown, route, intent)
    }

    /// What `ctrl+u` is for now. Where the cursor went since something was done says nothing of it. An
    /// archived task that somebody went to is taken back itself, as on any board.
    fn undo_target(&mut self) -> UndoTarget {
        let row = self.with(|it| it.input_target_mut().selected_id());
        let domain = &self.seats[self.shown].session.domain;
        let is_archived = |id| domain.get(id).is_some_and(|task| task.archived);
        if row.is_some_and(is_archived) && !self.all.is_led {
            return UndoTarget::Restore;
        }
        let last = self.all.done.last().and_then(|done| self.at(done.home));
        match last {
            None => UndoTarget::Nothing,
            Some(at) if self.seats[at].is_open => UndoTarget::Entry(at),
            Some(at) => UndoTarget::Closed(at),
        }
    }

    /// What the palette says of that.
    fn undo_told(&mut self) -> Option<String> {
        Some(match self.undo_target() {
            UndoTarget::Nothing => return None,
            UndoTarget::Restore => format!("undo: unarchive in {}", self.name(self.shown)),
            UndoTarget::Entry(at) => format!("undo in {}", self.name(at)),
            UndoTarget::Closed(at) => format!("undo in {} (closed)", self.name(at)),
        })
    }

    fn name(&self, at: usize) -> String {
        terminal_text(self.seats[at].home.name.as_str())
    }

    /// The undo of a notice, which says that something was deleted in `home`. Where the last change is
    /// another one by now, there or in another Home, this is for nobody.
    fn undo_delete(&mut self, home: Uuid, route: BoardDispatchRoute) -> io::Result<bool> {
        let is_it = match self.undo_target() {
            UndoTarget::Entry(_) | UndoTarget::Closed(_) => {
                let last = self.all.done.last();
                last.is_some_and(|done| done.home == home && done.has_notice)
            }
            UndoTarget::Restore | UndoTarget::Nothing => false,
        };
        if is_it {
            return self.undo(route);
        }
        self.forget_said(home);
        self.with(|it| it.set_message(NOT_THAT_DELETE));
        Ok(false)
    }

    fn undo(&mut self, route: BoardDispatchRoute) -> io::Result<bool> {
        let target = self.undo_target();
        self.with(|it| it.close_command_surface());
        let at = match target {
            UndoTarget::Restore => {
                let quit = self.run_at(self.shown, route, BoardIntent::Undo)?;
                self.name_what_was_said(self.shown);
                return Ok(quit);
            }
            UndoTarget::Nothing => {
                let why = "nothing was done from here yet · shift+H goes to one Home's own undo";
                self.with(|it| it.set_message(why));
                return Ok(false);
            }
            UndoTarget::Closed(at) => {
                // What was done before it, in another Home, is not what anybody means now.
                let told = format!("{} is closed · nothing undone", self.name(at));
                self.with(|it| it.set_message(told));
                return Ok(false);
            }
            UndoTarget::Entry(at) => at,
        };
        if self.seats[at].session.has_failed_save() {
            // That board asks what to do.
            let slot = self.seats[at].home.slot;
            self.go_to(slot, To::Nowhere, false);
            return Ok(false);
        }
        let (slot, name) = (self.seats[at].home.slot, self.name(at));
        let entry = self.all.done.last().and_then(|done| done.entry.clone());
        let undone = match &entry {
            Some(entry) => self.seats[at].session.undo_only(entry),
            None => Err(link::overtaken()),
        };
        self.note_undo();
        let told = match undone {
            Ok(note) => {
                self.forget_said(slot);
                format!("{name} · {note}")
            }
            Err(why) => {
                // Asked for again, all else may go through.
                if link::ends_an_undo(&why) {
                    self.all.done.pop();
                    // The next one is for something older, and a notice would name the wrong thing.
                    self.forget_said(slot);
                }
                match link::is_overtaken(&why) {
                    true => format!(
                        "something else was done in {name} since; switch to {name} to undo it"
                    ),
                    false => format!("{name} · {}", self.seats[at].session.store.why_not(why)),
                }
            }
        };
        self.with(|it| it.say_of(slot, told, None));
        Ok(false)
    }

    /// Something was undone in the Home in `slot`, or cannot be any more. What was said here before is of
    /// something else by now. A notice that stays anywhere, beside the list or on that Home's own board, would
    /// have its click undo what was done before the delete that it names.
    fn forget_said(&mut self, slot: Uuid) {
        for seat in &mut self.seats {
            seat.forget(slot);
        }
    }

    /// Say on the board with the cursor what the one at `at` said just now, and whose word it is.
    fn name_what_was_said(&mut self, at: usize) {
        let (slot, name) = (self.seats[at].home.slot, self.name(at));
        let session = &mut self.seats[at].session;
        let model = session.model.input_target_mut();
        let Some(said) = model.message().map(|said| format!("{name} · {said}")) else {
            return;
        };
        model.clear_message();
        // Whatever this board said before is of something else, a deleted task that is back included.
        self.with(|it| it.take_said());
        self.with(|it| it.say_of(slot, said, None));
    }

    /// Begin a new task, on the board of the Home that has the directory or, outside of repositories, of
    /// the default one. Where that says nothing somebody is asked, before anything is typed.
    fn add(&mut self) -> io::Result<bool> {
        self.with(|it| it.close_command_surface());
        if self.with(|it| it.refuse_home_switch()) {
            return Ok(false);
        }
        if self.with(|it| it.project_right_seat_focused()) {
            // The line is written on the list, and may be for another Home than the project beside it.
            self.run(BoardIntent::StageLeft)?;
        }
        let adds_from = self.all.adds_from.as_ref();
        let slot = adds_from.and_then(|from| route::add_to(&from.root, from.launch.as_ref()));
        match slot {
            Some(slot) => self.add_to(slot),
            None => {
                self.with(|it| it.ask_where_to_add());
                Ok(false)
            }
        }
    }

    fn add_to(&mut self, slot: Uuid) -> io::Result<bool> {
        let seat = self.at(slot).map(|at| &self.seats[at]);
        if let Some(seat) = seat.filter(|seat| !seat.is_open) {
            let name = terminal_text(seat.home.name.as_str());
            self.with(|it| {
                it.set_message(format!(
                    "{name} has no board to add to now · shift+H says why"
                ))
            });
            return Ok(false);
        }
        let own = self.slot();
        let left = self
            .with(|it| it.cursor_row())
            .map(|id| HomeRow { home: own, id });
        if !self.go_to(slot, To::Nowhere, false) {
            return Ok(false);
        }
        self.all.left = left;
        self.run(BoardIntent::OpenCapture)
    }
}
