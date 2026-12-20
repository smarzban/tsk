//! Shared centered modal card frame, command palette, and help overlay.

use ratatui_core::layout::Rect;
use ratatui_core::terminal::Frame;
use ratatui_core::text::{Line, Span};

use crate::ui::edit::{escaped_line_window, place_edit_cursor, EditBuffer};
use crate::ui::tier::{Tier, TierGeometry};
use crate::ui::{display_width, present_line};

use super::super::header_verbs::{fit_verbs, paint_fitted_verbs};
use super::super::primitives::{bound_line, clear_area, paint_bounded_line, put_line, put_line_at};
use super::super::projects_index::paint_rule_row;
use super::super::types::{local_rect, PaletteCommandRow, QueueHitMap, QueueHitTarget, VerbEntry};
use super::super::{style_bold, style_dim, style_plain, style_reverse};

/// Shared centered mono modal card for `P` / `?` / `:` (help / command palette / project
/// scope): a bordered box with the title and `[x]` close control integrated into the top
/// border, an optional footer rule + dim key legend, and the board still visible behind
/// it (only the card's own rect is cleared and repainted).
///
/// `bounds` is the region the card may center within -- a caller with nothing worth
/// preserving underneath (Help, project-scope) passes the full frame; the palette passes
/// a shorter band so its own query row (painted separately, on the status row) stays
/// clear. Compact tier drops the blank padding row/column around the content but always
/// keeps the border and footer; the card otherwise sizes itself to `content_rows`,
/// clamped to what `bounds` can hold.
///
/// Hits are pushed in this order -- later pushes win under `hit_at`'s reverse search --
/// so a caller's own body hits (and `push_copyable` calls) painted after this returns
/// correctly shadow the blanket chrome below for their own rects:
/// 1. A full-frame `dismiss` hit (when given), so a click anywhere on the board behind
///    the card resolves to it unless something more specific shadows it.
/// 2. A blanket `ModalChrome` hit over the whole card, so every cell defaults to inert.
/// 3. `ModalClose` on the `[x]` control.
///
/// Per-call content for [`paint_modal_card`]: everything that varies between Help /
/// Palette / project-scope beyond the shared `frame` / `geo` / `bounds` / `hits` plumbing.
pub(super) struct ModalCardSpec<'a> {
    pub(super) title: &'a str,
    pub(super) content_rows: u16,
    /// Let searchable options use spare outer margins before clipping their names.
    pub(super) min_content_width: u16,
    pub(super) legend: &'a [VerbEntry<'a>],
    /// A full-frame dismiss hit to push first, before the card's own chrome (see below).
    pub(super) dismiss: Option<QueueHitTarget>,
    /// Per-entry hit targets for the footer legend, for cards whose choices live there
    /// (the launch card, AC-22). `None` leaves the legend inert, as every other card.
    pub(super) legend_hits: Option<fn(usize) -> QueueHitTarget>,
}

/// Fixed row overhead a [`paint_modal_card`] with a footer legend (or not) spends on its
/// own chrome -- border top+bottom, the footer's rule+legend rows when it has one, and
/// blank vertical padding outside `Tier::Compact`. Callers that need to know how many
/// body rows will actually be visible *before* the card paints (e.g. to decide whether a
/// title needs a `▼` scroll marker) go through this, so that decision can never drift
/// from what the card itself later carves out of `bounds`.
pub(super) fn modal_chrome_rows(tier: Tier, has_footer: bool) -> u16 {
    let pad: u16 = if tier == Tier::Compact { 0 } else { 1 };
    let footer_rows: u16 = if has_footer { 2 } else { 0 };
    2 + footer_rows + 2 * pad
}

pub(super) fn modal_card_width(geo: &TierGeometry, bounds: Rect, min_content_width: u16) -> u16 {
    let pad: u16 = if geo.tier == Tier::Compact { 0 } else { 1 };
    bounds
        .width
        .saturating_sub(4)
        .clamp(1, 62)
        .max(min_content_width.saturating_add(2 + 2 * pad))
        .min(bounds.width)
}

