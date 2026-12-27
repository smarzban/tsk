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
/// because this process cannot fork a watchdog of its own safely, with threads running.
#[cfg(unix)]
const WATCHDOG: &str = r#"
read -r line
kill -INT "-$1" || exit 0
for second in 1 2 3; do
  sleep 1
  kill -0 "-$1" || exit 0
done
kill -KILL "-$1"
"#;

impl Leash {
    /// On Unix `child` must lead a process group of its own.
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

    fn group_of_its_own(script: &str) -> Child {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]).process_group(0);
        // Tests that a script runs in the background have it ignored, and would hand that on.
        let heeds = || {
            // SAFETY: sets a disposition and nothing else.
            unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
            Ok(())
        };
        // SAFETY: `signal` may be called between fork and exec.
        unsafe { command.pre_exec(heeds) };
        command.stdin(Stdio::null()).spawn().expect("sh")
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

    #[test]
    fn a_child_that_ignores_the_first_signal_is_ended_too() {
        let mut child = group_of_its_own("trap '' INT; while :; do sleep 0.1; done");
        let mut leash = Leash::on(&child).expect("leash");
        std::thread::sleep(Duration::from_millis(200));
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
