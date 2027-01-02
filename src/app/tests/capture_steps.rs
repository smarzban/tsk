use super::*;

#[test]
fn copy_task_number_intent_uses_the_app_loop_handoff_without_mutating() {
    let temp = TempStore::new("copy-task-number");
    let mut domain = DomainState::new();
    let id = domain
        .create(
            "Copy me",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("seed task");
    temp.store.save(&domain).expect("persist numbered task");
    let mut domain = temp.store.load().expect("reload numbered task");
    let number = domain.get(id).expect("task").number.expect("task number");
    let mut model = BoardModel::from_domain(&domain, None);
    let selection = model.selected_id();
    let mut recovery = SaveRecovery::new();

    let quit = handle_board_intent(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::CopyTaskNumber(id),
        &mut recovery,
        false,
    )
    .expect("copy intent");

    assert!(!quit);
    assert_eq!(
        model.selected_id(),
        selection,
        "copy must not move selection"
    );
    assert_eq!(domain.get(id).expect("task").number, Some(number));
    let message = format!("copy sent: T{number}");
    assert_eq!(model.message(), Some(message.as_str()));
}

#[test]
fn copy_task_number_intent_sends_a_notice_identifier_through_the_app_handoff() {
    let temp = TempStore::new("copy-notice-number");
    let mut domain = DomainState::new();
    let id = domain
        .create_notice(
            "guide.copy",
            "Copy notice",
            None,
            HumanStatus::Ready,
            TaskScope::Global,
            Vec::new(),
        )
        .expect("seed notice");
    temp.store.save(&domain).expect("persist notice");
    let mut domain = temp.store.load().expect("reload numbered notice");
    let mut model = BoardModel::from_domain(&domain, None);
    let mut recovery = SaveRecovery::new();

    let quit = handle_board_intent(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::CopyTaskNumber(id),
        &mut recovery,
        false,
    )
    .expect("copy intent");

    assert!(!quit);
    assert_eq!(model.message(), Some("copy sent: N1"));
}

/// Reverting the dismissal to the done-only flow leaves the archive and delete
/// guides unrecorded here: the record was dropped before the handoff, so only the
/// real board persistence handoff can put the catalog id back.
#[test]
fn archiving_or_deleting_a_guide_on_the_board_records_its_dismissal() {
    let run_case = |label: &str, intents: &[BoardIntent]| {
        let temp = TempStore::new(label);
        assert_eq!(
            crate::guides::seed_on_open(&temp.store),
            Ok(crate::guides::CATALOG.len())
        );
        std::fs::remove_file(temp.dir.join(crate::delivery::DELIVERY_FILE))
            .expect("drop the delivery record");
        let mut domain = temp.store.load().expect("load seeded board");
        let mut model = BoardModel::from_domain(&domain, None);
        let selected = model.selected_id().expect("seeded selection");
        let mut recovery = SaveRecovery::new();
        for intent in intents {
            handle_board_intent(
                &temp.store,
                &mut domain,
                &mut model,
                intent.clone(),
                &mut recovery,
                false,
            )
            .expect("dismiss intent");
        }
        let task = domain.get(selected).expect("selected guide");
        assert!(
            crate::delivery::is_dismissed(task),
            "{label}: the guide must be dismissed on the board"
        );
        let catalog_id = task.notice.as_ref().expect("notice").catalog_id.clone();
        let recorded = crate::delivery::load(temp.store.path());
        assert_eq!(
            recorded.guides,
            [catalog_id]
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>(),
            "{label}: the persistence handoff must record the dismissed guide"
        );
        // A dismissed guide never comes back, even when the record was lost.
        assert_eq!(
            crate::guides::seed_on_open(&temp.store),
            Ok(0),
            "{label}: the other guides stay present, none is created"
        );
    };
    // ctrl+f files the selected guide; two ctrl+x arm, then delete it.
    run_case("dismiss-archive", &[BoardIntent::File]);
    run_case(
        "dismiss-delete",
        &[BoardIntent::SoftDelete, BoardIntent::SoftDelete],
    );
}

#[test]
fn shift_enter_step_save_uses_the_real_app_save_boundary() {
    let temp = TempStore::new("shift-enter-step");
    let mut domain = DomainState::new();
    let id = domain
        .create(
            "Shift Enter",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("seed task");
    temp.store.save(&domain).expect("seed store");
    let mut model = BoardModel::from_domain(&domain, None);
    let mut recovery = SaveRecovery::new();
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("open");
    apply_intent(&mut domain, &mut model, BoardIntent::BeginEditTitle, None)
        .expect("enter task edit mode");
    apply_intent(&mut domain, &mut model, BoardIntent::CancelEdit, None)
        .expect("return to task page");
    apply_intent(&mut domain, &mut model, BoardIntent::BeginAddStep, None).expect("edit");
    for ch in "next step".chars() {
        apply_intent(&mut domain, &mut model, BoardIntent::EditInsert(ch), None).expect("type");
    }
    handle_board_intent(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmEditNext,
        &mut recovery,
        false,
    )
    .expect("real shift-enter save");
    assert_eq!(
        temp.store
            .load()
            .expect("reload")
            .get(id)
            .expect("task")
            .steps[0]
            .text,
        "next step"
    );
    assert!(!recovery.is_pending());
    assert_eq!(
        model.input_mode(),
        BoardInputMode::TaskPage,
        "successful Shift+Enter saves the step and exits task editing"
    );
}

/// #159: ctrl+a with a step selected inserts below it, and Enter's next row follows the
/// step it just added, so a burst keeps its typed order between the neighbours.
#[test]
fn add_step_with_a_selected_step_inserts_below_it() {
    let (temp, mut domain, mut model, id) = step_order_fixture("insert-below", &["a", "b"]);
    let mut recovery = SaveRecovery::new();
    let mut intents = vec![BoardIntent::SelectStep(0), BoardIntent::BeginAddStep];
    intents.extend(typed("x"));
    intents.push(BoardIntent::ConfirmEdit);
    intents.extend(typed("y"));
    intents.push(BoardIntent::ConfirmEdit);
    drive(&temp, &mut domain, &mut model, &mut recovery, intents);
    assert_eq!(stored_step_texts(&temp, id), vec!["a", "x", "y", "b"]);
    assert_eq!(
        model.step_cursor(),
        Some(2),
        "the selector rides on the newest step"
    );
    assert_eq!(model.input_mode(), BoardInputMode::EditStep);

    // With no step selected, ctrl+a still appends.
    let (temp, mut domain, mut model, id) = step_order_fixture("append", &["a", "b"]);
    let mut intents = vec![BoardIntent::BeginAddStep];
    intents.extend(typed("z"));
    intents.push(BoardIntent::ConfirmEdit);
    drive(&temp, &mut domain, &mut model, &mut recovery, intents);
    assert_eq!(stored_step_texts(&temp, id), vec!["a", "b", "z"]);
}

/// #159: Shift+Enter on a positioned add row saves through the task session, which must
/// keep the row's position instead of appending.
#[test]
fn shift_enter_on_a_positioned_add_row_keeps_its_place() {
    let (temp, mut domain, mut model, id) = step_order_fixture("insert-session", &["a", "b"]);
    let mut recovery = SaveRecovery::new();
    let mut intents = vec![
        BoardIntent::BeginEditTitle,
        BoardIntent::CancelEdit,
        BoardIntent::SelectStep(0),
        BoardIntent::BeginAddStep,
    ];
    intents.extend(typed("x"));
    intents.push(BoardIntent::ConfirmEditNext);
    drive(&temp, &mut domain, &mut model, &mut recovery, intents);
    assert_eq!(stored_step_texts(&temp, id), vec!["a", "x", "b"]);
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
}

/// #159: alt+↑/↓ move the selected step and save at once; the selector follows it, and
/// the step keeps its id and done flag. An end of the list is a quiet no-op.
#[test]
fn move_step_reorders_the_selected_step_and_saves() {
    let (temp, mut domain, mut model, id) = step_order_fixture("move", &["a", "b", "c"]);
    let a = domain.get(id).expect("task").steps[0].id;
    domain.toggle_step(id, a).expect("check a");
    temp.store.save(&domain).expect("save check");
    let mut recovery = SaveRecovery::new();
    drive(
        &temp,
        &mut domain,
        &mut model,
        &mut recovery,
        [
            BoardIntent::SelectStep(0),
            BoardIntent::MoveStepDown,
            BoardIntent::MoveStepDown,
        ],
    );
    assert_eq!(stored_step_texts(&temp, id), vec!["b", "c", "a"]);
    assert_eq!(model.step_cursor(), Some(2));
    let stored = temp.store.load().expect("reload");
    let moved = &stored.get(id).expect("task").steps[2];
    assert_eq!((moved.id, moved.done), (a, true));

    let revision = stored.get(id).expect("task").revision;
    drive(
        &temp,
        &mut domain,
        &mut model,
        &mut recovery,
        [BoardIntent::MoveStepDown],
    );
    assert_eq!(
        temp.store
            .load()
            .expect("reload")
            .get(id)
            .expect("task")
            .revision,
        revision,
        "moving past the end writes nothing"
    );
    drive(
        &temp,
        &mut domain,
        &mut model,
        &mut recovery,
        [BoardIntent::MoveStepUp],
    );
    assert_eq!(stored_step_texts(&temp, id), vec!["b", "a", "c"]);
    assert_eq!(model.step_cursor(), Some(1));
}

/// T241: alt+↑/↓ is a ctrl+u step like every other step change: undo puts the last move
/// back, names the task, and the moved step keeps its id and done flag.
#[test]
fn undo_reverses_the_last_step_move() {
    let (temp, mut domain, mut model, id) = step_order_fixture("move-undo", &["a", "b", "c"]);
    let a = domain.get(id).expect("task").steps[0].id;
    domain.toggle_step(id, a).expect("check a");
    temp.store.save(&domain).expect("save check");
    let mut recovery = SaveRecovery::new();
    drive(
        &temp,
        &mut domain,
        &mut model,
        &mut recovery,
        [
            BoardIntent::SelectStep(0),
            BoardIntent::MoveStepDown,
            BoardIntent::MoveStepDown,
        ],
    );
    assert_eq!(stored_step_texts(&temp, id), vec!["b", "c", "a"]);
    let number = temp
        .store
        .load()
        .expect("reload")
        .get(id)
        .expect("task")
        .number
        .expect("numbered");

    drive(
        &temp,
        &mut domain,
        &mut model,
        &mut recovery,
        [BoardIntent::Undo],
    );
    assert_eq!(stored_step_texts(&temp, id), vec!["b", "a", "c"]);
    assert_eq!(
        model.message(),
        Some(format!("steps undone · T{number}").as_str())
    );
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
    let stored = temp.store.load().expect("reload");
    let restored = &stored.get(id).expect("task").steps[1];
    assert_eq!((restored.id, restored.done), (a, true));
}

/// #159: `:` opens the palette over the task page, which offers the step moves only
/// while a step is selected; running one moves and saves exactly like alt+↓.
#[test]
fn palette_moves_the_selected_step() {
    let (temp, mut domain, mut model, id) = step_order_fixture("palette-move", &["a", "b"]);
    let colon = KeyEvent::new(KeyCode::Char(':'), KeyModifiers::SHIFT);
    assert_eq!(
        map_key(model.input_mode(), colon),
        Some(BoardIntent::OpenCommandPalette)
    );
    let labels = |model: &BoardModel| {
        model
            .available_commands()
            .iter()
            .map(|command| command.label.clone())
            .collect::<Vec<_>>()
    };
    assert!(
        !labels(&model).iter().any(|label| label == "move step down"),
        "no step selected yet"
    );
    let mut recovery = SaveRecovery::new();
    let mut intents = vec![BoardIntent::SelectStep(0), BoardIntent::OpenCommandPalette];
    intents.extend(
        "move step down"
            .chars()
            .map(BoardIntent::CommandQueryInsert),
    );
    drive(&temp, &mut domain, &mut model, &mut recovery, intents);
    assert_eq!(
        model.selected_command().map(|command| command.label),
        Some("move step down".to_string())
    );
    drive(
        &temp,
        &mut domain,
        &mut model,
        &mut recovery,
        [BoardIntent::ConfirmCommand],
    );
    assert_eq!(stored_step_texts(&temp, id), vec!["b", "a"]);
    assert_eq!(model.step_cursor(), Some(1));
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
}

/// #159 review F-2: `:` reaches the palette's "add task" from a task page. It must refuse
/// while the task session holds staged step changes instead of dropping them.
#[test]
fn palette_new_task_refuses_over_a_dirty_task_session() {
    let (temp, mut domain, mut model, id) = step_order_fixture("palette-dirty", &["a", "b"]);
    let mut recovery = SaveRecovery::new();
    let mut intents = vec![
        BoardIntent::BeginEditTitle,
        BoardIntent::CancelEdit,
        BoardIntent::SelectStep(1),
        BoardIntent::SoftDelete,
        BoardIntent::OpenCommandPalette,
    ];
    intents.extend("add task".chars().map(BoardIntent::CommandQueryInsert));
    drive(&temp, &mut domain, &mut model, &mut recovery, intents);
    assert_eq!(
        model.selected_command().map(|command| command.label),
        Some("add task".to_string())
    );
    drive(
        &temp,
        &mut domain,
        &mut model,
        &mut recovery,
        [BoardIntent::ConfirmCommand],
    );
    assert_eq!(
        model.message(),
        Some("save or cancel edits before switching tasks")
    );
    assert!(model.task_session_dirty(), "the staged removal survives");
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
    drive(
        &temp,
        &mut domain,
        &mut model,
        &mut recovery,
        [BoardIntent::ConfirmEditNext],
    );
    assert_eq!(
        stored_step_texts(&temp, id),
        vec!["a"],
        "the removal still saves"
    );
}

/// #159: during task editing a move skips a step staged for removal, which the page no
/// longer paints.
#[test]
fn move_step_skips_rows_staged_for_removal() {
    let (temp, mut domain, mut model, id) = step_order_fixture("move-staged", &["a", "b", "c"]);
    let mut recovery = SaveRecovery::new();
    drive(
        &temp,
        &mut domain,
        &mut model,
        &mut recovery,
        [
            BoardIntent::BeginEditTitle,
            BoardIntent::CancelEdit,
            BoardIntent::SelectStep(1),
            BoardIntent::SoftDelete,
            // The staged removal of b leaves the selector on c (source index 2).
            BoardIntent::MoveStepUp,
        ],
    );
    assert_eq!(stored_step_texts(&temp, id), vec!["c", "a", "b"]);
    assert_eq!(model.step_cursor(), Some(0));
}

/// fix2 B1: `a` on the real board must create a task through the exact intent
/// route the running app takes — `handle_board_intent`, which decides the snapshot the
/// same way the live loop does — not through `apply_intent` hand-fed a snapshot the
/// product never supplies. This is the app-loop boundary test the second review asked
/// for: no snapshot is constructed or injected here, only real board intents.
#[test]
fn board_plus_title_enter_creates_one_task_through_the_real_app_intent_route() {
    let temp = TempStore::new("board-a-real-route");
    let mut domain = DomainState::new();
    temp.store.save(&domain).expect("seed empty store");
    let mut model = BoardModel::from_domain(&domain, None);
    let mut save_recovery = SaveRecovery::new();

    assert_eq!(model.input_mode(), BoardInputMode::Normal);

    // `a`: OpenCapture, exactly as NORMAL_KEYMAP binds it.
    let quit = handle_board_intent(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::OpenCapture,
        &mut save_recovery,
        false,
    )
    .expect("open capture");
    assert!(!quit);
    assert_eq!(model.input_mode(), BoardInputMode::QuickAdd);

    // Type a title one key at a time, the way the real keyboard loop feeds it in.
    for ch in "Real app-route capture".chars() {
        handle_board_intent(
            &temp.store,
            &mut domain,
            &mut model,
            BoardIntent::QuickAddInsert(ch),
            &mut save_recovery,
            false,
        )
        .expect("type title");
    }

    // Enter saves and closes the status-row line.
    let quit = handle_board_intent(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::QuickAddSave,
        &mut save_recovery,
        false,
    )
    .expect("save quick add");
    assert!(!quit);
    assert_eq!(
        model.input_mode(),
        BoardInputMode::Normal,
        "a successful capture returns to Normal"
    );
    assert!(
        !save_recovery.is_pending(),
        "a real, writable temp store must not enter save recovery"
    );

    let saved = temp.store.load().expect("load persisted domain");
    let created: Vec<_> = saved
        .tasks()
        .iter()
        .filter(|t| t.title == "Real app-route capture")
        .collect();
    assert_eq!(
        created.len(),
        1,
        "board `+` must create exactly one task through the real app intent path, not zero"
    );
    assert!(
        model.visible_ids().contains(&created[0].id)
            || model.nav_tab() == crate::ui::queue::NavTab::Desk,
        "the board either shows the saved task or keeps the user's destination: \
         a save must not switch tabs to prove where a row went"
    );
}

#[test]
fn selected_text_provenance_survives_standalone_and_board_capture_save_paths() {
    let raw = crate::context::RawHostContext {
        cwd: Some("/tmp/no-repo-selected-capture".into()),
        selected_text: Some("Selected capture".into()),
        ..crate::context::RawHostContext::default()
    };
    let snapshot = crate::context::build_snapshot(&raw, "/tmp/no-repo-selected-capture");
    assert_eq!(snapshot.provenance, ProvenanceOrigin::Selection);

    let standalone = TempStore::new("selected-standalone-capture");
    let mut standalone_domain = DomainState::new();
    let mut capture_model = CaptureModel::from_snapshot(&snapshot);
    assert_eq!(capture_model.title(), "Selected capture");
    apply_capture_intent(
        &mut standalone_domain,
        Some(&standalone.store),
        &snapshot,
        &mut capture_model,
        CaptureIntent::Save,
    )
    .expect("save standalone selected-text capture");
    let saved = standalone.store.load().expect("reload standalone capture");
    assert_eq!(saved.tasks()[0].provenance, ProvenanceOrigin::Selection);

    let board = TempStore::new("selected-board-capture");
    let mut board_domain = DomainState::new();
    let mut board_model = BoardModel::from_domain(&board_domain, None);
    let mut recovery = SaveRecovery::new();
    apply_intent(
        &mut board_domain,
        &mut board_model,
        BoardIntent::OpenCapture,
        Some(&snapshot),
    )
    .expect("open board capture with selected-text snapshot");
    assert_eq!(board_model.quick_add_title_value(), "Selected capture");

    let outcome = apply_board_intent_with_save_recovery(
        &mut board_domain,
        &mut board_model,
        &mut recovery,
        BoardSaveContext {
            baseline: DomainState::new(),
            intent: BoardIntent::QuickAddSave,
            snapshot: None,
        },
        |working| {
            board
                .store
                .reload_merge_save(working)
                .map_err(|error| error.to_string())
        },
    )
    .expect("save board selected-text capture");
    assert_eq!(outcome, IntentOutcome::Persisted);
    let saved = board.store.load().expect("reload board capture");
    assert_eq!(saved.tasks()[0].provenance, ProvenanceOrigin::Selection);
}

#[test]
fn quick_add_project_token_matches_a_project_basename_case_insensitively() {
    let snapshot = InvocationSnapshot {
        default_scope: TaskScope::Project {
            path: "/repos/tsk-board".into(),
        },
        this_repo: Some(PathBuf::from("/repos/tsk-board")),
        title_prefill: None,
        provenance: ProvenanceOrigin::Capture,
    };
    let mut domain = DomainState::new();
    let mut model = BoardModel::from_domain(&domain, snapshot.this_repo.clone());

    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::OpenCapture,
        Some(&snapshot),
    )
    .expect("open quick add");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::QuickAddInsertText("Case insensitive scope !p TSK-Board".into()),
        Some(&snapshot),
    )
    .expect("type title and scope token");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::QuickAddSave,
        Some(&snapshot),
    )
    .expect("save quick add");

    let task = domain.tasks().first().expect("quick add creates a task");
    assert_eq!(task.title, "Case insensitive scope");
    assert_eq!(
        task.scope,
        TaskScope::Project {
            path: "/repos/tsk-board".into()
        }
    );
}

