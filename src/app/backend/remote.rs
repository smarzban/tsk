//! The board of another machine, over the link [`MasterLink`] keeps. While that is gone the board
//! shows what came last and takes no change: nothing is ever kept here to be saved later, and no
//! store is made on this machine.

use std::collections::BTreeSet;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use super::{BoardBackend, BoardStamp, LocalBoardBackend};
use crate::app::bootstrap::launch_snapshot;
use crate::cli::env::remote_board::client::{self, Copy, Failure, Master, MasterLink};
use crate::context::InvocationSnapshot;
use crate::domain::{DomainState, EnvId, TaskScope};
use crate::scope::remote_project_key;
use crate::store::StoreError;
use crate::ui::board::BoardModel;
use crate::worker_hub::WorkerWaker;

/// How long an opening board waits for the other machine before it shows what is kept here.
const OPEN_PATIENCE: Duration = Duration::from_secs(10);
/// How long it says nothing meanwhile.
const QUIET: Duration = Duration::from_secs(1);

/// The board of another machine.
pub struct RemoteBoardBackend {
    link: MasterLink,
    state_dir: PathBuf,
    here: EnvId,
}

impl RemoteBoardBackend {
    /// The board at the other end of `link`, shown on the machine `here`, whose state directory
    /// is `state_dir`.
    pub fn new(link: MasterLink, state_dir: impl Into<PathBuf>, here: EnvId) -> Self {
        Self {
            link,
            state_dir: state_dir.into(),
            here,
        }
    }

    fn read_only(&self, failure: Failure) -> StoreError {
        StoreError::Away(match failure {
            Failure::Refused(reason) => format!("read-only · {reason}"),
            Failure::Away | Failure::Unanswered => {
                format!("read-only · master {} offline", self.link.name())
            }
        })
    }
}

impl BoardBackend for RemoteBoardBackend {
    fn local_store(&self) -> Option<&LocalBoardBackend> {
        None
    }

    fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    fn env_id(&self) -> Option<EnvId> {
        Some(self.here.clone())
    }

    fn stamp(&self) -> BoardStamp {
        BoardStamp::Link(self.link.moves())
    }

    fn latest(&self) -> Result<DomainState, StoreError> {
        self.link
            .latest()
            .map(|copy| copy.state.clone())
            .map_err(|failure| self.read_only(failure))
    }

    fn fresh(&self) -> Result<DomainState, StoreError> {
        self.link
            .fresh()
            .map(|copy| copy.state.clone())
            .map_err(|failure| self.read_only(failure))
    }

    fn merge_save(&self, state: &mut DomainState) -> Result<Option<String>, StoreError> {
        match self.link.save(state.changes()) {
            Ok((copy, note)) => {
                *state = copy.state.clone();
                Ok(note)
            }
            Err(Failure::Refused(reason)) => Err(StoreError::NotTaken(reason)),
            Err(Failure::Away) => Err(self.read_only(Failure::Away)),
            // It may be saved. Sending it again does no harm.
            Err(Failure::Unanswered) => Err(StoreError::NotTaken(format!(
                "no answer from {}; retry is safe",
                self.link.name()
            ))),
        }
    }

    fn hub_status(&self) -> Option<BTreeSet<EnvId>> {
        // While its machine is away, so is any word of the others.
        self.link.latest().ok()?.hub.clone()
    }

    fn snapshot(&self, state: &DomainState) -> InvocationSnapshot {
        let mut snapshot = launch_snapshot();
        let git = matches!(snapshot.default_scope, TaskScope::Project { .. });
        let project = snapshot
            .this_repo
            .as_deref()
            .and_then(|root| project_on(&self.here, state, root, git));
        snapshot.default_scope = match &project {
            Some(path) if git => TaskScope::Project { path: path.clone() },
            _ => TaskScope::Global,
        };
        snapshot.this_repo = project.map(PathBuf::from);
        snapshot
    }

    fn wake_through(&self, waker: WorkerWaker) {
        self.link.wake_through(waker);
    }

