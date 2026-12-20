//! Board model submodule: `recovery`.

use std::time::Instant;

use crate::ui::edit::seeded_draft;

use super::*;

/// How an unresolved failed save ended.
///
/// The two outcomes differ in exactly one way the chrome row cares about: Retry makes the
/// working state durable, Cancel throws it away. See [`BoardModel::end_save_recovery`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveResolution {
    /// Retry succeeded: what the failed save carried is now on disk.
    Retried,
    /// Cancel restored the pre-failure baseline: none of it happened.
    Cancelled,
}

impl BoardModel {
    /// Make an unresolved failed save visible and reachable on whichever board owns input, and
    /// take a resolved one down from both boards. A queued cleanup can finish (and fail its
    /// save) inside a project preview that a narrowing frame has parked, and the frame can
    /// widen or narrow again before the user answers Retry or Cancel.
    ///
    /// The board that failed keeps owning the recovery (its held form, its drafts); a board
    /// that only shows it for input is a proxy, and Retry or Cancel resolve the owner.
    pub fn present_save_recovery(&mut self, pending: Option<&str>) {
        match pending {
            Some(error) => {
                let target = self.input_target_mut();
                if target.ui.recovery.is_none() {
                    target.begin_proxy_save_recovery(error);
                }
            }
            None => {
                self.drop_stale_save_recovery();
                if let Some(right) = self.right_seat.as_deref_mut() {
                    right.drop_stale_save_recovery();
                }
            }
        }
    }

    fn drop_stale_save_recovery(&mut self) {
        if self.ui.recovery.is_some() {
            self.end_proxy_save_recovery();
            self.clear_message();
        }
    }

    /// Whether this board holds the failed save itself, not just a proxy of its banner.
    pub fn owns_save_recovery(&self) -> bool {
        self.ui.recovery.as_ref().is_some_and(|r| !r.proxy)
    }

    pub fn shows_save_recovery_proxy(&self) -> bool {
        self.ui.recovery.as_ref().is_some_and(|r| r.proxy)
    }

    /// Take down a proxied recovery banner. Nothing failed on this board, so its own state
    /// (drafts, a durable delete notice) is restored as it was.
    pub fn end_proxy_save_recovery(&mut self) {
        if let Some(recovery) = self.ui.recovery.as_mut() {
            recovery.proxy = false;
        }
        self.end_save_recovery(SaveResolution::Retried);
    }

    /// Present a failed board save without replacing its visible working state.
    ///
    /// A failed save *suspends* any delete recovery notice rather than taking it down for
    /// good: the deletion it offered to undo is not durable yet, so offering Undo would
    /// offer to undo nothing. Retry can still make it durable, and
    /// [`Self::end_save_recovery`] decides which of the two happened. Repeated failures
    /// keep the first suspended notice, so a second failed Retry cannot lose it.
    pub fn begin_save_recovery(&mut self, error: &str) {
        self.close_help();
        let proxy = self.ui.recovery.as_ref().is_some_and(|r| r.proxy);
        let mut suspended = self
            .ui
            .recovery
            .as_mut()
            .and_then(|recovery| recovery.suspended.take());
        if let Some(notice) = self.chrome.delete.take() {
            suspended = Some(notice);
            self.chrome.delete_expires_at = None;
        }
        self.ui.recovery = Some(SaveRecoveryState { proxy, suspended });
        self.set_message(format!("save failed: {error} · Retry or Cancel"));
    }

    /// Show a failed background save (a bulk dispatch landing) on this board without making it
    /// the owner: Retry or Cancel end it as a proxy, never closing this board's form.
    pub fn begin_proxy_save_recovery(&mut self, error: &str) {
        self.begin_save_recovery(error);
        if let Some(recovery) = self.ui.recovery.as_mut() {
            recovery.proxy = true;
        }
    }

