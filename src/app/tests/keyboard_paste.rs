use super::*;

/// Every board state whose input mode is a modal surface, each already open when the
/// pane shrinks below the resize floor.
#[allow(clippy::type_complexity)]
#[test]
fn task_page_view_mode_routes_keys_through_the_page_keymap_not_the_form_field_map() {
    let (mut domain, mut model) = board_with_one_task();
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("open page");
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
    assert!(model.board_form_open(), "the page keeps its form open");

    for (key, expected) in [
        (
            KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL),
            BoardIntent::BeginEditTitle,
        ),
        (
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
            BoardIntent::SetStatus(HumanStatus::Ready),
        ),
        (
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
            BoardIntent::Complete,
        ),
        (
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
            BoardIntent::PrimaryVerb,
        ),
    ] {
        assert_eq!(
            board_keyboard_intent(&model, BoardInputMode::TaskPage, key),
            Some(expected.clone()),
            "page view mode must route {key:?} through the page keymap"
        );
    }

    // A focused field hands back to the form field map: bare characters insert.
    apply_intent(&mut domain, &mut model, BoardIntent::BeginEditTitle, None)
        .expect("enter title edit");
    assert_eq!(model.input_mode(), BoardInputMode::EditTitle);
    assert_eq!(
        board_keyboard_intent(
            &model,
            BoardInputMode::EditTitle,
            KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE)
        ),
        Some(BoardIntent::EditInsert('e'))
    );
}

#[test]
fn task_and_expanded_capture_edit_rings_follow_footer_order_in_both_directions() {
    let mut domain = DomainState::new();
    domain
        .create(
            "ring task",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("task");
    let mut task = BoardModel::from_domain(&domain, None);
    apply_intent(&mut domain, &mut task, BoardIntent::OpenTaskPage, None).expect("page");
    apply_intent(&mut domain, &mut task, BoardIntent::BeginEditTitle, None).expect("edit");
    assert_eq!(task.input_mode(), BoardInputMode::EditTitle);
    for expected in [
        BoardInputMode::EditNotes,
        BoardInputMode::TaskPage,
        BoardInputMode::EditAssignee,
        BoardInputMode::SelectBase,
        BoardInputMode::SelectCheckout,
        BoardInputMode::SelectDue,
        BoardInputMode::SelectAfter,
        BoardInputMode::SelectThread,
        BoardInputMode::EditScope,
        BoardInputMode::EditTitle,
    ] {
        apply_intent(&mut domain, &mut task, BoardIntent::FormFocusNext, None).expect("tab");
        assert_eq!(task.input_mode(), expected);
    }
    for expected in [
        BoardInputMode::EditScope,
        BoardInputMode::SelectThread,
        BoardInputMode::SelectAfter,
        BoardInputMode::SelectDue,
        BoardInputMode::SelectCheckout,
        BoardInputMode::SelectBase,
        BoardInputMode::EditAssignee,
        BoardInputMode::TaskPage,
        BoardInputMode::EditNotes,
        BoardInputMode::EditTitle,
    ] {
        apply_intent(&mut domain, &mut task, BoardIntent::FormFocusPrev, None).expect("shift tab");
        assert_eq!(task.input_mode(), expected);
    }

    let mut capture_domain = DomainState::new();
    let mut capture = BoardModel::from_domain(&capture_domain, None);
    apply_intent(
        &mut capture_domain,
        &mut capture,
        BoardIntent::OpenCapture,
        None,
    )
    .expect("open quick add");
    apply_intent(
        &mut capture_domain,
        &mut capture,
        BoardIntent::ExpandQuickAdd,
        None,
    )
    .expect("expand quick add");
    assert_eq!(capture.input_mode(), BoardInputMode::EditNotes);
    for expected in [
        BoardInputMode::CapturePage,
        BoardInputMode::EditAssignee,
        BoardInputMode::SelectBase,
        BoardInputMode::SelectCheckout,
        BoardInputMode::EditDue,
        BoardInputMode::SelectAfter,
        BoardInputMode::EditThread,
        BoardInputMode::EditScope,
        BoardInputMode::EditTitle,
    ] {
        apply_intent(
            &mut capture_domain,
            &mut capture,
            BoardIntent::FormFocusNext,
            None,
        )
        .expect("capture tab");
        assert_eq!(capture.input_mode(), expected);
    }
}

#[test]
fn expanded_quick_add_step_selection_cannot_reach_the_hidden_board() {
    let mut domain = DomainState::new();
    let id = domain
        .create(
            "behind the draft",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create hidden board task");
    let mut model = BoardModel::from_domain(&domain, None);
    apply_intent(&mut domain, &mut model, BoardIntent::OpenCapture, None).expect("open quick add");
    apply_intent(&mut domain, &mut model, BoardIntent::ExpandQuickAdd, None)
        .expect("expand quick add");
    apply_intent(&mut domain, &mut model, BoardIntent::FormFocusNext, None).expect("select + step");
    apply_intent(&mut domain, &mut model, BoardIntent::BeginAddStep, None)
        .expect("open first step");
    for text in ["first", "second"] {
        for character in text.chars() {
            apply_intent(
                &mut domain,
                &mut model,
                BoardIntent::EditInsert(character),
                None,
            )
            .expect("type step");
        }
        apply_intent(&mut domain, &mut model, BoardIntent::ConfirmEdit, None)
            .expect("stage step and open next");
    }
    apply_intent(&mut domain, &mut model, BoardIntent::CancelEdit, None)
        .expect("close empty next step");
    apply_intent(&mut domain, &mut model, BoardIntent::FormFocusNext, None)
        .expect("select first staged step");
    assert_eq!(model.input_mode(), BoardInputMode::CapturePage);
    for key in [
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    ] {
        let intent = board_keyboard_intent(&model, model.input_mode(), key);
        if let Some(intent) = intent {
            apply_intent(&mut domain, &mut model, intent, None).expect("capture owns key");
        }
        assert!(
            model.capture_draft_open(),
            "{key:?} keeps the capture draft"
        );
        assert_ne!(
            domain
                .tasks()
                .iter()
                .find(|task| task.id == id)
                .expect("hidden task")
                .status,
            HumanStatus::Done,
            "{key:?} does not mutate hidden task"
        );
    }
}

/// A form can remain allocated while a popup or view owns the resolved input mode. The
/// keyboard must hand keys to the form only in its genuine field/dropdown modes, never just
/// because `form_focus()` is present.
#[test]
fn board_keyboard_uses_the_form_mapper_only_for_form_field_and_dropdown_modes() {
    let (mut domain, mut model) = board_with_one_task();
    apply_intent(&mut domain, &mut model, BoardIntent::BeginEditTitle, None)
        .expect("open task form");
    assert!(model.board_form_open());

    for mode in [BoardInputMode::EditTitle, BoardInputMode::EditNotes] {
        assert_eq!(
            board_keyboard_intent(
                &model,
                mode,
                KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)
            ),
            Some(BoardIntent::FormFocusNext),
            "{mode:?} must route through the shared form mapper"
        );
    }
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::FocusFormField(CaptureField::Scope),
        None,
    )
    .expect("focus scope field");
    assert_eq!(
        board_keyboard_intent(
            &model,
            BoardInputMode::EditScope,
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)
        ),
        Some(BoardIntent::FormCycleScope),
        "EditScope must route through the shared form mapper"
    );
    assert_eq!(
        board_keyboard_intent(
            &model,
            BoardInputMode::FormDropdown,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)
        ),
        Some(BoardIntent::FormDropdownNext),
        "the form scope dropdown must route through the shared form mapper"
    );

    // These modes may overlay an open form, but their own map must win. Each key is one the
    // form mapper would handle differently, so this is an allowlist regression guard rather
    // than a test of identical fallthroughs.
    for (mode, code, expected) in [
        (
            BoardInputMode::Normal,
            KeyCode::Char('r'),
            Some(BoardIntent::BeginReply),
        ),
        (
            BoardInputMode::TaskPage,
            KeyCode::Char('e'),
            Some(BoardIntent::BeginEditTitle),
        ),
        (
            BoardInputMode::ProjectPicker,
            KeyCode::Char('q'),
            Some(BoardIntent::CancelProjectPicker),
        ),
        (
            BoardInputMode::SaveRecovery,
            KeyCode::Char('r'),
            Some(BoardIntent::RetrySave),
        ),
        (
            BoardInputMode::Palette,
            KeyCode::Char('r'),
            Some(BoardIntent::CommandQueryInsert('r')),
        ),
        (
            BoardInputMode::Help,
            KeyCode::Char('r'),
            Some(BoardIntent::HelpQueryInsert('r')),
        ),
        (
            BoardInputMode::Help,
            KeyCode::Esc,
            Some(BoardIntent::CloseLayer),
        ),
    ] {
        let mods = if mode == BoardInputMode::TaskPage {
            KeyModifiers::CONTROL
        } else {
            KeyModifiers::NONE
        };
        assert_eq!(
            board_keyboard_intent(&model, mode, KeyEvent::new(code, mods)),
            expected,
            "{mode:?} must not be swallowed by the open form"
        );
    }
}

