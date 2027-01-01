//! Status-row, delete-notice, undo-hint, and armed-delete chrome state.

use super::super::sync_card::SyncTrouble;
use super::BoardModel;
use crate::ui::terminal_text;
use crate::worker_hub::WorkerWaker;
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
    /// The Home whose tasks these are, on the board of another one. `None` for this board's own.
    pub(in crate::ui::board) of: Option<Uuid>,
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
    /// The Home that `message` is about, on the board of another one. `None` for this board's own.
    pub(in crate::ui::board) message_of: Option<Uuid>,
    /// When set, `message` clears itself after this instant. Sticky messages leave `None`.
    pub(in crate::ui::board) expires_at: Option<Instant>,
    /// Sticky status restored when an ephemeral toast expires.
    pub(in crate::ui::board) restore: Option<String>,
    /// The Home that `restore` is about, like [`Self::message_of`].
    pub(in crate::ui::board) restore_of: Option<Uuid>,
    /// Dim status-row notice when a cached release tag is newer than this binary.
    pub(in crate::ui::board) update_notice: Option<String>,
    /// Status row while a hidden cleanup runs (`cleaning 2 of 5…`, `finishing cleanup…`).
    pub(in crate::ui::board) cleanup_status: Option<String>,
    /// Why the task store cannot be read, until a read of it succeeds. No key clears it: it
    /// shows whenever no other message has the status row.
    pub(in crate::ui::board) store_trouble: Option<String>,
    /// How the board of another machine is doing here, when it is not as it is there: that machine
    /// is out of reach, or changes wait to be sent. Kept like [`Self::store_trouble`].
    pub(in crate::ui::board) home_standing: Option<String>,
    /// The change that Home did not take, while there is one for a person to settle.
    pub(in crate::ui::board) sync_trouble: Option<SyncTrouble>,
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

    /// Take down what was said of the Home in `slot`, on a board of the one in `own`.
    fn forget_home(&mut self, slot: Uuid, own: Uuid) {
        let is_it = |of: Option<Uuid>| of.unwrap_or(own) == slot;
        if is_it(self.restore_of) {
            self.restore = None;
        }
        if is_it(self.message_of) {
            // What was there before it may be of somebody else.
            self.message = self.restore.take();
            self.message_of = self.restore_of.take();
            self.expires_at = None;
        }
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

/// How long a delete recovery notice stays on the status row when nothing else takes it down.
pub(in crate::ui::board) const DELETE_NOTICE_TTL: std::time::Duration =
    std::time::Duration::from_secs(4);

impl BoardModel {
    /// Chrome status/message line feedback.
    pub fn message(&self) -> Option<&str> {
        if let Some(right) = self
            .right_seat
            .as_deref()
            .filter(|_| self.project_right_seat_focused())
        {
            return right.message().or(self.chrome.cleanup_status.as_deref());
        }
        self.chrome
            .message
            .as_deref()
            .or(self.chrome.store_trouble.as_deref())
            .or(self.chrome.cleanup_status.as_deref())
            // The status row of the list says it of each Home.
            .or(self
                .chrome
                .home_standing
                .as_deref()
                .filter(|_| !self.is_on_all()))
    }

    /// Why the task store cannot be read, when the last read of it failed.
    pub fn store_trouble(&self) -> Option<&str> {
        self.chrome.store_trouble.as_deref()
    }

    /// Show or drop the store's trouble on the status row, asking for a frame when that
    /// changes what it says.
    pub fn set_store_trouble(&mut self, trouble: Option<String>) {
        // The preview paints its own status row while it has the focus.
        if let Some(right) = self.right_seat.as_deref_mut() {
            right.set_store_trouble(trouble.clone());
        }
        if self.store_trouble() == trouble.as_deref() {
            return;
        }
        self.chrome.store_trouble = trouble.map(|line| terminal_text(&line));
        self.request_repaint();
    }

    /// Say what is different here from the board as it is on its own machine, whenever nothing else
    /// is to be said.
    pub fn set_home_standing(&mut self, standing: Option<String>) {
        let standing = standing.map(|line| terminal_text(&line));
        if let Some(right) = self.right_seat.as_deref_mut() {
            right.chrome.home_standing.clone_from(&standing);
        }
        if self.chrome.home_standing != standing {
            self.chrome.home_standing = standing;
            self.request_repaint();
        }
    }

    /// The change that Home did not take and that waits for a person, if there is one.
    pub fn set_sync_trouble(&mut self, trouble: Option<SyncTrouble>) {
        if let Some(right) = self.right_seat.as_deref_mut() {
            right.chrome.sync_trouble.clone_from(&trouble);
        }
        self.chrome.sync_trouble = trouble;
    }

    pub fn sync_trouble(&self) -> Option<&SyncTrouble> {
        self.chrome.sync_trouble.as_ref()
    }

    pub fn update_notice(&self) -> Option<&str> {
        self.chrome.update_notice.as_deref()
    }

    pub fn set_update_notice(&mut self, notice: Option<String>) {
        if let Some(right) = self.right_seat.as_deref_mut() {
            right.set_update_notice(notice.clone());
        }
        self.chrome.update_notice = notice;
    }

    pub fn set_update_check(&mut self, check: Option<crate::update::UpdateCheck>) {
        self.update_check = check.map(|check| check.waking(self.worker_waker.clone()));
    }

    /// Wake the loop through `waker` when this board's lookups or its release check land, and
    /// its project preview's.
    pub fn attach_worker_waker(&mut self, waker: WorkerWaker) {
        self.default_branches.waker = waker.clone();
        self.update_check = self
            .update_check
            .take()
            .map(|check| check.waking(waker.clone()));
        if let Some(right) = self.right_seat.as_deref_mut() {
            right.attach_worker_waker(waker.clone());
        }
        self.worker_waker = waker;
    }

    /// Where this board, and its project preview, list the branches of joined machines.
    pub fn attach_linked_branches(&mut self, branches: crate::linked_branches::LinkedBranches) {
        if let Some(right) = self.right_seat.as_deref_mut() {
            right.attach_linked_branches(branches.clone());
        }
        self.linked_branches = branches;
    }

    /// What wakes the loop for work this board starts off it.
    pub fn worker_waker(&self) -> WorkerWaker {
        self.worker_waker.clone()
    }

    /// Show what a finished release check found, and start the next one once a day has
    /// passed. Returns whether the notice changed.
    pub fn poll_update_check(&mut self) -> bool {
        let changed = self.poll_update_check_inner();
        if changed {
            self.request_repaint();
        }
        changed
    }

    pub(super) fn poll_update_check_inner(&mut self) -> bool {
        let Some(notice) = self
            .update_check
            .as_ref()
            .and_then(|check| check.poll(crate::update::unix_now()))
        else {
            return false;
        };
        if notice == self.chrome.update_notice {
            return false;
        }
        self.set_update_notice(notice);
        true
    }

    pub fn set_message(&mut self, msg: impl Into<String>) {
        if self.project_right_seat_focused() {
            self.input_target_mut().set_message(msg);
            return;
        }
        self.chrome.message = Some(terminal_text(&msg.into()));
        self.chrome.message_of = None;
        self.chrome.expires_at = None;
        self.chrome.restore = None;
    }

    /// Say `msg`, which is about the Home in `slot`, until the next action or for `ttl`. It goes when
    /// that Home's board closes ([`Self::forget_home`]).
    pub fn say_of(&mut self, slot: Uuid, msg: impl Into<String>, ttl: Option<std::time::Duration>) {
        match ttl {
            Some(ttl) => self.set_ephemeral_message(msg, ttl),
            None => self.set_message(msg),
        }
        self.input_target_mut().chrome.message_of = Some(slot);
    }

    /// The board of the Home in `slot` closed: nothing that was said of it stays on this one, nor comes
    /// back here later.
    pub fn forget_home(&mut self, slot: Uuid) {
        if let Some(right) = self.right_seat.as_deref_mut() {
            right.forget_home(slot);
        }
        self.chrome.forget_home(slot, self.homes.shown);
        self.clear_delete_notice_for(slot);
        self.request_repaint();
    }

    /// Something else is the last change of the Home in `slot` by now: a notice of a delete there is taken
    /// down, also beside the list and behind a save that failed. What else was said stays.
    pub fn clear_delete_notice_for(&mut self, slot: Uuid) {
        if let Some(right) = self.right_seat.as_deref_mut() {
            right.clear_delete_notice_for(slot);
        }
        let own = self.homes.shown;
        let is_it = |notice: &DeleteNotice| notice.of.unwrap_or(own) == slot;
        if let Some(recovery) = self.ui.recovery.as_mut() {
            recovery.suspended.take_if(|notice| is_it(notice));
        }
        if self.chrome.delete.as_ref().is_some_and(is_it) {
            self.clear_delete_notice();
            self.request_repaint();
        }
    }

    /// Status feedback that clears itself after `ttl` (copy confirmation, brief notices).
    ///
    /// A sticky status already on the line (save-recovery banner, etc.) is stashed and
    /// restored when the toast expires, so a `copied` flash cannot erase it.
    pub fn set_ephemeral_message(&mut self, msg: impl Into<String>, ttl: std::time::Duration) {
        if self.project_right_seat_focused() {
            self.input_target_mut().set_ephemeral_message(msg, ttl);
            return;
        }
        if self.chrome.expires_at.is_none() {
            self.chrome.restore = self.chrome.message.clone();
            self.chrome.restore_of = self.chrome.message_of;
        }
        self.chrome.message = Some(terminal_text(&msg.into()));
        self.chrome.message_of = None;
        self.chrome.expires_at = Some(Instant::now() + ttl);
    }

    /// The status line stays until the next action rather than expiring on its own.
    pub fn message_is_sticky(&self) -> bool {
        let board = self
            .right_seat
            .as_deref()
            .filter(|_| self.project_right_seat_focused())
            .unwrap_or(self);
        board.chrome.message.is_some() && board.chrome.expires_at.is_none()
    }

    pub fn clear_message(&mut self) {
        if self.project_right_seat_focused() {
            self.input_target_mut().clear_message();
            return;
        }
        self.chrome.message = None;
        self.chrome.message_of = None;
        self.chrome.expires_at = None;
        self.chrome.restore = None;
    }

    /// Drop an ephemeral status line whose TTL has elapsed. Sticky messages are untouched;
    /// a stashed sticky under a toast is restored.
    pub fn expire_ephemeral_message(&mut self) -> bool {
        if self.project_right_seat_focused() {
            return self.input_target_mut().expire_ephemeral_message();
        }
        if self
            .chrome
            .expires_at
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.chrome.message = self.chrome.restore.take();
            self.chrome.message_of = self.chrome.restore_of.take();
            self.chrome.expires_at = None;
            self.request_repaint();
            return true;
        }
        false
    }

    /// Test hook: the time of a message that goes by itself is up.
    #[cfg(any(test, feature = "test-support"))]
    pub fn end_message_ttl(&mut self) {
        let now = Instant::now();
        self.chrome.expires_at = self.chrome.expires_at.map(|_| now);
    }

    /// Keep the notice until the action under test clears it, however long that takes.
    #[cfg(any(test, feature = "test-support"))]
    pub fn hold_delete_notice(&mut self) {
        self.chrome.delete_expires_at = None;
    }

    /// Title carried by the visible delete recovery notice, if one is armed.
    pub fn delete_notice(&self) -> Option<&str> {
        self.chrome.delete.as_ref().map(|d| d.text.as_str())
    }

    /// The deleted task's `T` number the visible notice paints before its title, if any.
    pub(in crate::ui::board) fn delete_notice_label(&self) -> Option<&str> {
        self.chrome.delete.as_ref().and_then(|d| d.label.as_deref())
    }

    /// The Home whose task a notice is about, on the list of all of them.
    fn home_of_notice(&self) -> Option<String> {
        self.home_name().filter(|_| self.is_on_all())
    }

    /// Arm the notice for a task that has just been soft-deleted. `label` is its `T` number;
    /// a notice task (`N…`) passes `None` and keeps the title alone.
    pub(in crate::ui::board) fn arm_delete_notice(&mut self, label: Option<&str>, title: &str) {
        self.chrome.delete = Some(DeleteNotice {
            text: terminal_text(title),
            count: None,
            of: None,
            label: label.map(|label| match self.home_of_notice() {
                Some(home) => format!("{home}:{}", terminal_text(label)),
                None => terminal_text(label),
            }),
        });
        self.chrome.delete_expires_at = Some(Instant::now() + DELETE_NOTICE_TTL);
    }

    /// Arm the counted notice for a bulk delete transaction.
    pub(in crate::ui::board) fn arm_bulk_delete_notice(&mut self, count: usize) {
        self.chrome.delete = Some(DeleteNotice {
            text: format!("{count} tasks"),
            count: Some(count),
            label: self.home_of_notice(),
            of: None,
        });
        self.chrome.delete_expires_at = Some(Instant::now() + DELETE_NOTICE_TTL);
    }

    /// The Home that the delete notice is about, on the list of all of them.
    pub(crate) fn home_of_delete(&self) -> Option<Uuid> {
        let notice = self.chrome.delete.as_ref().filter(|_| self.is_on_all())?;
        Some(notice.of.unwrap_or(self.homes.shown))
    }

    /// Take a delete recovery notice down once its few seconds have passed. The footer's
    /// undo seat is untouched: it follows the undo entry, not the notice.
    pub fn expire_delete_notice(&mut self) -> bool {
        let nested = self
            .right_seat
            .as_deref_mut()
            .is_some_and(BoardModel::expire_delete_notice);
        if self
            .chrome
            .delete_expires_at
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.clear_delete_notice();
            self.request_repaint();
            return true;
        }
        nested
    }

    /// Put back the undo hint the failed mutation's sync dropped. Call before syncing the
    /// restored baseline, which keeps it only if its entry is still the live top there.
    pub fn restore_undo_hint_before_save(&mut self) {
        if let Some(right) = self.right_seat.as_deref_mut() {
            right.restore_undo_hint_before_save();
        }
        if let Some(entry) = self.chrome.undo_hint_before_save.take() {
            self.chrome.undo_hint = Some(entry);
        }
    }

    /// True while the footer should keep offering `ctrl+u undo` for the last delete.
    pub(in crate::ui::board) fn undo_hint_live(&self) -> bool {
        self.chrome.undo_hint.is_some()
    }

    pub(in crate::ui::board) fn visible_delete_notice_count(&self) -> Option<usize> {
        self.visible_delete_notice()?;
        self.chrome.delete.as_ref().and_then(|d| d.count)
    }

    /// Take the notice down. See the chrome-row lifetime rule above [`apply_intent`].
    ///
    /// Private on purpose: the lifetime rule is one rule in one place, and a fourth caller
    /// clearing the notice on an event of its own is exactly the drift forbids.
    pub(in crate::ui::board) fn clear_delete_notice(&mut self) {
        self.chrome.clear_delete_notice();
    }

    /// The notice as far as the chrome row is concerned: armed, and not hidden under a modal
    /// command surface.
    ///
    /// An open action sheet or palette is modal and owns every click ([`super::mouse`]), so
    /// the row does not paint a control the click path would swallow: painted state and
    /// clickable state say the same thing.
    pub(in crate::ui::board) fn visible_delete_notice(&self) -> Option<&str> {
        if self.ui.overrides.palette.is_some() {
            return None;
        }
        self.delete_notice()
    }

    pub(in crate::ui::board) fn clear_saved_task(&mut self) {
        self.chrome.saved_task = None;
    }

    /// True when the current save-recovery result just completed a quick add.
    pub fn has_saved_task(&self) -> bool {
        self.chrome.saved_task.is_some()
    }
}