/// Returns the content `Rect` the caller paints its body into (zero-area when nothing
/// fits, e.g. a zero-sized frame).
pub(super) fn paint_modal_card(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    bounds: Rect,
    spec: ModalCardSpec<'_>,
    hits: &mut QueueHitMap,
) -> Rect {
    let ModalCardSpec {
        title,
        content_rows,
        min_content_width,
        legend,
        dismiss,
        legend_hits,
    } = spec;
    if geo.row_width == 0 || geo.height == 0 || bounds.width == 0 || bounds.height == 0 {
        return Rect::default();
    }
    if let Some(target) = dismiss {
        hits.push(target, Rect::new(0, 0, geo.row_width, geo.height));
    }

    // Blank inset around the content, shed on both axes in compact so its scarce cells
    // go to actual body text instead of decorative breathing room.
    let pad: u16 = if geo.tier == Tier::Compact { 0 } else { 1 };
    let card_w = modal_card_width(geo, bounds, min_content_width);
    let chrome_rows = modal_chrome_rows(geo.tier, !legend.is_empty());
    let shown_content = content_rows.min(bounds.height.saturating_sub(chrome_rows));
    let card_h = (chrome_rows + shown_content).min(bounds.height).max(1);
    let x0 = bounds.x + bounds.width.saturating_sub(card_w) / 2;
    let y0 = bounds.y + bounds.height.saturating_sub(card_h) / 2;
    let area = Rect::new(x0, y0, card_w, card_h);

    clear_area(frame.buffer_mut(), local_rect(surface, area));
    hits.push(QueueHitTarget::ModalChrome, area);

    let (top_line, close_x) = modal_title_border_row(title, card_w);
    paint_row_in(frame, surface, area, 0, top_line);
    if close_x < card_w {
        let close_w = 3.min(card_w.saturating_sub(close_x));
        hits.push(
            QueueHitTarget::ModalClose,
            Rect::new(x0 + close_x, y0, close_w, 1),
        );
    }

    let bottom_offset = card_h.saturating_sub(1);
    if bottom_offset > 0 {
        paint_row_in(
            frame,
            surface,
            area,
            bottom_offset,
            modal_plain_border_row('└', '─', '┘', card_w),
        );
    }
    let rule_offset = if !legend.is_empty() {
        Some(bottom_offset.saturating_sub(2))
    } else {
        None
    };
    if let Some(rule_offset) = rule_offset {
        let legend_offset = bottom_offset.saturating_sub(1);
        paint_row_in(
            frame,
            surface,
            area,
            rule_offset,
            modal_plain_border_row('├', '─', '┤', card_w),
        );
        let (legend_line, entry_hits) = modal_legend_line(legend, card_w as usize);
        paint_row_in(frame, surface, area, legend_offset, legend_line);
        if let Some(target_for) = legend_hits {
            let legend_y = y0.saturating_add(legend_offset);
            for (index, x, width) in entry_hits {
                hits.push(
                    target_for(index),
                    Rect::new(x0.saturating_add(x), legend_y, width.max(1), 1),
                );
            }
        }
    }

    // Side borders for every middle row that is not already a full `├─┤` / top / bottom
    // rule. Content, padding, and the legend line only had corners before — the box
    // looked open on the left and right.
    for row_offset in 1..bottom_offset {
        if rule_offset == Some(row_offset) {
            continue;
        }
        paint_modal_side_borders(frame, surface, area, row_offset);
    }

    Rect::new(
        x0.saturating_add(1 + pad),
        y0.saturating_add(1 + pad),
        card_w.saturating_sub(2 + 2 * pad),
        shown_content,
    )
}

/// Dim `│` on the left and right edges of one card row (content / padding / legend).
fn paint_modal_side_borders(frame: &mut Frame<'_>, surface: Rect, area: Rect, row_offset: u16) {
    if row_offset >= area.height || area.width == 0 {
        return;
    }
    let area = local_rect(surface, area);
    let y = area.y.saturating_add(row_offset);
    let style = style_dim();
    let buffer = frame.buffer_mut();
    buffer[(area.x, y)].set_symbol("│").set_style(style);
    if area.width > 1 {
        let right = area.x.saturating_add(area.width.saturating_sub(1));
        buffer[(right, y)].set_symbol("│").set_style(style);
    }
}

