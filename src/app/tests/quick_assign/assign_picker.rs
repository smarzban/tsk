use super::*;

#[test]
fn esc_in_the_at_picker_changes_nothing() {
    let temp = Temp::new("esc", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["leave me"]);
    select(&mut domain, &mut model, ids[0]);
    let before = domain.get(ids[0]).expect("task").revision;

    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::OpenAssigneePicker,
        None,
    )
    .expect("open");
    let esc = key(&model, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(
        apply_intent(&mut domain, &mut model, esc, None).expect("cancel"),
        crate::ui::board::IntentOutcome::None
    );
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    assert!(!model.list_picker_open());
    let task = domain.get(ids[0]).expect("task");
    assert_eq!(task.assignee, None);
    assert_eq!(task.revision, before);
}

#[test]
fn the_boards_dispatch_host_writes_launchers_beside_its_own_store() {
    use crate::dispatch::DispatchHost;
    let temp = Temp::new("launchers", &["builder"]);
    let launcher = super::board_dispatch_host(&temp.store)
        .launcher_path("w1")
        .expect("launcher path");
    assert!(launcher.starts_with(&temp.dir), "{}", launcher.display());
    let name = if cfg!(windows) {
        "dispatch-w1.ps1"
    } else {
        "dispatch-w1.sh"
    };
    assert_eq!(launcher.file_name(), Some(name.as_ref()));
}

#[test]
fn at_without_profiles_still_offers_you_and_a_typed_name() {
    let temp = Temp::new("at-no-profiles", &[]);
    let (mut domain, mut model, ids) = board(&temp, &["nobody to pick"]);
    select(&mut domain, &mut model, ids[0]);
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::OpenAssigneePicker,
        None,
    )
    .expect("at without profiles");
    assert!(model.list_picker_open());
    let labels: Vec<_> = model
        .visible_list_picker_options()
        .into_iter()
        .map(|(_, option)| option.label)
        .collect();
    assert_eq!(labels, ["@you", "type a name…", "none"]);
}

#[test]
fn at_on_a_marked_set_assigns_every_task_with_one_undo() {
    let temp = Temp::new("marks", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleMarkMode, None).expect("mark mode");
    for id in &ids {
        select(&mut domain, &mut model, *id);
        apply_intent(&mut domain, &mut model, BoardIntent::MarkToggle, None).expect("mark");
    }
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::OpenAssigneePicker,
        None,
    )
    .expect("open");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::ConfirmListPicker,
        None,
    )
    .expect("assign set");
    for id in &ids {
        assert_eq!(
            domain.get(*id).expect("task").assignee.as_deref(),
            Some("builder")
        );
    }
    assert!(matches!(domain.last_undo(), Some(UndoEntry::Batch { .. })));
    assert!(model.marked_ids().is_empty(), "marks clear after the verb");
    assert_eq!(model.message(), Some("assigned 2 tasks to @builder"));

    apply_intent(&mut domain, &mut model, BoardIntent::Undo, None).expect("undo");
    for id in &ids {
        assert_eq!(domain.get(*id).expect("task").assignee, None);
    }
}