#[test]
fn quick_add_refusals_keep_the_line_open_and_esc_drops_their_message() {
    let snapshot = InvocationSnapshot {
        default_scope: TaskScope::Global,
        this_repo: None,
        title_prefill: None,
        provenance: ProvenanceOrigin::Capture,
    };
    let mut domain = DomainState::new();
    let mut model = BoardModel::from_domain(&domain, None);

    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::OpenCapture,
        Some(&snapshot),
    )
    .expect("open quick add");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::QuickAddSave,
        Some(&snapshot),
    )
    .expect("reject empty title");
    assert_eq!(model.input_mode(), BoardInputMode::QuickAdd);
    assert_eq!(model.message(), Some(TITLE_REQUIRED_MESSAGE));

    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::CancelQuickAdd,
        Some(&snapshot),
    )
    .expect("close refused quick add");
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    assert_eq!(model.message(), None, "no refusal leaks onto the board");

    apply_intent(&mut domain, &mut model, BoardIntent::OpenCapture, None)
        .expect("open snapshot-less quick add");
    apply_intent(&mut domain, &mut model, BoardIntent::QuickAddSave, None)
        .expect("refuse unavailable capture context");
    assert_eq!(model.input_mode(), BoardInputMode::QuickAdd);
    assert_eq!(
        model.message(),
        Some("capture context unavailable; press Esc and try again")
    );
}

