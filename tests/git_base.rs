//! Real Git integration, outside unit suites that temporarily mutate PATH.

/// Loaded here for every suite in this binary: a file may be only one module.
#[path = "support/git_fixture.rs"]
pub(crate) mod git_fixture;

#[cfg(unix)]
use crate::stub;
use git_fixture::Fixture;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use tsk_tui::dispatch::HostKind;
use tsk_tui::git_base::*;
static SEQ: AtomicU64 = AtomicU64::new(0);
struct Repo {
    root: PathBuf,
    remote: PathBuf,
    local: PathBuf,
}
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
impl Repo {
    /// A real host without a GitHub CLI: no repository here is on GitHub, and the first start
    /// of an installed `gh` takes seconds on Windows.
    fn host(&self) -> tsk_tui::dispatch::SystemDispatchHost {
        tsk_tui::dispatch::SystemDispatchHost::in_state_dir(self.root.join("state"))
            .with_gh(self.root.join("no-gh"))
    }
}
fn git(path: &Path, args: &[&str]) -> String {
    stretch_default_deadlines_for_tests();
    let out = Command::new("git")
        .arg("-C")
        .arg(path)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().into()
}
fn repo() -> Repo {
    let root = std::env::temp_dir().join(format!(
        "tsk-base-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    static BUILT: OnceLock<Fixture> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            Fixture::build(|root, git| {
                let remote = root.join("remote");
                let local = root.join("local");
                std::fs::create_dir(&remote).unwrap();
                git.run(&remote, &["init", "-b", "main"]);
                git.run(&remote, &["config", "user.email", "test@example.com"]);
                git.run(&remote, &["config", "user.name", "test"]);
                git.run(&remote, &["commit", "--allow-empty", "-m", "initial"]);
                git.run(
                    root,
                    &["clone", remote.to_str().unwrap(), local.to_str().unwrap()],
                );
                git.run(&local, &["config", "user.email", "test@example.com"]);
                git.run(&local, &["config", "user.name", "test"]);
            })
        })
        .write_to(&root);
    let remote = root.join("remote");
    let local = root.join("local");
    Repo {
        root,
        remote,
        local,
    }
}
#[test]
fn default_ignores_checkout_and_fetches_remote_tip() {
    let r = repo();
    git(&r.local, &["checkout", "-b", "unrelated"]);
    git(
        &r.remote,
        &["commit", "--allow-empty", "-m", "new remote commit"],
    );
    let expected = git(&r.remote, &["rev-parse", "HEAD"]);
    let base = resolve(&r.local, None).unwrap();
    assert_eq!(base.reference, "origin/main");
    assert_eq!(base.full_ref, "refs/remotes/origin/main");
    assert_eq!(base.commit.as_deref(), Some(expected.as_str()));
    assert!(base.warning.is_none());
    assert_eq!(default_branch_name(&r.local).as_deref(), Some("main"));
}
#[test]
fn explicit_local_upstream_is_fetched_but_local_only_stays_local() {
    let r = repo();
    git(&r.remote, &["branch", "feature"]);
    git(&r.local, &["fetch", "origin"]);
    git(
        &r.local,
        &["branch", "--track", "feature", "origin/feature"],
    );
    git(&r.remote, &["checkout", "feature"]);
    git(
        &r.remote,
        &["commit", "--allow-empty", "-m", "advanced feature"],
    );
    let base = resolve(&r.local, Some("feature")).unwrap();
    assert_eq!(base.reference, "origin/feature");
    assert_eq!(base.commit.unwrap(), git(&r.remote, &["rev-parse", "HEAD"]));
    git(&r.local, &["branch", "local-only"]);
    assert_eq!(
        resolve(&r.local, Some("local-only")).unwrap().reference,
        "local-only"
    );
    assert_eq!(
        resolve(&r.local, Some("origin/feature")).unwrap().reference,
        "origin/feature"
    );
}
#[test]
fn overlapping_remote_names_use_upstream_provenance_for_fetch_and_prompt() {
    let r = repo();
    git(&r.remote, &["branch", "team/main"]);
    git(&r.local, &["fetch", "origin"]);
    git(
        &r.local,
        &["branch", "--track", "release", "origin/team/main"],
    );
    let other = r.root.join("other-remote");
    std::fs::create_dir(&other).unwrap();
    git(&other, &["init", "-b", "main"]);
    git(
        &other,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "-m",
            "unrelated",
        ],
    );
    // Git remote add rejects overlapping names, but a hand-written/config-imported
    // remote section is still accepted and fetchable by Git.
    git(
        &r.local,
        &["config", "remote.origin/team.url", other.to_str().unwrap()],
    );
    git(
        &r.local,
        &[
            "config",
            "remote.origin/team.fetch",
            "+refs/heads/*:refs/remotes/origin/team/*",
        ],
    );
    git(&r.remote, &["checkout", "team/main"]);
    git(
        &r.remote,
        &["commit", "--allow-empty", "-m", "new upstream commit"],
    );
    let expected = git(&r.remote, &["rev-parse", "HEAD"]);
    let base = resolve(&r.local, Some("release")).unwrap();
    assert_eq!(base.reference, "origin/team/main");
    assert_eq!(base.remote.as_deref(), Some("origin"));
    assert_eq!(base.commit.as_deref(), Some(expected.as_str()));
    assert_eq!(
        short_name_for_remote(&base.reference, base.remote.as_deref()),
        "team/main"
    );
}

