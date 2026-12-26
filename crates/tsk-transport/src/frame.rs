//! One frame: a line of JSON. `serde_json` escapes every control character inside a string, so
//! a newline always ends a frame.

use std::io::{self, BufRead, Read};

/// The longest frame after the hellos, in bytes without its newline. A whole store crosses in
/// one, and a store is meant to stay near 10 MB.
pub const MAX_FRAME: usize = 64 * 1024 * 1024;

/// The longest hello. Whatever answers has not proven to be tsk yet, so it gets little room.
pub const MAX_HELLO: usize = 64 * 1024;

/// The next frame without its newline, `None` at a clean end of the stream. A longer frame than
/// `max` and a stream that ends inside a frame are errors.
pub(crate) fn read_frame(reader: &mut impl BufRead, max: usize) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    let limit = max as u64 + 1;
    if reader.by_ref().take(limit).read_until(b'\n', &mut line)? == 0 {
        return Ok(None);
    }
    if line.last() == Some(&b'\n') {
        line.pop();
        return Ok(Some(line));
    }
    Err(if line.len() > max {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("a message is longer than {max} bytes"),
        )
    } else {
        io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the stream ended inside a message",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_lines_up_to_the_limit() {
        let mut input = io::Cursor::new(b"one\n\nfour\n".to_vec());
        for expected in [&b"one"[..], b"", b"four"] {
            assert_eq!(
                read_frame(&mut input, 4).expect("frame").as_deref(),
                Some(expected)
            );
        }
        assert_eq!(read_frame(&mut input, 4).expect("end"), None);
    }

    #[test]
    fn a_long_or_cut_off_frame_is_an_error() {
        let long = read_frame(&mut io::Cursor::new(b"fives\n"), 4).expect_err("too long");
        assert_eq!(long.kind(), io::ErrorKind::InvalidData);
        let cut = read_frame(&mut io::Cursor::new(b"cut"), 4).expect_err("cut off");
        assert_eq!(cut.kind(), io::ErrorKind::UnexpectedEof);
    }
}
