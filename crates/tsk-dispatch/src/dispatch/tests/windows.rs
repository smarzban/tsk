//! Windows cleanup, removal marks, long-path checks, and path normalization tests.

use std::fs;
#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
#[cfg(windows)]
use std::time::Duration;

use serde_json::Value;

use super::super::cleanup::removal_failure;
use super::super::system::git::normalize_windows_path;
use super::super::system::herdr::{created_worktree_from_value, without_trailing_separator};
use super::super::system::platform::{checked_aside, restore_checked_aside};
#[cfg(windows)]
use super::super::system::platform::{has_long_path, worktree_in_use, MAX_PATH};
use super::super::*;
use super::kit::*;

#[test]
fn windows_cleanup_closes_the_workspace_and_keeps_everything_while_files_stay_in_use() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    run_with_host(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Herdr,
        &mut windows_host(),
    )
    .expect("dispatch");
    let before = state.clone();

    let mut host = FakeHost {
        cleanup: Some(clean_inspection()),
        blockers: vec![
            Some(RemovalBlock::FilesInUse),
            Some(RemovalBlock::FilesInUse),
        ],
        ..windows_host()
    };
    let error = clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect_err("kept");
    assert_eq!(error, CleanupError::FilesInUse);
    assert_eq!(error.code(), "files-in-use");
    assert_eq!(
        error.to_string(),
        "kept: files in use (close what is running in the worktree and retry)"
    );
    assert_eq!(host.closed, 1, "closing the workspace ends its agent first");
    assert_eq!(
        (host.blocker_checks, host.retry_waits),
        (2, 1),
        "one brief retry"
    );
    assert_eq!(
        (host.removed_herdr, host.removed_git, host.deleted_branches),
        (0, 0, 0),
        "nothing is deleted while files are in use"
    );
    assert!(host.removed_launchers.is_empty());
    assert_eq!(
        serde_json::to_value(&state).expect("state"),
        serde_json::to_value(&before).expect("before"),
        "the record stays live, never marked cleaned"
    );

    // Once whatever held the files exits, the same cleanup completes; the workspace is
    // already closed.
    let mut host = FakeHost {
        cleanup: Some(CleanupInspection {
            workspace_exists: false,
            ..clean_inspection()
        }),
        ..windows_host()
    };
    let result = clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect("cleaned");
    assert_eq!(result.worktree, WorktreeCleanup::Removed);
    assert_eq!(
        result.workspace,
        WorkspaceCleanup::Missing,
        "the refused attempt closed it; the retry must not report it kept"
    );
    assert_eq!(
        (host.closed, host.removed_git, host.removed_herdr),
        (0, 1, 0)
    );
    assert_eq!(host.removed_launchers, vec!["w9".to_string()]);
    assert!(state
        .get(id)
        .and_then(|task| task.dispatch.as_ref())
        .is_some_and(|dispatch| dispatch.cleaned));
    fs::remove_dir_all(path).expect("cleanup");
}

/// A worktree that is already gone (deleted by hand, or after a refused cleanup) still
/// closes the workspace it ran in when that is open, and only that one, by its recorded
/// id: closed earlier reads as missing, and outside Herdr nothing is touched.
#[test]
fn a_missing_worktree_closes_its_workspace_when_still_open() {
    let (path, profiles) = profiles();
    for windows in [true, false] {
        for (host_kind, open, expected, closed) in [
            (HostKind::Herdr, false, WorkspaceCleanup::Missing, 0),
            (HostKind::Herdr, true, WorkspaceCleanup::Removed, 1),
            (HostKind::Standalone, false, WorkspaceCleanup::Kept, 0),
            (HostKind::Standalone, true, WorkspaceCleanup::Kept, 0),
        ] {
            let (mut state, id) = task();
            run_with_host(
                &mut state,
                id,
                &profiles,
                false,
                HostKind::Herdr,
                &mut windows_host(),
            )
            .expect("dispatch");
            let mut host = FakeHost {
                cleanup: Some(CleanupInspection {
                    worktree_exists: false,
                    workspace_exists: open,
                    ..clean_inspection()
                }),
                windows,
                ..windows_host()
            };
            let result = clean_with_host(&mut state, id, host_kind, &mut host).expect("converged");
            let case = format!("windows {windows}, host_kind {host_kind:?}, open {open}");
            assert_eq!(result.worktree, WorktreeCleanup::Missing, "{case}");
            assert_eq!(result.workspace, expected, "{case}");
            assert_eq!(result.branch, BranchCleanup::Kept, "{case}");
            assert_eq!(
                result.branch_reason,
                Some(BranchRetentionReason::MissingWorktree),
                "{case}"
            );
            assert_eq!(host.closed_ids, vec!["w9".to_string(); closed], "{case}");
            assert_eq!(
                (host.removed_herdr, host.removed_git, host.deleted_branches),
                (0, 0, 0),
                "{case}: nothing but the workspace is touched"
            );
            assert_eq!(result.outcome(), crate::domain::CleanupOutcome::Missing);
        }
    }
    fs::remove_dir_all(path).expect("cleanup");
}

