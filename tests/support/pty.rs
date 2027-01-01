use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use unicode_width::UnicodeWidthChar;

static SEQ: AtomicU64 = AtomicU64::new(0);

/// A fresh scratch root under the system temp dir, unique per process and call.
pub fn scratch_root(label: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "tsk-pty-{label}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).unwrap();
    root
}

/// Clear the host context a child would otherwise inherit: the developer's own Herdr pane
/// (`HERDR_ENV`, pane and workspace ids) or Rex terminal (`REX_SESSION`, `REX_BLOCK`) and any `HERDR_PLUGIN_CONTEXT_JSON` a sibling test
/// set under its env lock while this one spawned. The context key is removed by name: a
/// sibling may set it after the snapshot below. The home is one under `root` too: a verb on a
/// terminal looks for outdated agent skills there, and must not find the developer's own.
/// Callers pass what they need in `envs`.
fn clear_host_env(command: &mut Command, root: &Path) {
    command.env_remove("HERDR_PLUGIN_CONTEXT_JSON");
    command.env("HOME", root.join("home"));
    for key in [
        "TSK_AGENT",
        "TSK_HOME",
        "PI_CODING_AGENT_DIR",
        "PI_CONFIG_DIR",
        "PI_PROFILE",
        "OMP_PROFILE",
    ] {
        command.env_remove(key);
    }
    for (key, _) in std::env::vars_os() {
        let key_text = key.to_string_lossy();
        if key_text.starts_with("HERDR_") || key_text.starts_with("REX_") {
            command.env_remove(key);
        }
    }
}

/// Run `tsk` with a terminal stdin but captured stdout. This distinguishes the
/// production stdout terminal check from an accidental stdin check.
#[allow(dead_code)]
pub fn run_with_tty_stdin_and_piped_output(
    root: &Path,
    cwd: &Path,
    args: &[&str],
    rows: u16,
    cols: u16,
) -> Output {
    let mut master = -1;
    let mut slave = -1;
    let mut size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: openpty initializes valid descriptors; size is live for the call.
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &raw mut size,
            )
        },
        0
    );
    // SAFETY: each descriptor has one owned File after a successful openpty.
    let _master = unsafe { File::from_raw_fd(master) };
    let input = unsafe { File::from_raw_fd(slave) };
    let mut command = Command::new(env!("CARGO_BIN_EXE_tsk"));
    clear_host_env(&mut command, root);
    command
        .args(args)
        .current_dir(cwd)
        .env("TSK_STATE_DIR", root.join("state"))
        .env("TSK_NO_UPDATE_CHECK", "1")
        .env_remove("TSK_MODE")
        .env("TERM", "xterm-256color")
        .stdin(Stdio::from(input))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap()
}

// Crossterm writes ESC [ ? u ESC [ c once to probe kitty keyboard support. Replying with
// DA1 alone (no kitty flags response) makes it return Ok(false) immediately, matching a
// non-kitty terminal without waiting for the 2s timeout.
const KEYBOARD_QUERY: &[u8] = b"\x1b[?u\x1b[c";
const DA1_REPLY: &[u8] = b"\x1b[?62;c";

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Where on the screen a text is: row and column.
type Places = Vec<(usize, usize)>;

/// What the terminal shows, as far as ratatui paints: it jumps over every cell that stays as it
/// is, so words that a person reads side by side do not arrive side by side. A command that
/// prints line by line needs none of this.
struct Screen {
    rows: Vec<Vec<char>>,
    row: usize,
    column: usize,
    /// The start of an escape sequence or of a character, until the rest of it comes.
    unread: Vec<u8>,
    looked_for: String,
    /// Where it was when the last frame ended.
    was_at: Places,
    /// A frame put it where it was not one frame before.
    appeared: bool,
    /// Nothing was painted since the last frame ended.
    is_whole: bool,
}

/// The second cell of a wide character.
const COVERED: char = '\0';