/// One row of a modal card's border/legend, painted at `area`'s `row_offset`-th row
/// (never past `area`'s own height).
fn paint_row_in(
    frame: &mut Frame<'_>,
    surface: Rect,
    area: Rect,
    row_offset: u16,
    line: Line<'static>,
) {
    if row_offset >= area.height {
        return;
    }
    let rect = Rect::new(area.x, area.y.saturating_add(row_offset), area.width, 1);
    put_line_at(frame, surface, rect, &line);
}

/// A plain dim border row: one corner glyph, a fill of `card_w - 2` cells, the other
/// corner glyph (`┌─…─┐` / `├─…─┤` / `└─…─┘`).
fn modal_plain_border_row(left: char, fill: char, right: char, card_w: u16) -> Line<'static> {
    let width = card_w as usize;
    let inner = width.saturating_sub(2);
    let mut text = String::with_capacity(width.max(1));
    text.push(left);
    text.extend(std::iter::repeat_n(fill, inner));
    text.push(right);
    bound_line(Line::from(Span::styled(text, style_dim())), width)
}

/// The card's top border, with its title and `[x]` close control integrated
/// (`┌─ Title ──…── [x]─┐`). Returns the painted line plus the close control's column
/// offset from the card's own left edge, so the caller can push a hit region that can
/// never drift from what was actually painted.
fn modal_title_border_row(title: &str, card_w: u16) -> (Line<'static>, u16) {
    let width = card_w as usize;
    let inner = width.saturating_sub(2);
    // Fixed furniture around the title and close control: "─ " + " " + " " + "[x]" + "─".
    const FIXED: usize = 8;
    let title_budget = inner.saturating_sub(FIXED + 1);
    let shown_title = present_line(title, title_budget);
    let title_w = display_width(&shown_title);
    let fill = inner.saturating_sub(FIXED + title_w).max(1);
    let close_x = (1 + 2 + title_w + 1 + fill + 1) as u16;

    // A titleless card (the launch card) keeps the rule continuous: the two pad cells around
    // the empty title become rule cells so the top border has no gap.
    let (lead, pad) = if shown_title.is_empty() {
        ("──".to_string(), "─".to_string())
    } else {
        ("─ ".to_string(), " ".to_string())
    };
    let spans = vec![
        Span::styled("┌".to_string(), style_dim()),
        Span::styled(lead, style_dim()),
        Span::styled(shown_title, style_bold()),
        Span::styled(pad, style_dim()),
        Span::styled("─".repeat(fill), style_dim()),
        Span::styled(" ".to_string(), style_dim()),
        Span::styled("[x]".to_string(), style_bold()),
        Span::styled("─".to_string(), style_dim()),
        Span::styled("┐".to_string(), style_dim()),
    ];
    (bound_line(Line::from(spans), width), close_x)
}

/// A modal card's footer legend line across the card's `card_w` cells: dim separators and
/// labels, bold keys, e.g. `  esc close · enter run`. The first and last cells belong to the
/// side borders, and one blank cell keeps the last entry off the right border. Hits are
/// (entry index, x from the card's left edge, width).
pub(in crate::ui::render) fn modal_legend_line(
    entries: &[VerbEntry<'_>],
    card_w: usize,
) -> (Line<'static>, Vec<(usize, u16, u16)>) {
    let keys: Vec<String> = entries.iter().map(|entry| entry.key.to_string()).collect();
    let fit = fit_verbs(entries, &keys, usize::MAX, card_w.saturating_sub(3), 1);
    let (line, hits) = paint_fitted_verbs(entries, &keys, &fit, 1, style_dim());
    let mut spans = vec![Span::styled(" ".to_string(), style_plain())];
    spans.extend(line.spans);
    let hits = hits
        .into_iter()
        .map(|(index, x, w)| (index, x.saturating_add(1), w))
        .collect();
    (Line::from(spans), hits)
}

/// The vertical band a modal card ( [`paint_modal_card`] ) may center within: the whole
/// row width, but never the rule/status/verb rows underneath -- the palette keeps its
/// query on the status row exactly as before, and the (now-blank) verb row stays intact
/// for every card so the board's own bottom chrome never gets painted over.
pub(super) fn modal_bounds(geo: &TierGeometry) -> Rect {
    Rect::new(0, 0, geo.row_width, geo.rule_row.unwrap_or(geo.height))
}

/// Legend footer for the Help card.
const HELP_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "type",
        label: "search",
        shed: 1,
    },
    VerbEntry {
        key: "↑↓",
        label: "scroll",
        shed: 1,
    },
    VerbEntry {
        key: "esc",
        label: "clear / close",
        shed: 0,
    },
];