/// A workspace Herdr refuses to close stays open and the cleanup says why, but still
/// converges: the worktree is gone either way.
#[test]
fn a_missing_worktree_whose_workspace_will_not_close_still_converges() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    run_with_host(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Herdr,
        &mut windows_host(),
    )
    .expect("dispatch");
    let mut host = FakeHost {
        cleanup: Some(CleanupInspection {
            worktree_exists: false,
            warning: Some("could not fetch origin".into()),
            ..clean_inspection()
        }),
        close_error: Some("herdr is not running".into()),
        ..windows_host()
    };
    let result = clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect("converged");
    assert_eq!(result.worktree, WorktreeCleanup::Missing);
    assert_eq!(result.workspace, WorkspaceCleanup::Kept);
    assert_eq!(result.warning.as_deref(), Some("could not fetch origin"));
    assert_eq!(
        result.workspace_warning.as_deref(),
        Some("could not close workspace w9: herdr is not running")
    );
    assert!(state
        .get(id)
        .and_then(|task| task.dispatch.as_ref())
        .is_some_and(|dispatch| dispatch.cleaned));
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn windows_cleanup_removes_once_the_closed_agent_has_exited() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    run_with_host(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Herdr,
        &mut windows_host(),
    )
    .expect("dispatch");
    let mut host = FakeHost {
        cleanup: Some(clean_inspection()),
        blockers: vec![Some(RemovalBlock::FilesInUse), None],
        ..windows_host()
    };
    let result = clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect("cleaned");
    assert_eq!(result.worktree, WorktreeCleanup::Removed);
    assert_eq!(result.branch, BranchCleanup::Removed);
    assert_eq!(result.workspace, WorkspaceCleanup::Removed);
    assert_eq!(
        (
            host.closed,
            host.retry_waits,
            host.removed_git,
            host.removed_herdr
        ),
        (1, 1, 1, 0)
    );
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn windows_cleanup_names_long_paths_and_a_removal_that_lost_a_race() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    run_with_host(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Herdr,
        &mut windows_host(),
    )
    .expect("dispatch");
    let before = serde_json::to_value(&state).expect("before");

    let mut host = FakeHost {
        cleanup: Some(clean_inspection()),
        blockers: vec![Some(RemovalBlock::PathTooLong)],
        ..windows_host()
    };
    let error = clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect_err("kept");
    assert_eq!(error, CleanupError::PathTooLong);
    assert_eq!(error.code(), "path-too-long");
    assert_eq!(
        error.to_string(),
        "kept: path too long (run git config --global core.longpaths true and retry)"
    );
    assert_eq!(
        host.retry_waits, 0,
        "a long path does not go away by waiting"
    );
    assert_eq!(host.removed_git, 0);

    // A file opened between the check and git's removal still reads as files in use.
    let mut host = FakeHost {
        cleanup: Some(clean_inspection()),
        git_remove_errors: vec![IN_USE.into()],
        ..windows_host()
    };
    let error = clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect_err("kept");
    assert_eq!(error, CleanupError::FilesInUse);
    assert_eq!(serde_json::to_value(&state).expect("state"), before);

    // Elsewhere Herdr removes the checkout itself and its failures pass through verbatim.
    let mut host = FakeHost {
        git: true,
        cleanup: Some(clean_inspection()),
        herdr_remove_errors: vec![IN_USE.into()],
        ..FakeHost::default()
    };
    let error = clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect_err("failed");
    assert_eq!(error, CleanupError::Host(IN_USE.into()));
    assert_eq!((host.closed, host.blocker_checks), (0, 0));
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn an_interrupted_removal_check_is_moved_back_before_cleanup_reads_the_worktree() {
    let root = std::env::temp_dir().join(format!(
        "tsk-removal-aside-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let worktree = root.join("tsk-t1-x");
    fs::create_dir_all(checked_aside(&worktree)).expect("aside");
    fs::write(checked_aside(&worktree).join("work.txt"), "x").expect("work");
    restore_checked_aside(&worktree).expect("restored");
    assert!(
        worktree.join("work.txt").exists(),
        "the agent's work is back in place"
    );
    assert!(!checked_aside(&worktree).exists());
    // With the worktree in place, a leftover aside directory is never moved over it.
    fs::create_dir_all(checked_aside(&worktree)).expect("aside again");
    restore_checked_aside(&worktree).expect("nothing to do");
    assert!(worktree.join("work.txt").exists() && checked_aside(&worktree).exists());
    fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn a_failed_windows_removal_reports_what_git_left_behind() {
    let (path, profiles) = profiles();
    let partly = |registered| {
        let (mut state, id) = task();
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut windows_host(),
        )
        .expect("dispatch");
        let before = serde_json::to_value(&state).expect("before");
        let mut host = FakeHost {
            cleanup: Some(clean_inspection()),
            git_remove_errors: vec![IN_USE.into()],
            left_behind: Some(RemovalState::Partial { registered }),
            ..windows_host()
        };
        let error =
            clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect_err("partly");
        assert_eq!(error.code(), "partly-removed");
        assert_eq!(
            serde_json::to_value(&state).expect("after"),
            before,
            "record live"
        );
        assert_eq!(host.deleted_branches, 0, "the branch keeps every commit");
        error.to_string()
    };
    // Git unregisters before it fails: never "kept … retry", which would now be refused
    // as a mismatch forever. The advice deletes nothing the user has not looked at.
    let unregistered = partly(false);
    assert!(
        unregistered.starts_with("partly removed: git unregistered the worktree")
            && unregistered.contains("every commit is on tsk/t")
            && unregistered.contains("Check what is left; once nothing in it is needed")
            && unregistered.ends_with("delete the folder and clean again"),
        "{unregistered}"
    );
    assert!(!unregistered.contains("kept") && !unregistered.contains("--force"));
    // Force is offered only beside a restore, with what it also deletes.
    let registered = partly(true);
    assert!(
        registered.contains("git -C \"/tmp/worktree\" restore . and clean again")
            && registered.contains(
                "git worktree remove --force \"/tmp/worktree\", which also deletes any \
                 uncommitted changes"
            ),
        "{registered}"
    );

    // A timeout that deleted nothing tracked is its own honest outcome.
    let (mut state, id) = task();
    run_with_host(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Herdr,
        &mut windows_host(),
    )
    .expect("dispatch");
    let mut host = FakeHost {
        cleanup: Some(clean_inspection()),
        git_remove_errors: vec!["git timed out".into()],
        ..windows_host()
    };
    let error = clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect_err("timed out");
    assert_eq!(error, CleanupError::RemovalTimedOut);
    assert_eq!(error.code(), "removal-timed-out");
    assert_eq!(
        error.to_string(),
        format!(
            "kept: removal timed out after {} minutes (retry when the disk is less busy)",
            if cfg!(windows) { 15 } else { 10 }
        )
    );

    // The removal finished after all: the cleanup succeeds.
    let mut host = FakeHost {
        cleanup: Some(clean_inspection()),
        git_remove_errors: vec![IN_USE.into()],
        left_behind: Some(RemovalState::Gone),
        ..windows_host()
    };
    let result = clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect("cleaned");
    assert_eq!(result.worktree, WorktreeCleanup::Removed);
    fs::remove_dir_all(path).expect("cleanup");
}

/// Every failure that deleted nothing clears the removal mark, so a later deletion is
/// never read as the removal's own.
#[test]
fn every_windows_removal_failure_that_deleted_nothing_clears_its_mark() {
    let (path, profiles) = profiles();
    for (error, left_behind, code) in [
        (IN_USE, RemovalState::Intact, "files-in-use"),
        (
            "fatal: cannot remove: Filename too long",
            RemovalState::Intact,
            "path-too-long",
        ),
        ("git timed out", RemovalState::Intact, "removal-timed-out"),
        ("fatal: something else", RemovalState::Intact, "host-failed"),
        (
            "fatal: contains modified or untracked files, use --force to delete it",
            RemovalState::Dirty,
            "dirty-worktree",
        ),
    ] {
        let (mut state, id) = task();
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut windows_host(),
        )
        .expect("dispatch");
        let mut host = FakeHost {
            cleanup: Some(clean_inspection()),
            git_remove_errors: vec![error.into()],
            left_behind: Some(left_behind),
            ..windows_host()
        };
        let refused = clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect_err(error);
        assert_eq!(refused.code(), code, "{error}");
        assert_eq!(
            host.marks,
            vec![("w9".to_string(), true), ("w9".to_string(), false)],
            "{error}"
        );
    }
    fs::remove_dir_all(path).expect("cleanup");
}

/// A tracked file deleted after the recheck makes git refuse without deleting anything;
/// the leftovers then look like git's own deletions, but the refusal says otherwise.
#[test]
fn gits_own_dirty_refusal_is_uncommitted_work_even_when_only_deletions_show() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    run_with_host(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Herdr,
        &mut windows_host(),
    )
    .expect("dispatch");
    let mut host = FakeHost {
        cleanup: Some(clean_inspection()),
        git_remove_errors: vec![
            "fatal: 'C:/w' contains modified or untracked files, use --force to delete it".into(),
        ],
        // What a ` D tracked.txt` status reads as.
        left_behind: Some(RemovalState::Partial { registered: true }),
        ..windows_host()
    };
    assert_eq!(
        clean_with_host(&mut state, id, HostKind::Herdr, &mut host),
        Err(CleanupError::DirtyWorktree)
    );
    assert_eq!(
        host.marks,
        vec![("w9".to_string(), true), ("w9".to_string(), false)]
    );
    fs::remove_dir_all(path).expect("cleanup");
}

