//! Cleanup, block, and review modal cards.

use ratatui_core::layout::Rect;
use ratatui_core::style::Modifier;
use ratatui_core::terminal::Frame;
use ratatui_core::text::{Line, Span};

use crate::ui::display_width;
use crate::ui::edit::place_edit_cursor_at;
use crate::ui::tier::{Tier, TierGeometry};

use super::super::primitives::{bound_line, paint_bounded_line, put_line_at};
use super::super::types::{local_rect, BlockCardPaint, QueueHitMap, QueueHitTarget, VerbEntry};
use super::super::{style_bold, style_dim, style_plain};
use super::modal::{
    modal_card_width, modal_chrome_rows, paint_modal_card, titled_with_scroll_marker, ModalCardSpec,
};

/// One body line of a cleanup card. Fields share a label column with a hanging indent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CleanupCardLine {
    Text(String),
    /// A section break: the first thing dropped when the card is taller than the frame.
    Blank,
    Field {
        label: String,
        value: String,
    },
    /// One option: its key, then what it does, wrapped under the text. `index` is its place
    /// in the card's option list, and the line is that option's mouse target.
    Option {
        index: usize,
        key: &'static str,
        text: String,
        bold: bool,
        selected: bool,
    },
    /// The dim, right-aligned way out (`esc cancel`): the cancel target.
    Esc(String),
}

/// A cleanup card's title at three lengths. The question it asks (the counts, on a bulk card)
/// is never cut: when neither the full nor the short title fits the border, the card uses
/// `bare` and moves `question` to the first body line instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupTitle {
    pub full: String,
    pub short: String,
    pub bare: String,
    pub question: String,
}

/// Where a painted cleanup card's option lines sit among its scrollable rows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanupLayout {
    /// Body rows the frame shows at once.
    pub capacity: usize,
    /// The first body row painted, after clamping and any scroll to the `▸` option.
    pub scroll: usize,
    /// Each option's first row and one past its last, in option order.
    pub options: Vec<(usize, usize)>,
}

pub(super) struct CleanupCard<'a> {
    pub(super) title: &'a CleanupTitle,
    pub(super) lines: &'a [CleanupCardLine],
    pub(super) scroll: usize,
    pub(super) follow: bool,
}

/// Below this many value cells beside the label column, fields stack label over value.
const CLEANUP_MIN_VALUE_WIDTH: usize = 16;

pub(in crate::ui::render) fn wrapped_rows(text: &str, width: usize) -> Vec<String> {
    crate::ui::edit::wrap_text_lines(&crate::ui::terminal_text(text), width.max(1))
        .into_iter()
        .map(|row| row.into_owned())
        .collect()
}

/// One laid-out row of a cleanup card body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CleanupCardRow {
    pub text: String,
    pub bold: bool,
    pub dim: bool,
    /// The option this row belongs to (any of its wrapped rows).
    pub option: Option<usize>,
    /// The `esc` line.
    pub esc: bool,
}

impl CleanupCardRow {
    fn plain(text: String) -> Self {
        Self {
            text,
            bold: false,
            dim: false,
            option: None,
            esc: false,
        }
    }
}

