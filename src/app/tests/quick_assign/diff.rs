use super::*;

const CONFIGURED: &str = "[diff]\ncommand = [\"sh\", \"{base_commit}\"]\n";

/// Dispatch the task into a worktree that exists.
fn dispatched(temp: &Temp, domain: &mut DomainState, model: &mut BoardModel, id: uuid::Uuid) {
    let worktree = temp.dir.join("worktree");
    std::fs::create_dir_all(&worktree).expect("worktree");
    let mut record = record_for_diff();
    record.worktree = worktree.to_string_lossy().into_owned();
    domain.record_dispatch(id, record).expect("record");
    temp.store.reload_merge_save(domain).expect("save");
    model.sync_from_domain(domain);
}

fn record_for_diff() -> crate::domain::Dispatch {
    crate::domain::Dispatch {
        argv: vec!["true".into()],
        worktree: String::new(),
        branch: "tsk/t1".into(),
        base: Some("main".into()),
        base_ref: None,
        base_commit: Some("abc123".into()),
        base_remote: None,
        host: crate::domain::AgentHost::Herdr,
        session: "w1".into(),
        at: std::time::SystemTime::UNIX_EPOCH,
        cleaned: false,
        env: None,
        operation_id: None,
    }
}

fn configure(temp: &Temp, content: &str) {
    std::fs::write(temp.dir.join("config.toml"), content).expect("config");
}

#[test]
fn i_opens_the_diff_on_the_board_and_the_page_and_saves_nothing() {
    let temp = Temp::new("diff", &[]);
    configure(&temp, CONFIGURED);
    let (mut domain, mut model, ids) = board(&temp, &["look at me"]);
    dispatched(&temp, &mut domain, &mut model, ids[0]);
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    let before = std::fs::read(temp.dir.join("tsk.json")).expect("store");
    let none = KeyModifiers::NONE;
    let press = |domain: &mut DomainState, model: &mut BoardModel, host: &mut FakeHost, code| {
        page_key(&temp, domain, model, host, code, none)
    };
    let intent = press(&mut domain, &mut model, &mut host, KeyCode::Char('i'));
    assert_eq!(intent, BoardIntent::OpenDiff);
    assert!(!board_intent_may_persist(&model, &intent));
    assert_eq!(model.message(), Some("opened T1's diff"));
    press(&mut domain, &mut model, &mut host, KeyCode::Enter);
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
    press(&mut domain, &mut model, &mut host, KeyCode::Char('i'));
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
    let expected = ("diff-t1".to_string(), temp.dir.join("worktree"));
    assert_eq!(host.diffs, [expected.clone(), expected]);
    assert_eq!(
        std::fs::read(temp.dir.join("tsk.json")).expect("store"),
        before
    );
}

#[test]
fn a_diff_without_its_agent_warns_in_one_row() {
    let temp = Temp::new("diff-gone", &[]);
    configure(&temp, "[diff]\ncommand = [\"sh\", \"--to={agent_pane}\"]\n");
    let (mut domain, mut model, ids) = board(&temp, &["look at me"]);
    dispatched(&temp, &mut domain, &mut model, ids[0]);
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    host.workspace_gone = true;
    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::OpenDiff,
        &mut host,
    );
    let message = model.message().expect("message");
    assert!(message.contains("its agent is gone"), "{message}");
    assert!(message.chars().count() < 78, "{message}");
    assert_eq!(host.diffs.len(), 1);
}

#[test]
fn a_diff_that_cannot_open_says_why_on_the_status_row() {
    let temp = Temp::new("diff-refused", &[]);
    let (mut domain, mut model, ids) = board(&temp, &["look at me"]);
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    let mut says = |domain: &mut DomainState, model: &mut BoardModel, expected: &str| {
        handle(&temp, domain, model, BoardIntent::OpenDiff, &mut host);
        let message = model.message().unwrap_or_default().to_string();
        assert!(message.contains(expected), "{message}");
    };
    says(&mut domain, &mut model, "T1 has no dispatch");
    dispatched(&temp, &mut domain, &mut model, ids[0]);
    says(&mut domain, &mut model, "no diff tool is set");
    configure(&temp, "[diff]\ncommand = \"lumiere\"\n");
    says(&mut domain, &mut model, "[diff] command must be");
    configure(&temp, "[diff]\ncommand = [\"tsk-no-such-tool\"]\n");
    says(
        &mut domain,
        &mut model,
        "diff tool tsk-no-such-tool was not found",
    );
    configure(&temp, CONFIGURED);
    std::fs::remove_dir(temp.dir.join("worktree")).expect("remove");
    says(&mut domain, &mut model, "is missing");
    assert!(host.diffs.is_empty());
}

#[test]
fn the_palette_offers_the_diff_only_while_there_is_a_worktree() {
    let temp = Temp::new("diff-palette", &[]);
    let (mut domain, mut model, ids) = board(&temp, &["look at me"]);
    select(&mut domain, &mut model, ids[0]);
    let offered = |model: &BoardModel| {
        model
            .available_commands()
            .iter()
            .any(|command| command.label == "review diff")
    };
    assert!(!offered(&model));
    dispatched(&temp, &mut domain, &mut model, ids[0]);
    assert!(offered(&model));
    domain
        .record_dispatch_cleaned(ids[0], crate::domain::CleanupOutcome::Removed)
        .expect("clean");
    model.sync_from_domain(&domain);
    assert!(!offered(&model));
}
