//! The list of names over the quick-add line, above the word it completes and the row that says
//! where the task goes, or why it was not saved.

use std::cell::Cell;
use std::rc::Rc;

use ratatui_core::layout::Rect;
use ratatui_core::terminal::Frame;
use ratatui_core::text::{Line, Span};

use crate::ui::board::Suggestion;
use crate::ui::edit::wrap_text_lines;

use super::primitives::{bound_line, put_line_at};
use super::types::{QueueHitMap, QueueHitTarget};
use super::{display_width, style_bold, style_dim, style_plain};

/// The default maximum content screen lines shown at once. Longer lists scroll; a single
/// selected suggestion taller than this expands up to the available height above the line.
const MAX_ROWS: usize = 8;

/// The open list, for [`super::QueueOverlay::QuickAdd`].
#[derive(Debug, Clone, Copy)]
pub struct CompletionPaint<'a> {
    pub rows: &'a [Rc<Suggestion>],
    pub selected: usize,
    pub line_offset: &'a Cell<usize>,
    pub max_line_offset: &'a Cell<usize>,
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

/// Wrap `text` into lines whose grapheme-aware [`display_width`] never exceeds `width`.
///
/// Uses `wrap_text_lines` on the fast path; if multi-scalar grapheme clusters (such as `⚠️`,
/// where `U+26A0 U+FE0F` measures 2 cells together vs 1+0 per scalar) make any row wider than
/// `width`, re-wraps using `display_width` so the popup's right border always aligns cleanly.
fn wrap_lines_bounded(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let initial = wrap_text_lines(text, width);
    if initial.iter().all(|line| display_width(line) <= width) {
        return initial.into_iter().map(|line| line.into_owned()).collect();
    }
    let mut lines: Vec<String> = Vec::new();
    for raw_line in text.split('\n') {
        let mut current = String::new();
        for token in raw_line.split_inclusive(' ') {
            let trimmed = token.trim_end_matches(' ');
            if current.is_empty() {
                push_bounded(&mut lines, &mut current, trimmed, width);
                if token.ends_with(' ') && display_width(&current) < width {
                    current.push(' ');
                }
            } else {
                let candidate = format!("{current}{trimmed}");
                if display_width(&candidate) <= width {
                    current = candidate;
                    if token.ends_with(' ') && display_width(&current) < width {
                        current.push(' ');
                    }
                } else {
                    lines.push(current.trim_end_matches(' ').to_string());
                    current.clear();
                    push_bounded(&mut lines, &mut current, trimmed, width);
                    if token.ends_with(' ') && display_width(&current) < width {
                        current.push(' ');
                    }
                }
            }
        }
        if !current.is_empty() || lines.is_empty() {
            lines.push(current.trim_end_matches(' ').to_string());
        }
    }
    lines
}

