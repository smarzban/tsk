//! The board of Home on an open screen: one link to it, opened again whenever it ends, and the
//! newest copy of the board that came over it.
//!
//! A thread of its own opens the link and waits for word of changes. The event loop only reads the
//! copy, or asks over a link that is open and gives up soon. While there is none the board is the
//! one that is kept here, and what is changed on it is sent by that thread later ([`Keeper`]). How
//! the link itself is doing is never written to a file.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use uuid::Uuid;

use super::offline::{needs_home, Keeper, Kept};
use super::place::{Claim, Known, Place};
use super::sync::{Choice, Waiting};
use super::translate::{is_there, translate, Untranslated};
use super::{copy, Client, Failure, HomeBoard};
use crate::cli::serve::rpc::change::{Change, Changes, NewCheckout, Undo};
use crate::cli::serve::rpc::view::UndoView;
use crate::cli::serve::rpc::{BoardState, Changed, BOARD_CHANGED};
use crate::device::Role;
use crate::devices::HomeCredentials;
use crate::domain::{DomainState, Made, Present, Task, TaskScope, UndoEntry, OWNER};
use crate::scope::remote_project_key;
use crate::transport::{Handler, Peer, RpcError};
use crate::worker_hub::{WorkerEvent, WorkerWaker};

/// How long the link's own thread waits for a whole board.
const FETCH: Duration = Duration::from_secs(60);
/// How long the event loop waits for an answer.
const AT_ONCE: Duration = Duration::from_secs(8);
/// How often an open link is tried, and how long that try has.
const LOOK_EVERY: Duration = Duration::from_secs(5);
const LOOK_TIMEOUT: Duration = Duration::from_secs(10);
/// The waits between two tries to open the link: twice as long each time.
const RETRY_FIRST: Duration = Duration::from_millis(500);
const RETRY_MAX: Duration = Duration::from_secs(15);
/// How often what Home did not take is sent again over a link that stays open.
const SEND_AGAIN: Duration = Duration::from_secs(15);

/// What Home refuses an undo with when something else is the last by then.
const UNDO_CHANGED: &str = "undo-changed";
const NOTHING_TO_UNDO: &str = "nothing-to-undo";
const ROLE_REFUSED: &str = "role-refused";

/// Opens a link to Home. Tests bring their own.
pub trait Dial: Send + Sync + 'static {
    /// `news` answers what Home sends.
    fn dial(&self, news: News) -> Result<Dialed, Failure>;
}

/// An open link.
pub struct Dialed(pub(super) Client);

impl Dialed {
    /// Go in as the device of `credentials`.
    pub fn to_home(credentials: &HomeCredentials, news: News) -> Result<Self, Failure> {
        Ok(Self(Client::open(credentials, news)?))
    }
}

impl Dial for HomeCredentials {
    fn dial(&self, news: News) -> Result<Dialed, Failure> {
        Dialed::to_home(self, news)
    }
}

/// The link, shared by its thread and the board.
pub struct HomeLink {
    shared: Arc<Shared>,
}

/// How long things take. Tests hurry.
#[derive(Clone, Copy)]
struct Pace {
    at_once: Duration,
    look_every: Duration,
    send_again: Duration,
}

const PACE: Pace = Pace {
    at_once: AT_ONCE,
    look_every: LOOK_EVERY,
    send_again: SEND_AGAIN,
};

struct Shared {
    dial: Box<dyn Dial>,
    pace: Pace,
    name: String,
    /// Keeps the board for while there is no link. Without one it is only read then.
    keeper: Option<Keeper>,
    state: Mutex<State>,
    changed: Condvar,
    #[cfg(test)]
    then: Mutex<Option<Then>>,
}

/// What a test has happen, and where.
#[cfg(test)]
type Then = (Point, Box<dyn FnOnce() + Send>);

/// Where a test may have something else happen.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Point {
    /// A change is kept here, and its board is not the one to show yet.
    Kept,
    /// All that waited was sent.
    Sent,
    /// Home said that it saved a change, and its board is not here yet.
    Saved,
}

#[derive(Default)]
struct State {
    open: Option<Arc<Client>>,
    copy: Option<Arc<HomeBoard>>,
    /// The board that is kept here, with the [`Keeper::stamp`] it was read at.
    kept: Option<(u64, Arc<HomeBoard>, usize)>,
    /// How many changes Home was sent last and did not take, or not yet, and why.
    stuck: Option<(usize, String)>,
    /// The first of them, when it is for a person to settle.
    to_settle: Option<Waiting>,
    /// What came of the choice that somebody made last, until it is told.
    settled: Option<String>,
    /// The machines that are connected to Home.
    present: Option<Present>,
    /// The undo that was asked for last and never answered, by its entry.
    undoing: Option<String>,
    /// The changes of a project's title that were sent and never answered, each with the version
    /// of the board it was made on.
    titling: BTreeMap<Uuid, String>,
    /// The tasks that were sent and never answered, each by the revision it has here: a change of it
    /// made anew has another one.
    unanswered: BTreeSet<Uuid>,
    /// Moves with every new copy, and whenever the link opens or ends.
    moves: u64,
    /// Someone waits for a board. Two at a time could leave the older one behind.
    asking: bool,
    /// How the first try to open the link went is known.
    tried: bool,
    /// Why the last try to open the link, or to get the board over it, failed.
    failed: Option<Failure>,
    /// The board is closed.
    over: bool,
    waker: WorkerWaker,
}

impl State {
    fn moved(&mut self, event: WorkerEvent) {
        self.moves += 1;
        self.waker.wake(event);
    }

    /// Why nothing can be asked.
    fn away(&self) -> Failure {
        let away = || Failure::Away("no link".into());
        self.failed.clone().unwrap_or_else(away)
    }

    /// Whether Home is out of reach, as far as anybody knows. One that said no is not.
    fn is_offline(&self) -> bool {
        self.open.is_none() && self.tried && self.away().may_pass()
    }

    /// Whether only a new link can bring the board: this one was let go, or Home said no.
    fn is_done_with(&self) -> bool {
        self.open.is_none() || self.failed.as_ref().is_some_and(Failure::closes_the_board)
    }
}

/// What a save put into the history of the owner's at Home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Undoable {
    /// Nothing that can be taken back from here: it waits here, or this device is not of the owner's.
    Nothing,
    /// The entry by this name.
    Entry(String),
    /// An entry, among others that came meanwhile. Nobody can say which.
    Unknown,
}

/// Whether what was saved is on the board at Home.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AtHome {
    /// It waits here, or there was nothing to save.
    Not,
    /// It is, and that board came.
    Whole,
    /// It is, and nobody can say more: of that board only its tasks came, or a later one did, or it was sent
    /// before. Its entry may be gone by now or be among those that were known.
    Unsure,
}

/// Which entry of the history `now` is the one that was just saved here, which is `own` in the history of the
/// copy. `before` are those that were known then, and `state` is the board that came.
fn own_entry(
    before: &BTreeSet<String>,
    now: &[UndoView],
    own: &UndoEntry,
    state: &DomainState,
    at_home: AtHome,
) -> Undoable {
    let of: Vec<Uuid> = own.targets().into_iter().map(|(id, _)| id).collect();
    // Of no task: only what was done says that it may be this one, and only while that still holds.
    let words: Option<Vec<&str>> = match of.is_empty() {
        true => {
            let leaves = own.leaf_entries().into_iter();
            leaves.map(|leaf| word_of(leaf, state)).collect()
        }
        false => None,
    };
    // Home may have started tasks with it, and others may have done something meanwhile.
    let is_it = |undo: &&UndoView| match (of.is_empty(), &words) {
        (false, _) => of.iter().all(|id| undo.tasks.contains(id)),
        (true, Some(words)) => undo.tasks.is_empty() && undo.what == *words,
        (true, None) => false,
    };
    let new = now.iter().filter(|undo| !before.contains(&undo.entry));
    let mut new = new.filter(is_it);
    match (new.next(), new.next()) {
        // A board that came in part has a history from before it, which may lack this one.
        (Some(only), None) if at_home == AtHome::Whole => Undoable::Entry(only.entry.clone()),
        _ => Undoable::Unknown,
    }
}

/// What Home calls a change that is of no task, as long as `state` still has it.
fn word_of(leaf: &UndoEntry, state: &DomainState) -> Option<&'static str> {
    let (word, is_so) = match leaf {
        UndoEntry::ProjectTitle { path, title, .. } => (
            "project-title",
            state.project_titles().get(path) == title.as_ref(),
        ),
        UndoEntry::HideAssignee { name, .. } => {
            ("hide-assignee", state.hidden_assignees().contains(name))
        }
        UndoEntry::ShowAssignee { name, .. } => {
            ("show-assignee", !state.hidden_assignees().contains(name))
        }
        _ => return None,
    };
    is_so.then_some(word)
}

