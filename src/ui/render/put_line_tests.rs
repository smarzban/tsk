use ratatui_core::layout::{Alignment, Rect};
use ratatui_core::terminal::Frame;
use ratatui_core::text::{Line, Span};

use super::primitives::*;
use super::types::local_rect;
use super::*;
use ratatui_core::backend::TestBackend;
use ratatui_core::terminal::Terminal;

/// Independent reference using `ratatui_core::widgets::Widget::render` on `Line`
/// instead of our `paint_paragraph`/`write_graphemes` path.
fn paragraph_put_line_at(frame: &mut Frame<'_>, area: Rect, rect: Rect, line: Line<'static>) {
    use ratatui_core::widgets::Widget as _;
    let rect = local_rect(area, rect);
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let buf = frame.buffer_mut();
    let row = rect.intersection(buf.area);
    if row.is_empty() {
        return;
    }
    buf.set_style(row, Style::default());
    let w = rect.width as usize;
    if line.width() >= w {
        // `Line::render` skips from the left on overflowed Center/Right lines,
        // whereas `Paragraph` without wrapping starts at column 0 and clips right.
        let mut clipped = line;
        if clipped.width() > row.width as usize {
            clipped.alignment = Some(Alignment::Left);
        }
        (&clipped).render(row, buf);
        return;
    }
    let pad = w - line.width();
    let mut spans: Vec<Span<'static>> = line.spans.into_iter().collect();
    spans.push(Span::styled(" ".repeat(pad), style_plain()));
    let padded = Line::from(spans);
    (&padded).render(row, buf);
}

/// A screen already painted with styled cells, so untouched and patched cells show.
fn dirty(width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    terminal
        .draw(|frame| {
            let buf = frame.buffer_mut();
            for y in 0..height {
                for x in 0..width {
                    let cell = &mut buf[(x, y)];
                    cell.set_symbol(if (x + y) % 3 == 0 { "#" } else { "~" });
                    cell.set_style(
                        Style::default()
                            .fg(Color::Red)
                            .bg(Color::Blue)
                            .add_modifier(Modifier::ITALIC),
                    );
                }
            }
        })
        .expect("fill");
    terminal
}

fn paint(width: u16, area: Rect, rect: Rect, line: &Line<'static>, reference: bool) -> Buffer {
    let mut terminal = dirty(width, 4);
    let mut out = None;
    terminal
        .draw(|frame| {
            // Keep the dirty cells: draw starts from a reset buffer, so refill it.
            let buf = frame.buffer_mut();
            for y in 0..4 {
                for x in 0..width {
                    let cell = &mut buf[(x, y)];
                    cell.set_symbol(if (x + y) % 3 == 0 { "#" } else { "~" });
                    cell.set_style(
                        Style::default()
                            .fg(Color::Red)
                            .bg(Color::Blue)
                            .add_modifier(Modifier::ITALIC),
                    );
                }
            }
            if reference {
                paragraph_put_line_at(frame, area, rect, line.clone());
            } else {
                put_line_at(frame, area, rect, line);
            }
            out = Some(frame.buffer_mut().clone());
        })
        .expect("draw");
    out.expect("painted")
}

