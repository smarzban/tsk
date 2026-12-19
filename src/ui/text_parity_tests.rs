//! Differential tests for the allocation-free text measures: each one against the
//! `ratatui::text::Line`-based implementation it replaced, kept here as the oracle. The
//! golden fixtures are mostly ASCII, so these sweep the Unicode cases they cannot: line
//! breaks, lone `\r`, tabs and other controls, CJK, ZWJ and variation-selector sequences,
//! combining marks.

use ratatui_core::text::Line;

use super::edit::{
    escaped_line_window, field_viewport, wrap_text, wrap_text_line_count, wrap_text_lines,
    EditBuffer,
};
use super::{char_display_width, display_width, escape_terminal_text, present_line, terminal_text};

/// The old `terminal_text`: one heap `Vec` per character.
fn legacy_terminal_text(value: &str) -> String {
    value
        .chars()
        .flat_map(|character| {
            if character.is_control() {
                format!("\\u{{{:04x}}}", character as u32)
                    .chars()
                    .collect::<Vec<_>>()
            } else {
                vec![character]
            }
        })
        .collect()
}

fn legacy_width(text: &str) -> usize {
    Line::from(text).width()
}

fn legacy_char_cells(character: char) -> usize {
    Line::from(character.to_string()).width()
}

fn legacy_present_line(value: &str, max_width: usize) -> String {
    let safe = legacy_terminal_text(value);
    if Line::from(safe.as_str()).width() <= max_width {
        return safe;
    }
    if max_width == 0 {
        return String::new();
    }
    let content_width = max_width.saturating_sub(Line::from("…").width());
    let mut out = String::new();
    let mut width: usize = 0;
    for character in safe.chars() {
        let character_width = Line::from(character.to_string()).width();
        if width.saturating_add(character_width) > content_width {
            break;
        }
        out.push(character);
        width += character_width;
    }
    out.push('…');
    out
}

fn legacy_field_viewport(value: &str, cursor: usize, width: usize) -> (String, usize) {
    if width == 0 {
        return (String::new(), 0);
    }
    let mut byte_of: Vec<usize> = value.char_indices().map(|(offset, _)| offset).collect();
    byte_of.push(value.len());
    let count = byte_of.len() - 1;
    let cursor = cursor.min(count);
    let run_width = |from: usize, to: usize| Line::from(&value[byte_of[from]..byte_of[to]]).width();
    let before_cursor = width - 1;
    let mut start = 0;
    while run_width(start, cursor) > before_cursor {
        start += 1;
    }
    let mut end = start;
    while end < count && run_width(start, end + 1) <= width {
        end += 1;
    }
    (
        value[byte_of[start]..byte_of[end]].to_string(),
        run_width(start, cursor),
    )
}

/// `(text, first_raw, last_raw, cell_of, width, starts_line, ends_line, end_cursor)`.
type LegacyRow = (String, usize, usize, Vec<usize>, usize, bool, bool, usize);

/// The old two-pass `wrap_text`, ten allocations a character.
fn legacy_wrap_text(value: &str, width: usize) -> Vec<LegacyRow> {
    let mut out: Vec<LegacyRow> = Vec::new();
    if width == 0 {
        return out;
    }
    let chars: Vec<char> = value.chars().collect();
    let mut lines: Vec<&[char]> = Vec::new();
    let mut from = 0usize;
    let mut scan = 0usize;
    while scan < chars.len() {
        if chars[scan] == '\r' || chars[scan] == '\n' {
            lines.push(&chars[from..scan]);
            scan += if chars[scan] == '\r' && chars.get(scan + 1) == Some(&'\n') {
                2
            } else {
                1
            };
            from = scan;
        } else {
            scan += 1;
        }
    }
    lines.push(&chars[from..]);
    let mut line_start = 0usize;
    for line in &lines {
        let line_opened_at = out.len();
        let items: Vec<(usize, char)> = line
            .iter()
            .enumerate()
            .map(|(offset, character)| (line_start + offset, *character))
            .collect();
        let mut next = 0usize;
        while next < items.len() {
            let mut end = next;
            let mut used = 0usize;
            let mut soft_break: Option<usize> = None;
            while end < items.len() {
                let character = items[end].1;
                let add: usize = legacy_terminal_text(&character.to_string())
                    .chars()
                    .map(legacy_char_cells)
                    .sum();
                if used + add > width && end > next {
                    end = soft_break.unwrap_or(end);
                    break;
                }
                used += add;
                if character.is_whitespace() {
                    soft_break = Some(end + 1);
                }
                end += 1;
                if used > width {
                    break;
                }
            }
            let mut text = String::new();
            let mut cell_of: Vec<usize> = Vec::new();
            let mut column = 0usize;
            for (_, character) in &items[next..end] {
                cell_of.push(column);
                for painted in legacy_terminal_text(&character.to_string()).chars() {
                    text.push(painted);
                    column += legacy_char_cells(painted);
                }
            }
            let last_raw = items[end - 1].0;
            out.push((
                text,
                items[next].0,
                last_raw,
                cell_of,
                column,
                next == 0,
                false,
                last_raw + 1,
            ));
            next = end;
        }
        if out.len() == line_opened_at {
            out.push((
                String::new(),
                line_start,
                line_start,
                Vec::new(),
                0,
                true,
                false,
                line_start,
            ));
        }
        let end = line_start + line.len();
        let break_width = if end < chars.len() {
            usize::from(chars[end] == '\r' && chars.get(end + 1) == Some(&'\n')) + 1
        } else {
            0
        };
        if let Some(last) = out.last_mut() {
            last.6 = true;
            last.7 = end + break_width;
        }
        line_start = end + break_width;
    }
    out
}

