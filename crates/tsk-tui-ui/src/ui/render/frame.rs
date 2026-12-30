//! Full-frame queue, preview, rail, footer, and wide task-column entry points.

use ratatui_core::layout::Rect;
use ratatui_core::style::{Modifier, Style};
use ratatui_core::terminal::Frame;
use ratatui_core::text::{Line, Span};
use uuid::Uuid;

use crate::ui::edit::place_edit_cursor_at;
use crate::ui::tier::TierGeometry;
use crate::ui::{display_width, present_line, scrollbar};

use super::chrome::{
    bottom_input_slot, bottom_input_slot_geometry, idle_context_extra_rows, paint_footer,
};
use super::header_verbs::{
    controls_width, fitted_controls, paint_selector_chip, paint_selector_row,
    push_selector_controls, selector_chip_rows, selector_chip_wraps,
};
use super::list::{
    build_deferred_rows, build_list_rows, full_list_build, header_chrome_rows, paint_list_row,
    pinned_head, sticky_header_at, ListRow,
};
use super::overlays::paint_overlay;
use super::primitives::{
    bound_line, clear_area, paint_bounded_line, paint_paragraph, put_line, put_line_at,
};
use super::projects_index::paint_rule_row;
use super::row::FrameLinks;
use super::task_page::{
    paint_page_form_dropdown, paint_task_page, task_column_layout, TaskPagePaint,
};
use super::types::{
    clipped_area, local_rect, QueueFrameModel, QueueHitMap, QueueHitTarget, QueueOverlay,
    ScrolledRows,
};
use super::{style_bold, style_dim, style_plain};

/// Paint the the queue frame: selector, list, rule, status, verb bar.
///
/// Returns the hit-map recorded beside the paint, plus the list viewport offset
/// used this frame (`None` when the list was not painted).
pub fn draw_queue_frame(
    frame: &mut Frame<'_>,
    model: &QueueFrameModel<'_>,
    geo: &TierGeometry,
    surface: Rect,
) -> (QueueHitMap, Option<(usize, usize)>) {
    draw_queue_frame_impl(frame, model, geo, surface, false, true, true, None)
}

/// Paint a queue column without its navigation strip or footer. Wide project previews use this
/// to keep the right seat's board chrome inside the shared frame owned by the outer board.
pub fn draw_queue_frame_without_selector(
    frame: &mut Frame<'_>,
    model: &QueueFrameModel<'_>,
    geo: &TierGeometry,
    surface: Rect,
) -> (QueueHitMap, Option<(usize, usize)>) {
    draw_queue_frame_impl(frame, model, geo, surface, false, false, false, None)
}

/// Paint a project preview column with its project name in the selector slot.
///
/// The preview has no navigation tabs of its own, but the reserved top row still names the
/// project whose board is visible. `bold` is used for the live Rail seat and omitted for the
/// dim Split preview.
pub fn draw_project_preview_frame(
    frame: &mut Frame<'_>,
    model: &QueueFrameModel<'_>,
    geo: &TierGeometry,
    surface: Rect,
    project_name: &str,
    bold: bool,
) -> (QueueHitMap, Option<(usize, usize)>) {
    draw_queue_frame_impl(
        frame,
        model,
        geo,
        surface,
        false,
        false,
        false,
        Some((project_name, bold)),
    )
}

/// The preview column's one header row: the project name, then the same group, sort and
/// thread filter controls as a project board's selector row, right-aligned. The name
/// yields room first (down to a short stub); then controls at their defaults drop, and
/// only after them non-default ones from the left, the filter last.
fn paint_project_preview_header(
    frame: &mut Frame<'_>,
    model: &QueueFrameModel<'_>,
    geo: &TierGeometry,
    surface: Rect,
    project_name: &str,
    bold: bool,
    hits: &mut QueueHitMap,
) {
    const NAME_FLOOR: usize = 8;
    let Some(row) = geo.selector_row else {
        return;
    };
    let width = geo.row_width as usize;
    let name = format!(" {project_name} ");
    let room = width.saturating_sub(display_width(&name).min(NAME_FLOOR + 2));
    let controls = fitted_controls(model, room);
    let name_room = width
        .saturating_sub(controls_width(&controls))
        .max(NAME_FLOOR.min(width));
    let shown = present_line(&name, name_room);
    let style = if bold { style_bold() } else { style_dim() };
    let left_width = display_width(&shown);
    let mut spans = vec![Span::styled(shown, style)];
    let mut regions = Vec::new();
    push_selector_controls(&mut spans, &mut regions, controls, left_width, width);
    put_line(
        frame,
        surface,
        row,
        geo.row_width,
        &bound_line(Line::from(spans), width),
    );
    for (target, x, w) in regions {
        hits.push(target, Rect::new(x, row, w, 1));
    }
}