/// Whether nothing more comes of asking for the same undo again. All else may pass.
pub fn ends_an_undo(failure: &Failure) -> bool {
    const FOR_GOOD: [&str; 4] = [UNDO_CHANGED, NOTHING_TO_UNDO, ROLE_REFUSED, "stale-undo"];
    matches!(failure, Failure::Refused { code, .. } if FOR_GOOD.contains(&code.as_str()))
}

/// Something else was done last, so what it was asked for is not taken back.
pub fn overtaken() -> Failure {
    Failure::Refused {
        code: UNDO_CHANGED.into(),
        message: "something else was done on the board meanwhile; look again".into(),
    }
}

/// Whether Home said that something else was done last.
pub fn is_overtaken(failure: &Failure) -> bool {
    matches!(failure, Failure::Refused { code, .. } if code == UNDO_CHANGED)
}

/// Hears that the board changed, and gets it.
#[derive(Clone)]
pub struct News(Weak<Shared>);

impl Handler for News {
    fn request(&self, _: &Peer, method: &str, _: Value) -> Result<Value, RpcError> {
        // Nothing on this machine is Home's to ask for.
        Err(RpcError::unknown_method(method))
    }

    fn notification(&self, _: &Peer, method: &str, params: Value) {
        if method != BOARD_CHANGED {
            return;
        }
        let Some(shared) = self.0.upgrade() else {
            return;
        };
        let now = serde_json::from_value::<BoardState>(params).ok();
        // Whoever watches the link looks again soon when this fails.
        let _ = shared.fetch(now.map(|now| now.version), FETCH);
    }
}

impl HomeLink {
    /// Start opening a link through `dial` to a Home people call `name`.
    pub fn through(dial: impl Dial, name: &str) -> Self {
        Self::with(dial, name, PACE, None)
    }

    /// [`Self::through`], for a device that goes on working while there is no link: its state is in
    /// `state_dir`, and `credentials` say which board that is.
    pub fn keeping(
        dial: impl Dial,
        name: &str,
        state_dir: &Path,
        credentials: &HomeCredentials,
    ) -> Self {
        let keeper = Keeper::new(state_dir, credentials);
        Self::with(dial, name, PACE, Some(keeper))
    }

    fn with(dial: impl Dial, name: &str, pace: Pace, keeper: Option<Keeper>) -> Self {
        let shared = Arc::new(Shared {
            pace,
            dial: Box::new(dial),
            name: name.to_string(),
            keeper,
            state: Mutex::default(),
            changed: Condvar::new(),
            #[cfg(test)]
            then: Mutex::default(),
        });
        let keeping = Arc::clone(&shared);
        let started = thread::Builder::new()
            .name("tsk-home-link".into())
            .spawn(move || keeping.stay_linked());
        if started.is_err() {
            shared.lock().tried = true;
        }
        Self { shared }
    }

    /// [`Self::through`], with an event loop that waits for an answer up to `at_once`.
    #[cfg(test)]
    fn hurried(dial: impl Dial, at_once: Duration) -> Self {
        Self::with(dial, "box", Pace { at_once, ..PACE }, None)
    }

    /// What people call Home.
    pub fn name(&self) -> &str {
        &self.shared.name
    }

    /// Wake the board through `waker` from now on.
    pub fn wake_through(&self, waker: WorkerWaker) {
        self.shared.lock().waker = waker;
    }

    /// Wait up to `patience` for the first try to open the link, and say whether one is open.
    pub fn opened_within(&self, patience: Duration) -> bool {
        let shared = &self.shared;
        let waited = shared
            .changed
            .wait_timeout_while(shared.lock(), patience, |state| !state.tried);
        let state = waited.unwrap_or_else(PoisonError::into_inner).0;
        state.open.is_some()
    }

    /// Go on without a link for now. The first try to open one may take as long as it likes: until
    /// it has come to something the board is the one that is kept here.
    pub fn wait_no_longer(&self) {
        let mut state = self.shared.lock();
        if !state.tried {
            state.tried = true;
            state.moved(WorkerEvent::EnvLink);
        }
    }

    /// How the first try to open the link went is known, or nobody waits for that.
    pub fn tried(&self) -> bool {
        self.shared.lock().tried
    }

    /// Moves with every new copy, whenever the link opens or ends, and while there is none with
    /// what is kept here: another command may add to that.
    pub fn moves(&self) -> (u64, u64) {
        let state = self.shared.lock();
        let (moves, offline) = (state.moves, state.is_offline());
        drop(state);
        let keeper = self.shared.keeper.as_ref().filter(|_| offline);
        (moves, keeper.map_or(0, Keeper::stamp))
    }

    /// The newest copy that came, without asking for a newer one. While there is no link, the board
    /// that is kept here.
    pub fn latest(&self) -> Result<Arc<HomeBoard>, Failure> {
        let state = self.shared.lock();
        match (&state.open, &state.copy) {
            (Some(_), Some(copy)) if state.failed.is_none() => Ok(Arc::clone(copy)),
            _ => {
                let (offline, away) = (state.is_offline(), state.away());
                drop(state);
                match offline {
                    true => self.shared.kept(&away),
                    false => Err(away),
                }
            }
        }
    }

    /// What is different from a board that is as it is at Home: that there is no link, or that
    /// changes wait. For one line.
    pub fn standing(&self) -> Option<String> {
        let state = self.shared.lock();
        let (name, offline) = (self.name(), state.is_offline());
        let waiting = |count: usize| match count {
            1 => "1 change to send".to_string(),
            count => format!("{count} changes to send"),
        };
        if !offline {
            let (count, why) = state.stuck.as_ref()?;
            let settle = match state.to_settle {
                Some(_) => " · : settles it",
                None => "",
            };
            return Some(format!("{}: {name} says {why}{settle}", waiting(*count)));
        }
        let kept = state.kept.as_ref().map_or(0, |(_, _, waiting)| *waiting);
        Some(match kept {
            0 => format!("Home {name} offline"),
            kept => match state.to_settle {
                Some(_) => format!("Home {name} offline · {} · : settles one", waiting(kept)),
                None => format!("Home {name} offline · {}", waiting(kept)),
            },
        })
    }

    /// The change that Home did not take and that a person has to settle, with how many wait behind
    /// it.
    pub fn to_settle(&self) -> Option<(Waiting, usize)> {
        let first = self.shared.lock().to_settle.clone()?;
        let waiting = self.waiting();
        Some((first, waiting.saturating_sub(1)))
    }

    /// Which Home, board and device what is kept here belongs to.
    pub fn kept_for(&self) -> Option<crate::spool::Link> {
        let keeper = self.shared.keeper.as_ref()?;
        Some(keeper.link().clone())
    }

    /// How many changes wait here to be sent.
    pub fn waiting(&self) -> usize {
        self.shared.keeper.as_ref().map_or(0, Keeper::waiting)
    }

    /// Moves with what is kept here, whether there is a link or not: another command may settle a
    /// change that waits.
    pub fn kept_stamp(&self) -> u64 {
        self.shared.keeper.as_ref().map_or(0, Keeper::stamp)
    }

    /// Have the change that [`Self::to_settle`] gave as `shown` go by `choice`, and send what waits.
    /// That may take as long as Home does, so it is done beside the event loop, and
    /// [`Self::take_settled`] says what came of it.
    pub fn settle_change(&self, shown: Waiting, choice: Choice) {
        let shared = Arc::clone(&self.shared);
        let started = thread::Builder::new()
            .name("tsk-home-settle".into())
            .spawn(move || shared.settle_change(&shown, choice));
        if started.is_err() {
            self.shared
                .told("nothing was settled: no thread for it".into());
        }
    }

    /// Have the board say `note`, as what came of a choice.
    pub fn say(&self, note: &str) {
        self.shared.told(note.to_string());
    }

    /// What came of the last choice, once.
    pub fn take_settled(&self) -> Option<String> {
        self.shared.lock().settled.take()
    }

    /// The machines that are connected to Home. `None` while nobody can say.
    pub fn present(&self) -> Option<Present> {
        let state = self.shared.lock();
        state.present.clone().filter(|_| state.open.is_some())
    }

    /// Why the last try to open the link failed.
    pub fn failed(&self) -> Option<Failure> {
        self.shared.lock().failed.clone()
    }

    /// The board as it is at Home now. For the event loop: it gives up soon.
    pub fn fresh(&self) -> Result<Arc<HomeBoard>, Failure> {
        if let Some(away) = self.offline() {
            return self.shared.kept(&away);
        }
        let client = self.shared.open()?;
        let now = self.shared.look(&client, self.shared.pace.at_once)?;
        self.shared.fetch(Some(now), self.shared.pace.at_once)
    }

