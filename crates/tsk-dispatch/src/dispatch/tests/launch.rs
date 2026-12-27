//! Dispatch preconditions, launch execution, rollback, naming window, and batching tests.

use std::fs;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::atomic::Ordering;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

use uuid::Uuid;

use crate::domain::{
    DomainState, HumanStatus, ProvenanceOrigin, TaskEventKind, TaskScope, UndoEntry,
};

#[cfg(unix)]
use super::super::batch::{per_repository, BATCH_WORKERS};
use super::super::naming::{rename_when_detected, Rename};
use super::super::system::{AGENT_DETECTION_POLL, AGENT_DETECTION_TIMEOUT};
use super::super::*;
use super::kit::*;
use super::record::elsewhere;

#[test]
fn every_precondition_refuses_before_host_launch_and_without_mutation() {
    let (path, profiles) = profiles();
    let (base, id) = task();
    let cases = [
        ("no-assignee", DispatchError::NoAssignee),
        ("not-herdr", DispatchError::NoHost),
        ("desk", DispatchError::NeedsGitProject),
        ("not-git", DispatchError::NeedsGitProject),
        ("done", DispatchError::DoneTask),
        ("archived", DispatchError::ArchivedTask),
        ("archived-project", DispatchError::ArchivedTask),
        ("soft-deleted", DispatchError::SoftDeletedTask),
        (
            "unknown-profile",
            DispatchError::UnknownAgent("missing".into()),
        ),
    ];
    for (name, expected) in cases {
        let mut state = base.clone();
        let mut host = FakeHost {
            git: name != "not-git",
            ..FakeHost::default()
        };
        let host_kind = if name == "not-herdr" {
            HostKind::Standalone
        } else {
            HostKind::Herdr
        };
        match name {
            "no-assignee" => {
                state.assign(id, None).expect("unassign");
            }
            "desk" => {
                state
                    .edit_with_assignee_and_base(
                        id,
                        "Ship Dispatch!!!",
                        Some("notes".into()),
                        TaskScope::Global,
                        None,
                        Some("implementer".into()),
                        None,
                    )
                    .expect("move to desk");
            }
            "done" => state.set_status(id, HumanStatus::Done).expect("done"),
            "archived" => {
                state.archive_task(id).expect("archive");
            }
            "archived-project" => {
                state
                    .archive_project("/repos/app")
                    .expect("archive project");
            }
            "soft-deleted" => {
                state.soft_delete(id).expect("delete");
            }
            "unknown-profile" => {
                state
                    .assign(id, Some("missing".into()))
                    .expect("assign missing");
            }
            _ => {}
        }
        let before = state.clone();
        assert_eq!(
            run_with_host(&mut state, id, &profiles, false, host_kind, &mut host),
            Err(expected),
            "{name}"
        );
        assert_eq!(
            serde_json::to_value(&state).expect("state json"),
            serde_json::to_value(&before).expect("before json"),
            "{name} must not mutate"
        );
        assert_eq!(host.creates, 0, "{name} must not create");
        assert!(host.runs.is_empty(), "{name} must not launch");
    }
    fs::remove_dir_all(path).expect("cleanup");
}

/// A stale copy: another writer completed T2 after this one was read. What completing T1
/// released is decided on the merged state under the save's lock, so T3 still starts.
#[test]
fn save_releasing_decides_against_the_merged_state() {
    let (dir, _) = profiles();
    let store = crate::store::TaskStore::new(&dir);
    let mut local = DomainState::new();
    let ids: Vec<Uuid> = ["first", "second", "third"]
        .iter()
        .map(|title| {
            local
                .create(
                    title,
                    None,
                    TaskScope::Global,
                    ProvenanceOrigin::Manual,
                    None,
                )
                .expect("create")
        })
        .collect();
    store.reload_merge_save(&mut local).expect("save");
    let number = |state: &DomainState, id: Uuid| state.get(id).and_then(|task| task.number);
    let prerequisites = [ids[0], ids[1]].map(|id| number(&local, id).expect("number"));
    local.set_after(ids[2], &prerequisites).expect("after");
    store.reload_merge_save(&mut local).expect("save");
    local.set_status(ids[2], HumanStatus::Ready).expect("ready");
    store.reload_merge_save(&mut local).expect("save");
    let mut other = store.load().expect("load");
    other
        .set_status(ids[1], HumanStatus::Done)
        .expect("done elsewhere");
    store.reload_merge_save(&mut other).expect("save elsewhere");

    local.set_status(ids[0], HumanStatus::Done).expect("done");
    let released = save_releasing_with_host(
        &store,
        &mut local,
        "owner",
        HostKind::Standalone,
        None,
        &mut FakeHost::default(),
    )
    .expect("save");
    assert_eq!(
        released,
        vec![Released {
            number: number(&local, ids[2]).expect("number"),
            after: prerequisites[0],
            start: ReleasedStart::Started,
        }]
    );
    let disk = store.load().expect("load");
    assert_eq!(disk.get(ids[2]).expect("task").status, HumanStatus::Started);
    let _ = fs::remove_dir_all(dir);
}

