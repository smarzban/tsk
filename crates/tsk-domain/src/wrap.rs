//! The one wrap engine shared by the board, task page, and CLI presenters.

use std::borrow::Cow;

use crate::text::{escape_terminal_text, escaped_char_width, push_escaped};

/// One wrapped row of a value: the escaped text as painted, plus everything cursor
/// mapping and vertical navigation need to translate between raw character positions
/// and painted cells.
#[derive(Debug, Clone)]
pub struct WrappedRow {
    /// Escaped text as painted.
    pub text: String,
    /// Raw scalar index of this row's first and last characters (inclusive).
    /// A blank line's row carries no characters: both equal the line's start.
    pub first_raw: usize,
    pub last_raw: usize,
    /// Cell offset of each raw character on this row, in row order; length equals
    /// the number of raw characters living here.
    pub cell_of: Vec<usize>,
    /// Total display width of the row in terminal cells.
    pub width: usize,
    /// The row opens a logical line (its own line's first row).
    pub starts_line: bool,
    /// The row closes a logical line: the next row begins a new line.
    pub ends_line: bool,
    /// Insertion index just past this row: `last_raw + 1`, or past the whole break
    /// when the row closes its line (a pair counts as two).
    pub end_cursor: usize,
}

impl WrappedRow {
    /// Raw cursor index for a target column on this row, clamped into it. A
    /// column past the row's end resolves past its last character -- and past
    /// its whole break when the row closes the line, so a caret parked at a
    /// row's end never sits inside a `\r\n` pair. A row that continues the
    /// line instead clamps ONTO its last character: its `end_cursor` names the
    /// NEXT row's first character, and returning it would make locate paint the
    /// caret on that row, skipping the one the move targeted.
    pub fn cursor_at(&self, column: usize) -> usize {
        if self.cell_of.is_empty() || column < self.cell_of[0] {
            return self.first_raw;
        }
        let offset = self
            .cell_of
            .iter()
            .rposition(|start| *start <= column)
            .unwrap_or(0);
        if offset == self.cell_of.len() - 1 && column >= self.width {
            if self.ends_line {
                self.end_cursor
            } else {
                self.last_raw
            }
        } else {
            self.first_raw + offset
        }
    }
}

/// One row of [`WrapRows`]: where it sits in the raw value and what it paints, with nothing
/// copied. `text` is the raw slice; painters escape it ([`crate::text::escape_terminal_text`]).
#[derive(Debug, Clone, Copy)]
pub struct WrapSpan<'a> {
    /// The raw characters living on this row, unescaped.
    pub text: &'a str,
    /// Raw scalar index of the row's first character, or the line's start for a blank row.
    pub first_raw: usize,
    /// Number of raw characters on the row; 0 only for a blank line's row.
    pub chars: usize,
    /// Painted width in terminal cells, after escaping.
    pub width: usize,
    pub starts_line: bool,
    pub ends_line: bool,
    /// Width of the break after a line-closing row: 0 mid-line, 1 for a lone `\n`/`\r`, 2
    /// for a consumed `\r\n` pair.
    pub break_width: usize,
}

impl WrapSpan<'_> {
    fn last_raw(&self) -> usize {
        self.first_raw + self.chars.saturating_sub(1)
    }

    fn end_cursor(&self) -> usize {
        self.first_raw + self.chars + if self.ends_line { self.break_width } else { 0 }
    }
}

/// The one wrap engine: walks `value` and yields its rows of at most `width` display cells,
/// preferring word boundaries. A row that cannot fit the next character breaks after its
/// last whitespace character, and only a run with no whitespace at all (or a single
/// character wider than the whole allocation) hard-breaks at the cell edge.
///
/// Splitting on breaks happens first and escaping second, over the crate's one definition of
/// a break ([`crate::text::split_line_breaks`]); wrapping measures accumulated DISPLAY WIDTH of
/// the escaped characters, not scalar count, so double-width glyphs move whole to the next row
/// instead of being clipped away. [`wrap_text`], [`wrap_text_lines`] and
/// [`wrap_text_line_count`] are views of this one iterator.
pub struct WrapRows<'a> {
    value: &'a str,
    width: usize,
    /// Byte range of the current logical line, and the width of the break after it.
    line_end: usize,
    break_width: usize,
    /// Byte and raw scalar index where the next row starts.
    row_byte: usize,
    row_raw: usize,
    line_has_row: bool,
    done: bool,
}

impl<'a> WrapRows<'a> {
    pub fn new(value: &'a str, width: usize) -> Self {
        let mut rows = Self {
            value,
            width,
            line_end: 0,
            break_width: 0,
            row_byte: 0,
            row_raw: 0,
            line_has_row: false,
            done: width == 0,
        };
        rows.open_line(0);
        rows
    }

    /// Start the logical line at byte `from`: find its end and the break that closes it.
    fn open_line(&mut self, from: usize) {
        self.row_byte = from;
        self.line_has_row = false;
        match self.value[from..].find(['\r', '\n']) {
            Some(offset) => {
                self.line_end = from + offset;
                self.break_width = if self.value[self.line_end..].starts_with("\r\n") {
                    2
                } else {
                    1
                };
            }
            None => {
                self.line_end = self.value.len();
                self.break_width = 0;
            }
        }
    }

