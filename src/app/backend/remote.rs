//! The board of Home, over the link [`HomeLink`] keeps. While Home is out of reach it is the board
//! that is kept here, and what is changed on that is sent later. A Home that says no leaves it to be
//! read only. No store is ever made on this machine.

use std::cell::RefCell;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{BoardBackend, BoardStamp, LocalBoardBackend, OwnerName};
use crate::app::bootstrap::launch_snapshot;
use crate::cli::home::link::{ends_an_undo, is_overtaken, Dial, Dialed, HomeLink, News, Undoable};
use crate::cli::home::place::{Known, Launch};
use crate::cli::home::route::{Guard, Routed};
use crate::cli::home::sync::{About, Choice, Standing, Waiting};
use crate::cli::home::{name_of, Failure, HomeBoard};
use crate::context::InvocationSnapshot;
use crate::domain::{DomainState, EnvId, Present, ProvenanceOrigin, TaskScope, UndoEntry};
use crate::homes::{ClientRoot, HomeName, HomeSlot, ResolvedHome};
use crate::scope::remote_project_key;
use crate::spool::Link;
use crate::store::StoreError;
use crate::text::terminal_text;
use crate::ui::board::{BoardModel, HomeStatus, SyncPart, SyncTask, SyncTrouble};
use crate::worker_hub::WorkerWaker;
use uuid::Uuid;

/// How long an opening board waits for Home.
pub(in crate::app) const OPEN_PATIENCE: Duration = Duration::from_secs(20);
/// How long it says nothing meanwhile.
pub(in crate::app) const QUIET: Duration = Duration::from_secs(1);

/// The board of Home, shown on a device.
pub struct RemoteBoardBackend {
    link: HomeLink,
    machine_dir: PathBuf,
    home_dir: PathBuf,
    /// What Home calls this device.
    here: EnvId,
    /// Where the board was opened, when that is a directory of this device that Home may hear of.
    place: Option<Launch>,
    /// Who else may have got that directory since. `None` where there is no other Home.
    guard: Option<Guard>,
    /// What the owner goes by there, by the last board that came.
    owner: RefCell<OwnerName>,
    /// What it is called here, where somebody named it.
    named: Option<String>,
    /// Which of the Homes here it is. Nil for the only one, without a name.
    slot: Uuid,
    /// What was done here that `ctrl+u` takes back, and what it did take back, until somebody asks.
    history: RefCell<Vec<Past>>,
    /// The entry at Home of the delete that was the last thing done here, which is what a notice of it takes
    /// back. `None` once anything else was done, and where nobody can say which entry it is.
    delete_entry: RefCell<Option<String>>,
    /// The pane it was opened from may be about another Home, as long as this one has no place there.
    of_several: bool,
}

/// Said for the undo of a delete that is not the last thing that was done any more.
pub(in crate::app) const NOT_THAT_DELETE: &str = "that delete is not undone from here any more";

/// Something that was done here, or was taken back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) enum Past {
    Done {
        /// The entry it is there. `None` where nobody can say which: it is never taken back from the
        /// list of all Homes, and nothing else is in its place.
        entry: Option<String>,
        is_delete: bool,
    },
    Undone(String),
    /// Something else was done that has no entry there that anybody here takes back: it waits for its Home,
    /// it is of a device that is no owner, or a conflict was settled.
    Changed,
}

/// A Home whose files here cannot be read, and why. Nobody is called.
struct Unreadable(Failure);

impl Dial for Unreadable {
    fn dial(&self, _: News) -> Result<Dialed, Failure> {
        Err(self.0.clone())
    }
}

impl RemoteBoardBackend {
    /// Begin to open the board of `home`, which is called `name` here. This waits for nobody, and the
    /// board has no place until [`Self::is_in`] says one.
    pub(in crate::app) fn begin(home: &ResolvedHome, name: &str) -> Self {
        let ResolvedHome {
            machine_dir,
            home_dir,
            credentials,
            ..
        } = home;
        let guard = Guard::new(ClientRoot::new(machine_dir), credentials.home_id.clone());
        let link = HomeLink::keeping(credentials.clone(), name, home_dir, credentials);
        Self::new(link, home_dir, credentials.machine(), None)
            .with_settings_in(machine_dir.clone())
            .guarded_by(guard)
            .called(home.name.as_ref())
    }

    /// The same, of a Home that is called `name` here, if somebody named it.
    pub(in crate::app) fn called(self, name: Option<&HomeName>) -> Self {
        Self {
            named: name.map(ToString::to_string),
            ..self
        }
    }