/// Paint the stage G rail: the board list at rail width (the done drawer and archived fold
/// as on the board), no meta column, wrapped titles with a four-cell continuation indent,
/// and every cell dimmed. The selected row paints a selection arrow beside its status glyph, without reverse video. `geo` is a footer-less column
/// geometry ([`crate::ui::tier::resolve_column`]); the shared footer paints separately.
pub fn draw_rail_frame(
    frame: &mut Frame<'_>,
    model: &QueueFrameModel<'_>,
    geo: &TierGeometry,
    surface: Rect,
) -> QueueHitMap {
    let (hits, _) = draw_queue_frame_impl(frame, model, geo, surface, true, true, true, None);
    let surface = clipped_area(surface, frame.area());
    let buffer = frame.buffer_mut();
    for y in surface.top()..surface.bottom() {
        for x in surface.left()..surface.right() {
            let cell = &mut buffer[(x, y)];
            // `set_style` can only add bits, so assign the modifier set directly: the rail
            // is dim everywhere and never bold.
            cell.modifier = cell
                .modifier
                .difference(Modifier::BOLD)
                .union(Modifier::DIM);
        }
    }
    hits
}

/// `geo` with the footer raised by as many rows as the idle context of `model` needs, and how
/// many those are. A wide footer is one row, however long a path is, except on a board linked to
/// other machines: a project there has a path on each, and all of them are to be read.
///
/// A bottom input (`input`) reserves the rows it needs by itself.
pub(crate) fn with_context_rows(
    model: &QueueFrameModel<'_>,
    geo: TierGeometry,
    input: bool,
) -> (TierGeometry, u16) {
    if input || !model.env.any() {
        return (geo, 0);
    }
    let extra = idle_context_extra_rows(model, &geo);
    let raised = |row: Option<u16>| row.map(|row| row.saturating_sub(extra));
    let geo = TierGeometry {
        rule_row: raised(geo.rule_row),
        status_row: raised(geo.status_row),
        viewport_height: geo.viewport_height.saturating_sub(extra),
        ..geo
    };
    (geo, extra)
}

/// Paint only the shared footer (rule, status, verb bar) of a wide frame across `surface`.
///
/// `model.overlay` names the surface that owns the footer this frame: a bottom input paints
/// on the status row, a modal card blanks the verb bar, and the palette's query row lands
/// here rather than inside its column. `hint` is the dim stage crumb on the status row.
/// `context_extra` are the rows [`with_context_rows`] reserved above it.
pub fn draw_queue_footer(
    frame: &mut Frame<'_>,
    model: &QueueFrameModel<'_>,
    geo: &TierGeometry,
    surface: Rect,
    hint: Option<StatusHint<'_>>,
    context_extra: u16,
) -> QueueHitMap {
    let surface = clipped_area(surface, frame.area());
    let mut hits = QueueHitMap::default();
    if geo.row_width == 0 || geo.height == 0 {
        return hits;
    }
    paint_footer(
        frame,
        model,
        geo,
        surface,
        &mut hits,
        hint,
        true,
        context_extra,
    );
    hits.translate_and_clip(surface);
    hits
}

/// Title cells available in the wide task-column header: the width past the lead (pad,
/// glyph, pad, identifier, identifier gap), the one-cell gap, and the state slot as painted
/// (trailing pad included). The builder windows the edited draft to exactly this room and
/// the painter caps at the same room, so the caret can never be truncated.
pub fn task_header_title_room(width: usize, glyph_w: usize, id_w: usize, state_w: usize) -> usize {
    let id_gap = usize::from(id_w > 0);
    let lead = 1 + glyph_w + 1 + id_w + id_gap;
    width
        .saturating_sub(lead)
        .saturating_sub(1)
        .saturating_sub(state_w)
}

/// The Home of a page that covers the header, at the right of the row above its title.
fn paint_page_home(
    frame: &mut Frame<'_>,
    surface: Rect,
    width: u16,
    label: &str,
    hits: &mut QueueHitMap,
) {
    let label = present_line(&format!(" {label} \u{25be} "), usize::from(width));
    let label_w = u16::try_from(display_width(&label)).unwrap_or(width);
    let area = Rect::new(width.saturating_sub(label_w), 0, label_w, 1);
    let line = Line::from(Span::styled(label, style_dim()));
    put_line_at(frame, surface, area, &line);
    hits.push(QueueHitTarget::NavHome, area);
}

