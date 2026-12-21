//! Dispatch branch/label truncation, Unicode, taken-branch checks, and worktree root tests.

use std::fs;
use std::process::Command;
use std::sync::atomic::Ordering;

use super::super::host::herdr_worktree_directory;
use super::super::naming::cut_title;
use super::super::system::git::system_branch_taken;
use super::super::*;
use super::kit::*;

fn names(title: &str) -> (String, String) {
    let names = DispatchNames::new(7, title);
    (names.branch(7, 1), names.label)
}

#[test]
fn dispatch_names_keep_short_titles_whole() {
    assert_eq!(
        names("  Hello, WORLD!! "),
        ("tsk/t7-hello-world".into(), "T7 Hello, WORLD!!".into())
    );
}

#[test]
fn dispatch_names_cut_long_titles_at_a_word_boundary_within_30() {
    assert_eq!(
        names("up/down is reveresd in project selector"),
        (
            "tsk/t7-up-down-is-reveresd-in-project".into(),
            "T7 up/down is reveresd in project…".into()
        )
    );
    assert_eq!(
        names("Shorter dispatch branch, worktree, and workspace names"),
        (
            "tsk/t7-shorter-dispatch-branch".into(),
            "T7 Shorter dispatch branch…".into()
        )
    );
}

#[test]
fn dispatch_names_split_words_on_every_separator_not_only_whitespace() {
    assert_eq!(
        names("fix parser/lexer_tokenizer_overflow bug"),
        (
            "tsk/t7-fix-parser-lexer-tokenizer".into(),
            "T7 fix parser/lexer_tokenizer…".into()
        )
    );
}

#[test]
fn dispatch_names_keep_a_slug_of_exactly_30_without_ellipsis() {
    let thirty = "abcdefghij abcdefghi abcdefghi";
    assert_eq!(cut_title(thirty).0.chars().count(), 30);
    assert_eq!(
        names(thirty),
        (
            "tsk/t7-abcdefghij-abcdefghi-abcdefghi".into(),
            "T7 abcdefghij abcdefghi abcdefghi".into()
        )
    );
    assert_eq!(names(&format!("{thirty} x")).1, format!("T7 {thirty}…"));
}

#[test]
fn dispatch_names_let_symbol_only_tokens_cost_nothing() {
    assert_eq!(
        names("abcdefghij abcdefghi abcdefghi 🚀"),
        (
            "tsk/t7-abcdefghij-abcdefghi-abcdefghi".into(),
            "T7 abcdefghij abcdefghi abcdefghi 🚀".into()
        )
    );
    assert_eq!(
        names("Bump deps (serde, tokio, clap) — CI"),
        (
            "tsk/t7-bump-deps-serde-tokio-clap-ci".into(),
            "T7 Bump deps (serde, tokio, clap) — CI".into()
        )
    );
    let rockets = "🚀".repeat(31);
    assert_eq!(
        names(&format!("{rockets} fix")),
        ("tsk/t7-fix".into(), format!("T7 {rockets} fix"))
    );
}

#[test]
fn dispatch_names_hard_cut_a_first_word_longer_than_30_in_slug_and_label() {
    let (branch, label) = names(&format!("{} tail", "a".repeat(40)));
    assert_eq!(branch, format!("tsk/t7-{}", "a".repeat(30)));
    assert_eq!(label, format!("T7 {}…", "a".repeat(30)));
    // The label cut lands where the slug cut does, past leading symbols.
    let (branch, label) = names(&format!("!!!{}", "a".repeat(31)));
    assert_eq!(branch, format!("tsk/t7-{}", "a".repeat(30)));
    assert_eq!(label, format!("T7 !!!{}…", "a".repeat(30)));
}

#[test]
fn dispatch_names_cut_multibyte_words_at_character_boundaries() {
    let (branch, label) = names(&"é".repeat(40));
    assert_eq!(branch, format!("tsk/t7-{}", "é".repeat(30)));
    assert_eq!(label, format!("T7 {}…", "é".repeat(30)));
    // `İ` lowercases to two characters; the cut never splits that pair.
    let (branch, label) = names(&"İ".repeat(20));
    assert_eq!(branch, format!("tsk/t7-{}", "i\u{307}".repeat(15)));
    assert_eq!(label, format!("T7 {}…", "İ".repeat(15)));
}