    /// [`Self::save`], and which entry Home has for it in its history. `own` is the one that it has in the
    /// history of the copy, or `None` for a change that nobody takes back.
    pub fn save_to_undo(
        &self,
        made: &Made,
        own: Option<&UndoEntry>,
    ) -> Result<(Arc<HomeBoard>, Option<String>, Undoable), Failure> {
        let before = self.shared.lock().copy.clone();
        let before = before.iter().flat_map(|copy| &copy.undo);
        let before: BTreeSet<String> = before.map(|undo| undo.entry.clone()).collect();
        let (board, note, at_home) = self.save_or_keep(made)?;
        let own = own.filter(|_| at_home != AtHome::Not && board.you.role == Role::Owner);
        let undoable = own.map_or(Undoable::Nothing, |own| {
            own_entry(&before, &board.undo, own, &board.state, at_home)
        });
        Ok((board, note, undoable))
    }

    /// Save what was `made` on the copy. The board with it, and what it moved on. For the event
    /// loop. After [`Failure::Unanswered`] the same may be sent again: it is made once.
    pub fn save(&self, made: &Made) -> Result<(Arc<HomeBoard>, Option<String>), Failure> {
        let (board, note, _) = self.save_or_keep(made)?;
        Ok((board, note))
    }

    fn save_or_keep(
        &self,
        made: &Made,
    ) -> Result<(Arc<HomeBoard>, Option<String>, AtHome), Failure> {
        if let (Some(_), Some(keeper)) = (self.offline(), &self.shared.keeper) {
            return self
                .save_here(keeper, made)
                .map(|board| (board, None, AtHome::Not));
        }
        let mut copy = self.shared.copy()?;
        let again = self.was_sent(made);
        let titles_again = self.titles_before(made).next().is_some();
        if again || titles_again {
            // The copy may be from before the first try came through.
            copy = self.fresh()?;
        }
        self.titles_may_go(&copy, made)?;
        let mut changes = match translate(&copy.state, made, OWNER, copy.machine()) {
            // It came through before, and only its answer was lost.
            Err(Untranslated::Overtaken)
                if again && is_there(&copy.state, made, copy.machine(), &copy.signs) =>
            {
                self.answered(made);
                return Ok((copy, None, AtHome::Unsure));
            }
            Ok(changes) if changes.changes.is_empty() => {
                // So it is with a title that came through.
                if !(again || titles_again) {
                    return Ok((copy, None, AtHome::Not));
                }
                self.answered(made);
                return Ok((copy, None, AtHome::Unsure));
            }
            Err(why) => return Err(not_said(why)),
            Ok(changes) => changes,
        };
        // Home looks again: the title may be changed, and changed back, until this gets there.
        for (project, _) in self.titles_before(made) {
            for change in &mut changes.changes {
                if let Change::ProjectTitle(set) = change {
                    if set.project == project {
                        set.board_version = Some(copy.version.clone());
                    }
                }
            }
        }
        let saved = self.shared.change(&changes);
        match &saved {
            Ok(_) => self.answered(made),
            Err(Failure::Unanswered(_)) => {
                let mut state = self.shared.lock();
                state.unanswered.extend(revisions(made));
                for change in title_changes(made) {
                    let on = || copy.version.clone();
                    state.titling.entry(change).or_insert_with(on);
                }
            }
            // Refused is refused also the next time, and what was sent before may still be there.
            Err(_) => {}
        }
        saved.map(|(board, note, is_whole)| {
            let at_home = match is_whole && !again && !titles_again {
                true => AtHome::Whole,
                false => AtHome::Unsure,
            };
            (board, note, at_home)
        })
    }

    /// Why there is no link, unless there is one, or Home itself said no.
    fn offline(&self) -> Option<Failure> {
        let state = self.shared.lock();
        state.is_offline().then(|| state.away())
    }

    /// Save what was `made` on the board that is kept here, for Home to hear of later.
    fn save_here(&self, keeper: &Keeper, made: &Made) -> Result<Arc<HomeBoard>, Failure> {
        let only_new = made.changed.is_empty() && made.projects.is_empty();
        let sent = self.was_sent(made) || self.titles_before(made).next().is_some();
        if sent && !only_new {
            // It may be there, and only Home can say. A new task it knows again by its id.
            return Err(Failure::Unanswered("Home never answered".into()));
        }
        // From before the change: the files are other ones after it, so what is kept is read again
        // by whoever looks next. Another command may have added to it by then.
        let stamp = keeper.stamp();
        let queued = keeper.queue(|board| {
            let changes = translate(&board.state, made, OWNER, board.machine());
            let changes = changes.map_err(not_said)?;
            let something = !changes.changes.is_empty();
            Ok::<_, Failure>(((), something.then(|| (changes, Default::default()))))
        })?;
        self.answered(made);
        #[cfg(test)]
        self.shared.reached(Point::Kept);
        Ok(self.shared.keep(stamp, queued.kept))
    }

    /// Whether all the tasks of `made` were sent as they are, and nobody said what came of it.
    fn was_sent(&self, made: &Made) -> bool {
        let state = self.shared.lock();
        let mut sent = revisions(made).peekable();
        sent.peek().is_some() && sent.all(|revision| state.unanswered.contains(&revision))
    }

    /// All that was `made` is on the board.
    fn answered(&self, made: &Made) {
        let mut state = self.shared.lock();
        // An undo from now on is of this.
        state.undoing = None;
        for revision in revisions(made) {
            state.unanswered.remove(&revision);
        }
        for change in title_changes(made) {
            state.titling.remove(&change);
        }
    }

    /// Whether the titles in `made` can be sent. One that was sent before may have been taken, and
    /// have got a later one since, which may even be the one from before. Only a board where
    /// nothing at all happened meanwhile, or that has the title, says that it is not so.
    fn titles_may_go(&self, copy: &HomeBoard, made: &Made) -> Result<(), Failure> {
        let moved = self.titles_before(made).any(|(project, before)| {
            let there = copy.state.project_title(project).unwrap_or_default();
            before != copy.version && made.projects[project].title.as_deref() != Some(there)
        });
        match moved {
            false => Ok(()),
            true => Err(Failure::Refused {
                code: "title-changed".into(),
                message: "the board changed meanwhile; look at the title again".into(),
            }),
        }
    }