/// The picker's typed row assigns any other name as a person, said on the status row; its
/// start only sets started: no launch, even in Herdr. `me` picks you.
#[test]
fn a_typed_name_assigns_a_person_whose_start_never_dispatches() {
    let temp = Temp::new("typed-person", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["for dana"]);
    select(&mut domain, &mut model, ids[0]);
    let open = key(&model, KeyCode::Char('@'), KeyModifiers::NONE);
    apply_intent(&mut domain, &mut model, open.clone(), None).expect("open picker");

    type_query(&mut domain, &mut model, "builder");
    assert_eq!(
        picker_labels(&model),
        ["@builder"],
        "a typed profile name is the listed agent, not a second row"
    );
    for _ in 0.."builder".len() {
        apply_intent(
            &mut domain,
            &mut model,
            BoardIntent::ListPickerQueryBackspace,
            None,
        )
        .expect("erase");
    }
    type_query(&mut domain, &mut model, "Dana");
    assert_eq!(picker_labels(&model), ["@dana"]);
    let enter = key(&model, KeyCode::Enter, KeyModifiers::NONE);
    assert!(super::board_intent_may_persist(&model, &enter));
    let mut host = fake_host(&temp);
    handle(&temp, &mut domain, &mut model, enter, &mut host);
    let number = domain
        .get(ids[0])
        .and_then(|task| task.number)
        .expect("number");
    assert_eq!(
        model.message().map(str::to_string),
        Some(format!("assigned T{number} to @dana"))
    );
    let saved = temp.store.load().expect("reload");
    assert_eq!(
        saved.get(ids[0]).expect("task").assigned(),
        Some(crate::domain::Assignee::person("dana"))
    );

    let intent = ctrl_s(&model);
    handle(&temp, &mut domain, &mut model, intent, &mut host);
    let saved = temp.store.load().expect("reload start");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Started);
    assert!(task.dispatch.is_none());
    assert_eq!(
        (host.launched, host.ran),
        (0, 0),
        "a person is never dispatched"
    );

    apply_intent(&mut domain, &mut model, open, None).expect("reopen");
    assert_eq!(
        model
            .selected_list_picker_option()
            .map(|(_, option)| option.label),
        Some("@dana".to_string()),
        "the board's people are listed, the current one preselected"
    );
    type_query(&mut domain, &mut model, "me");
    assert_eq!(picker_labels(&model), ["@you"]);
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::ConfirmListPicker,
        None,
    )
    .expect("assign you");
    assert_eq!(
        domain.get(ids[0]).expect("task").assigned(),
        Some(crate::domain::Assignee::you())
    );
}

/// Palette **set waiting on…** on a marked set: a row with no open block or review refuses
/// the whole set; otherwise one typed value lands on every record as one undo entry.
#[test]
fn set_waiting_on_for_a_marked_set_is_one_undo_and_needs_open_records() {
    let temp = Temp::new("on-marks", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["blocked", "reviewed", "open"]);
    domain
        .block(ids[0], crate::domain::BlockDraft::default(), "claude")
        .expect("block");
    domain
        .review(ids[1], crate::domain::ReviewDraft::default(), "claude")
        .expect("review");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    let mark = |domain: &mut DomainState, model: &mut BoardModel, marked: &[uuid::Uuid]| {
        apply_intent(domain, model, BoardIntent::MarkClear, None).expect("clear");
        if !model.mark_mode_active() {
            apply_intent(domain, model, BoardIntent::ToggleMarkMode, None).expect("mode");
        }
        for id in marked {
            select(domain, model, *id);
            apply_intent(domain, model, BoardIntent::MarkToggle, None).expect("mark");
        }
    };

    mark(&mut domain, &mut model, &[ids[0], ids[2]]);
    apply_intent(&mut domain, &mut model, BoardIntent::OpenOnPicker, None).expect("open");
    assert!(!model.list_picker_open());
    let open = domain
        .get(ids[2])
        .and_then(|task| task.number)
        .expect("number");
    assert_eq!(
        model.message().map(str::to_string),
        Some(format!("T{open} has no open block or review"))
    );

    mark(&mut domain, &mut model, &[ids[0], ids[1]]);
    apply_intent(&mut domain, &mut model, BoardIntent::OpenOnPicker, None).expect("open");
    assert_eq!(model.list_picker_kind(), Some(ListPickerKind::WaitingOn));
    assert_eq!(picker_labels(&model), ["@you", "@builder", "type a name…"]);
    type_query(&mut domain, &mut model, "coordinator");
    assert_eq!(picker_labels(&model), ["coordinator"]);
    let outcome = apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::ConfirmListPicker,
        None,
    )
    .expect("set on");
    assert_eq!(outcome, IntentOutcome::Persist);
    for id in &ids[..2] {
        let block = domain
            .get(*id)
            .and_then(|task| task.block.clone())
            .expect("open");
        assert_eq!(
            block.on,
            crate::domain::BlockOn::Other("coordinator".into())
        );
    }
    assert!(matches!(
        domain.last_undo(),
        Some(UndoEntry::Batch { entries }) if entries.len() == 2
    ));
    assert_eq!(model.message(), Some("set 2 tasks waiting on coordinator"));
    assert!(model.marked_ids().is_empty(), "marks clear after the verb");

    apply_intent(&mut domain, &mut model, BoardIntent::Undo, None).expect("undo");
    for id in &ids[..2] {
        assert!(domain
            .get(*id)
            .and_then(|task| task.block.as_ref())
            .is_some_and(|block| block.on.is_you()));
    }
}