/// Legend footer for the command palette card.
pub(in crate::ui::render) const PALETTE_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "↑↓",
        label: "move",
        shed: 1,
    },
    VerbEntry {
        key: "enter",
        label: "run",
        shed: 0,
    },
    VerbEntry {
        key: "esc",
        label: "close",
        shed: 0,
    },
];

/// Legend footer for the project-scope card, with `s` naming the current order (`sort`).
/// A narrow card sheds `↑↓ move`, then the sort, then `enter choose`, keeping the seat that
/// is not guessable (`ctrl+f archive`) beside the way out.
/// AC-40: the picker's archived tab has its own verbs. `ctrl+f` still unarchives, it is
/// simply not advertised beside the chord that reads as the undo of filing.
pub(super) fn project_picker_footer(archived_tab: bool, sort: &str) -> Vec<VerbEntry<'_>> {
    let sort = VerbEntry {
        key: "s",
        label: sort,
        shed: 2,
    };
    let esc = VerbEntry {
        key: "esc",
        label: "close",
        shed: 0,
    };
    // `ctrl+e` edits the highlighted project's title in place, on either tab.
    let title = VerbEntry {
        key: "ctrl+e",
        label: "title",
        shed: 2,
    };
    if archived_tab {
        return vec![
            VerbEntry {
                key: "ctrl+u",
                label: "unarchive",
                shed: 0,
            },
            VerbEntry {
                key: "enter",
                label: "open",
                shed: 1,
            },
            sort,
            title,
            esc,
        ];
    }
    vec![
        VerbEntry {
            key: "↑↓",
            label: "move",
            shed: 3,
        },
        VerbEntry {
            key: "enter",
            label: "choose",
            shed: 1,
        },
        sort,
        VerbEntry {
            key: "ctrl+f",
            label: "archive",
            shed: 0,
        },
        title,
        esc,
    ]
}

/// Every tabbed filter / view picker's legend: `tab` (or `←` / `→`) switches tabs. A narrow
/// card keeps that seat, which is not guessable, beside the way out.
pub(super) const FILTER_PICKER_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "tab",
        label: "switch",
        shed: 0,
    },
    VerbEntry {
        key: "↑↓",
        label: "move",
        shed: 2,
    },
    VerbEntry {
        key: "enter",
        label: "choose",
        shed: 1,
    },
    VerbEntry {
        key: "esc",
        label: "close",
        shed: 0,
    },
];

pub(super) const SCOPE_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "↑↓",
        label: "move",
        shed: 1,
    },
    VerbEntry {
        key: "enter",
        label: "choose",
        shed: 0,
    },
    VerbEntry {
        key: "esc",
        label: "close",
        shed: 0,
    },
];

/// The assignee picker on a person row: `ctrl+x remove` joins the legend. A narrow card sheds
/// `↑↓ move`, then `enter choose`, before the removal key nobody would guess.
pub(super) const ASSIGNEE_PERSON_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "↑↓",
        label: "move",
        shed: 2,
    },
    VerbEntry {
        key: "enter",
        label: "choose",
        shed: 1,
    },
    VerbEntry {
        key: "ctrl+x",
        label: "remove",
        shed: 0,
    },
    VerbEntry {
        key: "esc",
        label: "close",
        shed: 0,
    },
];

/// Append a scroll marker to a card title when its body is windowed (`▲`/`▼`/both).
pub(super) fn titled_with_scroll_marker(title: &str, above: bool, below: bool) -> String {
    if !above && !below {
        return title.to_string();
    }
    let mut owned = format!("{title} ");
    if above {
        owned.push('▲');
    }
    if below {
        owned.push('▼');
    }
    owned
}

