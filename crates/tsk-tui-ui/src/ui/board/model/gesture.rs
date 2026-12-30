//! Ephemeral pointer-gesture and double-click tracking state.

use std::path::PathBuf;
use std::time::Instant;

use super::{ActiveModal, BoardModel};
use crate::ui::input::{BoardIntent, HomePress};
use crate::ui::render::{QueueHitMap, RowPlace};
use crate::ui::tier::FocusedSurface;
use ratatui_core::layout::Position;
use uuid::Uuid;

use crate::ui::text_select::TextSelection;

/// Session-only mouse press, text-selection, and double-click windows.
#[derive(Debug, Clone, Default)]
pub(in crate::ui::board) struct MouseGestureState {
    /// Last left-button press cell, held until release for drag selection.
    pub(in crate::ui::board) press: Option<Position>,
    /// Scroll offset at press time so the anchor tracks the content row during edge scroll.
    pub(in crate::ui::board) press_scroll: Option<usize>,
    /// The press's column and its row's place in the surface, which no scroll changes. Kept
    /// past the release: the copy reads it.
    pub(in crate::ui::board) anchor: Option<(u16, RowPlace)>,
    /// Live drag-selected screen region, cleared on the next press.
    pub(in crate::ui::board) text_selection: Option<TextSelection>,
    /// Last task-row click (time + id) for double-click detection.
    pub(in crate::ui::board) last_row_click: Option<(Instant, Uuid)>,
    /// Last group sub-header click (time + header id) for double-click detection.
    pub(in crate::ui::board) last_group_header_click: Option<(Instant, Uuid)>,
    /// Last projects-index row click (time + row path) for double-click detection.
    pub(in crate::ui::board) last_project_row_click: Option<(Instant, PathBuf)>,
}

impl MouseGestureState {
    pub(in crate::ui::board) fn clear_all(&mut self) {
        *self = Self::default();
    }
}

impl BoardModel {
    /// Cancel an armed project-header or index-row double-click when another pointer
    /// target intervenes. Mouse-boundary state only, never persisted.
    pub fn cancel_project_header_double_click(&mut self) {
        self.gesture.last_group_header_click = None;
        self.gesture.last_project_row_click = None;
        if let Some(prompt) = self.cleanup_prompt_mut() {
            prompt.selector.option_click = None;
        }
        if let Some(prompt) = match self.ui.modal.as_mut() {
            Some(ActiveModal::Dispatch(p)) => Some(p),
            _ => None,
        } {
            prompt.selector.option_click = None;
        }
        if let Some(prompt) = match self.ui.modal.as_mut() {
            Some(ActiveModal::LaunchCard(p)) => Some(p),
            _ => None,
        } {
            prompt.selector.option_click = None;
        }
        if let Some(ActiveModal::Sync(prompt)) = self.ui.modal.as_mut() {
            prompt.selector.option_click = None;
        }
        // The project preview's card takes clicks through the same boundary.
        if let Some(seat) = self.right_seat.as_deref_mut() {
            seat.cancel_project_header_double_click();
        }
    }

    /// Disarm every pending double-click except the one `intent` itself continues: a
    /// press on an index row, a group header or a card's option is that target's own second click.
    pub(crate) fn cancel_other_double_clicks(&mut self, intent: Option<&BoardIntent>) {
        match intent {
            Some(BoardIntent::SelectProjectRow(_) | BoardIntent::PressHomeProject(_)) => {
                self.gesture.last_group_header_click = None;
            }
            Some(BoardIntent::ClickHeader(_) | BoardIntent::PressHomeRow(_, HomePress::Header)) => {
                self.gesture.last_project_row_click = None
            }
            // The card tells one option from another itself.
            Some(BoardIntent::CleanupClickOption(_)) => {
                self.gesture.last_group_header_click = None;
                self.gesture.last_project_row_click = None;
            }
            _ => self.cancel_project_header_double_click(),
        }
    }

    /// Test hook: age every armed header double-click on both seats past the window.
    #[cfg(any(test, feature = "test-support"))]
    pub fn expire_header_double_clicks(&mut self) {
        let window = super::super::apply::ROW_DOUBLE_CLICK_WINDOW * 2;
        let age = |arm: &mut Option<(Instant, Uuid)>| {
            if let Some((at, id)) = *arm {
                *arm = Some((at.checked_sub(window).unwrap_or(at), id));
            }
        };
        age(&mut self.gesture.last_group_header_click);
        if let Some(seat) = self.right_seat.as_deref_mut() {
            age(&mut seat.gesture.last_group_header_click);
        }
    }