/// `Enter` on the task page's BLOCKED top line opens the waiting-on picker on the current
/// value; `←`/`→` cycle the choices and `Enter` saves in place: the same block, one
/// paper-trail entry, one undo entry. `Esc` changes nothing.
#[test]
fn enter_on_the_top_line_changes_who_the_block_waits_on_in_place() {
    let temp = Temp::new("on-page", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["asked"]);
    domain
        .block(
            ids[0],
            crate::domain::BlockDraft {
                why: Some("need creds".into()),
                ..Default::default()
            },
            "claude",
        )
        .expect("block");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[0]);
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("page");
    apply_intent(&mut domain, &mut model, BoardIntent::FormFocusNext, None).expect("tab");
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let intent = board_keyboard_intent(&model, model.input_mode(), enter).expect("enter");
    assert_eq!(intent, BoardIntent::OpenOnPicker);

    apply_intent(&mut domain, &mut model, intent.clone(), None).expect("open");
    let esc = key(&model, KeyCode::Esc, KeyModifiers::NONE);
    apply_intent(&mut domain, &mut model, esc, None).expect("cancel");
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);

    apply_intent(&mut domain, &mut model, intent, None).expect("reopen");
    assert_eq!(
        model
            .selected_list_picker_option()
            .map(|(_, option)| option.label),
        Some("@you · current".to_string()),
        "the current value is preselected and marked"
    );
    let right = key(&model, KeyCode::Right, KeyModifiers::NONE);
    apply_intent(&mut domain, &mut model, right, None).expect("cycle");
    assert_eq!(
        model
            .selected_list_picker_option()
            .map(|(_, option)| option.label),
        Some("@builder".to_string())
    );
    let enter = key(&model, KeyCode::Enter, KeyModifiers::NONE);
    let outcome = apply_intent(&mut domain, &mut model, enter, None).expect("save");
    assert_eq!(outcome, IntentOutcome::Persist);
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
    let task = domain.get(ids[0]).expect("task");
    let block = task.block.clone().expect("the same block");
    assert_eq!(block.on, crate::domain::BlockOn::Agent("builder".into()));
    assert_eq!(block.why.as_deref(), Some("need creds"));
    assert_eq!(
        crate::activity::paper_trail(task)[0].text,
        "on: you → @builder"
    );
    assert!(matches!(domain.last_undo(), Some(UndoEntry::SetOn { .. })));
}

/// `Enter` on a REVIEW top line hands the round over in place: same round, same checks,
/// one paper-trail entry.
#[test]
fn enter_on_the_review_top_line_hands_the_round_to_a_typed_name() {
    let temp = Temp::new("on-review", &["pi"]);
    let (mut domain, mut model, ids) = board(&temp, &["handed"]);
    domain
        .review(
            ids[0],
            crate::domain::ReviewDraft {
                done: Some("built it".into()),
                checks: vec![crate::domain::Check {
                    text: "tests pass".into(),
                    state: crate::domain::CheckState::Passed,
                }],
                on: crate::domain::BlockOn::Agent("pi".into()),
                ..Default::default()
            },
            "claude",
        )
        .expect("review");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[0]);
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("page");
    // A review page opens on its checks; the top line is one stop back.
    let back = key(&model, KeyCode::BackTab, KeyModifiers::SHIFT);
    apply_intent(&mut domain, &mut model, back, None).expect("shift+tab");
    assert!(model.block_heading_selected());
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let intent = board_keyboard_intent(&model, model.input_mode(), enter).expect("enter");
    assert_eq!(intent, BoardIntent::OpenOnPicker);
    apply_intent(&mut domain, &mut model, intent, None).expect("open");
    assert_eq!(
        model
            .selected_list_picker_option()
            .map(|(_, option)| option.label),
        Some("@pi · current".to_string())
    );
    type_query(&mut domain, &mut model, "coordinator");
    let enter = key(&model, KeyCode::Enter, KeyModifiers::NONE);
    let outcome = apply_intent(&mut domain, &mut model, enter, None).expect("save");
    assert_eq!(outcome, IntentOutcome::Persist);
    let task = domain.get(ids[0]).expect("task");
    let review = task.block.clone().expect("the same round");
    assert_eq!(
        review.on,
        crate::domain::BlockOn::Other("coordinator".into())
    );
    assert_eq!(review.round, 1);
    assert_eq!(review.checks.len(), 1);
    assert_eq!(review.checks[0].state, crate::domain::CheckState::Passed);
    assert_eq!(
        crate::activity::paper_trail(task)[0].text,
        "on: @pi → coordinator"
    );
}