    fn adopt_settings(&self, model: &mut BoardModel) {
        if let Ok(copy) = self.link.latest() {
            let Copy { agents, owner, .. } = &*copy;
            model.set_agent_names(agents);
            crate::domain::set_owner_name(owner.clone());
        }
    }
}

/// The project of `root`, a directory of this machine `here`, on the board: the one checked out
/// here, else the one that is only here. Never one of the board's own machine, whatever its path.
/// `None` when the board does not know this machine or, outside Git, the directory.
fn project_on(here: &EnvId, state: &DomainState, root: &Path, git: bool) -> Option<String> {
    let spelled = root.to_string_lossy().into_owned();
    let real = std::fs::canonicalize(root)
        .map(|real| real.to_string_lossy().into_owned())
        .unwrap_or_else(|_| spelled.clone());
    let known = [&spelled, &real]
        .into_iter()
        .find_map(|path| state.project_at(here, path));
    known.or_else(|| {
        let linked = git && state.environments().contains_key(here);
        linked.then(|| remote_project_key(here, &real))?
    })
}

/// A board of another machine, opened.
pub(in crate::app) struct BoardElsewhere {
    pub(in crate::app) backend: RemoteBoardBackend,
    pub(in crate::app) domain: DomainState,
    /// Why it only shows what is kept here, for the status row.
    pub(in crate::app) read_only: Option<String>,
}

/// Open the board `master` leads to: live, or as this machine last knew it while the other one
/// is away. Refuses when it never did.
pub(in crate::app) fn open_elsewhere(master: Master) -> Result<BoardElsewhere, Box<dyn Error>> {
    let here = client::this_machine(&master)?;
    let state_dir = master.state_dir().to_path_buf();
    let master = Arc::new(master);
    let link = MasterLink::to(Arc::clone(&master));
    if !link.opened_within(QUIET) && !link.tried() {
        eprintln!("tsk: opening the board on {}…", link.name());
        link.opened_within(OPEN_PATIENCE);
    }
    let why = link.failed();
    let backend = RemoteBoardBackend::new(link, state_dir, here);
    let away = match backend.latest() {
        Ok(domain) => {
            return Ok(BoardElsewhere {
                backend,
                domain,
                read_only: None,
            })
        }
        Err(away) => away.to_string(),
    };
    match client::kept(&master)? {
        Some(domain) => Ok(BoardElsewhere {
            backend,
            domain,
            read_only: Some(away),
        }),
        None => {
            let name = backend.link.name();
            let why = why.unwrap_or_else(|| "it does not answer".into());
            Err(format!(
                "the board is on {name}, which cannot be reached, and this machine has no copy \
                 of it: {why}"
            )
            .into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ProvenanceOrigin;

    /// The same path is another directory on every machine.
    #[test]
    fn a_directory_here_is_only_ever_a_project_of_this_machine() {
        let here = EnvId::parse("mac-11111111").expect("id");
        let mut state = DomainState::new();
        for path in ["/w/app", "/w/api"] {
            let scope = TaskScope::Project { path: path.into() };
            let origin = ProvenanceOrigin::Manual;
            state.create("a", None, scope, origin, None).expect("task");
        }
        let on =
            |state: &DomainState, root: &str, git| project_on(&here, state, Path::new(root), git);
        assert_eq!(on(&state, "/w/app", true), None, "a machine nobody linked");

        state.register_environment(&here, "mac").expect("env");
        let checkout = state.register_checkout("/w/app", &here, "/Users/sam/app");
        checkout.expect("checkout");
        assert_eq!(
            on(&state, "/Users/sam/app", true).as_deref(),
            Some("/w/app")
        );
        assert_eq!(
            on(&state, "/Users/sam/app", false).as_deref(),
            Some("/w/app")
        );
        assert_eq!(
            on(&state, "/w/api", true),
            remote_project_key(&here, "/w/api"),
            "not the one at that path on the board's machine"
        );
        assert_eq!(on(&state, "/w/api", false), None, "outside Git");
    }
}