/// Append a single whitespace-free `word` into `current` / `lines` without exceeding `width`
/// display cells and without splitting a variation selector or combining mark off its base.
fn push_bounded(lines: &mut Vec<String>, current: &mut String, word: &str, width: usize) {
    if display_width(word) <= width {
        current.push_str(word);
        return;
    }
    // Group each scalar with any following variation selectors / zero-width joiners/marks so a
    // cluster like `⚠️` stays whole.
    let mut clusters: Vec<String> = Vec::new();
    for ch in word.chars() {
        let joins = matches!(ch, '\u{fe0e}' | '\u{fe0f}' | '\u{200d}')
            || display_width(ch.encode_utf8(&mut [0u8; 4])) == 0;
        if joins {
            if let Some(last) = clusters.last_mut() {
                last.push(ch);
                continue;
            }
        }
        clusters.push(ch.to_string());
    }
    for cluster in clusters {
        if !current.is_empty() && display_width(&format!("{current}{cluster}")) > width {
            lines.push(std::mem::take(current));
        }
        current.push_str(&cluster);
    }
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
    let mut wrapped_label = wrap_lines_bounded(&row.label, width);
    if wrapped_label.is_empty() {
        wrapped_label.push(String::new());
    }
    let mut lines: Vec<WrappedLine> = wrapped_label
        .into_iter()
        .enumerate()
        .map(|(part, text)| WrappedLine {
            marker: if part == 0 { first_marker } else { "  " },
            text,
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
            for detail_line in wrap_lines_bounded(&row.detail, width) {
                lines.push(WrappedLine {
                    marker: "  ",
                    text: detail_line,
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
    /// When the selected item itself exceeds `avail_lines`: `(clamped_offset, window, total)`.
    tall_slice: Option<(usize, usize, usize)>,
}

/// Choose the visible slice of wrapped items around `selected`, expanding past `base_lines` up to
/// `avail_lines` when the selected item itself wraps taller, and slicing vertically within that
/// item when it exceeds `avail_lines`.
fn layout_window(
    rows: &[Rc<Suggestion>],
    selected: usize,
    line_offset: usize,
    content_width: usize,
    base_lines: usize,
    avail_lines: usize,
) -> WindowLayout {
    // Only items within `avail_lines` of `selected` can appear in an `avail_lines` window.
    let lo = selected.saturating_sub(avail_lines);
    let hi = (selected + avail_lines + 1).min(rows.len());
    let mut wrapped: Vec<(usize, Vec<WrappedLine>)> = (lo..hi)
        .map(|at| {
            (
                at,
                wrap_suggestion(&rows[at], at == selected, content_width),
            )
        })
        .collect();
    let sel_pos = selected - lo;
    let sel_height = wrapped[sel_pos].1.len();
    let window_lines = base_lines.max(sel_height.min(avail_lines));

    if sel_height > window_lines {
        let max_offset = sel_height - window_lines;
        let offset = line_offset.min(max_offset);
        let (_, mut sel_lines) = wrapped.swap_remove(sel_pos);
        let slice: Vec<WrappedLine> = sel_lines.drain(offset..offset + window_lines).collect();
        return WindowLayout {
            visible: vec![(selected, slice)],
            used: window_lines,
            overflow: true,
            tall_slice: Some((offset, window_lines, sel_height)),
        };
    }

    let mut used = sel_height;
    let mut first_pos = sel_pos;
    while first_pos > 0 && used + wrapped[first_pos - 1].1.len() <= window_lines {
        first_pos -= 1;
        used += wrapped[first_pos].1.len();
    }
    let mut end_pos = sel_pos + 1;
    while end_pos < wrapped.len() && used + wrapped[end_pos].1.len() <= window_lines {
        used += wrapped[end_pos].1.len();
        end_pos += 1;
    }
    let first = lo + first_pos;
    let end = lo + end_pos;
    let overflow = first > 0 || end < rows.len();
    let visible = wrapped
        .into_iter()
        .skip(first_pos)
        .take(end_pos - first_pos)
        .collect();
    WindowLayout {
        visible,
        used,
        overflow,
        tall_slice: None,
    }
}

/// Format the bottom-border scroll indicator, choosing the richest form that fits inside `inner`.
fn border_count(
    selected: usize,
    total: usize,
    tall_slice: Option<(usize, usize, usize)>,
    inner: usize,
) -> String {
    let base = format!(" {}/{} ", selected + 1, total);
    let Some((offset, window, height)) = tall_slice else {
        return base;
    };
    let full = format!(
        " {}/{} · {}-{}/{} ",
        selected + 1,
        total,
        offset + 1,
        offset + window,
        height
    );
    if display_width(&full) < inner {
        return full;
    }
    let lines_only = format!(" {}-{}/{} ", offset + 1, offset + window, height);
    if display_width(&lines_only) < inner {
        return lines_only;
    }
    base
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
    let avail_lines = bottom.saturating_sub(2) as usize;
    let base_lines = MAX_ROWS.min(avail_lines);
    if avail_lines == 0 || width < 8 || list.rows.is_empty() {
        list.line_offset.set(0);
        list.max_line_offset.set(0);
        return;
    }
    let selected = list.selected.min(list.rows.len() - 1);
    let max_inner = width as usize - 2;
    let widest = list.rows.iter().map(|row| row.width).max().unwrap_or(0);
    let base_count = format!(" {}/{} ", selected + 1, list.rows.len());
    let count_min_inner = (display_width(&base_count) + 1).min(max_inner);

    let mut inner = (widest + 3).max(4).min(max_inner);
    let mut layout = layout_window(
        list.rows,
        selected,
        list.line_offset.get(),
        inner - 3,
        base_lines,
        avail_lines,
    );
    if layout.overflow && inner < count_min_inner {
        inner = count_min_inner;
        layout = layout_window(
            list.rows,
            selected,
            list.line_offset.get(),
            inner - 3,
            base_lines,
            avail_lines,
        );
    }
    let (clamped_offset, max_offset) = layout
        .tall_slice
        .map_or((0, 0), |(offset, window, height)| {
            (offset, height.saturating_sub(window))
        });
    list.line_offset.set(clamped_offset);
    list.max_line_offset.set(max_offset);

    let count = if layout.overflow {
        border_count(selected, list.rows.len(), layout.tall_slice, inner)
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
