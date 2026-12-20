//! Low-level mono buffer and line painting primitives.

use ratatui_core::buffer::Buffer;
use ratatui_core::layout::{Alignment, Rect};
use ratatui_core::style::Style;
use ratatui_core::terminal::Frame;
use ratatui_core::text::{Line, Span, Text};

use crate::ui::present_line;

use super::{strip_color, style_plain, types::local_rect};

/// Present untrusted text into a single mono-styled line bounded to `width` cells.
pub fn paint_bounded_line(text: &str, width: u16, style: Style) -> Line<'static> {
    let shown = present_line(text, width as usize);
    let style = strip_color(style);
    bound_line(Line::from(Span::styled(shown, style)), width as usize)
}

pub(super) fn put_line(frame: &mut Frame<'_>, area: Rect, row: u16, width: u16, line: &Line<'_>) {
    put_line_at(frame, area, Rect::new(0, row, width, 1), line);
}

/// Paint `line` at an arbitrary local single-row `rect`, padding with plain spaces to
/// `rect.width` so whatever the surface painted underneath cannot bleed through.
pub(super) fn put_line_at(frame: &mut Frame<'_>, area: Rect, rect: Rect, line: &Line<'_>) {
    let rect = local_rect(area, rect);
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let w = rect.width as usize;
    let width = line.width();
    if width >= w {
        paint_line_in(frame.buffer_mut(), rect, line);
        return;
    }
    let buf = frame.buffer_mut();
    let row = rect.intersection(buf.area);
    if row.is_empty() {
        return;
    }
    // As a `Paragraph` of the line's spans plus a plain padding span: a line rebuilt from its
    // spans keeps neither the line's own style nor its alignment.
    let pad = Span::styled(" ".repeat(w - width), style_plain());
    write_graphemes(
        buf,
        row,
        || {
            line.spans
                .iter()
                .chain(std::iter::once(&pad))
                .flat_map(|span| span.styled_graphemes(Style::default()))
        },
        Alignment::Left,
    );
}

/// Reset every cell in `area` (clipped to the buffer) to a blank default cell.
pub(crate) fn clear_area(buf: &mut Buffer, area: Rect) {
    let area = area.intersection(buf.area);
    if area.is_empty() {
        return;
    }
    for x in area.left()..area.right() {
        for y in area.top()..area.bottom() {
            buf[(x, y)].reset();
        }
    }
}

/// Paint `text` without wrapping into `area`, matching `ratatui::widgets::Paragraph`.
pub(crate) fn paint_paragraph<'a>(
    buf: &mut Buffer,
    area: Rect,
    text: impl Into<Text<'a>>,
    style: Style,
) {
    let area = area.intersection(buf.area);
    if area.is_empty() {
        return;
    }
    buf.set_style(area, style);
    let text = text.into();
    for (row, line) in text.lines.iter().enumerate().take(area.height as usize) {
        let row_rect = Rect::new(area.x, area.y.saturating_add(row as u16), area.width, 1);
        let alignment = line.alignment.unwrap_or(Alignment::Left);
        write_graphemes(
            buf,
            row_rect,
            || line.styled_graphemes(text.style),
            alignment,
        );
    }
}

/// Inner rect of a 1-cell bordered box, matching `Block::bordered().inner(area)`.
pub(crate) fn bordered_inner(area: Rect) -> Rect {
    let mut inner = area;
    inner.x = inner.x.saturating_add(1).min(inner.right());
    inner.width = inner.width.saturating_sub(1);
    inner.y = inner.y.saturating_add(1).min(inner.bottom());
    inner.height = inner.height.saturating_sub(1);
    inner.width = inner.width.saturating_sub(1);
    inner.height = inner.height.saturating_sub(1);
    inner
}

