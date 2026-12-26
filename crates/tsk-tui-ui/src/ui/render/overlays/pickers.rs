//! Scope/list dropdown and after-dependency picker overlays.

use ratatui_core::layout::Rect;
use ratatui_core::terminal::Frame;
use ratatui_core::text::{Line, Span};

use crate::ui::edit::place_edit_cursor_at;
use crate::ui::tier::{Tier, TierGeometry};
use crate::ui::{display_width, scrollbar};

use super::super::primitives::{paint_bounded_line, put_line_at};
use super::super::types::{local_rect, PickerTabsPaint, QueueHitMap, QueueHitTarget, VerbEntry};
use super::super::{style_bold, style_dim, style_plain, style_reverse};
use super::modal::{
    modal_card_width, modal_chrome_rows, paint_modal_card, project_picker_footer,
    titled_with_scroll_marker, ModalCardSpec, FILTER_PICKER_FOOTER, SCOPE_FOOTER,
};

/// What one scope dropdown paints.
pub(super) struct ScopeDropdownPaint<'a> {
    pub(super) options: &'a [String],
    pub(super) selected: usize,
    pub(super) tabs: Option<PickerTabsPaint>,
    pub(super) title_override: Option<&'a str>,
    pub(super) query: Option<&'a str>,
    pub(super) legend: Option<&'static [VerbEntry<'static>]>,
    /// The project title editor on the highlighted row: its draft and cursor.
    pub(super) editing: Option<(&'a str, usize)>,
}

/// One tab of a picker: its label, whether it is the one that shows, and its click target.
type TabCell = (String, bool, QueueHitTarget);

fn picker_tabs(tabs: PickerTabsPaint) -> Vec<TabCell> {
    match tabs {
        PickerTabsPaint::Project {
            archived_active,
            archived_count,
            ..
        } => vec![
            (
                " projects ".to_string(),
                !archived_active,
                QueueHitTarget::PickerTab(crate::ui::board::PickerTab::Main),
            ),
            (
                format!(" archived ({archived_count}) "),
                archived_active,
                QueueHitTarget::PickerTab(crate::ui::board::PickerTab::Archived),
            ),
        ],
        PickerTabsPaint::Filter { tabs, active } => tabs
            .iter()
            .map(|tab| {
                (
                    format!(" {} ", tab.word()),
                    *tab == active,
                    QueueHitTarget::ListPickerTab(*tab),
                )
            })
            .collect(),
    }
}

/// `cells` over as many lines as they need at `width`, each tab whole.
fn tab_lines(cells: Vec<TabCell>, width: usize) -> Vec<Vec<TabCell>> {
    let mut lines: Vec<Vec<TabCell>> = Vec::new();
    let mut used = 0;
    for cell in cells {
        let cell_width = display_width(&cell.0);
        match lines.last_mut() {
            Some(line) if used + 1 + cell_width <= width => {
                used += 1 + cell_width;
                line.push(cell);
            }
            _ => {
                used = cell_width;
                lines.push(vec![cell]);
            }
        }
    }
    lines
}