impl Screen {
    fn new(rows: u16, cols: u16) -> Screen {
        Screen {
            rows: vec![vec![' '; cols.into()]; rows.into()],
            row: 0,
            column: 0,
            unread: Vec::new(),
            looked_for: String::new(),
            was_at: Vec::new(),
            appeared: false,
            is_whole: false,
        }
    }

    /// Have `appeared` say whether `text` comes from now on. What is there already does not count.
    fn look_for(&mut self, text: &str) {
        self.looked_for = text.to_string();
        self.was_at = self.places(text);
        self.appeared = false;
    }

    fn places(&self, text: &str) -> Places {
        let wanted: Vec<char> = text.chars().collect();
        if wanted.is_empty() {
            return Vec::new();
        }
        let starts = |row: &[char]| -> Vec<usize> {
            let shown: Vec<(usize, char)> = row
                .iter()
                .copied()
                .enumerate()
                .filter(|(_, letter)| *letter != COVERED)
                .collect();
            shown
                .windows(wanted.len())
                .filter(|cells| cells.iter().map(|(_, letter)| letter).eq(&wanted))
                .map(|cells| cells[0].0)
                .collect()
        };
        self.rows
            .iter()
            .enumerate()
            .flat_map(|(row, cells)| starts(cells).into_iter().map(move |column| (row, column)))
            .collect()
    }

    fn feed(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.unread.push(*byte);
            if self.unread[0] == 0x1b {
                if ends_escape(&self.unread) {
                    let sequence = std::mem::take(&mut self.unread);
                    self.escape(&sequence);
                }
                continue;
            }
            match std::str::from_utf8(&self.unread) {
                Ok(text) => {
                    let letter = text.chars().next().expect("a character");
                    self.unread.clear();
                    self.print(letter);
                }
                Err(error) if error.error_len().is_some() => self.unread.clear(),
                // The rest of it comes with the next byte.
                Err(_) => {}
            }
        }
    }

    fn print(&mut self, letter: char) {
        self.is_whole = false;
        match letter {
            '\r' => self.column = 0,
            '\n' => {
                self.row += 1;
                if self.row >= self.rows.len() {
                    let blank = vec![' '; self.rows[0].len()];
                    self.rows.remove(0);
                    self.rows.push(blank);
                    self.row = self.rows.len() - 1;
                }
            }
            _ => {
                let width = letter.width().unwrap_or(0);
                for (at, shown) in std::iter::once(letter)
                    .chain(std::iter::repeat(COVERED))
                    .take(width)
                    .enumerate()
                {
                    let cell = self.rows[self.row].get_mut(self.column + at);
                    if let Some(cell) = cell {
                        *cell = shown;
                    }
                }
                self.column += width;
            }
        }
    }

    fn escape(&mut self, sequence: &[u8]) {
        let Some((kind, arguments)) = sequence
            .strip_prefix(b"\x1b[")
            .and_then(|rest| rest.split_last())
        else {
            return;
        };
        let arguments = String::from_utf8_lossy(arguments);
        let number = |at: usize| -> usize {
            let given = arguments.split(';').nth(at);
            given.and_then(|given| given.parse().ok()).unwrap_or(0)
        };
        let blank_from = |cells: &mut [char], from: usize| {
            let from = from.min(cells.len());
            cells[from..].fill(' ');
        };
        match (*kind, &*arguments) {
            (b'H' | b'f', _) => {
                self.row = number(0).max(1).min(self.rows.len()) - 1;
                self.column = number(1).max(1) - 1;
            }
            (b'K', "" | "0") => blank_from(&mut self.rows[self.row], self.column),
            (b'K', "2") => blank_from(&mut self.rows[self.row], 0),
            (b'J', "" | "0") => {
                blank_from(&mut self.rows[self.row], self.column);
                for cells in &mut self.rows[self.row + 1..] {
                    blank_from(cells, 0);
                }
            }
            (b'J', "2") | (b'h' | b'l', "?1049") => {
                for cells in &mut self.rows {
                    blank_from(cells, 0);
                }
            }
            // ratatui shows or hides the cursor once a frame is painted.
            (b'h' | b'l', "?25") => {
                let places = self.places(&self.looked_for);
                self.is_whole = true;
                self.appeared |= places.iter().any(|place| !self.was_at.contains(place));
                self.was_at = places;
            }
            _ => {}
        }
    }
}

