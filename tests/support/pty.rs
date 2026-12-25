use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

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

pub struct Session {
    child: Child,
    tty: Option<File>,
    root: PathBuf,
    query_tail: Vec<u8>,
    pending_replies: usize,
    reply_to_queries: bool,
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
    /// loaded suite can take many seconds to start and paint a debug board.
    pub fn output_until(&mut self, needle: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut out = String::new();
        while Instant::now() < deadline {
            let mut bytes = [0; 8192];
            let n = self.read_tty(&mut bytes);
            if n > 0 {
                out.push_str(&String::from_utf8_lossy(&bytes[..n]));
            }
            if out.contains(needle) {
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
                    if out.contains(needle) {
                        return out;
                    }
                    panic!("process exited ({status}) before painting {needle}: {out}");
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        panic!("missing {needle}: {out}");
    }

    pub fn send(&mut self, bytes: &[u8]) {
        self.tty().write_all(bytes).unwrap();
    }

    /// Read what is there, so a board that repaints meanwhile never waits for its terminal.
    #[allow(dead_code)]
    pub fn drain(&mut self) {
        while self.read_tty(&mut [0; 8192]) > 0 {}
    }

    /// What it painted since the last look.
    #[allow(dead_code)]
    pub fn painted(&mut self) -> String {
        let (mut painted, mut bytes) = (Vec::new(), [0; 8192]);
        loop {
            match self.read_tty(&mut bytes) {
                0 => return String::from_utf8_lossy(&painted).into_owned(),
                n => painted.extend_from_slice(&bytes[..n]),
            }
        }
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