#[test]
fn rejects_tags_commits_and_option_like_values() {
    let r = repo();
    git(&r.local, &["tag", "release"]);
    for invalid in [
        "release",
        "HEAD",
        "--help",
        "origin/HEAD",
        "missing",
        &git(&r.local, &["rev-parse", "HEAD"]),
    ] {
        assert!(
            validate_branch(&r.local, invalid).is_err(),
            "accepted {invalid}"
        );
    }
    validate_branch(&r.local, "main").unwrap();
    validate_branch(&r.local, "origin/main").unwrap();
}
#[test]
fn colliding_tag_or_local_remote_name_cannot_change_the_recorded_base() {
    let r = repo();
    git(&r.local, &["tag", "main"]);
    let local = resolve(&r.local, Some("main")).unwrap();
    assert_eq!(local.reference, "origin/main");
    assert_eq!(local.full_ref, "refs/remotes/origin/main");
    git(&r.local, &["branch", "origin/main", "refs/heads/main"]);
    let colliding = resolve(&r.local, Some("origin/main")).unwrap();
    assert_eq!(colliding.reference, "refs/heads/origin/main");
    assert_eq!(
        short_name_for_remote(&colliding.reference, colliding.remote.as_deref()),
        "origin/main"
    );
    assert_eq!(colliding.full_ref, "refs/heads/origin/main");
}

#[test]
fn offline_keeps_cached_remote_ref_and_reports_fallback() {
    let r = repo();
    git(
        &r.local,
        &[
            "remote",
            "set-url",
            "origin",
            r.root.join("missing").to_str().unwrap(),
        ],
    );
    let base = resolve(&r.local, None).unwrap();
    assert_eq!(base.reference, "origin/main");
    assert!(base.warning.unwrap().contains("cached"));
    let (branches, warning) = list_branches_with_warning(&r.local).unwrap();
    assert!(branches.contains(&"origin/main".to_string()));
    assert!(warning.unwrap().contains("cached"));
}
#[test]
fn cleanup_fetches_recorded_upstream_without_a_local_pull_and_keeps_squash_branches() {
    use tsk_tui::dispatch::{BranchDeletion, DispatchHost};
    use tsk_tui::domain::Dispatch;
    let r = repo();
    let worktree = r.root.join("task-worktree");
    git(
        &r.local,
        &[
            "worktree",
            "add",
            "-b",
            "tsk/test",
            worktree.to_str().unwrap(),
            "origin/main",
        ],
    );
    git(&worktree, &["commit", "--allow-empty", "-m", "task commit"]);
    let initial_local = git(&r.local, &["rev-parse", "main"]);
    git(&r.remote, &["fetch", r.local.to_str().unwrap(), "tsk/test"]);
    git(&r.remote, &["merge", "--ff-only", "FETCH_HEAD"]);
    let record = Dispatch {
        argv: vec![],
        worktree: worktree.to_string_lossy().into_owned(),
        branch: "tsk/test".into(),
        base: Some("origin/main".into()),
        base_ref: Some("refs/remotes/origin/main".into()),
        base_commit: Some(initial_local.clone()),
        base_remote: Some("origin".into()),
        host: tsk_tui::domain::AgentHost::Herdr,
        session: "not-used".into(),
        at: std::time::SystemTime::now(),
        cleaned: false,
        env: None,
        operation_id: None,
    };
    let mut host = r.host();
    let inspection = host
        .inspect_cleanup(&r.local, &record, HostKind::Standalone)
        .unwrap();
    assert!(
        inspection.branch_merged,
        "merge is visible after fetch without pull"
    );
    assert_eq!(git(&r.local, &["rev-parse", "main"]), initial_local);
    host.remove_git_worktree(&r.local, &worktree).unwrap();
    assert_eq!(
        host.delete_merged_branch(&r.local, "tsk/test", "refs/remotes/origin/main"),
        Ok(BranchDeletion::Removed)
    );

    git(
        &r.local,
        &[
            "worktree",
            "add",
            "-b",
            "tsk/squash",
            worktree.to_str().unwrap(),
            "origin/main",
        ],
    );
    git(
        &worktree,
        &["commit", "--allow-empty", "-m", "squashed work"],
    );
    git(
        &r.remote,
        &["commit", "--allow-empty", "-m", "squash merge"],
    );
    let record = Dispatch {
        branch: "tsk/squash".into(),
        ..record
    };
    assert!(
        !host
            .inspect_cleanup(&r.local, &record, HostKind::Standalone)
            .unwrap()
            .branch_merged
    );
}

