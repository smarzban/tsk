//! A child that must not outlive this process, however this process ends.

use std::io;
use std::process::Child;

/// Ends a child, and everything in its process group or tree, when this process is gone. That
/// includes `SIGKILL`, after which nothing of this process runs.
///
/// Dropping it: on Unix the child is let go, so end it before. On Windows it ends with it.
pub struct Leash {
    /// Waits for the end of its stdin, which only this process holds open.
    #[cfg(unix)]
    watchdog: Child,
    #[cfg(windows)]
    _job: super::job::Job,
}

/// Has a process group end once its stdin does: nicely, and after three seconds for good. A `sh`,
/// because this process cannot fork a watchdog of its own safely, with threads running. The
/// signals are named after `-s`: `dash`, the `sh` of Debian, takes no `--` after `-INT`.
#[cfg(unix)]
const WATCHDOG: &str = r#"
read -r line
kill -s INT -- "-$1" || exit 0
for second in 1 2 3; do
  sleep 1
  kill -s 0 -- "-$1" || exit 0
done
kill -s KILL -- "-$1"
"#;

impl Leash {
    /// Have the child of `command` lead a process group of its own, which [`Self::on`] needs, and
    /// heed `SIGINT`: a process that a script started in the background has it ignored, and hands
    /// that on.
    ///
    /// On Linux the child also gets that signal from the system when this process ends, so it is
    /// not left behind before [`Self::on`] either. The system goes by the thread that starts it:
    /// that one has to live for as long as the child is wanted.
    #[cfg(unix)]
    pub fn prepare(command: &mut std::process::Command) {
        use std::os::unix::process::CommandExt;

        #[cfg(target_os = "linux")]
        let parent = std::process::id();
        let ready = move || {
            // SAFETY: sets a disposition and nothing else.
            if unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) } == libc::SIG_ERR {
                return Err(io::Error::last_os_error());
            }
            #[cfg(target_os = "linux")]
            // SAFETY: neither takes a pointer.
            unsafe {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGINT) != 0 {
                    return Err(io::Error::last_os_error());
                }
                // It ended before that was set, and so nothing would tell.
                if u32::try_from(libc::getppid()) != Ok(parent) {
                    libc::_exit(1);
                }
            }
            Ok(())
        };
        command.process_group(0);
        // SAFETY: only calls that are safe between fork and exec, and it takes no lock and no
        // memory.
        unsafe { command.pre_exec(ready) };
    }

    /// On Unix `child` must be of a command that [`Self::prepare`] saw.
    #[cfg(unix)]
    pub fn on(child: &Child) -> io::Result<Self> {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};

        let watchdog = Command::new("/bin/sh")
            .args(["-c", WATCHDOG, "tsk-leash", &child.id().to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // What ends this process at a terminal must leave the watchdog.
            .process_group(0)
            .spawn()?;
        Ok(Self { watchdog })
    }

    #[cfg(windows)]
    pub fn on(child: &Child) -> io::Result<Self> {
        super::job::Job::contain(child, true)
            .map(|job| Self { _job: job })
            .ok_or_else(|| io::Error::other("could not put it in a job of its own"))
    }
}

#[cfg(unix)]
impl Drop for Leash {
    fn drop(&mut self) {
        // Its stdin is still open here, so it is ended while it waits and signals nobody.
        let _ = self.watchdog.kill();
        let _ = self.watchdog.wait();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::{Command, ExitStatus, Stdio};
    use std::time::{Duration, Instant};

    use super::*;

    /// As when a script started this process in the background: `SIGINT` is ignored, and only
    /// [`Leash::prepare`] has the child heed it again.
    fn group_of_its_own(script: &str) -> Child {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command.stdin(Stdio::null()).stdout(Stdio::piped());
        let ignored = || {
            // SAFETY: sets a disposition and nothing else.
            unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) };
            Ok(())
        };
        // SAFETY: `signal` may be called between fork and exec.
        unsafe { command.pre_exec(ignored) };
        Leash::prepare(&mut command);
        command.spawn().expect("sh")
    }

    /// One that ignores `SIGINT` from here on: it has said so.
    fn deaf_group() -> Child {
        let script = "trap '' INT; echo deaf; while :; do sleep 0.1; done";
        let mut child = group_of_its_own(script);
        let mut said = [0; 5];
        let stdout = child.stdout.as_mut().expect("stdout");
        std::io::Read::read_exact(stdout, &mut said).expect("a word");
        assert_eq!(&said, b"deaf\n");
        child
    }

    fn ends(child: &mut Child) -> ExitStatus {
        let asked = Instant::now();
        loop {
            if let Some(status) = child.try_wait().expect("look") {
                return status;
            }
            if asked.elapsed() > Duration::from_secs(20) {
                let _ = child.kill();
                panic!("nobody ended it");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The end of the watchdog's stdin is what it sees when the process that holds it is killed.
    #[test]
    fn a_child_ends_when_the_leash_is_cut_and_stays_when_it_is_dropped() {
        let mut kept = group_of_its_own("exec sleep 60");
        drop(Leash::on(&kept).expect("leash"));
        let mut child = group_of_its_own("exec sleep 60");
        let mut leash = Leash::on(&child).expect("leash");
        drop(leash.watchdog.stdin.take());
        let status = ends(&mut child);
        assert_eq!(status.signal(), Some(libc::SIGINT));
        assert!(kept.try_wait().expect("look").is_none());
        kept.kill().expect("kill");
        kept.wait().expect("end");
    }

    /// The `sh` of another system reads the script in its own way. Those that are here, at least.
    #[test]
    fn the_watchdog_works_in_every_shell_there_is() {
        let works = |shell: &str, mut child: Child, signal| {
            let mut watchdog = Command::new(shell)
                .args(["-c", WATCHDOG, "tsk-leash", &child.id().to_string()])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("watchdog");
            assert_eq!(ends(&mut child).signal(), Some(signal), "{shell}");
            ends(&mut watchdog);
        };
        std::thread::scope(|scope| {
            for shell in ["/bin/sh", "/bin/dash", "/bin/bash", "/bin/ksh", "/bin/zsh"] {
                if std::path::Path::new(shell).exists() {
                    let heeds = || group_of_its_own("exec sleep 60");
                    scope.spawn(move || works(shell, heeds(), libc::SIGINT));
                    scope.spawn(move || works(shell, deaf_group(), libc::SIGKILL));
                }
            }
        });
    }

    /// Before the watchdog is there, the system itself sees to it. It goes by the thread.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_child_ends_with_the_thread_that_started_it() {
        let started = std::thread::spawn(|| group_of_its_own("exec sleep 60"));
        let mut child = started.join().expect("thread");
        assert_eq!(ends(&mut child).signal(), Some(libc::SIGINT));
    }

    #[test]
    fn a_child_that_ignores_the_first_signal_is_ended_too() {
        let mut child = deaf_group();
        let mut leash = Leash::on(&child).expect("leash");
        drop(leash.watchdog.stdin.take());
        let status = ends(&mut child);
        assert_eq!(status.signal(), Some(libc::SIGKILL));
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use super::*;

    /// The system closes the handles of a process that is gone, which is all a drop does.
    #[test]
    fn a_child_ends_with_its_job() {
        let mut child = Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .expect("ping");
        let leash = Leash::on(&child).expect("leash");
        assert!(child.try_wait().expect("look").is_none());
        let started = Instant::now();
        drop(leash);
        child.wait().expect("ends");
        assert!(started.elapsed() < Duration::from_secs(20));
    }
}