#[test]
fn expanded_quick_add_save_recovery_cancel_keeps_the_complete_draft_stash() {
    use std::fs;

    let dir = temp_state_dir("expanded-quick-add-save-recovery");
    let blocked = dir.join("not-a-directory");
    fs::write(&blocked, "not a state directory").expect("blocking file");
    let store = TaskStore::new(&blocked);
    let snapshot = InvocationSnapshot {
        default_scope: TaskScope::Global,
        this_repo: Some(PathBuf::from("/repos/chosen")),
        title_prefill: Some("Retained title".into()),
        provenance: ProvenanceOrigin::Capture,
    };
    let mut domain = DomainState::new();
    let mut model = BoardModel::from_domain(&domain, snapshot.this_repo.clone());
    let mut recovery = SaveRecovery::new();

    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::OpenCapture,
        Some(&snapshot),
    )
    .expect("open quick add");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::ExpandQuickAdd,
        Some(&snapshot),
    )
    .expect("expand quick add");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::EditInsertText("retained notes".into()),
        Some(&snapshot),
    )
    .expect("write notes");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::FocusFormField(CaptureField::Scope),
        Some(&snapshot),
    )
    .expect("focus scope");
    // Startup inside a repo opens that project's board, so quick-add starts
    // scoped to it; cycling moves to the next option (the desk).
    assert_eq!(
        model.form_scope(),
        Some(&TaskScope::Project {
            path: "/repos/chosen".into()
        }),
        "quick-add inherits the invocation project as its destination"
    );
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::FormCycleScope,
        Some(&snapshot),
    )
    .expect("cycle scope");
    assert_eq!(model.form_scope(), Some(&TaskScope::Global));

    let outcome = apply_board_intent_with_save_recovery(
        &mut domain,
        &mut model,
        &mut recovery,
        BoardSaveContext {
            baseline: DomainState::new(),
            intent: BoardIntent::ConfirmEdit,
            snapshot: Some(&snapshot),
        },
        |working| store.save(working).map_err(|error| error.to_string()),
    )
    .expect("failed save enters recovery");
    assert_eq!(outcome, IntentOutcome::None);
    assert!(recovery.is_pending());
    assert!(
        model.board_form_open(),
        "recovery retains the expanded form"
    );

    apply_board_intent_with_save_recovery(
        &mut domain,
        &mut model,
        &mut recovery,
        BoardSaveContext {
            baseline: DomainState::new(),
            intent: BoardIntent::CancelSave,
            snapshot: None,
        },
        |_| panic!("CancelSave must not persist"),
    )
    .expect("cancel failed save");

    assert_eq!(model.input_mode(), BoardInputMode::QuickAdd);
    assert_eq!(model.quick_add_title_value(), "Retained title");
    assert!(
        model.board_form_open(),
        "complete expanded draft remains stashed"
    );
    assert_eq!(
        model.form_scope(),
        Some(&TaskScope::Global),
        "the stashed draft keeps the scope the user chose"
    );
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::ExpandQuickAdd,
        Some(&snapshot),
    )
    .expect("reopen retained draft");
    assert_eq!(model.input_mode(), BoardInputMode::EditNotes);
    assert_eq!(model.edit_buffer(), "retained notes");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn confirmed_expanded_quick_add_clears_the_form_and_selects_the_new_task() {
    let temp = TempStore::new("confirmed-expanded-quick-add");
    let snapshot = InvocationSnapshot {
        default_scope: TaskScope::Global,
        this_repo: None,
        title_prefill: Some("Expanded saved task".into()),
        provenance: ProvenanceOrigin::Capture,
    };
    let mut domain = DomainState::new();
    let mut model = BoardModel::from_domain(&domain, None);
    let mut recovery = SaveRecovery::new();

    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::OpenCapture,
        Some(&snapshot),
    )
    .expect("open quick add");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::ExpandQuickAdd,
        Some(&snapshot),
    )
    .expect("expand quick add");
    let outcome = apply_board_intent_with_save_recovery(
        &mut domain,
        &mut model,
        &mut recovery,
        BoardSaveContext {
            baseline: DomainState::new(),
            intent: BoardIntent::ConfirmEdit,
            snapshot: Some(&snapshot),
        },
        |working| temp.store.save(working).map_err(|error| error.to_string()),
    )
    .expect("save expanded quick add");

    let id = domain.tasks()[0].id;
    assert_eq!(outcome, IntentOutcome::Persisted);
    assert!(!recovery.is_pending());
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    assert!(!model.board_form_open());
    assert_eq!(model.selected_id(), Some(id));
}