    /// End save recovery only after Retry succeeds or Cancel restores the baseline.
    ///
    /// A successful Retry makes the suspended deletion durable, so its recovery notice comes
    /// back: otherwise the user is left with a deleted task and no visible way back.
    /// Cancel restores the pre-failure baseline, so the deletion never happened and its
    /// notice is discarded.
    ///
    /// Nothing can be armed while a save failure is unresolved: the recovery gate routes
    /// every mutating intent back into [`Self::begin_save_recovery`], and only a mutating
    /// intent (a delete) arms a notice. That invariant is stated here by a resolution that is
    /// *total* rather than by an assertion, because the alternative to holding it is a panic
    /// inside a raw-mode TUI — a wedged terminal and a lost session, to report bookkeeping
    /// the user cannot see. Retry therefore prefers the suspended notice (the deletion it
    /// just made durable) and falls back to whatever was armed instead of wiping it, and both
    /// fields are emptied either way, so no path can lose the notice or leave a second copy
    /// behind to resurface at the next failure.
    pub fn end_save_recovery(&mut self, resolution: SaveResolution) -> bool {
        let suspended = self
            .ui
            .recovery
            .take()
            .and_then(|recovery| recovery.suspended);
        let armed = self.chrome.delete.take();
        let restored = match resolution {
            SaveResolution::Retried => suspended.or(armed),
            SaveResolution::Cancelled => None,
        };
        // A restored notice gets a fresh few seconds: the deletion only just became durable.
        self.chrome.delete_expires_at = restored
            .as_ref()
            .map(|_| Instant::now() + DELETE_NOTICE_TTL);
        self.chrome.delete = restored;
        let cancelled_quick_add = resolution == SaveResolution::Cancelled
            && self.quick_add_save.take().is_some()
            && self.quick_add.is_some();
        if cancelled_quick_add {
            // The retained capture form is a stash, not an active page. Return its line to
            // normal keyboard routing and remove the failure chrome that line would cover.
            self.ui.set_quick_add();
            self.clear_message();
        }
        // The restored baseline discards the staged task edit, but its task-page form remains
        // open in view mode with every draft reset to the durable task.
        if resolution == SaveResolution::Cancelled {
            if let Some(pending) = self.task_edit_save.take() {
                let task = self.snapshot.task(pending.id).cloned();
                if let (Some(form), Some(task)) = (self.form.as_mut(), task) {
                    form.title = seeded_draft(&task.title);
                    form.notes = seeded_draft(task.notes.as_deref().unwrap_or_default());
                    form.thread = seeded_draft(task.thread.as_deref().unwrap_or_default());
                    form.thread_refusal = None;
                    form.assignee = task.assigned();
                    form.base = task.base.clone();
                    form.due = seeded_draft(task.due.as_deref().unwrap_or_default());
                    form.due_refusal = None;
                    form.scope = task.scope.clone();
                    form.select_current_scope();
                    form.editing = false;
                    form.steps.editor = None;
                    form.steps.pending_save = None;
                    form.steps.drafts.clear();
                    form.steps.removals.clear();
                    form.steps.add_selected = false;
                    form.steps.delete_mark = None;
                    form.task_snapshot = Some(Box::new(task));
                }
                self.hold_task_edit_save = false;
                if self.form.is_some() {
                    self.set_page(PageFocus::View);
                }
                self.clear_message();
            }
        }
        // A held inline step editor unwinds to page view on Cancel: the restored baseline
        // rolled its mutation back, so nothing is left to hold the row for, and an edit mode
        // whose editor is gone is the orphan no key can escape. The Cancel path's
        // `sync_from_domain` ran first and left
        // the pending save unresolved precisely because the mutation is not in the
        // baseline; Retried resolves it there instead and never reaches this branch.
        if resolution == SaveResolution::Cancelled {
            super::super::block::release_cancelled_reply(self);
            super::super::block::release_cancelled_block_card(self);
        }
        if resolution == SaveResolution::Cancelled
            && self
                .form
                .as_ref()
                .is_some_and(|form| form.steps.pending_save.is_some())
        {
            if let Some(form) = self.form.as_mut() {
                form.steps.pending_save = None;
                form.steps.editor = None;
            }
            self.set_page(PageFocus::View);
            self.clear_message();
        }
        cancelled_quick_add
    }
}
