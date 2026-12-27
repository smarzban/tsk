//! Bounded child processes: every Git, gh, Herdr and Rex call tsk waits on.
//!
//! A call gets captured output through pipes and a deadline. At the deadline its whole process
//! tree is killed and reaped. The wait blocks in the kernel until the child exits, a pipe has
//! data, or the deadline passes: `kqueue` on macOS, `poll` with a pidfd on Linux, and
//! `WaitForMultipleObjects` on the child and an output-limit event, with reader threads, on
//! Windows. Elsewhere, or when the kernel refuses a pidfd, `poll` wakes on pipe data and
//! re-checks the child on a short, growing interval.
//!
//! The call returns once the child exits, never waiting for end-of-file: a descendant that
//! inherited stdout (Git's background auto-gc, an ssh control master) cannot hold it open.

mod leash;

use std::path::Path;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

pub use leash::Leash;

/// Most bytes kept from each of stdout and stderr. A child writing more is stopped and the
/// call fails, so a runaway process cannot exhaust memory.
pub const OUTPUT_LIMIT: usize = 8 * 1024 * 1024;

/// What ties Git to one repository, index or object store whatever `-C` says. Git sets these
/// for hooks, `rebase --exec` and shell aliases (in a linked worktree, `GIT_DIR` as an absolute
/// path), so a `tsk` run from one inherits them. This is `git rev-parse --local-env-vars` plus
/// `GIT_NAMESPACE`, `GIT_QUARANTINE_PATH` and a name only Git before 2.40 lists, without its `GIT_CONFIG*`: configuration a user
/// passes to Git through the environment still applies.
pub const GIT_REPOSITORY_ENV: [&str; 15] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_DIR",
    "GIT_GRAFT_FILE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_INTERNAL_SUPER_PREFIX",
    "GIT_NAMESPACE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_OBJECT_DIRECTORY",
    "GIT_PREFIX",
    "GIT_QUARANTINE_PATH",
    "GIT_REPLACE_REF_BASE",
    "GIT_SHALLOW_FILE",
    "GIT_WORK_TREE",
];

/// Drop [`GIT_REPOSITORY_ENV`] from what `command` inherits. For programs that run Git
/// themselves, such as `gh`; tsk's own Git calls start from [`git_command`].
pub fn forget_git_repository(command: &mut Command) -> &mut Command {
    for name in GIT_REPOSITORY_ENV {
        command.env_remove(name);
    }
    command
}

