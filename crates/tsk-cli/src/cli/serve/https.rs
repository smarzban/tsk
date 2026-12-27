//! The server behind `tailscale serve`: a loopback listener, the one route that leads to it, and
//! an eye on Funnel for as long as both are there.

use std::io;
use std::path::Path;
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use super::link::{receive, Board};
use super::log::Log;
use super::stop;
use super::tailscale::{own_name, Route, Served, FUNNEL_ON};
use super::HomeError;
use crate::transport::{LinkUrl, Listener};

/// How often it is asked whether Funnel was turned on meanwhile.
const FUNNEL_EVERY: Duration = Duration::from_secs(15);

/// How many times in a row that may get no answer. Not knowing is not the same as off.
const FUNNEL_MISSES: u32 = 3;

/// How often the server looks whether it is to end.
const LOOK_EVERY: Duration = Duration::from_millis(200);

pub(super) fn run(state_dir: &Path, https: u16, port: u16) -> Result<(), HomeError> {
    let log = Log::to_terminal();
    if let Err(error) = stop::listen() {
        // It works without: a signal then ends it as it ends any program.
        log.warn(&format!("could not listen for signals: {error}"));
    }
    let board = Board::open(state_dir, log)?;
    let result = run_board(&board, https, port);
    board.log.finish();
    result
}

fn run_board(board: &Arc<Board>, https: u16, port: u16) -> Result<(), HomeError> {
    let name = own_name()?;
    let url = LinkUrl::parse(&format!("https://{name}:{https}"));
    let url = url.map_err(|error| HomeError::refused("tailscale-failed", error.to_string()))?;
    let served = Served::now()?;
    served.check_funnel()?;
    if served.has(https) {
        return Err(HomeError::refused(
            "port-in-use",
            format!("tailscale serve has something on port {https} already, which stays as it is; choose another with --https-port"),
        ));
    }
    // Before the route, which must never lead to a port that something else could take.
    let no_listener = |error: io::Error| {
        HomeError::refused(
            "port-in-use",
            format!("could not listen on 127.0.0.1: {error}"),
        )
    };
    let listener = Listener::bind(port, [url.authority()]).map_err(no_listener)?;
    let to = listener.local_addr().map_err(no_listener)?.port();
    let stopper = listener.stopper().map_err(no_listener)?;
    let Some(route) = Route::open(&name, https, to, &stop::asked)? else {
        return Ok(());
    };
    // Only now: whoever came while the route was made waits in the socket until Funnel was seen
    // to be off with the route in place, and is hung up on when it was not.
    let accepting = {
        let (board, authority) = (Arc::clone(board), url.authority());
        thread::spawn(move || {
            listener.run(move |arrival| {
                receive(&board, arrival.streams, &authority, arrival.slot);
            })
        })
    };
    board.log.say(format!("serving {url}"));
    let result = keep(route);
    stopper.stop();
    board.end();
    board.finish_launches();
    let _ = accepting.join();
    result
}

/// Hold `route` until this process is asked to end, or it is no longer safe to.
fn keep(mut route: Route) -> Result<(), HomeError> {
    let (send, funnel) = channel();
    // On a thread of its own: tailscale may take long to answer.
    thread::spawn(move || send.send(until_unsafe(FUNNEL_EVERY, || Served::now()?.check_funnel())));
    loop {
        match funnel.recv_timeout(LOOK_EVERY) {
            Ok(error) => return Err(error),
            Err(RecvTimeoutError::Disconnected) => {
                return Err(HomeError::refused(
                    "tailscale-failed",
                    "nothing watches Funnel any more",
                ))
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        if stop::asked() {
            return Ok(());
        }
        if let Some(reason) = route.ended() {
            return Err(HomeError::refused("tailscale-failed", reason));
        }
    }
}

/// Ask `check` again and again, and give back why it is no longer safe to serve: Funnel is on, or
/// nobody has known for a while.
fn until_unsafe(every: Duration, check: impl Fn() -> Result<(), HomeError>) -> HomeError {
    let mut missed = 0;
    loop {
        thread::sleep(every);
        let Err(error) = check() else {
            missed = 0;
            continue;
        };
        missed += 1;
        let on = matches!(&error, HomeError::Refused { code, .. } if *code == FUNNEL_ON);
        if on || missed == FUNNEL_MISSES {
            return error;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[test]
    fn serving_ends_when_funnel_comes_on_or_nobody_knows() {
        let on = || HomeError::refused(FUNNEL_ON, "on");
        let unknown = || HomeError::refused("tailscale-failed", "no answer");
        let off = || Ok(());
        // What each look finds, and how many are left when it ends.
        for (looks, left, why) in [
            (vec![off(), off(), Err(on()), off()], 1, on()),
            (vec![Err(unknown()), Err(on()), off()], 1, on()),
            (
                vec![
                    Err(unknown()),
                    Err(unknown()),
                    off(),
                    Err(unknown()),
                    Err(unknown()),
                    Err(unknown()),
                    off(),
                ],
                1,
                unknown(),
            ),
        ] {
            let looks = RefCell::new(looks.into_iter());
            let look = || looks.borrow_mut().next().expect("asked too often");
            assert_eq!(until_unsafe(Duration::ZERO, look), why);
            assert_eq!(looks.borrow().len(), left);
        }
    }
}