/// Paint a plain 1-cell border with a top-left title, matching
/// `Block::bordered().border_style(border_style).title(title)`.
pub(crate) fn draw_bordered_box(
    buf: &mut Buffer,
    area: Rect,
    border_style: Style,
    title: Line<'_>,
) {
    let area = area.intersection(buf.area);
    if area.is_empty() {
        return;
    }
    let border = ratatui_core::symbols::border::PLAIN;
    let left = area.left();
    let top = area.top();
    let right = area.right().saturating_sub(1);
    let bottom = area.bottom().saturating_sub(1);
    for y in top..=bottom {
        buf[(left, y)]
            .set_symbol(border.vertical_left)
            .set_style(border_style);
        buf[(right, y)]
            .set_symbol(border.vertical_right)
            .set_style(border_style);
    }
    for x in left..=right {
        buf[(x, top)]
            .set_symbol(border.horizontal_top)
            .set_style(border_style);
        buf[(x, bottom)]
            .set_symbol(border.horizontal_bottom)
            .set_style(border_style);
    }
    buf[(right, bottom)]
        .set_symbol(border.bottom_right)
        .set_style(border_style);
    buf[(right, top)]
        .set_symbol(border.top_right)
        .set_style(border_style);
    buf[(left, bottom)]
        .set_symbol(border.bottom_left)
        .set_style(border_style);
    buf[(left, top)]
        .set_symbol(border.top_left)
        .set_style(border_style);

    let title_area = Rect {
        x: left.saturating_add(1),
        y: top,
        width: area.width.saturating_sub(2),
        height: 1,
    };
    if !title_area.is_empty() {
        let title_width = u16::try_from(title.width()).unwrap_or(u16::MAX);
        let title_rect = Rect {
            width: title_width.min(title_area.width),
            ..title_area
        };
        ratatui_core::widgets::Widget::render(&title, title_rect, buf);
    }
}

/// Paint `line` into the first row of `rect` exactly as `Paragraph::new(line)` renders it: the
/// line's own style and alignment, cut at the row's width, nothing padded.
pub(crate) fn paint_line_in(buf: &mut Buffer, rect: Rect, line: &Line<'_>) {
    let row = rect.intersection(buf.area);
    if row.is_empty() {
        return;
    }
    let alignment = line.alignment.unwrap_or(Alignment::Left);
    write_graphemes(
        buf,
        row,
        || line.styled_graphemes(Style::default()),
        alignment,
    );
}

/// Write one row of graphemes exactly as a `Paragraph` without wrapping does: graphemes wider
/// than the row are skipped, the row is cut at the first that does not fit, zero-width ones
/// paint nothing, and each written cell takes its grapheme's symbol and is patched with its
/// style. Cells a wide grapheme covers are left as they were.
fn write_graphemes<'a, I>(
    buf: &mut Buffer,
    row: Rect,
    graphemes: impl Fn() -> I,
    alignment: Alignment,
) where
    I: Iterator<Item = ratatui_core::text::StyledGrapheme<'a>>,
{
    use ratatui_core::buffer::CellWidth;
    let max = row.width;
    let fitting = || {
        let mut used = 0u16;
        graphemes().map_while(move |grapheme| {
            let width = grapheme.symbol.cell_width();
            if width > max {
                // Wider than the whole row: skipped, and the row goes on.
                return Some(None);
            }
            if used + width > max {
                return None;
            }
            used += width;
            Some(Some((grapheme, width)))
        })
    };
    let mut x = match alignment {
        Alignment::Left => 0,
        _ => {
            let line_width: u16 = fitting().flatten().map(|(_, width)| width).sum();
            match alignment {
                Alignment::Center => (max / 2).saturating_sub(line_width / 2),
                Alignment::Right => max.saturating_sub(line_width),
                Alignment::Left => 0,
            }
        }
    };
    for (grapheme, width) in fitting().flatten() {
        if width == 0 {
            continue;
        }
        let symbol = if grapheme.symbol.is_empty() {
            " "
        } else {
            grapheme.symbol
        };
        buf[(row.x + x, row.y)]
            .set_symbol(symbol)
            .set_style(grapheme.style);
        x += width;
    }
}

pub(super) fn bound_line(line: Line<'static>, max_width: usize) -> Line<'static> {
    if line.width() <= max_width {
        return line;
    }
    // Collapse to a single truncated plain span (should be rare).
    let plain: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    let style = line
        .spans
        .first()
        .map(|s| strip_color(s.style))
        .unwrap_or_else(style_plain);
    Line::from(Span::styled(present_line(&plain, max_width), style))
}
