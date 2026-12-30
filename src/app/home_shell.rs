//! One terminal for the boards of several Homes. Each has a seat: a whole session of its own, with
//! its link, its tasks, its view, its drafts and its settings. One shows, or the list of all of them
//! ([`all`]), and the others keep up behind it. No task, name or directory of one ever gets to another.
//!
//! A Home without a board to show has a seat all the same, which says why. Its board opens there as
//! soon as there is one, and closes at once when its Home says no: only what somebody typed stays.

mod all;
mod intents;

use std::io::{self, Write};
use std::rc::Rc;
use std::time::{Duration, Instant};

use ratatui_core::backend::Backend;
use ratatui_core::layout::Rect;
use ratatui_core::terminal::Terminal;
use uuid::Uuid;

pub(in crate::app) use self::all::AddsFrom;
use self::all::AllHomes;
use super::backend::{BoardBackend, BoardStamp, RemoteBoardBackend, OPEN_PATIENCE};
use super::bootstrap::model_of;
use super::session::{BoardEvents, BoardSession, SessionEnv, Step, Turns};
use super::worker_hub::WorkerHub;
use crate::cli::home::route::{Boards, Routed};
use crate::cli::home::Failure;
use crate::domain::DomainState;
use crate::homes::{ClientRoot, HomeSlot};
use crate::scope::with_projects_elsewhere;
use crate::ui::board::{AllHome, BoardInputMode, BoardModel, HomeChoice, HomeEntry, Lens};
use crate::ui::mouse::TerminalInputGuard;
use crate::ui::terminal_text;

/// A Home whose board is being opened.
pub(in crate::app) struct Opening {
    pub(in crate::app) home: HomeSlot,
    pub(in crate::app) backend: RemoteBoardBackend,
    /// What it may be told of where the board is opened. `None` where its files cannot be read.
    pub(in crate::app) routed: Option<Routed>,
}

/// Begin to open every board of `boards`, on the machine of `root`. All links open at once.
pub(in crate::app) fn begin(root: &ClientRoot, boards: Boards) -> Vec<Opening> {
    let begin = |(home, routed): (HomeSlot, Result<Routed, _>)| match routed {
        Ok(routed) => Opening {
            backend: RemoteBoardBackend::begin(&routed.home, home.name.as_str()),
            home,
            routed: Some(routed),
        },
        Err(why) => Opening {
            backend: RemoteBoardBackend::unreadable(root, &home, Failure::from(why)),
            home,
            routed: None,
        },
    };
    boards.homes.into_iter().map(begin).collect()
}

/// How often the files of a Home are looked at while nothing else changed: one may have been in use,
/// and another command may settle what waits.
const LOOK_AGAIN: Duration = Duration::from_secs(1);

/// What an entry of the switcher was made from. While that is the same, so is the entry.
type Seen = (BoardStamp, bool, bool);

/// An entry of the switcher, with what is kept here as it was made, and when that was looked at.
struct Entry {
    seen: Seen,
    kept: u64,
    at: Instant,
    shown: HomeEntry,
}

type HomeSession = BoardSession<RemoteBoardBackend>;

struct Seat {
    home: HomeSlot,
    routed: Option<Routed>,
    session: HomeSession,
    /// The view of its board that does not show: its own, or the one on the list of all Homes. `None`
    /// while the board is closed.
    other: Option<BoardModel>,
    /// How the list was looked at as its board closed, for the one that opens there next.
    lens: Option<Lens>,
    /// Its board shows. Else there is only why not.
    is_open: bool,
    entry: Option<Entry>,
    /// What there was when no board was found, and when: looking reads files.
    looked: Option<(BoardStamp, bool, Instant)>,
}

impl Seat {
    fn new(
        opening: Opening,
        is_on_all: bool,
        hub: Rc<WorkerHub>,
        env: SessionEnv,
        area: Rect,
    ) -> Self {
        let Opening {
            home,
            backend,
            routed,
        } = opening;
        let backend = backend.beside_others();
        let mut model = closed_model(&home, &backend);
        model.set_on_all(is_on_all);
        let domain = DomainState::new();
        let session = BoardSession::in_hub(hub, backend, domain, model, false, env, area);
        let mut seat = Self {
            home,
            routed,
            session,
            other: None,
            lens: None,
            is_open: false,
            entry: None,
            looked: None,
        };
        seat.open();
        seat
    }

