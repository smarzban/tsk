//! Pull request lookup, merge, branch deletion, and post-merge cleanup tests.

use std::fs;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::atomic::Ordering;
#[cfg(unix)]
use std::sync::OnceLock;
#[cfg(unix)]
use std::time::SystemTime;

use uuid::Uuid;

use crate::agents::MergeMethod;
#[cfg(unix)]
use crate::domain::{AgentHost, ProvenanceOrigin, TaskScope};
use crate::domain::{Dispatch, DomainState};
#[cfg(unix)]
use crate::git_fixture::Fixture;

#[cfg(unix)]
use super::super::host::herdr_worktree_directory;
#[cfg(unix)]
use super::super::system::git::delete_exact_tip;
use super::super::*;
use super::kit::*;

fn pr_lookup(state: pr::PrState, head: &str) -> PrLookup {
    Ok(Some(PullRequest {
        number: 7,
        url: "https://github.com/o/r/pull/7".into(),
        state,
        head_oid: head.into(),
        base: "main".into(),
    }))
}

/// Clean a dispatched task whose ancestry reads unmerged, with a fake `gh`.
fn clean_unmerged_with_gh(pr: Option<PrLookup>, tip: &str) -> (CleanupResult, FakeHost) {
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
    let mut host = FakeHost {
        cleanup: Some(CleanupInspection {
            branch_merged: false,
            ..clean_inspection()
        }),
        pr,
        tip: Some(tip.into()),
        ..FakeHost::default()
    };
    let result = clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect("cleaned");
    fs::remove_dir_all(path).expect("cleanup");
    (result, host)
}

#[test]
fn a_squash_merged_pr_whose_head_is_the_branch_tip_deletes_the_branch() {
    let (result, host) = clean_unmerged_with_gh(Some(pr_lookup(pr::PrState::Merged, "abc")), "abc");
    assert_eq!(result.branch, BranchCleanup::Removed);
    assert_eq!(result.branch_reason, None);
    assert_eq!(
        host.deleted_at_tip,
        ["abc"],
        "deleted against the exact tip"
    );
    assert_eq!(host.deleted_branches, 0, "never the unchecked delete");
}

#[test]
fn a_merged_pr_with_another_head_keeps_the_branch_and_says_why() {
    let (result, host) = clean_unmerged_with_gh(Some(pr_lookup(pr::PrState::Merged, "abc")), "def");
    assert_eq!(result.branch, BranchCleanup::Kept);
    assert_eq!(
        result.branch_reason,
        Some(BranchRetentionReason::PrMergedNewerCommits)
    );
    assert_eq!(
        BranchRetentionReason::PrMergedNewerCommits.message(None, None),
        "PR merged but the branch has newer commits; delete by hand"
    );
    assert!(host.deleted_at_tip.is_empty());
}

#[test]
fn a_pr_merged_into_another_branch_keeps_the_branch_and_names_that_branch() {
    let mut elsewhere = pr_lookup(pr::PrState::Merged, "abc");
    if let Ok(Some(pr)) = elsewhere.as_mut() {
        pr.base = "dev".into();
    }
    let (result, host) = clean_unmerged_with_gh(Some(elsewhere), "abc");
    assert_eq!(result.branch, BranchCleanup::Kept);
    assert_eq!(
        result.branch_reason,
        Some(BranchRetentionReason::PrMergedIntoOtherBase)
    );
    assert!(host.deleted_at_tip.is_empty(), "never deleted");
    let message = result
        .branch_reason
        .unwrap()
        .message(result.base.as_deref(), result.remote.as_deref());
    assert!(message.starts_with("PR merged into dev, not "), "{message}");
}

