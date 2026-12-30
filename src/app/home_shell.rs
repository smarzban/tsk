//! One terminal for the boards of several Homes. Each has a seat: a whole session of its own, with
//! its link, its tasks, its view, its drafts and its settings. One shows, and the others keep up
//! behind it. No task, name or directory of one ever gets to another.
//!
//! A Home without a board to show has a seat all the same, which says why. Its board opens there as
//! soon as there is one, and closes at once when its Home says no: only what somebody typed stays.

use std::io::{self, Write};
use std::rc::Rc;
use std::time::{Duration, Instant};

use ratatui_core::backend::Backend;
use ratatui_core::layout::Rect;
use ratatui_core::terminal::Terminal;
use uuid::Uuid;

use super::backend::{BoardBackend, BoardStamp, RemoteBoardBackend, OPEN_PATIENCE};
use super::bootstrap::model_of;
use super::session::{BoardEvents, BoardSession, SessionEnv, Step, Turns};
use super::worker_hub::WorkerHub;
use crate::cli::home::route::{Boards, Routed};
use crate::cli::home::Failure;
use crate::domain::DomainState;
use crate::homes::{ClientRoot, HomeSlot};
use crate::scope::with_projects_elsewhere;
use crate::ui::board::{BoardInputMode, BoardModel, HomeEntry};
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

struct Seat {
    home: HomeSlot,
    routed: Option<Routed>,
    session: BoardSession<RemoteBoardBackend>,
    /// Its board shows. Else there is only why not.
    is_open: bool,
    entry: Option<Entry>,
    /// What there was when no board was found, and when: looking reads files.
    looked: Option<(BoardStamp, bool, Instant)>,
    /// What Home said against showing its board. That holds until it lets this device in again: being
    /// out of reach after that must not bring back what is kept here.
    held: Option<Failure>,
}

impl Seat {
    fn new(opening: Opening, hub: Rc<WorkerHub>, env: SessionEnv, area: Rect) -> Self {
        let Opening {
            home,
            backend,
            routed,
        } = opening;
        let backend = backend.beside_others();
        let (domain, model) = (DomainState::new(), closed_model(&home, &backend, None));
        let session = BoardSession::in_hub(hub, backend, domain, model, false, env, area);
        let mut seat = Self {
            home,
            routed,
            session,
            is_open: false,
            entry: None,
            looked: None,
            held: None,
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
        self.hear_refusal();
        let store = &self.session.store;
        let board = store.latest().ok();
        let Some(domain) = board.filter(|_| self.held.is_none() || store.is_linked()) else {
            let why = why_closed(&self.home, store, self.held.as_ref());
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
        self.session.begin_anew(domain, model);
        self.is_open = true;
        self.held = None;
    }

    /// Note what was said against the board, if that is to hold.
    fn hear_refusal(&mut self) {
        let said = self.session.store.refusal();
        if let Some(said) = said.filter(Failure::holds_the_board_closed) {
            self.held = Some(said);
        }
    }

    /// Show nothing of the board any more, whatever is open on it. What somebody typed there and did
    /// not save is theirs: that alone stays, by itself.
    fn close(&mut self) {
        self.hear_refusal();
        let typed = self.session.model.typed_text();
        let mut model = closed_model(&self.home, &self.session.store, self.held.as_ref());
        model.keep_typed_text(typed);
        self.session.begin_anew(DomainState::new(), model);
        self.is_open = false;
        self.looked = None;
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

fn why_closed(home: &HomeSlot, backend: &RemoteBoardBackend, held: Option<&Failure>) -> String {
    match backend.is_opening() {
        true => format!("opening the board on {}…", home.name),
        false => backend.why_closed_here(held),
    }
}

/// What shows where there is no board: how to get to another one.
fn closed_model(
    home: &HomeSlot,
    backend: &RemoteBoardBackend,
    held: Option<&Failure>,
) -> BoardModel {
    let mut model = BoardModel::from_domain(&DomainState::new(), None);
    model.set_home_closed(&why_closed(home, backend, held));
    model
}

/// The boards of all Homes here, and which one shows.
pub(in crate::app) struct HomeShell {
    seats: Vec<Seat>,
    shown: usize,
    /// When nobody waits any longer for a Home that says nothing. `None` once that is over.
    patient_until: Option<Instant>,
}

impl HomeShell {
    /// The boards that are being `opening`, in `area`, with the one of the Home in `first` to show.
    pub(in crate::app) fn new(
        opening: Vec<Opening>,
        first: Uuid,
        env: &SessionEnv,
        area: Rect,
    ) -> Self {
        // One for all: whatever lands for one of them may change what the switcher says.
        let hub = Rc::new(WorkerHub::new());
        let seat = |opening| Seat::new(opening, Rc::clone(&hub), env.clone(), area);
        let seats: Vec<Seat> = opening.into_iter().map(seat).collect();
        let shown = seats.iter().position(|seat| seat.home.slot == first);
        Self {
            seats,
            shown: shown.unwrap_or(0),
            patient_until: Some(Instant::now() + OPEN_PATIENCE),
        }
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
        for (at, seat) in self.seats.iter_mut().enumerate() {
            seat.follow(at == shown);
        }
        let entries: Vec<HomeEntry> = self.seats.iter_mut().map(Seat::entry).collect();
        let seat = &mut self.seats[shown];
        seat.session.model.set_homes(&entries, seat.home.slot);
    }

    fn show(&mut self, at: usize) {
        let area = self.seats[self.shown].session.area();
        self.shown = at;
        self.seats[at].session.shows_in(area);
    }

    /// Go to the Home that somebody chose, unless something here is not done.
    fn go_where_asked(&mut self) {
        let session = &mut self.seats[self.shown].session;
        let Some(slot) = session.model.take_chosen_home() else {
            return;
        };
        if session.model.refuse_home_switch() {
            return;
        }
        let at = self.seats.iter().position(|seat| seat.home.slot == slot);
        if let Some(at) = at {
            self.show(at);
        }
    }

    /// Whether to stay, as another board than the one that shows has something that would be lost. That
    /// one shows then.
    fn refuse_quit(&mut self) -> bool {
        let unsaved = |seat: &Seat| seat.session.has_unsaved_work();
        let Some(at) = self.seats.iter().position(unsaved) else {
            return false;
        };
        if at != self.shown {
            self.show(at);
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

    /// What the Home that shows is called.
    pub(in crate::app) fn shown(&self) -> &str {
        self.seats[self.shown].home.name.as_str()
    }

    /// Have the time be over that somebody waits for a Home that says nothing.
    pub(in crate::app) fn lose_patience(&mut self) {
        self.patient_until = Some(Instant::now());
    }
}