/// Two-row header of the wide task column: `● T12 title … started · tsk` on the selector
/// row, then a full-width dash rule on the row under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskColumnHeader<'a> {
    /// Status glyph (`●`, `○`, …) restored before the identifier.
    pub glyph: &'a str,
    /// Dim `T<number>` prefix on a persisted task; drafts have none.
    pub identifier: Option<&'a str>,
    /// Task the identifier copies, for its hit region.
    pub identifier_task: Option<Uuid>,
    /// Title text (the draft, windowed, while the title is being edited).
    pub title: &'a str,
    /// Caret column inside `title` while the title editor is active.
    pub title_cursor_col: Option<u16>,
    /// Right state slot: `status · project`, `editing <field>`, or `unsaved`.
    pub state: &'a str,
    /// BOLD in the task-owned stages, DIM for the stage A preview.
    pub bold: bool,
}

/// Paint the wide task column: the title header on the selector row with a dash rule on the
/// row under it, then the task page body (or the empty-pane hint), then any modal card the
/// column hosts. The overlay in `model` is the column's own content ([`QueueOverlay::TaskPage`]
/// or [`QueueOverlay::None`] when there is no task); `header` is `None` exactly then too.
pub fn draw_task_column(
    frame: &mut Frame<'_>,
    model: &QueueFrameModel<'_>,
    geo: &TierGeometry,
    surface: Rect,
    header: Option<TaskColumnHeader<'_>>,
    modal: Option<&QueueOverlay<'_>>,
) -> QueueHitMap {
    let surface = clipped_area(surface, frame.area());
    let mut hits = QueueHitMap::default();
    let width = geo.row_width;
    if width == 0 || geo.height == 0 {
        return hits;
    }
    clear_area(frame.buffer_mut(), surface);
    let lay = task_column_layout(geo);
    let header_row = lay.title_y;
    let weight = |bold: bool| if bold { style_bold() } else { style_dim() };
    let rule_y = header_row.saturating_add(1);
    match header {
        Some(header) => {
            // Title row: glyph, identifier, title, and the right state slot. The dash rule
            // lives on the row under it, and the body starts below that.
            let state = format!("{} ", header.state);
            let state_w = display_width(&state);
            let glyph_w = display_width(header.glyph);
            let identifier = header.identifier.unwrap_or_default();
            let identifier_gap = if identifier.is_empty() { "" } else { " " };
            let lead_w =
                1 + glyph_w + 1 + display_width(identifier) + display_width(identifier_gap);
            // Chrome cap, not task text: the title yields to one gap cell and the state.
            let title_room =
                task_header_title_room(width as usize, glyph_w, display_width(identifier), state_w);
            let title = present_line(header.title, title_room);
            let title_w = display_width(&title);
            let pad_w = (width as usize).saturating_sub(lead_w + title_w + state_w);
            let spans = vec![
                Span::styled(" ".to_string(), style_plain()),
                Span::styled(header.glyph.to_string(), weight(header.bold)),
                Span::styled(" ".to_string(), weight(header.bold)),
                Span::styled(identifier.to_string(), style_dim()),
                Span::styled(identifier_gap.to_string(), weight(header.bold)),
                Span::styled(title.clone(), weight(header.bold)),
                Span::styled(" ".repeat(pad_w), style_plain()),
                Span::styled(state, style_dim()),
            ];
            put_line(
                frame,
                surface,
                header_row,
                width,
                &bound_line(Line::from(spans), width as usize),
            );
            if rule_y < lay.bottom {
                put_line(frame, surface, rule_y, width, &paint_rule_row(width));
            }
            // Same order as the single-pane page: the full-row title hit first, then the
            // `T<n>` copy hit and the copyable title cells over it. `hit_at` resolves newest
            // first, so the narrower hits must be pushed last or the title row shadows them.
            hits.push(
                QueueHitTarget::FormTitle,
                Rect::new(0, header_row, width, 1),
            );
            if let (Some(task), false) = (header.identifier_task, identifier.is_empty()) {
                hits.push(
                    QueueHitTarget::TaskNumber(task),
                    Rect::new(
                        u16::try_from(1 + glyph_w + 1).unwrap_or(u16::MAX),
                        header_row,
                        u16::try_from(display_width(identifier)).unwrap_or(u16::MAX),
                        1,
                    ),
                );
            }
            let title_x = u16::try_from(lead_w).unwrap_or(u16::MAX);
            if title_w > 0 {
                hits.push_copyable(Rect::new(
                    title_x,
                    header_row,
                    u16::try_from(title_w).unwrap_or(u16::MAX),
                    1,
                ));
            }
            if let Some(col) = header.title_cursor_col {
                place_edit_cursor_at(
                    frame,
                    local_rect(
                        surface,
                        Rect::new(title_x, header_row, width.saturating_sub(title_x), 1),
                    ),
                    0,
                    col.min(width.saturating_sub(title_x).saturating_sub(1)),
                );
            }
        }
        None => {
            put_line(
                frame,
                surface,
                header_row,
                width,
                &bound_line(
                    Line::from(Span::styled(" no task".to_string(), style_dim())),
                    width as usize,
                ),
            );
            if rule_y < lay.bottom {
                put_line(frame, surface, rule_y, width, &paint_rule_row(width));
            }
            if lay.notes_y < lay.bottom {
                put_line(
                    frame,
                    surface,
                    lay.notes_y,
                    width,
                    &paint_bounded_line("  select a task to preview it here", width, style_dim()),
                );
            }
        }
    }
    if let QueueOverlay::TaskPage {
        ref header_rows,
        ref header_identifier,
        header_identifier_task,
        ref title_cursor,
        status_word,
        ref notes_rows,
        notes_cursor,
        more_lines,
        ref step_views,
        stored_step_count,
        step_cursor,
        step_add_selected,
        step_scroll,
        step_marked,
        ref inline_step_editor,
        ref block_rows,
        block_cursor,
        ref trail_rows,
        bottom_input: _,
        ref meta,
        meta_assignee_x,
        meta_assignee_width,
        meta_base_x,
        meta_base_width,
        meta_scope_x,
        meta_scope_width,
        thread_slot_width,
        focus,
        scope_dropdown,
    } = model.overlay
    {
        let page_layout = paint_task_page(
            frame,
            geo,
            surface,
            TaskPagePaint {
                header_rows,
                header_identifier: header_identifier.as_deref(),
                header_identifier_task,
                title_cursor: *title_cursor,
                status_word,
                notes_rows,
                notes_cursor,
                more_lines,
                step_views,
                stored_step_count,
                step_cursor,
                step_add_selected,
                step_scroll,
                step_marked,
                inline_step_editor: inline_step_editor.as_ref(),
                block_rows,
                block_cursor,
                trail_rows,
                meta,
                meta_assignee_x,
                meta_assignee_width,
                meta_base_x,
                meta_base_width,
                meta_scope_x,
                meta_scope_width,
                thread_slot_width,
                focus,
                footer_input_open: bottom_input_slot(&model.overlay).is_some(),
                column: true,
            },
            &mut hits,
        );
        if let (Some(dropdown), Some(lay)) = (scope_dropdown, page_layout) {
            paint_page_form_dropdown(frame, geo, surface, dropdown, &lay, meta, &mut hits);
        }
    }
    if let Some(modal) = modal {
        paint_overlay(frame, modal, geo, surface, &mut hits);
    }
    hits.translate_and_clip(surface);
    hits
}