#[test]
fn mark_mode_does_not_shadow_text_entry_or_save_recovery_keys() {
    let (mut domain, mut model) = board_with_one_task();
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleMarkMode, None)
        .expect("enter mark mode");
    apply_intent(&mut domain, &mut model, BoardIntent::OpenCapture, None)
        .expect("open quick add while marks remain available");
    assert!(model.mark_mode_active());
    assert_eq!(model.input_mode(), BoardInputMode::QuickAdd);
    assert_eq!(
        board_keyboard_intent(
            &model,
            model.input_mode(),
            KeyEvent::new(KeyCode::Char('M'), KeyModifiers::SHIFT)
        ),
        Some(BoardIntent::QuickAddInsert('M'))
    );

    model.begin_save_recovery("injected save failure");
    assert_eq!(
        board_keyboard_intent(
            &model,
            model.input_mode(),
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
        ),
        Some(BoardIntent::CancelSave),
        "save recovery must remain escapable while mark mode is retained"
    );
}

/// SaveRecovery outranks an open form, so Retry and both Cancel keys must retain the only
/// routes that can resolve a failed save.
#[test]
fn save_recovery_with_an_open_form_routes_r_c_and_esc_to_its_own_mapper() {
    let (mut domain, mut model) = board_with_one_task();
    apply_intent(&mut domain, &mut model, BoardIntent::BeginEditTitle, None)
        .expect("open task form");
    model.begin_save_recovery("injected save failure");
    assert!(
        model.board_form_open(),
        "save recovery retains the failed form"
    );
    assert_eq!(model.input_mode(), BoardInputMode::SaveRecovery);

    for (code, expected) in [
        (KeyCode::Char('r'), BoardIntent::RetrySave),
        (KeyCode::Char('c'), BoardIntent::CancelSave),
        (KeyCode::Esc, BoardIntent::CancelSave),
    ] {
        assert_eq!(
            board_keyboard_intent(
                &model,
                model.input_mode(),
                KeyEvent::new(code, KeyModifiers::NONE)
            ),
            Some(expected),
            "SaveRecovery must own {code:?} while a form stays open"
        );
    }
}