/// Lay a cleanup card's body out at `width` cells: labels in one fixed column, values wrapped
/// with a hanging indent, or stacked label then indented value when the column leaves too
/// little room; options wrapped under their text column. Never truncates.
pub(crate) fn cleanup_card_layout(lines: &[CleanupCardLine], width: usize) -> Vec<CleanupCardRow> {
    let label_w = lines
        .iter()
        .filter_map(|line| match line {
            CleanupCardLine::Field { label, .. } => Some(display_width(label)),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    let stacked = width < label_w + 2 + CLEANUP_MIN_VALUE_WIDTH;
    let mut rows = Vec::new();
    let plain = |rows: &mut Vec<CleanupCardRow>, texts: Vec<String>| {
        rows.extend(texts.into_iter().map(CleanupCardRow::plain));
    };
    for line in lines {
        match line {
            CleanupCardLine::Blank => rows.push(CleanupCardRow::plain(String::new())),
            CleanupCardLine::Text(text) => plain(&mut rows, wrapped_rows(text, width)),
            CleanupCardLine::Field { label, value } if stacked => {
                if !label.is_empty() {
                    plain(&mut rows, wrapped_rows(label, width));
                }
                let indent = 2.min(width.saturating_sub(1));
                plain(
                    &mut rows,
                    wrapped_rows(value, width - indent)
                        .into_iter()
                        .map(|row| format!("{}{row}", " ".repeat(indent)))
                        .collect(),
                );
            }
            CleanupCardLine::Field { label, value } => {
                let gutter = " ".repeat(label_w + 2);
                let texts = wrapped_rows(value, width - label_w - 2)
                    .into_iter()
                    .enumerate()
                    .map(|(index, row)| {
                        if index == 0 {
                            let pad = " ".repeat(label_w - display_width(label));
                            format!("{label}{pad}  {row}")
                        } else {
                            format!("{gutter}{row}")
                        }
                    })
                    .collect();
                plain(&mut rows, texts);
            }
            CleanupCardLine::Option {
                index,
                key,
                text,
                bold,
                selected,
            } => {
                let marker = if *selected { "▸ " } else { "  " };
                let column = (display_width(marker) + display_width(key) + 2).min(width / 2);
                let gutter = " ".repeat(column);
                for (row_index, row) in wrapped_rows(text, width.saturating_sub(column))
                    .into_iter()
                    .enumerate()
                {
                    let text = if row_index == 0 {
                        format!("{marker}{key}  {row}")
                    } else {
                        format!("{gutter}{row}")
                    };
                    rows.push(CleanupCardRow {
                        text,
                        bold: *bold,
                        dim: false,
                        option: Some(*index),
                        esc: false,
                    });
                }
            }
            CleanupCardLine::Esc(label) => {
                let pad = width.saturating_sub(display_width(label));
                for (row_index, row) in wrapped_rows(label, width).into_iter().enumerate() {
                    rows.push(CleanupCardRow {
                        text: if row_index == 0 {
                            format!("{}{row}", " ".repeat(pad))
                        } else {
                            row
                        },
                        bold: false,
                        dim: true,
                        option: None,
                        esc: true,
                    });
                }
            }
        }
    }
    rows
}

pub(super) fn paint_cleanup_card(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    card: CleanupCard<'_>,
    hits: &mut QueueHitMap,
) {
    if geo.row_width == 0 {
        return;
    }
    let bounds = Rect::new(0, 0, geo.row_width, geo.height);
    let pad: u16 = if geo.tier == Tier::Compact { 0 } else { 1 };
    let card_w = modal_card_width(geo, bounds, 24);
    // Room inside the side borders; the title keeps its rule and `[x]`.
    let inner = usize::from(card_w.saturating_sub(2));
    // Room for the title beside its rule and `[x]`, keeping three cells for a scroll marker.
    let title_budget = inner.saturating_sub(9);
    let fits = |title: &str| display_width(title) + 3 <= title_budget;
    let (base_title, question) = if fits(&card.title.full) {
        (card.title.full.as_str(), None)
    } else if fits(&card.title.short) {
        (card.title.short.as_str(), None)
    } else {
        (
            card.title.bare.as_str(),
            Some(CleanupCardLine::Text(card.title.question.clone()))
                .filter(|_| !card.title.question.is_empty()),
        )
    };
    let wrap_width = usize::from(card_w.saturating_sub(2 + 2 * pad).max(1));
    let lines: Vec<CleanupCardLine> = question
        .into_iter()
        .chain(card.lines.iter().cloned())
        .collect();
    let capacity = usize::from(
        bounds
            .height
            .saturating_sub(modal_chrome_rows(geo.tier, false)),
    );
    // A card taller than the frame drops its section breaks before it scrolls.
    let mut rows = cleanup_card_layout(&lines, wrap_width);
    if rows.len() > capacity {
        let packed: Vec<CleanupCardLine> = lines
            .iter()
            .filter(|line| **line != CleanupCardLine::Blank)
            .cloned()
            .collect();
        rows = cleanup_card_layout(&packed, wrap_width);
    }
    let max_scroll = rows.len().saturating_sub(capacity);
    hits.cleanup_max_scroll = Some(max_scroll);
    let mut options: Vec<(usize, usize)> = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let Some(option) = row.option else {
            continue;
        };
        if options.len() <= option {
            options.resize(option + 1, (index, index));
            options[option] = (index, index + 1);
        } else {
            options[option].1 = index + 1;
        }
    }
    let mut scroll = card.scroll.min(max_scroll);
    if card.follow {
        let selected = card.lines.iter().find_map(|line| match line {
            CleanupCardLine::Option {
                index,
                selected: true,
                ..
            } => Some(*index),
            _ => None,
        });
        if let Some(&(start, end)) = selected.and_then(|index| options.get(index)) {
            // Show the whole `▸` option, or its first rows when it is taller than the frame.
            if start < scroll {
                scroll = start;
            } else if end > scroll + capacity {
                scroll = end.saturating_sub(capacity).min(start).min(max_scroll);
            }
        }
    }
    hits.cleanup_layout = Some(CleanupLayout {
        capacity,
        scroll,
        options,
    });
    let window: Vec<&CleanupCardRow> = rows.iter().skip(scroll).take(capacity).collect();
    let title =
        titled_with_scroll_marker(base_title, scroll > 0, scroll + window.len() < rows.len());
    let content = paint_modal_card(
        frame,
        geo,
        surface,
        bounds,
        ModalCardSpec {
            title: &title,
            content_rows: u16::try_from(window.len()).unwrap_or(u16::MAX),
            min_content_width: 24,
            legend: &[],
            dismiss: None,
            legend_hits: None,
        },
        hits,
    );
    for (row, line) in window.iter().enumerate().take(content.height as usize) {
        let style = if line.bold {
            style_bold()
        } else if line.dim {
            style_dim()
        } else {
            style_plain()
        };
        let area = Rect::new(content.x, content.y + row as u16, content.width, 1);
        put_line_at(
            frame,
            surface,
            area,
            &paint_bounded_line(&line.text, content.width, style),
        );
        if let Some(option) = line.option {
            hits.push(QueueHitTarget::CleanupOption(option), area);
        } else if line.esc {
            let label = line.text.trim_start();
            let width = u16::try_from(display_width(label))
                .unwrap_or(u16::MAX)
                .min(content.width);
            hits.push(
                QueueHitTarget::ModalClose,
                Rect::new(
                    content.x + content.width.saturating_sub(width),
                    area.y,
                    width,
                    1,
                ),
            );
        }
    }
}

const BLOCK_CARD_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "enter",
        label: "block",
        shed: 0,
    },
    VerbEntry {
        key: "tab",
        label: "next field",
        shed: 1,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];