#[test]
fn a_merge_gh_accepted_but_github_did_not_merge_yet_is_not_a_merge() {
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
    let row = merge_row_for(&state, id);
    let mut host = FakeHost {
        pr: Some(pr_lookup(pr::PrState::Open, "abc")),
        tip: Some("abc".into()),
        merge_queues: true,
        ..FakeHost::default()
    };
    let error = pr::merge_row(&mut host, &row, MergeMethod::Squash).expect_err("queued");
    assert_eq!(host.merges.len(), 1, "gh pr merge ran and exited 0");
    assert_eq!(error.code(), "merge-failed");
    assert_eq!(error.message(), "queued or not merged yet: open");
    assert_eq!(host.pr_lookups, 2, "GitHub was asked again after the merge");
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn without_gh_the_cards_lookup_lands_at_once_without_spawning() {
    let mut host =
        SystemDispatchHost::in_state_dir(std::env::temp_dir()).with_gh("/nonexistent/tsk-test/gh");
    assert!(!pr::gh_available(Path::new("/nonexistent/tsk-test/gh")));
    let record = super::record::elsewhere();
    let probe = host.begin_pr_probe(Path::new("/nonexistent/project"), &record);
    assert_eq!(
        probe.take(),
        Some(pr::PrProbeResult {
            lookup: Err(PrLookupError::Missing),
            tip: None,
        }),
        "landed before the card paints"
    );
    assert_eq!(
        host.pull_request(Path::new("/nonexistent/project"), "tsk/t1-x"),
        Err(PrLookupError::Missing)
    );
}

#[test]
fn an_open_or_closed_pr_or_no_gh_keeps_an_unmerged_branch_as_before() {
    for (label, pr) in [
        ("open", Some(pr_lookup(pr::PrState::Open, "abc"))),
        ("closed", Some(pr_lookup(pr::PrState::Closed, "abc"))),
        ("no pr", Some(Ok(None))),
        ("no gh", None),
        ("gh not logged in", Some(Err(PrLookupError::NotLoggedIn))),
        ("gh failed", Some(Err(PrLookupError::Failed("boom".into())))),
    ] {
        let (result, host) = clean_unmerged_with_gh(pr, "abc");
        assert_eq!(result.branch, BranchCleanup::Kept, "{label}");
        assert_eq!(
            result.branch_reason,
            Some(BranchRetentionReason::NotMerged),
            "{label}"
        );
        assert!(host.deleted_at_tip.is_empty(), "{label}");
        assert_eq!(host.deleted_branches, 0, "{label}");
        assert_eq!(host.pr_lookups, 1, "{label}: gh asked once");
    }
}

#[test]
fn gh_is_never_asked_when_ancestry_confirms_or_the_merge_is_unconfirmed() {
    let (path, profiles) = profiles();
    for inspection in [
        clean_inspection(),
        CleanupInspection {
            branch_merged: false,
            unreachable_remote: Some("origin".into()),
            ..clean_inspection()
        },
        CleanupInspection {
            branch_merged: false,
            base_available: false,
            ..clean_inspection()
        },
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
        let mut host = FakeHost {
            cleanup: Some(inspection.clone()),
            pr: Some(pr_lookup(pr::PrState::Merged, "abc")),
            tip: Some("abc".into()),
            ..FakeHost::default()
        };
        clean_with_host(&mut state, id, HostKind::Herdr, &mut host).expect("cleaned");
        assert_eq!(host.pr_lookups, 0, "{inspection:?}");
        assert!(host.deleted_at_tip.is_empty());
    }
    fs::remove_dir_all(path).expect("cleanup");
}

fn merge_row_for(state: &DomainState, id: Uuid) -> MergeRow {
    let task = state.get(id).expect("task");
    MergeRow {
        task_id: id,
        number: task.number.expect("number"),
        project: PathBuf::from("/tmp/project"),
        record: Dispatch {
            base_ref: Some("refs/remotes/origin/main".into()),
            base_remote: Some("origin".into()),
            ..task.dispatch.clone().expect("dispatch")
        },
    }
}

#[test]
fn a_merge_passes_the_configured_method_and_the_checked_tip() {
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
    let row = merge_row_for(&state, id);
    for method in [MergeMethod::Merge, MergeMethod::Squash, MergeMethod::Rebase] {
        let mut host = FakeHost {
            pr: Some(pr_lookup(pr::PrState::Open, "abc")),
            tip: Some("abc".into()),
            ..FakeHost::default()
        };
        let outcome = pr::merge_row(&mut host, &row, method).expect("merged");
        assert_eq!(
            host.merges,
            [(row.record.branch.clone(), method, "abc".into())]
        );
        assert_eq!(outcome.method, method);
        assert_eq!(outcome.remote_branch_left, Some(true));
    }
    fs::remove_dir_all(path).expect("cleanup");
}

/// A repository whose merged branches GitHub keeps needs no grace for it to delete one:
/// one look at the remote. A repository that deletes them, or one gh cannot say of, keeps
/// the bounded wait.
#[test]
fn a_merge_waits_for_github_to_delete_the_branch_only_where_it_does() {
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
    let row = merge_row_for(&state, id);
    for (setting, checks, pauses) in [(Some(false), 1, 0), (Some(true), 4, 3), (None, 4, 3)] {
        let mut host = FakeHost {
            pr: Some(pr_lookup(pr::PrState::Open, "abc")),
            tip: Some("abc".into()),
            delete_on_merge: setting,
            ..FakeHost::default()
        };
        let outcome = pr::merge_row(&mut host, &row, MergeMethod::Squash).expect("merged");
        assert_eq!(outcome.remote_branch_left, Some(true), "{setting:?}");
        assert_eq!(
            (host.remote_checks, host.pauses),
            (checks, pauses),
            "{setting:?}"
        );
    }
    fs::remove_dir_all(path).expect("cleanup");
}

/// A real repository with a bare `origin`, a dispatch worktree whose branch holds one
/// pushed commit (only GitHub's word says it merged, as after a squash), the task with
/// its record, and a fake `gh` that logs each call to `gh.log`: its PR is open until
/// `gh pr merge` runs, and the repository keeps merged branches.
#[cfg(unix)]
fn merged_by_gh(name: &str) -> (PathBuf, PathBuf, DomainState, Uuid, SystemDispatchHost) {
    let root = std::env::temp_dir().join(format!(
        "tsk-dispatch-merge-{name}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    static BUILT: OnceLock<Fixture> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            Fixture::build(|root, git| {
                let (origin, project) = (root.join("origin.git"), root.join("repo"));
                fs::create_dir_all(&origin).expect("origin");
                fs::create_dir_all(&project).expect("project");
                git.run(&origin, &["init", "-q", "--bare", "-b", "main"]);
                git.run(&project, &["init", "-q", "-b", "main"]);
                git.run(&project, &["commit", "-q", "--allow-empty", "-m", "init"]);
                git.run(
                    &project,
                    &["remote", "add", "origin", &origin.to_string_lossy()],
                );
                git.run(&project, &["push", "-q", "-u", "origin", "main"]);
            })
        })
        .write_to(&root);
    let project = root.join("repo");
    let mut state = DomainState::new();
    let id = state
        .create_assigned(
            "Merge me",
            None,
            TaskScope::Project {
                path: project.to_string_lossy().into_owned(),
            },
            ProvenanceOrigin::Manual,
            None,
            Some("implementer".into()),
        )
        .expect("task");
    state.assign_numbers_for_persistence();
    let branch = "tsk/t1-merge-me".to_string();
    let worktree = root
        .join("worktrees/repo")
        .join(herdr_worktree_directory(&branch));
    git_ok(
        &project,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            &branch,
            &worktree.to_string_lossy(),
            "origin/main",
        ],
    );
    git_ok(&worktree, &["commit", "-q", "--allow-empty", "-m", "work"]);
    git_ok(&worktree, &["push", "-q", "origin", &branch]);
    let tip = git_ok(&worktree, &["rev-parse", "HEAD"]);
    // Nothing fetched yet: a fetch by the cleanup would leave FETCH_HEAD behind.
    let _ = fs::remove_file(project.join(".git/FETCH_HEAD"));
    state
        .record_dispatch(
            id,
            Dispatch {
                argv: vec!["runner".into()],
                worktree: worktree.to_string_lossy().into_owned(),
                branch,
                base: Some("origin/main".into()),
                base_ref: Some("refs/remotes/origin/main".into()),
                base_commit: None,
                base_remote: Some("origin".into()),
                host: AgentHost::Herdr,
                session: "w1".into(),
                at: SystemTime::now(),
                cleaned: false,
                env: None,
                operation_id: None,
            },
        )
        .expect("record");
    let gh = root.join("gh");
    crate::test_stub::write_stub(
        &gh,
        format!(
            "#!/bin/sh\ndir=\"$(dirname \"$0\")\"\nprintf '%s\\n' \"$*\" >> \"$dir/gh.log\"\n\
             case \"$1 $2\" in\n\
             'pr view') if [ -e \"$dir/merged\" ]; then state=MERGED; else state=OPEN; fi; \
             printf '{{\"number\":42,\"url\":\"u\",\"state\":\"%s\",\"headRefOid\":\"{tip}\",\
             \"baseRefName\":\"main\"}}' \"$state\" ;;\n\
             'pr merge') touch \"$dir/merged\" ;;\n\
             'repo view') printf '{{\"deleteBranchOnMerge\":false}}' ;;\n\
             *) exit 1 ;;\n\
             esac\n"
        ),
        0o755,
    );
    let host = SystemDispatchHost::in_state_dir(root.join("state")).with_gh(&gh);
    (root, project, state, id, host)
}