#[test]
fn dispatch_names_drop_the_slug_for_a_symbols_only_title() {
    assert_eq!(names("!!! ???"), ("tsk/t7".into(), "T7 !!! ???".into()));
    assert_eq!(names("🚀"), ("tsk/t7".into(), "T7 🚀".into()));
    let long = "🚀 ".repeat(40);
    assert_eq!(
        names(&long),
        ("tsk/t7".into(), format!("T7 {}", long.trim()))
    );
    assert_eq!(DispatchNames::new(7, "!!!").branch(7, 2), "tsk/t7-2");
}

#[test]
fn dispatch_names_keep_unicode_letters_and_digits() {
    assert_eq!(
        names("Café crème 🚀 launch"),
        (
            "tsk/t7-café-crème-launch".into(),
            "T7 Café crème 🚀 launch".into()
        )
    );
    assert_eq!(
        names("東京 タワー２"),
        ("tsk/t7-東京-タワー２".into(), "T7 東京 タワー２".into())
    );
    let long = "修复项目 选择器上下 方向颠倒问题 以及其他 一些很长的标题文字 还有更多内容在这里";
    let (branch, label) = names(long);
    assert_eq!(branch, "tsk/t7-修复项目-选择器上下-方向颠倒问题-以及其他");
    assert_eq!(label, "T7 修复项目 选择器上下 方向颠倒问题 以及其他…");
}