    /// The row just yielded closed its line: move past the break, or finish.
    fn close_line(&mut self) {
        if self.line_end == self.value.len() {
            self.done = true;
        } else {
            // A break is ASCII, so its bytes and its scalars count the same.
            self.row_raw += self.break_width;
            self.open_line(self.line_end + self.break_width);
        }
    }
}

impl<'a> Iterator for WrapRows<'a> {
    type Item = WrapSpan<'a>;

    fn next(&mut self) -> Option<WrapSpan<'a>> {
        if self.done {
            return None;
        }
        if self.row_byte == self.line_end {
            // Only a line with no row yet reaches here: a blank line paints its own empty row.
            let span = WrapSpan {
                text: "",
                first_raw: self.row_raw,
                chars: 0,
                width: 0,
                starts_line: true,
                ends_line: true,
                break_width: self.break_width,
            };
            self.close_line();
            return Some(span);
        }
        // Fill until the next character would overflow, then prefer the last whitespace
        // already scanned; a run with none hard-breaks before the overflowing character. A
        // single character wider than the whole allocation keeps its own row (an empty row is
        // never yielded); the painter clips it.
        let start = self.row_byte;
        let mut end = start;
        let mut chars = 0usize;
        let mut used = 0usize;
        // (end byte, chars, width) just past the last whitespace on the row.
        let mut soft_break: Option<(usize, usize, usize)> = None;
        for (offset, character) in self.value[start..self.line_end].char_indices() {
            let add = escaped_char_width(character);
            if used + add > self.width && chars > 0 {
                if let Some((soft_end, soft_chars, soft_used)) = soft_break {
                    (end, chars, used) = (soft_end, soft_chars, soft_used);
                }
                break;
            }
            used += add;
            chars += 1;
            end = start + offset + character.len_utf8();
            if character.is_whitespace() {
                soft_break = Some((end, chars, used));
            }
            if used > self.width {
                break;
            }
        }
        let span = WrapSpan {
            text: &self.value[start..end],
            first_raw: self.row_raw,
            chars,
            width: used,
            starts_line: !self.line_has_row,
            ends_line: end == self.line_end,
            break_width: if end == self.line_end {
                self.break_width
            } else {
                0
            },
        };
        self.row_byte = end;
        self.row_raw += chars;
        self.line_has_row = true;
        if span.ends_line {
            self.close_line();
        }
        Some(span)
    }
}

/// Wrap `value` into rows of at most `width` display cells, with everything cursor mapping
/// needs. The rows are [`WrapRows`]' rows; see it for the wrapping rule.
pub fn wrap_text(value: &str, width: usize) -> Vec<WrappedRow> {
    WrapRows::new(value, width)
        .map(|span| {
            let mut text = String::with_capacity(span.text.len());
            let mut cell_of = Vec::with_capacity(span.chars);
            let mut column = 0usize;
            for character in span.text.chars() {
                cell_of.push(column);
                push_escaped(&mut text, character);
                column += escaped_char_width(character);
            }
            WrappedRow {
                text,
                first_raw: span.first_raw,
                last_raw: span.last_raw(),
                cell_of,
                width: span.width,
                starts_line: span.starts_line,
                ends_line: span.ends_line,
                end_cursor: span.end_cursor(),
            }
        })
        .collect()
}

/// The painted text of [`wrap_text`]'s rows, borrowed from `value` wherever a row holds no
/// control character. For callers that only paint.
pub fn wrap_text_lines(value: &str, width: usize) -> Vec<Cow<'_, str>> {
    WrapRows::new(value, width)
        .map(|span| escape_terminal_text(span.text))
        .collect()
}

/// How many rows [`wrap_text`] would produce, without building them.
pub fn wrap_text_line_count(value: &str, width: usize) -> usize {
    WrapRows::new(value, width).count()
}

/// Map a raw cursor index onto the wrapped layout: the row it paints on and the
/// cell column within that row.
///
/// Conventions shared with the line movements: a cursor sitting ON a break reads
/// as the line before it at its past-end column, except inside a `\r\n` pair,
/// where it is pinned to the line that follows at column 0.
pub fn locate_wrapped_cursor(rows: &[WrappedRow], cursor: usize) -> (usize, usize) {
    // 1. A character carries its cursor: the first row owning this raw index.
    for (index, row) in rows.iter().enumerate() {
        if !row.cell_of.is_empty() && row.first_raw <= cursor && cursor <= row.last_raw {
            let offset = cursor - row.first_raw;
            return (index, row.cell_of[offset]);
        }
    }
    // 2. A cursor sitting on the break itself -- on a lone `\n`, a lone `\r`, or
    // the `\r` that opens a consumed pair -- reads as the line's past-end column.
    for (index, row) in rows.iter().enumerate() {
        if row.ends_line && cursor == row.last_raw + 1 {
            return (index, row.width);
        }
    }
    // 3. At or before a line's start -- value start, right after a break, blank
    // line, or inside a `\r\n` pair (pinned forward): that line's first row, column 0.
    for (index, row) in rows.iter().enumerate() {
        if row.starts_line && cursor <= row.first_raw {
            return (index, 0);
        }
    }
    // 4. The value's very end.
    let last = rows.len().saturating_sub(1);
    (last, rows.get(last).map_or(0, |row| row.width))
}
