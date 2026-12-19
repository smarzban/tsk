//! Ephemeral pointer-gesture and double-click tracking state.

use std::path::PathBuf;
use std::time::Instant;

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
