//! Git worktree listing, Herdr error envelopes, cleanup guardrails, and inspection tests.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::Ordering;
use std::time::SystemTime;
#[cfg(unix)]
use std::time::{Duration, Instant};

use serde_json::Value;

#[cfg(unix)]
use crate::domain::DomainState;
use crate::domain::{Dispatch, TaskEventKind};

use super::super::system::git::git_worktree_paths;
use super::super::system::herdr::herdr_json;
use super::super::*;
use super::kit::*;

#[test]
fn git_worktree_listing_survives_prunable_entries_whose_directories_are_gone() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("tsk-dispatch-prunable-{nanos}-{seq}"));
    let repo = root.join("repo");
    fs::create_dir_all(&repo).expect("repo dir");
    struct Guard(PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _guard = Guard(root.clone());

    let git = |args: &[&str]| {
        Command::new("git")
            .args(["-C"])
            .arg(&repo)
            .args(args)
            .output()
            .expect("run git")
    };
    assert!(git(&["init", "-q"]).status.success());
    fs::write(repo.join("README"), "init\n").expect("write readme");
    assert!(git(&["add", "."]).status.success());
    assert!(git(&[
        "-c",
        "user.email=tsk@example.com",
        "-c",
        "user.name=tsk",
        "commit",
        "-qm",
        "init",
    ])
    .status
    .success());
    let stale = root.join("stale").join("wt");
    assert!(
        git(&["worktree", "add", "--detach", stale.to_str().expect("utf8")])
            .status
            .success()
    );
    // Delete the worktree's whole parent tree without pruning it: git keeps listing
    // the entry as prunable with no resolvable path or parent, and that must not fail
    // the listing for every other worktree.
    fs::remove_dir_all(root.join("stale")).expect("remove stale tree");

    let listed = git_worktree_paths(&repo).expect("worktree paths");
    let canonical_repo = repo.canonicalize().expect("canonical repo");
    assert!(
        listed.contains(&canonical_repo),
        "listing must keep resolvable worktrees: {listed:?}"
    );
}

#[test]
fn successful_herdr_command_may_have_empty_stdout() {
    let output = Output {
        status: exit_code(0),
        stdout: Vec::new(),
        stderr: Vec::new(),
    };
    assert_eq!(herdr_json(output).expect("empty success"), Value::Null);
}

#[test]
fn herdr_error_envelope_surfaces_its_message() {
    let output = Output {
        status: exit_code(1),
        stdout: Vec::new(),
        stderr: br#"{"error":{"code":"linked_worktree_source","message":"New and open worktree actions start from the repo parent workspace."},"id":"cli:worktree:create"}"#.to_vec(),
    };
    assert_eq!(
        herdr_json(output).unwrap_err(),
        "herdr: New and open worktree actions start from the repo parent workspace."
    );
}

#[test]
fn herdr_error_envelope_without_message_falls_back_to_code() {
    let output = Output {
        status: exit_code(1),
        stdout: Vec::new(),
        stderr: br#"{"error":{"code":"workspace_gone"},"id":"cli:worktree:remove"}"#.to_vec(),
    };
    assert_eq!(herdr_json(output).unwrap_err(), "herdr: workspace_gone");
}

#[test]
fn plain_text_herdr_failure_stays_verbatim() {
    let output = Output {
        status: exit_code(1),
        stdout: Vec::new(),
        stderr: b"herdr: socket not found\n".to_vec(),
    };
    assert_eq!(herdr_json(output).unwrap_err(), "herdr: socket not found");
}

#[test]
fn herdr_failure_without_detail_reports_exit_status() {
    let output = Output {
        status: exit_code(1),
        stdout: Vec::new(),
        stderr: Vec::new(),
    };
    assert_eq!(
        herdr_json(output).unwrap_err(),
        format!("herdr exited with {}", exit_code(1))
    );
    assert!(herdr_json(Output {
        status: exit_code(1),
        stdout: Vec::new(),
        stderr: Vec::new(),
    })
    .unwrap_err()
    .ends_with(": 1"));
}