/// Bare Enter on a selected block option opens the prefilled reply box, which then types
/// letters such as a capital M.
#[test]
fn enter_on_a_block_option_resolves_to_reply_with_option_at_the_keyboard_boundary() {
    use crate::ui::board::apply_intent;

    let (mut domain, mut model) = board_fixture("Asked", None);
    let id = model.selected_id().expect("task");
    domain
        .block(
            id,
            crate::domain::BlockDraft {
                options: vec!["yes".into()],
                ..Default::default()
            },
            "claude",
        )
        .expect("block");
    model.sync_from_domain(&domain);
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("open");
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    apply_intent(&mut domain, &mut model, BoardIntent::FormFocusNext, None).expect("tab");
    assert_eq!(
        board_keyboard_intent(&model, BoardInputMode::TaskPage, enter),
        Some(BoardIntent::OpenOnPicker),
        "Enter on the heading opens the waiting-on picker"
    );
    apply_intent(&mut domain, &mut model, BoardIntent::FormFocusNext, None).expect("tab");
    let intent =
        board_keyboard_intent(&model, BoardInputMode::TaskPage, enter).expect("enter on an option");
    assert_eq!(intent, BoardIntent::ReplyWithOption);
    apply_intent(&mut domain, &mut model, intent, None).expect("reply");
    assert_eq!(model.input_mode(), BoardInputMode::EditReply);
    assert_eq!(model.reply_draft(), Some("yes"));
    let capital_m = KeyEvent::new(KeyCode::Char('M'), KeyModifiers::SHIFT);
    assert_eq!(
        board_keyboard_intent(&model, BoardInputMode::EditReply, capital_m),
        Some(BoardIntent::EditInsert('M')),
        "the reply box types a capital M"
    );
}

/// With mark mode on, the block card and the reply box own capital M and Esc: typing
/// `Meeting…` never toggles mark mode, and Esc cancels the surface, never the marked set
/// the card captured.
#[test]
fn mark_mode_keys_belong_to_the_block_card_and_the_reply_box() {
    use crate::ui::board::apply_intent;

    let (mut domain, mut model) = board_fixture("Asked", None);
    let id = model.selected_id().expect("task");
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleMarkMode, None).expect("mark");
    apply_intent(&mut domain, &mut model, BoardIntent::MarkToggle, None).expect("mark one");
    assert_eq!(model.marked_count(), 1);
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleBlock, None).expect("card");
    assert_eq!(model.input_mode(), BoardInputMode::BlockCard);
    let capital_m = KeyEvent::new(KeyCode::Char('M'), KeyModifiers::SHIFT);
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(
        board_keyboard_intent(&model, BoardInputMode::BlockCard, capital_m),
        Some(BoardIntent::EditInsert('M')),
        "the card's why types a capital M"
    );
    let cancel = board_keyboard_intent(&model, BoardInputMode::BlockCard, esc);
    assert_eq!(cancel, Some(BoardIntent::BlockCardCancel));
    apply_intent(&mut domain, &mut model, BoardIntent::BlockCardCancel, None).expect("esc");
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    assert!(
        model.mark_mode_active() && model.marked_count() == 1,
        "Esc kept the marks"
    );

    domain
        .block(id, crate::domain::BlockDraft::default(), "claude")
        .expect("block");
    model.sync_from_domain(&domain);
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("open");
    apply_intent(&mut domain, &mut model, BoardIntent::BeginReply, None).expect("reply");
    assert_eq!(model.input_mode(), BoardInputMode::EditReply);
    assert!(model.mark_mode_active(), "the marks are still armed");
    assert_eq!(
        board_keyboard_intent(&model, BoardInputMode::EditReply, capital_m),
        Some(BoardIntent::EditInsert('M'))
    );
    let reply_esc = board_keyboard_intent(&model, BoardInputMode::EditReply, esc);
    assert_ne!(reply_esc, Some(BoardIntent::MarkClear));
    assert_eq!(
        reply_esc,
        crate::ui::input::map_key(BoardInputMode::EditReply, esc),
        "Esc is the reply box's own cancel"
    );
}

