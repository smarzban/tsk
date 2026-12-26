//! The signals that end a hub. It leaves in order: every link is closed, and with it the way to
//! the board that a server keeps on the other machine.

use std::sync::atomic::{AtomicBool, Ordering};

static ASKED: AtomicBool = AtomicBool::new(false);

/// Take note of a request to end from now on, instead of ending on the spot.
pub fn listen() -> std::io::Result<()> {
    platform::listen()
}

/// This process was asked to end.
pub fn asked() -> bool {
    ASKED.load(Ordering::SeqCst)
}

#[cfg(unix)]
mod platform {
    use super::{Ordering, ASKED};

    extern "C" fn note(_: libc::c_int) {
        // Nothing but a store to an atomic is safe here.
        ASKED.store(true, Ordering::SeqCst);
    }

    pub(super) fn listen() -> std::io::Result<()> {
        let handler = note as extern "C" fn(libc::c_int);
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // SAFETY: `note` only stores to an atomic, and lives as long as the program.
            let before = unsafe {
                let before = libc::signal(signal, handler as libc::sighandler_t);
                // `nohup` had it ignored for a reason.
                if signal == libc::SIGHUP && before == libc::SIG_IGN {
                    libc::signal(signal, libc::SIG_IGN);
                }
                before
            };
            if before == libc::SIG_ERR {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
mod platform {
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;

    use super::{Ordering, ASKED};

    unsafe extern "system" fn note(_: u32) -> windows_sys::core::BOOL {
        ASKED.store(true, Ordering::SeqCst);
        1
    }

    pub(super) fn listen() -> std::io::Result<()> {
        // SAFETY: `note` only stores to an atomic, and lives as long as the program.
        if unsafe { SetConsoleCtrlHandler(Some(note), 1) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}