    /// The place of a Home in `root` that has no board here, as its files cannot be read.
    pub(in crate::app) fn unreadable(root: &ClientRoot, home: &HomeSlot, why: Failure) -> Self {
        let link = HomeLink::through(Unreadable(why), home.name.as_str());
        // Nothing asks what this device is called on a board that never comes.
        let here = home.home_id.clone();
        Self::new(link, root.slot_dir(home.slot), here, None)
            .with_settings_in(root.dir().to_path_buf())
    }

    /// Give the board the place that `routed` lets it hear of, now that `board` says what it has.
    pub(in crate::app) fn settle_in(&mut self, routed: &mut Routed, board: &DomainState) {
        routed.hear(board, &self.here);
        self.is_in(routed.launch.clone());
    }

    /// It was opened in `place`, if Home may hear of that.
    pub(in crate::app) fn is_in(&mut self, place: Option<Launch>) {
        self.place = place;
    }

    /// The board as `copy` has it, and what the owner goes by from now on.
    fn read(&self, copy: &HomeBoard) -> DomainState {
        let mut owner = self.owner.borrow_mut();
        if owner.0 != copy.owner {
            owner.0.clone_from(&copy.owner);
        }
        copy.state.clone()
    }

    /// Wait up to `patience` for the first try to open the link.
    pub(in crate::app) fn opened_within(&self, patience: Duration) {
        self.link.opened_within(patience);
    }

    /// It took long enough: show what is kept here until Home has answered.
    pub(in crate::app) fn wait_no_longer(&self) {
        self.link.wait_no_longer();
    }

    /// Whether somebody still waits for the first answer.
    pub(in crate::app) fn is_opening(&self) -> bool {
        !self.link.tried()
    }

    /// What was said against showing this board, if anything was. Being out of reach is nothing of the
    /// kind.
    pub(in crate::app) fn refusal(&self) -> Option<Failure> {
        self.link.latest().err().filter(Failure::closes_the_board)
    }

    /// Whether there is a link, and the board came over it.
    pub(in crate::app) fn is_linked(&self) -> bool {
        self.link.opened_within(Duration::ZERO)
    }

    /// How this board is doing, for whoever may switch to it. `is_open`: it shows.
    pub(in crate::app) fn status(&self, is_open: bool) -> HomeStatus {
        if !is_open {
            return match self.is_opening() {
                true => HomeStatus::Opening,
                false => HomeStatus::Closed,
            };
        }
        match self.is_linked() {
            true => HomeStatus::Online,
            false => HomeStatus::Offline,
        }
    }

    /// How many changes wait here to be sent.
    pub(in crate::app) fn waiting(&self) -> usize {
        self.link.waiting()
    }

    /// Moves with what waits here, also while there is a link or a Home that said no.
    pub(in crate::app) fn kept_stamp(&self) -> u64 {
        self.link.kept_stamp()
    }

    /// Why nothing shows in the place of this board, for its one row there.
    pub(in crate::app) fn why_closed_here(&self) -> String {
        let said = self.link.latest().err();
        let said = said.filter(|failure| !failure.may_pass());
        let why = match said {
            // It is there, and said so.
            Some(said) => terminal_text(said.message()),
            None => unreachable(self.link.name(), self.link.failed().as_ref()),
        };
        match self.link.waiting() {
            0 => why,
            // First, as a long reason leaves no room behind it.
            waiting => format!("{} · {why}", still_here(waiting)),
        }
    }

    /// Why there is no board to show.
    pub(in crate::app) fn why_closed(&self) -> String {
        // What Home said last counts, also when nobody answers now.
        let said = self.link.latest().err();
        let said = said.filter(|failure| !failure.may_pass());
        let failed = said.or_else(|| self.link.failed());
        let why = unreachable(self.link.name(), failed.as_ref());
        match self.link.waiting() {
            0 => why,
            waiting => format!("{why} · {}", still_here(waiting)),
        }
    }

    /// The board at the other end of `link`, shown on the device `here`, whose state directory is
    /// `state_dir`. It was opened in `place`, if Home may hear of that.
    pub fn new(
        link: HomeLink,
        state_dir: impl Into<PathBuf>,
        here: EnvId,
        place: Option<Launch>,
    ) -> Self {
        let state_dir = state_dir.into();
        let slot = state_dir.file_name().and_then(|name| name.to_str());
        let slot = slot.and_then(|name| Uuid::parse_str(name).ok());
        let slot = slot.unwrap_or_default();
        Self {
            link,
            machine_dir: state_dir.clone(),
            home_dir: state_dir,
            here,
            place,
            guard: None,
            owner: RefCell::default(),
            named: None,
            slot,
            history: RefCell::default(),
            delete_entry: RefCell::default(),
            of_several: false,
        }
    }