#[test]
fn cleanup_guardrails_cover_dirty_unmerged_merged_and_missing_worktrees() {
    let (path, profiles) = profiles();
    for (label, inspection, expected, herdr_removes, branch_deletes) in [
        (
            "dirty",
            CleanupInspection {
                unreachable_remote: None,
                warning: None,
                base_available: true,
                worktree_exists: true,
                dirty: true,
                dirty_files: Vec::new(),
                checked_out_elsewhere: false,
                branch_merged: false,
                workspace_exists: true,
                target_matches: true,
            },
            Err(CleanupError::DirtyWorktree),
            0,
            0,
        ),
        (
            "unmerged",
            CleanupInspection {
                unreachable_remote: None,
                warning: None,
                base_available: true,
                worktree_exists: true,
                dirty: false,
                dirty_files: Vec::new(),
                checked_out_elsewhere: false,
                branch_merged: false,
                workspace_exists: true,
                target_matches: true,
            },
            Ok((WorktreeCleanup::Removed, BranchCleanup::Kept)),
            1,
            0,
        ),
        (
            "merged",
            CleanupInspection {
                unreachable_remote: None,
                warning: None,
                base_available: true,
                worktree_exists: true,
                dirty: false,
                dirty_files: Vec::new(),
                checked_out_elsewhere: false,
                branch_merged: true,
                workspace_exists: true,
                target_matches: true,
            },
            Ok((WorktreeCleanup::Removed, BranchCleanup::Removed)),
            1,
            1,
        ),
        (
            "missing",
            CleanupInspection {
                unreachable_remote: None,
                warning: None,
                base_available: true,
                worktree_exists: false,
                dirty: false,
                dirty_files: Vec::new(),
                checked_out_elsewhere: false,
                branch_merged: false,
                workspace_exists: false,
                target_matches: true,
            },
            Ok((WorktreeCleanup::Missing, BranchCleanup::Kept)),
            0,
            0,
        ),
    ] {
        let (mut state, id) = task();
        let mut launch = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut launch,
        )
        .expect("dispatch");
        let before = state.clone();
        let mut host = FakeHost {
            cleanup: Some(inspection),
            ..FakeHost::default()
        };
        let actual = clean_with_host(&mut state, id, HostKind::Herdr, &mut host)
            .map(|result| (result.worktree, result.branch));
        assert_eq!(actual, expected, "{label}");
        assert_eq!(host.removed_herdr, herdr_removes, "{label}");
        assert_eq!(host.deleted_branches, branch_deletes, "{label}");
        if label == "dirty" {
            assert_eq!(
                serde_json::to_value(&state).unwrap(),
                serde_json::to_value(&before).unwrap(),
                "dirty cleanup must mutate nothing"
            );
        } else {
            let task = state.get(id).expect("task");
            assert!(task.dispatch.as_ref().expect("dispatch").cleaned, "{label}");
            assert_eq!(
                task.history.last().map(|event| event.kind),
                Some(TaskEventKind::Cleaned),
                "{label}"
            );
            assert_eq!(
                clean_with_host(&mut state, id, HostKind::Herdr, &mut host),
                Err(CleanupError::AlreadyCleaned),
                "{label} repeat"
            );
        }
    }
    fs::remove_dir_all(path).expect("cleanup");
}