#[test]
fn cleanup_retains_a_branch_advanced_after_inspection() {
    use tsk_tui::dispatch::{BranchDeletion, BranchRetentionReason, DispatchHost};
    let r = repo();
    git(&r.local, &["branch", "tsk/race", "origin/main"]);
    // The old tip is merged. A concurrent worker then advances the branch before
    // cleanup deletes it, the final ancestry check must reject that new tip.
    git(&r.local, &["checkout", "tsk/race"]);
    git(
        &r.local,
        &["commit", "--allow-empty", "-m", "unmerged late commit"],
    );
    let new_tip = git(&r.local, &["rev-parse", "HEAD"]);
    git(&r.local, &["checkout", "main"]);
    assert_eq!(
        r.host()
            .delete_merged_branch(&r.local, "tsk/race", "refs/remotes/origin/main"),
        Ok(BranchDeletion::Kept(
            BranchRetentionReason::LatestTipNotMerged
        ))
    );
    assert_eq!(git(&r.local, &["rev-parse", "tsk/race"]), new_tip);
}

#[cfg(unix)]
#[test]
fn fetch_timeout_is_bounded_and_returns_cached_base() {
    // Debug uses a shortened thread-local fetch deadline; git_base unit tests pin the 5s default.
    let (min_wait, max_wait, _timeout) = if cfg!(debug_assertions) {
        (
            std::time::Duration::from_millis(1200),
            std::time::Duration::from_millis(4500),
            Some(fetch_deadline_guard(std::time::Duration::from_millis(1500))),
        )
    } else {
        exact_fetch_deadline_on_this_thread();
        (
            std::time::Duration::from_secs(4),
            std::time::Duration::from_secs(8),
            None,
        )
    };
    let r = repo();
    let upload = r.root.join("slow-upload");
    stub::write_stub(&upload, "#!/bin/sh\nsleep 30\n", 0o700);
    git(
        &r.local,
        &[
            "config",
            "remote.origin.uploadpack",
            upload.to_str().unwrap(),
        ],
    );
    let started = std::time::Instant::now();
    let base = resolve(&r.local, None).unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed >= min_wait && elapsed < max_wait,
        "expected fetch timeout within {min_wait:?}..{max_wait:?}, got {elapsed:?}"
    );
    assert_eq!(base.reference, "origin/main");
    assert!(base.warning.unwrap().contains("timed out"));
}

#[test]
fn no_origin_default_ref_refuses_instead_of_using_head() {
    let r = repo();
    // Point origin at an uncreated path inside this fixture so the fetch cannot re-discover
    // origin/HEAD, then drop origin/HEAD while keeping the remote configured: remote-backed
    // repos never fall back to HEAD.
    let missing = r.root.join("missing-origin.git");
    git(
        &r.local,
        &["remote", "set-url", "origin", missing.to_str().unwrap()],
    );
    git(
        &r.local,
        &["symbolic-ref", "--delete", "refs/remotes/origin/HEAD"],
    );
    assert!(resolve(&r.local, None).is_err());

    // A repository with only a non-origin remote still refuses instead of using HEAD.
    git(&r.local, &["remote", "rename", "origin", "upstream"]);
    assert!(resolve(&r.local, None).is_err());
}

#[test]
fn remote_less_repo_resolves_checked_out_head_and_ignores_local_origin_dir() {
    let r = repo();
    git(&r.local, &["remote", "remove", "origin"]);
    let _ = std::fs::remove_file(r.local.join(".git").join("FETCH_HEAD"));
    git(&r.local, &["checkout", "-q", "-b", "trunk"]);
    // A committed git repository named `origin` inside the working tree must never be fetched
    // as if it were a configured remote. If `git fetch origin` ran, Git would write FETCH_HEAD.
    let decoy = r.local.join("origin");
    std::fs::create_dir_all(&decoy).unwrap();
    git(&decoy, &["init", "-q", "-b", "decoy"]);
    git(&decoy, &["config", "user.email", "test@example.com"]);
    git(&decoy, &["config", "user.name", "test"]);
    git(&decoy, &["commit", "-q", "--allow-empty", "-m", "decoy"]);

    let resolved = resolve(&r.local, None).unwrap();
    assert_eq!(resolved.reference, "trunk");
    assert_eq!(resolved.full_ref, "refs/heads/trunk");
    assert_eq!(resolved.remote, None);
    assert_eq!(resolved.warning, None);
    assert!(
        !r.local.join(".git").join("FETCH_HEAD").exists(),
        "local ./origin directory must never be fetched"
    );

    let model = tsk_tui::ui::BoardModel::from_tasks(Vec::new(), None);
    await_default_name(&model, &r.local, "trunk");

    // Detached HEAD in a remote-less repository keeps the refusal.
    git(&r.local, &["checkout", "--detach", "-q", "HEAD"]);
    assert!(resolve(&r.local, None).is_err());
}

