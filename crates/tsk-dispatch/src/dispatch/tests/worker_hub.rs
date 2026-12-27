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
            env: None,
            operation_id: None,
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

#[test]
fn the_system_host_lands_review_launches_and_wakes_the_hub() {
    use crate::agents::ConfigDocument;
    use crate::dispatch::review::{ReviewLaunchError, ReviewLaunchRequest};
    use crate::domain::{BlockOn, DomainState, ProvenanceOrigin, ReviewDraft, TaskScope};

    let hub = WorkerHub::new();
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "tsk-hub-review-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut state = DomainState::new();
    let id = state
        .create(
            "Review off loop",
            None,
            TaskScope::Project {
                path: "/repos/app".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    state.assign(id, Some("claude".into())).expect("assign");
    state
        .record_dispatch(
            id,
            Dispatch {
                argv: vec!["claude".into()],
                worktree: dir.join("missing-wt").to_string_lossy().into_owned(),
                branch: "tsk/t1-review".into(),
                base: None,
                base_ref: None,
                base_commit: None,
                base_remote: None,
                host: AgentHost::Herdr,
                session: "w1".into(),
                at: std::time::SystemTime::UNIX_EPOCH,
                cleaned: false,
                env: None,
                operation_id: None,
            },
        )
        .expect("dispatch");
    state
        .review(
            id,
            ReviewDraft::from_input(
                Some("done"),
                &["check".into()],
                None,
                BlockOn::Agent("pi".into()),
            )
            .expect("draft"),
            "claude",
        )
        .expect("review");
    state.assign_numbers_for_persistence();
    let task = state.get(id).expect("task").clone();
    let profiles = ConfigDocument::parse("[agent.pi]\ncommand = [\"pi\"]\n")
        .agent_profiles()
        .expect("profiles");
    let request = ReviewLaunchRequest {
        project: None,
        number: task.number.expect("number"),
        task,
        profiles,
        project_archived: false,
        archived_projects: std::collections::BTreeSet::new(),
        host_kind: HostKind::Herdr,
        reviewer: "pi".into(),
    };
    let mut host = SystemDispatchHost::in_state_dir(&dir).waking(hub.waker());
    let job = DispatchHost::begin_review_launch(&mut host, request);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut events = Vec::new();
    while events.is_empty() {
        assert!(std::time::Instant::now() < deadline, "review launch lands");
        std::thread::sleep(std::time::Duration::from_millis(2));
        events = hub.drain();
    }
    assert_eq!(events, vec![WorkerEvent::ReviewLaunch]);
    assert!(matches!(
        job.take(),
        Some(Err(ReviewLaunchError::WorktreeMissing(_)))
    ));
}

#[cfg(unix)]
#[test]
fn the_system_host_refuses_symlink_aliased_archived_projects_off_loop() {
    use crate::agents::ConfigDocument;
    use crate::dispatch::review::{ReviewLaunchError, ReviewLaunchRequest};
    use crate::domain::{BlockOn, DomainState, ProvenanceOrigin, ReviewDraft, TaskScope};

    let hub = WorkerHub::new();
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "tsk-hub-archived-symlink-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let real_project = dir.join("real-repo");
    let link_project = dir.join("link-repo");
    std::fs::create_dir_all(&real_project).expect("real repo");
    std::os::unix::fs::symlink(&real_project, &link_project).expect("symlink");

    let mut state = DomainState::new();
    let id = state
        .create(
            "Archived via symlink",
            None,
            TaskScope::Project {
                path: link_project.to_string_lossy().into_owned(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    state.assign(id, Some("claude".into())).expect("assign");
    state
        .record_dispatch(
            id,
            Dispatch {
                argv: vec!["claude".into()],
                worktree: dir.join("wt").to_string_lossy().into_owned(),
                branch: "tsk/t1-archived".into(),
                base: None,
                base_ref: None,
                base_commit: None,
                base_remote: None,
                host: AgentHost::Herdr,
                session: "w1".into(),
                at: std::time::SystemTime::UNIX_EPOCH,
                cleaned: false,
                env: None,
                operation_id: None,
            },
        )
        .expect("dispatch");
    state
        .review(
            id,
            ReviewDraft::from_input(
                Some("done"),
                &["check".into()],
                None,
                BlockOn::Agent("pi".into()),
            )
            .expect("draft"),
            "claude",
        )
        .expect("review");
    state.assign_numbers_for_persistence();
    let task = state.get(id).expect("task").clone();
    let profiles = ConfigDocument::parse("[agent.pi]\ncommand = [\"pi\"]\n")
        .agent_profiles()
        .expect("profiles");
    let mut archived_projects = std::collections::BTreeSet::new();
    archived_projects.insert(real_project.to_string_lossy().into_owned());
    let request = ReviewLaunchRequest {
        project: None,
        number: task.number.expect("number"),
        task,
        profiles,
        project_archived: false,
        archived_projects,
        host_kind: HostKind::Herdr,
        reviewer: "pi".into(),
    };
    let mut host = SystemDispatchHost::in_state_dir(&dir).waking(hub.waker());
    let job = DispatchHost::begin_review_launch(&mut host, request);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut events = Vec::new();
    while events.is_empty() {
        assert!(std::time::Instant::now() < deadline, "review launch lands");
        std::thread::sleep(std::time::Duration::from_millis(2));
        events = hub.drain();
    }
    assert_eq!(events, vec![WorkerEvent::ReviewLaunch]);
    assert_eq!(job.take(), Some(Err(ReviewLaunchError::Archived)));
    let _ = std::fs::remove_dir_all(&dir);
}