    /// Open the board, once there is one.
    fn open(&mut self) {
        let store = &self.session.store;
        let (stamp, is_opening) = (store.stamp(), store.is_opening());
        let is_new = self.looked.is_none_or(|(before, was_opening, at)| {
            (before, was_opening) != (stamp, is_opening) || at.elapsed() >= LOOK_AGAIN
        });
        if !is_new {
            return;
        }
        self.looked = Some((stamp, is_opening, Instant::now()));
        let Ok(domain) = store.latest() else {
            let why = why_closed(&self.home, store);
            self.session.model.set_home_closed(&why);
            return;
        };
        // A card over an empty board is not taken away under the hands of whoever reads it. It may be
        // the only place of a text that was typed.
        if self.session.model.input_mode() != BoardInputMode::Normal {
            self.looked = None;
            return;
        }
        let backend = &mut self.session.store;
        if let Some(routed) = &mut self.routed {
            backend.settle_in(routed, &domain);
        }
        let mut model = with_projects_elsewhere(true, || model_of(backend, &domain, true));
        let withheld = self.routed.as_ref().and_then(Routed::withheld_from_board);
        if let Some(why) = withheld {
            model.set_message(terminal_text(&why));
        }
        let is_on_all = self.session.model.is_on_all();
        let on_all = model.on_all();
        let (shows, other) = match is_on_all {
            true => (on_all, model),
            false => (model, on_all),
        };
        self.session.begin_anew(domain, shows);
        self.other = Some(other);
        self.is_open = true;
        if let Some(lens) = self.lens.take().filter(|_| is_on_all) {
            self.with(|it| it.look_through(&lens));
        }
    }

    /// Show the board as one of the list of all Homes, or by itself. Each view stays as it was left.
    fn turn_over(&mut self, is_on_all: bool) {
        if self.session.model.is_on_all() == is_on_all {
            return;
        }
        let Some(other) = self.other.take() else {
            // Nothing is open there.
            return self.session.model.set_on_all(is_on_all);
        };
        if self.session.model.is_on_all() {
            self.with(|it| {
                it.clear_marks();
                it.rest();
            });
        }
        let last = self.session.swap_model(other);
        self.other = Some(last);
    }

    /// Have the board do `work`, with the names and places of its own Home. Whatever is asked of it may
    /// make its rows, which have those in them.
    fn with<R>(&mut self, work: impl FnOnce(&mut BoardModel) -> R) -> R {
        self.session.scoped(|it| work(&mut it.model))
    }

    /// What the list of all Homes shows of this one, if its board is open.
    fn part(&mut self) -> Option<AllHome> {
        let (slot, name) = (self.home.slot, self.home.name.to_string());
        let owner = self.session.store.owner_name().and_then(|name| name.0);
        self.is_open
            .then(|| self.with(|it| it.as_part_of_all(slot, &name, owner)))
    }

    /// Show nothing of the board any more, whatever is open on it. What somebody typed there and did
    /// not save is theirs: that alone stays, by itself.
    fn close(&mut self) {
        let behind = self.other.as_ref().map(BoardModel::typed_text);
        let typed = self.session.model.typed_text();
        let typed = typed.and(behind.unwrap_or_default());
        let is_on_all = self.session.model.is_on_all();
        // How the list is looked at is not of this Home, and the others go by it.
        let lens = is_on_all.then(|| self.with(|it| it.lens()).on_the_list());
        let mut model = closed_model(&self.home, &self.session.store);
        model.set_on_all(is_on_all);
        model.keep_typed_text(typed);
        self.other = None;
        self.session.begin_anew(DomainState::new(), model);
        if let Some(lens) = &lens {
            self.with(|it| it.look_through(lens));
        }
        self.lens = lens;
        self.is_open = false;
        self.looked = None;
    }

    /// Say nothing any more of the Home in `slot`, whose board closed.
    fn forget(&mut self, slot: Uuid) {
        self.with(|it| it.forget_home(slot));
        if let Some(other) = &mut self.other {
            other.forget_home(slot);
        }
    }

    /// Keep up with the Home.
    fn follow(&mut self, is_shown: bool) {
        if !self.is_open {
            self.open();
        } else if self.session.store.refusal().is_some() {
            self.close();
        } else if !is_shown {
            self.session.follow();
        }
    }