/// A restore lands while the agent a board done released launches. The record save after it
/// cannot write over the restored store: the launch is reported unrecorded with the next
/// step, and the caller's copy reloads, so its next save lands.
#[test]
fn a_restore_while_a_released_agent_launches_keeps_the_restored_store() {
    let (dir, _) = profiles();
    let store = crate::store::TaskStore::new(&dir);
    let mut local = store.load().expect("the board's copy");
    let scope = TaskScope::Project {
        path: "/repos/app".into(),
    };
    let first = local
        .create("first", None, scope.clone(), ProvenanceOrigin::Manual, None)
        .expect("create");
    let second = local
        .create_assigned(
            "second",
            None,
            scope,
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("create");
    store.reload_merge_save(&mut local).expect("save");
    let first_number = local.get(first).and_then(|task| task.number).expect("T1");
    local.set_after(second, &[first_number]).expect("after");
    store.reload_merge_save(&mut local).expect("save");
    local.set_status(second, HumanStatus::Ready).expect("ready");
    store.reload_merge_save(&mut local).expect("save");
    let backup = fs::read(dir.join("tsk.json")).expect("backup");

    local.set_status(first, HumanStatus::Done).expect("done");
    let mut host = FakeHost {
        git: true,
        restore_on_run: Some((dir.clone(), backup)),
        ..FakeHost::default()
    };
    let released = save_releasing_with_host(
        &store,
        &mut local,
        "owner",
        HostKind::Herdr,
        None,
        &mut host,
    )
    .expect("the done saved before the restore");
    assert_eq!(host.runs.len(), 1, "the agent launched before the restore");
    let warnings = released_warnings(&released);
    assert_eq!(warnings.len(), 1, "{released:?}");
    assert!(
        warnings[0].ends_with(
            "the store was restored from a backup while this command ran; its changes are \
             not in the restored store; check or stop it before running again"
        ),
        "{warnings:?}"
    );
    let disk = store.load().expect("load");
    assert_eq!(disk.get(first).expect("T1").status, HumanStatus::Open);
    assert_eq!(disk.get(second).expect("T2").status, HumanStatus::Ready);
    assert!(disk.get(second).expect("T2").dispatch.is_none());

    assert_eq!(
        local.get(first).expect("T1").status,
        HumanStatus::Open,
        "reloaded"
    );
    local
        .edit(first, "first, edited", None, TaskScope::Global, None)
        .expect("edit");
    store
        .reload_merge_save(&mut local)
        .expect("the reloaded copy saves");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn platform_gate_passes_where_the_launch_can_run() {
    assert_eq!(ensure_platform_supported(), Ok(()));
    assert_eq!(
        DispatchError::UnsupportedPlatform(UNSUPPORTED_PLATFORM.into()).to_string(),
        "dispatch on Windows needs Windows PowerShell"
    );
}

#[test]
fn windows_dispatch_runs_a_state_dir_launcher_carrying_the_argv() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    let mut host = windows_host();
    let result = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
        .expect("dispatch");

    assert_eq!(host.launchers.len(), 1, "one launcher per launch");
    let (workspace, script) = &host.launchers[0];
    assert_eq!(workspace, "w9");
    assert!(
        script.is_ascii(),
        "task text is embedded encoded, never as PowerShell"
    );
    let mut expected = vec![
        crate::domain::AGENT_ENV.to_string(),
        result.assignee.clone(),
    ];
    expected.extend(result.record.argv.iter().cloned());
    assert_eq!(
        launcher_values(script),
        expected,
        "the launcher sets TSK_AGENT before it starts the argv"
    );
    assert_eq!(
        host.runs,
        vec![(
            "w9:p1".to_string(),
            "C:/Windows/System32/WindowsPowerShell/v1.0/powershell.exe -NoProfile \
             -ExecutionPolicy Bypass -File \"C:/Users/Some One/tsk/launchers/dispatch-w9.ps1\""
                .to_string()
        )]
    );
    assert_eq!(result.warning, None, "long paths on: nothing to say");
    assert!(host.removed_launchers.is_empty());
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn a_failed_windows_launch_deletes_its_launcher_and_records_nothing() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    let before = state.clone();
    let mut host = FakeHost {
        fail_run: Some("pane gone".into()),
        ..windows_host()
    };
    let error = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
        .expect_err("launch fails");
    assert_eq!(error, DispatchError::Host("pane gone".into()));
    assert_eq!(host.removed_launchers, vec!["w9".to_string()]);
    assert_eq!(
        serde_json::to_value(&state).expect("state"),
        serde_json::to_value(&before).expect("before")
    );
    fs::remove_dir_all(path).expect("cleanup");
}

/// Nothing records a launch that fails after the worktree exists, so no `tsk clean` could
/// ever remove it: the launch takes back what it created, and only that.
#[test]
fn a_failed_launch_takes_back_only_what_it_created() {
    let (path, profiles) = profiles();
    let failing = |host: FakeHost| FakeHost {
        fail_run: Some("pane gone".into()),
        base_commit: Some("c0ffee".into()),
        ..host
    };
    let unix = || FakeHost {
        git: true,
        ..FakeHost::default()
    };

    // A first dispatch: its worktree and workspace, and the branch it made at the base.
    let (mut state, id) = task();
    let before = state.clone();
    let mut host = failing(unix());
    let error = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
        .expect_err("launch fails");
    assert_eq!(error, DispatchError::Host("pane gone".into()));
    assert_eq!(host.removed_herdr, 1);
    assert_eq!(host.deleted_at_tip, vec!["c0ffee".to_string()]);
    assert_eq!(
        serde_json::to_value(&state).expect("state"),
        serde_json::to_value(&before).expect("before")
    );

    // Windows closes the workspace before git removes the checkout.
    let (mut state, id) = task();
    let mut host = failing(windows_host());
    let error = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
        .expect_err("launch fails");
    assert_eq!(error, DispatchError::Host("pane gone".into()));
    assert_eq!(host.closed_ids, vec!["w9".to_string()]);
    assert_eq!((host.removed_herdr, host.removed_git), (0, 1));
    assert_eq!(host.deleted_at_tip, vec!["c0ffee".to_string()]);
    assert_eq!(
        host.marks,
        vec![("w9".to_string(), true), ("w9".to_string(), false)]
    );

    // Relaunches keep everything their record names.
    let dispatched = || {
        let (mut state, id) = task();
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut unix(),
        )
        .expect("dispatch");
        (state, id)
    };
    // Into the recorded workspace's pane: nothing was created.
    let (mut state, id) = dispatched();
    let mut host = failing(unix());
    run_with_host(&mut state, id, &profiles, true, HostKind::Herdr, &mut host).expect_err("fails");
    assert_eq!((host.removed_herdr, host.closed), (0, 0));
    // A workspace reopened on the recorded worktree: only it closes.
    let (mut state, id) = dispatched();
    let mut host = FakeHost {
        workspace_gone: true,
        ..failing(unix())
    };
    run_with_host(&mut state, id, &profiles, true, HostKind::Herdr, &mut host).expect_err("fails");
    assert_eq!(host.closed_ids, vec!["w10".to_string()]);
    assert_eq!(host.removed_herdr, 0);
    // A cleaned dispatch's worktree recreated: it goes, the recorded branch stays.
    let (mut state, id) = dispatched();
    let mut clean = FakeHost {
        cleanup: Some(CleanupInspection {
            base_available: true,
            target_matches: true,
            ..CleanupInspection::default()
        }),
        ..FakeHost::default()
    };
    clean_with_host(&mut state, id, HostKind::Herdr, &mut clean).expect("clean");
    let mut host = failing(unix());
    run_with_host(&mut state, id, &profiles, true, HostKind::Herdr, &mut host).expect_err("fails");
    assert_eq!(host.removed_herdr, 1);
    assert!(host.deleted_at_tip.is_empty());
    fs::remove_dir_all(path).expect("cleanup");
}