/// The board's `P` project-scope picker: a centered modal card, not the chip-anchored
/// dropdown this used to paint. [`paint_page_form_dropdown`] (the task-page form's own
/// scope control) is a separate, unrelated painter and keeps its chip-anchored panel.
pub(super) fn paint_scope_dropdown(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    paint: ScopeDropdownPaint<'_>,
    hits: &mut QueueHitMap,
) {
    let ScopeDropdownPaint {
        options,
        selected,
        tabs,
        title_override,
        query,
        legend,
        editing,
    } = paint;
    if geo.row_width == 0 || (tabs.is_none() && title_override.is_none() && options.is_empty()) {
        return;
    }
    // Search owns a visible menu even when nothing matches, so its query can be
    // corrected or dismissed. Archived lists also retain their empty-state row.
    let empty_state = options.is_empty();
    // Help/project-scope have nothing worth preserving underneath (no query row like the
    // palette), so the full frame is the ceiling: a narrow compact terminal gets every row
    // the border+footer would otherwise leave idle.
    let bounds = Rect::new(0, 0, geo.row_width, geo.height);
    // Derived from the same chrome math `paint_modal_card` itself uses (see the palette's
    // identical comment) so the window this picks always matches what actually paints.
    let capacity = bounds
        .height
        .saturating_sub(modal_chrome_rows(geo.tier, true));
    // The tabs wrap where the card is too narrow for them, as the card below measures itself.
    let tabs_width = tabs.map_or(0, |tabs| {
        let cells = picker_tabs(tabs);
        cells
            .iter()
            .map(|(label, ..)| display_width(label))
            .sum::<usize>()
            + cells.len().saturating_sub(1)
    });
    let pad: u16 = if geo.tier == Tier::Compact { 0 } else { 1 };
    let tabs_rows = match tabs {
        Some(tabs @ PickerTabsPaint::Filter { .. }) => {
            let width = modal_card_width(geo, bounds, tabs_width.min(u16::MAX as usize) as u16);
            tab_lines(
                picker_tabs(tabs),
                width.saturating_sub(2 + 2 * pad) as usize,
            )
            .len()
        }
        Some(PickerTabsPaint::Project { .. }) => 1,
        None => 0,
    };
    // The tab row and the dim rule under it (AC-37) share the card's content area with
    // the list, so both come off the capacity or the last row is clipped.
    let list_capacity =
        (capacity.max(1) as usize).saturating_sub(tabs_rows + usize::from(tabs.is_some()));
    let max_n = if geo.tier == Tier::Compact {
        list_capacity.max(1)
    } else {
        options.len().min(12).min(list_capacity.max(1))
    };
    let rows = if empty_state {
        1
    } else {
        max_n.min(options.len())
    };
    let selected = selected.min(options.len().saturating_sub(1));
    let scroll = if selected < rows {
        0
    } else {
        (selected + 1 - rows).min(options.len() - rows)
    };
    let above = scroll > 0;
    let below = scroll + rows < options.len();
    let sort_label;
    let project_footer;
    let legend = match (legend, tabs) {
        (Some(legend), _) => legend,
        // Every tabbed filter and view picker takes the same keys, so one legend.
        (None, Some(PickerTabsPaint::Filter { .. })) => FILTER_PICKER_FOOTER,
        (
            None,
            Some(PickerTabsPaint::Project {
                archived_active,
                sort,
                ..
            }),
        ) => {
            sort_label = format!("sort: {sort}");
            project_footer = project_picker_footer(archived_active, &sort_label);
            &project_footer
        }
        (None, None) => SCOPE_FOOTER,
    };
    let default_title = "project";
    let base_title = title_override.unwrap_or(default_title);
    let title = match query {
        Some(query) if !query.is_empty() => {
            titled_with_scroll_marker(&format!("{base_title}: {query}"), above, below)
        }
        _ => titled_with_scroll_marker(base_title, above, below),
    };

    let content = paint_modal_card(
        frame,
        geo,
        surface,
        bounds,
        ModalCardSpec {
            title: &title,
            content_rows: (rows + tabs_rows + usize::from(tabs.is_some())) as u16,
            // The project picker widens to hold its whole footer, sort included, while the
            // frame has room; a narrower frame sheds footer entries instead. It is measured
            // with the longest order, so `s` never resizes the card.
            min_content_width: if matches!(tabs, Some(PickerTabsPaint::Project { .. })) {
                let widest = crate::ui::queue::ProjectSort::ALL
                    .iter()
                    .map(|sort| display_width(sort.label()))
                    .max()
                    .unwrap_or(0);
                let cells: usize = legend
                    .iter()
                    .map(|entry| {
                        let label = if entry.key == "s" {
                            widest + display_width("sort: ")
                        } else {
                            display_width(entry.label)
                        };
                        display_width(entry.key) + 1 + label
                    })
                    .sum::<usize>()
                    + 3 * legend.len().saturating_sub(1);
                cells.min(u16::MAX as usize) as u16
            } else if title_override.is_some() {
                options
                    .iter()
                    .map(|option| display_width(option) + 2)
                    .max()
                    .unwrap_or(0)
                    // A filter's tab row takes one line while the frame has the room.
                    .max(tabs_width)
                    .min(u16::MAX as usize) as u16
            } else {
                0
            },
            legend,
            dismiss: None,
            legend_hits: None,
        },
        hits,
    );
    if content.width == 0 || content.height == 0 {
        return;
    }
    // The picker's tab row (`projects · archived (n)`, `threads · @assignees`, or the desk
    // filter's `threads · projects · @assignees`), active bold, inactive dim.
    if let Some(tabs) = tabs {
        let y = content.y;
        for (line, cells) in tab_lines(picker_tabs(tabs), content.width as usize)
            .into_iter()
            .enumerate()
        {
            let y = y.saturating_add(line as u16);
            let mut spans = Vec::new();
            let mut x = content.x;
            for (index, (label, active, hit)) in cells.into_iter().enumerate() {
                if index > 0 {
                    spans.push(Span::styled("·".to_string(), style_dim()));
                    x = x.saturating_add(1);
                }
                let width = display_width(&label) as u16;
                hits.push(hit, Rect::new(x, y, width, 1));
                x = x.saturating_add(width);
                spans.push(Span::styled(
                    label,
                    if active { style_bold() } else { style_dim() },
                ));
            }
            put_line_at(
                frame,
                surface,
                Rect::new(content.x, y, content.width, 1),
                &Line::from(spans),
            );
        }
    }
    // AC-37: a dim rule row sits directly under the picker's tabs row, like the
    // board's rule under its tabs.
    let rule_rows = usize::from(tabs.is_some());
    if tabs.is_some() {
        let y = content.y.saturating_add(tabs_rows as u16);
        let rule = "\u{2500}".repeat(content.width as usize);
        put_line_at(
            frame,
            surface,
            Rect::new(content.x, y, content.width, 1),
            &Line::from(Span::styled(rule, style_dim())),
        );
    }
    if empty_state {
        let y = content.y.saturating_add((tabs_rows + rule_rows) as u16);
        put_line_at(
            frame,
            surface,
            Rect::new(content.x, y, content.width, 1),
            &paint_bounded_line(
                if matches!(tabs, Some(PickerTabsPaint::Project { .. })) {
                    "  no archived projects"
                } else {
                    "  no matching options"
                },
                content.width,
                style_dim(),
            ),
        );
        return;
    }
    let paintable = rows.min((content.height as usize).saturating_sub(tabs_rows + rule_rows));
    for (j, opt) in options.iter().enumerate().skip(scroll).take(paintable) {
        let y = content
            .y
            .saturating_add((tabs_rows + rule_rows) as u16)
            .saturating_add((j - scroll) as u16);
        let marker = if j == selected { "▸ " } else { "  " };
        let rect = Rect::new(content.x, y, content.width, 1);
        if let Some((draft, cursor)) = editing.filter(|_| j == selected) {
            // The highlighted row is the title editor: the draft windowed round its cursor,
            // with the terminal's own cursor in it.
            let marker_w = display_width(marker);
            let room = (content.width as usize).saturating_sub(marker_w).max(1);
            let buffer = crate::ui::edit::EditBuffer::new(draft, cursor);
            let (window, column) = crate::ui::edit::escaped_line_window(&buffer, room);
            put_line_at(
                frame,
                surface,
                rect,
                &paint_bounded_line(&format!("{marker}{window}"), content.width, style_bold()),
            );
            crate::ui::edit::place_edit_cursor(
                frame,
                Rect::new(
                    surface.x.saturating_add(rect.x),
                    surface.y.saturating_add(rect.y),
                    rect.width,
                    1,
                ),
                (marker_w as u16).saturating_add(column),
            );
            continue;
        }
        let text = format!("{marker}{opt}");
        let style = if j == selected {
            style_reverse()
        } else {
            style_plain()
        };
        put_line_at(
            frame,
            surface,
            rect,
            &paint_bounded_line(&text, content.width, style),
        );
        // `j` remains the source index after windowing, so a click selects the same option
        // Up/Down plus Enter would confirm rather than its position within this paint slice.
        // Every searchable list picker names itself; only the project picker does not.
        if title_override.is_some() {
            hits.push(QueueHitTarget::ListPickerOption(j), rect);
        } else {
            hits.push(QueueHitTarget::ProjectOption(j), rect);
        }
        hits.push_copyable(rect);
    }
}

