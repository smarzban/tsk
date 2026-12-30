//! Where a board session reads and saves its tasks: the store of this machine, or the board of
//! another one. The session, its drafts and its save recovery are the same over both.

mod remote;

use std::path::Path;

use crate::app::bootstrap::load_snapshot;
use crate::context::InvocationSnapshot;
use crate::domain::{DomainState, EnvId, Present};
use crate::store::{StoreError, StoreSignature};
use crate::ui::board::{BoardModel, SyncTrouble};
use crate::worker_hub::WorkerWaker;

/// The board of this machine is its store.
pub use crate::store::TaskStore as LocalBoardBackend;
#[cfg(test)]
pub(in crate::app) use remote::open_over;
pub use remote::RemoteBoardBackend;
pub(in crate::app) use remote::{
    open_elsewhere, BoardElsewhere, Past, NOT_THAT_DELETE, OPEN_PATIENCE, QUIET,
};

/// Names one state of a board, cheap to read: while it stays the same there is nothing to load.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardStamp {
    /// The document on this machine's disk.
    Store(Option<StoreSignature>),
    /// The copies that came over a link, whether it is open, and what is kept here for while it is
    /// not.
    Link(u64, u64),
}

/// What the owner's handle reads as on a board. `None` for `you`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwnerName(pub Option<String>);

/// Do `work` with the owner's handle as the board of `store` has it, whatever it is on another one.
pub(in crate::app) fn as_owner_of<T>(store: &dyn BoardBackend, work: impl FnOnce() -> T) -> T {
    match store.owner_name() {
        Some(OwnerName(name)) => crate::domain::with_owner_name(name, work),
        None => work(),
    }
}

/// The board a session works on.
pub trait BoardBackend {
    /// The store, when it is on this machine. Whatever runs something for a task (a dispatch, a
    /// cleanup, a reply to an agent) takes this one, so no board shown elsewhere can start it.
    fn local_store(&self) -> Option<&LocalBoardBackend>;

    /// Where the settings of this machine are, whichever board it shows.
    fn machine_dir(&self) -> &Path;

    /// Where what belongs to this board alone is on this machine, like the owner's key for it. With
    /// several Homes each has its own.
    fn home_dir(&self) -> &Path;

    /// This machine's id, when it has one.
    fn env_id(&self) -> Option<EnvId>;

    /// What the owner goes by at the board's own machine, as it said last. `None` for the board of
    /// this machine, whose name is the one of the whole process.
    fn owner_name(&self) -> Option<OwnerName> {
        None
    }

    /// What the Home of this board is called on this machine, where somebody gave it a name.
    fn home_name(&self) -> Option<&str> {
        None
    }

    /// Moves whenever [`Self::latest`] may answer differently.
    fn stamp(&self) -> BoardStamp;

    /// The board as far as it can be read without waiting for anyone.
    fn latest(&self) -> Result<DomainState, StoreError>;

    /// The board as it is now, before a key changes it.
    fn fresh(&self) -> Result<DomainState, StoreError>;

    /// Save the changes made on `state`, which holds the saved board afterwards. A change that
    /// was overtaken refuses and leaves `state` as it is, so it can be tried again. The answer
    /// is what the save started, when the board's own machine decided on that.
    fn merge_save(&self, state: &mut DomainState) -> Result<Option<String>, StoreError>;

    /// Take back what was done last at the machine that has the history of the board, and say
    /// what that was. `state` holds the board as it is then. Only for a board that is elsewhere:
    /// the history of a local one is in its state.
    fn undo(&self, _state: &mut DomainState) -> Result<String, StoreError> {
        Err(StoreError::NotTaken("nothing to undo".into()))
    }

    /// Take back the delete that a notice names, and nothing else. On a local board the notice goes by the
    /// history in its state, like `ctrl+u`.
    fn undo_delete(&self, state: &mut DomainState) -> Result<String, StoreError> {
        self.undo(state)
    }

    /// Whether [`Self::undo_delete`] may still take one back. Without it, a notice offers nothing.
    fn has_delete_to_undo(&self) -> bool {
        false
    }

    /// Have the change that Home did not take go by a person's choice, as `trouble` showed it: made
    /// on what Home has now with `keep_mine`, or dropped. It takes its time beside the session, and
    /// what came of it is said through [`Self::adopt_settings`].
    fn settle_sync(&self, _trouble: SyncTrouble, _keep_mine: bool) {}

    /// The machines that are connected to the board's own, without asking anyone. `None` while
    /// nobody can say.
    fn present(&self) -> Option<Present> {
        None
    }

    /// What this process was started from, with its project as the board knows it.
    fn snapshot(&self, state: &DomainState) -> InvocationSnapshot;

    /// Wake the session through `waker` when [`Self::stamp`] moved.
    fn wake_through(&self, _waker: WorkerWaker) {}

    /// Give `model` what the board's own machine has set in its `config.toml`. A local board
    /// reads it once, as it opens.
    fn adopt_settings(&self, _model: &mut BoardModel) {}
}

impl BoardBackend for LocalBoardBackend {
    fn local_store(&self) -> Option<&LocalBoardBackend> {
        Some(self)
    }

    fn machine_dir(&self) -> &Path {
        self.path()
    }

    fn home_dir(&self) -> &Path {
        self.path()
    }

    fn env_id(&self) -> Option<EnvId> {
        crate::backup::known_env_id(self.path())
    }

    fn stamp(&self) -> BoardStamp {
        BoardStamp::Store(self.state_signature())
    }

    fn latest(&self) -> Result<DomainState, StoreError> {
        self.load()
    }

    fn fresh(&self) -> Result<DomainState, StoreError> {
        self.load()
    }

    fn merge_save(&self, state: &mut DomainState) -> Result<Option<String>, StoreError> {
        self.reload_merge_save(state).map(|()| None)
    }

    fn snapshot(&self, state: &DomainState) -> InvocationSnapshot {
        load_snapshot(state)
    }
}
