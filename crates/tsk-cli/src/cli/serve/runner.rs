//! A device that runs agents for the board, while it is connected as one. What is done there is
//! asked for through the door that is held open to it, by this process and any other of the owner's.

use std::sync::{Arc, PoisonError};
use std::thread;

use super::link::{Board, News, HELLO_TIMEOUT};
use super::rpc::Caller;
use super::HomeError;
use crate::dispatch::exec::{hold_door, home_router};
use crate::dispatch::{
    launch_released_with_host, released_message, take_launches, HostKind, Released, ReleasedStart,
    SystemDispatchHost,
};
use crate::domain::{DomainState, EnvId};
use crate::store::TaskStore;
use crate::transport::{connect, Hello, Home, RefuseAll, Streams, Welcome};

/// Hold the connection of the runner `device` until it leaves, comes back over another one, or is no
/// runner of the board `home` any more. It asks for nothing over this.
pub(super) fn serve(
    board: &Arc<Board>,
    streams: Streams,
    device: &Welcome,
    home: &Home,
    news: impl Fn(News<'_>),
) -> Result<(), HomeError> {
    let link = device.link.unwrap_or_default();
    let machine = EnvId::of_device(device.device);
    let hello = Hello::new(board.id.clone(), &[]);
    let runner = connect(streams, &hello, Some(&machine), RefuseAll, HELLO_TIMEOUT)
        .map_err(|error| HomeError::refused("no-link", error.to_string()))?;
    let _ = runner.keep_alive_every(board.patience.beat);
    // Tasks can be sent to its machine, whether or not it ever looked at the board.
    let caller = Caller {
        device: device.device,
        home: home.clone(),
    };
    if let Err(error) = board.enroll(&caller) {
        board.log.warn(&error.message);
    }
    news(News::Connected(device));
    let stays = || {
        let same = |now: crate::devices::Device| now.runner && now.runner_link == link;
        board.may_stay(device.device, home) && board.device(device.device, home).is_ok_and(same)
    };
    let held = hold_door(board.store.path(), device, link, runner, stays);
    news(News::Gone(device));
    held.map(drop).map_err(HomeError::store)
}

impl Board {
    /// Launch what `saved` holds for runners: the tasks that the owner approved for them, and a done
    /// just started. Each outcome is saved as it lands. The tasks, as they are told of right away.
    pub(super) fn launch_approved(&self, saved: &DomainState) -> Vec<Released> {
        let mut state = saved.clone();
        let launches = take_launches(&mut state);
        if launches.is_empty() {
            return Vec::new();
        }
        let told = launches.iter().map(|launch| Released {
            number: launch.number,
            after: launch.after,
            start: ReleasedStart::Launching(launch.assignee.clone()),
        });
        let told = told.collect();
        let (store, log) = (TaskStore::new(self.store.path()), Arc::clone(&self.log));
        let launching = thread::spawn(move || {
            // Nobody asks for it in person here, so only what is approved on the task goes.
            let mut host = SystemDispatchHost::in_state_dir(store.path())
                .routing(home_router(store.path(), false));
            let kind = HostKind::Standalone;
            let done = launch_released_with_host(&store, &mut state, launches, kind, &mut host);
            if let Some(line) = released_message(&done) {
                log.say(crate::text::terminal_text(&line));
            }
        });
        let mut all = self
            .launching
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        all.retain(|launching| !launching.is_finished());
        all.push(launching);
        told
    }

    /// Wait for the launches that are under way. When the server ends, those over its own links have
    /// just been cut off.
    pub(super) fn finish_launches(&self) {
        let all = std::mem::take(
            &mut *self
                .launching
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for launching in all {
            let _ = launching.join();
        }
    }
}