/// Quick capture (prefix+c) seeds the popup with the expanded quick-add page and the
/// cursor in Title, snapshot defaults intact. The board's `+` then `Tab` keeps its
/// Notes focus; the popup opens on the title so a name can be typed immediately.
#[test]
fn quick_capture_seeds_the_expanded_draft_page_with_snapshot_defaults() {
    let snapshot = InvocationSnapshot {
        default_scope: TaskScope::Global,
        this_repo: None,
        title_prefill: Some("Popup draft".into()),
        provenance: ProvenanceOrigin::Selection,
    };
    let mut domain = DomainState::new();
    let mut model = BoardModel::from_domain(&domain, None);
    seed_quick_capture(&mut domain, &mut model, &snapshot);

    assert_eq!(model.quick_add_title_value(), "Popup draft");
    assert_eq!(model.form_focus(), Some(CaptureField::Title));
    assert_eq!(
        model.input_mode(),
        BoardInputMode::EditTitle,
        "the popup opens with the cursor in the title"
    );
    assert!(model.board_form_open(), "the expanded page owns the popup");
    assert!(!quick_capture_finished(&model), "the session is live");
    assert!(domain.tasks().is_empty(), "seeding never creates a task");
}

/// The popup frame is the task-page takeover painting the expanded draft, not the
/// legacy capture form card.
#[test]
fn quick_capture_popup_paints_the_task_page_takeover() {
    let snapshot = InvocationSnapshot {
        default_scope: TaskScope::Global,
        this_repo: None,
        title_prefill: Some("Popup paint".into()),
        provenance: ProvenanceOrigin::Capture,
    };
    let mut domain = DomainState::new();
    let mut model = BoardModel::from_domain(&domain, None);
    seed_quick_capture(&mut domain, &mut model, &snapshot);

    // Also cover a smaller 50x16 viewport above the compact board's
    // 40x10 operable floor, so the takeover stays readable there.
    let width = 50u16;
    let height = 16u16;
    let backend = ratatui_core::backend::TestBackend::new(width, height);
    let mut terminal = ratatui_core::terminal::Terminal::new(backend).expect("terminal");
    terminal
        .draw(|frame| {
            crate::ui::board::draw_board(frame, &model);
        })
        .expect("draw popup frame");
    let buffer = terminal.backend().buffer().clone();
    let rows: Vec<String> = (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer.cell((x, y)).expect("cell").symbol())
                .collect()
        })
        .collect();
    let frame_text = rows.join("\n");
    assert!(
        frame_text.contains("+ step"),
        "expanded page must paint its step target"
    );
    assert!(
        frame_text.contains("Popup paint"),
        "the prefill paints on the page: {frame_text}"
    );
    assert!(
        frame_text.contains("desk"),
        "the snapshot's default destination paints: {frame_text}"
    );
}

