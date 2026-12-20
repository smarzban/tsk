//! Small shared text normalization, terminal escaping, width, and encoding helpers.

use std::borrow::Cow;

use unicode_width::UnicodeWidthStr;

/// Borrow a non-empty, trimmed string without allocating.
pub fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// Render untrusted values without allowing C0/C1 terminal control sequences through.
pub fn terminal_text(value: &str) -> String {
    escape_terminal_text(value).into_owned()
}

/// [`terminal_text`] without the copy when `value` holds no control character, which is
/// almost always: the escaped form is borrowed straight from `value`.
pub fn escape_terminal_text(value: &str) -> Cow<'_, str> {
    if !value.chars().any(char::is_control) {
        return Cow::Borrowed(value);
    }
    let mut out = String::with_capacity(value.len() + 8);
    for character in value.chars() {
        push_escaped(&mut out, character);
    }
    Cow::Owned(out)
}

/// Push one character as [`terminal_text`] paints it.
pub fn push_escaped(out: &mut String, character: char) {
    use std::fmt::Write;
    if character.is_control() {
        let _ = write!(out, "\\u{{{:04x}}}", character as u32);
    } else {
        out.push(character);
    }
}

/// Cells one character takes once [`terminal_text`] has escaped it.
pub fn escaped_char_width(character: char) -> usize {
    if character.is_control() {
        // `\u{` + at least four hex digits + `}`: ASCII, one cell each.
        let digits = (u32::BITS - (character as u32).leading_zeros()).div_ceil(4) as usize;
        4 + digits.max(4)
    } else {
        char_display_width(character)
    }
}

/// Display width of `text` in terminal cells: exactly what `ratatui`'s `Line::from(text).width()`
/// reports, without building the `Line`. Printable ASCII is one cell a byte; anything else is
/// measured as ratatui measures it, per line of `str::lines`, so a line break takes no cell.
pub fn display_width(text: &str) -> usize {
    if text.bytes().all(|byte| (b' '..=b'~').contains(&byte)) {
        return text.len();
    }
    text.lines().map(UnicodeWidthStr::width).sum()
}

/// Display width of one character, as `Line::from(character.to_string()).width()` reports
/// it. The string measure, not `UnicodeWidthChar`, so the two never disagree on a control
/// character.
pub fn char_display_width(character: char) -> usize {
    if (' '..='~').contains(&character) {
        return 1;
    }
    display_width(character.encode_utf8(&mut [0u8; 4]))
}

/// The one definition of a line break this crate uses: a `\r\n` pair, a lone `\n`, or a
/// lone `\r`, each ending one line.
///
/// Every place that has to know where a line ends reads this: the multiline presenters,
/// paste flattening, and line movements, which bound the current line by the same
/// characters so Home and End stay on the row the draft is painted on. They have to
/// agree, because the store keeps a pasted break **verbatim** in a Notes draft: a note
/// pasted from a CRLF source is stored with its pairs, so a presenter that only knew
/// `'\n'` would leave a `\u{000d}` escape dangling at the end of every rendered line,
/// and would not split a lone-`\r` note at all.
///
/// A `\r\n` pair is consumed whole, so no `\r` ever survives into a rendered line. This is
/// the only control character whose presentation differs from [`terminal_text`]'s escape:
/// a `\r` that is not a line break cannot exist under this definition.
///
/// Like `str::split`, a trailing break yields a final empty line, and an empty value yields
/// one empty line.
pub fn split_line_breaks(value: &str) -> impl Iterator<Item = &str> {
    let mut rest = Some(value);
    std::iter::from_fn(move || {
        let current = rest?;
        match current.find(['\n', '\r']) {
            Some(at) => {
                let width = if current[at..].starts_with("\r\n") {
                    2
                } else {
                    1
                };
                rest = Some(&current[at + width..]);
                Some(&current[..at])
            }
            None => {
                rest = None;
                Some(current)
            }
        }
    })
}

/// Standard Base64 (RFC 4648 with `=` padding) for OSC 52 and Windows payloads.
pub fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map(u32::from);
        let b2 = chunk.get(2).copied().map(u32::from);
        let n = (b0 << 16) | (b1.unwrap_or(0) << 8) | b2.unwrap_or(0);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if b1.is_some() {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if b2.is_some() {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine as _};

    #[test]
    fn base64_encode_matches_standard_rfc4648() {
        let all_bytes: Vec<u8> = (0u8..=255).collect();
        let cases: &[&[u8]] = &[
            b"",
            b"f",
            b"fo",
            b"foo",
            b"foob",
            b"fooba",
            b"foobar",
            "héllo 🦀 世界\n\t\r\0".as_bytes(),
            &all_bytes,
            &all_bytes[..254],
            &all_bytes[..255],
        ];
        for case in cases {
            let expected = STANDARD.encode(case);
            assert_eq!(base64_encode(case), expected, "len={}", case.len());
        }
    }
}