/// Bare Enter on the task page becomes `ToggleStep` only while a stored step is
/// selected. Resolved here, at the keyboard boundary, so the persisting intent is
/// classified before the save baseline loads; everywhere else Enter keeps its route.
#[test]
fn bare_enter_on_a_stored_step_resolves_to_toggle_step_at_the_keyboard_boundary() {
    use crate::ui::board::apply_intent;

    let (mut domain, mut model) = board_fixture("Stepped", None);
    let id = model.selected_id().expect("task");
    domain.add_step(id, "alpha").expect("step");
    domain.add_step(id, "bravo").expect("step");
    model.sync_from_domain(&domain);
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);

    // Board: Enter opens the page.
    assert_eq!(
        board_keyboard_intent(&model, BoardInputMode::Normal, enter),
        Some(BoardIntent::OpenTaskPage)
    );
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("open");
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);

    // Page with no step selected: Enter is still the page route.
    assert!(!model.stored_step_selected());
    assert_eq!(
        board_keyboard_intent(&model, BoardInputMode::TaskPage, enter),
        Some(BoardIntent::OpenTaskPage)
    );

    // Tab selects the first stored step: Enter now toggles it.
    apply_intent(&mut domain, &mut model, BoardIntent::FormFocusNext, None).expect("tab");
    assert!(model.stored_step_selected());
    let intent =
        board_keyboard_intent(&model, BoardInputMode::TaskPage, enter).expect("enter on a step");
    assert_eq!(intent, BoardIntent::ToggleStep);
    assert!(board_intent_may_persist(&model, &intent));
    apply_intent(&mut domain, &mut model, intent, None).expect("toggle");
    assert!(domain.get(id).expect("task").steps[0].done, "alpha toggled");
    assert_eq!(
        domain.get(id).expect("task").status,
        HumanStatus::Open,
        "task status untouched"
    );

    // On the trailing `+ step` target Enter keeps its add route (not a toggle).
    apply_intent(&mut domain, &mut model, BoardIntent::FormFocusNext, None).expect("bravo");
    apply_intent(&mut domain, &mut model, BoardIntent::FormFocusNext, None).expect("+ step");
    assert!(!model.stored_step_selected());
    assert_eq!(
        board_keyboard_intent(&model, BoardInputMode::TaskPage, enter),
        Some(BoardIntent::OpenTaskPage)
    );

    // Past `+ step` the collapsed PAPER TRAIL heading takes Enter, then Tab wraps.
    apply_intent(&mut domain, &mut model, BoardIntent::FormFocusNext, None).expect("trail");
    assert_eq!(
        board_keyboard_intent(&model, BoardInputMode::TaskPage, enter),
        Some(BoardIntent::ToggleTrail)
    );
    // Shift+Enter never becomes a toggle.
    apply_intent(&mut domain, &mut model, BoardIntent::FormFocusNext, None).expect("wrap");
    assert!(model.stored_step_selected());
    assert_ne!(
        board_keyboard_intent(
            &model,
            BoardInputMode::TaskPage,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)
        ),
        Some(BoardIntent::ToggleStep)
    );
}

#[test]
fn navigation_digits_route_from_project_focus_and_preserve_input_interception() {
    let (mut domain, _) = board_fixture("digits", None);
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from("/repos/alpha")));
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::ProjectBoard),
        None,
    )
    .expect("project board");
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    assert_eq!(
        board_keyboard_intent(&model, BoardInputMode::Normal, key(KeyCode::Char('1'))),
        Some(BoardIntent::SelectNavTab(NavTab::Desk))
    );
    assert_eq!(
        board_keyboard_intent(&model, BoardInputMode::Normal, key(KeyCode::Char('2'))),
        Some(BoardIntent::SelectNavTab(NavTab::ProjectBoard))
    );
    assert_eq!(
        board_keyboard_intent(&model, BoardInputMode::Normal, key(KeyCode::Char('3'))),
        Some(BoardIntent::SelectNavTab(NavTab::Projects))
    );
    apply_intent(&mut domain, &mut model, BoardIntent::BeginEditTitle, None).expect("edit");
    assert!(matches!(
        board_keyboard_intent(&model, BoardInputMode::EditTitle, key(KeyCode::Char('1'))),
        Some(BoardIntent::EditInsert('1'))
    ));
}

/// The footer's `runs on` has the form's keys, on a stored task and on a new one.
#[test]
fn a_selected_environment_field_keeps_the_keys_of_the_form() {
    let mut domain = DomainState::new();
    let vps = crate::domain::EnvId::parse("vps-1").expect("id");
    domain.register_environment(&vps, "vps").expect("env");
    let origin = ProvenanceOrigin::Manual;
    domain
        .create("sent task", None, TaskScope::Global, origin, None)
        .expect("task");
    let field = CaptureField::Env;
    for open in [
        [BoardIntent::OpenTaskPage, BoardIntent::BeginEditTitle],
        [BoardIntent::OpenCapture, BoardIntent::ExpandQuickAdd],
    ] {
        let mut model = BoardModel::from_domain(&domain, None);
        for intent in open.into_iter().chain([BoardIntent::FocusFormField(field)]) {
            apply_intent(&mut domain, &mut model, intent, None).expect("open");
        }
        let mode = model.input_mode();
        assert_eq!(mode, BoardInputMode::SelectEnv);
        for (code, modifiers, intent) in [
            (
                KeyCode::Enter,
                KeyModifiers::NONE,
                BoardIntent::OpenEnvPicker,
            ),
            (KeyCode::Tab, KeyModifiers::NONE, BoardIntent::FormFocusNext),
            (
                KeyCode::BackTab,
                KeyModifiers::SHIFT,
                BoardIntent::FormFocusPrev,
            ),
            (
                KeyCode::Enter,
                KeyModifiers::SHIFT,
                BoardIntent::ConfirmEdit,
            ),
            (KeyCode::Esc, KeyModifiers::NONE, BoardIntent::CancelEdit),
        ] {
            let key = KeyEvent::new(code, modifiers);
            assert_eq!(board_keyboard_intent(&model, mode, key), Some(intent));
        }
    }
}

