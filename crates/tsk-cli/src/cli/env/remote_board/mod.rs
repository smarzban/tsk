//! The board opened on another machine than its store. The machine with the store ([`serve`])
//! hands out the board, takes changes under its own store lock as far as [`policy`] lets them,
//! and says when the board changed. The machine it is shown on ([`client`]) keeps the link.
//!
//! Who asks is settled by the way a request came, never by what it says: over ssh it is the
//! user who logged in, and through a linked machine it is whoever runs programs there.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domain::ChangeSet;

pub mod client;
mod policy;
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Load {
    /// The link of the machine it is shown on. Over ssh there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    link: Option<Uuid>,
    /// The version there already.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    known: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Loaded {
    /// Names this very document. It says nothing about which of two is newer.
    version: String,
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Save {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    link: Option<Uuid>,
    changes: ChangeSet,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Saved {
    version: String,
    board: Document,
    /// What the change started, for the status row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}