/// Whether the escape sequence that starts `bytes` is complete.
fn ends_escape(bytes: &[u8]) -> bool {
    match bytes {
        [_] | [_, b'[' | b']' | b'P' | b'_' | b'(' | b')'] => false,
        [_, b'[', .., last] => (0x40..=0x7e).contains(last),
        [_, b']' | b'P' | b'_', .., last] => {
            *last == 0x07 || (bytes.len() > 3 && bytes.ends_with(b"\x1b\\"))
        }
        _ => true,
    }
}

pub struct Session {
    child: Child,
    tty: Option<File>,
    root: PathBuf,
    query_tail: Vec<u8>,
    pending_replies: usize,
    reply_to_queries: bool,
    screen: Screen,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        // Close the PTY master before waiting: on macOS, a killed session leader closing
        // its PTY slave can block in kernel ttydrain() while the master stays open with
        // unread output, deadlocking `child.wait()`.
        drop(self.tty.take());
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Session {
    /// Spawn `tsk args...` in `cwd` on a `cols`×`rows` PTY with `TSK_STATE_DIR` under
    /// `root/state` and the update check off. The session owns `root` and removes it on drop.
    pub fn spawn(
        root: PathBuf,
        cwd: &Path,
        args: &[&str],
        envs: &[(&str, &OsStr)],
        rows: u16,
        cols: u16,
    ) -> Session {
        Session::spawn_with_output(root, cwd, args, envs, (rows, cols), None, None)
    }

    /// [`Session::spawn`] with stdout or stderr sent to a file instead of the terminal.
    pub fn spawn_with_output(
        root: PathBuf,
        cwd: &Path,
        args: &[&str],
        envs: &[(&str, &OsStr)],
        (rows, cols): (u16, u16),
        stdout: Option<File>,
        stderr: Option<File>,
    ) -> Session {
        let mut master = -1;
        let mut slave = -1;
        let mut size = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: openpty initializes valid descriptors; size is live for the call.
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &raw mut size,
                )
            },
            0
        );
        // SAFETY: each descriptor has one owned File, and is valid after openpty.
        let tty = unsafe { File::from_raw_fd(master) };
        let input = unsafe { File::from_raw_fd(slave) };
        // SAFETY: prevent the child from retaining an extra master/slave across exec.
        unsafe {
            assert_ne!(libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC), -1);
            assert_ne!(libc::fcntl(slave, libc::F_SETFD, libc::FD_CLOEXEC), -1);
        }
        let mut command = Command::new(env!("CARGO_BIN_EXE_tsk"));
        clear_host_env(&mut command, &root);
        command
            .args(args)
            .current_dir(cwd)
            .env("TSK_STATE_DIR", root.join("state"))
            .env("TSK_NO_UPDATE_CHECK", "1")
            .env_remove("TSK_MODE")
            .env("TERM", "xterm-256color")
            .stdin(Stdio::from(input.try_clone().unwrap()))
            .stdout(Stdio::from(
                stdout.unwrap_or_else(|| input.try_clone().unwrap()),
            ))
            .stderr(Stdio::from(stderr.unwrap_or(input)));
        for (key, value) in envs {
            command.env(key, value);
        }
        // SAFETY: only async-signal-safe system calls run before exec; stdin is the PTY slave.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        // SAFETY: fcntl changes only this valid owned PTY descriptor's file status flags.
        unsafe {
            let flags = libc::fcntl(tty.as_raw_fd(), libc::F_GETFL);
            assert_ne!(
                libc::fcntl(tty.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK),
                -1
            );
        }
        Session {
            child,
            tty: Some(tty),
            root,
            query_tail: Vec::new(),
            pending_replies: 0,
            reply_to_queries: true,
            screen: Screen::new(rows, cols),
        }
    }

    /// Leave terminal capability probes unanswered, simulating a terminal that lets
    /// crossterm's keyboard-enhancement query time out.
    #[allow(dead_code)]
    pub fn without_query_replies(mut self) -> Session {
        self.reply_to_queries = false;
        self
    }

    fn tty(&mut self) -> &mut File {
        self.tty.as_mut().expect("session tty open")
    }

    fn flush_replies(&mut self) {
        while self.pending_replies > 0 {
            match self.tty().write_all(DA1_REPLY) {
                Ok(()) => self.pending_replies -= 1,
                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                Err(_) => {
                    self.pending_replies = 0;
                    break;
                }
            }
        }
    }

    fn read_tty(&mut self, buf: &mut [u8]) -> usize {
        if self.reply_to_queries {
            self.flush_replies();
        }
        let Ok(n) = self.tty().read(buf) else {
            return 0;
        };
        self.screen.feed(&buf[..n]);
        if n > 0 && self.reply_to_queries {
            let mut window = Vec::with_capacity(self.query_tail.len() + n);
            window.extend_from_slice(&self.query_tail);
            window.extend_from_slice(&buf[..n]);
            let mut rest = window.as_slice();
            while let Some(pos) = find_subslice(rest, KEYBOARD_QUERY) {
                self.pending_replies += 1;
                rest = &rest[pos + KEYBOARD_QUERY.len()..];
            }
            let keep = rest.len().min(KEYBOARD_QUERY.len() - 1);
            self.query_tail.clear();
            self.query_tail
                .extend_from_slice(&rest[rest.len() - keep..]);
            self.flush_replies();
        }
        n
    }

    /// Read the terminal until `needle` paints, panicking with the output after a minute: a
    /// loaded suite can take many seconds to start and paint a debug board. It counts when it
    /// arrives in one piece, and when a frame completes it on the screen. One that is there from
    /// before and stays does not. Gives back the output as it came.
    pub fn output_until(&mut self, needle: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut out = String::new();
        self.screen.look_for(needle);
        while Instant::now() < deadline {
            let mut bytes = [0; 8192];
            let n = self.read_tty(&mut bytes);
            if n > 0 {
                out.push_str(&String::from_utf8_lossy(&bytes[..n]));
            }
            if out.contains(needle) || self.screen.appeared {
                return out;
            }
            if n == 0 {
                if let Some(status) = self.child.try_wait().unwrap() {
                    // Drain any output written between the previous read and child exit.
                    loop {
                        let extra = self.read_tty(&mut bytes);
                        if extra == 0 {
                            break;
                        }
                        out.push_str(&String::from_utf8_lossy(&bytes[..extra]));
                    }
                    if out.contains(needle) || self.screen.appeared {
                        return out;
                    }
                    panic!("process exited ({status}) before painting {needle}: {out}");
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        panic!("missing {needle}: {out}");
    }

    /// Take what the child prints until `done`: one whose terminal is full waits, and does nothing else.
    #[allow(dead_code)]
    pub fn read_until(&mut self, what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !done() {
            assert!(Instant::now() < deadline, "never: {what}");
            if self.read_tty(&mut [0; 8192]) == 0 {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    /// Read until one whole frame shows all of `texts` together, whenever each of them came.
    #[allow(dead_code)]
    pub fn read_until_shown(&mut self, texts: &[&str]) {
        let shows = |rows: &[String]| {
            let mut texts = texts.iter();
            texts.all(|text| rows.iter().any(|row| row.contains(text)))
        };
        self.read_until_screen(&format!("{texts:?}"), shows);
    }

    /// Current decoded screen rows as last read from the terminal.
    #[allow(dead_code)]
    pub fn screen_rows(&self) -> Vec<String> {
        self.screen
            .rows
            .iter()
            .map(|row| row.iter().filter(|cell| **cell != COVERED).collect())
            .collect()
    }

    /// Read until the rows of one whole frame are as `is_it` says.
    #[allow(dead_code)]
    pub fn read_until_screen(&mut self, what: &str, is_it: impl Fn(&[String]) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let rows = self.screen_rows();
            if self.screen.is_whole && is_it(&rows) {
                return;
            }
            let late = Instant::now() >= deadline;
            assert!(!late, "never: {what} on\n{}", rows.join("\n"));
            if self.read_tty(&mut [0; 8192]) == 0 {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    /// Whether the terminal shows `text` as it was last read.
    #[allow(dead_code)]
    pub fn shows(&self, text: &str) -> bool {
        !self.screen.places(text).is_empty()
    }

    pub fn send(&mut self, bytes: &[u8]) {
        self.tty().write_all(bytes).unwrap();
    }

    /// What the child still prints until it exits.
    #[allow(dead_code)]
    pub fn rest(&mut self) -> String {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut out = String::new();
        loop {
            let ended = self.child.try_wait().unwrap().is_some();
            let mut bytes = [0; 8192];
            let n = self.read_tty(&mut bytes);
            out.push_str(&String::from_utf8_lossy(&bytes[..n]));
            if n == 0 {
                if ended {
                    return out;
                }
                assert!(Instant::now() < deadline, "process did not exit: {out}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    #[allow(dead_code)]
    pub fn is_running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    /// Drain output until the child exits, panicking after `timeout`.
    pub fn wait_exit(&mut self, timeout: Duration) -> ExitStatus {
        let deadline = Instant::now() + timeout;
        loop {
            let mut drain = [0; 8192];
            let n = self.read_tty(&mut drain);
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "process did not exit in {timeout:?}"
            );
            if n == 0 {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

/// Taken from a cleanup card that took the place of one with the same letters at the gaps.
#[test]
fn words_that_a_frame_paints_apart_are_found_side_by_side() {
    const TEXT: &str = "Merged into release";
    let painted =
        b"\x1b[11;22H\x1b[22mMerged\x1b[11;29Hinto\x1b[11;34Hrelease\x1b[11;42H\xe2\x9c\x93";
    let screen = || {
        let mut screen = Screen::new(30, 100);
        screen.look_for(TEXT);
        screen
    };
    for size in 1..=painted.len() {
        let mut screen = screen();
        for piece in painted.chunks(size) {
            screen.feed(piece);
        }
        assert!(!screen.appeared, "the frame may go on");
        screen.feed(b"\x1b[?25l");
        assert!(screen.appeared, "in pieces of {size}");

        // It stays while something else is painted, also over it in another style.
        screen.look_for(TEXT);
        screen.feed(b"\x1b[1;1Hother\x1b[11;22H\x1b[1mMerged\x1b[?25l");
        assert!(!screen.appeared, "it was there before");
        // It goes and comes back.
        screen.feed(b"\x1b[11;30H \x1b[?25l");
        assert!(!screen.appeared);
        screen.feed(b"\x1b[11;30Hn\x1b[?25l");
        assert!(screen.appeared);
    }
    // Other words in the gap, on another row, or in another order are not it.
    for other in [
        "\x1b[11;28H-",
        "\x1b[11;29Hin  ",
        "\x1b[11;22H      \x1b[12;22HMerged",
        "\x1b[2J",
    ] {
        let mut screen = screen();
        screen.feed(painted);
        screen.feed(other.as_bytes());
        screen.feed(b"\x1b[?25l");
        assert!(!screen.appeared, "{other:?}");
    }
}