/// A worktree the launch cannot remove stays with its work and its branch, but its workspace
/// still closes, which stops the agent; the error names what stayed after why it failed.
#[test]
fn a_failed_launch_keeps_a_worktree_it_cannot_remove_but_closes_its_workspace() {
    let (path, profiles) = profiles();
    let launch = |host: FakeHost| {
        let (mut state, id) = task();
        let mut host = FakeHost {
            fail_run: Some("pane gone".into()),
            base_commit: Some("c0ffee".into()),
            ..host
        };
        let error = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect_err("launch fails");
        (error.to_string(), host)
    };
    let unix = || FakeHost {
        git: true,
        ..FakeHost::default()
    };

    // Uncommitted work: never removed.
    let (error, host) = launch(FakeHost {
        dirty: true,
        ..unix()
    });
    assert_eq!(
        error,
        "pane gone; left behind: worktree /tmp/worktree (worktree has uncommitted changes); \
         workspace w9 closed"
    );
    assert_eq!(host.removed_herdr, 0);
    assert_eq!(host.closed_ids, vec!["w9".to_string()]);
    assert!(host.deleted_at_tip.is_empty());

    // Herdr refuses the removal.
    let (error, host) = launch(FakeHost {
        herdr_remove_errors: vec!["herdr is busy".into()],
        ..unix()
    });
    assert_eq!(
        error,
        "pane gone; left behind: worktree /tmp/worktree (herdr is busy); workspace w9 closed"
    );
    assert_eq!(host.closed_ids, vec!["w9".to_string()]);
    assert!(host.deleted_at_tip.is_empty());

    // And the close too: the workspace stays open.
    let (error, host) = launch(FakeHost {
        herdr_remove_errors: vec!["herdr is busy".into()],
        close_error: Some("herdr is gone".into()),
        ..unix()
    });
    assert_eq!(
        error,
        "pane gone; left behind: worktree /tmp/worktree and workspace w9 \
         (herdr is busy; herdr is gone)"
    );
    assert!(host.closed_ids.is_empty());

    // Windows closes first; a refused close removes nothing.
    let (error, host) = launch(FakeHost {
        close_error: Some("herdr is gone".into()),
        ..windows_host()
    });
    assert_eq!(
        error,
        "pane gone; left behind: worktree /tmp/worktree and workspace w9 (herdr is gone)"
    );
    assert_eq!(host.removed_git, 0);

    // A branch that moved off its start stays; the checkout is already gone.
    let (error, host) = launch(FakeHost {
        branch_kept: Some(BranchRetentionReason::Advanced),
        ..unix()
    });
    assert_eq!(
        error,
        "pane gone; left behind: branch tsk/t1-ship-dispatch (branch changed)"
    );
    assert_eq!(host.removed_herdr, 1);
    fs::remove_dir_all(path).expect("cleanup");
}

