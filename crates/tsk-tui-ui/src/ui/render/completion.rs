//! The list of names over the quick-add line, above the word it completes and the row that says
//! where the task goes, or why it was not saved.

use std::rc::Rc;

use ratatui_core::layout::Rect;
use ratatui_core::terminal::Frame;
use ratatui_core::text::{Line, Span};

use crate::ui::board::Suggestion;
use crate::ui::edit::wrap_text_lines;

use super::primitives::{bound_line, put_line_at};
use super::types::{QueueHitMap, QueueHitTarget};
use super::{display_width, style_bold, style_dim, style_plain};

/// The most content screen lines shown at once. Longer lists scroll.
const MAX_ROWS: usize = 8;

/// The open list, for [`super::QueueOverlay::QuickAdd`].
#[derive(Debug, Clone, Copy)]
pub struct CompletionPaint<'a> {
    pub rows: &'a [Rc<Suggestion>],
    pub selected: usize,
    /// The cell its word starts at.
    pub x: u16,
}

/// One wrapped screen line belonging to a single suggestion row.
struct WrappedLine {
    /// Leading marker (`"▸ "` on the first line of the selected row, `"  "` otherwise).
    marker: &'static str,
    text: String,
    /// Right-aligned dim detail painted on the same line, when it fits alongside `text`.
    detail: String,
    /// Whether `text` itself is a wrapped detail continuation (painted dim).
    is_detail_only: bool,
}

/// Wrap one suggestion into screen lines at `content_width`, never truncating label or detail.
fn wrap_suggestion(row: &Suggestion, selected: bool, content_width: usize) -> Vec<WrappedLine> {
    let width = content_width.max(1);
    let first_marker = if selected { "▸ " } else { "  " };
    let label_width = display_width(&row.label);
    let detail_width = display_width(&row.detail);
    let gap = if row.detail.is_empty() { 0 } else { 2 };
    if label_width + gap + detail_width <= width {
        return vec![WrappedLine {
            marker: first_marker,
            text: row.label.clone(),
            detail: row.detail.clone(),
            is_detail_only: false,
        }];
    }
    let mut wrapped_label = wrap_text_lines(&row.label, width);
    if wrapped_label.is_empty() {
        wrapped_label.push("".into());
    }
    let mut lines: Vec<WrappedLine> = wrapped_label
        .into_iter()
        .enumerate()
        .map(|(part, text)| WrappedLine {
            marker: if part == 0 { first_marker } else { "  " },
            text: text.into_owned(),
            detail: String::new(),
            is_detail_only: false,
        })
        .collect();
    if !row.detail.is_empty() {
        let fits_last = lines
            .last()
            .is_some_and(|last| display_width(&last.text) + 2 + detail_width <= width);
        if fits_last {
            if let Some(last) = lines.last_mut() {
                last.detail = row.detail.clone();
            }
        } else {
            for detail_line in wrap_text_lines(&row.detail, width) {
                lines.push(WrappedLine {
                    marker: "  ",
                    text: detail_line.into_owned(),
                    detail: String::new(),
                    is_detail_only: true,
                });
            }
        }
    }
    lines
}

struct WindowLayout {
    visible: Vec<(usize, Vec<WrappedLine>)>,
    used: usize,
    overflow: bool,
}