    /// The projects whose title in `made` was sent before and never answered, each with the
    /// version of the board that it was made on.
    fn titles_before<'a>(&self, made: &'a Made) -> impl Iterator<Item = (&'a str, String)> {
        let state = self.shared.lock();
        let before = made.projects.iter().filter_map(|(project, change)| {
            let version = state.titling.get(&change.title_change?)?;
            Some((project.as_str(), version.clone()))
        });
        before.collect::<Vec<_>>().into_iter()
    }

    /// Have the tasks of `made` that are of the directory `place` go to its project at Home, and
    /// have Home know that this device has it. It finds the project by where it is, then by what it
    /// is a clone of, and makes one of it last. Only what is saved there makes it one. Right before
    /// Home is told, `may_tell` has the last word, given what Home knows of the place itself.
    pub fn settle(
        &self,
        place: &Place,
        made: &mut Made,
        may_tell: impl FnOnce(Claim) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        let offline = self.offline();
        let copy = match &offline {
            Some(away) => self.shared.kept(away)?,
            None => self.shared.copy()?,
        };
        let known = place.known(&copy.state, copy.machine());
        let of = |task: &Task, project: Option<&str>| match &task.scope {
            TaskScope::Project { path } => Some(path.as_str()) == project,
            TaskScope::Global => false,
        };
        // What a board calls it that has no project of it.
        let unknown = remote_project_key(copy.machine(), &place.path);
        let unknown = unknown.as_deref();
        let clone = match &known {
            Known::Clone(project) => Some(project.as_str()),
            _ => None,
        };
        let new = made.new.iter();
        let concerned = new
            .clone()
            .chain(&made.changed)
            .any(|task| of(task, unknown))
            || clone.is_some() && new.clone().any(|task| of(task, clone));
        if !concerned {
            return Ok(());
        }
        let project = match known {
            Known::Here(project) => project,
            _ if copy.you.role < Role::Editor => return Ok(()),
            Known::Several(projects) => return Err(Known::ambiguous(&projects, &copy.state)),
            // Home hears where the clone is the next time something is added there.
            Known::Clone(project) if offline.is_some() => project,
            Known::No if offline.is_some() => {
                let what = format!(
                    "the first task of {}, which Home does not know,",
                    place.path
                );
                return Err(needs_home(&what));
            }
            known => {
                may_tell(known.claim())?;
                self.check_out(place)?
            }
        };
        for task in made.new.iter_mut().chain(&mut made.changed) {
            if of(task, unknown) {
                task.scope = TaskScope::Project {
                    path: project.clone(),
                };
            }
        }
        Ok(())
    }

    fn check_out(&self, place: &Place) -> Result<String, Failure> {
        let checkout = Change::Checkout(NewCheckout {
            path: place.path.clone(),
            project: None,
            origin: place.origin.as_ref().map(ToString::to_string),
            title: Some(place.name().to_string()),
            new: false,
        });
        let (board, ..) = self.shared.change(&Changes {
            agent: None,
            expect: Default::default(),
            changes: vec![checkout],
        })?;
        // Known there by now, whether the board that says so came or not.
        let project = board.state.project_at(board.machine(), &place.path);
        project.ok_or_else(busy)
    }

    /// Take back what was done last, as the board shows it here. Only for a device of the owner's.
    /// After [`Failure::Unanswered`] it can be asked for again: nothing else is taken back for it.
    /// The entry of the history that this took back comes with it, if it did.
    pub fn undo(&self) -> Result<(Arc<HomeBoard>, String, Option<String>), Failure> {
        self.take_back(None)
    }

    /// The same for the entry `only`, and for no other one.
    pub fn undo_only(&self, only: &str) -> Result<(Arc<HomeBoard>, String), Failure> {
        let (board, note, _) = self.take_back(Some(only))?;
        Ok((board, note))
    }

    fn take_back(
        &self,
        only: Option<&str>,
    ) -> Result<(Arc<HomeBoard>, String, Option<String>), Failure> {
        if self.offline().is_some() && self.shared.keeper.is_some() {
            return Err(needs_home("undo"));
        }
        // One that was asked for before is nothing to whoever wants another one.
        let asked = self.shared.lock().undoing.clone();
        let asked = asked.filter(|asked| only.is_none_or(|only| only == asked));
        let board = match &asked {
            None if only.is_some() => self.fresh()?,
            None => self.shared.copy()?,
            Some(entry) => {
                let board = self.fresh()?;
                self.shared.lock().undoing = None;
                let is_it = |undo: &UndoView| undo.entry == *entry;
                let there = board.undo.iter().any(is_it);
                if there && !board.undo.last().is_some_and(is_it) {
                    return Err(overtaken());
                }
                if !there {
                    // What it was for may also have changed since, which ends an undo too.
                    let note = format!(
                        "nothing more undone: {} did that undo, or its task changed since",
                        self.name()
                    );
                    return Ok((board, note, asked));
                }
                board
            }
        };
        if board.you.role != Role::Owner {
            return Err(Failure::Refused {
                code: ROLE_REFUSED.into(),
                message: format!(
                    "undo works on {}, or on a device of the owner's",
                    self.name()
                ),
            });
        }
        let last = board.undo.last().ok_or_else(|| Failure::Refused {
            code: NOTHING_TO_UNDO.into(),
            message: "nothing to undo".into(),
        })?;
        if only.is_some_and(|only| only != last.entry) {
            return Err(overtaken());
        }
        let mut what = last.what.clone();
        what.dedup();
        let of = last.tasks.iter().filter_map(|id| board.state.get(*id));
        let of: Vec<String> = of.filter_map(|task| task.board_identifier()).collect();
        let note = match of.is_empty() {
            true => format!("undone: {}", what.join(", ")),
            false => format!("undone: {} of {}", what.join(", "), of.join(", ")),
        };
        let undo = Changes {
            agent: None,
            expect: Default::default(),
            changes: vec![Change::Undo(Undo {
                entry: last.entry.clone(),
            })],
        };
        let undone = self.shared.change(&undo);
        match &undone {
            Err(Failure::Unanswered(_)) => {
                self.shared.lock().undoing = Some(last.entry.clone());
            }
            // Before the key is pressed again, what it would take back has to show.
            Err(Failure::Refused { code, .. }) if code == UNDO_CHANGED => {
                let _ = self.fresh();
            }
            _ => {}
        }
        undone.map(|(board, ..)| (board, note, Some(last.entry.clone())))
    }
}

impl Drop for HomeLink {
    fn drop(&mut self) {
        let open = {
            let mut state = self.shared.lock();
            state.over = true;
            state.open.take()
        };
        self.shared.changed.notify_all();
        if let Some(client) = open {
            client.connection().peer().close();
        }
    }
}