const BLOCK_EDIT_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "enter",
        label: "save",
        shed: 0,
    },
    VerbEntry {
        key: "tab",
        label: "next field",
        shed: 1,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];

const REVIEW_CARD_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "enter",
        label: "review",
        shed: 0,
    },
    VerbEntry {
        key: "shift+enter",
        label: "new check",
        shed: 1,
    },
    VerbEntry {
        key: "tab",
        label: "next field",
        shed: 1,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];

const REVIEW_EDIT_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "enter",
        label: "save",
        shed: 0,
    },
    VerbEntry {
        key: "shift+enter",
        label: "new check",
        shed: 1,
    },
    VerbEntry {
        key: "tab",
        label: "next field",
        shed: 1,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];

/// Wrapped rows of the block or review card body, with the caret's (row, column) when focused.
pub(crate) fn block_card_rows(
    card: &BlockCardPaint,
    width: usize,
) -> (Vec<Line<'static>>, Option<(u16, u16)>) {
    const LABEL: usize = 7;
    let value_width = width.saturating_sub(LABEL).max(1);
    let mut rows: Vec<Line<'static>> = Vec::new();
    let mut caret = None;
    let label_style = |focused: bool| if focused { style_bold() } else { style_dim() };
    let field = |rows: &mut Vec<Line<'static>>,
                 caret: &mut Option<(u16, u16)>,
                 label: &str,
                 value: &str,
                 placeholder: &str,
                 focused: bool,
                 cursor: usize| {
        let buffer = crate::ui::edit::EditBuffer::new(value, cursor);
        let (wrapped, cursor_row, cursor_col) =
            crate::ui::edit::wrapped_edit_rows(&buffer, value_width);
        if focused {
            *caret = Some((
                u16::try_from(rows.len() + cursor_row).unwrap_or(u16::MAX),
                u16::try_from(LABEL + cursor_col).unwrap_or(u16::MAX),
            ));
        }
        for (index, row) in wrapped.iter().enumerate() {
            let lead = if index == 0 {
                format!("{label:<LABEL$}")
            } else {
                " ".repeat(LABEL)
            };
            let (text, style) = if value.is_empty() && !focused {
                (placeholder.to_string(), style_dim())
            } else {
                (row.clone(), style_plain())
            };
            rows.push(Line::from(vec![
                Span::styled(lead, label_style(focused)),
                Span::styled(text, style),
            ]));
        }
    };
    let on_row = |rows: &mut Vec<Line<'static>>,
                  caret: &mut Option<(u16, u16)>,
                  focus: usize,
                  kinds: [&str; 3]| {
        let mut on_spans = vec![
            Span::styled(
                format!("{:<LABEL$}", "on"),
                label_style(card.focus == focus),
            ),
            Span::styled("‹ ".to_string(), style_dim()),
        ];
        for (index, kind) in kinds.into_iter().enumerate() {
            if index > 0 {
                on_spans.push(Span::styled(" · ".to_string(), style_dim()));
            }
            let style = if kind == card.on_kind {
                style_bold().add_modifier(Modifier::UNDERLINED)
            } else {
                style_dim()
            };
            on_spans.push(Span::styled(kind.to_string(), style));
        }
        on_spans.push(Span::styled(" ›".to_string(), style_dim()));
        rows.push(Line::from(on_spans));
        if card.on_kind != "you" {
            let placeholder = match card.on_kind {
                "task" => "task number, like T12",
                "agent" => "agent profile, like pi",
                _ => "what it waits on",
            };
            field(
                rows,
                caret,
                "",
                &card.on_text,
                placeholder,
                card.focus == focus,
                card.cursor,
            );
        } else if card.focus == focus {
            *caret = Some((
                u16::try_from(rows.len() - 1).unwrap_or(u16::MAX),
                u16::try_from(LABEL).unwrap_or(u16::MAX),
            ));
        }
    };
    if card.review {
        field(
            &mut rows,
            &mut caret,
            "done",
            &card.done,
            "what was done",
            card.focus == 0,
            card.cursor,
        );
        field(
            &mut rows,
            &mut caret,
            "check",
            &card.checks,
            "one per line",
            card.focus == 1,
            card.cursor,
        );
        field(
            &mut rows,
            &mut caret,
            "next",
            &card.next,
            "optional",
            card.focus == 2,
            card.cursor,
        );
        on_row(&mut rows, &mut caret, 3, ["you", "agent", "other"]);
    } else {
        field(
            &mut rows,
            &mut caret,
            "why",
            &card.why,
            "optional",
            card.focus == 0,
            card.cursor,
        );
        on_row(&mut rows, &mut caret, 1, ["you", "task", "other"]);
        field(
            &mut rows,
            &mut caret,
            "needs",
            &card.needs,
            "optional",
            card.focus == 2,
            card.cursor,
        );
    }
    if let Some(refusal) = card.refusal.as_deref() {
        for row in crate::ui::edit::wrap_text_lines(refusal, width.max(1)) {
            rows.push(Line::from(Span::styled(row.into_owned(), style_bold())));
        }
    }
    (rows, caret)
}

