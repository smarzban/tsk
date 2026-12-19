//! The board's one wake path for work that runs off its event loop.
//!
//! Every background worker (branch lookups, dispatch checks and launches, cleanup inspection
//! and runs, pull-request probes and merges, reply delivery, the release check) lands its
//! result where the board reads it, then sends a [`WorkerEvent`] through a [`WorkerWaker`].
//! The session drains the [`WorkerHub`] once per turn and paints only when something arrived,
//! so work in flight costs no frames while nothing lands.
//!
//! A waker made with [`WorkerWaker::none`] drops every event: hosts that run their work inline
//! (the test hosts) land it before the intent returns, and the intent's own frame paints it.

use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};

/// What landed. The board applies every kind on each turn, so the variant names the source for
/// counting and tests; a result itself lives on the job handle the board already holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkerEvent {
    /// A default-branch lookup or a base picker's branch listing.
    BranchLookup,
    /// A marked-set card's git-repository checks.
    DispatchChecks,
    /// One launch of a single, marked-set, or released dispatch.
    Launch,
    /// A cleanup card's worktree, branch, and workspace inspection.
    CleanupInspected,
    /// One row of a confirmed cleanup.
    CleanupRow,
    /// A cleanup card's fetch and merged recheck.
    MergeCheck,
    /// A cleanup card's pull-request lookup.
    PullRequest,
    /// One row of a board `m` merge.
    Merge,
    /// A reply or closing message sent to a running agent.
    Reply,
    /// The release check finished.
    UpdateCheck,
}

/// The sending half, cloned into every worker. Never blocks; a board that already exited
/// just drops the event.
#[derive(Debug, Clone, Default)]
pub struct WorkerWaker(Option<Sender<WorkerEvent>>);

impl WorkerWaker {
    /// A waker that drops every event: for work that lands inline.
    pub fn none() -> Self {
        Self(None)
    }

    pub fn wake(&self, event: WorkerEvent) {
        if let Some(sender) = &self.0 {
            let _ = sender.send(event);
        }
    }
}

/// The receiving half, owned by the board session.
#[derive(Debug)]
pub struct WorkerHub {
    sender: Sender<WorkerEvent>,
    receiver: Receiver<WorkerEvent>,
}

impl Default for WorkerHub {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkerHub {
    pub fn new() -> Self {
        let (sender, receiver) = channel();
        Self { sender, receiver }
    }

    pub fn waker(&self) -> WorkerWaker {
        WorkerWaker(Some(self.sender.clone()))
    }

    /// Take every event that has arrived, without waiting.
    pub fn drain(&self) -> Vec<WorkerEvent> {
        let mut events = Vec::new();
        loop {
            match self.receiver.try_recv() {
                Ok(event) => events.push(event),
                // The hub holds a sender itself, so the channel never disconnects.
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => return events,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hub_drains_what_workers_sent_and_nothing_twice() {
        let hub = WorkerHub::new();
        assert!(hub.drain().is_empty());
        let waker = hub.waker();
        std::thread::spawn(move || {
            waker.wake(WorkerEvent::Launch);
            waker.wake(WorkerEvent::Reply);
        })
        .join()
        .expect("worker");
        assert_eq!(hub.drain(), vec![WorkerEvent::Launch, WorkerEvent::Reply]);
        assert!(hub.drain().is_empty());
    }

    #[test]
    fn the_system_host_wakes_the_hub_when_its_work_lands() {
        let hub = WorkerHub::new();
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "tsk-hub-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let mut host = crate::dispatch::SystemDispatchHost::in_state_dir(&dir).waking(hub.waker());
        let checks = crate::dispatch::DispatchHost::begin_git_checks(&mut host, vec![dir.clone()]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut events = Vec::new();
        while events.is_empty() {
            assert!(std::time::Instant::now() < deadline, "the check lands");
            std::thread::sleep(std::time::Duration::from_millis(2));
            events = hub.drain();
        }
        assert_eq!(events, vec![WorkerEvent::DispatchChecks]);
        assert!(checks.take().is_some(), "the result landed before the wake");
    }

    /// The real host inspects a cleanup card's worktrees on its own thread and wakes the hub
    /// once each lands. A Herdr dispatch seen from Rex refuses before any git or host call.
    #[test]
    fn the_system_host_lands_cleanup_inspections_and_wakes_the_hub() {
        let hub = WorkerHub::new();
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "tsk-hub-inspect-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let mut host = crate::dispatch::SystemDispatchHost::in_state_dir(&dir).waking(hub.waker());
        let plan = crate::dispatch::CleanupPlanRow {
            task_id: uuid::Uuid::new_v4(),
            number: 12,
            title: "T12".into(),
            project: dir.clone(),
            record: crate::domain::Dispatch {
                argv: vec!["agent".into()],
                worktree: dir.join("worktree").to_string_lossy().into_owned(),
                branch: "tsk/t12".into(),
                base: None,
                base_commit: None,
                base_remote: None,
                base_ref: None,
                host: crate::domain::AgentHost::Herdr,
                session: "w1".into(),
                at: std::time::SystemTime::now(),
                cleaned: false,
            },
            refs: crate::dispatch::CleanupRefs::Cached,
        };
        let batch = crate::dispatch::DispatchHost::begin_cleanup_inspections(
            &mut host,
            vec![plan],
            crate::dispatch::HostKind::Rex,
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut events = Vec::new();
        while events.is_empty() {
            assert!(std::time::Instant::now() < deadline, "the inspection lands");
            std::thread::sleep(std::time::Duration::from_millis(2));
            events = hub.drain();
        }
        assert_eq!(events, vec![WorkerEvent::CleanupInspected]);
        let results = batch.results().expect("the result landed before the wake");
        assert!(matches!(
            results.as_slice(),
            [Err(crate::dispatch::CleanupError::OtherHost(_))]
        ));
    }

    #[test]
    fn a_none_waker_drops_events() {
        WorkerWaker::none().wake(WorkerEvent::Launch);
    }
}