    /// A left press: disarm every pending double-click on both seats except the one
    /// `intent` continues on the seat it lands on (`on_right_seat`).
    pub fn disarm_double_clicks(&mut self, intent: Option<&BoardIntent>, on_right_seat: bool) {
        let (outer, right) = if on_right_seat {
            (None, intent)
        } else {
            (intent, None)
        };
        self.cancel_other_double_clicks(outer);
        if let Some(seat) = self.right_seat.as_deref_mut() {
            seat.cancel_other_double_clicks(right);
        }
    }

    /// Record a left-button press cell and drop any finished selection's highlight.
    ///
    /// The press cell is what a following drag grows the selection from; a plain
    /// click never reads it. Called for every left press, whatever the input mode. `hits` is
    /// the frame the press landed on.
    pub fn begin_mouse_press(&mut self, position: Position, hits: &QueueHitMap) {
        if self.project_right_seat_focused() {
            self.gesture.text_selection = None;
            self.input_target_mut().begin_mouse_press(position, hits);
            return;
        }
        self.gesture.anchor = Some((position.x, hits.place_of(position.y)));
        self.gesture.press = Some(position);
        self.gesture.press_scroll = Some(self.content_scroll());
        self.gesture.text_selection = None;
    }

    fn content_scroll(&self) -> usize {
        if let Some(right) = self
            .right_seat
            .as_deref()
            .filter(|_| self.project_right_seat_focused())
        {
            return right.content_scroll();
        }
        if self.focused_surface() == FocusedSurface::Task {
            self.form
                .as_ref()
                .filter(|form| form.is_task())
                .map(|form| form.notes_scroll)
                .unwrap_or(0)
        } else {
            self.list_scroll.get()
        }
    }

    fn content_relative_anchor(&self, press: Position) -> Position {
        let Some(press_scroll) = self.gesture.press_scroll else {
            return press;
        };
        let dy = self.content_scroll() as i32 - press_scroll as i32;
        let y = if dy >= 0 {
            press.y.saturating_sub(dy as u16)
        } else {
            press.y.saturating_add(dy.unsigned_abs() as u16)
        };
        Position::new(press.x, y)
    }

    /// Extend the drag selection to `position`, anchored at the press cell.
    ///
    /// Inert without a live press (a drag that starts mid-gesture, e.g. before tsk
    /// saw the press), so it can never invent an anchor.
    pub fn drag_text_selection(&mut self, position: Position) {
        if self.project_right_seat_focused() {
            self.input_target_mut().drag_text_selection(position);
            return;
        }
        if let Some(press) = self.gesture.press {
            let anchor = self.content_relative_anchor(press);
            self.gesture.text_selection = Some(TextSelection::new(anchor, position));
        }
    }

    /// Recompute the live highlight after the viewport scrolled under a held drag.
    pub fn recompute_text_selection_head(&mut self, head: Position) {
        if self.project_right_seat_focused() {
            self.input_target_mut().recompute_text_selection_head(head);
            return;
        }
        self.drag_text_selection(head);
    }

    /// Clear the press on release; the selection itself stays until copy clears it
    /// or the next press replaces it.
    pub fn end_mouse_press(&mut self) {
        if self.project_right_seat_focused() {
            self.input_target_mut().end_mouse_press();
            return;
        }
        self.gesture.press = None;
        self.gesture.press_scroll = None;
    }

    /// Drop a finished text selection highlight (after copy, Esc, or cancel).
    pub fn clear_text_selection(&mut self) {
        if self.project_right_seat_focused() {
            self.input_target_mut().clear_text_selection();
            return;
        }
        self.gesture.text_selection = None;
    }

    /// The live drag selection, if a drag is (or was) in progress.
    pub fn text_selection(&self) -> Option<TextSelection> {
        if self.project_right_seat_focused() {
            return self
                .right_seat
                .as_deref()
                .and_then(BoardModel::text_selection);
        }
        self.gesture.text_selection
    }

