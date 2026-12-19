//! Relaunch reuse, answered block closing, and cleaned dispatch-again tests.

use std::fs;

use crate::domain::HumanStatus;

use super::super::*;
use super::kit::*;

#[test]
fn already_dispatched_refuses_and_again_reuses_workspace_without_creating() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    let mut first_host = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    run_with_host(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Herdr,
        &mut first_host,
    )
    .expect("first");
    let before = state.clone();
    let mut refused_host = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    assert_eq!(
        run_with_host(
            &mut state,
            id,
            &profiles,
            false,
            HostKind::Herdr,
            &mut refused_host
        ),
        Err(DispatchError::AlreadyDispatched("/tmp/worktree".into()))
    );
    assert_eq!(
        serde_json::to_value(&state).expect("state json"),
        serde_json::to_value(&before).expect("before json")
    );

    let mut again_host = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    run_with_host(
        &mut state,
        id,
        &profiles,
        true,
        HostKind::Herdr,
        &mut again_host,
    )
    .expect("again");
    assert_eq!(again_host.creates, 0);
    assert_eq!(again_host.roots, 1);
    assert_eq!(again_host.runs.len(), 1);
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn a_relaunch_closes_the_answered_block_where_its_prompt_says_to_read_it() {
    let (path, profiles) = profiles();
    let (mut state, id) = task();
    let mut first_host = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    run_with_host(
        &mut state,
        id,
        &profiles,
        false,
        HostKind::Herdr,
        &mut first_host,
    )
    .expect("first");
    let draft = crate::domain::BlockDraft::from_input(
        Some("Which database?"),
        None,
        &["postgres".to_string(), "sqlite".to_string()],
        crate::domain::BlockOn::You,
    )
    .expect("draft");
    state.block(id, draft, "implementer").expect("agent blocks");
    state
        .reply(id, "postgres", crate::domain::OWNER)
        .expect("owner answers");

    let mut again_host = FakeHost {
        git: true,
        ..FakeHost::default()
    };
    run_with_host(
        &mut state,
        id,
        &profiles,
        true,
        HostKind::Herdr,
        &mut again_host,
    )
    .expect("again");

    let task = state.get(id).expect("task");
    assert_eq!(task.status, HumanStatus::Started);
    assert!(task.block.is_none(), "the relaunch closed the block");
    let closed = task.past_blocks.last().expect("closed block kept");
    assert_eq!(closed.why.as_deref(), Some("Which database?"));
    assert_eq!(
        closed.last_reply().map(|reply| reply.text.as_str()),
        Some("postgres")
    );
    let (_, command) = again_host.launchers.first().expect("relaunched");
    assert!(
        command.contains("`last_closed`") && command.contains("`replies`"),
        "the relaunched agent is pointed at the closed block: {command}"
    );
    fs::remove_dir_all(path).expect("cleanup");
}

#[test]
fn cleaned_dispatch_again_recreates_removed_and_retained_branches() {
    let (path, profiles) = profiles();
    for branch_exists in [false, true] {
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

        let mut again = FakeHost {
            git: true,
            ..FakeHost::default()
        };
        let result = run_with_host(&mut state, id, &profiles, true, HostKind::Herdr, &mut again)
            .expect("recreate cleaned dispatch");
        assert!(!result.record.cleaned);
        assert_eq!(again.creates, 1, "existing branch: {branch_exists}");
        assert_eq!(again.roots, 0);
    }
    fs::remove_dir_all(path).expect("cleanup");
}