/// A record waiting on a name no profile has keeps that name as a choice, preselected,
/// so cycling away and back never loses it.
#[test]
fn the_waiting_on_picker_keeps_a_current_name_it_would_not_list() {
    let temp = Temp::new("on-current", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["asked"]);
    domain
        .block(
            ids[0],
            crate::domain::BlockDraft {
                on: crate::domain::BlockOn::Other("coordinator".into()),
                ..Default::default()
            },
            "claude",
        )
        .expect("block");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[0]);
    apply_intent(&mut domain, &mut model, BoardIntent::OpenOnPicker, None).expect("open");
    let labels: Vec<String> = model
        .visible_list_picker_options()
        .into_iter()
        .map(|(_, option)| option.label)
        .collect();
    assert_eq!(
        labels,
        ["@you", "@builder", "coordinator · current", "type a name…"]
    );
    assert_eq!(
        model
            .selected_list_picker_option()
            .map(|(_, option)| option.label),
        Some("coordinator · current".to_string())
    );
}

/// `ctrl+x` on a person row takes the name off the `@` list and offers itself in the legend
/// there only. Tasks keep the name; `ctrl+u` brings it back, in the picker or after it.
#[test]
fn ctrl_x_removes_a_person_from_the_assignee_list_and_undo_restores_it() {
    let temp = Temp::new("hide-name", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["typo", "pick"]);
    domain
        .assign(ids[0], Some(crate::domain::Assignee::person("dnaa")))
        .expect("assign the typo");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[1]);
    let open = key(&model, KeyCode::Char('@'), KeyModifiers::NONE);
    apply_intent(&mut domain, &mut model, open.clone(), None).expect("open");
    assert_eq!(
        picker_labels(&model),
        ["@builder", "@you", "@dnaa", "type a name…", "none"]
    );
    let (screen, _) = board_screen(&model, 100, 30);
    assert!(!screen.contains("ctrl+x remove"), "{screen}");

    // A profile and you refuse, and say why.
    let chord = |model: &BoardModel, letter: char| {
        board_keyboard_intent(
            model,
            model.input_mode(),
            KeyEvent::new(KeyCode::Char(letter), KeyModifiers::CONTROL),
        )
        .expect("picker chord")
    };
    let remove = chord(&model, 'x');
    assert_eq!(remove, BoardIntent::RemoveAssigneeName);
    let outcome = apply_intent(&mut domain, &mut model, remove.clone(), None).expect("x");
    assert_eq!(outcome, IntentOutcome::None);
    assert_eq!(model.message(), Some("agents are removed in config.toml"));
    let down = key(&model, KeyCode::Down, KeyModifiers::NONE);
    apply_intent(&mut domain, &mut model, down.clone(), None).expect("move");
    apply_intent(&mut domain, &mut model, remove.clone(), None).expect("x on you");
    assert_eq!(model.message(), Some("only a person's name can be removed"));
    assert!(domain.hidden_assignees().is_empty());

    apply_intent(&mut domain, &mut model, down, None).expect("move");
    let (screen, _) = board_screen(&model, 100, 30);
    assert!(screen.contains("ctrl+x remove"), "{screen}");
    assert!(super::board_intent_may_persist(&model, &remove));
    let outcome = apply_intent(&mut domain, &mut model, remove, None).expect("remove");
    assert_eq!(outcome, IntentOutcome::Persist);
    assert_eq!(model.message(), Some("dnaa removed from the list"));
    assert_eq!(model.input_mode(), BoardInputMode::ListPicker);
    assert_eq!(
        picker_labels(&model),
        ["@builder", "@you", "type a name…", "none"]
    );
    assert_eq!(
        domain.get(ids[0]).expect("task").assigned(),
        Some(crate::domain::Assignee::person("dnaa")),
        "the task keeps its assignee"
    );
    assert!(matches!(
        domain.last_undo(),
        Some(UndoEntry::HideAssignee { name, .. }) if name == "dnaa"
    ));

    // ctrl+u in the picker puts it back where it was.
    let undo = chord(&model, 'u');
    assert_eq!(undo, BoardIntent::ListPickerUndo);
    let outcome = apply_intent(&mut domain, &mut model, undo, None).expect("undo");
    assert_eq!(outcome, IntentOutcome::Persist);
    assert_eq!(model.message(), Some("dnaa back on the list"));
    assert!(picker_labels(&model).contains(&"@dnaa".to_string()));

    // Removed again, then undone from the board once the picker is closed.
    let remove = chord(&model, 'x');
    apply_intent(&mut domain, &mut model, remove, None).expect("remove again");
    let esc = key(&model, KeyCode::Esc, KeyModifiers::NONE);
    apply_intent(&mut domain, &mut model, esc, None).expect("close");
    temp.store
        .reload_merge_save(&mut domain)
        .expect("save the removal");
    let reloaded = temp.store.load().expect("reload");
    assert!(reloaded.hidden_assignees().contains("dnaa"));
    let undo = key(&model, KeyCode::Char('u'), KeyModifiers::CONTROL);
    apply_intent(&mut domain, &mut model, undo, None).expect("board undo");
    assert_eq!(model.message(), Some("dnaa back on the list"));
    assert!(domain.hidden_assignees().is_empty());
}

