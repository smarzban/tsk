use crate::domain::DomainState;
use crate::ui::board::{BoardInputMode, BoardModel};
use crate::ui::render::QueueHitMap;
use crate::ui::text_select::{copy_to_clipboard, DragAutoScrollState, DragSelectGesture};
use ratatui_core::layout::{Position, Rect};
use std::time::Duration;

/// Copy a finished drag selection from the painted frames to the clipboard.
///
/// Only cells the painters declared copyable are taken, so scrollbars, borders,
/// and other chrome never reach the clipboard. A selection with no text (a bare
/// click, or a drag over blank cells) copies nothing. Success flashes a short
/// ephemeral status that clears itself; the highlight drops so it does not stick.
pub(in crate::app) fn copy_drag_selection(
    model: &mut BoardModel,
    gesture: &DragSelectGesture,
    hits: &QueueHitMap,
    clipboard: &mut dyn FnMut(&str) -> bool,
) {
    let Some(ends) = model.selection_ends(hits) else {
        return;
    };
    let text = gesture.copied_text(ends, hits);
    model.clear_text_selection();
    let Some(text) = text else {
        return;
    };
    if clipboard(&text) {
        model.set_ephemeral_message("copied", Duration::from_secs(2));
    } else {
        model.set_ephemeral_message("copy failed", Duration::from_secs(2));
    }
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

/// One idle tick of edge auto-scroll while a text drag sits near the content edge. The rows it
/// scrolls away were kept when they were painted ([`DragSelectGesture::record_frame`]).
pub fn tick_drag_autoscroll(
    model: &mut BoardModel,
    gesture: &DragSelectGesture,
    auto: DragAutoScrollState,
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
    if let Some(y) = gesture.last_drag_row() {
        let x = model.text_selection().map(|s| s.head.x).unwrap_or(0);
        model.recompute_text_selection_head(Position::new(x, y));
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

/// Copy all that was typed on a board that closed. The card stays: a terminal never says whether it
/// took a copy.
pub(in crate::app) fn copy_typed_text(model: &mut BoardModel) {
    let Some(card) = model.typed_card() else {
        return;
    };
    let message = match copy_to_clipboard(&card.text.plain()) {
        true => "copy sent",
        false => "copy failed",
    };
    model.set_ephemeral_message(message.to_string(), Duration::from_secs(2));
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
    // Another Home may have the same number, so from the list of all of them it says whose it is.
    let identifier = match model.home_name().filter(|_| model.is_on_all()) {
        Some(home) => format!("{home}:{identifier}"),
        None => identifier,
    };
    let message = if copy(&identifier) {
        format!("copy sent: {identifier}")
    } else {
        "copy failed".to_string()
    };
    model.set_ephemeral_message(message, Duration::from_secs(2));
}