pub(super) fn paint_palette_overlay(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    query: &str,
    commands: &[PaletteCommandRow],
    hits: &mut QueueHitMap,
) {
    let width = geo.row_width;
    let height = geo.height;
    if width == 0 || height < 3 {
        return;
    }
    let bounds = modal_bounds(geo);
    // Derived from the same chrome math `paint_modal_card` itself uses, rather than a
    // separate guess (`viewport_height` belongs to the board list, not this card) -- a
    // mismatch here would either scroll past what the card can paint (leaving the
    // "selected" row visually missing) or paint into the card's own footer.
    let capacity = bounds
        .height
        .saturating_sub(modal_chrome_rows(geo.tier, true));
    let max_rows = if geo.tier == Tier::Compact {
        capacity.max(1) as usize
    } else {
        6usize.min(capacity.max(1) as usize)
    };
    let rows = max_rows.min(commands.len());
    let selected = commands
        .iter()
        .position(|command| command.selected)
        .unwrap_or(0);
    let scroll = if rows == 0 || selected < rows {
        0
    } else {
        (selected + 1 - rows).min(commands.len() - rows)
    };
    let above = scroll > 0;
    let below = rows > 0 && scroll + rows < commands.len();
    let title = titled_with_scroll_marker("command", above, below);

    let content = paint_modal_card(
        frame,
        geo,
        surface,
        bounds,
        ModalCardSpec {
            title: &title,
            content_rows: rows as u16,
            min_content_width: 0,
            legend: PALETTE_FOOTER,
            dismiss: None,
            legend_hits: None,
        },
        hits,
    );
    if content.width > 0 && content.height > 0 {
        let paintable = rows.min(content.height as usize);
        for (j, cmd) in commands.iter().skip(scroll).take(paintable).enumerate() {
            let y = content.y.saturating_add(j as u16);
            let pre = if cmd.selected { "▸ " } else { "  " };
            let text = format!("{pre}{}", cmd.label);
            let style = if cmd.selected {
                style_reverse()
            } else {
                style_plain()
            };
            let rect = Rect::new(content.x, y, content.width, 1);
            put_line_at(
                frame,
                surface,
                rect,
                &paint_bounded_line(&text, content.width, style),
            );
            // Index into the full (unscrolled) command list, so a click resolves to the
            // same command `BoardModel::visible_commands()` would name at that position
            // regardless of which window is currently painted.
            hits.push(QueueHitTarget::Command(scroll + j), rect);
            hits.push_copyable(rect);
        }
    }

    // Query sits on the status row when present; otherwise the last content row -- the
    // card's own bounds stop above this row, so caret placement here stays exactly as
    // simple as before the card existed. A footer-less wide column leaves the query to the
    // shared footer.
    if !geo.owns_footer() {
        return;
    }
    let query_row = geo.status_row.unwrap_or(height.saturating_sub(2));
    paint_palette_query(frame, surface, query_row, width, query, hits);
}

pub(in crate::ui::render) fn paint_palette_query(
    frame: &mut Frame<'_>,
    surface: Rect,
    query_row: u16,
    width: u16,
    query: &str,
    hits: &mut QueueHitMap,
) {
    let q = format!(" :{query}");
    put_line(
        frame,
        surface,
        query_row,
        width,
        &paint_bounded_line(&q, width, style_bold()),
    );
    // the query row is chrome too -- typing to filter is the only
    // route it offers, so a click on it is inert rather than a dismissal.
    hits.push(
        QueueHitTarget::CommandChrome,
        Rect::new(0, query_row, width, 1),
    );
}

fn wrap_help_lines(lines: &[String], width: u16) -> Vec<String> {
    let mut wrapped = Vec::new();
    for line in lines {
        let trimmed = line.trim();
        let heading = !trimmed.is_empty() && trimmed == trimmed.to_ascii_uppercase();
        if trimmed.is_empty() || heading {
            wrapped.push(line.clone());
            continue;
        }

        let body = line.strip_prefix(' ').unwrap_or(line);
        let Some(separator) = body.find("  ") else {
            wrapped.push(line.clone());
            continue;
        };
        let chord = &body[..separator];
        let action = body[separator..].trim_start();
        let prefix = format!(" {chord:<17}  ");
        let indent = display_width(&prefix);
        let action_width = (width as usize).saturating_sub(indent).max(1);
        let segments = crate::ui::edit::wrap_text_lines(action, action_width);
        for (index, segment) in segments.into_iter().enumerate() {
            if index == 0 {
                wrapped.push(format!("{prefix}{}", segment));
            } else {
                wrapped.push(format!("{}{}", " ".repeat(indent), segment));
            }
        }
    }
    wrapped
}