/// The start of every Git call tsk makes: `git -C <dir>`, never prompting, and acting on `dir`
/// alone. Without the last part a `tsk` run from a Git hook would act on the hook's repository.
pub fn git_command(dir: &Path) -> Command {
    let mut command = Command::new("git");
    forget_git_repository(&mut command)
        .arg("-C")
        .arg(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never");
    command
}

/// Run `command` to completion within `timeout`, capturing stdout and stderr. Errors name
/// `program`: `could not run herdr: …`, `herdr timed out`.
pub fn output(command: &mut Command, program: &str, timeout: Duration) -> Result<Output, String> {
    run(command, program, timeout, true, None)
}

/// [`output`] keeping up to `limit` bytes of each stream instead of [`OUTPUT_LIMIT`], for a
/// call whose answer is known to be large.
pub fn output_up_to(
    command: &mut Command,
    program: &str,
    timeout: Duration,
    limit: usize,
) -> Result<Output, String> {
    run_limited(command, program, timeout, true, None, limit)
}

/// [`output`] without capture: stdout and stderr go to the null device.
pub fn status(
    command: &mut Command,
    program: &str,
    timeout: Duration,
) -> Result<ExitStatus, String> {
    run(command, program, timeout, false, None).map(|output| output.status)
}

/// The runner behind [`output`]. `outlive_tsk` is for work that must not stop halfway when
/// tsk exits (see `git_base::git_process_output_outliving_tsk`): the tree still stops at
/// `timeout` while tsk waits, and the callback gets the child's process id once it has started.
pub fn run(
    command: &mut Command,
    program: &str,
    timeout: Duration,
    capture: bool,
    outlive_tsk: Option<&mut dyn FnMut(u32)>,
) -> Result<Output, String> {
    run_limited(
        command,
        program,
        timeout,
        capture,
        outlive_tsk,
        OUTPUT_LIMIT,
    )
}

/// Test hook: deadlines on this thread also pass once `expired` is set, so a test decides when
/// one falls instead of waiting it out. Debug builds on Windows only; elsewhere, and in release
/// builds, a no-op that leaves the deadline as it is.
#[doc(hidden)]
pub fn expire_deadlines_on_this_thread_when(
    expired: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    #[cfg(all(windows, debug_assertions))]
    platform::EXPIRED.with(|slot| *slot.borrow_mut() = Some(expired));
    #[cfg(not(all(windows, debug_assertions)))]
    drop(expired);
}

/// How a wait ended.
enum Waited {
    Exited(Output),
    TimedOut,
    Overflow,
    Failed(std::io::Error),
}

fn run_limited(
    command: &mut Command,
    program: &str,
    timeout: Duration,
    capture: bool,
    outlive_tsk: Option<&mut dyn FnMut(u32)>,
    limit: usize,
) -> Result<Output, String> {
    let deadline = Instant::now() + timeout;
    command.stdin(Stdio::null());
    if capture {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
    } else {
        command.stdout(Stdio::null()).stderr(Stdio::null());
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group, so a timeout reaches Git's ssh and credential helpers too,
        // never processes in the caller's group.
        command.process_group(0);
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("could not run {program}: {error}"))?;
    let tree = ProcessTree::contain(&child, outlive_tsk.is_some());
    if let Some(started) = outlive_tsk {
        started(child.id());
    }
    match platform::wait(&mut child, deadline, limit) {
        Waited::Exited(output) => {
            tree.release();
            Ok(output)
        }
        Waited::TimedOut => {
            stop_tree(&mut child, &tree);
            Err(format!("{program} timed out"))
        }
        Waited::Overflow => {
            stop_tree(&mut child, &tree);
            Err(format!("{program} output exceeded capture limit"))
        }
        Waited::Failed(error) => {
            stop_tree(&mut child, &tree);
            Err(format!("could not wait for {program}: {error}"))
        }
    }
}

fn stop_tree(child: &mut Child, tree: &ProcessTree) {
    #[cfg(unix)]
    // SAFETY: a plain syscall. The child leads its own process group (`process_group(0)`)
    // and is not reaped yet: the wait reaps only on its way to `Waited::Exited`, which never
    // comes here. A group id is never reused while any member lives, a zombie leader
    // included, so this signals only the child's tree, never the caller's group.
    unsafe {
        libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
    }
    tree.kill();
    let _ = child.kill();
    let _ = child.wait();
}

/// Everything a spawned process starts, so a timeout stops the whole tree. On Unix the
/// process group does this; on Windows a Job Object holds the child from just after spawn
/// (a grandchild started in that instant escapes it). Closing the job's last handle kills
/// whatever is still in it, so a crashed tsk leaves no stuck Git behind either, unless the
/// tree is meant to outlive tsk.
struct ProcessTree {
    #[cfg(windows)]
    job: Option<job::Job>,
}

impl ProcessTree {
    fn contain(_child: &Child, _outlive_tsk: bool) -> Self {
        Self {
            #[cfg(windows)]
            job: job::Job::contain(_child, !_outlive_tsk),
        }
    }

    fn kill(&self) {
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.kill();
        }
    }

    /// The process exited on its own: let anything it detached on purpose (Git's background
    /// auto-gc) outlive the job instead of dying with its handle.
    fn release(self) {
        #[cfg(windows)]
        if let Some(job) = self.job {
            job.release();
        }
    }
}

#[cfg(windows)]
mod job {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    pub(super) struct Job(HANDLE);

    impl Job {
        pub(super) fn contain(child: &std::process::Child, kill_on_close: bool) -> Option<Self> {
            // SAFETY: plain Win32 calls on handles we own; the limit structure outlives the
            // call that reads it, and `Job` closes the job handle exactly once.
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle.is_null() {
                    return None;
                }
                let job = Self(handle);
                if kill_on_close && !job.limit(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE) {
                    return None;
                }
                if AssignProcessToJobObject(handle, child.as_raw_handle() as HANDLE) == 0 {
                    return None;
                }
                Some(job)
            }
        }