/// A removed name comes back when it is typed and assigned again, even to a task that
/// already carries it.
#[test]
fn typing_a_removed_name_again_puts_it_back_on_the_list() {
    let temp = Temp::new("unhide-name", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["dana's"]);
    domain
        .assign(ids[0], Some(crate::domain::Assignee::person("dana")))
        .expect("assign");
    assert!(domain.hide_assignee("dana"));
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[0]);
    let open = key(&model, KeyCode::Char('@'), KeyModifiers::NONE);
    apply_intent(&mut domain, &mut model, open.clone(), None).expect("open");
    assert!(!picker_labels(&model).contains(&"@dana".to_string()));
    type_query(&mut domain, &mut model, "dana");
    let enter = key(&model, KeyCode::Enter, KeyModifiers::NONE);
    let outcome = apply_intent(&mut domain, &mut model, enter, None).expect("assign");
    assert_eq!(outcome, IntentOutcome::Persist);
    assert_eq!(model.message(), Some("dana back on the list"));
    assert!(domain.hidden_assignees().is_empty());
    model.sync_from_domain(&domain);
    apply_intent(&mut domain, &mut model, open, None).expect("reopen");
    assert!(picker_labels(&model).contains(&"@dana".to_string()));
}

/// Bare `w` opens the waiting-on picker from anywhere on a blocked or review page: an
/// option, a check. A page with no block or review leaves `w` alone.
#[test]
fn w_opens_the_waiting_on_picker_from_anywhere_on_a_block_or_review_page() {
    let temp = Temp::new("w-key", &["pi"]);
    let (mut domain, _, ids) = board(&temp, &["asked", "reviewed", "plain"]);
    domain
        .block(
            ids[0],
            crate::domain::BlockDraft {
                why: Some("which db?".into()),
                options: vec!["postgres".into(), "sqlite".into()],
                ..Default::default()
            },
            "claude",
        )
        .expect("block");
    temp.store.reload_merge_save(&mut domain).expect("save");
    let fresh = |domain: &DomainState| {
        let mut model = BoardModel::from_domain(domain, Some(PathBuf::from(PROJECT)));
        model.set_selected_project(Some(PathBuf::from(PROJECT)));
        model.set_agent_profiles(&temp.profiles());
        model
    };
    let w = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE);

    let mut model = fresh(&domain);
    select(&mut domain, &mut model, ids[0]);
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("page");
    while !model.block_option_selected() {
        apply_intent(&mut domain, &mut model, BoardIntent::FormFocusNext, None).expect("tab");
    }
    let (screen, _) = board_screen(&model, 100, 30);
    assert!(screen.contains("w waiting on"), "{screen}");
    let intent = board_keyboard_intent(&model, model.input_mode(), w).expect("w");
    assert_eq!(intent, BoardIntent::OpenOnPicker);
    apply_intent(&mut domain, &mut model, intent, None).expect("open");
    assert_eq!(model.list_picker_kind(), Some(ListPickerKind::WaitingOn));

    let mut model = fresh(&domain);
    review_page(&temp, &mut domain, &mut model, ids[1], &["tests pass"]);
    assert!(model.review_check_selected());
    let intent = board_keyboard_intent(&model, model.input_mode(), w).expect("w");
    assert_eq!(intent, BoardIntent::OpenOnPicker);
    apply_intent(&mut domain, &mut model, intent, None).expect("open");
    assert_eq!(model.list_picker_kind(), Some(ListPickerKind::WaitingOn));

    let mut model = fresh(&domain);
    select(&mut domain, &mut model, ids[2]);
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("page");
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
    assert_eq!(board_keyboard_intent(&model, model.input_mode(), w), None);
}