#[test]
fn quick_capture_save_persists_and_ends_the_popup_session() {
    let temp = TempStore::new("quick-capture-popup-save");
    let snapshot = InvocationSnapshot {
        default_scope: TaskScope::Global,
        this_repo: None,
        title_prefill: Some("Popup saved task".into()),
        provenance: ProvenanceOrigin::Capture,
    };
    let mut domain = DomainState::new();
    let mut model = BoardModel::from_domain(&domain, None);
    let mut recovery = SaveRecovery::new();
    seed_quick_capture(&mut domain, &mut model, &snapshot);

    let outcome = apply_board_intent_with_save_recovery(
        &mut domain,
        &mut model,
        &mut recovery,
        BoardSaveContext {
            baseline: DomainState::new(),
            intent: BoardIntent::ConfirmEdit,
            snapshot: Some(&snapshot),
        },
        |working| {
            temp.store
                .reload_merge_save(working)
                .map_err(|e| e.to_string())
        },
    )
    .expect("save the popup draft");

    assert_eq!(outcome, IntentOutcome::Persisted);
    assert!(!recovery.is_pending());
    assert!(
        quick_capture_finished(&model),
        "a persisted save closes the popup"
    );
    assert_eq!(temp.store.load().expect("reload").tasks().len(), 1);
}