/// A launch whose record does not land is taken back; its error ends `launch undone`, or
/// says what stayed, and `the agent may still run` only while its workspace is open.
#[test]
fn an_unrecorded_launch_says_whether_its_agent_may_still_run() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    let mut first = FakeHost {
        git: true,
        base_commit: Some("c0ffee".into()),
        ..FakeHost::default()
    };
    let launched = run_with_host(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Herdr,
        &mut first,
    )
    .expect("dispatch");
    let unrecorded_with = |host: FakeHost, result: &DispatchResult| {
        let mut host = host;
        let error = unrecorded(
            &mut host,
            &launch_of(result),
            DispatchError::Store("disk full".into()),
        );
        assert_eq!(error.code(), "store-error");
        (error.to_string(), host)
    };

    let (error, host) = unrecorded_with(FakeHost::default(), &launched);
    assert_eq!(error, "disk full; launch undone");
    assert_eq!(host.removed_herdr, 1);
    let (error, host) = unrecorded_with(
        FakeHost {
            dirty: true,
            ..FakeHost::default()
        },
        &launched,
    );
    assert_eq!(
        error,
        "disk full; left behind: worktree /tmp/worktree (worktree has uncommitted changes); \
         workspace w9 closed"
    );
    assert_eq!(host.closed_ids, vec!["w9".to_string()]);
    let (error, _) = unrecorded_with(
        FakeHost {
            dirty: true,
            close_error: Some("herdr is gone".into()),
            ..FakeHost::default()
        },
        &launched,
    );
    assert!(
        error.ends_with(
            "(worktree has uncommitted changes; herdr is gone); the agent may still run"
        ),
        "{error}"
    );
    let (error, _) = unrecorded_with(
        FakeHost {
            branch_kept: Some(BranchRetentionReason::Advanced),
            ..FakeHost::default()
        },
        &launched,
    );
    assert_eq!(
        error,
        "disk full; left behind: branch tsk/t1-ship-dispatch (branch changed)"
    );

    // A relaunch typed into the recorded workspace's pane has nothing to take back.
    let mut again = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    let relaunched = run_with_host(&mut state, id, &profiles, true, HostKind::Herdr, &mut again)
        .expect("relaunch");
    let (error, host) = unrecorded_with(FakeHost::default(), &relaunched);
    assert_eq!(error, "disk full; the agent may still run");
    assert_eq!((host.removed_herdr, host.closed), (0, 0));
    fs::remove_dir_all(path).expect("cleanup");
}