fn corpus() -> Vec<String> {
    let mut corpus: Vec<String> = [
        "",
        " ",
        "plain ascii title",
        "trailing space ",
        "  leading",
        "a\nb",
        "a\r\nb",
        "lone\rcarriage",
        "ends with break\n",
        "ends with pair\r\n",
        "\n\n\r\n\r",
        "tab\there and\tthere",
        "bell\u{7} escape\u{1b}[31m del\u{7f} c1\u{85}\u{9b}",
        "日本語のタイトル テスト",
        "你好世界你好世界你好世界",
        "café naïve résumé",
        "e\u{301}\u{301} combining",
        "family 👨\u{200d}👩\u{200d}👧\u{200d}👦 zwj",
        "woman 👩\u{200d}💻 technologist",
        "heart \u{2764}\u{fe0f} vs16 and text \u{2764}\u{fe0e}",
        "flags 🇯🇵🇫🇷 regional",
        "keycap 1\u{fe0f}\u{20e3}",
        "soft\u{ad}hyphen zero\u{200b}width",
        "rtl \u{202e}override\u{202c} done",
        "fullwidth ＡＢＣ\u{3000}space",
        "mixed 日本 ascii 🚀 tab\t end",
        "averyveryverylongwordwithoutanyspacesatalltoforceahardbreak",
        "…ellipsis…",
    ]
    .iter()
    .map(|text| (*text).to_string())
    .collect();
    corpus.push("word ".repeat(40));
    corpus.push("日本語 ".repeat(30));
    corpus.push("👩\u{200d}💻".repeat(12));
    corpus
}

#[test]
fn char_display_width_matches_ratatui_for_every_scalar() {
    for code in (0u32..=0x10FFFF).filter(|code| !(0xD800..=0xDFFF).contains(code)) {
        let character = char::from_u32(code).expect("scalar value");
        assert_eq!(
            char_display_width(character),
            legacy_char_cells(character),
            "U+{code:04X}"
        );
    }
}

#[test]
fn display_width_matches_ratatui_line_width() {
    for text in corpus() {
        assert_eq!(display_width(&text), legacy_width(&text), "{text:?}");
    }
}

#[test]
fn escape_and_present_line_match_the_old_presenters() {
    for text in corpus() {
        assert_eq!(
            terminal_text(&text),
            legacy_terminal_text(&text),
            "{text:?}"
        );
        assert_eq!(
            escape_terminal_text(&text),
            legacy_terminal_text(&text),
            "{text:?}"
        );
        for width in 0..=40 {
            assert_eq!(
                present_line(&text, width),
                legacy_present_line(&text, width),
                "{text:?} at {width}"
            );
        }
    }
}

#[test]
fn wrap_text_matches_the_old_two_pass_wrap() {
    for text in corpus() {
        for width in 0..=24 {
            let rows: Vec<LegacyRow> = wrap_text(&text, width)
                .into_iter()
                .map(|row| {
                    (
                        row.text,
                        row.first_raw,
                        row.last_raw,
                        row.cell_of,
                        row.width,
                        row.starts_line,
                        row.ends_line,
                        row.end_cursor,
                    )
                })
                .collect();
            assert_eq!(rows, legacy_wrap_text(&text, width), "{text:?} at {width}");
        }
    }
}

/// One engine: the painting and counting views are projections of `wrap_text`.
#[test]
fn wrap_views_are_projections_of_wrap_text() {
    for text in corpus() {
        for width in 0..=24 {
            let rows = wrap_text(&text, width);
            let lines = wrap_text_lines(&text, width);
            assert_eq!(
                lines.iter().map(|line| line.as_ref()).collect::<Vec<_>>(),
                rows.iter().map(|row| row.text.as_str()).collect::<Vec<_>>(),
                "{text:?} at {width}"
            );
            assert_eq!(wrap_text_line_count(&text, width), rows.len());
        }
    }
}

#[test]
fn field_viewport_and_line_window_match_the_old_measure() {
    for text in corpus() {
        let escaped = legacy_terminal_text(&text);
        let count = escaped.chars().count();
        for width in 0..=16 {
            for cursor in 0..=count + 1 {
                assert_eq!(
                    field_viewport(&escaped, cursor, width),
                    legacy_field_viewport(&escaped, cursor, width),
                    "{escaped:?} cursor {cursor} width {width}"
                );
            }
        }
        let raw_count = text.chars().count();
        for width in 1..=16 {
            for cursor in 0..=raw_count {
                let before: String = text.chars().take(cursor).collect();
                let escaped_cursor = legacy_terminal_text(&before).chars().count();
                let (window, column) = legacy_field_viewport(&escaped, escaped_cursor, width);
                assert_eq!(
                    escaped_line_window(&EditBuffer::new(&text, cursor), width),
                    (window, u16::try_from(column).unwrap_or(u16::MAX)),
                    "{text:?} cursor {cursor} width {width}"
                );
            }
        }
    }
}