    /// The same, for a board that opens without anybody having said that the pane is about it: what is
    /// selected there may be of another Home.
    pub(in crate::app) fn beside_others(self) -> Self {
        Self {
            of_several: true,
            ..self
        }
    }

    /// The same, on a machine that may have other Homes.
    pub(in crate::app) fn guarded_by(self, guard: Guard) -> Self {
        Self {
            guard: Some(guard),
            ..self
        }
    }

    /// The same, with the settings of this machine in another directory than what belongs to that
    /// Home.
    pub(in crate::app) fn with_settings_in(self, machine_dir: PathBuf) -> Self {
        Self {
            machine_dir,
            ..self
        }
    }

    /// What was done here and taken back since this was asked last.
    pub(in crate::app) fn take_history(&self) -> Vec<Past> {
        self.history.take()
    }

    /// Take back the `entry` of the history at Home, if it is still the last one there. `state` holds the
    /// board as it is then.
    pub(in crate::app) fn undo_only(
        &self,
        state: &mut DomainState,
        entry: &str,
    ) -> Result<String, Failure> {
        let (copy, note) = self.link.undo_only(entry)?;
        *state = self.read(&copy);
        self.note(Past::Undone(entry.into()));
        Ok(note)
    }

    /// Note what was done. A delete is what its notice takes back only until then.
    fn note(&self, past: Past) {
        *self.delete_entry.borrow_mut() = match &past {
            Past::Done { entry, is_delete } if *is_delete => entry.clone(),
            Past::Done { .. } | Past::Undone(_) | Past::Changed => None,
        };
        self.history.borrow_mut().push(past);
    }

    /// `first`, which this Home did not take, for the card.
    fn trouble_of(&self, first: &Waiting, behind: usize) -> Option<SyncTrouble> {
        let link = self.link.kept_for()?;
        Some(trouble_of(first, self.slot, link, self.link.name(), behind))
    }

    fn read_only(&self, failure: Failure) -> StoreError {
        StoreError::Away(match failure {
            Failure::Refused { message, .. } => match self.link.waiting() {
                0 => format!("read-only · {message}"),
                // First, as a long reason leaves no room behind it.
                waiting => format!("read-only · {} · {message}", still_here(waiting)),
            },
            Failure::Away(_) => format!("read-only · Home {} offline", self.link.name()),
            Failure::Unanswered(_) => format!("read-only · Home {} is slow", self.link.name()),
        })
    }

    /// What to say of a `failure` to change something at Home.
    pub(in crate::app) fn why_not(&self, failure: Failure) -> String {
        self.not_taken(failure).to_string()
    }

    fn not_taken(&self, failure: Failure) -> StoreError {
        match failure {
            Failure::Refused { message, .. } => StoreError::NotTaken(message),
            away @ Failure::Away(_) => self.read_only(away),
            // It may be saved. Sending it again does no harm.
            Failure::Unanswered(_) => StoreError::NotTaken(format!(
                "no answer from {}; retry is safe",
                self.link.name()
            )),
        }
    }
}

impl BoardBackend for RemoteBoardBackend {
    fn local_store(&self) -> Option<&LocalBoardBackend> {
        None
    }

    fn machine_dir(&self) -> &Path {
        &self.machine_dir
    }

    fn home_dir(&self) -> &Path {
        &self.home_dir
    }

    fn env_id(&self) -> Option<EnvId> {
        Some(self.here.clone())
    }

    fn owner_name(&self) -> Option<OwnerName> {
        Some(self.owner.borrow().clone())
    }

    fn home_name(&self) -> Option<&str> {
        self.named.as_deref()
    }

    fn stamp(&self) -> BoardStamp {
        let (moves, kept) = self.link.moves();
        BoardStamp::Link(moves, kept)
    }

    fn latest(&self) -> Result<DomainState, StoreError> {
        let copy = self.link.latest();
        copy.map(|copy| self.read(&copy))
            .map_err(|failure| self.read_only(failure))
    }

    fn fresh(&self) -> Result<DomainState, StoreError> {
        let copy = self.link.fresh();
        copy.map(|copy| self.read(&copy))
            .map_err(|failure| self.read_only(failure))
    }

