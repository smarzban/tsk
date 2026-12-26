//! The board opened on another machine than its store. The machine with the store ([`serve`])
//! hands out the board, takes changes under its own store lock as far as [`policy`] lets them,
//! and says when the board changed. The machine it is shown on ([`client`]) keeps the link.
//!
//! Who asks is settled by the way a request came, never by what it says: over ssh it is the
//! user who logged in, and through a linked machine it is whoever runs programs there.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domain::{ChangeSet, EnvId};

pub mod client;
pub(crate) mod policy;
pub mod serve;

/// Asks for the board as [`Loaded`], with [`Load`] params.
pub(super) const BOARD_LOAD: &str = "board-load";
/// Saves the changes in its [`Save`] params, and answers with the board they are on ([`Saved`]).
pub(super) const BOARD_SAVE: &str = "board-save";
/// Told to whoever shows the board: it changed.
pub(super) const BOARD_CHANGED: &str = "board-changed";

/// Refuses a request that was passed on and got no answer: it may have been carried out.
pub(super) const UNANSWERED: &str = "unanswered";

/// What a machine that has the board serves of it.
pub(super) const METHODS: [&str; 2] = [BOARD_LOAD, BOARD_SAVE];

/// Names one state of what is served. It says nothing about which of two is newer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Version {
    /// The document of the store.
    store: StoreVersion,
    /// What goes with it: the link it is served over, the settings beside the store, and what
    /// its hub is connected to.
    around: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct StoreVersion {
    /// The file it was read from. It changes with every save, also with one that takes the last
    /// one back.
    file: String,
    /// A digest of what has no revision of its own: the projects and the hidden names. Two saves
    /// within one tick of the file system's clock may leave files that look the same.
    unversioned: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Load {
    /// The link of the machine it is shown on. Over ssh there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    link: Option<Uuid>,
    /// The version there already.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    known: Option<Version>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Loaded {
    version: Version,
    /// `None` when it is the version there already.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    board: Option<Document>,
}

/// A board as its store has it, with what is kept beside it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Document {
    /// The store document, in the format the tsk there writes.
    document: String,
    #[serde(default)]
    restore_token: String,
    /// The agent profiles there, which are the ones a task can be assigned to.
    #[serde(default)]
    agents: Vec<String>,
    /// How the owner's handle reads there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner: Option<String>,
    /// The environments the hub there is connected to. `None` while none runs, and from a tsk
    /// that does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hub: Option<BTreeSet<EnvId>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Save {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    link: Option<Uuid>,
    /// The [`Version::store`] the changes were made on. It stays the same when they are sent
    /// again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    on: Option<StoreVersion>,
    changes: ChangeSet,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Saved {
    version: Version,
    board: Document,
    /// What the change started, for the status row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}