/// A git that never started deleted nothing: a file the agent deleted meanwhile is not blamed
/// on it, with advice that would bring the file back.
#[test]
fn a_git_that_never_ran_is_not_blamed_for_a_deletion() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    run_with_host(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Herdr,
        &mut windows_host(),
    )
    .expect("dispatch");
    let error = "could not run git: Resource temporarily unavailable";
    let mut host = FakeHost {
        cleanup: Some(clean_inspection()),
        git_remove_errors: vec![error.into()],
        left_behind: Some(RemovalState::Partial { registered: true }),
        ..windows_host()
    };
    assert_eq!(
        clean_with_host(&mut state, id, HostKind::Herdr, &mut host),
        Err(CleanupError::Host(error.into()))
    );
    fs::remove_dir_all(path).expect("cleanup");
}

/// The agent writes until its workspace closes, after the inspection: the worktree is
/// checked again once it has, and refused before anything is marked or deleted.
#[test]
fn work_written_while_the_workspace_closes_refuses_before_any_removal() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    run_with_host(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Herdr,
        &mut windows_host(),
    )
    .expect("dispatch");
    let before = serde_json::to_value(&state).expect("before");
    let mut host = FakeHost {
        cleanup: Some(clean_inspection()),
        dirty_after_close: true,
        ..windows_host()
    };
    assert_eq!(
        clean_with_host(&mut state, id, HostKind::Herdr, &mut host),
        Err(CleanupError::DirtyWorktree)
    );
    assert_eq!(host.closed, 1);
    assert_eq!((host.removed_git, host.deleted_branches), (0, 0));
    assert!(host.marks.is_empty(), "nothing marked");
    assert_eq!(serde_json::to_value(&state).expect("after"), before);
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn a_windows_removal_is_marked_until_it_settles_and_an_unsettled_one_reads_as_partial() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    run_with_host(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Herdr,
        &mut windows_host(),
    )
    .expect("dispatch");
    let dispatched = state.clone();

    // A removal git stopped partway stays marked for the next run.
    let mut host = FakeHost {
        cleanup: Some(clean_inspection()),
        git_remove_errors: vec![IN_USE.into()],
        left_behind: Some(RemovalState::Partial { registered: true }),
        ..windows_host()
    };
    clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect_err("partly");
    assert_eq!(host.marks, vec![("w9".to_string(), true)]);

    // The next run (the card's preview and the cleanup) sees its deletions as a partial
    // removal, not as uncommitted changes.
    let dirty = CleanupInspection {
        dirty: true,
        dirty_files: Vec::new(),
        checked_out_elsewhere: false,
        ..clean_inspection()
    };
    let mut host = FakeHost {
        cleanup: Some(dirty.clone()),
        interrupted: Some(RemovalState::Partial { registered: true }),
        ..windows_host()
    };
    let preview = inspect_cleanup_cached_with_host(&state, id, HostKind::Herdr, &mut host)
        .expect_err("preview");
    assert_eq!(preview.code(), "partly-removed");
    let error = clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect_err("partly");
    assert_eq!(error.code(), "partly-removed");
    assert_eq!(
        (host.closed, host.removed_git),
        (0, 0),
        "nothing more is touched"
    );
    // Without an unsettled removal the same changes are uncommitted work.
    let mut host = FakeHost {
        cleanup: Some(dirty),
        ..windows_host()
    };
    assert_eq!(
        clean_with_host(&mut state, id, HostKind::Herdr, &mut host),
        Err(CleanupError::DirtyWorktree)
    );

    // A removal that finishes is marked, then settled.
    let mut state = dispatched;
    let mut host = FakeHost {
        cleanup: Some(clean_inspection()),
        ..windows_host()
    };
    clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect("cleaned");
    assert_eq!(
        host.marks,
        vec![("w9".to_string(), true), ("w9".to_string(), false)]
    );
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn git_removal_failures_name_their_windows_cause() {
    for (text, expected) in [
        (IN_USE, Some(RemovalBlock::FilesInUse)),
        (
            "error: failed to delete 'C:/w': Permission denied",
            Some(RemovalBlock::FilesInUse),
        ),
        (
            "The process cannot access the file because it is being used by another \
             process. (os error 32)",
            Some(RemovalBlock::FilesInUse),
        ),
        (
            "fatal: cannot remove: Filename too long",
            Some(RemovalBlock::PathTooLong),
        ),
        ("fatal: 'C:/w' is not a working tree", None),
    ] {
        assert_eq!(removal_failure(text), expected, "{text}");
    }
}

