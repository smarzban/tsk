//! The board of Home, over the link [`HomeLink`] keeps. While Home is out of reach it is the board
//! that is kept here, and what is changed on that is sent later. A Home that says no leaves it to be
//! read only. No store is ever made on this machine.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{BoardBackend, BoardStamp, LocalBoardBackend};
use crate::app::bootstrap::launch_snapshot;
use crate::cli::home::link::HomeLink;
use crate::cli::home::place::{Known, Launch};
use crate::cli::home::route::{Guard, Routed};
use crate::cli::home::sync::{About, Choice, Standing, Waiting};
use crate::cli::home::{name_of, Failure};
use crate::context::InvocationSnapshot;
use crate::domain::{DomainState, EnvId, Present, TaskScope};
use crate::homes::{ClientRoot, ResolvedHome};
use crate::scope::remote_project_key;
use crate::store::StoreError;
use crate::text::terminal_text;
use crate::ui::board::{BoardModel, SyncPart, SyncTask, SyncTrouble};
use crate::worker_hub::WorkerWaker;

/// How long an opening board waits for Home.
const OPEN_PATIENCE: Duration = Duration::from_secs(20);
/// How long it says nothing meanwhile.
const QUIET: Duration = Duration::from_secs(1);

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
}

impl RemoteBoardBackend {
    /// The board at the other end of `link`, shown on the device `here`, whose state directory is
    /// `state_dir`. It was opened in `place`, if Home may hear of that.
    pub fn new(
        link: HomeLink,
        state_dir: impl Into<PathBuf>,
        here: EnvId,
        place: Option<Launch>,
    ) -> Self {
        let state_dir = state_dir.into();
        Self {
            link,
            machine_dir: state_dir.clone(),
            home_dir: state_dir,
            here,
            place,
            guard: None,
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

    fn stamp(&self) -> BoardStamp {
        let (moves, kept) = self.link.moves();
        BoardStamp::Link(moves, kept)
    }

    fn latest(&self) -> Result<DomainState, StoreError> {
        let copy = self.link.latest();
        copy.map(|copy| copy.state.clone())
            .map_err(|failure| self.read_only(failure))
    }

    fn fresh(&self) -> Result<DomainState, StoreError> {
        let copy = self.link.fresh();
        copy.map(|copy| copy.state.clone())
            .map_err(|failure| self.read_only(failure))
    }

    fn merge_save(&self, state: &mut DomainState) -> Result<Option<String>, StoreError> {
        let mut made = state.made();
        let settled = match &self.place {
            Some(launch) => self.link.settle(&launch.place, &mut made, |own| {
                let guard = self.guard.as_ref();
                guard.map_or(Ok(()), |guard| guard.check(&launch.place, own))
            }),
            None => Ok(()),
        };
        let saved = settled.and_then(|()| self.link.save(&made));
        let (copy, note) = saved.map_err(|failure| self.not_taken(failure))?;
        *state = copy.state.clone();
        Ok(note)
    }

    fn undo(&self, state: &mut DomainState) -> Result<String, StoreError> {
        let undone = self.link.undo();
        let (copy, note) = undone.map_err(|failure| self.not_taken(failure))?;
        *state = copy.state.clone();
        Ok(note)
    }

    fn present(&self) -> Option<Present> {
        self.link.present()
    }

    fn settle_sync(&self, trouble: SyncTrouble, keep_mine: bool) {
        // By now it may be another one than the card showed. The link compares it once more.
        let Some((shown, _)) = self.link.to_settle() else {
            return;
        };
        let now = trouble_of(&shown, self.link.name(), trouble.behind);
        if now != trouble {
            self.link
                .say("it changed meanwhile; look at the conflict again");
            return;
        }
        let choice = match keep_mine {
            true => Choice::KeepMine,
            false => Choice::KeepHome,
        };
        self.link.settle_change(shown, choice);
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
        snapshot
    }

    fn wake_through(&self, waker: WorkerWaker) {
        self.link.wake_through(waker);
    }

    fn adopt_settings(&self, model: &mut BoardModel) {
        model.set_home(self.link.name());
        model.set_home_standing(self.link.standing());
        let trouble = self.link.to_settle();
        let trouble = trouble.map(|(first, behind)| trouble_of(&first, self.link.name(), behind));
        model.set_sync_trouble(trouble);
        if let Some(settled) = self.link.take_settled() {
            model.set_message(terminal_text(&settled));
        }
        let Ok(copy) = self.link.latest() else {
            return;
        };
        model.set_agent_names(&copy.agents);
        crate::domain::set_owner_name(copy.owner.clone());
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
fn trouble_of(first: &Waiting, home: &str, behind: usize) -> SyncTrouble {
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
    let ResolvedHome {
        machine_dir,
        home_dir,
        credentials,
        ..
    } = routed.home.clone();
    let here = credentials.machine();
    let guard = Guard::new(ClientRoot::new(&machine_dir), credentials.home_id.clone());
    let name = name_of(&credentials);
    let link = HomeLink::keeping(credentials.clone(), &name, &home_dir, &credentials);
    let BoardElsewhere {
        mut backend,
        domain,
    } = open_over(link, here.clone(), home_dir, None, OPEN_PATIENCE)?;
    routed.hear(&domain, &here);
    backend.place = routed.launch.clone();
    Ok(BoardElsewhere {
        backend: backend.with_settings_in(machine_dir).guarded_by(guard),
        domain,
    })
}

/// [`open_elsewhere`] over `link`, on the device `here` and from `place`. Past `patience` it opens
/// without it.
pub(in crate::app) fn open_over(
    link: HomeLink,
    here: EnvId,
    state_dir: PathBuf,
    place: Option<Launch>,
    patience: Duration,
) -> Result<BoardElsewhere, Box<dyn Error>> {
    let name = link.name().to_string();
    if !link.opened_within(QUIET.min(patience)) && !link.tried() {
        eprintln!("tsk: opening the board on {name}…");
        link.opened_within(patience);
        // It goes on being opened, and the board follows once it is.
        link.wait_no_longer();
    }
    // What Home said last counts, also when nobody answers now.
    let said = link.latest().err().filter(|failure| !failure.may_pass());
    let failed = said.or_else(|| link.failed());
    let backend = RemoteBoardBackend::new(link, state_dir, here, place);
    match backend.latest() {
        Ok(domain) => Ok(BoardElsewhere { backend, domain }),
        Err(_) => {
            let why = unreachable(&name, failed.as_ref());
            Err(match backend.link.waiting() {
                0 => why.into(),
                waiting => format!("{why} · {}", still_here(waiting)).into(),
            })
        }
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