#[test]
fn global_origin_config_is_not_fetched_for_remote_less_repo() {
    const CHILD_ENV: &str = "TSK_GIT_BASE_GLOBAL_ORIGIN_CHILD";
    if let Some(repo_dir) = std::env::var_os(CHILD_ENV) {
        stretch_default_deadlines_for_tests();
        let repo = PathBuf::from(repo_dir);
        let resolved = resolve(&repo, None).expect("remote-less repo resolves local HEAD");
        assert_eq!(resolved.reference, "trunk");
        assert_eq!(resolved.full_ref, "refs/heads/trunk");
        assert_eq!(resolved.remote, None);
        assert_eq!(resolved.warning, None);
        assert!(
            !repo.join(".git").join("FETCH_HEAD").exists(),
            "global origin remote must never be fetched for a local-only repository"
        );
        return;
    }

    let r = repo();
    git(&r.local, &["remote", "remove", "origin"]);
    let _ = std::fs::remove_file(r.local.join(".git").join("FETCH_HEAD"));
    git(&r.local, &["checkout", "-q", "-b", "trunk"]);

    // Configure an unrelated reachable `origin` in GIT_CONFIG_GLOBAL with a tracking refspec.
    let global_origin = r.root.join("global-origin");
    std::fs::create_dir_all(&global_origin).unwrap();
    git(&global_origin, &["init", "-q", "-b", "foreign"]);
    git(
        &global_origin,
        &["config", "user.email", "test@example.com"],
    );
    git(&global_origin, &["config", "user.name", "test"]);
    git(
        &global_origin,
        &["commit", "-q", "--allow-empty", "-m", "foreign"],
    );
    let global_cfg = r.root.join("global.gitconfig");
    let url = global_origin.to_string_lossy().replace('\\', "/");
    std::fs::write(
        &global_cfg,
        format!(
            "[remote \"origin\"]\n\turl = {url}\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n"
        ),
    )
    .unwrap();

    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "git_base::global_origin_config_is_not_fetched_for_remote_less_repo",
            "--nocapture",
        ])
        .env(CHILD_ENV, &r.local)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", &global_cfg)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn quick_add_tokens_lift_base_and_validate_it_in_the_effective_task_repo() {
    use tsk_tui::capture::lift_quick_add_tokens;
    let here = tsk_tui::linked_branches::LinkedBranches::default();
    use tsk_tui::domain::{DomainState, TaskScope};
    let r = repo();
    git(&r.local, &["branch", "release"]);
    let scope = TaskScope::Project {
        path: r.local.to_string_lossy().into_owned(),
    };
    let state = DomainState::new();
    let lifted = lift_quick_add_tokens(
        "Ship it !b release !t Launch",
        &state,
        None,
        &scope,
        &[],
        &here,
    )
    .unwrap();
    assert_eq!(lifted.title, "Ship it");
    assert_eq!(lifted.thread.as_deref(), Some("launch"));
    assert_eq!(lifted.base.as_deref(), Some("release"));
    let error = lift_quick_add_tokens("Do not save !b missing", &state, None, &scope, &[], &here)
        .unwrap_err();
    assert!(error.contains("missing"));
}