/// A bulk cleanup over two repositories, with the batch's shared probes and its repositories
/// side by side: every row still reads its worktree's status right before removing it, so
/// the one holding work stays, and every other row removes its worktree and merged branch.
#[cfg(unix)]
#[test]
fn a_bulk_cleanup_checks_every_worktree_for_work_however_it_batches() {
    let root = std::env::temp_dir().join(format!(
        "tsk-dispatch-bulk-clean-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut state = DomainState::new();
    let mut ids = hand_dispatched(&root, "one", 3, &mut state);
    ids.extend(hand_dispatched(&root, "two", 3, &mut state));
    state.assign_numbers_for_persistence();
    let dirty = [ids[1], ids[5]];
    for id in dirty {
        let record = state
            .get(id)
            .and_then(|task| task.dispatch.clone())
            .expect("record");
        fs::write(Path::new(&record.worktree).join("draft.txt"), "work").expect("draft");
    }
    let plan = ids
        .iter()
        .map(|id| cleanup_plan(&state, *id, CleanupRefs::Fetch).expect("plan"))
        .collect::<Vec<_>>();
    let job = CleanupJob::new(plan.len());
    let mut host = SystemDispatchHost::in_state_dir(root.join("state"));
    host.begin_cleanup(job.clone(), plan.clone(), HostKind::Standalone);
    let deadline = Instant::now() + Duration::from_secs(60);
    let rows = loop {
        assert!(Instant::now() < deadline, "the cleanup never settled");
        if let Some((rows, true)) = job.snapshot() {
            break rows;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    for ((row, id), planned) in rows.iter().zip(&ids).zip(&plan) {
        let worktree = Path::new(&planned.record.worktree);
        if dirty.contains(id) {
            assert!(
                matches!(row, CleanupSlot::Done(Err(CleanupError::DirtyWorktree))),
                "{row:?}"
            );
            assert!(worktree.join("draft.txt").exists());
        } else {
            let CleanupSlot::Done(Ok(result)) = row else {
                panic!("{row:?}");
            };
            assert_eq!(result.worktree, WorktreeCleanup::Removed);
            assert_eq!(result.branch, BranchCleanup::Removed);
            assert!(!worktree.exists());
        }
    }
    fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn cleanup_refuses_a_mismatched_removal_target_without_host_or_domain_mutation() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    let mut launch = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    run_with_host(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Herdr,
        &mut launch,
    )
    .expect("dispatch");
    let before = state.clone();
    let mut host = FakeHost {
        cleanup: Some(CleanupInspection {
            unreachable_remote: None,
            warning: None,
            base_available: true,
            worktree_exists: true,
            dirty: false,
            dirty_files: Vec::new(),
            checked_out_elsewhere: false,
            branch_merged: true,
            workspace_exists: true,
            target_matches: false,
        }),
        ..FakeHost::default()
    };

    assert_eq!(
        clean_with_host(&mut state, id, HostKind::Herdr, &mut host),
        Err(CleanupError::WorktreeMismatch)
    );
    assert_eq!(host.removed_herdr, 0);
    assert_eq!(host.removed_git, 0);
    assert_eq!(host.deleted_branches, 0);
    assert_eq!(
        serde_json::to_value(&state).unwrap(),
        serde_json::to_value(&before).unwrap()
    );
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn cleaned_marker_is_optional() {
    let record = Dispatch {
        argv: vec!["agent".into()],
        worktree: "/tmp/worktree".into(),
        branch: "tsk/t1-task".into(),
        base: None,
        base_ref: None,
        base_commit: None,
        base_remote: None,
        host: crate::domain::AgentHost::Herdr,
        session: "w1".into(),
        at: SystemTime::now(),
        cleaned: false,
        env: None,
        operation_id: None,
    };
    let value = serde_json::to_value(&record).unwrap();
    assert!(value.get("base").is_none());
    assert!(value.get("cleaned").is_none());
    let mut cleaned = record;
    cleaned.cleaned = true;
    assert_eq!(serde_json::to_value(cleaned).unwrap()["cleaned"], true);
}

#[test]
fn cleanup_refusal_codes_are_stable() {
    assert_eq!(CleanupError::NotDispatched.code(), "not-dispatched");
    assert_eq!(CleanupError::AlreadyCleaned.code(), "already-cleaned");
    assert_eq!(CleanupError::DirtyWorktree.code(), "dirty-worktree");
    assert_eq!(CleanupError::WorktreeMismatch.code(), "worktree-mismatch");
    assert_eq!(CleanupError::DispatchChanged.code(), "dispatch-changed");
    assert_eq!(CleanupError::Host("failed".into()).code(), "host-failed");
}

#[test]
fn system_inspection_sees_the_branch_checked_out_in_another_worktree() {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let root = std::env::temp_dir().join(format!(
        "tsk-dispatch-elsewhere-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let project = root.join("repo");
    std::fs::create_dir_all(&project).expect("mkdir");
    let git = |dir: &Path, args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("run git");
        assert!(output.status.success(), "{args:?}: {output:?}");
    };
    git(&project, &["init", "-q"]);
    git(
        &project,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    );
    let worktree = root.join("repo-t1");
    git(
        &project,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "tsk/t1-x",
            worktree.to_str().unwrap(),
        ],
    );
    let record = Dispatch {
        argv: vec!["agent".into()],
        worktree: worktree.to_string_lossy().into_owned(),
        branch: "tsk/t1-x".into(),
        base: None,
        base_ref: None,
        base_commit: None,
        base_remote: None,
        host: crate::domain::AgentHost::Herdr,
        session: "w9".into(),
        at: SystemTime::now(),
        cleaned: false,
        env: None,
        operation_id: None,
    };
    let inspect = || {
        SystemDispatchHost::in_state_dir(root.join("state"))
            .inspect_cleanup(&project, &record, HostKind::Standalone)
            .expect("inspect")
    };
    assert!(
        !inspect().checked_out_elsewhere,
        "the dispatch's own worktree is not elsewhere"
    );
    let second = root.join("repo-t1-again");
    git(
        &project,
        &[
            "worktree",
            "add",
            "-q",
            "--force",
            second.to_str().unwrap(),
            "tsk/t1-x",
        ],
    );
    let inspection = inspect();
    assert!(inspection.worktree_exists);
    assert!(
        inspection.checked_out_elsewhere,
        "a second checkout keeps the branch, so the card must say so"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn system_inspection_converges_a_pruned_missing_worktree_before_the_registration_gate() {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let root = std::env::temp_dir().join(format!(
        "tsk-dispatch-prune-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let project = root.join("repo");
    std::fs::create_dir_all(&project).expect("mkdir");
    let git = |dir: &Path, args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("run git");
        assert!(output.status.success(), "{args:?}: {output:?}");
    };
    git(&project, &["init", "-q"]);
    git(
        &project,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    );
    let worktree = root.join("repo-t1");
    git(
        &project,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "tsk/t1-x",
            worktree.to_str().unwrap(),
        ],
    );
    // Deleted by hand and pruned: git no longer lists it.
    std::fs::remove_dir_all(&worktree).expect("remove worktree");
    git(&project, &["worktree", "prune"]);

    let record = Dispatch {
        argv: vec!["agent".into()],
        worktree: worktree.to_string_lossy().into_owned(),
        branch: "tsk/t1-x".into(),
        base: None,
        base_ref: None,
        base_commit: None,
        base_remote: None,
        host: crate::domain::AgentHost::Herdr,
        session: "w9".into(),
        at: SystemTime::now(),
        cleaned: false,
        env: None,
        operation_id: None,
    };
    let inspection = SystemDispatchHost::in_state_dir(root.join("state"))
        .inspect_cleanup(&project, &record, HostKind::Standalone)
        .expect("inspect");
    assert!(!inspection.worktree_exists);
    assert!(
        inspection.target_matches,
        "a missing worktree converges, it is not a mismatch"
    );

    // The project root is never a removal target, whatever git lists: a dispatch there worked in
    // the folder, and cleanup leaves it.
    let root_record = Dispatch {
        worktree: project.to_string_lossy().into_owned(),
        ..record
    };
    let inspection = SystemDispatchHost::in_state_dir(root.join("state"))
        .inspect_cleanup(&project, &root_record, HostKind::Standalone)
        .expect("inspect root");
    assert!(inspection.target_matches && inspection.worktree_exists);
    // Also when the project was moved to another folder of the repository since.
    let below = project.join("api");
    fs::create_dir_all(&below).expect("api");
    let inspection = SystemDispatchHost::in_state_dir(root.join("state"))
        .inspect_cleanup(&below, &root_record, HostKind::Standalone)
        .expect("inspect the repository's own checkout");
    assert!(!inspection.target_matches);

    // Inside Herdr this early answer never asked about the workspace, so it must
    // not read as an already closed one.
    let unresolvable = Dispatch {
        worktree: root
            .join("gone")
            .join("repo-t1")
            .to_string_lossy()
            .into_owned(),
        ..root_record
    };
    let inspection = SystemDispatchHost::in_state_dir(root.join("state"))
        .inspect_cleanup(&project, &unresolvable, HostKind::Herdr)
        .expect("inspect early answer");
    assert!(!inspection.target_matches, "{}", unresolvable.worktree);
    assert_eq!(
        untouched_workspace(HostKind::Herdr, &inspection),
        WorkspaceCleanup::Kept,
        "{}",
        unresolvable.worktree
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// A process that ended but was never collected still answers signals. Cleanup would wait for
/// it, and hold back how to finish the removal, until the mark's deadline.
#[cfg(unix)]
#[test]
fn a_git_that_ended_uncollected_no_longer_runs() {
    use super::super::system::platform::{ended_uncollected, process_running};
    let proc = std::env::temp_dir().join(format!(
        "tsk-proc-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(proc.join("7")).expect("proc");
    for (stat, ended) in [
        ("7 (git) Z 1 7 7", true),
        ("7 (git) X 1 7 7", true),
        ("7 (git) S 1 7 7", false),
        ("7 (git) R 1 7 7", false),
        ("7 (a) Z (b) S 1 7 7", false),
        ("7 (a) S (b) Z 1 7 7", true),
        ("", false),
    ] {
        fs::write(proc.join("7/stat"), stat).expect("stat");
        assert_eq!(ended_uncollected(&proc, 7), ended, "{stat:?}");
    }
    assert!(!ended_uncollected(&proc, 8), "no such process");
    fs::remove_dir_all(proc).expect("cleanup");

    assert!(process_running(std::process::id()));
    assert!(!process_running(0));
    assert!(!process_running(u32::MAX), "never a process group");
    // A real one, where the system says so: a child this test has not waited for.
    let mut child = std::process::Command::new("true").spawn().expect("true");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while Path::new("/proc/self/stat").exists() && process_running(child.id()) {
        assert!(std::time::Instant::now() < deadline, "still running");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    child.wait().expect("collected");
    assert!(!process_running(child.id()));
}
