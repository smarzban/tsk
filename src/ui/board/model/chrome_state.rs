//! Status-row, delete-notice, undo-hint, and armed-delete chrome state.

use std::collections::BTreeSet;
use std::time::Instant;

use uuid::Uuid;

use crate::domain::UndoEntry;

/// Captured metadata for a soft-delete recovery notice. Keeping all three fields in one
/// struct makes orphan counts or labels impossible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::ui::board) struct DeleteNotice {
    pub(in crate::ui::board) text: String,
    pub(in crate::ui::board) count: Option<usize>,
    pub(in crate::ui::board) label: Option<String>,
}

/// First `ctrl+x` arms this exact target set; a second press on the same set deletes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::ui::board) struct PendingDelete {
    pub(in crate::ui::board) ids: BTreeSet<Uuid>,
    pub(in crate::ui::board) bulk: bool,
}

/// Transient board chrome state owned by one `BoardModel`.
#[derive(Debug, Clone, Default)]
pub(in crate::ui::board) struct StatusChrome {
    /// Last board action feedback or empty-selection chrome message.
    pub(in crate::ui::board) message: Option<String>,
    /// When set, `message` clears itself after this instant. Sticky messages leave `None`.
    pub(in crate::ui::board) expires_at: Option<Instant>,
    /// Sticky status restored when an ephemeral toast expires.
    pub(in crate::ui::board) restore: Option<String>,
    /// Dim status-row notice when a cached release tag is newer than this binary.
    pub(in crate::ui::board) update_notice: Option<String>,
    /// Status row while a hidden cleanup runs (`cleaning 2 of 5…`, `finishing cleanup…`).
    pub(in crate::ui::board) cleanup_status: Option<String>,
    /// Visible delete recovery notice, if armed.
    pub(in crate::ui::board) delete: Option<DeleteNotice>,
    /// When the delete recovery notice leaves the status row on its own.
    pub(in crate::ui::board) delete_expires_at: Option<Instant>,
    /// Undo entry a delete pushed, kept for the footer's `ctrl+u undo` seat.
    pub(in crate::ui::board) undo_hint: Option<UndoEntry>,
    /// `undo_hint` as it stood before the last mutating intent.
    pub(in crate::ui::board) undo_hint_before_save: Option<UndoEntry>,
    /// Newly-created task briefly emphasized until the next input intent.
    pub(in crate::ui::board) saved_task: Option<Uuid>,
    /// Armed delete target set awaiting the confirming second `ctrl+x`.
    pub(in crate::ui::board) pending_delete: Option<PendingDelete>,
}

impl StatusChrome {
    pub(in crate::ui::board) fn clear_delete_notice(&mut self) {
        self.delete = None;
        self.delete_expires_at = None;
    }

    pub(in crate::ui::board) fn clear_pending_delete(&mut self) {
        self.pending_delete = None;
    }

    pub(in crate::ui::board) fn clear_ephemeral_for_preview_exit(&mut self) {
        self.message = None;
        self.expires_at = None;
        self.restore = None;
        self.delete = None;
        self.delete_expires_at = None;
        self.undo_hint = None;
        self.undo_hint_before_save = None;
        self.pending_delete = None;
    }
}