#[test]
fn quick_capture_cancel_closes_without_creating_a_task() {
    let snapshot = InvocationSnapshot {
        default_scope: TaskScope::Global,
        this_repo: None,
        title_prefill: Some("Popup cancelled".into()),
        provenance: ProvenanceOrigin::Capture,
    };
    let mut domain = DomainState::new();
    let mut model = BoardModel::from_domain(&domain, None);
    seed_quick_capture(&mut domain, &mut model, &snapshot);

    // Esc first returns to the retained one-line draft (the board's existing flow).
    apply_intent(&mut domain, &mut model, BoardIntent::CancelEdit, None)
        .expect("cancel the page back to the line");
    assert!(!quick_capture_finished(&model), "the line is still open");
    assert!(domain.tasks().is_empty());

    // Second Esc discards the line and ends the session.
    apply_intent(&mut domain, &mut model, BoardIntent::CancelQuickAdd, None)
        .expect("discard the draft line");
    assert!(quick_capture_finished(&model), "cancel closes the popup");
    assert!(domain.tasks().is_empty(), "cancel creates nothing");
}

/// The popup's Esc on the expanded draft is one press: the whole draft is discarded
/// and the session ends, instead of the board's fallback to the retained one-line
/// draft.
#[test]
fn popup_step_escape_keeps_the_parent_draft() {
    let temp = TempStore::new("popup-step-escape");
    let snapshot = InvocationSnapshot {
        default_scope: TaskScope::Global,
        this_repo: None,
        title_prefill: Some("retained title".into()),
        provenance: ProvenanceOrigin::Capture,
    };
    let mut domain = DomainState::new();
    let mut model = BoardModel::from_domain(&domain, None);
    let mut recovery = SaveRecovery::new();
    seed_quick_capture(&mut domain, &mut model, &snapshot);
    for intent in [
        BoardIntent::BeginAddStep,
        BoardIntent::EditInsertText("unsaved step".into()),
    ] {
        apply_intent(&mut domain, &mut model, intent, None).unwrap();
    }
    let intent = crate::ui::input::map_key(
        model.input_mode(),
        crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        ),
    )
    .expect("Escape maps");
    let quit = handle_board_intent(
        &temp.store,
        &mut domain,
        &mut model,
        intent,
        &mut recovery,
        true,
    )
    .unwrap();
    assert!(!quit);
    assert!(model.expanded_capture_open());
    assert_eq!(model.quick_add_title_value(), "retained title");
    assert!(!quick_capture_finished(&model));
}