/// What the task picker paints: its rows are the pinned tasks followed by the matches, in
/// the model's visible order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AfterPickerPaint<'a> {
    /// `T5 runs after`.
    pub title: &'a str,
    pub query: &'a str,
    pub rows: &'a [String],
    /// How many leading rows are pinned tasks.
    pub pinned_rows: usize,
    pub selected: usize,
}

/// The task picker's legend.
const AFTER_PICKER_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "enter",
        label: "pin",
        shed: 0,
    },
    VerbEntry {
        key: "ctrl+x",
        label: "clear",
        shed: 1,
    },
    VerbEntry {
        key: "shift+enter",
        label: "save",
        shed: 0,
    },
];

/// The match window keeps this many rows whatever the match count, so the card holds one
/// size while the query changes.
const AFTER_PICKER_MATCH_ROWS: usize = 8;

/// The task picker card: the query row, the pinned block, then a fixed-height match window
/// with a scroll bar when the matches overflow it. Long rows wrap inside the card, never
/// clipped. Every painted line is a `ListPickerOption` hit for its row, in visible order.
pub(super) fn paint_after_picker(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    picker: &AfterPickerPaint<'_>,
    hits: &mut QueueHitMap,
) {
    if geo.row_width == 0 || geo.height == 0 {
        return;
    }
    let bounds = Rect::new(0, 0, geo.row_width, geo.height);
    let capacity = bounds
        .height
        .saturating_sub(modal_chrome_rows(geo.tier, true)) as usize;
    // The query row and the two rules around the pinned block.
    let fixed = 3;
    let avail = capacity.saturating_sub(fixed).max(2);
    // The same content width `paint_modal_card` carves out below.
    let pad: u16 = if geo.tier == Tier::Compact { 0 } else { 1 };
    let width = modal_card_width(geo, bounds, 0).saturating_sub(2 + 2 * pad) as usize;
    let pinned_rows = picker.pinned_rows.min(picker.rows.len());
    let selected = picker.selected.min(picker.rows.len().saturating_sub(1));
    // A row's wrapped lines; the first two cells carry the `▸ ` marker, and a pinned row's
    // continuation lines indent under its text, past the `✓ `.
    let wrap = |index: usize, row_width: usize| -> Vec<String> {
        let label = &picker.rows[index];
        let (tick, text) = match label.strip_prefix("✓ ") {
            Some(text) => ("✓ ", text),
            None => ("", label.as_str()),
        };
        let indent = if tick.is_empty() { "" } else { "  " };
        let room = row_width.saturating_sub(2 + display_width(tick)).max(1);
        let mut lines: Vec<String> = crate::ui::edit::wrap_text_lines(text, room)
            .into_iter()
            .enumerate()
            .map(|(part, row)| {
                let lead = if part == 0 { tick } else { indent };
                format!("{lead}{}", row)
            })
            .collect();
        if lines.is_empty() {
            lines.push(tick.to_string());
        }
        lines
    };
    let pinned: Vec<Vec<String>> = (0..pinned_rows).map(|index| wrap(index, width)).collect();
    // Nothing pinned still shows one row, saying so.
    let pinned_total = pinned.iter().map(Vec::len).sum::<usize>().max(1);
    let match_window = AFTER_PICKER_MATCH_ROWS
        .min(avail.saturating_sub(pinned_total.min(avail - 1)))
        .max(1);
    let pinned_shown = pinned_total.min(avail.saturating_sub(match_window)).max(1);
    let match_rows = pinned_rows..picker.rows.len();
    let mut matches: Vec<Vec<String>> =
        match_rows.clone().map(|index| wrap(index, width)).collect();
    let mut match_total: usize = matches.iter().map(Vec::len).sum();
    let overflow = scrollbar::needs_scrollbar(match_total, match_window);
    let match_width = if overflow {
        width.saturating_sub(usize::from(scrollbar::SCROLLBAR_RESERVE_COLS))
    } else {
        width
    };
    if overflow {
        matches = match_rows.map(|index| wrap(index, match_width)).collect();
        match_total = matches.iter().map(Vec::len).sum();
    }
    let pinned_start = after_window_start(
        &pinned.iter().map(Vec::len).collect::<Vec<_>>(),
        (selected < pinned_rows).then_some(selected),
        pinned_shown,
    );
    let match_counts: Vec<usize> = matches.iter().map(Vec::len).collect();
    let match_start = after_window_start(
        &match_counts,
        selected.checked_sub(pinned_rows),
        match_window,
    );

    let content = paint_modal_card(
        frame,
        geo,
        surface,
        bounds,
        ModalCardSpec {
            title: picker.title,
            content_rows: (fixed + pinned_shown + match_window) as u16,
            min_content_width: 0,
            legend: AFTER_PICKER_FOOTER,
            dismiss: None,
            legend_hits: None,
        },
        hits,
    );
    if content.width == 0 || content.height == 0 {
        return;
    }
    let width = content.width;
    let row_rect = |offset: usize| Rect::new(content.x, content.y + offset as u16, width, 1);
    let fits = |offset: usize| offset < content.height as usize;

    // `> query` with the caret after it; an empty query says what to type.
    let query_line = if picker.query.is_empty() {
        Line::from(vec![
            Span::styled("> ".to_string(), style_bold()),
            Span::styled("type a number or words".to_string(), style_dim()),
        ])
    } else {
        paint_bounded_line(&format!("> {}", picker.query), width, style_bold())
    };
    put_line_at(frame, surface, row_rect(0), &query_line);
    let caret = 2 + display_width(picker.query);
    place_edit_cursor_at(
        frame,
        local_rect(surface, row_rect(0)),
        0,
        u16::try_from(caret).unwrap_or(u16::MAX),
    );

    let rule = |frame: &mut Frame<'_>, offset: usize| {
        if fits(offset) {
            put_line_at(
                frame,
                surface,
                row_rect(offset),
                &Line::from(Span::styled("─".repeat(width as usize), style_dim())),
            );
        }
    };
    rule(frame, 1);
    let mut offset = 2usize;

    // Paint rows from `start` into `window` lines at `top`, each line a hit for its row.
    let mut paint_rows = |frame: &mut Frame<'_>,
                          top: usize,
                          window: usize,
                          first_index: usize,
                          rows: &[Vec<String>],
                          start: usize,
                          text_width: u16| {
        let mut line = 0usize;
        for (slot, lines) in rows.iter().enumerate().skip(start) {
            let index = first_index + slot;
            let is_selected = index == selected;
            let style = if is_selected {
                style_reverse()
            } else {
                style_plain()
            };
            for (part, text) in lines.iter().enumerate() {
                if line >= window || !fits(top + line) {
                    return;
                }
                let marker = match (part, is_selected) {
                    (0, true) => "▸ ",
                    _ => "  ",
                };
                let rect = Rect::new(content.x, content.y + (top + line) as u16, text_width, 1);
                put_line_at(
                    frame,
                    surface,
                    rect,
                    &paint_bounded_line(&format!("{marker}{text}"), text_width, style),
                );
                hits.push(QueueHitTarget::ListPickerOption(index), rect);
                hits.push_copyable(rect);
                line += 1;
            }
        }
    };
    if pinned_rows == 0 {
        if fits(offset) {
            put_line_at(
                frame,
                surface,
                row_rect(offset),
                &paint_bounded_line("  nothing selected", width, style_dim()),
            );
        }
    } else {
        paint_rows(frame, offset, pinned_shown, 0, &pinned, pinned_start, width);
    }
    offset += pinned_shown;
    rule(frame, offset);
    offset += 1;

    if matches.is_empty() && !picker.query.trim().is_empty() && fits(offset) {
        put_line_at(
            frame,
            surface,
            row_rect(offset),
            &paint_bounded_line("  no matching tasks", width, style_dim()),
        );
    }
    paint_rows(
        frame,
        offset,
        match_window,
        pinned_rows,
        &matches,
        match_start,
        u16::try_from(match_width).unwrap_or(width),
    );
    if overflow {
        let shown = match_window.min((content.height as usize).saturating_sub(offset));
        let track = Rect::new(
            content.x + width.saturating_sub(1),
            content.y + offset as u16,
            1,
            shown as u16,
        );
        let scroll = match_counts[..match_start].iter().sum();
        scrollbar::paint(frame, local_rect(surface, track), scroll, match_total);
    }
}

/// The first row a task-picker window paints so the `selected` row's lines all fit in
/// `window` lines below it; `counts` are each row's wrapped line counts.
fn after_window_start(counts: &[usize], selected: Option<usize>, window: usize) -> usize {
    let Some(selected) = selected.filter(|index| *index < counts.len()) else {
        return 0;
    };
    let mut start = 0;
    while start < selected && counts[start..=selected].iter().sum::<usize>() > window {
        start += 1;
    }
    start
}