        fn limit(&self, flags: u32) -> bool {
            // SAFETY: see `contain`.
            unsafe {
                let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                limits.BasicLimitInformation.LimitFlags = flags;
                SetInformationJobObject(
                    self.0,
                    JobObjectExtendedLimitInformation,
                    std::ptr::addr_of!(limits).cast(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                ) != 0
            }
        }

        pub(super) fn kill(&self) {
            // SAFETY: see `contain`.
            unsafe {
                TerminateJobObject(self.0, 1);
            }
        }

        pub(super) fn release(self) {
            self.limit(0);
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: the handle came from CreateJobObjectW and is closed only here.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

#[cfg(unix)]
mod platform {
    use super::Waited;
    use std::fs::File;
    use std::io::{self, Read};
    use std::os::fd::{AsRawFd, OwnedFd, RawFd};
    use std::process::{Child, Output};
    use std::time::{Duration, Instant};

    pub(super) fn wait(child: &mut Child, deadline: Instant, limit: usize) -> Waited {
        let mut stdout = Pipe::new(child.stdout.take().map(OwnedFd::from));
        let mut stderr = Pipe::new(child.stderr.take().map(OwnedFd::from));
        for pipe in [&stdout, &stderr] {
            if let Err(error) = pipe.set_nonblocking() {
                return Waited::Failed(error);
            }
        }
        let mut exit = ExitWatch::new(child.id());
        let mut exited = false;
        loop {
            for pipe in [&mut stdout, &mut stderr] {
                match pipe.drain(limit) {
                    Ok(false) => {}
                    Ok(true) => return Waited::Overflow,
                    Err(error) => return Waited::Failed(error),
                }
            }
            // The kernel reports an exit a moment before the child can be waited for (macOS
            // posts NOTE_EXIT first), and reports it once: after that report, block until it can.
            match has_exited(child.id(), exited) {
                Ok(true) => return finish(child, &mut stdout, &mut stderr, limit),
                Ok(false) => {}
                Err(error) => return Waited::Failed(error),
            }
            let now = Instant::now();
            if now >= deadline {
                return Waited::TimedOut;
            }
            let fds: Vec<RawFd> = [&stdout, &stderr]
                .into_iter()
                .filter_map(|pipe| pipe.fd())
                .collect();
            match exit.block(&fds, deadline - now) {
                Ok(seen) => exited = seen,
                Err(error) => return Waited::Failed(error),
            }
        }
    }

    /// Whether the child exited, without reaping it: until the reap its pid and process group
    /// stay its own, so stopping its tree cannot signal an unrelated process. `block` waits
    /// for the exit.
    pub(super) fn has_exited(pid: u32, block: bool) -> io::Result<bool> {
        let flags = libc::WEXITED | libc::WNOWAIT | if block { 0 } else { libc::WNOHANG };
        loop {
            // SAFETY: `siginfo_t` is plain data, zeroed so a pid left unset reads as "still
            // running". WNOWAIT leaves the child waitable, so `Child::wait` still reaps it.
            let pid_seen = unsafe {
                let mut info: libc::siginfo_t = std::mem::zeroed();
                if libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, flags) == -1 {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(error);
                }
                info.si_pid()
            };
            return Ok(pid_seen != 0);
        }
    }

    /// The end of a wait for a child that exited and is not yet reaped: take what the pipes
    /// hold, then reap. Any failure returns before the reap.
    pub(super) fn finish(
        child: &mut Child,
        stdout: &mut Pipe,
        stderr: &mut Pipe,
        limit: usize,
    ) -> Waited {
        // Everything the child wrote before exiting is already in the pipes.
        for pipe in [&mut *stdout, &mut *stderr] {
            match pipe.drain(limit) {
                Ok(false) => {}
                Ok(true) => return Waited::Overflow,
                Err(error) => return Waited::Failed(error),
            }
        }
        match child.wait() {
            Ok(status) => Waited::Exited(Output {
                status,
                stdout: std::mem::take(&mut stdout.bytes),
                stderr: std::mem::take(&mut stderr.bytes),
            }),
            Err(error) => Waited::Failed(error),
        }
    }

    /// One captured stream. `None` once it reached end-of-file (or was never captured).
    pub(super) struct Pipe {
        reader: Option<File>,
        bytes: Vec<u8>,
    }

    impl Pipe {
        pub(super) fn new(pipe: Option<OwnedFd>) -> Self {
            Self {
                reader: pipe.map(File::from),
                bytes: Vec::new(),
            }
        }

        fn fd(&self) -> Option<RawFd> {
            self.reader.as_ref().map(AsRawFd::as_raw_fd)
        }

        fn set_nonblocking(&self) -> io::Result<()> {
            let Some(fd) = self.fd() else {
                return Ok(());
            };
            // SAFETY: `fd` is the open pipe `self.reader` owns for this whole call; F_GETFL
            // and F_SETFL only read and set its status flags.
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        }

        /// Read what is available without blocking. `Ok(true)` once past `limit`.
        fn drain(&mut self, limit: usize) -> io::Result<bool> {
            let Some(reader) = self.reader.as_mut() else {
                return Ok(false);
            };
            let mut chunk = [0u8; 16 * 1024];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => {
                        self.reader = None;
                        return Ok(false);
                    }
                    Ok(read) => {
                        self.bytes.extend_from_slice(&chunk[..read]);
                        if self.bytes.len() > limit {
                            return Ok(true);
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
        }
    }

    /// What the wait blocks on besides the pipes: the child's exit.
    enum ExitWatch {
        /// A kqueue holding a one-shot `EVFILT_PROC`/`NOTE_EXIT` filter for the child.
        #[cfg(target_os = "macos")]
        Kqueue(std::os::fd::OwnedFd),
        /// A pidfd, readable once the child exits.
        #[cfg(target_os = "linux")]
        PidFd(std::os::fd::OwnedFd),
        /// No exit notification: `poll` the pipes with a timeout that grows from 1ms to
        /// 50ms, and the caller checks the child between waits.
        Interval(Duration),
    }

    const FIRST_INTERVAL: Duration = Duration::from_millis(1);
    const LAST_INTERVAL: Duration = Duration::from_millis(50);

    impl ExitWatch {
        fn new(pid: u32) -> Self {
            Self::kernel(pid).unwrap_or(Self::Interval(FIRST_INTERVAL))
        }

        #[cfg(target_os = "macos")]
        fn kernel(pid: u32) -> Option<Self> {
            use std::os::fd::{FromRawFd, OwnedFd};
            // SAFETY: `kqueue` returns a new descriptor or -1; a valid one is wrapped at once
            // so it is closed exactly once. The change list is one initialised `kevent` that
            // outlives the call, and no event list is passed.
            unsafe {
                let raw = libc::kqueue();
                if raw < 0 {
                    return None;
                }
                let queue = OwnedFd::from_raw_fd(raw);
                let mut change: libc::kevent = std::mem::zeroed();
                change.ident = pid as libc::uintptr_t;
                change.filter = libc::EVFILT_PROC;
                change.flags = libc::EV_ADD | libc::EV_ONESHOT;
                change.fflags = libc::NOTE_EXIT;
                // A child that already exited (ESRCH) or any other refusal: the interval wait
                // still sees it through `try_wait`.
                let registered = libc::kevent(
                    queue.as_raw_fd(),
                    &change,
                    1,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                );
                (registered == 0).then_some(Self::Kqueue(queue))
            }
        }

        #[cfg(target_os = "linux")]
        fn kernel(pid: u32) -> Option<Self> {
            use std::os::fd::{FromRawFd, OwnedFd};
            // SAFETY: `pidfd_open` takes a pid and flags and returns a new descriptor or -1
            // (ENOSYS on kernels before 5.3, EPERM under some seccomp filters); a valid one
            // is wrapped at once so it is closed exactly once. The child is not reaped until
            // `try_wait` sees it exit, so the pid cannot name another process here.
            unsafe {
                let raw = libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0);
                if raw < 0 {
                    return None;
                }
                Some(Self::PidFd(OwnedFd::from_raw_fd(raw as RawFd)))
            }
        }

        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        fn kernel(_pid: u32) -> Option<Self> {
            None
        }

        /// Block until a pipe in `fds` is readable or closed, the child exits, or `timeout`
        /// passes. An interrupted wait returns early; the caller loops. `Ok(true)` when the
        /// kernel reported the child's exit.
        fn block(&mut self, fds: &[RawFd], timeout: Duration) -> io::Result<bool> {
            match self {
                #[cfg(target_os = "macos")]
                Self::Kqueue(queue) => {
                    let queue = queue.as_raw_fd();
                    // SAFETY: every `kevent` is zero-initialised then filled in; the change
                    // and event buffers outlive the call and their lengths are passed with
                    // them. Closing a pipe removes its filter, so a stale fd is never watched.
                    unsafe {
                        let changes: Vec<libc::kevent> = fds
                            .iter()
                            .map(|fd| {
                                let mut change: libc::kevent = std::mem::zeroed();
                                change.ident = *fd as libc::uintptr_t;
                                change.filter = libc::EVFILT_READ;
                                change.flags = libc::EV_ADD | libc::EV_ONESHOT;
                                change
                            })
                            .collect();
                        let mut events: [libc::kevent; 3] = std::mem::zeroed();
                        let wait = libc::timespec {
                            tv_sec: timeout.as_secs().min(i64::MAX as u64) as libc::time_t,
                            tv_nsec: timeout.subsec_nanos() as libc::c_long,
                        };
                        let ready = libc::kevent(
                            queue,
                            changes.as_ptr(),
                            changes.len() as libc::c_int,
                            events.as_mut_ptr(),
                            events.len() as libc::c_int,
                            &wait,
                        );
                        interrupted_is_ok(ready)?;
                        let ready = usize::try_from(ready).unwrap_or(0).min(events.len());
                        Ok(events[..ready].iter().any(|event| {
                            event.filter == libc::EVFILT_PROC
                                && event.flags & libc::EV_ERROR == 0
                                && event.fflags & libc::NOTE_EXIT != 0
                        }))
                    }
                }
                #[cfg(target_os = "linux")]
                Self::PidFd(pidfd) => {
                    let mut watched: Vec<libc::pollfd> = fds
                        .iter()
                        .copied()
                        .chain(std::iter::once(pidfd.as_raw_fd()))
                        .map(|fd| libc::pollfd {
                            fd,
                            events: libc::POLLIN,
                            revents: 0,
                        })
                        .collect();
                    poll(&mut watched, timeout)?;
                    Ok(watched.last().is_some_and(|pidfd| pidfd.revents != 0))
                }
                Self::Interval(interval) => {
                    let mut watched: Vec<libc::pollfd> = fds
                        .iter()
                        .map(|fd| libc::pollfd {
                            fd: *fd,
                            events: libc::POLLIN,
                            revents: 0,
                        })
                        .collect();
                    let wait = timeout.min(*interval);
                    *interval = (*interval * 2).min(LAST_INTERVAL);
                    poll(&mut watched, wait)?;
                    Ok(false)
                }
            }
        }
    }

    fn poll(watched: &mut [libc::pollfd], timeout: Duration) -> io::Result<()> {
        // Round up: a sub-millisecond remainder must not become a busy zero-timeout poll.
        let millis = timeout.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as libc::c_int;
        // SAFETY: `watched` is a valid, initialised slice and its length is passed with it.
        let ready = unsafe { libc::poll(watched.as_mut_ptr(), watched.len() as _, millis) };
        interrupted_is_ok(ready)
    }

    fn interrupted_is_ok(result: libc::c_int) -> io::Result<()> {
        if result >= 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            Ok(())
        } else {
            Err(error)
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::Waited;
    use std::io::Read;
    use std::os::windows::io::AsRawHandle;
    use std::process::{Child, Output};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{
        CloseHandle, HANDLE, WAIT_EVENT, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Pipes::PeekNamedPipe;
    use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};
    use windows_sys::Win32::System::IO::CancelIoEx;

    /// The wait's result when the output-limit event, the second handle waited on, is set.
    const OVERFLOWED: WAIT_EVENT = WAIT_OBJECT_0 + 1;

    /// How often a stop request is repeated while a reader has not yet acknowledged it:
    /// a cancel sent just before the reader enters its next read finds nothing to cancel.
    const STOP_RETRY: Duration = Duration::from_millis(5);

    #[cfg(debug_assertions)]
    thread_local! {
        pub(super) static EXPIRED: std::cell::RefCell<Option<Arc<AtomicBool>>> =
            const { std::cell::RefCell::new(None) };
    }

    fn left_until(deadline: Instant) -> Duration {
        let left = deadline.saturating_duration_since(Instant::now());
        #[cfg(debug_assertions)]
        if let Some(expired) = EXPIRED.with(|expired| expired.borrow().clone()) {
            return if expired.load(Ordering::SeqCst) {
                Duration::ZERO
            } else {
                // Woken often enough to see the flag.
                left.min(Duration::from_millis(20))
            };
        }
        left
    }

    pub(super) fn wait(child: &mut Child, deadline: Instant, limit: usize) -> Waited {
        let overflowed = match Overflowed::new() {
            Some(event) => Arc::new(event),
            None => return Waited::Failed(std::io::Error::last_os_error()),
        };
        let (done, finished) = mpsc::channel();
        let readers: Vec<Reader> = [
            child
                .stdout
                .take()
                .map(|pipe| Reader::start(pipe, limit, done.clone(), Arc::clone(&overflowed))),
            child
                .stderr
                .take()
                .map(|pipe| Reader::start(pipe, limit, done.clone(), Arc::clone(&overflowed))),
        ]
        .into_iter()
        .flatten()
        .collect();
        drop(done);
        let handles = [child.as_raw_handle() as HANDLE, overflowed.0];
        loop {
            let millis = left_until(deadline)
                .as_millis()
                .min(u128::from(u32::MAX - 1)) as u32;
            // SAFETY: `child` keeps its process handle open, and `overflowed` its event, for
            // the whole call; the array outlives it.
            match unsafe {
                WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, millis)
            } {
                WAIT_OBJECT_0 => break,
                // A reader passed the limit while the child still runs: stop now, not at the
                // deadline.
                OVERFLOWED => {
                    for reader in &readers {
                        reader.request_stop();
                    }
                    return Waited::Overflow;
                }
                WAIT_TIMEOUT if left_until(deadline).is_zero() => {
                    for reader in &readers {
                        reader.request_stop();
                    }
                    return Waited::TimedOut;
                }
                WAIT_TIMEOUT => {}
                _ => return Waited::Failed(std::io::Error::last_os_error()),
            }
        }
        let status = match child.try_wait() {
            Ok(Some(status)) => status,
            Ok(None) => {
                return Waited::Failed(std::io::Error::other(
                    "process signalled but has no exit status",
                ))
            }
            Err(error) => return Waited::Failed(error),
        };
        // The child exited. A descendant may still hold a pipe open, so never wait for
        // end-of-file: each reader is told to stop, cancels its read, takes what the pipe
        // already holds, and finishes.
        for reader in &readers {
            reader.request_stop();
        }
        let mut pending = readers
            .iter()
            .filter(|reader| !reader.is_finished())
            .count();
        while pending > 0 {
            if finished.recv_timeout(STOP_RETRY).is_err() {
                for reader in readers.iter().filter(|reader| !reader.is_finished()) {
                    reader.request_stop();
                }
            }
            pending = readers
                .iter()
                .filter(|reader| !reader.is_finished())
                .count();
        }
        let mut streams = readers.into_iter().map(Reader::join);
        let mut take = || streams.next().unwrap_or(Ok(Vec::new()));
        let (stdout, stderr) = match (take(), take()) {
            (Ok(stdout), Ok(stderr)) => (stdout, stderr),
            _ => return Waited::Overflow,
        };
        Waited::Exited(Output {
            status,
            stdout,
            stderr,
        })
    }

    /// A manual-reset event a reader sets once its pipe passes the limit, waking the wait.
    /// Each reader holds a share, so the handle closes only after the last thread is done
    /// with it, even when the wait returned first.
    struct Overflowed(HANDLE);

    // SAFETY: an event handle may be set and waited on from any thread.
    unsafe impl Send for Overflowed {}
    // SAFETY: see `Send`; setting an event needs no exclusive access.
    unsafe impl Sync for Overflowed {}

    impl Overflowed {
        fn new() -> Option<Self> {
            // SAFETY: a plain Win32 call: default security, manual reset, unset, unnamed.
            let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            (!handle.is_null()).then_some(Self(handle))
        }

        fn set(&self) {
            // SAFETY: the handle came from CreateEventW and stays open while `self` lives.
            unsafe {
                SetEvent(self.0);
            }
        }
    }

    impl Drop for Overflowed {
        fn drop(&mut self) {
            // SAFETY: the handle came from CreateEventW and is closed only here.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    /// A thread reading one pipe. It owns the pipe until joined, so the handle stays valid
    /// for [`Reader::request_stop`] while the thread runs.
    /// What a reader thread hands back: the bytes it kept (`Err` past the limit), and its
    /// pipe, closed only once this is dropped.
    type Finished = (Result<Vec<u8>, ()>, Box<dyn Send>);

    struct Reader {
        thread: JoinHandle<Finished>,
        stop: Arc<AtomicBool>,
        handle: HANDLE,
    }

    impl Reader {
        fn start<P>(
            mut pipe: P,
            limit: usize,
            done: mpsc::Sender<()>,
            overflowed: Arc<Overflowed>,
        ) -> Self
        where
            P: Read + AsRawHandle + Send + 'static,
        {
            let stop = Arc::new(AtomicBool::new(false));
            let handle = pipe.as_raw_handle() as HANDLE;
            let raw = handle as usize;
            let stopping = Arc::clone(&stop);
            let thread = std::thread::spawn(move || {
                let mut bytes = Vec::new();
                let mut overflow = false;
                let mut chunk = vec![0u8; 16 * 1024];
                let mut keep = |bytes: &mut Vec<u8>, read: &[u8]| {
                    // Past the limit the pipe is still drained, so the child never blocks on a
                    // full pipe, but nothing more is kept, and the wait stops the child.
                    if bytes.len() + read.len() > limit {
                        if !overflow {
                            overflowed.set();
                        }
                        overflow = true;
                    } else {
                        bytes.extend_from_slice(read);
                    }
                };
                loop {
                    if stopping.load(Ordering::SeqCst) {
                        drain_available(
                            &mut pipe,
                            raw as HANDLE,
                            &mut chunk,
                            &mut bytes,
                            &mut keep,
                        );
                        break;
                    }
                    match pipe.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(read) => keep(&mut bytes, &chunk[..read]),
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                        // A cancelled read: the stop flag is set, and the next turn drains.
                        Err(_) if stopping.load(Ordering::SeqCst) => {}
                        Err(_) => break,
                    }
                }
                let _ = done.send(());
                // The pipe goes back with the result and closes only when the handle to this
                // thread is dropped, so `request_stop` never names a closed handle.
                let kept: Box<dyn Send> = Box::new(pipe);
                (if overflow { Err(()) } else { Ok(bytes) }, kept)
            });
            Self {
                thread,
                stop,
                handle,
            }
        }

        fn request_stop(&self) {
            self.stop.store(true, Ordering::SeqCst);
            if !self.thread.is_finished() {
                // SAFETY: the reader thread still owns the pipe, so `handle` is open. A read
                // already finished, or not yet started, is simply not cancelled.
                unsafe {
                    CancelIoEx(self.handle, std::ptr::null());
                }
            }
        }

        fn is_finished(&self) -> bool {
            self.thread.is_finished()
        }

        fn join(self) -> Result<Vec<u8>, ()> {
            self.thread
                .join()
                .map(|(bytes, _pipe)| bytes)
                .unwrap_or(Ok(Vec::new()))
        }
    }

    /// Read the bytes the pipe holds right now, never blocking: what a child wrote before it
    /// exited, even while a descendant keeps the pipe open.
    fn drain_available(
        pipe: &mut impl Read,
        handle: HANDLE,
        chunk: &mut [u8],
        bytes: &mut Vec<u8>,
        keep: &mut impl FnMut(&mut Vec<u8>, &[u8]),
    ) {
        let mut available: u32 = 0;
        // SAFETY: `handle` is the open pipe `pipe` owns; only the available count is read.
        let peeked = unsafe {
            PeekNamedPipe(
                handle,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                &mut available,
                std::ptr::null_mut(),
            )
        };
        let mut left = if peeked == 0 { 0 } else { available as usize };
        while left > 0 {
            let want = left.min(chunk.len());
            match pipe.read(&mut chunk[..want]) {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    keep(bytes, &chunk[..read]);
                    left -= read.min(left);
                }
            }
        }
    }
}

#[cfg(test)]
mod git_tests {
    use super::*;

    /// Git itself names what ties a call to one repository, so a variable a later Git adds
    /// shows up here.
    #[test]
    fn every_variable_git_calls_repository_local_is_forgotten() {
        let output = Command::new("git")
            .args(["rev-parse", "--local-env-vars"])
            .output()
            .expect("git");
        assert!(output.status.success());
        let names = String::from_utf8(output.stdout).expect("utf-8");
        assert!(names.lines().any(|name| name == "GIT_DIR"), "{names}");
        // Settings a user passes to Git through the environment are kept on purpose.
        for name in names.lines().filter(|name| !name.starts_with("GIT_CONFIG")) {
            assert!(GIT_REPOSITORY_ENV.contains(&name), "{name}");
        }
        let command = git_command(Path::new("/srv/repo"));
        for name in GIT_REPOSITORY_ENV {
            assert!(
                command
                    .get_envs()
                    .any(|(key, value)| key == name && value.is_none()),
                "{name} is still inherited"
            );
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn sh(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "tsk-process-{name}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).expect("scratch");
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The pid a script wrote to `path`, once it is there.
    fn pid_in(path: &Path) -> libc::pid_t {
        let started = Instant::now();
        loop {
            if let Some(pid) = std::fs::read_to_string(path)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                return pid;
            }
            assert!(started.elapsed() < Duration::from_secs(10), "no pid");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn alive(pid: libc::pid_t) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    fn kill(pid: libc::pid_t) {
        // SAFETY: a plain signal to a process this test started.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }

    #[test]
    fn captures_both_streams_and_the_exit_status() {
        let output = output(
            &mut sh("printf out; printf err >&2; exit 3"),
            "sh",
            Duration::from_secs(20),
        )
        .expect("run");
        assert_eq!(output.stdout, b"out");
        assert_eq!(output.stderr, b"err");
        assert_eq!(output.status.code(), Some(3));
    }

    #[test]
    fn captures_more_than_a_pipe_buffer_from_each_stream() {
        let output = output(
            &mut sh("head -c 3000000 /dev/zero; head -c 2000000 /dev/zero >&2"),
            "sh",
            Duration::from_secs(30),
        )
        .expect("run");
        assert_eq!(output.stdout.len(), 3_000_000);
        assert_eq!(output.stderr.len(), 2_000_000);
        assert!(output.status.success());
    }

    #[test]
    fn output_past_the_limit_stops_the_child_and_fails() {
        let started = Instant::now();
        let result = run_limited(
            &mut sh("while :; do printf 0123456789; done"),
            "sh",
            Duration::from_secs(30),
            true,
            None,
            100_000,
        );
        assert_eq!(result, Err("sh output exceeded capture limit".into()));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_child_that_exits_past_the_limit_fails() {
        let result = run_limited(
            &mut sh("printf '%10000s' x"),
            "sh",
            Duration::from_secs(30),
            true,
            None,
            1_000,
        );
        assert_eq!(result, Err("sh output exceeded capture limit".into()));
    }

    /// Output past the limit found after the exit fails while the child is still a zombie:
    /// once reaped, its pid could belong to another process by the time the tree is stopped.
    #[test]
    fn output_past_the_limit_after_an_exit_fails_before_the_reap() {
        let mut child = sh("printf '%10000s' x")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn");
        let pid = child.id();
        assert!(platform::has_exited(pid, true).expect("wait"));
        let mut stdout = platform::Pipe::new(child.stdout.take().map(Into::into));
        let mut stderr = platform::Pipe::new(child.stderr.take().map(Into::into));
        let waited = platform::finish(&mut child, &mut stdout, &mut stderr, 1_000);
        assert!(matches!(waited, Waited::Overflow));
        assert!(
            alive(pid as libc::pid_t),
            "reaped before the overflow was reported"
        );
        child.wait().expect("reap");
    }

    #[test]
    fn an_exit_is_seen_without_reaping_the_child() {
        let mut child = sh("exit 4").spawn().expect("spawn");
        let pid = child.id();
        assert!(platform::has_exited(pid, true).expect("wait"));
        assert!(platform::has_exited(pid, false).expect("probe"));
        assert_eq!(child.wait().expect("reap").code(), Some(4));
        let mut running = sh("sleep 30").spawn().expect("spawn");
        assert!(!platform::has_exited(running.id(), false).expect("probe"));
        running.kill().expect("kill");
        running.wait().expect("reap");
    }

    #[test]
    fn a_status_call_discards_output() {
        let status =
            status(&mut sh("echo hi; exit 4"), "sh", Duration::from_secs(20)).expect("run");
        assert_eq!(status.code(), Some(4));
    }

    #[test]
    fn a_missing_program_names_itself() {
        let error = output(
            &mut Command::new("tsk-no-such-program-anywhere"),
            "tsk-no-such-program-anywhere",
            Duration::from_secs(5),
        )
        .expect_err("missing");
        assert!(
            error.starts_with("could not run tsk-no-such-program-anywhere: "),
            "{error}"
        );
    }

    /// A timed-out child is killed with its whole group, here a grandchild that holds
    /// stdout open, and the call returns at the deadline instead of waiting for end-of-file.
    #[test]
    fn a_timeout_kills_a_grandchild_holding_stdout() {
        let scratch = Scratch::new("timeout");
        let pid_file = scratch.0.join("pid");
        let started = Instant::now();
        let result = output(
            &mut sh(&format!(
                "sleep 60 & echo $! > '{}'; wait",
                pid_file.display()
            )),
            "sh",
            Duration::from_millis(500),
        );
        let took = started.elapsed();
        assert_eq!(result, Err("sh timed out".into()));
        assert!(took < Duration::from_secs(10), "{took:?}");
        let grandchild = pid_in(&pid_file);
        let gone = Instant::now();
        while alive(grandchild) && gone.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !alive(grandchild),
            "grandchild {grandchild} outlived the timeout"
        );
    }

    /// A child that exits while a grandchild keeps stdout open returns at once, with what
    /// the child wrote.
    #[test]
    fn an_exit_returns_while_a_grandchild_keeps_stdout_open() {
        let scratch = Scratch::new("linger");
        let pid_file = scratch.0.join("pid");
        let started = Instant::now();
        let result = output(
            &mut sh(&format!(
                "echo before; sleep 60 & echo $! > '{}'; echo after",
                pid_file.display()
            )),
            "sh",
            Duration::from_secs(30),
        );
        let took = started.elapsed();
        let grandchild = pid_in(&pid_file);
        let lingering = alive(grandchild);
        kill(grandchild);
        let output = result.expect("run");
        assert_eq!(output.stdout, b"before\nafter\n");
        assert!(output.status.success());
        assert!(took < Duration::from_secs(10), "{took:?}");
        assert!(lingering, "the grandchild should still hold stdout");
    }

    /// Many short Git processes, in parallel, whose stdout a sleeping sibling keeps open: no
    /// end-of-file arrives, so each return rests on the exit report alone. macOS reports an
    /// exit a moment before the child can be reaped; a wait that then slept on stalled to
    /// its deadline.
    #[test]
    fn every_exit_is_seen_while_a_grandchild_keeps_stdout_open() {
        let threads: Vec<_> = (0..8)
            .map(|thread| {
                std::thread::spawn(move || {
                    for round in 0..40 {
                        let started = Instant::now();
                        let output = output(
                            &mut sh("sleep 8 & exec git --version"),
                            "sh",
                            Duration::from_secs(20),
                        )
                        .expect("run");
                        assert!(output.status.success());
                        let took = started.elapsed();
                        assert!(
                            took < Duration::from_secs(5),
                            "thread {thread} round {round} took {took:?}"
                        );
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().expect("thread");
        }
    }

    #[test]
    fn an_outliving_call_gives_its_callback_the_childs_process_id() {
        let mut started = Vec::new();
        let mut callback = |pid| started.push(pid);
        let output = run(
            &mut sh("echo $$"),
            "sh",
            Duration::from_secs(20),
            true,
            Some(&mut callback),
        )
        .expect("run");
        let own_id = String::from_utf8(output.stdout).expect("utf-8");
        assert_eq!(started, [own_id.trim().parse::<u32>().expect("pid")]);
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn captures_both_streams_and_the_exit_status() {
        let mut command = Command::new("cmd.exe");
        command.args(["/d", "/c", "echo out& echo err 1>&2& exit /b 3"]);
        let output = output(&mut command, "cmd", Duration::from_secs(30)).expect("run");
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "out");
        assert_eq!(String::from_utf8_lossy(&output.stderr).trim(), "err");
        assert_eq!(output.status.code(), Some(3));
    }

    /// Git's shell starts a long `sleep` that keeps stdout open and exits at once: the call
    /// returns with what the shell wrote, without waiting for the sleeper.
    #[test]
    fn an_exit_returns_while_a_descendant_keeps_stdout_open() {
        let dir = std::env::temp_dir();
        let started = Instant::now();
        let output = output(
            Command::new("git").current_dir(&dir).args([
                "-c",
                "alias.linger=!sleep 30 & echo before; echo after",
                "linger",
            ]),
            "git",
            Duration::from_secs(60),
        )
        .expect("run");
        let took = started.elapsed();
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).replace('\r', ""),
            "before\nafter\n"
        );
        assert!(output.status.success());
        assert!(took < Duration::from_secs(20), "{took:?}");
    }

    #[test]
    fn captures_more_than_a_pipe_buffer() {
        let mut command = Command::new("cmd.exe");
        command.args([
            "/d",
            "/c",
            "for /l %i in (1,1,20000) do @echo 0123456789012345678901234567890123456789",
        ]);
        let output = output(&mut command, "cmd", Duration::from_secs(60)).expect("run");
        assert_eq!(output.stdout.len(), 20_000 * 42);
    }

    /// A child writing without end fails at the output limit, long before its deadline.
    #[test]
    fn a_runaway_child_stops_at_the_output_limit_not_the_timeout() {
        let mut command = Command::new("cmd.exe");
        command.args([
            "/d",
            "/c",
            "for /l %i in (0,0,1) do @echo 0123456789012345678901234567890123456789",
        ]);
        let started = Instant::now();
        let result = run_limited(
            &mut command,
            "cmd",
            Duration::from_secs(60),
            true,
            None,
            100_000,
        );
        let took = started.elapsed();
        assert_eq!(result, Err("cmd output exceeded capture limit".into()));
        assert!(took < Duration::from_secs(10), "{took:?}");
    }
}
