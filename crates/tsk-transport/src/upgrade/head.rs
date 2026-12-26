//! The head of an HTTP/1.1 message, read strictly: whatever a proxy in front could read another
//! way is refused.

use std::io::{self, Read};

/// The longest head, its blank line included. Nobody has proven to be tsk yet.
pub(super) const MAX_HEAD: usize = 8 * 1024;

#[derive(Debug)]
pub(super) enum HeadError {
    /// Longer than [`MAX_HEAD`].
    TooLong,
    Malformed,
    Io(io::Error),
}

#[derive(Debug)]
pub(super) struct Head {
    /// The request or status line.
    pub(super) start: String,
    headers: Vec<(String, String)>,
}

impl Head {
    /// Read a head, and what came after it in the same reads: that already belongs to the
    /// upgraded stream.
    pub(super) fn read(from: &mut impl Read) -> Result<(Self, Vec<u8>), HeadError> {
        let mut bytes = Vec::new();
        let mut chunk = [0; 1024];
        loop {
            let read = match from.read(&mut chunk) {
                Ok(0) => return Err(HeadError::Io(io::ErrorKind::UnexpectedEof.into())),
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(HeadError::Io(error)),
            };
            // The blank line may have begun in what was there before.
            let seen = bytes.len().saturating_sub(3);
            bytes.extend_from_slice(&chunk[..read]);
            let blank = bytes[seen..]
                .windows(4)
                .position(|four| four == b"\r\n\r\n")
                .map(|at| seen + at);
            match blank {
                Some(end) if end + 4 <= MAX_HEAD => {
                    let rest = bytes.split_off(end + 4);
                    bytes.truncate(end);
                    return Self::parse(&bytes)
                        .map(|head| (head, rest))
                        .ok_or(HeadError::Malformed);
                }
                None if bytes.len() < MAX_HEAD => {}
                _ => return Err(HeadError::TooLong),
            }
        }
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(bytes).ok()?;
        let mut lines = text.split("\r\n");
        let start = lines.next()?.to_string();
        // A lone CR or LF is a line end to some readers, and none here.
        let plain = |text: &str| !text.contains(|c: char| c.is_ascii_control() && c != '\t');
        if !plain(&start) {
            return None;
        }
        let headers = lines
            .map(|line| {
                let (name, value) = line.split_once(':')?;
                // Also refuses a line that continues the one before, and a space before the colon.
                let token = !name.is_empty() && name.bytes().all(is_token);
                (token && plain(value)).then(|| {
                    let value = value.trim_matches([' ', '\t']);
                    (name.to_ascii_lowercase(), value.to_string())
                })
            })
            .collect::<Option<_>>()?;
        Some(Self { start, headers })
    }

    /// The values of every header called `name`, given in lower case.
    fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        let named = self.headers.iter().filter(move |(found, _)| found == name);
        named.map(|(_, value)| value.as_str())
    }

    pub(super) fn has(&self, name: &str) -> bool {
        self.all(name).next().is_some()
    }

    /// The value of a header that is there exactly once.
    pub(super) fn only<'a>(&'a self, name: &'a str) -> Option<&'a str> {
        let mut values = self.all(name);
        values.next().filter(|_| values.next().is_none())
    }

    /// Whether it changes the connection to `protocol`.
    pub(super) fn upgrades_to(&self, protocol: &str) -> bool {
        let listed = |value: &str| {
            let mut options = value.split(',');
            options.any(|option| option.trim().eq_ignore_ascii_case("upgrade"))
        };
        self.all("connection").any(listed)
            && self
                .only("upgrade")
                .is_some_and(|named| named.eq_ignore_ascii_case(protocol))
    }
}

/// A character of a header name (RFC 9110, 5.6.2).
fn is_token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gives one byte at a time, so the blank line never comes in one read.
    struct Trickle<'a>(&'a [u8]);

    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let give = buf.len().min(1);
            self.0.read(&mut buf[..give])
        }
    }

    #[test]
    fn a_head_ends_at_its_blank_line_and_keeps_what_follows() {
        let sent = b"HTTP/1.1 101 Switching Protocols\r\nConnection: keep-alive, Upgrade\r\nUPGRADE:\ttsk-link \r\n\r\n{\"tsk_hello\"";
        let (head, rest) = Head::read(&mut &sent[..]).expect("head");
        assert_eq!(head.start, "HTTP/1.1 101 Switching Protocols");
        assert!(head.upgrades_to("tsk-link"));
        assert!(!head.upgrades_to("websocket"));
        assert_eq!(rest, b"{\"tsk_hello\"");
        let (head, rest) = Head::read(&mut Trickle(sent)).expect("head");
        assert!(head.upgrades_to("tsk-link") && rest.is_empty());
    }

    #[test]
    fn a_header_given_twice_is_not_the_only_one() {
        let sent = b"GET / HTTP/1.1\r\nHost: a\r\nhost: b\r\n\r\n";
        let (head, _) = Head::read(&mut &sent[..]).expect("head");
        assert!(head.has("host"));
        assert_eq!(head.only("host"), None);
    }

    #[test]
    fn a_head_that_can_be_read_two_ways_is_refused() {
        for lines in [
            "GET / HTTP/1.1\r\nHost : a",
            "GET / HTTP/1.1\r\nHost: a\r\n continued",
            "GET / HTTP/1.1\r\nHost: a\nOrigin: b",
            "GET / HTTP/1.1\r\nHost: a\rOrigin: b",
            "GET / HTTP/1.1\r\nno colon",
            "GET /\n HTTP/1.1\r\nHost: a",
        ] {
            let sent = format!("{lines}\r\n\r\n");
            let refused = Head::read(&mut sent.as_bytes()).expect_err(lines);
            assert!(matches!(refused, HeadError::Malformed), "{lines:?}");
        }
    }

    #[test]
    fn a_head_may_be_as_long_as_the_limit_and_no_longer() {
        let sent = |length: usize| {
            let frame = "GET / HTTP/1.1\r\nPad: \r\n\r\n".len();
            let pad = "a".repeat(length - frame);
            format!("GET / HTTP/1.1\r\nPad: {pad}\r\n\r\n")
        };
        assert!(Head::read(&mut sent(MAX_HEAD).as_bytes()).is_ok());
        let longer = Head::read(&mut sent(MAX_HEAD + 1).as_bytes());
        assert!(matches!(longer, Err(HeadError::TooLong)));
        // One that never ends is given up at the limit too.
        let endless = Head::read(&mut io::repeat(b'a'));
        assert!(matches!(endless, Err(HeadError::TooLong)));
    }
}