    fn merge_save(&self, state: &mut DomainState) -> Result<Option<String>, StoreError> {
        let entry = state.last_undo().cloned();
        let mut made = state.made();
        let settled = match &self.place {
            Some(launch) => self.link.settle(&launch.place, &mut made, |own| {
                let guard = self.guard.as_ref();
                guard.map_or(Ok(()), |guard| guard.check(&launch.place, own))
            }),
            None => Ok(()),
        };
        let saved = settled.and_then(|()| self.link.save_to_undo(&made, entry.as_ref()));
        let (copy, note, undoable) = saved.map_err(|failure| self.not_taken(failure))?;
        *state = self.read(&copy);
        let named = match undoable {
            Undoable::Nothing => {
                self.note(Past::Changed);
                return Ok(note);
            }
            Undoable::Entry(name) => Some(name),
            Undoable::Unknown => None,
        };
        let is_delete = |leaf: &&UndoEntry| matches!(leaf, UndoEntry::SoftDelete { .. });
        let leaves = entry.as_ref().map(UndoEntry::leaf_entries);
        self.note(Past::Done {
            entry: named,
            is_delete: leaves.unwrap_or_default().iter().any(is_delete),
        });
        Ok(note)
    }

    fn undo(&self, state: &mut DomainState) -> Result<String, StoreError> {
        let undone = self.link.undo();
        let (copy, note, entry) = undone.map_err(|failure| self.not_taken(failure))?;
        *state = self.read(&copy);
        self.note(entry.map_or(Past::Changed, Past::Undone));
        Ok(note)
    }

    fn undo_delete(&self, state: &mut DomainState) -> Result<String, StoreError> {
        let Some(entry) = self.delete_entry.borrow().clone() else {
            return Err(StoreError::NotTaken(NOT_THAT_DELETE.into()));
        };
        self.undo_only(state, &entry).map_err(|why| {
            if ends_an_undo(&why) {
                *self.delete_entry.borrow_mut() = None;
            }
            match is_overtaken(&why) {
                true => StoreError::NotTaken(
                    "something else was done since; press ctrl+u to undo it".into(),
                ),
                false => self.not_taken(why),
            }
        })
    }

    fn has_delete_to_undo(&self) -> bool {
        self.delete_entry.borrow().is_some()
    }

    fn present(&self) -> Option<Present> {
        self.link.present()
    }

    fn settle_sync(&self, trouble: SyncTrouble, keep_mine: bool) {
        // By now it may be another one than the card showed. The link compares it once more.
        let Some((shown, _)) = self.link.to_settle() else {
            return;
        };
        let now = self.trouble_of(&shown, trouble.behind);
        if now.as_ref() != Some(&trouble) {
            self.link
                .say("it changed meanwhile; look at the conflict again");
            return;
        }
        let choice = match keep_mine {
            true => Choice::KeepMine,
            false => Choice::KeepHome,
        };
        self.link.settle_change(shown, choice);
        self.note(Past::Changed);
    }

    fn snapshot(&self, state: &DomainState) -> InvocationSnapshot {
        let mut snapshot = launch_snapshot();
        let launch = self.place.as_ref();
        let project = launch.and_then(|launch| launch.project(state, &self.here));
        snapshot.default_scope = match &project {
            Some(path) => TaskScope::Project { path: path.clone() },
            None => TaskScope::Global,
        };
        snapshot.this_repo = project.map(PathBuf::from);
        if self.of_several && self.place.is_none() {
            snapshot.title_prefill = None;
            snapshot.provenance = ProvenanceOrigin::Capture;
        }
        snapshot
    }

    fn wake_through(&self, waker: WorkerWaker) {
        self.link.wake_through(waker);
    }

    fn adopt_settings(&self, model: &mut BoardModel) {
        model.set_home(self.link.name());
        model.set_home_standing(self.link.standing());
        let trouble = self.link.to_settle();
        let trouble = trouble.and_then(|(first, behind)| self.trouble_of(&first, behind));
        model.set_sync_trouble(trouble);
        if let Some(settled) = self.link.take_settled() {
            model.set_message(terminal_text(&settled));
        }
        let Ok(copy) = self.link.latest() else {
            return;
        };
        model.set_agent_names(&copy.agents);
        // Home may have made a project of the directory here since the board was opened.
        let place = self.place.as_ref().map(|launch| &launch.place);
        let before = place.and_then(|place| remote_project_key(&self.here, &place.path));
        let now = place.map(|place| place.known(&copy.state, &self.here));
        if let (Some(before), Some(Known::Here(now) | Known::Clone(now))) = (before, now) {
            model.project_became(&before, &now);
        }
    }
}