impl Shared {
    #[cfg(test)]
    fn reached(&self, point: Point) {
        let mut then = self.then.lock().unwrap_or_else(PoisonError::into_inner);
        if then.as_ref().is_some_and(|(at, _)| *at == point) {
            let (_, then_do) = then.take().expect("just seen");
            drop(then);
            then_do();
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Open the link, and again each time it ends, until the board is closed.
    fn stay_linked(self: Arc<Self>) {
        let mut wait = RETRY_FIRST;
        while !self.lock().over {
            if self.link_once() {
                wait = RETRY_FIRST;
            }
            self.lock().tried = true;
            self.changed.notify_all();
            let waited = self
                .changed
                .wait_timeout_while(self.lock(), wait, |state| !state.over);
            drop(waited);
            wait = (wait * 2).min(RETRY_MAX);
        }
    }

    /// Open the link and stay with it until it ends. False when it never opened.
    fn link_once(self: &Arc<Self>) -> bool {
        let opened = self.dial.dial(News(Arc::downgrade(self)));
        let client = match opened {
            Ok(Dialed(client)) => Arc::new(client),
            Err(failure) => {
                self.failed(failure);
                return false;
            }
        };
        if let Some(keeper) = &self.keeper {
            keeper.entered();
        }
        // Before the board is asked for, which then has them.
        self.send_waiting(&client);
        // Told of changes first: one between that and the board is then heard of. Open means that
        // the board came over it.
        let got = self.look(&client, FETCH).and_then(|_| {
            let _turn = self.turn(FETCH).ok_or_else(busy)?;
            self.fetch_over(&client, None, FETCH)
        });
        if let Err(failure) = got {
            self.failed(failure);
            return false;
        }
        {
            let mut state = self.lock();
            if state.over {
                client.connection().peer().close();
                return true;
            }
            state.open = Some(Arc::clone(&client));
            state.tried = true;
            state.failed = None;
            state.moved(WorkerEvent::EnvLink);
        }
        self.changed.notify_all();
        let mut sent: Option<(u64, Instant)> = None;
        loop {
            // What was made here while the link opened, and by commands that found none. The files
            // are looked at before it is sent: one that is made meanwhile has its turn next.
            let stamp = self.keeper.as_ref().map_or(0, Keeper::stamp);
            let again = |(before, at): (u64, Instant)| {
                let late = at.elapsed() >= self.pace.send_again;
                before != stamp || late && self.lock().stuck.is_some()
            };
            if sent.is_none_or(again) {
                self.send_waiting(&client);
                #[cfg(test)]
                self.reached(Point::Sent);
                sent = Some((stamp, Instant::now()));
            }
            if let Ok(present) = client.present(LOOK_TIMEOUT) {
                self.present(present);
            }
            if client
                .connection()
                .ended_within(self.pace.look_every)
                .is_some()
            {
                break;
            }
            // Makes good for news whose board could not be had, or that never came.
            match self.look(&client, LOOK_TIMEOUT) {
                Ok(now) => drop(self.fetch(Some(now), FETCH)),
                Err(why) if why.may_pass() => break,
                Err(refused) => self.failed(refused),
            }
            if self.lock().is_done_with() {
                break;
            }
        }
        self.let_go(&client);
        true
    }

    /// Send what was made here while there was no link. What Home does not take waits, and is told.
    fn send_waiting(&self, client: &Client) {
        let Some(keeper) = &self.keeper else {
            return;
        };
        let stuck = match keeper.send_waiting(client, FETCH) {
            Ok(sent) => sent.stuck,
            Err(failure) => match keeper.waiting() {
                0 => None,
                waiting => Some((waiting, failure.message().to_string())),
            },
        };
        let to_settle = keeper.to_settle();
        let mut state = self.lock();
        if (&state.stuck, &state.to_settle) != (&stuck, &to_settle) {
            state.stuck = stuck;
            state.to_settle = to_settle;
            state.moved(WorkerEvent::EnvLink);
        }
    }

    /// [`HomeLink::settle_change`], on a thread of its own.
    fn settle_change(&self, shown: &Waiting, choice: Choice) {
        let Some(keeper) = &self.keeper else {
            return;
        };
        let seq = shown.seq;
        let told = match keeper.resolve(seq, choice, Some(shown)) {
            Err(failure) => failure.message().to_string(),
            Ok(_) => {
                let open = self.lock().open.clone();
                match (choice, &open) {
                    (Choice::KeepHome | Choice::Drop, _) => format!("change #{seq} dropped"),
                    (Choice::KeepMine, Some(_)) => format!("change #{seq} goes to {}", self.name),
                    (Choice::KeepMine, None) => {
                        format!("change #{seq} goes once {} is back", self.name)
                    }
                }
            }
        };
        let open = self.lock().open.clone();
        match open {
            Some(client) => self.send_waiting(&client),
            None => self.lock().to_settle = keeper.to_settle(),
        }
        let again = {
            let state = self.lock();
            let first = state.to_settle.as_ref().map(|first| first.seq);
            let why = state.stuck.as_ref().map(|(_, why)| why.clone());
            why.filter(|_| choice == Choice::KeepMine && first == Some(seq))
        };
        // Someone may have changed it once more since the card was opened.
        self.told(match again {
            Some(why) => format!("{} still says {why} · : settles it", self.name),
            None => told,
        });
    }

    fn told(&self, settled: String) {
        let mut state = self.lock();
        state.settled = Some(settled);
        state.moved(WorkerEvent::EnvLink);
    }

    /// The board that is kept here, for a Home that `away` says is out of reach.
    fn kept(&self, away: &Failure) -> Result<Arc<HomeBoard>, Failure> {
        let keeper = self.keeper.as_ref().ok_or_else(|| away.clone())?;
        let stamp = keeper.stamp();
        if let Some((read, board, _)) = &self.lock().kept {
            if *read == stamp {
                return Ok(Arc::clone(board));
            }
        }
        Ok(self.keep(stamp, keeper.kept(away)?))
    }

    fn keep(&self, stamp: u64, kept: Kept) -> Arc<HomeBoard> {
        let board = Arc::new(kept.board);
        let to_settle = self.keeper.as_ref().and_then(Keeper::to_settle);
        let mut state = self.lock();
        state.kept = Some((stamp, Arc::clone(&board), kept.waiting));
        state.to_settle = to_settle;
        drop(state);
        board
    }

    fn present(&self, present: Present) {
        let mut state = self.lock();
        if state.present.as_ref() != Some(&present) {
            state.present = Some(present);
            state.moved(WorkerEvent::EnvLink);
        }
    }

    /// The link did not open, or brings no board, and why. What holds the board closed stays until a
    /// link opens: whatever is in the way after that would bring back the board that is kept here.
    fn failed(&self, failure: Failure) {
        let failure = match &self.keeper {
            Some(keeper) => keeper.heard(failure),
            None => failure,
        };
        let mut state = self.lock();
        let held = state.failed.as_ref();
        let is_held = held.is_some_and(Failure::holds_the_board_closed);
        if is_held && !failure.holds_the_board_closed() {
            return;
        }
        if held != Some(&failure) {
            state.failed = Some(failure);
            state.moved(WorkerEvent::EnvLink);
        }
    }

    /// `client` is of no more use. Never waits for the other side.
    fn let_go(&self, client: &Arc<Client>) {
        {
            let mut state = self.lock();
            if state
                .open
                .as_ref()
                .is_some_and(|now| Arc::ptr_eq(now, client))
            {
                state.open = None;
                state.present = None;
                state.moved(WorkerEvent::EnvLink);
            }
        }
        let client = Arc::clone(client);
        // Closing gives the other side a moment, which the event loop does not have. Without a
        // thread, the last holder of the connection closes it.
        let _ = thread::Builder::new().spawn(move || client.connection().peer().close());
    }

    /// The newest copy, however old it is.
    fn copy(&self) -> Result<Arc<HomeBoard>, Failure> {
        let state = self.lock();
        state.copy.clone().ok_or_else(|| state.away())
    }

    fn open(&self) -> Result<Arc<Client>, Failure> {
        let state = self.lock();
        state.open.clone().ok_or_else(|| state.away())
    }

    /// Which board there is now, and be told of any other.
    fn look(&self, client: &Client, timeout: Duration) -> Result<String, Failure> {
        let answer = client.call("watch", json!({}), timeout)?;
        let now: BoardState = serde_json::from_value(answer).map_err(|_| copy::other_version())?;
        Ok(now.version)
    }

    /// The board, as `now` names it when that is known. The copy will do when it is that one.
    /// [`Failure::Unanswered`] says that someone else still waits for it: the link may be slow and
    /// is as good as it was.
    fn fetch(&self, now: Option<String>, timeout: Duration) -> Result<Arc<HomeBoard>, Failure> {
        let client = self.open()?;
        let asked = Instant::now();
        let _turn = self.turn(timeout).ok_or_else(busy)?;
        let left = timeout.saturating_sub(asked.elapsed());
        match self.fetch_over(&client, now, left) {
            Err(Failure::Away(why) | Failure::Unanswered(why)) => {
                self.let_go(&client);
                // Asking changed nothing there.
                Err(Failure::Away(why))
            }
            Err(refused) => {
                // The copy here may be an old one until the next board comes.
                self.failed(refused.clone());
                if refused.closes_the_board() {
                    self.let_go(&client);
                }
                Err(refused)
            }
            Ok(board) => {
                let mut state = self.lock();
                let failed = state.failed.as_ref();
                // It may be the copy from before a refusal that came meanwhile.
                if failed.is_some_and(|failed| !failed.holds_the_board_closed()) {
                    state.failed = None;
                    state.moved(WorkerEvent::EnvLink);
                }
                Ok(board)
            }
        }
    }

    /// [`Self::fetch`] for whoever has the [`Turn`].
    fn fetch_over(
        &self,
        client: &Client,
        now: Option<String>,
        timeout: Duration,
    ) -> Result<Arc<HomeBoard>, Failure> {
        if let Some(copy) = self.lock().copy.clone() {
            if now.as_ref() == Some(&copy.version) {
                return Ok(copy);
            }
        }
        let board = match &self.keeper {
            // Whether it can be kept shows once there is no link.
            Some(keeper) => keeper.board(client, timeout)?.0,
            None => copy::read(client.call("board", json!({}), timeout)?)?,
        };
        Ok(self.take(board))
    }

    /// Make `changes` at Home. The board with them, what they moved on, and whether that board is the
    /// very one that they made. Else others did something since, or it is the last copy with the tasks
    /// that came back.
    fn change(&self, changes: &Changes) -> Result<(Arc<HomeBoard>, Option<String>, bool), Failure> {
        let asked = Instant::now();
        let client = self.open()?;
        let done: Changed = client
            .change(changes, self.pace.at_once)
            .inspect_err(|failure| {
                if failure.may_pass() {
                    self.let_go(&client);
                }
            })?;
        let Changed {
            board,
            targets: _,
            tasks,
            released: _,
            note,
        } = done;
        #[cfg(test)]
        self.reached(Point::Saved);
        // It is saved. Whether the whole board comes as well only says how much of it shows now.
        let saved = board.version;
        let left = self.pace.at_once.saturating_sub(asked.elapsed());
        let (board, is_whole) = match self.fetch(Some(saved.clone()), left) {
            Ok(board) => {
                let is_it = board.version == saved;
                (board, is_it)
            }
            Err(_) => {
                let copy = self.copy()?;
                (self.take(copy.with_tasks(tasks)), false)
            }
        };
        Ok((board, note, is_whole))
    }

    /// Make `board` the newest copy.
    fn take(&self, board: HomeBoard) -> Arc<HomeBoard> {
        let copy = Arc::new(board);
        let mut state = self.lock();
        state.copy = Some(Arc::clone(&copy));
        state.moved(WorkerEvent::RemoteState);
        copy
    }

    /// Be the one who asks for a board, waiting up to `timeout` for the one before.
    fn turn(&self, timeout: Duration) -> Option<Turn<'_>> {
        let waited = self
            .changed
            .wait_timeout_while(self.lock(), timeout, |state| state.asking);
        let (mut state, _) = waited.unwrap_or_else(PoisonError::into_inner);
        if state.asking {
            return None;
        }
        state.asking = true;
        Some(Turn(self))
    }
}

/// The revisions that the tasks of `made` have here.
fn revisions(made: &Made) -> impl Iterator<Item = Uuid> + '_ {
    let tasks = made.new.iter().chain(&made.changed);
    tasks.map(|task| task.revision)
}

/// Which changes of a project's title are in `made`.
fn title_changes(made: &Made) -> impl Iterator<Item = Uuid> + '_ {
    made.projects.values().filter_map(|it| it.title_change)
}