#[cfg(unix)]
fn merge_it(state: &DomainState, id: Uuid, project: &Path, host: &mut SystemDispatchHost) {
    let row = MergeRow {
        task_id: id,
        number: 1,
        project: project.to_path_buf(),
        record: state
            .get(id)
            .and_then(|task| task.dispatch.clone())
            .expect("record"),
    };
    let outcome = pr::merge_row(host, &row, MergeMethod::Squash).expect("merged");
    assert_eq!(
        outcome.remote_branch_left,
        Some(true),
        "the branch stays on origin"
    );
}

/// `--merge` then cleanup, as `tsk clean T12 --merge` runs them: the merge already saw the
/// PR merged, so the cleanup asks gh nothing and fetches nothing, still checks the worktree
/// for uncommitted work, and deletes the branch only at the merged head.
#[cfg(unix)]
#[test]
fn a_cleanup_after_a_merge_reuses_the_merged_pr_and_still_checks_the_worktree() {
    let (root, project, mut state, id, mut host) = merged_by_gh("reuse");
    merge_it(&state, id, &project, &mut host);
    let log = fs::read_to_string(root.join("gh.log")).expect("gh log");
    assert_eq!(log.matches("pr view").count(), 2, "{log}");
    assert_eq!(log.matches("repo view").count(), 1, "{log}");
    assert_eq!(log.matches("pr merge").count(), 1, "{log}");

    // Uncommitted work refuses, whatever the merge said.
    let record = state
        .get(id)
        .and_then(|task| task.dispatch.clone())
        .expect("record");
    let worktree = PathBuf::from(&record.worktree);
    fs::write(worktree.join("notes.txt"), "draft").expect("draft");
    assert_eq!(
        clean_with_host(&mut state, id, HostKind::Standalone, &mut host)
            .expect_err("dirty")
            .code(),
        CleanupError::DirtyWorktree.code()
    );
    assert!(worktree.exists());

    fs::remove_file(worktree.join("notes.txt")).expect("tidy");
    let result = clean_with_host(&mut state, id, HostKind::Standalone, &mut host).expect("cleaned");
    assert_eq!(result.worktree, WorktreeCleanup::Removed);
    assert_eq!(result.branch, BranchCleanup::Removed);
    assert!(!worktree.exists());
    let log = fs::read_to_string(root.join("gh.log")).expect("gh log");
    assert_eq!(log.matches("pr view").count(), 2, "no third lookup: {log}");
    assert!(
        !project.join(".git/FETCH_HEAD").exists(),
        "the cleanup fetched nothing"
    );
    let branches = git_ok(&project, &["branch", "--list", &record.branch]);
    assert!(branches.is_empty(), "{branches}");
    fs::remove_dir_all(root).expect("cleanup");
}