/// The child half of [`a_board_quit_never_stops_a_windows_removal_partway`]: a tsk
/// process that removes a worktree through the production host and is killed meanwhile.
#[cfg(windows)]
#[test]
#[ignore = "helper process, run by its parent test"]
fn removal_git_helper() {
    let (Some(project), Some(worktree), Some(started)) = (
        std::env::var_os("TSK_REMOVAL_PROJECT"),
        std::env::var_os("TSK_REMOVAL_WORKTREE"),
        std::env::var_os("TSK_REMOVAL_STARTED"),
    ) else {
        return;
    };
    fs::write(&started, "").expect("started");
    let state = Path::new(&started).with_extension("state");
    let _ = SystemDispatchHost::in_state_dir(state)
        .remove_git_worktree(Path::new(&project), Path::new(&worktree));
}

/// Quitting the board ends tsk after its bound while a large removal runs. The removal's
/// git, started through the production host, must finish instead of dying with tsk.
#[cfg(windows)]
#[test]
fn a_board_quit_never_stops_a_windows_removal_partway() {
    let git = |cwd: &Path, args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .output()
            .expect("git");
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let root = std::env::temp_dir().join(format!(
        "tsk-removal-outlives-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let (project, worktree) = (root.join("repo"), root.join("wt"));
    fs::create_dir_all(&project).expect("repo");
    git(&project, &["init", "-q", "-b", "main"]);
    fs::write(project.join(".gitignore"), "target/\n").expect("ignore");
    git(&project, &["add", ".gitignore"]);
    git(
        &project,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-qm",
            "init",
        ],
    );
    git(
        &project,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt",
            worktree.to_str().expect("utf-8"),
        ],
    );
    const DIRS: usize = 80;
    const FILES_PER_DIR: usize = 100;
    let target = worktree.join("target");
    // Ignored build output, enough that deleting it outlives killing the helper.
    for directory in 0..DIRS {
        let directory = target.join(format!("d{directory}"));
        fs::create_dir_all(&directory).expect("build dir");
        for file in 0..FILES_PER_DIR {
            fs::write(directory.join(format!("f{file}.o")), "x").expect("build file");
        }
    }
    let started = root.join("started");
    let mut helper = std::process::Command::new(std::env::current_exe().expect("exe"))
        .args([
            "--exact",
            "dispatch::tests::windows::removal_git_helper",
            "--ignored",
            "--test-threads=1",
        ])
        .env("TSK_REMOVAL_PROJECT", &project)
        .env("TSK_REMOVAL_WORKTREE", &worktree)
        .env("TSK_REMOVAL_STARTED", &started)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("helper");
    let begun = std::time::Instant::now();
    while !started.exists() {
        assert!(
            begun.elapsed() < Duration::from_secs(60),
            "helper never started"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // Kill the helper as soon as git removes at least one subdirectory under target,
    // proving removal is already in flight without waiting on a fixed sleep.
    let begun = std::time::Instant::now();
    let removal_started = loop {
        if !worktree.exists() {
            break false;
        }
        let remaining = fs::read_dir(&target)
            .map(|entries| entries.count())
            .unwrap_or(0);
        if remaining < DIRS {
            break true;
        }
        if begun.elapsed() >= Duration::from_secs(10) {
            break false;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        worktree.exists(),
        "the fixture deleted too fast to test anything"
    );
    assert!(removal_started, "git never started removing the fixture");
    // tsk exits mid-removal, as when a board quit outlives its bound.
    helper.kill().expect("kill");
    helper.wait().expect("reap");

    let begun = std::time::Instant::now();
    while worktree.exists() && begun.elapsed() < Duration::from_secs(180) {
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(!worktree.exists(), "git stopped partway when tsk exited");
    assert!(!git(&project, &["worktree", "list"]).contains("[wt]"));
    fs::remove_dir_all(root).expect("cleanup");
}

/// The real checks against a real directory: free, then held open by this process.
#[cfg(windows)]
#[test]
fn a_held_file_blocks_the_windows_removal_check_and_a_free_tree_passes() {
    let root = std::env::temp_dir().join(format!(
        "tsk-removal-check-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let worktree = root.join("tsk-t1-x");
    fs::create_dir_all(worktree.join("deep")).expect("mkdir");
    fs::write(worktree.join("deep").join("file.txt"), "x").expect("file");
    assert_eq!(worktree_in_use(&worktree), Ok(false));
    assert!(
        worktree.join("deep").join("file.txt").exists(),
        "moved back"
    );
    // Read sharing only, as a running program or a writer holds its files; Rust's default
    // shares delete too, which Windows lets a rename through.
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .share_mode(1) // FILE_SHARE_READ
            .open(worktree.join("deep").join("file.txt"))
            .expect("hold")
    };
    assert_eq!(worktree_in_use(&worktree), Ok(true));
    drop(held);
    assert_eq!(worktree_in_use(&worktree), Ok(false));

    // A check interrupted between its two renames is undone before the next one.
    fs::rename(&worktree, checked_aside(&worktree)).expect("left aside");
    assert_eq!(worktree_in_use(&worktree), Ok(false));
    assert!(worktree.join("deep").join("file.txt").exists());
    assert!(!checked_aside(&worktree).exists());

    assert_eq!(has_long_path(&worktree), Ok(false));
    let mut deep = worktree.clone();
    while deep.to_string_lossy().encode_utf16().count() < MAX_PATH {
        deep.push("a-directory-name-of-some-length");
    }
    fs::create_dir_all(&deep).expect("long path");
    assert_eq!(has_long_path(&worktree), Ok(true));
    fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn windows_paths_match_across_herdr_git_and_canonical_spellings() {
    let canonical = normalize_windows_path(r"\\?\C:\Users\Some One\.herdr\worktrees\app\tsk-t1-x");
    for spelling in [
        r"C:\Users\Some One\.herdr\worktrees\app\tsk-t1-x\",
        "C:/Users/Some One/.herdr/worktrees/app/tsk-t1-x",
        r"c:\users\some one\.HERDR\worktrees\APP\tsk-t1-x",
    ] {
        assert_eq!(normalize_windows_path(spelling), canonical, "{spelling}");
    }
    assert_ne!(
        normalize_windows_path(r"C:\Users\Some One\.herdr\worktrees\app\tsk-t1-y"),
        canonical
    );
    assert_eq!(
        normalize_windows_path(r"\\?\UNC\server\share\repo"),
        normalize_windows_path(r"\\server\share\repo\")
    );
    assert_eq!(
        normalize_windows_path(r"C:\"),
        normalize_windows_path("c:/")
    );
    assert_eq!(normalize_windows_path(r"C:\"), r"c:\");
}

#[test]
fn herdr_checkout_paths_lose_a_trailing_separator() {
    assert_eq!(
        without_trailing_separator(r"C:\Users\Some One\.herdr\worktrees\app\tsk-t1-x\"),
        r"C:\Users\Some One\.herdr\worktrees\app\tsk-t1-x"
    );
    assert_eq!(
        without_trailing_separator("/tmp/worktree/"),
        "/tmp/worktree"
    );
    assert_eq!(without_trailing_separator("/tmp/worktree"), "/tmp/worktree");
    assert_eq!(without_trailing_separator(r"C:\"), r"C:\");
    assert_eq!(without_trailing_separator("/"), "/");
}

#[test]
fn herdr_windows_worktree_json_records_the_path_without_its_trailing_separator() {
    let value: Value = serde_json::from_str(
        r#"{"result":{"worktree":{"path":"C:\\Users\\Some One\\.herdr\\worktrees\\app\\tsk-t1-x\\","branch":"tsk/t1-x"},"workspace":{"workspace_id":"w5"},"root_pane":{"pane_id":"w5:p1"}}}"#,
    )
    .expect("json");
    let created = created_worktree_from_value(value).expect("created");
    assert_eq!(
        created.path,
        PathBuf::from(r"C:\Users\Some One\.herdr\worktrees\app\tsk-t1-x")
    );
    assert_eq!(
        (
            created.branch.as_str(),
            created.workspace_id.as_str(),
            created.root_pane_id.as_str()
        ),
        ("tsk/t1-x", "w5", "w5:p1")
    );
}

#[test]
fn windows_rex_cleanup_calls_close_task_workspace_with_task_number() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    let number = state.get(id).and_then(|task| task.number).expect("number");
    let mut dispatch_host = FakeHost {
        command_session: Some(Ok(("session:s1".into(), "session:s1/block:b1".into()))),
        ..windows_host()
    };
    run_with_host(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Rex,
        &mut dispatch_host,
    )
    .expect("windows rex dispatch");

    let mut clean_host = FakeHost {
        command_session: Some(Ok(("session:s1".into(), "session:s1/block:b1".into()))),
        cleanup: Some(clean_inspection()),
        ..windows_host()
    };
    let result =
        clean_with_host(&mut state, id, HostKind::Rex, &mut clean_host).expect("windows rex clean");
    assert_eq!(result.workspace, WorkspaceCleanup::Removed);
    assert_eq!(result.worktree, WorktreeCleanup::Removed);
    assert_eq!(
        clean_host.closed_task_ids,
        vec![("session:s1".to_string(), number)]
    );
    assert_eq!(clean_host.events, vec!["close", "git-remove"]);
    assert_eq!((clean_host.removed_git, clean_host.removed_herdr), (1, 0));
    fs::remove_dir_all(path).expect("cleanup");
}