    fn entry(&mut self) -> HomeEntry {
        let backend = &self.session.store;
        let seen = (backend.stamp(), backend.is_opening(), self.is_open);
        let last = self.entry.as_mut().filter(|last| last.seen == seen);
        if let Some(last) = &last {
            if last.at.elapsed() < LOOK_AGAIN {
                return last.shown.clone();
            }
        }
        // Before what it stands for is read: a change in between is then seen the next time.
        let (kept, at) = (backend.kept_stamp(), Instant::now());
        if let Some(last) = last.filter(|last| last.kept == kept) {
            last.at = at;
            return last.shown.clone();
        }
        let shown = HomeEntry {
            slot: self.home.slot,
            name: self.home.name.to_string(),
            status: backend.status(self.is_open),
            waiting: backend.waiting(),
        };
        self.entry = Some(Entry {
            seen,
            kept,
            at,
            shown: shown.clone(),
        });
        shown
    }
}

fn why_closed(home: &HomeSlot, backend: &RemoteBoardBackend) -> String {
    match backend.is_opening() {
        true => format!("opening the board on {}…", home.name),
        false => backend.why_closed_here(),
    }
}

/// What shows where there is no board: how to get to another one.
fn closed_model(home: &HomeSlot, backend: &RemoteBoardBackend) -> BoardModel {
    let mut model = BoardModel::from_domain(&DomainState::new(), None);
    model.set_home_closed(&why_closed(home, backend));
    model
}

/// The boards of all Homes here, and which one shows or has the cursor of the list of all.
pub(in crate::app) struct HomeShell {
    seats: Vec<Seat>,
    shown: usize,
    all: AllHomes,
    /// When nobody waits any longer for a Home that says nothing. `None` once that is over.
    patient_until: Option<Instant>,
}

impl HomeShell {
    /// The boards that are being `opening`, in `area`. The list of all shows, or with `is_all` unset the
    /// one of the Home in `first`.
    pub(in crate::app) fn new(
        opening: Vec<Opening>,
        first: Uuid,
        is_all: bool,
        env: &SessionEnv,
        area: Rect,
    ) -> Self {
        // One for all: whatever lands for one of them may change what the switcher says.
        let hub = Rc::new(WorkerHub::new());
        let seat = |opening| Seat::new(opening, is_all, Rc::clone(&hub), env.clone(), area);
        let seats: Vec<Seat> = opening.into_iter().map(seat).collect();
        let shown = seats.iter().position(|seat| seat.home.slot == first);
        Self {
            seats,
            shown: shown.unwrap_or(0),
            all: AllHomes::new(is_all),
            patient_until: Some(Instant::now() + OPEN_PATIENCE),
        }
    }

    /// The same, where new tasks on the list of all Homes are asked for `from`.
    pub(in crate::app) fn adding_from(mut self, from: AddsFrom) -> Self {
        self.all.adds_from = Some(from);
        self
    }

    fn follow(&mut self) {
        if self
            .patient_until
            .is_some_and(|until| Instant::now() >= until)
        {
            self.patient_until = None;
            for seat in &self.seats {
                seat.session.store.wait_no_longer();
            }
        }
        let shown = self.shown;
        let lens = self.all.shows.then(|| self.lens());
        let mut closed = Vec::new();
        for (at, seat) in self.seats.iter_mut().enumerate() {
            let was_open = seat.is_open;
            seat.follow(at == shown);
            if was_open && !seat.is_open {
                let why = why_closed(&seat.home, &seat.session.store);
                closed.push((seat.home.slot, seat.home.name.to_string(), why));
            }
        }
        for (slot, ..) in &closed {
            for seat in &mut self.seats {
                seat.forget(*slot);
            }
        }
        if self.all.shows && !closed.is_empty() {
            // The rows of a drag are kept beside the board, those that scrolled away as well.
            self.seats[shown].session.drop_input();
        }
        let entries: Vec<HomeEntry> = self.seats.iter_mut().map(Seat::entry).collect();
        // On the list of all Homes a verb may come to any of them, and each has to know its own name.
        for (at, seat) in self.seats.iter_mut().enumerate() {
            if at == shown || self.all.shows {
                seat.session.model.set_homes(&entries, seat.home.slot);
            }
        }
        if self.all.shows {
            self.keep_list(lens);
            for (slot, name, why) in closed {
                self.tell_closed(slot, &name, &why);
            }
        }
    }

    fn show(&mut self, at: usize) {
        let area = self.seats[self.shown].session.area();
        // A key that waits there for its frame was for what showed then.
        self.seats[self.shown].session.drop_input();
        self.shown = at;
        self.seats[at].session.shows_in(area);
    }

