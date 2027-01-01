//! Board model submodule: `quick_add`.

use uuid::Uuid;

use crate::context::InvocationSnapshot;
use crate::domain::{EnvId, TaskScope};
use crate::ui::edit::{seeded_draft, EditBuffer};

use super::*;

/// One transient board form, shared by quick-add expansion and task editing.
///
/// Both variants own two independent [`EditBuffer`]s, the selected task scope, field focus,
/// and a selection within the scope choices. A task form adds exactly one immutable task id;
/// a quick-add form instead retains exactly one immutable invocation snapshot. Keeping those
/// two mutually exclusive values inside the same form prevents title, Notes, and scope from
/// drifting into separately-bound edits.
#[derive(Debug, Clone)]
pub(in crate::ui::board) struct QuickAddState {
    pub(in crate::ui::board) title: EditBuffer,
    /// The immutable invocation snapshot, retained for title prefill, token resolution, and
    /// capture provenance.
    pub(in crate::ui::board) snapshot: Box<Option<InvocationSnapshot>>,
    /// Current visible destination: the default below, overridden while `!p` tokens are
    /// typed. The input row paints it (`Add to …`).
    pub(in crate::ui::board) scope: TaskScope,
    /// The machine `!e` names, for the same row.
    pub(in crate::ui::board) env: Option<EnvId>,
    /// The pre-token destination this draft saves to when no `!p` override applies.
    pub(in crate::ui::board) default: TaskScope,
    /// The list of names for the line's `!` tokens.
    pub(in crate::ui::board) names: NameState,
    /// Whether any board-supplied completion was inserted into `title`. Once set, `title`
    /// never survives Home revocation on `Not saved` (matching `typed_card.rs`'s rule).
    pub(in crate::ui::board) has_board_text: bool,
}

impl QuickAddState {
    pub(in crate::ui::board) fn new(
        snapshot: Option<InvocationSnapshot>,
        scope: TaskScope,
    ) -> Self {
        let title = snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.title_prefill.as_deref())
            .unwrap_or_default();
        Self {
            title: seeded_draft(title),
            snapshot: Box::new(snapshot),
            default: scope.clone(),
            scope,
            env: None,
            names: NameState::default(),
            has_board_text: false,
        }
    }
}

#[derive(Debug, Clone)]
pub(in crate::ui::board) struct QuickAddSave {
    pub(super) id: Uuid,
    keep_open: bool,
}

impl BoardModel {
    /// Title draft displayed in the status-row quick-add line.
    pub fn quick_add_title_value(&self) -> &str {
        self.quick_add
            .as_ref()
            .map(|quick_add| quick_add.title.value())
            .unwrap_or("")
    }

    /// Whether the quick-add line received board-supplied text from name completion.
    pub(in crate::ui::board) fn quick_add_has_board_text(&self) -> bool {
        self.quick_add
            .as_ref()
            .is_some_and(|quick_add| quick_add.has_board_text)
    }

    /// Whether a quick-add draft is open: the status-row line or its expanded page.
    /// The quick-capture popup session lives exactly as long as this draft.
    pub fn quick_add_open(&self) -> bool {
        self.quick_add.is_some()
    }

    /// Whether the expanded capture page is open over its retained quick-add line.
    /// Esc there would collapse the page back to the line, which in the quick-capture
    /// popup is the top-level draft Escape.
    pub fn expanded_capture_open(&self) -> bool {
        self.quick_add.is_some() && self.form.as_ref().is_some_and(|form| !form.is_task())
    }

    pub(in crate::ui::board) fn begin_quick_add_save(&mut self, id: Uuid, keep_open: bool) {
        self.quick_add_save = Some(QuickAddSave { id, keep_open });
    }

    pub(in crate::ui::board) fn discard_quick_add(&mut self) {
        self.quick_add = None;
        self.quick_add_save = None;
        self.form = None;
        self.ui.set_board();
        self.clear_message();
    }

    /// Drop a retained expanded draft after the quick-add title changed.
    pub(in crate::ui::board) fn invalidate_quick_add_stash(&mut self) {
        if self.form.as_ref().is_some_and(|form| !form.is_task()) {
            self.form = None;
        }
    }

    pub(super) fn finish_quick_add_save(&mut self) {
        let Some(pending) = self.quick_add_save.as_ref() else {
            return;
        };
        if !self
            .snapshot
            .tasks()
            .iter()
            .any(|task| task.id == pending.id)
        {
            return;
        }
        let pending = self.quick_add_save.take().expect("checked quick-add save");
        self.chrome.saved_task = Some(pending.id);
        // Navigation never follows a save: the row flash is the feedback, and the pin
        // moves only when the current destination already renders the new task.
        if self.visible_ids().contains(&pending.id) {
            self.retarget_selection(Some(pending.id), SelectionRetarget::Reanchor);
            self.follow_list.set(true);
        } else if let Some(previous) = self.selection_id {
            let previous_visible = self.visible_ids();
            self.reanchor_selection(Some(previous), &previous_visible);
        }
        // The pending create is now durable. This is the only point an expanded quick-add
        // may release its complete form, so a failed save can still return to that stash.
        self.form = None;
        if pending.keep_open {
            if let Some(quick_add) = self.quick_add.as_mut() {
                quick_add.title = seeded_draft("");
                quick_add.env = None;
                quick_add.names = NameState::default();
                quick_add.has_board_text = false;
            }
            self.ui.set_quick_add();
        } else {
            self.quick_add = None;
            self.ui.set_board();
        }
        self.clear_message();
    }

    /// The desk and the index use the invocation/session default; slot 2 defaults to
    /// its own project.
    pub(in crate::ui::board) fn quick_add_scope(&self) -> Option<TaskScope> {
        match &self.board_location {
            BoardLocation::Desk | BoardLocation::Projects => self.session_default_scope.clone(),
            // Quick-add is refused outright in read-only focus, so its scope is moot.
            BoardLocation::Project(path) | BoardLocation::ArchivedProject(path) => {
                Some(TaskScope::Project {
                    path: path.to_string_lossy().into_owned(),
                })
            }
        }
    }
}