    /// The live drag's two ends on the frame `hits` was painted with, as column and row place:
    /// the press, then the pointer.
    pub fn selection_ends(&self, hits: &QueueHitMap) -> Option<[(u16, RowPlace); 2]> {
        if self.project_right_seat_focused() {
            return self
                .right_seat
                .as_deref()
                .and_then(|right| right.selection_ends(hits));
        }
        let head = self.gesture.text_selection?.head;
        Some([self.gesture.anchor?, (head.x, hits.place_of(head.y))])
    }

    /// The live drag's region on the frame `hits` was painted with. A press that scrolled out
    /// of view starts the region at the edge it left through.
    pub fn selection_on(&self, hits: &QueueHitMap) -> Option<TextSelection> {
        let selection = self.text_selection()?;
        let [(x, place), _] = self.selection_ends(hits)?;
        let anchor = match (place, hits.scrolled) {
            (RowPlace::Scrolled(row), Some(rows)) if row < rows.first => {
                Position::new(0, rows.area.y)
            }
            (RowPlace::Scrolled(row), Some(rows)) => {
                let below = u16::try_from(row - rows.first).unwrap_or(u16::MAX);
                if below < rows.area.height {
                    Position::new(x, rows.area.y + below)
                } else {
                    Position::new(u16::MAX, rows.area.bottom().saturating_sub(1))
                }
            }
            (RowPlace::Above(y) | RowPlace::Below(y), _) => Position::new(x, y),
            (RowPlace::Scrolled(_), None) => selection.anchor,
        };
        Some(TextSelection::new(anchor, selection.head))
    }

    /// Scroll the board list by `rows` without moving the pinned selection.
    ///
    /// Used by drag edge auto-scroll so a text drag near the viewport edge can
    /// reveal more of the deck. Clamped to the last painted max scroll.
    pub fn nudge_list_scroll(
        &self,
        direction: crate::ui::text_select::AutoScrollDirection,
        rows: u16,
    ) -> usize {
        if let Some(right) = self
            .right_seat
            .as_deref()
            .filter(|_| self.project_right_seat_focused())
        {
            return right.nudge_list_scroll(direction, rows);
        }
        use crate::ui::text_select::AutoScrollDirection;
        self.follow_list.set(false);
        let max = self.list_max_scroll.get();
        let cur = self.list_scroll.get();
        let next = match direction {
            AutoScrollDirection::Up => cur.saturating_sub(rows as usize),
            AutoScrollDirection::Down => cur.saturating_add(rows as usize).min(max),
        };
        self.list_scroll.set(next);
        cur.abs_diff(next)
    }

    /// Scroll the open task page's shared notes body by `rows` (view mode only).
    pub fn nudge_notes_scroll(
        &mut self,
        direction: crate::ui::text_select::AutoScrollDirection,
        rows: u16,
    ) -> usize {
        if self.project_right_seat_focused() {
            if let Some(right) = self.right_seat.as_deref_mut() {
                return right.nudge_notes_scroll(direction, rows);
            }
        }
        use crate::ui::text_select::AutoScrollDirection;
        let Some(form) = self.form.as_mut() else {
            return 0;
        };
        let horizon = form.notes_max_scroll.get();
        let cur = form.notes_scroll;
        form.notes_scroll = match direction {
            AutoScrollDirection::Up => form.notes_scroll.saturating_sub(rows as usize),
            AutoScrollDirection::Down => {
                form.notes_scroll.saturating_add(rows as usize).min(horizon)
            }
        };
        cur.abs_diff(form.notes_scroll)
    }

    /// Only a successfully applied row click can authorize gesture continuation.
    pub fn pending_row_double_click(&self, id: Uuid) -> bool {
        self.gesture.last_row_click.is_some_and(|(at, last)| {
            last == id && at.elapsed() <= super::super::apply::ROW_DOUBLE_CLICK_WINDOW
        })
    }

    /// Whether a header click armed a double-click that a second click may finish.
    pub fn pending_group_header_double_click(&self, id: Uuid) -> bool {
        self.gesture
            .last_group_header_click
            .is_some_and(|(at, last)| {
                last == id && at.elapsed() <= super::super::apply::ROW_DOUBLE_CLICK_WINDOW
            })
    }
}