/// What waits on this machine when its Home lets it in no more.
fn still_here(waiting: usize) -> String {
    let changes = match waiting {
        1 => "1 change waits".to_string(),
        waiting => format!("{waiting} changes wait"),
    };
    format!("{changes}: tsk sync status")
}

/// `first`, which Home did not take, for the card. `behind` it more changes wait.
fn trouble_of(first: &Waiting, slot: Uuid, link: Link, home: &str, behind: usize) -> SyncTrouble {
    let (is_conflict, why) = match &first.standing {
        Standing::Conflict(why) => (true, why.clone()),
        Standing::Refused(_, why) => (false, why.clone()),
        Standing::Waiting => (false, String::new()),
    };
    let task = |about: &About| {
        let parts = about.said.iter().map(|said| SyncPart {
            field: said.field().to_string(),
            mine: said.mine_told.clone(),
            home: said.home_told.clone(),
        });
        let artifacts = about.artifacts.iter().map(|artifact| SyncPart {
            field: "artifacts".into(),
            mine: artifact.clone(),
            home: None,
        });
        SyncTask {
            name: about.name.clone(),
            title: about.title.clone(),
            parts: parts.chain(artifacts).collect(),
        }
    };
    SyncTrouble {
        slot,
        link,
        seq: first.seq,
        home: home.to_string(),
        is_conflict,
        why,
        tasks: first.about.iter().map(task).collect(),
        // The card gives back what it showed, so trying again is never about anything else.
        can_keep_mine: first.can_keep_mine || !is_conflict,
        gone: first.about.iter().any(|about| about.gone),
        behind,
    }
}

/// The board of Home, opened.
pub(in crate::app) struct BoardElsewhere {
    pub(in crate::app) backend: RemoteBoardBackend,
    pub(in crate::app) domain: DomainState,
}

/// Open the board of the Home that `routed` leads to, or the one that is kept here when it is out of
/// reach. Refuses when there is none. `routed` then knows what that board says of where it is opened.
pub(in crate::app) fn open_elsewhere(
    routed: &mut Routed,
) -> Result<BoardElsewhere, Box<dyn Error>> {
    let name = name_of(&routed.home.credentials);
    let backend = RemoteBoardBackend::begin(&routed.home, &name);
    let mut board = opened(backend, OPEN_PATIENCE)?;
    board.is_opened_in(routed);
    Ok(board)
}

impl BoardElsewhere {
    /// Give the board the place that `routed` lets it hear of, now that it says itself what it has.
    fn is_opened_in(&mut self, routed: &mut Routed) {
        self.backend.settle_in(routed, &self.domain);
    }
}

/// [`open_elsewhere`] over `link`, on the device `here` and from `place`. Past `patience` it opens
/// without it.
#[cfg(test)]
pub(in crate::app) fn open_over(
    link: HomeLink,
    here: EnvId,
    state_dir: PathBuf,
    place: Option<Launch>,
    patience: Duration,
) -> Result<BoardElsewhere, Box<dyn Error>> {
    opened(
        RemoteBoardBackend::new(link, state_dir, here, place),
        patience,
    )
}

/// The board of `backend`, once it is there. Past `patience` it is the one that is kept here.
fn opened(
    backend: RemoteBoardBackend,
    patience: Duration,
) -> Result<BoardElsewhere, Box<dyn Error>> {
    let link = &backend.link;
    let name = link.name();
    if !link.opened_within(QUIET.min(patience)) && !link.tried() {
        eprintln!("tsk: opening the board on {name}…");
        link.opened_within(patience);
        // It goes on being opened, and the board follows once it is.
        link.wait_no_longer();
    }
    match backend.latest() {
        Ok(domain) => Ok(BoardElsewhere { backend, domain }),
        Err(_) => Err(backend.why_closed().into()),
    }
}

/// Why no board opens. `ssh` and the other side have their words in it, and it goes to a terminal.
fn unreachable(name: &str, failed: Option<&Failure>) -> String {
    let why = failed.map_or("it does not answer", Failure::message);
    let why = terminal_text(why);
    format!("the board is on {name}, which cannot be reached: {why}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_ssh_says_does_nothing_to_the_terminal() {
        let said = Failure::Away("\u{1b}]0;owned\u{7}\u{1b}[2Jno route".into());
        let told = unreachable("box", Some(&said));
        assert!(told.contains("no route"), "{told}");
        assert!(!told.contains(['\u{1b}', '\u{7}']), "{told:?}");
        assert!(unreachable("box", None).ends_with("it does not answer"));
    }
}
