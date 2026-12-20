//! Integration tests verifying `SystemDispatchHost` wakes `WorkerHub` when background work lands.

use crate::dispatch::{
    CleanupError, CleanupPlanRow, CleanupRefs, DispatchHost, HostKind, SystemDispatchHost,
};
use crate::domain::{AgentHost, Dispatch};
use crate::worker_hub::{WorkerEvent, WorkerHub};

#[test]
fn the_system_host_wakes_the_hub_when_its_work_lands() {
    let hub = WorkerHub::new();
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "tsk-hub-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut host = SystemDispatchHost::in_state_dir(&dir).waking(hub.waker());
    let checks = DispatchHost::begin_git_checks(&mut host, vec![dir.clone()]);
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
    let mut host = SystemDispatchHost::in_state_dir(&dir).waking(hub.waker());
    let plan = CleanupPlanRow {
        task_id: uuid::Uuid::new_v4(),
        number: 12,
        title: "T12".into(),
        project: dir.clone(),
        record: Dispatch {
            argv: vec!["agent".into()],
            worktree: dir.join("worktree").to_string_lossy().into_owned(),
            branch: "tsk/t12".into(),
            base: None,
            base_commit: None,
            base_remote: None,
            base_ref: None,
            host: AgentHost::Herdr,
            session: "w1".into(),
            at: std::time::SystemTime::now(),
            cleaned: false,
        },
        refs: CleanupRefs::Cached,
    };
    let batch = DispatchHost::begin_cleanup_inspections(&mut host, vec![plan], HostKind::Rex);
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
        [Err(CleanupError::OtherHost(_))]
    ));
}