/// Choose the visible slice of wrapped items around `selected` within `max_lines`.
fn layout_window(
    rows: &[Rc<Suggestion>],
    selected: usize,
    content_width: usize,
    max_lines: usize,
) -> WindowLayout {
    // Only items within `max_lines` of `selected` can appear in a `max_lines` window.
    let lo = selected.saturating_sub(max_lines);
    let hi = (selected + max_lines + 1).min(rows.len());
    let wrapped: Vec<(usize, Vec<WrappedLine>)> = (lo..hi)
        .map(|at| {
            (
                at,
                wrap_suggestion(&rows[at], at == selected, content_width),
            )
        })
        .collect();
    let sel_pos = selected - lo;
    let sel_height = wrapped[sel_pos].1.len();
    let mut used = sel_height.min(max_lines);
    let mut first_pos = sel_pos;
    while first_pos > 0 && used + wrapped[first_pos - 1].1.len() <= max_lines {
        first_pos -= 1;
        used += wrapped[first_pos].1.len();
    }
    let mut end_pos = sel_pos + 1;
    while end_pos < wrapped.len() && used + wrapped[end_pos].1.len() <= max_lines {
        used += wrapped[end_pos].1.len();
        end_pos += 1;
    }
    let first = lo + first_pos;
    let end = lo + end_pos;
    let overflow = first > 0 || end < rows.len() || sel_height > max_lines;
    let visible = wrapped
        .into_iter()
        .skip(first_pos)
        .take(end_pos - first_pos)
        .collect();
    WindowLayout {
        visible,
        used,
        overflow,
    }
}

/// Paint the list with its lower edge right above row `bottom`, as far as there is room.
pub(super) fn paint_completion(
    frame: &mut Frame<'_>,
    surface: Rect,
    bottom: u16,
    width: u16,
    list: CompletionPaint<'_>,
    hits: &mut QueueHitMap,
) {
    let max_lines = MAX_ROWS.min(bottom.saturating_sub(2) as usize);
    if max_lines == 0 || width < 8 || list.rows.is_empty() {
        return;
    }
    let selected = list.selected.min(list.rows.len() - 1);
    let max_inner = width as usize - 2;
    let widest = list.rows.iter().map(|row| row.width).max().unwrap_or(0);
    let count_text = format!(" {}/{} ", selected + 1, list.rows.len());
    let count_min_inner = (display_width(&count_text) + 1).min(max_inner);

    let mut inner = (widest + 3).max(4).min(max_inner);
    let mut layout = layout_window(list.rows, selected, inner - 3, max_lines);
    if layout.overflow && inner < count_min_inner {
        inner = count_min_inner;
        layout = layout_window(list.rows, selected, inner - 3, max_lines);
    }
    let count = if layout.overflow {
        count_text
    } else {
        String::new()
    };
    let content_width = inner - 3;
    let box_width = (inner + 2) as u16;
    let x = list.x.min(width.saturating_sub(box_width));
    let top = bottom - layout.used as u16 - 2;
    let mut put = |y: u16, spans: Vec<Span<'static>>| {
        let area = Rect::new(x, y, box_width, 1);
        put_line_at(
            frame,
            surface,
            area,
            &bound_line(Line::from(spans), inner + 2),
        );
        area
    };
    let edge = |left: &str, text: &str, right: &str| {
        let line = "─".repeat(inner.saturating_sub(display_width(text)));
        vec![Span::styled(
            format!("{left}{line}{text}{right}"),
            style_dim(),
        )]
    };
    hits.push(QueueHitTarget::QuickAddList, put(top, edge("┌", "", "┐")));
    let mut y = top + 1;
    let limit_y = bottom - 1;
    for (at, lines) in layout.visible {
        let style = if at == selected {
            style_bold()
        } else {
            style_plain()
        };
        for line in lines {
            if y >= limit_y {
                break;
            }
            let text_style = if line.is_detail_only {
                style_dim()
            } else {
                style
            };
            let text_width = display_width(&line.text);
            let detail_width = display_width(&line.detail);
            let pad = content_width
                .saturating_sub(text_width)
                .saturating_sub(detail_width);
            let area = put(
                y,
                vec![
                    Span::styled("│", style_dim()),
                    Span::styled(line.marker, style),
                    Span::styled(line.text, text_style),
                    Span::styled(" ".repeat(pad), style_plain()),
                    Span::styled(line.detail, style_dim()),
                    Span::styled(" │", style_dim()),
                ],
            );
            hits.push(QueueHitTarget::QuickAddSuggestion(at), area);
            y += 1;
        }
    }
    hits.push(
        QueueHitTarget::QuickAddList,
        put(bottom - 1, edge("└", &count, "┘")),
    );
}