#[test]
fn system_host_treats_local_remote_and_worktree_names_as_taken() {
    let root = std::env::temp_dir().join(format!(
        "tsk-dispatch-taken-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let project = root.join("repo");
    fs::create_dir_all(&project).expect("mkdir");
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(args)
            .output()
            .expect("run git");
        assert!(output.status.success(), "{args:?}: {output:?}");
    };
    git(&["init", "-q"]);
    git(&[
        "-c",
        "user.email=t@t",
        "-c",
        "user.name=t",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "init",
    ]);
    git(&["branch", "tsk/t1-local"]);
    git(&["update-ref", "refs/remotes/origin/tsk/t2-remote", "HEAD"]);
    let worktree = root.join("tsk-t3-dir");
    git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "elsewhere",
        worktree.to_str().unwrap(),
    ]);

    // Left behind at the checkout path a dispatch would take, unregistered and branchless.
    let worktrees = root.join("state/worktrees");
    fs::create_dir_all(worktrees.join("repo/tsk-t4-leftover")).expect("mkdir");

    for (branch, taken) in [
        ("tsk/t1-local", true),
        ("tsk/t2-remote", true),
        ("tsk/t3-dir", true),
        ("tsk/t4-leftover", true),
        ("tsk/t1", false),
        ("tsk/t1-local-2", false),
        ("tsk/t4-leftover-2", false),
    ] {
        assert_eq!(
            system_branch_taken(&project, branch, Some(&worktrees)),
            Ok(taken),
            "{branch}"
        );
    }
    assert!(system_branch_taken(&root, "tsk/t1", Some(&worktrees)).is_err());

    // A Unicode branch checks out in an ASCII directory, which can collide.
    assert_eq!(
        herdr_worktree_directory("tsk/t6-café-東京-x"),
        "tsk-t6-caf-x"
    );
    fs::create_dir_all(worktrees.join("repo/tsk-t6-caf-x")).expect("mkdir");
    assert_eq!(
        system_branch_taken(&project, "tsk/t6-café-東京-x", Some(&worktrees)),
        Ok(true)
    );

    // Unicode slugs stay valid branch names.
    let branch = DispatchNames::new(5, "Café 東京 İstanbul — ünïcode").branch(5, 2);
    git(&["check-ref-format", "--branch", &branch]);
    git(&["branch", &branch]);
    assert_eq!(system_branch_taken(&project, &branch, None), Ok(true));
    fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn first_dispatch_hands_the_cut_label_and_suffixed_branch_to_herdr_and_the_agent() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    let title = "Shorter dispatch branch, worktree, and workspace names";
    state
        .edit(
            id,
            title,
            None,
            state.get(id).expect("task").scope.clone(),
            None,
        )
        .expect("retitle");
    let mut host = FakeHost {
        git: true,
        taken: vec!["tsk/t1-shorter-dispatch-branch".into()],
        ..FakeHost::default()
    };
    let result = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
        .expect("dispatch");
    let branch = "tsk/t1-shorter-dispatch-branch-2";
    assert_eq!(result.record.branch, branch);
    assert_eq!(host.created_labels, ["T1 Shorter dispatch branch…"]);
    assert!(result.record.argv.iter().any(|arg| arg == branch));
    assert!(host.launchers[0].1.contains(branch));
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn again_keeps_recorded_names_after_a_retitle_and_never_rechecks_them() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    let mut first = FakeHost {
        git: true,
        taken: vec!["tsk/t1-ship-dispatch".into()],
        ..FakeHost::default()
    };
    run_with_host(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Herdr,
        &mut first,
    )
    .expect("dispatch");
    let recorded = "tsk/t1-ship-dispatch-2";
    let scope = state.get(id).expect("task").scope.clone();
    state
        .edit(
            id,
            "A much longer title that the slug has to cut",
            None,
            scope,
            None,
        )
        .expect("retitle");
    // Any name probe on a relaunch would fail it: the recorded branch is reused as-is.
    let probe_fails = || FakeHost {
        git: true,
        fail_taken: Some("name probe must not run on --again".into()),
        ..FakeHost::default()
    };

    let mut live = probe_fails();
    let result = run_with_host(&mut state, id, &profiles, true, HostKind::Herdr, &mut live)
        .expect("again live");
    assert_eq!(result.record.branch, recorded);
    assert_eq!(live.creates, 0);

    let mut clean = FakeHost {
        cleanup: Some(CleanupInspection {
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
        }),
        ..FakeHost::default()
    };
    clean_with_host(&mut state, id, HostKind::Herdr, &mut clean).expect("clean");
    let mut recreate = probe_fails();
    recreate.taken = vec![recorded.into()];
    let result = run_with_host(
        &mut state,
        id,
        &profiles,
        true,
        HostKind::Herdr,
        &mut recreate,
    )
    .expect("again cleaned");
    assert_eq!(result.record.branch, recorded);
    assert_eq!(
        recreate.created_labels,
        ["T1 A much longer title that the…"]
    );
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn first_dispatch_appends_a_suffix_past_taken_branch_names() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    let mut host = FakeHost {
        git: true,
        taken: vec![
            "tsk/t1-ship-dispatch".into(),
            "tsk/t1-ship-dispatch-2".into(),
        ],
        ..FakeHost::default()
    };
    let result = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
        .expect("dispatch");
    assert_eq!(result.record.branch, "tsk/t1-ship-dispatch-3");
    assert_eq!(host.created_labels, ["T1 Ship Dispatch!!!"]);

    let (mut state, id) = task();
    let mut host = FakeHost {
        git: true,
        fail_taken: Some("git timed out".into()),
        ..FakeHost::default()
    };
    let error = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
        .expect_err("unanswered name check refuses");
    assert!(matches!(error, DispatchError::Host(_)), "{error}");
    assert_eq!(host.creates, 0);
    assert!(state.get(id).expect("task").dispatch.is_none());
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn a_bad_worktree_root_refuses_as_agent_config_before_anything_is_created() {
    let (path, profiles) = profiles();
    let bad_root = || FakeHost {
        git: true,
        fail_root: Some("config.toml: [dispatch] worktrees must be a string".into()),
        ..FakeHost::default()
    };
    let refused = |error: &DispatchError| {
        matches!(error, DispatchError::AgentConfig(reason)
            if reason == "config.toml: [dispatch] worktrees must be a string")
    };

    // A first dispatch.
    let (mut state, id) = task();
    let before = serde_json::to_string(&state).expect("state");
    let mut host = bad_root();
    let error = run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host)
        .expect_err("bad root refuses");
    assert!(refused(&error), "{error}");
    assert_eq!(host.creates, 0);
    assert!(host.runs.is_empty() && host.launchers.is_empty());
    assert_eq!(serde_json::to_string(&state).expect("state"), before);

    // The preview.
    let error = preview_prompt(&state, id, &profiles, None, &mut bad_root())
        .expect_err("bad root refuses the preview");
    assert!(refused(&error), "{error}");

    // A relaunch after cleanup recreates the worktree, so it refuses too.
    let mut host = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    run_with_host(&mut state, id, &profiles, false, HostKind::Herdr, &mut host).expect("dispatch");
    let mut clean = FakeHost {
        cleanup: Some(CleanupInspection {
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
        }),
        ..FakeHost::default()
    };
    clean_with_host(&mut state, id, HostKind::Herdr, &mut clean).expect("clean");
    let cleaned = serde_json::to_string(&state).expect("state");
    let mut host = bad_root();
    let error = run_with_host(&mut state, id, &profiles, true, HostKind::Herdr, &mut host)
        .expect_err("bad root refuses the recreate");
    assert!(refused(&error), "{error}");
    assert_eq!(host.creates, 0);
    assert!(host.runs.is_empty() && host.launchers.is_empty());
    assert_eq!(serde_json::to_string(&state).expect("state"), cleaned);
    fs::remove_dir_all(path).expect("cleanup");
}
