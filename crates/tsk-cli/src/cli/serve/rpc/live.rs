//! Who is connected to this server, and telling them that the board changed.
//!
//! Whoever saves only notes it and wakes the links. Each link then tells its own device, on a thread
//! that waits for nobody else: one that stopped reading holds up neither the save nor the others.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use uuid::Uuid;

use super::view::{DeviceView, PresenceView};
use crate::devices::Device;
use crate::transport::{Hello, Peer};

/// The longest version that a device may say it runs.
const VERSION_MAX: usize = 32;

/// How many saves are kept for links that did not tell of them yet. One that is further behind
/// leaves out the oldest.
const SAVES_KEPT: usize = 64;

/// The links of one server.
#[derive(Default)]
pub(in crate::cli::serve) struct Live {
    state: Mutex<State>,
    woken: Condvar,
}

#[derive(Default)]
struct State {
    /// Moves each time the links are woken.
    wakes: u64,
    /// The last versions of the board that this server saved, oldest first, each by its wake.
    saved: VecDeque<(u64, String)>,
    next: u64,
    here: BTreeMap<u64, Here>,
}

struct Here {
    device: Uuid,
    tsk: String,
    peer: Peer,
}

impl Live {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Have every link look now whether there is something to tell.
    pub(in crate::cli::serve) fn wake(&self) {
        self.lock().wakes += 1;
        self.woken.notify_all();
    }

    /// Note that this server saved the board as `version`, and wake the links. Saves have to be
    /// noted in the order they are made.
    pub(super) fn saved(&self, version: String) {
        let mut state = self.lock();
        state.wakes += 1;
        let wake = state.wakes;
        if state.saved.len() == SAVES_KEPT {
            state.saved.pop_front();
        }
        state.saved.push_back((wake, version));
        drop(state);
        self.woken.notify_all();
    }

    /// What was saved after the wake `last`, oldest first, and the latest wake.
    pub(super) fn saved_since(&self, last: u64) -> (u64, Vec<String>) {
        let state = self.lock();
        let later = state.saved.iter().filter(|(wake, _)| *wake > last);
        let versions = later.map(|(_, version)| version.clone()).collect();
        (state.wakes, versions)
    }

    /// Wait until the links are woken after `last`, up to `timeout`. Gives what to wait after next.
    pub(in crate::cli::serve) fn wait_after(&self, last: u64, timeout: Duration) -> u64 {
        let waited = self
            .woken
            .wait_timeout_while(self.lock(), timeout, |state| state.wakes == last);
        waited.unwrap_or_else(PoisonError::into_inner).0.wakes
    }

    /// Note that `device` is here, for as long as what this gives back is kept.
    pub(in crate::cli::serve) fn enter(
        &self,
        device: Uuid,
        hello: &Hello,
        peer: &Peer,
    ) -> Presence<'_> {
        let mut state = self.lock();
        let place = state.next;
        state.next += 1;
        let here = Here {
            device,
            tsk: version_said(&hello.tsk),
            peer: peer.clone(),
        };
        state.here.insert(place, here);
        Presence { live: self, place }
    }

    /// The way to `device`, for a test that fills it.
    #[cfg(test)]
    pub(in crate::cli::serve) fn peer(&self, device: Uuid) -> Option<Peer> {
        let state = self.lock();
        let mut here = state.here.values();
        here.find(|here| here.device == device)
            .map(|here| here.peer.clone())
    }

    /// Those of `devices` that are here, each once, by the link that was heard from last.
    pub(super) fn present(&self, devices: &[Device]) -> Vec<PresenceView> {
        let state = self.lock();
        let present = devices.iter().filter_map(|device| {
            let links = state.here.values().filter(|here| here.device == device.id);
            let (silent, here) = links
                .map(|here| (here.peer.silent_for(), here))
                .min_by_key(|(silent, _)| *silent)?;
            let seen = SystemTime::now()
                .checked_sub(silent)
                .and_then(|seen| seen.duration_since(UNIX_EPOCH).ok());
            Some(PresenceView {
                device: DeviceView::of(device),
                tsk: here.tsk.clone(),
                last_seen: seen.unwrap_or_default().as_secs(),
            })
        });
        present.collect()
    }
}

/// Goes when the link does, however that ends.
pub(in crate::cli::serve) struct Presence<'a> {
    live: &'a Live,
    place: u64,
}

impl Drop for Presence<'_> {
    fn drop(&mut self) {
        self.live.lock().here.remove(&self.place);
    }
}

/// A version as others may be shown it: these are the device's own words.
fn version_said(said: &str) -> String {
    let plain = |c: &char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+');
    said.chars().filter(plain).take(VERSION_MAX).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_is_shown_without_what_no_version_has() {
        assert_eq!(version_said("0.16.0-dev+1a2b"), "0.16.0-dev+1a2b");
        assert_eq!(version_said("1.0\u{1b}[2J\n owner"), "1.02Jowner");
        assert_eq!(version_said(&"9".repeat(500)).len(), 32);
    }

    #[test]
    fn a_link_that_is_far_behind_hears_of_the_last_saves() {
        let live = Live::default();
        live.wake();
        for save in 0..SAVES_KEPT + 3 {
            live.saved(save.to_string());
        }
        let (latest, saved) = live.saved_since(0);
        assert_eq!(saved.len(), SAVES_KEPT);
        assert_eq!(
            (saved[0].as_str(), saved[SAVES_KEPT - 1].as_str()),
            ("3", "66")
        );
        assert_eq!(live.saved_since(latest - 1).1, ["66"]);
        assert_eq!(live.saved_since(latest), (latest, vec![]));
    }

    #[test]
    fn a_wake_between_two_waits_is_not_missed() {
        let live = Live::default();
        let last = live.wait_after(1, Duration::ZERO);
        live.wake();
        let waited = std::time::Instant::now();
        let next = live.wait_after(last, Duration::from_secs(60));
        assert!(next > last && waited.elapsed() < Duration::from_secs(30));
    }
}
