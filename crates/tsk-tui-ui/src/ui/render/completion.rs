//! The list of names over the quick-add line, right above the word it completes.

use ratatui_core::layout::Rect;
use ratatui_core::terminal::Frame;
use ratatui_core::text::{Line, Span};

use crate::ui::board::Suggestion;
use crate::ui::{present_line, terminal_text};

use super::primitives::{bound_line, put_line_at};
use super::types::{QueueHitMap, QueueHitTarget};
use super::{display_width, style_bold, style_dim, style_plain};

/// The most names shown at once. The rest scroll.
const MAX_ROWS: usize = 8;

/// The open list, for [`super::QueueOverlay::QuickAdd`].
#[derive(Debug, Clone, Copy)]
pub struct CompletionPaint<'a> {
    pub rows: &'a [Suggestion],
    pub selected: usize,
    /// The cell its word starts at.
    pub x: u16,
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
    let rows = MAX_ROWS
        .min(list.rows.len())
        .min(bottom.saturating_sub(2) as usize);
    if rows == 0 || width < 8 {
        return;
    }
    let selected = list.selected.min(list.rows.len() - 1);
    let scroll = (selected + 1).saturating_sub(rows);
    let texts: Vec<(String, String)> = list
        .rows
        .iter()
        .map(|row| (terminal_text(&row.label), terminal_text(&row.detail)))
        .collect();
    let gap = |detail: &str| if detail.is_empty() { 0 } else { 2 };
    // The marker, a space at the end, and the frame.
    let widest = texts
        .iter()
        .map(|(label, detail)| display_width(label) + gap(detail) + display_width(detail))
        .max()
        .unwrap_or(0);
    let inner = (widest + 3).min(width as usize - 2);
    let x = list.x.min(width - (inner as u16 + 2));
    let top = bottom - rows as u16 - 2;
    let mut put = |y: u16, spans: Vec<Span<'static>>| {
        let area = Rect::new(x, y, inner as u16 + 2, 1);
        put_line_at(
            frame,
            surface,
            area,
            &bound_line(Line::from(spans), inner + 2),
        );
        area
    };
    let edge = |left: &str, right: &str| {
        vec![Span::styled(
            format!("{left}{}{right}", "─".repeat(inner)),
            style_dim(),
        )]
    };
    hits.push(QueueHitTarget::ModalChrome, put(top, edge("╭", "╮")));
    for (at, (label, detail)) in texts.iter().enumerate().skip(scroll).take(rows) {
        let (marker, style) = if at == selected {
            ("▸ ", style_bold())
        } else {
            ("  ", style_plain())
        };
        let label = present_line(label, inner - 3);
        let room = (inner - 3).saturating_sub(display_width(&label) + gap(detail));
        let detail = match room {
            0 => String::new(),
            room => present_line(detail, room),
        };
        let used = display_width(&label) + display_width(&detail);
        let area = put(
            top + 1 + (at - scroll) as u16,
            vec![
                Span::styled("│", style_dim()),
                Span::styled(format!("{marker}{label}"), style),
                Span::styled(" ".repeat(inner - 3 - used), style_plain()),
                Span::styled(detail, style_dim()),
                Span::styled(" │", style_dim()),
            ],
        );
        hits.push(QueueHitTarget::QuickAddSuggestion(at), area);
    }
    hits.push(QueueHitTarget::ModalChrome, put(bottom - 1, edge("╰", "╯")));
}