pub(super) fn paint_help_overlay(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    query: &str,
    lines: &[String],
    scroll: usize,
    hits: &mut QueueHitMap,
) {
    if geo.row_width == 0 || geo.height == 0 || lines.is_empty() {
        return;
    }
    // Compact drops decorative group spacing and the redundant leading body indent.
    let shown: Vec<String> = if geo.tier == Tier::Compact {
        lines
            .iter()
            .filter(|line| !line.is_empty())
            .map(|line| line.trim_start().to_string())
            .collect()
    } else {
        lines.to_vec()
    };

    // The shared card still centers in the whole frame. Half the frame is the normal hard
    // ceiling; below 15 rows, allow the sixth row needed for border, search, divider, group,
    // and one binding.
    let bounds = Rect::new(0, 0, geo.row_width, geo.height);
    let pad: u16 = if geo.tier == Tier::Compact { 0 } else { 1 };
    let content_width = modal_card_width(geo, bounds, 0).saturating_sub(2 + 2 * pad);
    let shown = wrap_help_lines(&shown, content_width);
    let max_card_height = if geo.height < 15 {
        (geo.height / 2).max(6).min(geo.height)
    } else {
        (geo.height / 2).max(1)
    };
    let legend = if geo.tier == Tier::Compact {
        &[]
    } else {
        HELP_FOOTER
    };
    let content_capacity =
        max_card_height.saturating_sub(modal_chrome_rows(geo.tier, !legend.is_empty())) as usize;
    let list_capacity = content_capacity.saturating_sub(2); // focused search row + divider
    let max_scroll = shown.len().saturating_sub(list_capacity);
    hits.help_max_scroll = Some(max_scroll);
    let scroll = scroll.min(max_scroll);
    let window: Vec<String> = shown
        .iter()
        .skip(scroll)
        .take(list_capacity)
        .cloned()
        .collect();
    let title = titled_with_scroll_marker("help", scroll > 0, scroll + window.len() < shown.len());
    let content = paint_modal_card(
        frame,
        geo,
        surface,
        bounds,
        ModalCardSpec {
            title: &title,
            content_rows: (2 + window.len()) as u16,
            min_content_width: 0,
            legend,
            dismiss: Some(QueueHitTarget::HelpDismiss),
            legend_hits: None,
        },
        hits,
    );
    if content.height == 0 {
        return;
    }

    let prefix = " / ";
    let query_width = content.width.saturating_sub(display_width(prefix) as u16) as usize;
    let draft = EditBuffer::new(query, query.chars().count());
    let (query_text, cursor_col) = escaped_line_window(&draft, query_width);
    let search_line = if query.is_empty() {
        Line::from(vec![
            Span::styled(prefix.to_string(), style_bold()),
            Span::styled("search keys or actions…".to_string(), style_dim()),
        ])
    } else {
        Line::from(vec![
            Span::styled(prefix.to_string(), style_bold()),
            Span::styled(query_text, style_plain()),
        ])
    };
    let search_rect = Rect::new(content.x, content.y, content.width, 1);
    put_line_at(
        frame,
        surface,
        search_rect,
        &bound_line(search_line, content.width as usize),
    );
    place_edit_cursor(
        frame,
        local_rect(surface, search_rect),
        (display_width(prefix) as u16).saturating_add(cursor_col),
    );

    if content.height > 1 {
        let divider_rect = Rect::new(content.x, content.y.saturating_add(1), content.width, 1);
        put_line_at(frame, surface, divider_rect, &paint_rule_row(content.width));
    }

    for (j, ln) in window
        .iter()
        .take(content.height.saturating_sub(2) as usize)
        .enumerate()
    {
        let y = content.y.saturating_add(2 + j as u16);
        let rect = Rect::new(content.x, y, content.width, 1);
        let heading = !ln.trim().is_empty() && ln.trim() == ln.trim().to_ascii_uppercase();
        put_line_at(
            frame,
            surface,
            rect,
            &paint_bounded_line(
                ln,
                content.width,
                if heading { style_bold() } else { style_plain() },
            ),
        );
        hits.push_copyable(rect);
    }
}