/// Why what was made cannot be said to Home.
fn not_said(why: Untranslated) -> Failure {
    let (code, message) = match why {
        Untranslated::Overtaken => ("task-changed", "it changed on the board meanwhile".into()),
        Untranslated::Unsayable(what) => {
            let why = format!("{what} is changed only on the board's own machine");
            ("home-only", why)
        }
    };
    Failure::Refused {
        code: code.into(),
        message,
    }
}

fn busy() -> Failure {
    Failure::Unanswered("the board is slow to come".into())
}

struct Turn<'a>(&'a Shared);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.0.lock().asking = false;
        self.0.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::super::testing::{temp_dir, Cut, TestHome};
    use super::*;
    use crate::domain::{HumanStatus, ProvenanceOrigin, TaskEdit};
    use crate::store::TaskStore;

    const WAIT: Duration = Duration::from_secs(20);

    fn eventually(what: &str, done: impl Fn() -> bool) {
        let asked = Instant::now();
        while !done() {
            assert!(asked.elapsed() < WAIT, "never: {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Whoever has no time only stops waiting. The board that is on its way still comes, over the
    /// link that was there all along.
    #[test]
    fn a_board_that_takes_long_ends_no_link() {
        let (home, device) = (temp_dir("home"), temp_dir("laptop"));
        let store = TaskStore::new(&home);
        let add = |title: &str| {
            let added = store.locked_transition(|state| {
                let origin = ProvenanceOrigin::Manual;
                let made = state.create(title, None, TaskScope::Global, origin, None);
                made.map_err(|error| error.to_string())
            });
            added.expect("task");
        };
        add("the first");
        let way = TestHome::open(&home);
        let own = way.join(&home, "laptop", Role::Owner, &device);
        let link = HomeLink::hurried(way.way(own), Duration::from_millis(300));
        assert!(link.opened_within(WAIT));

        way.hold_boards();
        add("the second");
        eventually("it is asked for", || way.held_boards() == 1);
        let late = link.fresh().expect_err("too slow");
        assert!(matches!(late, Failure::Unanswered(_)), "{late:?}");
        let copy = link.latest().expect("the link is as good as it was");
        assert_eq!(copy.state.tasks().len(), 1);

        way.let_boards_go();
        eventually("it came", || {
            let copy = link.latest().expect("the same link");
            copy.state.tasks().len() == 2
        });
        assert_eq!(way.dialled(), 1);
        drop(link);
        for dir in [home, device] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
    /// A device that joined a Home with one task, `the first`, and has its board.
    struct Laptop {
        home: PathBuf,
        dir: PathBuf,
        way: TestHome,
        own: HomeCredentials,
    }

    impl Drop for Laptop {
        fn drop(&mut self) {
            for dir in [&self.home, &self.dir] {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    /// An open link looks around often, and tries again soon.
    const HURRY: Pace = Pace {
        look_every: Duration::from_millis(50),
        send_again: Duration::from_millis(200),
        ..PACE
    };

    impl Laptop {
        fn new() -> Self {
            let (home, dir) = (temp_dir("home"), temp_dir("laptop"));
            let mut state = DomainState::new();
            create(&mut state, "the first");
            TaskStore::new(&home).save(&state).expect("save");
            let way = TestHome::open(&home);
            let own = way.join(&home, "laptop", Role::Owner, &dir);
            Self {
                home,
                dir,
                way,
                own,
            }
        }

        fn keeper(&self) -> Keeper {
            Keeper::new(&self.dir, &self.own)
        }

        fn link(&self) -> HomeLink {
            let way = self.way.way(self.own.clone());
            let link = HomeLink::with(way, "box", HURRY, Some(self.keeper()));
            link.opened_within(WAIT);
            link
        }

        fn at_home(&self) -> Vec<String> {
            let state = TaskStore::new(&self.home).load().expect("load");
            titles(&state)
        }
    }

    fn create(state: &mut DomainState, title: &str) -> Uuid {
        let origin = ProvenanceOrigin::Manual;
        let made = state.create(title, None, TaskScope::Global, origin, None);
        made.expect("task")
    }

    fn titles(state: &DomainState) -> Vec<String> {
        let tasks = state.tasks().iter();
        tasks.map(|task| task.title.clone()).collect()
    }

    /// What another command does here without a link.
    fn add_beside(keeper: &Keeper, title: &str) {
        let title = title.to_string();
        let queued = keeper.queue(|board| {
            let mut state = board.state.clone();
            create(&mut state, &title);
            let made = state.made();
            let changes = translate(&board.state, &made, OWNER, board.machine());
            let changes = changes.map_err(not_said)?;
            Ok::<_, Failure>(((), Some((changes, Default::default()))))
        });
        queued.map(drop).expect("kept");
    }

    fn add(link: &HomeLink, title: &str) {
        let mut state = link.latest().expect("a board").state.clone();
        create(&mut state, title);
        link.save(&state.made()).map(drop).expect("kept");
    }

    /// Another command keeps a change right after the board did. The board shows it, although
    /// nothing changes here any more.
    #[test]
    fn what_another_command_keeps_meanwhile_shows() {
        let laptop = Laptop::new();
        drop(laptop.link());
        laptop.way.go_away();
        let link = laptop.link();
        assert_eq!(titles(&link.latest().expect("kept").state), ["the first"]);
        let keeper = laptop.keeper();
        let beside = Box::new(move || add_beside(&keeper, "from beside"));
        *link.shared.then.lock().unwrap() = Some((Point::Kept, beside));
        add(&link, "from the board");
        let shown = titles(&link.latest().expect("kept").state);
        assert_eq!(shown, ["the first", "from the board", "from beside"]);
        assert_eq!(
            link.standing().expect("offline"),
            "Home box offline · 2 changes to send"
        );
    }

    /// A command that found no link keeps its change right after the open link sent the others. It
    /// goes to Home all the same, although nothing changes here any more.
    #[test]
    fn what_is_kept_right_after_the_rest_was_sent_is_sent_too() {
        let laptop = Laptop::new();
        let link = laptop.link();
        // It has sent what there was by then, which is nothing.
        eventually("it is settled", || link.present().is_some());
        let keeper = laptop.keeper();
        let beside = Box::new(move || {
            // The new board is kept by then. Nothing else would make the link look again.
            eventually("the board comes", || {
                let mirror = keeper.spool().expect("kept").mirror;
                mirror.is_some_and(|mirror| mirror.document.contains("the one before"))
            });
            add_beside(&keeper, "a late one");
        });
        *link.shared.then.lock().unwrap() = Some((Point::Sent, beside));
        add_beside(&laptop.keeper(), "the one before");
        eventually("it is sent", || laptop.at_home().len() == 3);
        assert_eq!(
            laptop.at_home(),
            ["the first", "the one before", "a late one"]
        );
        eventually("nothing waits", || laptop.keeper().waiting() == 0);
        drop(link);
    }

    /// A Home that is busy says no now and yes later. It is asked again over the same link.
    #[test]
    fn what_home_did_not_take_is_sent_again() {
        let laptop = Laptop::new();
        let link = laptop.link();
        laptop.way.refuse_changes(4);
        add_beside(&laptop.keeper(), "in the end");
        eventually("it is told", || {
            link.standing().is_some_and(|told| told.contains("busy"))
        });
        eventually("it is sent", || laptop.at_home().len() == 2);
        eventually("nothing is told", || link.standing().is_none());
        assert_eq!(laptop.way.dialled(), 1);
    }

    fn code_of(link: &HomeLink) -> Option<String> {
        match link.latest() {
            Err(Failure::Refused { code, .. }) => Some(code),
            _ => None,
        }
    }

    /// What holds the board closed does so until a link opens. Nobody has to look in between.
    #[test]
    fn nothing_that_is_in_the_way_later_ends_a_refusal_that_holds() {
        let refused = |code: &str| Failure::Refused {
            code: code.into(),
            message: format!("it says {code}"),
        };
        let laptop = Laptop::new();
        let link = laptop.link();
        for code in ["protocol-mismatch", "wrong-home", "not-let-in"] {
            laptop.way.go_away();
            eventually("the kept board shows", || {
                !link.opened_within(Duration::ZERO) && link.latest().is_ok()
            });
            link.shared.failed(refused(code));
            for later in [
                Failure::Away("no route to host".into()),
                Failure::Unanswered("it is slow".into()),
                refused("store-error"),
                refused("busy"),
                refused("redirected"),
                Failure::Away("no route to host".into()),
            ] {
                link.shared.failed(later.clone());
                assert_eq!(code_of(&link).as_deref(), Some(code), "{later:?}");
            }
            // One that holds as well is news.
            link.shared.failed(refused("home-changed"));
            assert_eq!(code_of(&link).as_deref(), Some("home-changed"));
            laptop.way.come_back();
            eventually("it is let in", || link.latest().is_ok());
            assert!(link.opened_within(WAIT));
        }

        // What a network in between says ends with it.
        laptop.way.go_away();
        eventually("the kept board shows", || {
            !link.opened_within(Duration::ZERO) && link.latest().is_ok()
        });
        link.shared.failed(refused("redirected"));
        assert_eq!(code_of(&link).as_deref(), Some("redirected"));
        link.shared.failed(Failure::Away("no route to host".into()));
        assert_eq!(titles(&link.latest().expect("kept").state), ["the first"]);
    }

    /// An open link says it too: as it is asked which board there is, and for the board itself.
    #[test]
    fn an_open_link_that_is_refused_is_let_go() {
        for method in ["watch", "board"] {
            for code in ["protocol-mismatch", "wrong-home"] {
                let laptop = Laptop::new();
                let link = laptop.link();
                assert!(link.latest().is_ok());
                laptop.way.refuse_all(method, code);
                // The board is only asked for when there is another one.
                laptop.retitle("another");
                eventually("it is refused", || code_of(&link).as_deref() == Some(code));
                eventually("the link goes", || !link.opened_within(Duration::ZERO));
                laptop.way.go_away();
                laptop.way.refuse_no_more();
                let asked = Instant::now();
                while asked.elapsed() < RETRY_FIRST * 2 {
                    assert_eq!(code_of(&link).as_deref(), Some(code), "{method}");
                    thread::sleep(Duration::from_millis(5));
                }
                laptop.way.come_back();
                eventually("it is let in", || link.latest().is_ok());
                assert_eq!(titles(&link.latest().expect("a board").state), ["another"]);
            }
        }
    }

    /// Nor does that wait for the next look: the board that Home told of is asked for at once.
    #[test]
    fn a_link_goes_as_soon_as_the_board_is_refused() {
        let laptop = Laptop::new();
        let never_looks = Pace {
            look_every: Duration::from_secs(600),
            ..PACE
        };
        let way = laptop.way.way(laptop.own.clone());
        let link = HomeLink::with(way, "box", never_looks, Some(laptop.keeper()));
        assert!(link.opened_within(WAIT));
        laptop.way.refuse_all("board", "wrong-home");
        laptop.retitle("another");
        eventually("the link goes", || !link.opened_within(Duration::ZERO));
        assert_eq!(code_of(&link).as_deref(), Some("wrong-home"));
    }

    /// Two may ask at once. The copy that is here does for the one, and says nothing against what the
    /// other was told: only a new link does.
    #[test]
    fn the_copy_that_is_here_ends_no_refusal() {
        let laptop = Laptop::new();
        let link = laptop.link();
        let copy = link.latest().expect("a board");
        link.shared.failed(Failure::Refused {
            code: "wrong-home".into(),
            message: "another Home".into(),
        });
        let again = link.shared.fetch(Some(copy.version.clone()), FETCH);
        assert_eq!(
            again.map(|board| board.version.clone()).ok(),
            Some(copy.version.clone())
        );
        assert_eq!(code_of(&link).as_deref(), Some("wrong-home"));
        eventually("it is let in again", || link.latest().is_ok());
        assert_eq!(laptop.way.dialled(), 2);
    }

    /// A store that cannot be read right now is told, and costs no link.
    #[test]
    fn a_home_that_is_busy_as_it_is_looked_at_keeps_its_link() {
        let laptop = Laptop::new();
        let link = laptop.link();
        laptop.way.refuse_all("watch", "store-error");
        eventually("it is told", || {
            code_of(&link).as_deref() == Some("store-error")
        });
        laptop.way.refuse_no_more();
        eventually("it is over", || link.latest().is_ok());
        assert_eq!(laptop.way.dialled(), 1);
    }

    impl Laptop {
        fn retitle(&self, title: &str) {
            let edit = TaskEdit {
                title: Some(title.into()),
                ..TaskEdit::default()
            };
            let changed = TaskStore::new(&self.home).locked_transition(|state| {
                let id = state.tasks()[0].id;
                let edited = state.edit_task(id, &edit);
                edited.map_err(|error| error.to_string())
            });
            changed.map(drop).expect("save");
        }

        /// Both sides gave the first task another title while there was no link.
        fn both_retitled() -> Self {
            let laptop = Self::new();
            drop(laptop.link());
            let kept = laptop.keeper().queue(|board| {
                let mut state = board.state.clone();
                let id = state.tasks()[0].id;
                let edit = TaskEdit {
                    title: Some("mine".into()),
                    ..TaskEdit::default()
                };
                state.edit_task(id, &edit).expect("edit");
                let made = translate(&board.state, &state.made(), OWNER, board.machine());
                let made = made.map_err(not_said)?;
                Ok::<_, Failure>(((), Some((made, Default::default()))))
            });
            kept.map(drop).expect("kept");
            laptop.retitle("theirs");
            laptop
        }
    }

    /// Home does not take the first change, and never will as it is. It is asked again now and then,
    /// and not each time the link looks around: what it said is written once, so nothing here looks
    /// like news.
    #[test]
    fn a_change_that_stays_refused_is_not_sent_at_every_look() {
        let laptop = Laptop::both_retitled();
        let keeper = laptop.keeper();
        let link = laptop.link();
        eventually("it is told", || link.to_settle().is_some());
        let standing = link.standing().expect("told");
        assert!(
            standing.contains("T1 was changed on both sides: title"),
            "{standing}"
        );
        // The first look after it was noted sends it once more, as the files are other ones.
        let sent = || laptop.way.changed_at().len();
        let first = sent();
        eventually("it settles", || sent() > first);
        let (from, stamp) = (sent(), keeper.stamp());
        eventually("it is asked again", || sent() >= from + 4);
        // As the requests themselves tell it: this thread may have slept meanwhile.
        for pair in laptop.way.changed_at()[from..].windows(2) {
            let between = pair[1] - pair[0];
            assert!(between >= HURRY.send_again, "{between:?}");
        }
        assert_eq!(keeper.stamp(), stamp, "nothing is written");
    }

    /// An open board asks Home again by itself. A person who read of the conflict before that, in
    /// another terminal, is told of what is newer before anything is written over it.
    #[test]
    fn an_open_board_moves_no_conflict_under_whoever_settles_it() {
        let laptop = Laptop::both_retitled();
        let keeper = laptop.keeper();
        let link = laptop.link();
        eventually("it is told", || link.to_settle().is_some());
        let (read, _) = link.to_settle().expect("told");
        let home_has = |shown: &Waiting| shown.about[0].said[0].home_told.clone();
        assert_eq!(home_has(&read).as_deref(), Some("theirs"));
        laptop.retitle("newer");
        let sent = || laptop.way.changed_at().len();
        let before = sent();
        eventually("Home is asked again", || sent() >= before + 2);

        // `tsk sync resolve 1 --keep-mine`, which was shown nothing since.
        let settled = keeper.resolve(read.seq, Choice::KeepMine, None);
        assert_eq!(settled, Ok(None));
        eventually("what is newer is told", || {
            let now = link.to_settle();
            now.is_some_and(|(now, _)| home_has(&now).as_deref() == Some("newer"))
        });
        assert_eq!(laptop.at_home(), ["newer"]);
        let settled = keeper.resolve(read.seq, Choice::KeepMine, None);
        assert_eq!(settled, Ok(None));
        eventually("it is there", || laptop.at_home() == ["mine"]);
    }

    /// The entry of the last change that was made on `state`.
    fn last(state: &DomainState) -> UndoEntry {
        state.last_undo().cloned().expect("an entry")
    }

    #[test]
    fn a_saved_change_is_told_from_what_others_did() {
        let mut state = DomainState::new();
        let [mine, theirs] = ["mine", "theirs"].map(|title| create(&mut state, title));
        let ready = state.change_status(&[mine], HumanStatus::Ready, false);
        ready.expect("status");
        let ready = last(&state);
        let entry = |name: &str, what: &[&str], tasks: &[Uuid]| UndoView {
            entry: name.into(),
            tasks: tasks.to_vec(),
            what: what.iter().map(|word| word.to_string()).collect(),
        };
        let status = |name: &str, tasks: &[Uuid]| entry(name, &["status"], tasks);
        let before = BTreeSet::from(["old".to_string()]);
        let (old, own) = (status("old", &[mine]), status("own", &[mine]));
        // The start of another task may have come with it.
        let more = status("own", &[theirs, mine]);
        let elsewhere = status("elsewhere", &[theirs]);
        let twin = status("twin", &[mine]);
        let is_own = Undoable::Entry("own".into());
        let unknown = Undoable::Unknown;
        for (now, at_home, is) in [
            (vec![&old, &own], AtHome::Whole, &is_own),
            (vec![&old, &more], AtHome::Whole, &is_own),
            (vec![&old, &elsewhere, &own], AtHome::Whole, &is_own),
            (vec![&old, &own, &elsewhere], AtHome::Whole, &is_own),
            (vec![&old, &twin, &own], AtHome::Whole, &unknown),
            (vec![&old, &twin], AtHome::Unsure, &unknown),
            (vec![&old, &elsewhere], AtHome::Whole, &unknown),
            (vec![&old], AtHome::Whole, &unknown),
        ] {
            let now: Vec<UndoView> = now.into_iter().cloned().collect();
            let told = own_entry(&before, &now, &ready, &state, at_home);
            assert_eq!(told, *is, "{now:?}");
        }

        // A title, and a name on the assignee picker, are of no task.
        let titled = |title: &str| {
            let mut state = state.clone();
            let path = state.add_neutral_project("App").expect("a project");
            state.set_project_title(&path, title).expect("a title");
            state
        };
        let mut hidden = state.clone();
        assert!(hidden.hide_assignee("sam"));
        let (title, again) = (titled("one"), titled("two"));
        let mut taken_back = title.clone();
        taken_back.undo().expect("undone");
        for (word, at_home, own_change, other) in [
            ("project-title", &title, last(&title), &taken_back),
            ("hide-assignee", &hidden, last(&hidden), &state),
        ] {
            let own = entry("own", &[word], &[]);
            let another = entry("another", &[word], &[]);
            let named = entry("named", &["show-assignee"], &[]);
            let mixed = entry("mixed", &[word, "status"], &[theirs]);
            for (now, board, is) in [
                (vec![&own], at_home, &is_own),
                (vec![&elsewhere, &own, &named, &mixed], at_home, &is_own),
                (vec![&elsewhere], at_home, &unknown),
                (vec![&named], at_home, &unknown),
                (vec![&mixed], at_home, &unknown),
                (vec![&own, &another], at_home, &unknown),
                // It is not so any more, so this one is another terminal's.
                (vec![&own], other, &unknown),
            ] {
                let now: Vec<UndoView> = now.into_iter().cloned().collect();
                let told = own_entry(&before, &now, &own_change, board, AtHome::Whole);
                assert_eq!(told, *is, "{word}: {now:?}");
            }
        }
        let now = [entry("own", &["project-title"], &[])];
        let told = own_entry(&before, &now, &last(&title), &again, AtHome::Whole);
        assert_eq!(told, unknown, "another title is there");
    }

    /// Have another terminal do `change` at Home.
    fn elsewhere(laptop: &Laptop, change: impl FnOnce(&mut DomainState)) {
        let done = TaskStore::new(&laptop.home).locked_transition(|state| {
            change(state);
            Ok::<_, String>(())
        });
        done.expect("save");
    }

    /// The change came through and only its answer was lost. Whatever is new by the time that it is sent
    /// again is somebody else's.
    #[test]
    fn a_change_that_was_sent_twice_has_no_entry_that_anybody_knows() {
        for is_title in [false, true] {
            let laptop = Laptop::new();
            let mut path = String::new();
            elsewhere(&laptop, |state| {
                path = state.add_neutral_project("App").expect("a project");
            });
            let link = laptop.link();
            let id = link.latest().expect("a board").state.tasks()[0].id;
            eventually("it is here", || {
                let board = link.latest().expect("a board");
                board.state.project_titles().contains_key(&path)
            });
            let change = |state: &mut DomainState| match is_title {
                true => drop(state.set_project_title(&path, "mine").expect("a title")),
                false => {
                    let ready = state.change_status(&[id], HumanStatus::Ready, false);
                    ready.map(drop).expect("status");
                }
            };
            let mut state = link.latest().expect("a board").state.clone();
            change(&mut state);
            let (made, own) = (state.made(), last(&state));
            laptop.way.cut(Cut::BeforeTheAnswer);
            let lost = link.save_to_undo(&made, Some(&own));
            assert!(matches!(lost, Err(Failure::Unanswered(_))), "{lost:?}");
            eventually("it is seen here", || {
                link.opened_within(WAIT) && link.latest().is_ok_and(|board| !board.undo.is_empty())
            });
            // Another terminal takes it back, and does the very same itself.
            elsewhere(&laptop, |state| {
                state.undo().expect("undone");
                change(state);
            });
            let saved = link.save_to_undo(&made, Some(&own));
            let (board, _, undoable) = saved.expect("it is there");
            assert_eq!(board.undo.len(), 1, "theirs: {:?}", board.undo);
            assert_eq!(undoable, Undoable::Unknown, "title: {is_title}");
        }
    }

    /// Right after Home saved it, another terminal takes it back and does the very same itself. The board that
    /// comes has only that one's entry.
    #[test]
    fn a_change_that_was_overtaken_before_its_board_came_has_no_known_entry() {
        for is_title in [false, true] {
            let laptop = Laptop::new();
            let mut path = String::new();
            elsewhere(&laptop, |state| {
                path = state.add_neutral_project("App").expect("a project");
            });
            let link = laptop.link();
            eventually("it is here", || {
                let board = link.latest().expect("a board");
                board.state.project_titles().contains_key(&path)
            });
            let mut state = link.latest().expect("a board").state.clone();
            let id = state.tasks()[0].id;
            let change = move |state: &mut DomainState| match is_title {
                true => drop(state.set_project_title(&path, "mine").expect("a title")),
                false => {
                    let ready = state.change_status(&[id], HumanStatus::Ready, false);
                    ready.map(drop).expect("status");
                }
            };
            change(&mut state);
            // No board comes before the other terminal is done.
            laptop.way.hold_boards();
            let (way, home) = (laptop.way.clone(), laptop.home.clone());
            let beside = Box::new(move || {
                let done = TaskStore::new(&home).locked_transition(|state| {
                    state.undo().expect("undone");
                    change(state);
                    Ok::<_, String>(())
                });
                done.expect("save");
                way.let_boards_go();
            });
            *link.shared.then.lock().unwrap() = Some((Point::Saved, beside));
            let saved = link.save_to_undo(&state.made(), Some(&last(&state)));
            let (board, _, undoable) = saved.expect("saved");
            assert_eq!(board.undo.len(), 1, "theirs: {:?}", board.undo);
            assert_eq!(undoable, Undoable::Unknown, "title: {is_title}");
        }
    }

    /// The first try never got there. The next one does, and tells no more than any that is sent twice.
    #[test]
    fn a_change_that_got_there_the_second_time_has_no_known_entry() {
        let laptop = Laptop::new();
        let link = laptop.link();
        let mut state = link.latest().expect("a board").state.clone();
        let id = state.tasks()[0].id;
        let ready = state.change_status(&[id], HumanStatus::Ready, false);
        ready.expect("status");
        let (made, own) = (state.made(), last(&state));
        laptop.way.cut(Cut::BeforeTheSave);
        let lost = link.save_to_undo(&made, Some(&own));
        assert!(matches!(lost, Err(Failure::Unanswered(_))), "{lost:?}");
        eventually("it is back", || link.opened_within(WAIT));
        let (board, _, undoable) = link.save_to_undo(&made, Some(&own)).expect("saved");
        assert_eq!(board.undo.len(), 1);
        assert_eq!(undoable, Undoable::Unknown);
    }

    /// Another terminal changes a task right as a title is saved here. That is not taken for the title.
    #[test]
    fn a_title_has_its_own_entry_beside_what_another_terminal_did() {
        let laptop = Laptop::new();
        let mut path = String::new();
        elsewhere(&laptop, |state| {
            path = state.add_neutral_project("App").expect("a project");
        });
        let link = laptop.link();
        eventually("it is here", || {
            let board = link.latest().expect("a board");
            board.state.project_titles().contains_key(&path)
        });
        let mut state = link.latest().expect("a board").state.clone();
        let id = state.tasks()[0].id;
        state.set_project_title(&path, "mine").expect("a title");
        elsewhere(&laptop, |state| {
            let ready = state.change_status(&[id], HumanStatus::Ready, false);
            ready.map(drop).expect("status");
        });
        let saved = link.save_to_undo(&state.made(), Some(&last(&state)));
        let (board, _, undoable) = saved.expect("saved");
        assert_eq!(board.undo.len(), 2, "{:?}", board.undo);
        let title = board.undo.iter().find(|undo| undo.tasks.is_empty());
        let title = title.expect("an entry of no task").entry.clone();
        assert_eq!(undoable, Undoable::Entry(title));
    }
}