fn await_default_name(model: &tsk_tui::ui::BoardModel, repo: &Path, expected: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let actual = model.default_branch_name(repo);
        if actual == expected {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "cached {actual}, expected {expected}"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn footer_default_cache_refreshes_after_dispatch_updates_origin_head() {
    use tsk_tui::domain::{Dispatch, DomainState, ProvenanceOrigin, TaskScope};
    use tsk_tui::ui::BoardModel;
    let r = repo();
    let mut domain = DomainState::new();
    let id = domain
        .create(
            "cache",
            None,
            TaskScope::Project {
                path: r.local.to_string_lossy().into_owned(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .unwrap();
    let mut model = BoardModel::from_domain(&domain, Some(r.local.clone()));
    await_default_name(&model, &r.local, "main");
    git(&r.remote, &["checkout", "-b", "dispatch"]);
    let base = resolve(&r.local, None).unwrap();
    assert_eq!(base.reference, "origin/dispatch");
    assert_eq!(default_branch_name(&r.local).as_deref(), Some("dispatch"));
    domain
        .record_dispatch(
            id,
            Dispatch {
                argv: vec![],
                worktree: r.root.join("not-opened").to_string_lossy().into_owned(),
                branch: "tsk/cache".into(),
                base: Some(base.reference),
                base_ref: Some(base.full_ref),
                base_commit: base.commit,
                base_remote: base.remote,
                host: tsk_tui::domain::AgentHost::Herdr,
                session: "not-opened".into(),
                at: std::time::SystemTime::now(),
                cleaned: false,
                env: None,
                operation_id: None,
            },
        )
        .unwrap();
    model.sync_from_domain(&domain);
    await_default_name(&model, &r.local, "dispatch");
}

#[test]
fn footer_default_cache_eventually_refreshes_external_metadata_without_a_task_change() {
    let r = repo();
    let model = tsk_tui::ui::BoardModel::from_tasks(vec![], None);
    await_default_name(&model, &r.local, "main");
    git(&r.remote, &["branch", "other-default"]);
    git(&r.local, &["fetch", "origin"]);
    git(
        &r.local,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/other-default",
        ],
    );
    await_default_name(&model, &r.local, "other-default");
}

#[test]
fn local_upstream_dot_keeps_the_selected_local_tip() {
    let r = repo();
    git(&r.local, &["branch", "--track", "feature", "main"]);
    git(&r.local, &["checkout", "feature"]);
    git(
        &r.local,
        &["commit", "--allow-empty", "-m", "local feature work"],
    );
    let expected = git(&r.local, &["rev-parse", "HEAD"]);
    let base = resolve(&r.local, Some("feature")).unwrap();
    assert_eq!(base.reference, "feature");
    assert_eq!(base.full_ref, "refs/heads/feature");
    assert_eq!(base.commit.as_deref(), Some(expected.as_str()));
    assert_eq!(base.remote, None);
}

#[test]
fn explicit_remote_base_fetches_a_newly_pushed_branch_before_validation() {
    let r = repo();
    git(&r.remote, &["checkout", "-b", "new-release"]);
    git(&r.remote, &["commit", "--allow-empty", "-m", "new release"]);
    assert!(validate_branch(&r.local, "origin/new-release").is_err());
    let base = resolve(&r.local, Some("origin/new-release")).unwrap();
    assert_eq!(base.reference, "origin/new-release");
    assert_eq!(base.full_ref, "refs/remotes/origin/new-release");
    assert_eq!(base.remote.as_deref(), Some("origin"));
    assert_eq!(base.commit.unwrap(), git(&r.remote, &["rev-parse", "HEAD"]));
}

#[cfg(unix)]
#[test]
fn local_git_queries_are_bounded_and_kill_output_holding_children() {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    // Mutate PATH only in a dedicated subprocess, never the shared harness.
    if let Ok(root) = std::env::var("TSK_GIT_BASE_TIMEOUT_CHILD") {
        let path = Path::new(&root);
        // The saturation probe exits on its own once both pipes drain, so its deadline only
        // has to outlast a loaded machine; a capture that deadlocked would still hit it. The
        // local metadata calls below keep the production 250ms deadline.
        let captured =
            git_process_output_timeout(path, &["capture-output"], Duration::from_secs(30)).unwrap();
        assert!(!captured.status.success());
        assert_eq!(captured.stdout.len(), 256 * 1024);
        assert_eq!(captured.stderr.len(), 256 * 1024);
        for query in 0..6 {
            let started = Instant::now();
            match query {
                0 => assert_eq!(default_branch_name(path), None),
                1 => assert!(validate_branch(path, "main").is_err()),
                2 => assert!(validate_branch(path, "origin/main").is_err()),
                3 => assert_eq!(remote_for_ref(path, "origin/main"), None),
                4 => assert!(list_cached_branches(path).is_err()),
                _ => assert!(resolve(path, None).is_err()),
            }
            // Under the 5 s network deadline, so a query wrongly bounded by fetch fails, yet
            // over 12x the 250 ms local one for a loaded machine.
            assert!(
                started.elapsed() < Duration::from_secs(3),
                "query {query} stalled"
            );
        }
        return;
    }
    let r = repo();
    let fake = r.root.join("git");
    let escaped_root = r.root.to_string_lossy().replace('\'', "'\\''");
    stub::write_stub(&fake, format!("#!/bin/sh\ncase \"$3:$4\" in fetch:*|remote:set-head) exit 0;; capture-output:*) dd if=/dev/zero bs=262144 count=1 2>/dev/null; dd if=/dev/zero bs=262144 count=1 1>&2 2>/dev/null; exit 7;; esac\nsleep 30 &\necho $! >> '{escaped_root}/pids'\n# More than a pipe buffer on both streams, then hold them open.\ndd if=/dev/zero bs=262144 count=1 2>/dev/null\ndd if=/dev/zero bs=262144 count=1 1>&2 2>/dev/null\nsleep 30\n"), 0o700);
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "git_base::local_git_queries_are_bounded_and_kill_output_holding_children",
            "--nocapture",
        ])
        .env("TSK_GIT_BASE_TIMEOUT_CHILD", &r.root)
        .env("PATH", format!("{}:/usr/bin:/bin", r.root.display()))
        .stdin(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() > Duration::from_secs(120) {
            // SAFETY: the child was launched into its own process group.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.wait();
            panic!("local Git query exceeded its deadline");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success());
    // Each timed-out query's stub left a 30 s background sleeper in its process group. The
    // group kill must have reaped it: poll its pid rather than wait for a delayed write, so
    // the check does not depend on how late the kill lands. A killed orphan stays a zombie
    // until launchd or init reaps it, hence the short grace.
    let pids: Vec<i32> = std::fs::read_to_string(r.root.join("pids"))
        .expect("the stub never ran")
        .lines()
        .map(|line| line.parse().unwrap())
        .collect();
    assert!(
        pids.len() >= 6,
        "only {} queries reached the stub",
        pids.len()
    );
    let gone = |pid: i32| {
        // SAFETY: signal 0 only probes whether the pid exists.
        let probe = unsafe { libc::kill(pid, 0) };
        probe == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    };
    let waited = Instant::now();
    while !pids.iter().all(|&pid| gone(pid)) && waited.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let escaped: Vec<i32> = pids.into_iter().filter(|&pid| !gone(pid)).collect();
    for &pid in &escaped {
        // SAFETY: each pid is a stub's sleeper that outlived its query.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }
    assert!(
        escaped.is_empty(),
        "Git descendants escaped timeout cancellation: {escaped:?}"
    );
}

/// The exact namespace is what cleanup uses later; a remote added under the same prefix
/// afterwards is covered end to end by `cleanup_keeps_exact_local_namespace_after_adding_same_named_remote`.
#[test]
fn a_slash_named_local_base_records_its_heads_namespace() {
    let r = repo();
    git(&r.local, &["branch", "integration/main"]);
    let base = resolve(&r.local, Some("integration/main")).unwrap();
    assert_eq!(base.reference, "integration/main");
    assert_eq!(base.full_ref, "refs/heads/integration/main");
}

#[test]
fn fresh_validation_fetches_remote_but_board_validation_is_local_only() {
    let r = repo();
    git(&r.remote, &["branch", "fresh-validation"]);
    assert!(validate_branch(&r.local, "origin/fresh-validation").is_err());
    assert!(git(
        &r.local,
        &["for-each-ref", "refs/remotes/origin/fresh-validation"]
    )
    .is_empty());
    validate_branch_fresh(&r.local, "origin/fresh-validation").unwrap();
    validate_branch(&r.local, "origin/fresh-validation").unwrap();
}

#[test]
fn dispatch_exact_base_ref_is_optional_and_round_trips() {
    use tsk_tui::domain::{Dispatch, STORE_FORMAT_VERSION};
    let r = repo();
    let old = serde_json::json!({
        "argv": [], "worktree": r.local, "branch": "tsk/test", "base": "integration/main",
        "herdr_workspace_id": "unused", "at": [0, 0]
    });
    let mut dispatch: Dispatch = serde_json::from_value(old).unwrap();
    assert_eq!(STORE_FORMAT_VERSION, 10);
    assert_eq!(dispatch.base_ref, None);
    assert!(serde_json::to_value(&dispatch)
        .unwrap()
        .get("base_ref")
        .is_none());
    dispatch.base_ref = Some("refs/heads/integration/main".into());
    let loaded: Dispatch =
        serde_json::from_value(serde_json::to_value(&dispatch).unwrap()).unwrap();
    assert_eq!(loaded.base_ref, dispatch.base_ref);
}

#[test]
fn fetch_window_reuses_a_fetch_from_the_last_minute() {
    let r = repo();
    assert!(!fetch_is_fresh(&r.local, "origin"));
    assert_eq!(
        fetch_remote_outcome(&r.local, "origin"),
        Ok(FetchOutcome::Fetched)
    );
    assert!(fetch_is_fresh(&r.local, "origin"));
    git(&r.remote, &["branch", "pushed-after-fetch"]);
    assert_eq!(
        fetch_remote_outcome(&r.local, "origin"),
        Ok(FetchOutcome::Reused)
    );
    assert!(!list_cached_branches(&r.local)
        .unwrap()
        .contains(&"origin/pushed-after-fetch".to_string()));
    // A repository without the remote never waits on a fetch it cannot run.
    assert!(fetch_is_fresh(&r.local, "upstream"));
}

#[cfg(unix)]
#[test]
fn cleanup_confirmed_during_a_background_check_waits_for_that_one_fetch() {
    use tsk_tui::dispatch::DispatchHost;
    use tsk_tui::domain::Dispatch;
    let r = repo();
    let worktree = r.root.join("checking-worktree");
    git(
        &r.local,
        &[
            "worktree",
            "add",
            "-b",
            "tsk/checking",
            worktree.to_str().unwrap(),
            "origin/main",
        ],
    );
    let counter = r.root.join("upload-count");
    let upload = r.root.join("counted-upload");
    stub::write_stub(
        &upload,
        format!(
            "#!/bin/sh\nprintf 'fetch\\n' >> '{}'\nsleep 1\nexit 1\n",
            counter.display()
        ),
        0o700,
    );
    git(
        &r.local,
        &[
            "config",
            "remote.origin.uploadpack",
            upload.to_str().unwrap(),
        ],
    );
    let record = Dispatch {
        argv: vec![],
        worktree: worktree.to_string_lossy().into_owned(),
        branch: "tsk/checking".into(),
        base: Some("origin/main".into()),
        base_ref: Some("refs/remotes/origin/main".into()),
        base_commit: None,
        base_remote: Some("origin".into()),
        host: tsk_tui::domain::AgentHost::Herdr,
        session: "not-used".into(),
        at: std::time::SystemTime::now(),
        cleaned: false,
        env: None,
        operation_id: None,
    };
    let mut host = r.host();
    let cached = host
        .inspect_cleanup_cached(&r.local, &record, HostKind::Standalone)
        .unwrap();
    assert!(cached.branch_merged && cached.warning.is_none());
    assert!(!counter.exists(), "cached inspection never fetches");
    let check = host
        .begin_merge_check(&r.local, &record)
        .expect("background check starts");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !counter.exists() {
        assert!(std::time::Instant::now() < deadline, "fetch did not start");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // `y` arrives mid-fetch: its inspection waits for that fetch and shares its failure.
    let confirmed = host
        .inspect_cleanup(&r.local, &record, HostKind::Standalone)
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().lines().count(),
        1
    );
    assert!(confirmed
        .warning
        .unwrap()
        .contains("merged status not confirmed"));
    assert_eq!(confirmed.unreachable_remote.as_deref(), Some("origin"));
    let verdict = loop {
        if let Some(verdict) = check.take() {
            break verdict;
        }
        assert!(std::time::Instant::now() < deadline, "check did not land");
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    // The refs on disk still read as merged, but nothing fetched could confirm it.
    assert!(verdict.branch_merged && verdict.confirmed);
    assert_eq!(verdict.unreachable_remote.as_deref(), Some("origin"));
    assert!(verdict.warning.unwrap().contains("fetch failed"));
}

#[test]
fn a_picker_fetch_refreshes_the_remote_default_for_a_reused_dispatch() {
    let r = repo();
    git(&r.remote, &["branch", "trunk"]);
    git(&r.remote, &["symbolic-ref", "HEAD", "refs/heads/trunk"]);
    // Picker-style fetch fills the window; the default dispatch then reuses it.
    fetch_remote(&r.local, "origin").unwrap();
    let base = resolve(&r.local, None).unwrap();
    assert_eq!(base.reference, "origin/trunk");
    assert_eq!(base.warning, None);
}

#[test]
fn a_branch_pushed_inside_the_window_still_resolves_by_name() {
    let r = repo();
    assert_eq!(
        fetch_remote_outcome(&r.local, "origin"),
        Ok(FetchOutcome::Fetched)
    );
    git(&r.remote, &["branch", "new-release"]);
    let base = resolve(&r.local, Some("origin/new-release")).unwrap();
    assert_eq!(base.reference, "origin/new-release");
    assert!(validate_branch_fresh(&r.local, "origin/new-release").is_ok());
}

#[test]
fn a_background_merge_check_sees_a_remote_merge_the_cached_refs_miss() {
    use tsk_tui::dispatch::DispatchHost;
    use tsk_tui::domain::Dispatch;
    let r = repo();
    let worktree = r.root.join("merged-remotely");
    git(
        &r.local,
        &[
            "worktree",
            "add",
            "-b",
            "tsk/remote-merge",
            worktree.to_str().unwrap(),
            "origin/main",
        ],
    );
    git(&worktree, &["commit", "--allow-empty", "-m", "task commit"]);
    git(
        &r.remote,
        &["fetch", r.local.to_str().unwrap(), "tsk/remote-merge"],
    );
    git(&r.remote, &["merge", "--ff-only", "FETCH_HEAD"]);
    let record = Dispatch {
        argv: vec![],
        worktree: worktree.to_string_lossy().into_owned(),
        branch: "tsk/remote-merge".into(),
        base: Some("origin/main".into()),
        base_ref: Some("refs/remotes/origin/main".into()),
        base_commit: None,
        base_remote: Some("origin".into()),
        host: tsk_tui::domain::AgentHost::Herdr,
        session: "not-used".into(),
        at: std::time::SystemTime::now(),
        cleaned: false,
        env: None,
        operation_id: None,
    };
    let mut host = r.host();
    assert!(
        !host
            .inspect_cleanup_cached(&r.local, &record, HostKind::Standalone)
            .unwrap()
            .branch_merged,
        "the cached refs predate the remote merge"
    );
    let check = host.begin_merge_check(&r.local, &record).expect("check");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let verdict = loop {
        if let Some(verdict) = check.take() {
            break verdict;
        }
        assert!(std::time::Instant::now() < deadline, "check did not land");
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    assert!(verdict.branch_merged && verdict.base_available);
    assert_eq!(verdict.warning, None);
    assert_eq!(verdict.unreachable_remote, None);
}

#[cfg(unix)]
#[test]
fn two_tsk_processes_on_one_state_dir_share_one_fetch() {
    let r = repo();
    let counter = r.root.join("upload-count");
    let upload = r.root.join("counted-upload");
    stub::write_stub(
        &upload,
        format!(
            "#!/bin/sh\nprintf 'fetch\\n' >> '{}'\nexec git-upload-pack \"$@\"\n",
            counter.display()
        ),
        0o700,
    );
    git(
        &r.local,
        &[
            "config",
            "remote.origin.uploadpack",
            upload.to_str().unwrap(),
        ],
    );
    let state = r.root.join("state");
    let calls_per_fetch = crate::lock_probe::upload_pack_calls_per_fetch(&r.local);
    for (index, title) in ["first", "second"].iter().enumerate() {
        let output = Command::new(env!("CARGO_BIN_EXE_tsk"))
            .args(["add", "--state-dir"])
            .arg(&state)
            .arg("-p")
            .arg(&r.local)
            .args(["-t", title, "--base", "origin/main"])
            .env("TSK_NO_UPDATE_CHECK", "1")
            .env(STRETCH_DEADLINES_ENV, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let observed = std::fs::read_to_string(&counter).unwrap().lines().count();
        assert_eq!(
            observed,
            calls_per_fetch,
            "process {} must perform exactly one shared fetch ({calls_per_fetch} upload-pack call(s))",
            index + 1
        );
    }
    assert!(state.join("fetch-stamps.json").exists());
}

#[cfg(unix)]
#[test]
fn inherited_git_config_entries_survive_the_remote_default_refresh() {
    let r = repo();
    git(&r.remote, &["branch", "trunk"]);
    git(&r.remote, &["symbolic-ref", "HEAD", "refs/heads/trunk"]);
    let counter = r.root.join("inherited-upload-count");
    let upload = r.root.join("inherited-upload");
    stub::write_stub(
        &upload,
        format!(
            "#!/bin/sh\nprintf 'fetch\\n' >> '{}'\nexec git-upload-pack \"$@\"\n",
            counter.display()
        ),
        0o700,
    );
    let state = r.root.join("state");
    // The caller's own entry 0 routes upload-pack; tsk must append, not overwrite it.
    let output = Command::new(env!("CARGO_BIN_EXE_tsk"))
        .args(["add", "--state-dir"])
        .arg(&state)
        .arg("-p")
        .arg(&r.local)
        .args(["-t", "inherited", "--base", "origin/main"])
        .env("TSK_NO_UPDATE_CHECK", "1")
        .env(STRETCH_DEADLINES_ENV, "1")
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "remote.origin.uploadpack")
        .env("GIT_CONFIG_VALUE_0", &upload)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        std::fs::read_to_string(&counter).is_ok_and(|text| text.lines().count() >= 1),
        "the inherited config entry was honoured"
    );
    assert_eq!(
        git(&r.local, &["symbolic-ref", "refs/remotes/origin/HEAD"]),
        "refs/remotes/origin/trunk",
        "and the remote default was refreshed alongside it"
    );
}

/// A `tsk` an agent runs from a Git hook inherits the hook's repository. The project the task
/// names decides which branches exist, not that one.
#[test]
fn a_base_is_checked_in_its_project_from_inside_another_repositorys_hook() {
    let project = repo();
    let hook = repo();
    git(&project.local, &["branch", "only-here"]);
    git(&hook.local, &["branch", "only-in-the-hook"]);
    let state = project.root.join("state");
    let add = |title: &str, base: &str| {
        Command::new(env!("CARGO_BIN_EXE_tsk"))
            .args(["add", "-t", title, "--base", base, "-p"])
            .arg(&project.local)
            .arg("--state-dir")
            .arg(&state)
            .current_dir(&hook.local)
            .env("GIT_DIR", hook.local.join(".git"))
            .env("GIT_WORK_TREE", &hook.local)
            .env(STRETCH_DEADLINES_ENV, "1")
            .env("TSK_NO_UPDATE_CHECK", "1")
            .stdin(std::process::Stdio::null())
            .output()
            .expect("run tsk")
    };
    let found = add("found", "only-here");
    assert!(
        found.status.success(),
        "{}",
        String::from_utf8_lossy(&found.stderr)
    );
    let refused = add("refused", "only-in-the-hook");
    assert_eq!(refused.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("unknown-base"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
}

/// Its key is no path. Its branches are those of its checkout on this machine, and without one
/// nothing here knows them.
#[test]
fn the_branches_of_a_neutral_project_are_those_of_its_checkout_here() {
    use tsk_tui::dispatch::exec::BaseChecks;
    use tsk_tui::domain::{DomainState, EnvId, TaskScope};
    use tsk_tui::linked_branches::LinkedBranches;
    use tsk_tui::ui::BoardModel;
    let r = repo();
    let mut state = DomainState::new();
    let key = state.add_neutral_project("App").unwrap();
    let scope = TaskScope::Project { path: key.clone() };
    let mut cli = BaseChecks::default();
    let board = LinkedBranches::default();
    let nowhere = "its branches are not known here";
    let refused = cli.check(&state, &scope, None, "main").unwrap_err();
    assert!(refused.contains(nowhere), "{refused}");
    let refused = board.check(&state, &scope, None, "main").unwrap_err();
    assert!(refused.contains(nowhere), "{refused}");
    let model = BoardModel::from_domain(&state, None);
    assert_eq!(model.default_branch_name(Path::new(&key)), "default");

    let local = r.local.to_string_lossy().into_owned();
    state.add_checkout(&key, None, &local).unwrap();
    git(&r.remote, &["branch", "pushed-later"]);
    let pushed = "origin/pushed-later";
    assert!(board.check(&state, &scope, None, pushed).is_err());
    cli.prepare(&state, &scope, None, pushed);
    cli.check(&state, &scope, None, pushed).expect("refreshed");
    board.check(&state, &scope, None, "main").unwrap();
    assert!(board.check(&state, &scope, None, "missing").is_err());
    let model = BoardModel::from_domain(&state, None);
    await_default_name(&model, Path::new(&key), "main");

    // Only on another machine: that path is another directory here.
    let mut state = DomainState::new();
    let vps = EnvId::parse("vps-1").unwrap();
    state.register_environment(&vps, "vps").unwrap();
    let key = state.add_neutral_project("App").unwrap();
    state.add_checkout(&key, Some(&vps), &local).unwrap();
    let model = BoardModel::from_domain(&state, None);
    assert_eq!(model.default_branch_name(Path::new(&key)), "default");
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(model.default_branch_name(Path::new(&key)), "default");
}