#[test]
fn put_line_at_paints_exactly_what_a_paragraph_painted() {
    let bold = Style::default().add_modifier(Modifier::BOLD);
    let dim = Style::default().add_modifier(Modifier::DIM);
    let reversed = Style::default().add_modifier(Modifier::REVERSED);
    let unbold = Style::default().remove_modifier(Modifier::ITALIC);
    // Lines where `ratatui_core::widgets::Widget::render` on `Line` matches `Paragraph`
    // cell-for-cell (wide CJK trailing cells, zero-width graphemes, and overflowed
    // Center/Right differ in `Line::render` and are asserted explicitly below).
    let lines: Vec<Line<'static>> = vec![
        Line::from(""),
        Line::from("plain"),
        Line::from("exactly ten"),
        Line::from("a much longer line than any row here holds"),
        Line::from(vec![
            Span::styled("bold ", bold),
            Span::styled("dim", dim),
            Span::raw(" raw"),
        ]),
        Line::from(vec![Span::styled("line", bold), Span::raw(" styled")]).style(reversed),
        Line::from(vec![Span::styled("no italic", unbold)]).style(dim),
        Line::from("centered").alignment(Alignment::Center),
        Line::from("right").alignment(Alignment::Right),
        Line::from("centered and far too long to fit").alignment(Alignment::Center),
        Line::from("right and far too long to fit here").alignment(Alignment::Right),
        Line::from("tab\there esc\u{1b}[1m ctrl\u{7}"),
    ];
    let width = 24;
    let area = Rect::new(2, 1, 20, 3);
    let rects = [
        Rect::new(0, 0, 10, 1),
        Rect::new(3, 1, 7, 1),
        Rect::new(0, 2, 20, 1),
        Rect::new(18, 0, 6, 1),
        Rect::new(0, 0, 1, 1),
        Rect::new(0, 0, 2, 1),
        Rect::new(5, 1, 0, 1),
        Rect::new(4, 2, 3, 1),
    ];
    for line in &lines {
        for rect in rects {
            assert_eq!(
                paint(width, area, rect, line, false),
                paint(width, area, rect, line, true),
                "{line:?} in {rect:?}"
            );
        }
    }

    // `Paragraph` leaves hidden trailing cells behind wide graphemes untouched and skips
    // graphemes wider than the whole row, whereas `Line::render` resets trailing cells.
    let wide = Line::from("ab漢字かな wide");
    let wide_buf = paint(width, area, Rect::new(0, 0, 10, 1), &wide, false);
    assert_eq!(wide_buf[(2, 1)].symbol(), "a");
    assert_eq!(wide_buf[(3, 1)].symbol(), "b");
    assert_eq!(wide_buf[(4, 1)].symbol(), "漢");
    assert_eq!(wide_buf[(5, 1)].symbol(), "#");
    assert_eq!(wide_buf[(5, 1)].fg, Color::Red);
    assert_eq!(wide_buf[(6, 1)].symbol(), "字");
    assert_eq!(wide_buf[(8, 1)].symbol(), "か");
    assert_eq!(wide_buf[(10, 1)].symbol(), "な");
    assert_eq!(wide_buf[(12, 1)].symbol(), "~");

    // Grapheme wider than a 1-cell row is skipped so following ASCII still paints.
    let narrow = Line::from("漢x");
    let narrow_buf = paint(width, area, Rect::new(0, 0, 1, 1), &narrow, false);
    assert_eq!(narrow_buf[(2, 1)].symbol(), "x");

    // Zero-width graphemes are skipped (matching `Paragraph`), unlike `Line::render` which
    // keeps them attached to the preceding cell symbol.
    let zw = Line::from("zero\u{200b}width\u{200d}joins");
    let zw_buf = paint(width, area, Rect::new(0, 0, 10, 1), &zw, false);
    assert_eq!(zw_buf[(5, 1)].symbol(), "o");
    assert_eq!(zw_buf[(6, 1)].symbol(), "w");

    // Overflowed Center/Right clips from column 0 (matching `Paragraph`), not from the left.
    for aligned in [
        Line::from("centered").alignment(Alignment::Center),
        Line::from("right").alignment(Alignment::Right),
    ] {
        let overflow_buf = paint(width, area, Rect::new(18, 0, 6, 1), &aligned, false);
        assert_eq!(
            overflow_buf[(20, 1)].symbol(),
            aligned.spans[0].content.get(..1).unwrap()
        );
        assert_eq!(
            overflow_buf[(21, 1)].symbol(),
            aligned.spans[0].content.get(1..2).unwrap()
        );
    }
}

#[test]
fn clear_area_resets_intersection_only() {
    let mut buf = Buffer::with_lines(["xxxxx", "xxxxx", "xxxxx"]);
    buf[(1, 1)].set_style(style_bold());
    clear_area(&mut buf, Rect::new(1, 1, 10, 1));
    assert_eq!(buf[(0, 1)].symbol(), "x");
    assert_eq!(buf[(1, 1)].symbol(), " ");
    assert!(!buf[(1, 1)].modifier.contains(Modifier::BOLD));
    assert_eq!(buf[(4, 1)].symbol(), " ");
    assert_eq!(buf[(2, 0)].symbol(), "x");
    assert_eq!(buf[(2, 2)].symbol(), "x");
    // Fully out of bounds leaves everything untouched.
    clear_area(&mut buf, Rect::new(20, 20, 5, 5));
    assert_eq!(buf[(0, 1)].symbol(), "x");
}