/// A marked-set assignment whose save fails enters recovery, and Retry lands the whole set
/// as one undo entry.
#[test]
fn a_failed_marked_set_assignment_retries_as_one_batch() {
    let temp = Temp::new("marks-retry", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleMarkMode, None).expect("mark mode");
    for id in &ids {
        select(&mut domain, &mut model, *id);
        apply_intent(&mut domain, &mut model, BoardIntent::MarkToggle, None).expect("mark");
    }
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::OpenAssigneePicker,
        None,
    )
    .expect("open");
    let mut recovery = SaveRecovery::new();
    assert!(super::board_intent_may_persist(
        &model,
        &BoardIntent::ConfirmListPicker
    ));
    save(
        &mut domain,
        &mut model,
        &mut recovery,
        BoardIntent::ConfirmListPicker,
        false,
    );
    assert!(recovery.is_pending());
    assert_eq!(model.input_mode(), BoardInputMode::SaveRecovery);
    save(
        &mut domain,
        &mut model,
        &mut recovery,
        BoardIntent::RetrySave,
        true,
    );
    assert!(!recovery.is_pending());
    for id in &ids {
        assert_eq!(
            domain.get(*id).expect("task").assignee.as_deref(),
            Some("builder")
        );
    }
    assert!(matches!(domain.last_undo(), Some(UndoEntry::Batch { .. })));
}

#[test]
fn task_view_paints_plus_assign_only_when_unassigned_with_profiles_and_click_opens_picker() {
    let area = Rect::new(0, 0, 80, 24);
    let temp = Temp::new("footer", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["footer task"]);
    select(&mut domain, &mut model, ids[0]);

    // The peek keeps omitting an unset assignee.
    apply_intent(&mut domain, &mut model, BoardIntent::PeekDetail, None).expect("peek");
    assert!(!frame_text(&model, area).contains("+ assign"));
    apply_intent(&mut domain, &mut model, BoardIntent::CollapseDetail, None).expect("close peek");

    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("page");
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
    assert!(frame_text(&model, area).contains("+ assign"));

    let hits = board_hit_map(area, &model);
    let hit = hits
        .regions
        .iter()
        .find(|hit| hit.target == QueueHitTarget::FormAssignee)
        .expect("+ assign is a click target");
    let click = map_board_mouse(&model, &hits, left_click(hit.area.x, hit.area.y));
    assert_eq!(click, Some(BoardIntent::OpenAssigneePicker));
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::OpenAssigneePicker,
        None,
    )
    .expect("open from footer");
    assert_eq!(model.list_picker_kind(), Some(ListPickerKind::Assignee));
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::ConfirmListPicker,
        None,
    )
    .expect("assign from footer");
    model.sync_from_domain(&domain);
    assert_eq!(
        model.input_mode(),
        BoardInputMode::TaskPage,
        "the page survives the picker"
    );
    let text = frame_text(&model, area);
    assert!(text.contains("@builder") && !text.contains("+ assign"));

    // `@` on the page reopens the picker; Esc returns to the page.
    let at = key(&model, KeyCode::Char('@'), KeyModifiers::NONE);
    apply_intent(&mut domain, &mut model, at, None).expect("page @");
    assert_eq!(model.list_picker_kind(), Some(ListPickerKind::Assignee));
    apply_intent(&mut domain, &mut model, BoardIntent::CancelListPicker, None).expect("cancel");
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);

    // No profiles: an unassigned page paints nothing in the slot.
    let bare = Temp::new("footer-bare", &[]);
    let (mut domain, mut model, ids) = board(&bare, &["no profiles"]);
    select(&mut domain, &mut model, ids[0]);
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("page");
    assert!(!frame_text(&model, area).contains("+ assign"));
}