#[test]
fn quick_capture_esc_on_the_expanded_draft_closes_the_popup_in_one_press() {
    let temp = TempStore::new("quick-capture-popup-esc");
    let snapshot = InvocationSnapshot {
        default_scope: TaskScope::Global,
        this_repo: None,
        title_prefill: Some("Popup esc".into()),
        provenance: ProvenanceOrigin::Capture,
    };
    let mut domain = DomainState::new();
    let mut model = BoardModel::from_domain(&domain, None);
    let mut recovery = SaveRecovery::new();
    seed_quick_capture(&mut domain, &mut model, &snapshot);

    let quit = handle_board_intent(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::CancelEdit,
        &mut recovery,
        true,
    )
    .expect("cancel the popup draft");

    assert!(quit, "one Esc closes the popup");
    assert!(
        quick_capture_finished(&model),
        "the expanded page and the retained line are both gone"
    );
    assert!(domain.tasks().is_empty(), "Esc creates nothing");
}

/// The board keeps its two-press Esc: the expanded page falls back to the retained
/// one-line draft, only the second press discards it, and no cancel quits the board.
#[test]
fn board_esc_from_the_expanded_page_still_returns_to_the_retained_line() {
    let temp = TempStore::new("board-expanded-esc");
    let snapshot = InvocationSnapshot {
        default_scope: TaskScope::Global,
        this_repo: None,
        title_prefill: Some("Board esc".into()),
        provenance: ProvenanceOrigin::Capture,
    };
    let mut domain = DomainState::new();
    let mut model = BoardModel::from_domain(&domain, None);
    let mut recovery = SaveRecovery::new();
    seed_quick_capture(&mut domain, &mut model, &snapshot);

    let quit = handle_board_intent(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::CancelEdit,
        &mut recovery,
        false,
    )
    .expect("cancel the page");

    assert!(!quit);
    assert!(model.quick_add_open(), "the one-line draft is retained");
    assert!(
        model.board_form_open(),
        "the page stays stashed so Tab can restore it"
    );
    assert_eq!(model.input_mode(), BoardInputMode::QuickAdd);

    let quit = handle_board_intent(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::CancelQuickAdd,
        &mut recovery,
        false,
    )
    .expect("discard the line");
    assert!(!quit, "a draft cancel never quits the board");
    assert!(domain.tasks().is_empty());
}