#[test]
fn bordered_inner_and_box_match_plain_border_geometry() {
    assert_eq!(bordered_inner(Rect::new(0, 0, 0, 0)), Rect::new(0, 0, 0, 0));
    assert_eq!(bordered_inner(Rect::new(2, 3, 1, 1)), Rect::new(3, 4, 0, 0));
    assert_eq!(bordered_inner(Rect::new(2, 3, 2, 2)), Rect::new(3, 4, 0, 0));
    assert_eq!(
        bordered_inner(Rect::new(2, 3, 10, 6)),
        Rect::new(3, 4, 8, 4)
    );
    assert_eq!(
        bordered_inner(Rect::new(u16::MAX, u16::MAX, 1, 1)),
        Rect::new(u16::MAX, u16::MAX, 0, 0)
    );

    let mut buf = Buffer::empty(Rect::new(0, 0, 8, 3));
    draw_bordered_box(
        &mut buf,
        Rect::new(0, 0, 8, 3),
        style_dim(),
        Line::from(Span::styled(" Hi ", style_bold())),
    );
    let rows: Vec<String> = (0..3)
        .map(|y| (0..8).map(|x| buf[(x, y)].symbol()).collect())
        .collect();
    assert_eq!(rows, vec!["┌ Hi ──┐", "│      │", "└──────┘"]);
    assert!(buf[(0, 0)].modifier.contains(Modifier::DIM));
    assert!(buf[(2, 0)].modifier.contains(Modifier::BOLD));

    // 1x1 box keeps top-left corner without panicking.
    let mut tiny = Buffer::empty(Rect::new(0, 0, 1, 1));
    draw_bordered_box(
        &mut tiny,
        Rect::new(0, 0, 1, 1),
        style_dim(),
        Line::from("X"),
    );
    assert_eq!(tiny[(0, 0)].symbol(), "┌");

    // Wide and zero-width titles delegate directly to `Line`'s `Widget::render`,
    // matching `Block::bordered().title(...)`.
    let mut uni = Buffer::empty(Rect::new(0, 0, 8, 3));
    let title = Line::from("漢a\u{200b}b");
    draw_bordered_box(&mut uni, Rect::new(0, 0, 8, 3), style_dim(), title.clone());
    let mut expected_uni = Buffer::empty(Rect::new(0, 0, 8, 3));
    draw_bordered_box(
        &mut expected_uni,
        Rect::new(0, 0, 8, 3),
        style_dim(),
        Line::from(""),
    );
    ratatui_core::widgets::Widget::render(&title, Rect::new(1, 0, 4, 1), &mut expected_uni);
    assert_eq!(uni, expected_uni);
}

#[test]
fn paint_paragraph_applies_style_multiline_and_alignment() {
    let mut buf = Buffer::empty(Rect::new(0, 0, 8, 3));
    paint_paragraph(&mut buf, Rect::new(0, 0, 8, 2), "ab\ncd", style_dim());
    assert_eq!(buf[(0, 0)].symbol(), "a");
    assert_eq!(buf[(1, 0)].symbol(), "b");
    assert_eq!(buf[(7, 0)].symbol(), " ");
    assert!(buf[(7, 0)].modifier.contains(Modifier::DIM));
    assert_eq!(buf[(0, 1)].symbol(), "c");
    assert_eq!(buf[(1, 1)].symbol(), "d");
    assert!(!buf[(0, 2)].modifier.contains(Modifier::DIM));

    let mut aligned = Buffer::empty(Rect::new(0, 0, 6, 1));
    paint_paragraph(
        &mut aligned,
        Rect::new(0, 0, 6, 1),
        Line::from("ok").alignment(Alignment::Right),
        style_plain(),
    );
    let row: String = (0..6).map(|x| aligned[(x, 0)].symbol()).collect();
    assert_eq!(row, "    ok");
}