#[test]
fn a_page_assignment_survives_a_later_title_edit() {
    let (domain, id, _temp) = assign_on_page_then_edit_title(true);
    assert_eq!(
        domain.get(id).expect("task").assignee.as_deref(),
        Some("builder")
    );
}

#[test]
fn a_cancelled_assignment_save_is_not_reapplied_by_a_later_edit() {
    let (domain, id, _temp) = assign_on_page_then_edit_title(false);
    assert_eq!(domain.get(id).expect("task").assignee, None);
}

#[test]
fn esc_closes_the_picker_with_marks_active_and_changes_nothing() {
    let temp = Temp::new("marks-esc", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["first", "second"]);
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleMarkMode, None).expect("mark mode");
    for id in &ids {
        select(&mut domain, &mut model, *id);
        apply_intent(&mut domain, &mut model, BoardIntent::MarkToggle, None).expect("mark");
    }
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::OpenAssigneePicker,
        None,
    )
    .expect("open");
    let esc = board_keyboard_intent(
        &model,
        model.input_mode(),
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
    )
    .expect("Esc maps");
    assert_eq!(esc, BoardIntent::CancelListPicker);
    apply_intent(&mut domain, &mut model, esc, None).expect("cancel");
    assert!(!model.list_picker_open());
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    assert_eq!(
        model.marked_ids().len(),
        2,
        "cancel leaves the set as it was"
    );
    let enter = board_keyboard_intent(
        &model,
        model.input_mode(),
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    );
    assert_ne!(enter, Some(BoardIntent::ConfirmListPicker));
    for id in &ids {
        assert_eq!(domain.get(*id).expect("task").assignee, None);
    }
}

#[test]
fn palette_set_assignee_opens_the_picker_without_changing_anything() {
    let temp = Temp::new("palette", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["palette task"]);
    select(&mut domain, &mut model, ids[0]);
    let before = domain.get(ids[0]).expect("task").clone();
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::OpenCommandPalette,
        None,
    )
    .expect("palette");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::CommandQueryInsertText("set assignee".into()),
        None,
    )
    .expect("filter");
    assert_eq!(
        model
            .visible_commands()
            .first()
            .map(|command| command.label.as_str()),
        Some("set assignee")
    );
    apply_intent(&mut domain, &mut model, BoardIntent::ConfirmCommand, None).expect("run command");
    assert_eq!(model.list_picker_kind(), Some(ListPickerKind::Assignee));
    assert_eq!(model.input_mode(), BoardInputMode::ListPicker);
    assert!(!model.board_form_open(), "no edit form opens");
    assert_eq!(domain.get(ids[0]).expect("task"), &before);
}

#[test]
fn plus_assign_is_a_click_target_in_the_wide_split() {
    let area = Rect::new(0, 0, 120, 30);
    let temp = Temp::new("wide", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["wide task"]);
    select(&mut domain, &mut model, ids[0]);
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("page");
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
    let text = frame_text(&model, area);
    assert!(text.contains("+ assign"), "{text}");
    let hits = board_hit_map(area, &model);
    let hit = hits
        .regions
        .iter()
        .find(|hit| hit.target == QueueHitTarget::FormAssignee)
        .expect("+ assign is a click target in the split");
    let row: String = text
        .lines()
        .nth(usize::from(hit.area.y))
        .expect("hit row")
        .chars()
        .skip(usize::from(hit.area.x))
        .take(usize::from(hit.area.width))
        .collect();
    assert_eq!(row, "+ assign", "the hit covers the painted control");
    assert_eq!(
        map_board_mouse(&model, &hits, left_click(hit.area.x, hit.area.y)),
        Some(BoardIntent::OpenAssigneePicker)
    );
}