#[test]
fn projects_search_owns_bound_keys_paste_and_mouse_focus() {
    let (mut domain, _) = board_fixture("search", None);
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from("/repos/beta")));
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Projects),
        None,
    )
    .expect("projects index");
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let hits = board_hit_map(Rect::new(0, 0, 80, 24), &model);
    let search = hits
        .regions
        .iter()
        .find(|hit| hit.target == crate::ui::render::QueueHitTarget::Verb(1))
        .expect("closed footer search affordance");
    assert!(
        search.area.y >= 20,
        "projects search belongs in the footer slot, got hit at y={}",
        search.area.y
    );
    assert_eq!(
        map_board_mouse(&model, &hits, click_at(search.area)),
        Some(BoardIntent::FocusSearch)
    );
    assert_eq!(
        board_keyboard_intent(&model, BoardInputMode::Normal, key(KeyCode::Char('/'))),
        Some(BoardIntent::FocusSearch)
    );
    // Normal mode does not own an implicit query. Bound and unbound letters
    // retain their ordinary routes or are inert until slash/footer search focus.
    assert_eq!(
        board_keyboard_intent(&model, BoardInputMode::Normal, key(KeyCode::Char('e'))),
        Some(BoardIntent::OpenEnvPicker)
    );
    assert_eq!(
        board_keyboard_intent(&model, BoardInputMode::Normal, key(KeyCode::Char('y'))),
        None
    );
    assert_eq!(
        board_keyboard_intent(&model, BoardInputMode::Normal, key(KeyCode::Char('w'))),
        None
    );
    assert_eq!(
        board_keyboard_intent(&model, BoardInputMode::Normal, key(KeyCode::Backspace)),
        None
    );
    assert_eq!(
        board_keyboard_intent(&model, BoardInputMode::Normal, key(KeyCode::Char('v'))),
        Some(BoardIntent::OpenProjectsViewPicker)
    );
    assert_eq!(
        board_keyboard_intent(&model, BoardInputMode::Normal, key(KeyCode::Char('3'))),
        Some(BoardIntent::SelectNavTab(NavTab::Projects))
    );
    apply_intent(&mut domain, &mut model, BoardIntent::FocusSearch, None).expect("focus search");
    let compact_hits = board_hit_map(Rect::new(0, 0, 40, 10), &model);
    let compact_search = compact_hits
        .regions
        .iter()
        .find(|hit| hit.target == crate::ui::render::QueueHitTarget::Search)
        .expect("compact footer search input");
    assert!(
        compact_search.area.y >= 7,
        "compact search must stay in the footer slot"
    );
    for c in ['b', 'e', 't', 'a', 'j', 'k', 'v', '1', '2', '3'] {
        assert_eq!(
            board_keyboard_intent(&model, BoardInputMode::Search, key(KeyCode::Char(c))),
            Some(BoardIntent::SearchQueryInsert(c)),
            "bound search character should be text: {c}"
        );
    }
    let intent = board_paste_intent(Rect::new(0, 0, 80, 24), &mut model, "beta")
        .expect("paste search query");
    assert_eq!(intent, BoardIntent::SearchQueryInsertText("beta".into()));
    apply_intent(&mut domain, &mut model, intent, None).expect("insert query");
    assert_eq!(model.search_query(), "beta");
    assert_eq!(model.project_rows().len(), 1);
    assert_eq!(
        board_keyboard_intent(&model, BoardInputMode::Search, key(KeyCode::Backspace)),
        Some(BoardIntent::SearchQueryBackspace)
    );
    assert_eq!(
        board_keyboard_intent(&model, BoardInputMode::Search, key(KeyCode::Enter)),
        Some(BoardIntent::PinSearch)
    );
    let hits = board_hit_map(Rect::new(0, 0, 80, 24), &model);
    let search = hits
        .regions
        .iter()
        .find(|hit| hit.target == crate::ui::render::QueueHitTarget::Search)
        .expect("open footer search input");
    assert!(
        search.area.y >= 20,
        "open projects search must remain in the footer slot, got y={}",
        search.area.y
    );
    assert_eq!(
        map_board_mouse(&model, &hits, click_at(search.area)),
        Some(BoardIntent::FocusSearch)
    );
    apply_intent(&mut domain, &mut model, BoardIntent::CloseLayer, None).expect("clear search");
    assert_eq!(model.search_query(), "");
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    apply_intent(&mut domain, &mut model, BoardIntent::FocusSearch, None).expect("refocus search");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SearchQueryInsertText("beta".into()),
        None,
    )
    .expect("restore query");
    apply_intent(&mut domain, &mut model, BoardIntent::PinSearch, None)
        .expect("pin selected search match");
    assert_eq!(model.nav_tab(), NavTab::Projects);
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    assert!(model.search_pinned());
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None)
        .expect("open selected search match");
    assert_eq!(model.nav_tab(), NavTab::ProjectBoard);
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    assert_eq!(model.search_query(), "");
    assert_eq!(
        board_keyboard_intent(&model, BoardInputMode::Search, key(KeyCode::Esc)),
        Some(BoardIntent::CloseLayer)
    );
}

