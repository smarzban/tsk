use crate::domain::DomainState;
use crate::ui::board::{BoardInputMode, BoardModel};
use crate::ui::text_select::{copy_to_clipboard, selection_text};
use ratatui_core::layout::{Position, Rect};
use std::time::Duration;

/// Copy a finished drag selection from the last painted frame to the clipboard.
///
/// Only cells the painters declared copyable are taken, so scrollbars, borders,
/// and other chrome never reach the clipboard. A selection with no text (a bare
/// click, or a drag over blank cells) copies nothing. Success flashes a short
/// ephemeral status that clears itself; the highlight drops so it does not stick.
pub(in crate::app) fn copy_drag_selection(
    model: &mut BoardModel,
    frame_rows: &[String],
    copyable: &[Rect],
    captured_before: &[String],
    captured_after: &[String],
    origin: Option<&str>,
    clipboard: &mut dyn FnMut(&str) -> bool,
) {
    let Some(selection) = model.text_selection() else {
        return;
    };
    let live = selection_text(frame_rows, copyable, &selection);
    let from_origin = selection.anchor.y <= selection.head.y;
    let Some(text) = crate::ui::text_select::compose_selection_copy(
        captured_before,
        live,
        captured_after,
        origin,
        from_origin,
    ) else {
        model.clear_text_selection();
        return;
    };
    if clipboard(&text) {
        model.set_ephemeral_message("copied", Duration::from_secs(2));
    } else {
        model.set_ephemeral_message("copy failed", Duration::from_secs(2));
    }
    model.clear_text_selection();
}

pub(in crate::app) fn clamp_position_to_area(position: Position, area: Rect) -> Position {
    if area.is_empty() {
        return position;
    }
    Position::new(
        position
            .x
            .clamp(area.x, area.x.saturating_add(area.width).saturating_sub(1)),
        position
            .y
            .clamp(area.y, area.y.saturating_add(area.height).saturating_sub(1)),
    )
}

/// Content rect that edge auto-scroll watches during a text drag.
pub fn drag_content_area(model: &BoardModel, area: Rect) -> Rect {
    let responsive = model.responsive_geometry(area);
    let right_seat = model.project_right_seat_focused();
    let task_focus = model.input_focused_surface() == crate::ui::tier::FocusedSurface::Task;
    let surface = if right_seat || task_focus {
        responsive.task_content()
    } else {
        responsive.board
    };
    // Only chrome row positions shape this drag viewport; they depend on the live
    // content height, not the renderer's standard/compact density decision.
    let geo = crate::ui::tier::resolve(surface.width, surface.height);
    if task_focus {
        // Approximate the shared notes/steps viewport: below the two-row header, above
        // the rule. Exact step halving is unnecessary for edge detection.
        let top = surface.y.saturating_add(geo.viewport_top).saturating_add(1);
        let bottom = surface
            .y
            .saturating_add(geo.rule_row.unwrap_or(geo.height.saturating_sub(2)));
        Rect::new(surface.x, top, surface.width, bottom.saturating_sub(top))
    } else {
        Rect::new(
            surface.x,
            surface.y.saturating_add(geo.viewport_top),
            surface.width,
            geo.viewport_height,
        )
    }
}

/// One idle tick of edge auto-scroll while a text drag sits near the content edge.
pub fn tick_drag_autoscroll(
    model: &mut BoardModel,
    gesture: &mut crate::ui::text_select::DragSelectGesture,
    auto: crate::ui::text_select::DragAutoScrollState,
    frame_rows: &[String],
    copyable: &[Rect],
    content: Rect,
) {
    let delta = match model.input_focused_surface() {
        crate::ui::tier::FocusedSurface::Task
            if matches!(
                model.input_mode(),
                BoardInputMode::TaskPage | BoardInputMode::EditStep
            ) =>
        {
            model.nudge_notes_scroll(auto.direction, auto.speed)
        }
        crate::ui::tier::FocusedSurface::Board
            if matches!(
                model.input_mode(),
                BoardInputMode::Normal | BoardInputMode::TaskPage
            ) =>
        {
            model.nudge_list_scroll(auto.direction, auto.speed)
        }
        _ => 0,
    };
    if delta == 0 {
        return;
    }
    if let Some(selection) = model.text_selection() {
        gesture.capture_leaving_rows(
            frame_rows,
            copyable,
            selection,
            content,
            auto.direction,
            delta,
        );
    }
    if let Some(y) = gesture.last_drag_row() {
        let x = model.text_selection().map(|s| s.head.x).unwrap_or(0);
        model.recompute_text_selection_head(ratatui_core::layout::Position::new(x, y));
    }
}

/// Copy a visible task identifier without changing selection, page state, or persistence.
pub(in crate::app) fn copy_task_number(
    domain: &DomainState,
    model: &mut BoardModel,
    id: uuid::Uuid,
) {
    copy_task_number_with(domain, model, id, copy_to_clipboard);
}

pub(in crate::app) fn copy_task_number_with(
    domain: &DomainState,
    model: &mut BoardModel,
    id: uuid::Uuid,
    copy: impl FnOnce(&str) -> bool,
) {
    let Some(identifier) = domain.get(id).and_then(|task| task.board_identifier()) else {
        return;
    };
    let message = if copy(&identifier) {
        format!("copy sent: {identifier}")
    } else {
        "copy failed".to_string()
    };
    model.set_ephemeral_message(message, Duration::from_secs(2));
}