/// The launcher refuses a program that finds only batch files once the pane runs it, after
/// the dispatch is recorded; dispatch refuses first, in the same words, creating nothing.
#[test]
fn a_windows_program_that_finds_only_a_batch_file_refuses_before_anything_is_created() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    let before = state.clone();
    let mut host = FakeHost {
        batch_only: Some(PathBuf::from(r"C:\tools\runner.cmd")),
        ..windows_host()
    };
    let error = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
        .expect_err("refused");
    assert_eq!(error.code(), "agent-config");
    assert_eq!(
        error.to_string(),
        crate::agents::batch_only_refusal("runner", Path::new(r"C:\tools\runner.cmd"))
    );
    assert_eq!(host.creates, 0);
    assert!(host.runs.is_empty() && host.launchers.is_empty());
    assert_eq!(
        serde_json::to_value(&state).expect("state"),
        serde_json::to_value(&before).expect("before")
    );
    // Only Windows asks.
    let mut host = FakeHost {
        git: true,
        batch_only: Some(PathBuf::from("/tools/runner.cmd")),
        ..FakeHost::default()
    };
    run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host).expect("dispatch");
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn windows_dispatch_says_once_when_long_paths_are_off() {
    let (path, profiles) = profiles();
    for (long_paths, expected) in [
        (Some(false), Some(LONG_PATHS_OFF)),
        (Some(true), None),
        // An unanswered check stays quiet.
        (None, None),
    ] {
        let (mut state, id) = task();
        let mut host = FakeHost {
            long_paths,
            ..windows_host()
        };
        let result = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect("dispatch");
        assert_eq!(result.warning.as_deref(), expected, "{long_paths:?}");
    }
    // Unix never asks: a host whose answer would be "off" stays silent there.
    let (mut state, id) = task();
    let mut host = FakeHost {
        git: true,
        long_paths: Some(false),
        ..FakeHost::default()
    };
    let result = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
        .expect("dispatch");
    assert_eq!(result.warning, None);
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn no_host_refusal_names_both_hosts() {
    assert_eq!(
        DispatchError::NoHost.to_string(),
        "dispatch works inside Herdr or Rex"
    );
    assert_eq!(NO_LAUNCH_NO_HOST, "outside Herdr or Rex");
    assert_eq!(
        no_launch_message(NO_LAUNCH_NO_HOST),
        "started · no launch: outside Herdr or Rex"
    );
}

#[test]
fn refusal_codes_are_stable() {
    let cases = [
        (DispatchError::UnknownTask, "unknown-task"),
        (DispatchError::SoftDeletedTask, "soft-deleted-task"),
        (DispatchError::NoAssignee, "no-assignee"),
        (
            DispatchError::AssigneeNotAgent {
                number: 12,
                name: "dana".into(),
                profile_exists: false,
            },
            "assignee-not-agent",
        ),
        (DispatchError::NoHost, "no-host"),
        (
            DispatchError::UnsupportedPlatform(UNSUPPORTED_PLATFORM.into()),
            "unsupported-platform",
        ),
        (
            DispatchError::UnsafeStateDir("C:/tsk/$x".into()),
            "unsafe-state-dir",
        ),
        (DispatchError::NeedsGitProject, "needs-git-project"),
        (
            DispatchError::OtherEnvironment("devbox".into()),
            "other-environment",
        ),
        (
            DispatchError::AmbiguousEnvironment("gpu or vps".into()),
            "ambiguous-environment",
        ),
        (DispatchError::DoneTask, "done-task"),
        (DispatchError::ArchivedTask, "archived-task"),
        (
            DispatchError::AlreadyDispatched("/tmp/worktree".into()),
            "already-dispatched",
        ),
        (
            DispatchError::UnknownAgent("missing".into()),
            "unknown-agent",
        ),
        (
            DispatchError::AgentConfig("bad config".into()),
            "agent-config",
        ),
        (
            DispatchError::NoDefaultBase("no origin/HEAD".into()),
            "no-default-base",
        ),
        (DispatchError::Host("failed".into()), "host-failed"),
        (DispatchError::Store("failed".into()), "store-error"),
    ];
    for (error, code) in cases {
        assert_eq!(error.code(), code);
    }
}

/// By its own setting or its project's, in a repository that is here too, and also when it ran
/// here before. This host knows no other machine.
#[test]
fn a_task_on_another_machine_never_launches_here() {
    let (path, profiles) = profiles();
    let env = crate::domain::EnvId::parse("devbox-664a1c4a").expect("id");
    let there = TaskScope::Project {
        path: "tsk-env://devbox-664a1c4a/srv/app".into(),
    };
    type Change = fn(&mut DomainState, Uuid, &TaskScope);
    let sent: Change = |state, id, _| {
        let env = state.environment_named("devbox").cloned();
        state.set_task_env(id, env).map(drop).expect("send");
    };
    let moved: Change = |state, id, there| {
        let title = state.get(id).expect("task").title.clone();
        state
            .edit(id, &title, None, there.clone(), None)
            .expect("move");
    };
    let ran_here: Change = |state, id, _| {
        state.record_dispatch(id, elsewhere()).expect("dispatch");
        state
            .record_dispatch_cleaned(id, crate::domain::CleanupOutcome::Removed)
            .expect("clean");
        let env = state.environment_named("devbox").cloned();
        state.set_task_env(id, env).map(drop).expect("send");
    };
    let no_checkout = "the task runs on devbox, where its project has no checkout; tsk project \
                       link <project> adds one, in its directory there";
    let no_way = "that is on another machine, and tsk works with agents only on its own";
    for (label, change, again, reason) in [
        ("sent", sent, false, no_checkout),
        ("moved", moved, false, no_way),
        ("ran here", ran_here, true, no_checkout),
    ] {
        let (mut state, id) = task();
        state.register_environment(&env, "devbox").expect("env");
        change(&mut state, id, &there);
        let mut host = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        let refused = Err(DispatchError::OtherEnvironment(reason.into()));
        // Whatever this machine's own terminal is.
        for kind in [HostKind::Herdr, HostKind::Rex, HostKind::Standalone] {
            let ran = run_with_host(&mut state, id, &profiles, again, kind, &mut host);
            assert_eq!(ran, refused, "{label}");
        }
        assert_eq!((host.creates, host.runs.len()), (0, 0), "{label}");
    }
    fs::remove_dir_all(path).expect("cleanup");
}

/// A project on two other machines, with nothing to say which one is meant.
fn on_two_machines() -> (DomainState, Uuid) {
    let (mut state, id) = task();
    for name in ["gpu", "vps"] {
        let env = crate::domain::EnvId::parse(name).expect("id");
        state.register_environment(&env, name).expect("env");
    }
    let path = "tsk-env://gpu/mnt/train";
    let title = state.get(id).expect("task").title.clone();
    let scope = TaskScope::Project { path: path.into() };
    state.edit(id, &title, None, scope, None).expect("move");
    let vps = crate::domain::EnvId::parse("vps").expect("id");
    let checkout = state.add_checkout(path, Some(&vps), "/srv/train");
    checkout.expect("checkout");
    (state, id)
}

/// Which machine is asked first: the one that owns the key has no better claim, and neither has
/// the only one that is still linked.
#[test]
fn a_task_that_may_run_on_two_machines_launches_on_neither() {
    let (path, profiles) = profiles();
    let gpu = crate::domain::EnvId::parse("gpu").expect("id");
    let vps = crate::domain::EnvId::parse("vps").expect("id");
    for (unlinked, reason) in [
        (
            vec![],
            "nothing says whether T1 runs on gpu or vps; tsk edit T1 --env <name> chooses",
        ),
        (
            vec![&gpu],
            "nothing says whether T1 runs on gpu (gone) or vps; tsk edit T1 --env <name> \
             chooses",
        ),
        (
            vec![&gpu, &vps],
            "nothing says whether T1 runs on gpu (gone) or vps (gone); none of them has joined \
             this board",
        ),
    ] {
        let (mut state, id) = on_two_machines();
        for env in unlinked {
            assert!(state.unregister_environment(env));
        }
        let mut host = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        let refused = DispatchError::AmbiguousEnvironment(reason.into());
        for kind in [HostKind::Herdr, HostKind::Standalone] {
            let ran = run_with_host(&mut state, id, &profiles, false, kind, &mut host);
            assert_eq!(ran, Err(refused.clone()));
            let checked = check_task(&state, id, &profiles, kind);
            assert_eq!(checked, Err(refused.clone()));
        }
        let preview = preview_prompt(&state, id, &profiles, None, &mut host);
        assert_eq!(preview, Err(refused));
        assert_eq!((host.creates, host.runs.len()), (0, 0));
        assert!(state.get(id).expect("task").dispatch.is_none());
    }
    // Once something says which, that one is asked.
    let (mut state, id) = on_two_machines();
    state.set_task_env(id, Some(vps.clone())).expect("send");
    let checked = check_task(&state, id, &profiles, HostKind::Herdr);
    assert_eq!(checked.expect("eligible").env(), Some(&vps));
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn person_assignee_refuses_with_assignee_not_agent_and_never_promotes() {
    use crate::domain::{Assignee, OWNER};

    let (path, profiles) = profiles();
    let (base, id) = task();
    let number = base.get(id).and_then(|task| task.number).expect("number");
    let cases = [
        (
            OWNER,
            false,
            "assigned to you, not an agent profile".to_string(),
        ),
        (
            "dana",
            false,
            "@dana is a person, not an agent profile".to_string(),
        ),
        (
            "implementer",
            true,
            format!(
                "@implementer is assigned as a person; run tsk edit T{number} --assignee implementer to dispatch the matching profile"
            ),
        ),
    ];
    for (name, profile_exists, expected_message) in cases {
        let mut state = base.clone();
        state
            .assign(id, Some(Assignee::person(name)))
            .expect("assign person");
        let before = serde_json::to_value(&state).expect("before");
        let mut host = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        let expected = DispatchError::AssigneeNotAgent {
            number,
            name: name.into(),
            profile_exists,
        };
        assert_eq!(
            run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host),
            Err(expected.clone()),
            "{name}"
        );
        assert_eq!(expected.code(), "assignee-not-agent");
        assert_eq!(expected.to_string(), expected_message, "{name}");
        assert_eq!(
            preview_prompt(&state, id, &profiles, None, &mut host).map(|_| ()),
            Err(expected),
            "preview {name}"
        );
        assert_eq!(
            start_route(
                &state,
                state.get(id).expect("task"),
                OWNER,
                HostKind::Herdr,
                &mut host
            ),
            StartRoute::Plain,
            "start_route stays plain for {name}"
        );
        assert_eq!(serde_json::to_value(&state).expect("after"), before);
        assert_eq!(host.creates, 0);
        assert!(host.runs.is_empty());
    }
    fs::remove_dir_all(path).expect("cleanup");
}

/// An agent Herdr detects only after a slow start (ten seconds, as Claude Code and Pi took
/// on Windows) is still named.
#[test]
fn a_slow_starting_agent_is_still_named() {
    let clock = std::cell::Cell::new(Duration::ZERO);
    let mut attempts = 0;
    let result = rename_when_detected(
        || {
            attempts += 1;
            if clock.get() < Duration::from_secs(10) {
                Rename::Undetected("agent_not_found".into())
            } else {
                Rename::Final(Ok(()))
            }
        },
        || clock.get(),
        |pause| clock.set(clock.get() + pause),
    );
    assert_eq!(result, Ok(()));
    assert!(attempts > 1);
}

/// An agent Herdr never detects stays unnamed once the window closes, and the wait is
/// bounded by it.
#[test]
fn an_undetected_agent_stops_waiting_at_the_window() {
    let clock = std::cell::Cell::new(Duration::ZERO);
    let mut attempts = 0u32;
    let result = rename_when_detected(
        || {
            attempts += 1;
            Rename::Undetected("agent target p1 not found".into())
        },
        || clock.get(),
        |pause| clock.set(clock.get() + pause),
    );
    assert_eq!(result, Err("agent target p1 not found".into()));
    assert!(clock.get() >= AGENT_DETECTION_TIMEOUT);
    assert!(clock.get() < AGENT_DETECTION_TIMEOUT + AGENT_DETECTION_POLL);
    assert_eq!(
        attempts,
        (AGENT_DETECTION_TIMEOUT.as_millis() / AGENT_DETECTION_POLL.as_millis()) as u32 + 1
    );
}

/// A refusal other than `agent_not_found`, such as a taken name, ends naming at once.
#[test]
fn a_final_rename_refusal_is_not_retried() {
    let mut attempts = 0;
    let result = rename_when_detected(
        || {
            attempts += 1;
            Rename::Final(Err("agent_name_taken".into()))
        },
        || Duration::ZERO,
        |_| panic!("a final refusal never waits"),
    );
    assert_eq!(result, Err("agent_name_taken".into()));
    assert_eq!(attempts, 1);
}

/// Without a base, a repository with no `origin/HEAD` is a base problem, not a Herdr one.
#[test]
fn a_missing_default_branch_refuses_as_no_default_base() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    let before = state.clone();
    let mut host = FakeHost {
        git: true,
        no_default_base: true,
        ..FakeHost::default()
    };
    let error = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
        .expect_err("no default base");
    assert_eq!(error.code(), "no-default-base", "{error}");
    assert!(error.to_string().contains("no origin default branch"));
    assert_eq!(host.creates, 0);
    assert_eq!(
        serde_json::to_value(&state).expect("state json"),
        serde_json::to_value(&before).expect("before json"),
    );
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn host_failures_persist_nothing() {
    let (path, profiles) = profiles();
    for (label, create, run) in [
        ("create", Some("create failed".into()), None),
        ("run", None, Some("pane failed".into())),
    ] {
        let (mut state, id) = task();
        let before = state.clone();
        let mut host = FakeHost {
            git: true,
            fail_create: create,
            fail_run: run,
            ..FakeHost::default()
        };
        let error = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
            .expect_err("host failure");
        assert!(matches!(error, DispatchError::Host(_)), "{label}: {error}");
        assert_eq!(
            serde_json::to_value(&state).expect("state json"),
            serde_json::to_value(&before).expect("before json"),
            "{label}"
        );
    }
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn launch_records_dispatch_and_started_as_one_non_undoable_mutation() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    let undo_before: Option<UndoEntry> = state.last_undo().cloned();
    let revision = state.get(id).expect("task").revision;
    let mut host = FakeHost {
        git: true,
        ..FakeHost::default()
    };

    let result = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
        .expect("dispatch");
    let task = state.get(id).expect("task");
    assert_eq!(task.status, HumanStatus::Started);
    assert_eq!(task.dispatch.as_ref(), Some(&result.record));
    assert_ne!(task.revision, revision);
    assert_eq!(
        task.history.last().map(|event| event.kind),
        Some(TaskEventKind::Dispatched)
    );
    assert_eq!(state.last_undo(), undo_before.as_ref());
    let retained = task.dispatch.clone();
    state
        .set_status(id, HumanStatus::Blocked)
        .expect("ordinary status change");
    assert_eq!(state.get(id).expect("task").dispatch, retained);
    assert_eq!(host.creates, 1);
    assert_eq!(host.runs.len(), 1);
    assert!(host.launchers[0].1.contains("/tmp/worktree"));
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn a_command_session_host_records_its_session_and_types_nothing() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    let number = state.get(id).and_then(|task| task.number).expect("number");
    let mut host = FakeHost {
        git: true,
        command_session: Some(Ok(("session:s1".into(), "block:b1".into()))),
        ..FakeHost::default()
    };
    let result = run_with_host(&mut state, id, &profiles, false, HostKind::Rex, &mut host)
        .expect("dispatch");
    assert_eq!(result.record.session, "session:s1");
    assert_eq!(result.naming, None, "the session is labelled at launch");
    assert!(host.runs.is_empty(), "nothing is typed into a pane");
    let (label, worktree, command) = &host.sessions[0];
    assert_eq!(label, &format!("t{number}-implementer"));
    assert_eq!(worktree, Path::new("/tmp/worktree"));
    assert_eq!(host.launchers.len(), 1);
    let written = host
        .launcher_path(&host.launchers[0].0)
        .expect("the path write_launcher returned");
    assert_eq!(
        command,
        &vec![
            "/bin/sh".to_string(),
            written.to_string_lossy().into_owned()
        ],
        "the command runs exactly the launcher it wrote"
    );
    assert_eq!(state.get(id).expect("task").status, HumanStatus::Started);
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn a_batch_probe_is_asked_once_and_a_failed_one_again() {
    let probes = RepoProbeCache::default();
    let asked = std::cell::Cell::new(0);
    let ask = |answer: Result<bool, String>| {
        asked.set(asked.get() + 1);
        answer
    };
    let repo = Path::new("/repos/app");
    assert_eq!(
        probes.git_repo(repo, || ask(Err("timed out".into()))),
        Err("timed out".into())
    );
    assert_eq!(probes.git_repo(repo, || ask(Ok(true))), Ok(true));
    assert_eq!(probes.git_repo(repo, || ask(Ok(false))), Ok(true));
    assert_eq!(asked.get(), 2, "the failure was not kept; the answer was");
    // Another repository, or another base ref, is its own question.
    assert_eq!(
        probes.git_repo(Path::new("/repos/web"), || ask(Ok(false))),
        Ok(false)
    );
    assert_eq!(
        probes.base_ref(repo, "refs/remotes/origin/main", || ask(Ok(true))),
        Ok(true)
    );
    assert_eq!(
        probes.base_ref(repo, "refs/remotes/origin/dev", || ask(Ok(false))),
        Ok(false)
    );
    assert_eq!(
        probes.base_ref(repo, "refs/remotes/origin/main", || ask(Ok(false))),
        Ok(true)
    );
    assert_eq!(asked.get(), 5);
    // A clone shares the answers: every worker of one batch reuses them.
    assert_eq!(probes.clone().git_repo(repo, || ask(Ok(false))), Ok(true));
    assert_eq!(asked.get(), 5);
}

/// Distinct repositories run side by side on at most four threads; the tasks of one
/// repository never overlap and keep their order, even under two project paths in it.
#[cfg(unix)]
#[test]
fn a_batch_runs_repositories_side_by_side_and_each_repository_in_order() {
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex;
    let root = std::env::temp_dir().join(format!(
        "tsk-dispatch-per-repo-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    // Six plain folders (each its own repository), and one git repository named twice:
    // by its root and by a subfolder.
    let mut projects = (0..6)
        .map(|index| root.join(format!("folder{index}")))
        .collect::<Vec<_>>();
    for project in &projects {
        fs::create_dir_all(project).expect("folder");
    }
    let repo = root.join("repo");
    fs::create_dir_all(repo.join("sub")).expect("repo");
    git_ok(&repo, &["init", "-q", "-b", "main"]);
    projects.push(repo.clone());
    projects.push(repo.join("sub"));
    let items = projects
        .iter()
        .flat_map(|project| (0..3).map(move |step| (project.clone(), step)))
        .collect::<Vec<_>>();
    let here = |path: &PathBuf| crate::dispatch::batch::Repository {
        env: None,
        path: path.clone(),
    };
    let (active, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
    // Each task waits, up to one shared deadline, for a second one to run beside it: a
    // slow machine still shows the overlap, and a serial run fails within seconds.
    let overlap_by = Instant::now() + Duration::from_secs(5);
    let ran: Mutex<Vec<(PathBuf, usize, std::thread::ThreadId, bool)>> = Mutex::new(Vec::new());
    per_repository(
        items,
        |(project, _)| here(project),
        &(),
        |(project, step), _| {
            let now = active.fetch_add(1, Ordering::SeqCst) + 1;
            most.fetch_max(now, Ordering::SeqCst);
            let thread = std::thread::current().id();
            ran.lock()
                .unwrap()
                .push((project.clone(), step, thread, true));
            while most.load(Ordering::SeqCst) < 2 && Instant::now() < overlap_by {
                std::thread::sleep(Duration::from_millis(1));
            }
            std::thread::sleep(Duration::from_millis(5));
            ran.lock().unwrap().push((project, step, thread, false));
            active.fetch_sub(1, Ordering::SeqCst);
        },
    );
    let ran = ran.into_inner().unwrap();
    assert_eq!(ran.len(), projects.len() * 3 * 2);
    let most = most.load(Ordering::SeqCst);
    assert!((2..=BATCH_WORKERS).contains(&most), "{most} at once");
    // Within the git repository, under both its paths: one at a time, in order.
    let mut open = 0;
    let mut order = Vec::new();
    for (project, step, _, start) in &ran {
        if !project.starts_with(&repo) {
            continue;
        }
        if *start {
            open += 1;
            order.push((project.clone(), *step));
        } else {
            open -= 1;
        }
        assert!(open <= 1, "two tasks of one repository overlapped: {ran:?}");
    }
    let expected = [repo.clone(), repo.join("sub")]
        .into_iter()
        .flat_map(|project| (0..3).map(move |step| (project.clone(), step)))
        .collect::<Vec<_>>();
    assert_eq!(order, expected);
    let threads = ran
        .iter()
        .map(|(_, _, thread, _)| *thread)
        .collect::<std::collections::HashSet<_>>();
    assert!(threads.len() > 1, "one thread ran every repository");

    // One repository: in order, on the calling thread.
    let calling = std::thread::current().id();
    let seen = Mutex::new(Vec::new());
    per_repository(
        vec![1, 2, 3],
        |_| here(&repo),
        &(),
        |item, _| {
            seen.lock()
                .unwrap()
                .push((item, std::thread::current().id()))
        },
    );
    assert_eq!(
        seen.into_inner().unwrap(),
        [(1, calling), (2, calling), (3, calling)]
    );
    fs::remove_dir_all(root).expect("cleanup");
}