/// A commit added to the branch after the merge is never deleted: the cleanup compares the
/// branch with the merged head and keeps it.
#[cfg(unix)]
#[test]
fn a_commit_added_after_the_merge_keeps_the_branch() {
    let (root, project, mut state, id, mut host) = merged_by_gh("race");
    merge_it(&state, id, &project, &mut host);
    let record = state
        .get(id)
        .and_then(|task| task.dispatch.clone())
        .expect("record");
    let worktree = PathBuf::from(&record.worktree);
    git_ok(&worktree, &["commit", "-q", "--allow-empty", "-m", "late"]);
    let late = git_ok(&worktree, &["rev-parse", "HEAD"]);
    let result = clean_with_host(&mut state, id, HostKind::Standalone, &mut host).expect("cleaned");
    assert_eq!(result.branch, BranchCleanup::Kept);
    assert_eq!(
        result.branch_reason,
        Some(BranchRetentionReason::PrMergedNewerCommits)
    );
    assert_eq!(
        git_ok(
            &project,
            &["rev-parse", &format!("refs/heads/{}", record.branch)]
        ),
        late
    );
    fs::remove_dir_all(root).expect("cleanup");
}

/// The branch deletion is pinned to the tip it checked: a branch that moved since is kept.
#[cfg(unix)]
#[test]
fn a_branch_deleted_at_its_checked_tip_survives_a_commit_made_since() {
    let (root, project, state, id, _) = merged_by_gh("pinned");
    let record = state
        .get(id)
        .and_then(|task| task.dispatch.clone())
        .expect("record");
    let reference = format!("refs/heads/{}", record.branch);
    let checked = git_ok(&project, &["rev-parse", &reference]);
    git_ok(
        &PathBuf::from(&record.worktree),
        &["commit", "-q", "--allow-empty", "-m", "late"],
    );
    let late = git_ok(&project, &["rev-parse", &reference]);
    assert_eq!(
        delete_exact_tip(&project, &reference, &checked).expect("answered"),
        BranchDeletion::Kept(BranchRetentionReason::Advanced)
    );
    assert_eq!(git_ok(&project, &["rev-parse", &reference]), late);
    // At the tip it has now, it goes.
    assert_eq!(
        delete_exact_tip(&project, &reference, &late).expect("answered"),
        BranchDeletion::Removed
    );
    fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn a_merge_refuses_before_gh_merge_unless_an_open_pr_heads_the_local_tip() {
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
    let row = merge_row_for(&state, id);
    for (label, pr, tip, code) in [
        ("no gh", None, Some("abc"), "gh-unavailable"),
        ("no pr", Some(Ok(None)), Some("abc"), "no-pr"),
        (
            "closed",
            Some(pr_lookup(pr::PrState::Closed, "abc")),
            Some("abc"),
            "pr-not-open",
        ),
        (
            "merged",
            Some(pr_lookup(pr::PrState::Merged, "abc")),
            Some("abc"),
            "pr-not-open",
        ),
        (
            "unpushed",
            Some(pr_lookup(pr::PrState::Open, "abc")),
            Some("def"),
            "merge-failed",
        ),
        (
            "branch gone",
            Some(pr_lookup(pr::PrState::Open, "abc")),
            None,
            "merge-failed",
        ),
    ] {
        let mut host = FakeHost {
            pr,
            tip: tip.map(str::to_string),
            ..FakeHost::default()
        };
        let error = pr::merge_row(&mut host, &row, MergeMethod::Squash).expect_err(label);
        assert_eq!(error.code(), code, "{label}");
        assert!(host.merges.is_empty(), "{label}: gh pr merge never ran");
    }
    let mut host = FakeHost {
        pr: Some(pr_lookup(pr::PrState::Open, "abc")),
        tip: Some("abc".into()),
        merge_error: Some(
            "Pull request is not mergeable: the base branch policy prohibits the merge.".into(),
        ),
        ..FakeHost::default()
    };
    let error = pr::merge_row(&mut host, &row, MergeMethod::Squash).expect_err("gh refused");
    assert_eq!(error.code(), "merge-failed");
    assert!(error.message().contains("base branch policy"));
    fs::remove_dir_all(path).expect("cleanup");
}