pub(super) fn paint_block_card(
    frame: &mut Frame<'_>,
    geo: &TierGeometry,
    surface: Rect,
    card: &BlockCardPaint,
    hits: &mut QueueHitMap,
) {
    if geo.row_width == 0 {
        return;
    }
    let bounds = Rect::new(0, 0, geo.row_width, geo.height);
    let pad: u16 = if geo.tier == Tier::Compact { 0 } else { 1 };
    let content_width = modal_card_width(geo, bounds, 0).saturating_sub(2 + 2 * pad);
    let (rows, caret) = block_card_rows(card, content_width as usize);
    let content = paint_modal_card(
        frame,
        geo,
        surface,
        bounds,
        ModalCardSpec {
            title: &card.title,
            content_rows: u16::try_from(rows.len()).unwrap_or(u16::MAX),
            min_content_width: 0,
            legend: match (card.review, card.edit) {
                (true, true) => REVIEW_EDIT_FOOTER,
                (true, false) => REVIEW_CARD_FOOTER,
                (false, true) => BLOCK_EDIT_FOOTER,
                (false, false) => BLOCK_CARD_FOOTER,
            },
            dismiss: None,
            legend_hits: None,
        },
        hits,
    );
    if content.width == 0 || content.height == 0 {
        return;
    }
    for (offset, line) in rows.into_iter().enumerate() {
        let Ok(offset) = u16::try_from(offset) else {
            break;
        };
        if offset >= content.height {
            break;
        }
        put_line_at(
            frame,
            surface,
            Rect::new(content.x, content.y + offset, content.width, 1),
            &bound_line(line, content.width as usize),
        );
    }
    if let Some((row, column)) = caret.filter(|(row, _)| *row < content.height) {
        place_edit_cursor_at(frame, local_rect(surface, content), row, column);
    }
}

/// The picker footer while the title editor is open on one of its rows.
pub(super) const PROJECT_TITLE_EDIT_FOOTER: &[VerbEntry<'static>] = &[
    VerbEntry {
        key: "enter",
        label: "save title",
        shed: 0,
    },
    VerbEntry {
        key: "esc",
        label: "cancel",
        shed: 0,
    },
];