#[test]
fn search_filters_every_task_surface_and_enter_pins_the_query() {
    use crate::ui::board::apply_intent;

    let mut domain = DomainState::new();
    let login = domain
        .create(
            "Ship login flow",
            Some("wire the form".into()),
            TaskScope::Project {
                path: "/repos/app".into(),
            },
            ProvenanceOrigin::Manual,
            Some("auth".into()),
        )
        .expect("login task");
    domain
        .set_status(login, HumanStatus::Started)
        .expect("start login task");
    domain.add_step(login, "cover redirect").expect("step");
    let other = domain
        .create(
            "Unrelated work",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("other task");
    domain
        .set_status(other, HumanStatus::Started)
        .expect("start other task");
    let mut model = BoardModel::from_domain(&domain, None);

    apply_intent(&mut domain, &mut model, BoardIntent::FocusSearch, None)
        .expect("focus search from desk");
    assert_eq!(model.input_mode(), BoardInputMode::Search);
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SearchQueryInsertText("   \t".into()),
        None,
    )
    .expect("type whitespace search");
    apply_intent(&mut domain, &mut model, BoardIntent::PinSearch, None)
        .expect("close whitespace search");
    assert_eq!(model.search_query(), "");
    assert!(model.root_escape_requests_quit());
    apply_intent(&mut domain, &mut model, BoardIntent::FocusSearch, None)
        .expect("refocus content search");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SearchQueryInsertText("login auth redirect".into()),
        None,
    )
    .expect("type task search");
    assert_eq!(model.visible_ids(), vec![login]);
    assert_eq!(model.queue_view().counts.in_motion, 1);

    apply_intent(&mut domain, &mut model, BoardIntent::PinSearch, None).expect("pin search");
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    assert!(model.search_pinned());
    assert_eq!(model.search_query(), "login auth redirect");
    assert_eq!(model.selected_id(), Some(login));

    let arriving = domain
        .create(
            "Login follow-up",
            Some("auth redirect".into()),
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("arriving matching task");
    domain
        .set_status(arriving, HumanStatus::Started)
        .expect("start arriving task");
    model.sync_from_domain(&domain);
    assert_eq!(model.selected_id(), Some(login));
    assert!(model.visible_ids().contains(&arriving));

    assert_eq!(
        apply_intent(&mut domain, &mut model, BoardIntent::CloseLayer, None)
            .expect("clear pinned search"),
        IntentOutcome::None
    );
    assert_eq!(model.search_query(), "");
    assert!(!model.search_pinned());
    let restored = model.visible_ids();
    assert_eq!(restored.len(), 3);
    assert!(restored.contains(&login) && restored.contains(&other) && restored.contains(&arriving));

    apply_intent(&mut domain, &mut model, BoardIntent::FocusSearch, None).expect("search again");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SearchQueryInsertText("login".into()),
        None,
    )
    .expect("restore task query");
    apply_intent(&mut domain, &mut model, BoardIntent::PinSearch, None)
        .expect("pin restored task query");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Projects),
        None,
    )
    .expect("switch tabs");
    assert_eq!(model.search_query(), "");
    assert!(!model.search_pinned());
}

#[test]
fn pinned_search_clears_before_a_task_page_closes() {
    use crate::ui::board::apply_intent;

    let mut domain = DomainState::new();
    let id = domain
        .create(
            "matching task",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Capture,
            None,
        )
        .expect("create matching task");
    domain
        .set_status(id, HumanStatus::Ready)
        .expect("ready matching task");
    let mut model = BoardModel::from_domain(&domain, None);
    apply_intent(&mut domain, &mut model, BoardIntent::FocusSearch, None).expect("focus search");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SearchQueryInsertText("matching".into()),
        None,
    )
    .expect("filter task rows");
    apply_intent(&mut domain, &mut model, BoardIntent::PinSearch, None).expect("pin search");
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None)
        .expect("open matching task");
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);

    apply_intent(&mut domain, &mut model, BoardIntent::CloseLayer, None)
        .expect("clear pinned search from task page");
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
    assert_eq!(model.search_query(), "");
    assert!(!model.search_pinned());
}

#[test]
fn task_row_click_during_search_selects_without_clearing_the_query() {
    use crate::ui::board::apply_intent;

    let mut domain = DomainState::new();
    let id = domain
        .create(
            "matching row",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Capture,
            None,
        )
        .expect("create matching task");
    domain
        .set_status(id, HumanStatus::Ready)
        .expect("ready matching task");
    let mut model = BoardModel::from_domain(&domain, None);
    apply_intent(&mut domain, &mut model, BoardIntent::FocusSearch, None).expect("focus search");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SearchQueryInsertText("matching".into()),
        None,
    )
    .expect("filter task rows");
    let hits = board_hit_map(Rect::new(0, 0, 80, 24), &model);
    let task = hits
        .regions
        .iter()
        .find(|hit| hit.target == crate::ui::render::QueueHitTarget::Task(id))
        .expect("matching task hit");

    assert_eq!(
        map_board_mouse(&model, &hits, click_at(task.area)),
        Some(BoardIntent::SelectIndex(0))
    );
    assert_eq!(model.search_query(), "matching");
    assert_eq!(model.input_mode(), BoardInputMode::Search);
}

#[test]
fn a_board_paste_routes_to_the_edit_buffer_and_is_inert_outside_an_edit_mode() {
    let area = Rect::new(0, 0, 120, 40);
    let mut domain = DomainState::new();
    let id = domain
        .create(
            "Original",
            None,
            TaskScope::Project {
                path: "/repos/app".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create task");
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from("/repos/app")));
    assert_eq!(model.selected_id(), Some(id));

    // Normal board: a paste is not an edit and changes nothing.
    assert_eq!(board_paste_intent(area, &mut model, "pasted"), None);
    assert_eq!(model.edit_buffer(), "");
    assert_eq!(domain.get(id).expect("task").title, "Original");

    apply_intent(&mut domain, &mut model, BoardIntent::BeginEditTitle, None)
        .expect("begin title edit");
    let intent = board_paste_intent(area, &mut model, "one\ntwo").expect("a paste in an edit mode");
    assert_eq!(intent, BoardIntent::EditInsertText("one\ntwo".to_string()));
    apply_intent(&mut domain, &mut model, intent, None).expect("insert the paste");
    assert!(
        model.edit_buffer().contains("one"),
        "the paste must land in the draft: {:?}",
        model.edit_buffer()
    );

    // the queue overlay paints an open editor as a full-screen takeover at every
    // size, so a paste it accepted before the pane shrank still lands at the
    // legacy Resize band and below.
    let intent = board_paste_intent(RESIZE_AREA, &mut model, "more")
        .expect("a paste still reaches the open editor down to 40x10");
    assert_eq!(intent, BoardIntent::EditInsertText("more".to_string()));
}