#[test]
fn quick_capture_failed_save_keeps_the_editable_draft_in_recovery() {
    let snapshot = InvocationSnapshot {
        default_scope: TaskScope::Global,
        this_repo: None,
        title_prefill: Some("Popup recovery".into()),
        provenance: ProvenanceOrigin::Capture,
    };
    let mut domain = DomainState::new();
    let mut model = BoardModel::from_domain(&domain, None);
    let mut recovery = SaveRecovery::new();
    seed_quick_capture(&mut domain, &mut model, &snapshot);

    let outcome = apply_board_intent_with_save_recovery(
        &mut domain,
        &mut model,
        &mut recovery,
        BoardSaveContext {
            baseline: DomainState::new(),
            intent: BoardIntent::ConfirmEdit,
            snapshot: Some(&snapshot),
        },
        |_| Err("disk full".to_string()),
    )
    .expect("the failed save stays in the popup");

    assert_eq!(outcome, IntentOutcome::None);
    assert!(recovery.is_pending());
    assert!(
        !quick_capture_finished(&model),
        "a failed save keeps the popup"
    );
    assert!(model.board_form_open(), "the draft stays editable");

    // Cancel restores the baseline and returns to the retained line; the session is
    // still live until the draft itself is discarded.
    apply_board_intent_with_save_recovery(
        &mut domain,
        &mut model,
        &mut recovery,
        BoardSaveContext {
            baseline: DomainState::new(),
            intent: BoardIntent::CancelSave,
            snapshot: None,
        },
        |working| unreachable!("cancelling recovery never persists: {working:?}"),
    )
    .expect("cancel the failed save");
    assert!(!recovery.is_pending());
    assert!(!quick_capture_finished(&model));
    assert!(domain.tasks().is_empty(), "the baseline has no new task");

    apply_intent(&mut domain, &mut model, BoardIntent::CancelQuickAdd, None)
        .expect("discard the draft line");
    assert!(quick_capture_finished(&model));
}

/// Without a snapshot, quick-add save must neither call `capture_save` nor report
/// `Persist`. It keeps its draft and says why.
#[test]
fn quick_add_save_without_a_capture_snapshot_neither_saves_nor_reports_persist() {
    let mut domain = DomainState::new();
    let mut model = BoardModel::from_domain(&domain, None);
    apply_intent(&mut domain, &mut model, BoardIntent::OpenCapture, None)
        .expect("open quick add with no snapshot");
    assert_eq!(model.input_mode(), BoardInputMode::QuickAdd);

    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::QuickAddInsert('x'),
        None,
    )
    .expect("type into title");

    let outcome = apply_intent(&mut domain, &mut model, BoardIntent::QuickAddSave, None)
        .expect("confirm without a snapshot");

    assert_eq!(
        outcome,
        IntentOutcome::None,
        "a snapshot-less confirm must not claim Persist"
    );
    assert!(domain.tasks().is_empty(), "nothing was ever saved");
    assert_eq!(
        model.input_mode(),
        BoardInputMode::QuickAdd,
        "quick add stays open so the draft is not lost"
    );
    assert_eq!(
        model.quick_add_title_value(),
        "x",
        "the draft the user typed must survive the refusal"
    );
    assert!(
        model.message().is_some(),
        "the refusal must say why, not silently no-op"
    );
}