    /// Go where somebody chose to, unless something here is not done.
    fn go_where_asked(&mut self) {
        let seat = &mut self.seats[self.shown];
        let Some(choice) = seat.session.model.take_chosen_home() else {
            return;
        };
        let slot = match choice {
            HomeChoice::All => return self.show_all(),
            HomeChoice::One(slot) => slot,
        };
        if seat.with(|it| it.refuse_home_switch()) {
            return;
        }
        let at = self.seats.iter().position(|seat| seat.home.slot == slot);
        match at {
            Some(at) if self.all.shows => self.show_one(at),
            Some(at) => self.show(at),
            None => {}
        }
    }

    /// Whether to stay, as another board than the one that shows has something that would be lost. That
    /// one shows then.
    fn refuse_quit(&mut self) -> bool {
        // Also what was left on the view of a board that does not show.
        let behind = |seat: &Seat| {
            seat.other
                .as_ref()
                .is_some_and(BoardModel::has_unsaved_work)
        };
        if let Some(at) = self.seats.iter().position(behind) {
            match self.all.shows {
                true => self.show_one(at),
                false => {
                    self.show(at);
                    self.show_all();
                }
            }
            return self.seats[self.shown].session.model.refuse_home_switch();
        }
        let unsaved = |seat: &Seat| seat.session.has_unsaved_work();
        let Some(at) = self.seats.iter().position(unsaved) else {
            return false;
        };
        if at != self.shown {
            self.seats[self.shown].session.model.set_all_view(None);
            self.show(at);
            if self.all.shows {
                self.keep_list(None);
            }
        }
        self.seats[at].session.model.refuse_home_switch()
    }
}

impl Turns for HomeShell {
    fn step<B, W, E>(
        &mut self,
        terminal: &mut Terminal<B>,
        input: &mut TerminalInputGuard<W>,
        events: &mut E,
    ) -> io::Result<Step>
    where
        B: Backend<Error = io::Error>,
        W: Write,
        E: BoardEvents,
    {
        self.follow();
        let step = self.seats[self.shown]
            .session
            .step(terminal, input, events)?;
        self.note_undo();
        let step = match self.all.shows && self.do_asked()? {
            true => Step::Quit,
            false => step,
        };
        self.go_where_asked();
        Ok(match step {
            Step::Quit if self.refuse_quit() => Step::Continue,
            step => step,
        })
    }
}

#[cfg(test)]
impl HomeShell {
    /// The session of the Home that is called `name`.
    pub(in crate::app) fn session(&mut self, name: &str) -> &mut BoardSession<RemoteBoardBackend> {
        let is_it = |seat: &&mut Seat| seat.home.name.as_str() == name;
        let seat = self.seats.iter_mut().find(is_it);
        &mut seat.expect("a Home by that name").session
    }

    /// Whether the board of the Home that is called `name` is open.
    pub(in crate::app) fn is_open(&self, name: &str) -> bool {
        let is_it = |seat: &&Seat| seat.home.name.as_str() == name;
        self.seats.iter().find(is_it).expect("a Home").is_open
    }

    /// What the owner goes by on the board of the Home that is called `name`.
    pub(in crate::app) fn owner_of(&self, name: &str) -> Option<String> {
        let is_it = |seat: &&Seat| seat.home.name.as_str() == name;
        let seat = self.seats.iter().find(is_it).expect("a Home");
        seat.session.store.owner_name().and_then(|name| name.0)
    }

    /// Whether the list of all Homes shows.
    pub(in crate::app) fn shows_all(&self) -> bool {
        self.all.shows
    }

    /// How often the list looked for the row that its cursor belongs on.
    pub(in crate::app) fn looked(&self) -> usize {
        self.all.looked
    }

    /// The row under the cursor of the list, and whose it is.
    pub(in crate::app) fn cursor(&self) -> (&str, Option<Uuid>) {
        (
            self.shown(),
            self.seats[self.shown].session.model.cursor_row(),
        )
    }

    /// What the Home that shows is called, or that has the cursor of the list.
    pub(in crate::app) fn shown(&self) -> &str {
        self.seats[self.shown].home.name.as_str()
    }

    /// Have the time be over that somebody waits for a Home that says nothing.
    pub(in crate::app) fn lose_patience(&mut self) {
        self.patient_until = Some(Instant::now());
    }
}