/// pasting into the open palette narrows the query exactly as typing it would.
///
/// Bracketed paste routes the payload to `Event::Paste`, so without this route the
/// palette search would silently swallow a paste that worked before the protocol was on.
#[test]
fn a_board_paste_into_the_open_palette_narrows_the_query_like_typing() {
    let area = Rect::new(0, 0, 120, 40);
    let mut domain = DomainState::new();
    domain
        .create(
            "Original",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create task");

    let open_palette = |model: &mut BoardModel, domain: &mut DomainState| {
        apply_intent(domain, model, BoardIntent::OpenCommandPalette, None)
            .expect("open the palette");
    };

    // Typed baseline: the same characters entered one key press at a time.
    let mut typed = BoardModel::from_domain(&domain, None);
    open_palette(&mut typed, &mut domain);
    for character in "park".chars() {
        apply_intent(
            &mut domain,
            &mut typed,
            BoardIntent::CommandQueryInsert(character),
            None,
        )
        .expect("type into the query");
    }

    let mut pasted = BoardModel::from_domain(&domain, None);
    open_palette(&mut pasted, &mut domain);
    let intent = board_paste_intent(area, &mut pasted, "park").expect("a paste in the palette");
    apply_intent(&mut domain, &mut pasted, intent, None).expect("insert the paste");

    assert_eq!(pasted.command_query(), typed.command_query());
    assert_eq!(
        pasted
            .visible_commands()
            .iter()
            .map(|command| command.label.clone())
            .collect::<Vec<_>>(),
        typed
            .visible_commands()
            .iter()
            .map(|command| command.label.clone())
            .collect::<Vec<_>>(),
        "a paste must narrow the palette exactly as typing the same run does"
    );

    // The query is one search line, so each break folds to a single space (CRLF included).
    let mut broken = BoardModel::from_domain(&domain, None);
    open_palette(&mut broken, &mut domain);
    let intent = board_paste_intent(area, &mut broken, "a\r\nb").expect("a paste in the palette");
    apply_intent(&mut domain, &mut broken, intent, None).expect("insert the paste");
    assert_eq!(broken.command_query(), "a b");
}

/// pasting a project path while the scope path editor is active extends the path.
///
/// This is the most likely paste in the product; before bracketed paste it arrived as key
/// presses and worked, so the paste route must keep it working.
#[test]
fn a_capture_paste_extends_the_scope_path_while_the_path_editor_is_active() {
    use crate::ui::capture::{CaptureField, CaptureScopeChoice};
    use crate::ui::input::CaptureIntent;

    let snap = InvocationSnapshot {
        default_scope: TaskScope::Global,
        this_repo: None,
        title_prefill: None,
        provenance: ProvenanceOrigin::Capture,
    };
    let mut domain = DomainState::new();
    let mut model = CaptureModel::from_snapshot(&snap);
    apply_capture_intent(
        &mut domain,
        None,
        &snap,
        &mut model,
        CaptureIntent::SelectScope(CaptureScopeChoice::Other),
    )
    .expect("begin the path edit");
    assert_eq!(model.focused(), CaptureField::Scope);
    assert!(model.is_path_editing());

    let intent = map_capture_paste_state(model.focused(), model.is_path_editing(), "/repos/app")
        .expect("a paste into the path");
    apply_capture_intent(&mut domain, None, &snap, &mut model, intent).expect("insert the paste");
    assert_eq!(model.scope_path_edit(), Some("/repos/app"));

    // The path is one line: a pasted break folds to a single space, CRLF included.
    let intent = map_capture_paste_state(model.focused(), model.is_path_editing(), "\r\nmore")
        .expect("a paste into the path");
    apply_capture_intent(&mut domain, None, &snap, &mut model, intent).expect("insert the paste");
    assert_eq!(model.scope_path_edit(), Some("/repos/app more"));

    // Scope focus without an active path editor is not a text field: inert.
    apply_capture_intent(
        &mut domain,
        None,
        &snap,
        &mut model,
        CaptureIntent::FocusField(CaptureField::Title),
    )
    .expect("leave the path edit");
    apply_capture_intent(
        &mut domain,
        None,
        &snap,
        &mut model,
        CaptureIntent::FocusField(CaptureField::Scope),
    )
    .expect("focus scope");
    assert!(!model.is_path_editing());
    assert_eq!(
        map_capture_paste_state(model.focused(), model.is_path_editing(), "ignored"),
        None
    );
}

/// a Capture paste reaches the focused text field, and nowhere else.
#[test]
fn a_capture_paste_routes_to_the_focused_text_field_and_is_inert_elsewhere() {
    use crate::ui::capture::CaptureField;
    use crate::ui::input::CaptureIntent;

    let snap = InvocationSnapshot {
        default_scope: TaskScope::Global,
        this_repo: None,
        title_prefill: None,
        provenance: ProvenanceOrigin::Capture,
    };
    let mut domain = DomainState::new();
    let mut model = CaptureModel::from_snapshot(&snap);
    assert_eq!(model.focused(), CaptureField::Title);

    let intent = map_capture_paste_state(model.focused(), model.is_path_editing(), "one\ntwo")
        .expect("a paste into Title");
    assert_eq!(intent, CaptureIntent::InsertText("one\ntwo".to_string()));
    apply_capture_intent(&mut domain, None, &snap, &mut model, intent).expect("insert the paste");
    // Title is a single-line field:'s insert flattens the pasted newline.
    assert_eq!(model.title(), "one two");

    // The scope row is not a text field: a paste there changes nothing.
    apply_capture_intent(
        &mut domain,
        None,
        &snap,
        &mut model,
        CaptureIntent::FocusField(CaptureField::Scope),
    )
    .expect("focus scope");
    assert_eq!(
        map_capture_paste_state(model.focused(), model.is_path_editing(), "ignored"),
        None
    );
    assert_eq!(model.title(), "one two");
}

/// A failed save owns the form until Retry or Cancel, so a paste must be inert too.
#[test]
fn a_capture_paste_is_inert_while_a_save_failure_is_unresolved() {
    use std::fs;

    use crate::ui::capture::CaptureField;
    use crate::ui::input::CaptureIntent;

    let dir = temp_state_dir("capture-paste-recovery");
    // A plain file where the state directory should be: every save attempt fails.
    let blocked = dir.join("not-a-directory");
    fs::write(&blocked, "not a state directory").expect("blocking file");
    let store = TaskStore::new(&blocked);

    let snap = InvocationSnapshot {
        default_scope: TaskScope::Global,
        this_repo: None,
        title_prefill: None,
        provenance: ProvenanceOrigin::Capture,
    };
    let mut domain = DomainState::new();
    let mut model = CaptureModel::from_snapshot(&snap);
    apply_capture_intent(
        &mut domain,
        None,
        &snap,
        &mut model,
        CaptureIntent::InsertText("Pending".to_string()),
    )
    .expect("seed a title");
    apply_capture_intent(
        &mut domain,
        Some(&store),
        &snap,
        &mut model,
        CaptureIntent::Save,
    )
    .expect("a save failure stays on the form");
    assert!(model.is_save_recovery());
    assert_eq!(model.focused(), CaptureField::Title);

    let intent = map_capture_paste_state(model.focused(), model.is_path_editing(), "pasted")
        .expect("the paste still routes to the focused field");
    apply_capture_intent(&mut domain, Some(&store), &snap, &mut model, intent)
        .expect("recovery answers the paste without editing");
    assert_eq!(
        model.title(),
        "Pending",
        "recovery accepts only Retry or Cancel, by key or by paste"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// One task linked to `w0:p1`, saved to a fresh store.
#[test]
fn refused_title_edit_keeps_its_draft_and_cursor_and_says_a_title_is_required() {
    for draft in ["", "   "] {
        let (mut domain, mut model) = board_with_one_task();
        let id = domain.tasks()[0].id;
        let before = domain.get(id).expect("task").clone();

        apply_intent(&mut domain, &mut model, BoardIntent::BeginEditTitle, None)
            .expect("open the title edit");
        for _ in 0..before.title.chars().count() {
            apply_intent(&mut domain, &mut model, BoardIntent::EditBackspace, None)
                .expect("clear the seeded title");
        }
        for character in draft.chars() {
            apply_intent(
                &mut domain,
                &mut model,
                BoardIntent::EditInsert(character),
                None,
            )
            .expect("type the draft");
        }
        // Leave the cursor somewhere other than the end, so "unchanged" is a real claim.
        apply_intent(&mut domain, &mut model, BoardIntent::EditMoveLeft, None)
            .expect("move the cursor");
        let cursor = model.edit_cursor();

        let mut recovery = SaveRecovery::new();
        let outcome = apply_board_intent_presenting_rejection(
            &mut domain,
            &mut model,
            &mut recovery,
            BoardSaveContext {
                baseline: DomainState::new(),
                intent: BoardIntent::ConfirmEdit,
                snapshot: None,
            },
            |_| panic!("a refused edit must never persist"),
        );

        assert_eq!(outcome, IntentOutcome::None, "draft {draft:?}");
        assert_eq!(
            model.input_mode(),
            BoardInputMode::EditTitle,
            "draft {draft:?}: the field must stay open"
        );
        assert_eq!(
            model.edit_buffer(),
            draft,
            "draft {draft:?}: the typed text must survive the refusal"
        );
        assert_eq!(
            model.edit_cursor(),
            cursor,
            "draft {draft:?}: the cursor must not jump"
        );
        assert_eq!(
            model.message(),
            Some(TITLE_REQUIRED_MESSAGE),
            "draft {draft:?}: the refusal must explain itself"
        );
        assert_eq!(
            domain.get(id).expect("task"),
            &before,
            "draft {draft:?}: a refused edit changes no task"
        );
    }
}

/// Refusal lines stay human-readable: `EmptyTitle` uses the shared title-required words,
/// and id-bearing errors never dump the UUID.
#[test]
fn a_refusals_line_is_readable_and_never_a_uuid_dump() {
    let id = uuid::Uuid::from_u128(7);

    assert_eq!(
        board_rejection_message(&DomainError::EmptyTitle),
        TITLE_REQUIRED_MESSAGE,
        "both surfaces state the same refusal in the same words"
    );
    for error in [DomainError::UnknownId(id), DomainError::SoftDeleted(id)] {
        let line = board_rejection_message(&error);
        assert!(
            !line.contains(&id.to_string()),
            "{error:?} reported an id the user cannot act on: {line:?}"
        );
        assert!(
            line.len() <= 40,
            "{error:?} needs more than a narrow board row: {line:?}"
        );
    }
    // Unmapped: the domain's own words, but never nothing.
    let unmapped = DomainError::StaleUndo(id);
    assert_eq!(
        board_rejection_message(&unmapped),
        unmapped.to_string(),
        "a refusal this boundary has never seen must still be explained"
    );
}