/// Whether this overlay paints a shared bottom input on the status row.
pub fn has_bottom_input(overlay: &QueueOverlay<'_>) -> bool {
    bottom_input_slot(overlay).is_some()
}

/// Dim right-aligned stage crumb and key hints on the wide status row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusHint<'a> {
    /// `board ▸ task` style crumb, dropped first when the row is short.
    pub crumb: Option<&'a str>,
    /// The stage keys that apply right now, dropped after the crumb.
    pub keys: &'a str,
}

#[allow(clippy::too_many_arguments)]
fn draw_queue_frame_impl(
    frame: &mut Frame<'_>,
    model: &QueueFrameModel<'_>,
    geo: &TierGeometry,
    surface: Rect,
    rail: bool,
    selector: bool,
    footer: bool,
    project_header: Option<(&str, bool)>,
) -> (QueueHitMap, Option<(usize, usize)>) {
    let surface = clipped_area(surface, frame.area());
    let input_slot_geo = bottom_input_slot_geometry(*geo, &model.overlay);
    let mut selector_geo = input_slot_geo;
    if selector
        && selector_chip_wraps(model, selector_geo.row_width)
        && selector_geo.viewport_height > 0
    {
        // A wrapped control gets one blank row between it and the tabs, then as many rows
        // as its label wraps to (a thread and an assignee may each take one).
        let rows = selector_chip_rows(model, selector_geo.row_width).len() as u16;
        let reserve = rows
            .saturating_add(1)
            .min(selector_geo.viewport_height.saturating_sub(1).max(2));
        selector_geo.viewport_top = selector_geo.viewport_top.saturating_add(reserve);
        selector_geo.viewport_height = selector_geo.viewport_height.saturating_sub(reserve);
    }
    let mut context_extra = 0;
    if footer {
        // An idle status context that wraps takes its extra rows from the list's bottom.
        let extra = idle_context_extra_rows(model, &selector_geo);
        context_extra = extra;
        selector_geo.viewport_height = selector_geo.viewport_height.saturating_sub(extra);
        selector_geo.rule_row = selector_geo.rule_row.map(|row| row.saturating_sub(extra));
        selector_geo.status_row = selector_geo.status_row.map(|row| row.saturating_sub(extra));
    }
    let geo = &selector_geo;
    let mut hits = QueueHitMap::default();
    let mut painted_list_scroll = None;
    let width = geo.row_width;
    let height = geo.height;
    if width == 0 || height == 0 {
        return (hits, None);
    }

    // Clear the surface so leftover cells never leak chrome between sizes.
    let full = local_rect(surface, Rect::new(0, 0, width, height));
    paint_paragraph(frame.buffer_mut(), full, Line::from(""), Style::default());

    // The task page owns the whole surface above the bottom chrome: the selector row stays
    // hidden while it is open (list navigation does not apply to a single-task surface).
    let page_active = matches!(model.overlay, QueueOverlay::TaskPage { .. });
    if selector {
        if let Some(row) = geo.selector_row {
            if !page_active {
                let (line, regions) = paint_selector_row(model, geo);
                put_line(frame, surface, row, width, &line);
                for (target, x, w) in regions {
                    hits.push(target, Rect::new(x, row, w, 1));
                }
                if selector_chip_wraps(model, width) {
                    let limit = geo.viewport_top.min(geo.rule_row.unwrap_or(geo.height));
                    for (index, (chip, regions)) in
                        paint_selector_chip(model, width).into_iter().enumerate()
                    {
                        let chip_row = row.saturating_add(2 + index as u16);
                        if chip_row >= limit {
                            break;
                        }
                        put_line(frame, surface, chip_row, width, &chip);
                        for (target, x, w) in regions {
                            hits.push(target, Rect::new(x, chip_row, w, 1));
                        }
                    }
                }
            }
        }
    }

    // Task pages replace the viewport entirely. Accordion detail remains inline, so its task
    // rows stay interactive in both tiers.
    let base_list_interactive = true;

    if geo.viewport_height > 0 && !page_active {
        // First pass measures overflow at the full row width; when a scrollbar is
        // needed, rebuild at the narrowed content width so wrapped titles and the
        // thumb share one consistent row count.
        // Rows are counted for the whole list but built only where the viewport lands.
        let deferred = std::cell::RefCell::new(Vec::new());
        let deferring = (!full_list_build()).then_some(&deferred);
        let links = FrameLinks::build(model.tasks);
        let (mut list_rows, mut anchor_last_idx, mut selected_idx, mut reply_caret) =
            build_list_rows(model, &links, geo, rail, deferring);
        let top = geo.viewport_top;
        let viewport_h = geo.viewport_height as usize;
        let (_, provisional_track) =
            scrollbar::split_for_scrollbar(0, top, width, geo.viewport_height, list_rows.len());
        let list_geo = if provisional_track.is_some() {
            let narrowed =
                geo.with_row_width(width.saturating_sub(scrollbar::SCROLLBAR_RESERVE_COLS));
            deferred.borrow_mut().clear();
            let rebuilt = build_list_rows(model, &links, &narrowed, rail, deferring);
            list_rows = rebuilt.0;
            anchor_last_idx = rebuilt.1;
            selected_idx = rebuilt.2;
            reply_caret = rebuilt.3;
            narrowed
        } else {
            *geo
        };
        let content_width = list_geo.row_width;
        let (_, track) =
            scrollbar::split_for_scrollbar(0, top, width, geo.viewport_height, list_rows.len());
        // Row click and scrollbar drag persist list_scroll and leave the viewport
        // where it is. Keyboard selection sets follow_list so a row that walked
        // off-screen is nudged back, without parking the peek at the bottom.
        let follow_idx = anchor_last_idx.or(selected_idx);
        let has_headers = list_rows.iter().any(ListRow::is_sticky_header);
        let min_content = if has_headers {
            viewport_h.saturating_sub(2).max(1)
        } else {
            viewport_h
        };
        let max_scroll = list_rows.len().saturating_sub(min_content);
        let mut scroll = model.list_scroll.min(max_scroll);
        // While the inline reply box owns input its caret is the pin, whatever the follow
        // flag says: typing never edits text scrolled out of view.
        if model.follow_list || reply_caret.is_some() {
            let pin = if let Some((row, _)) = reply_caret {
                Some(row)
            } else if model.detail_open.is_some() && model.detail_open == model.selection_id {
                selected_idx
            } else {
                follow_idx
            };
            if let Some(idx) = pin {
                let visible_h = viewport_h
                    .saturating_sub(header_chrome_rows(&list_rows, scroll))
                    .max(1);
                if idx < scroll {
                    scroll = idx;
                } else if idx >= scroll.saturating_add(visible_h) {
                    scroll = idx
                        .saturating_add(1)
                        .saturating_sub(min_content)
                        .min(max_scroll);
                }
            }
            // The pin keeps the selected task's tail (live line, peek) in view when it fits;
            // when the whole row cannot fit, its head (the `▸` title line) wins.
            if let (None, Some(head)) = (reply_caret, pinned_head(&list_rows, pin)) {
                scroll = scroll.min(head);
            }
        }
        let sticky = sticky_header_at(&list_rows, scroll);
        let first_is_header = list_rows.get(scroll).is_some_and(ListRow::is_sticky_header);
        let mut y = top;
        if sticky.is_some() || first_is_header {
            put_line(frame, surface, y, content_width, &Line::from(""));
            y = y.saturating_add(1);
        }
        if let Some(header_idx) = sticky {
            paint_list_row(
                frame,
                surface,
                &mut hits,
                &list_rows[header_idx],
                y,
                content_width,
                base_list_interactive,
            );
            y = y.saturating_add(1);
        }
        let content_h = viewport_h.saturating_sub((y - top) as usize);
        hits.scrolled = Some(ScrolledRows {
            area: Rect::new(0, y, width, content_h as u16),
            first: scroll,
        });
        build_deferred_rows(
            model,
            &links,
            &list_geo,
            rail,
            &mut list_rows,
            &deferred.borrow(),
            scroll..scroll.saturating_add(content_h),
        );
        for (offset, list_row) in list_rows.iter().skip(scroll).take(content_h).enumerate() {
            paint_list_row(
                frame,
                surface,
                &mut hits,
                list_row,
                y.saturating_add(offset as u16),
                content_width,
                base_list_interactive,
            );
        }
        if let Some((row, column)) = reply_caret {
            if row >= scroll && row < scroll + content_h {
                let screen_y = y.saturating_add((row - scroll) as u16);
                crate::ui::edit::place_edit_cursor(
                    frame,
                    Rect::new(
                        surface.x,
                        surface.y.saturating_add(screen_y),
                        content_width,
                        1,
                    ),
                    column,
                );
            }
        }
        if let Some(track) = track {
            let total = list_rows.len();
            scrollbar::paint(frame, local_rect(surface, track), scroll, total);
            if base_list_interactive {
                let zone = scrollbar::grab_zone(track);
                for row in 0..track.height {
                    let jump = scrollbar::click_to_offset(row, track.height, total, min_content);
                    hits.push(
                        QueueHitTarget::ListScroll(jump),
                        Rect::new(zone.x, track.y.saturating_add(row), zone.width, 1),
                    );
                }
            }
        }
        painted_list_scroll = Some((scroll, max_scroll));
    }

    if footer {
        paint_footer(
            frame,
            model,
            geo,
            surface,
            &mut hits,
            None,
            false,
            context_extra,
        );
    }

    if let Some((project_name, bold)) = project_header {
        paint_project_preview_header(frame, model, geo, surface, project_name, bold, &mut hits);
    }

    paint_overlay(frame, &model.overlay, geo, surface, &mut hits);
    // A page has no header, and whose board it is of has to be seen all the same: what is approved
    // or saved there goes to that Home alone. The row above the title is empty anyway.
    if let (true, Some(home)) = (page_active, model.nav.home.as_ref()) {
        paint_page_home(frame, surface, width, &home.label, &mut hits);
    }
    hits.translate_and_clip(surface);

    (hits, painted_list_scroll)
}
