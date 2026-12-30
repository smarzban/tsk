use super::*;

#[test]
fn arrows_fold_a_header_in_place_and_otherwise_keep_their_slider_and_peek_meaning() {
    let (mut domain, mut model, row) = grouped_header_fixture(TaskScope::Global);
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Desk),
        None,
    )
    .expect("desk");
    let header = select_ship_header(&mut domain, &mut model);
    let wide = Rect::new(0, 0, 110, 24);
    let single = Rect::new(0, 0, 109, 24);
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let route = |model: &mut BoardModel, area, code| {
        let mode = resolve_board_surface(area, model);
        board_keyboard_intent_for_area(model, area, mode, key(code))
    };

    // Unfolded: ← / h fold at every width; → / l have nothing to do and keep their
    // usual meaning (the slider wide, the peek narrow).
    for area in [wide, single] {
        assert_eq!(
            route(&mut model, area, KeyCode::Left),
            Some(BoardIntent::FoldHeader)
        );
        assert_eq!(
            route(&mut model, area, KeyCode::Char('h')),
            Some(BoardIntent::FoldHeader)
        );
    }
    assert_eq!(
        route(&mut model, wide, KeyCode::Right),
        Some(BoardIntent::StageRight)
    );
    assert_eq!(
        route(&mut model, single, KeyCode::Char('l')),
        Some(BoardIntent::PeekDetail)
    );

    apply_intent(&mut domain, &mut model, BoardIntent::FoldHeader, None).expect("fold");
    assert!(!model.visible_ids().contains(&row), "← folded the group");
    assert_eq!(
        model
            .selected_index()
            .map(|index| model.visible_ids()[index]),
        Some(header),
        "the cursor stays on the header"
    );

    // Folded: → / l unfold; ← / h fall through (inert at the slider's left end, the
    // peek close narrow).
    for area in [wide, single] {
        assert_eq!(
            route(&mut model, area, KeyCode::Right),
            Some(BoardIntent::UnfoldHeader)
        );
        assert_eq!(
            route(&mut model, area, KeyCode::Char('l')),
            Some(BoardIntent::UnfoldHeader)
        );
    }
    assert_eq!(route(&mut model, wide, KeyCode::Left), None);
    assert_eq!(
        route(&mut model, single, KeyCode::Char('h')),
        Some(BoardIntent::CollapseDetail)
    );
    apply_intent(&mut domain, &mut model, BoardIntent::UnfoldHeader, None).expect("unfold");
    assert!(model.visible_ids().contains(&row), "→ unfolded the group");

    // Off a header the arrows never fold.
    let index = model
        .visible_ids()
        .iter()
        .position(|id| *id == row)
        .expect("row");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectIndex(index),
        None,
    )
    .expect("select row");
    assert_eq!(
        route(&mut model, single, KeyCode::Left),
        Some(BoardIntent::CollapseDetail)
    );
}

#[test]
fn enter_on_a_preview_thread_sub_header_opens_the_thread_view_on_the_outer_board() {
    let area = Rect::new(0, 0, 110, 30);
    let temp = TempStore::new("preview-thread-header");
    let (mut domain, mut model, _) = grouped_header_fixture(TaskScope::Project {
        path: "/repos/preview".into(),
    });
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Projects),
        None,
    )
    .expect("projects");
    stage_right(&mut domain, &mut model, 2);
    temp.store.save(&domain).expect("persist");
    sync_frame_presentation(area, &model);
    assert!(model.project_right_seat_focused());
    select_ship_header(&mut domain, model.input_target_mut());

    let intent = preview_key_intent(
        &mut model,
        area,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    );
    let RoutedBoardIntent { intent, target, .. } = route_board_intent(&model, intent);
    assert_eq!(target, BoardIntentTarget::Focused);
    let mut recovery = SaveRecovery::new();
    let quit = dispatch_board_intent(
        &temp.store,
        &mut domain,
        &mut model,
        BoardDispatchRoute { area, target },
        intent,
        &mut recovery,
        false,
    )
    .expect("dispatch Enter");
    assert!(!quit);
    assert_eq!(model.nav_tab(), NavTab::Projects);
    assert_eq!(
        model.projects_view(),
        &crate::ui::board::ProjectsView::Thread("ship".into()),
        "the preview's request reached the outer board"
    );
    assert!(model.right_seat().is_none(), "the preview closed");
}

#[test]
fn app_keyboard_route_owns_stage_slider_keys() {
    let (mut domain, mut model) = board_fixture("keyboard stage", None);
    let wide = Rect::new(0, 0, 110, 24);
    let single = Rect::new(0, 0, 109, 24);
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let route = |model: &mut BoardModel, area, code| {
        let mode = resolve_board_surface(area, model);
        board_keyboard_intent_for_area(model, area, mode, key(code))
    };

    // Stage 0: → slides, Enter opens the full page, ← is inert at wide widths.
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::FullBoard);
    assert_eq!(
        route(&mut model, wide, KeyCode::Right),
        Some(BoardIntent::StageRight)
    );
    assert_eq!(
        route(&mut model, wide, KeyCode::Char('l')),
        Some(BoardIntent::StageRight)
    );
    assert_eq!(
        route(&mut model, wide, KeyCode::Enter),
        Some(BoardIntent::OpenTaskPage)
    );
    assert_eq!(route(&mut model, wide, KeyCode::Left), None);
    assert_eq!(route(&mut model, wide, KeyCode::Char('h')), None);
    // Below the threshold the narrow routes are untouched.
    assert_eq!(
        route(&mut model, single, KeyCode::Enter),
        Some(BoardIntent::OpenTaskPage)
    );
    assert_eq!(
        route(&mut model, single, KeyCode::Right),
        Some(BoardIntent::PeekDetail)
    );
    assert_eq!(
        route(&mut model, single, KeyCode::Char('l')),
        Some(BoardIntent::PeekDetail)
    );
    assert_eq!(
        route(&mut model, single, KeyCode::Left),
        Some(BoardIntent::CollapseDetail)
    );
    assert_eq!(
        route(&mut model, single, KeyCode::Char('h')),
        Some(BoardIntent::CollapseDetail)
    );

    // Stage G: ← and → slide, Esc is the page's own close, j/k stay page navigation.
    stage_right(&mut domain, &mut model, 2);
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Rail);
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
    assert_eq!(
        route(&mut model, wide, KeyCode::Left),
        Some(BoardIntent::StageLeft)
    );
    assert_eq!(
        route(&mut model, wide, KeyCode::Char('h')),
        Some(BoardIntent::StageLeft)
    );
    assert_eq!(
        route(&mut model, wide, KeyCode::Right),
        Some(BoardIntent::StageRight)
    );
    assert_eq!(
        route(&mut model, wide, KeyCode::Char('l')),
        Some(BoardIntent::StageRight)
    );
    assert_eq!(
        route(&mut model, wide, KeyCode::Esc),
        Some(BoardIntent::CloseLayer)
    );
    assert_eq!(
        route(&mut model, wide, KeyCode::Char('j')),
        Some(BoardIntent::PageScrollDown)
    );
    assert_eq!(
        route(&mut model, wide, KeyCode::Tab),
        Some(BoardIntent::FormFocusNext),
        "Tab keeps its task-page meaning"
    );
    // Narrow task page: ← stays inert, Esc closes.
    assert_eq!(route(&mut model, single, KeyCode::Left), None);
    assert_eq!(route(&mut model, single, KeyCode::Char('h')), None);
    assert_eq!(route(&mut model, single, KeyCode::Char('l')), None);
    assert_eq!(
        route(&mut model, single, KeyCode::Esc),
        Some(BoardIntent::CloseLayer)
    );

    // Stage F: → is inert, ← goes back to the rail.
    stage_right(&mut domain, &mut model, 1);
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::FullTask);
    assert_eq!(route(&mut model, wide, KeyCode::Right), None);
    assert_eq!(route(&mut model, wide, KeyCode::Char('l')), None);
    assert_eq!(
        route(&mut model, wide, KeyCode::Left),
        Some(BoardIntent::StageLeft)
    );
    assert_eq!(
        route(&mut model, wide, KeyCode::Char('h')),
        Some(BoardIntent::StageLeft)
    );
}

#[test]
fn a_real_double_click_on_a_sub_header_opens_or_folds_it_at_every_width() {
    for width in [80, 120] {
        for label in ["#ship", "no thread"] {
            let area = Rect::new(0, 0, width, 30);
            let (mut domain, mut model, _) = grouped_header_fixture(TaskScope::Global);
            apply_intent(
                &mut domain,
                &mut model,
                BoardIntent::SelectNavTab(NavTab::Desk),
                None,
            )
            .expect("desk");
            select_ship_header(&mut domain, &mut model);
            let header = model
                .queue_view()
                .sections
                .clone()
                .into_iter()
                .flat_map(|section| section.groups)
                .find(|group| group.label == label)
                .expect("sub-header")
                .header_id;
            let cell = board_hit_map(area, &model)
                .regions
                .iter()
                .find(|hit| hit.target == crate::ui::render::QueueHitTarget::GroupHeader(header))
                .expect("the board paints the sub-header")
                .area;
            let click = left_click(cell.x + 2, cell.y);
            let mut reflow = ReflowRowClick::default();
            dispatch_preview_test_click(&mut domain, &mut model, &mut reflow, area, click);
            assert!(
                !model.layout().folded.contains(&header),
                "one click at {width} columns only selects {label}"
            );
            dispatch_preview_test_click(&mut domain, &mut model, &mut reflow, area, click);
            if label == "#ship" {
                assert_eq!(
                    model.projects_view(),
                    &crate::ui::board::ProjectsView::Thread("ship".into()),
                    "a double-click at {width} columns opens the thread"
                );
            } else {
                assert_eq!(model.nav_tab(), NavTab::Desk);
                assert!(
                    model.layout().folded.contains(&header),
                    "a double-click at {width} columns folds `no thread`"
                );
            }
        }
    }
}

#[test]
fn a_press_elsewhere_another_header_or_the_window_disarms_a_header_double_click() {
    use crate::ui::render::QueueHitTarget;
    let area = Rect::new(0, 0, 80, 30);
    for interruption in ["row", "header", "expiry"] {
        let (mut domain, mut model, row) = grouped_header_fixture(TaskScope::Global);
        apply_intent(
            &mut domain,
            &mut model,
            BoardIntent::SelectNavTab(NavTab::Desk),
            None,
        )
        .expect("desk");
        select_ship_header(&mut domain, &mut model);
        let (ship, loose) = thread_headers(&model);
        let mut reflow = ReflowRowClick::default();
        let on_ship = press_on(area, &model, QueueHitTarget::GroupHeader(ship));
        dispatch_preview_test_click(&mut domain, &mut model, &mut reflow, area, on_ship);
        match interruption {
            "row" => {
                let press = press_on(area, &model, QueueHitTarget::Task(row));
                dispatch_preview_test_click(&mut domain, &mut model, &mut reflow, area, press);
            }
            "header" => {
                let press = press_on(area, &model, QueueHitTarget::GroupHeader(loose));
                dispatch_preview_test_click(&mut domain, &mut model, &mut reflow, area, press);
            }
            _ => model.expire_header_double_clicks(),
        }
        let on_ship = press_on(area, &model, QueueHitTarget::GroupHeader(ship));
        dispatch_preview_test_click(&mut domain, &mut model, &mut reflow, area, on_ship);
        assert_eq!(
            (model.nav_tab(), model.projects_view()),
            (NavTab::Desk, &crate::ui::board::ProjectsView::Overview),
            "a {interruption} interruption leaves two single clicks"
        );
        assert!(model.group_header_selected());
    }
}

#[test]
fn a_press_elsewhere_in_the_rail_preview_disarms_its_header_double_click() {
    use crate::ui::render::QueueHitTarget;
    let area = Rect::new(0, 0, 120, 30);
    for interruption in ["row", "header", "expiry"] {
        let (mut domain, mut model, row) = grouped_header_fixture(TaskScope::Project {
            path: "/repos/preview".into(),
        });
        apply_intent(
            &mut domain,
            &mut model,
            BoardIntent::SelectNavTab(NavTab::Projects),
            None,
        )
        .expect("projects");
        stage_right(&mut domain, &mut model, 2);
        select_ship_header(&mut domain, model.input_target_mut());
        assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Rail);
        assert!(model.project_right_seat_focused());
        let (ship, loose) = thread_headers(model.right_seat().expect("preview"));
        let mut reflow = ReflowRowClick::default();
        let on_ship = press_on(area, &model, QueueHitTarget::GroupHeader(ship));
        dispatch_preview_test_click(&mut domain, &mut model, &mut reflow, area, on_ship);
        match interruption {
            "row" => {
                let press = press_on(area, &model, QueueHitTarget::Task(row));
                dispatch_preview_test_click(&mut domain, &mut model, &mut reflow, area, press);
            }
            "header" => {
                let press = press_on(area, &model, QueueHitTarget::GroupHeader(loose));
                dispatch_preview_test_click(&mut domain, &mut model, &mut reflow, area, press);
            }
            _ => model.expire_header_double_clicks(),
        }
        let on_ship = press_on(area, &model, QueueHitTarget::GroupHeader(ship));
        dispatch_preview_test_click(&mut domain, &mut model, &mut reflow, area, on_ship);
        assert_eq!(
            model.projects_view(),
            &crate::ui::board::ProjectsView::Overview,
            "a {interruption} interruption in the preview leaves two single clicks"
        );
        let right = model.right_seat().expect("the preview stays open");
        assert!(right.group_header_selected());
    }
}

#[test]
fn a_split_preview_sub_header_double_click_survives_the_slide_and_opens_its_view() {
    let area = Rect::new(0, 0, 120, 30);
    let (mut domain, mut model, header, click) = split_preview_ship_header(area);
    let mut reflow = ReflowRowClick::default();
    dispatch_preview_test_click(&mut domain, &mut model, &mut reflow, area, click);
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Rail);
    let moved = board_hit_map(area, &model)
        .regions
        .iter()
        .find(|hit| hit.target == crate::ui::render::QueueHitTarget::GroupHeader(header))
        .expect("the Rail preview paints the sub-header")
        .area;
    assert_ne!(moved.y, click.row, "the slide moved the sub-header");
    let right = model.right_seat().expect("the preview stays open");
    assert!(
        !right.layout().folded.contains(&header) && right.group_header_selected(),
        "the first click slid to Rail and only selected the sub-header"
    );
    dispatch_preview_test_click(&mut domain, &mut model, &mut reflow, area, click);
    assert_eq!(
        model.projects_view(),
        &crate::ui::board::ProjectsView::Thread("ship".into()),
        "the second click still names the sub-header the user saw"
    );
    assert!(model.right_seat().is_none());
}

#[test]
fn a_dirty_preview_refuses_a_sub_header_open_and_keeps_its_draft_and_fold() {
    let area = Rect::new(0, 0, 120, 30);
    let (mut domain, mut model, header, _) = split_preview_ship_header(area);
    stage_right(&mut domain, &mut model, 1);
    apply_intent(
        &mut domain,
        model.input_target_mut(),
        BoardIntent::OpenCapture,
        None,
    )
    .expect("open preview quick add");
    apply_intent(
        &mut domain,
        model.input_target_mut(),
        BoardIntent::QuickAddInsertText("keep this draft".into()),
        None,
    )
    .expect("type preview draft");
    let folded_before = model
        .right_seat()
        .map(|right| right.layout().folded.clone())
        .expect("preview");

    // A double-click: the second click asks the outer board, which refuses.
    let temp = TempStore::new("dirty-preview-sub-header");
    temp.store.save(&domain).expect("persist");
    let mut recovery = SaveRecovery::new();
    for _ in 0..2 {
        dispatch_board_intent(
            &temp.store,
            &mut domain,
            &mut model,
            BoardDispatchRoute {
                area,
                target: BoardIntentTarget::Focused,
            },
            BoardIntent::ClickHeader(header),
            &mut recovery,
            false,
        )
        .expect("dispatch sub-header click");
    }
    assert_eq!(
        model.message(),
        Some("save or cancel edits before switching tasks")
    );
    assert_eq!(
        model.projects_view(),
        &crate::ui::board::ProjectsView::Overview
    );
    let right = model.right_seat().expect("the preview stays open");
    assert_eq!(right.quick_add_title_value(), "keep this draft");
    assert_eq!(
        right.layout().folded,
        folded_before,
        "a refused open never falls back to folding"
    );
}

#[test]
fn app_reflow_double_click_right_of_split_opens_original_task() {
    for width in [110, 130] {
        let (mut domain, mut model) = board_fixture("original task", Some("notes ".repeat(500)));
        let id = model.selected_id();
        let mut reflow_click = ReflowRowClick::default();
        let area = Rect::new(0, 0, width, 24);
        let hits = board_hit_map(area, &model);
        let row = hits
            .regions
            .iter()
            .find(|hit| matches!(hit.target, crate::ui::render::QueueHitTarget::Task(_)))
            .unwrap()
            .area;
        let click = left_click(width - 1, row.y);
        let before = serde_json::to_value(&domain).unwrap();
        dispatch_reflow_test_click(&mut domain, &mut model, &mut reflow_click, area, click);
        assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Split);
        dispatch_reflow_test_click(&mut domain, &mut model, &mut reflow_click, area, click);
        assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::FullTask);
        assert_eq!(model.edit_target(), id);
        assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
        assert_eq!(serde_json::to_value(&domain).unwrap(), before);
    }
}

#[test]
fn app_reflow_double_click_keeps_task_below_wrapping_row() {
    for width in [110, 130] {
        let (mut domain, _) = board_fixture(&"a long preceding title ".repeat(4), None);
        domain
            .create(
                "another long task title ".repeat(4),
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .unwrap();
        let mut model = BoardModel::from_domain(&domain, None);
        // The expanded inbox heading is a selectable chrome row before the two tasks.
        let id = model.visible_ids()[2];
        let mut reflow_click = ReflowRowClick::default();
        let area = Rect::new(0, 0, width, 24);
        let hits = board_hit_map(area, &model);
        let row = hits
            .regions
            .iter()
            .find(|hit| {
                matches!(hit.target,
            crate::ui::render::QueueHitTarget::Task(task) if task == id)
            })
            .unwrap()
            .area;
        let click = left_click(20, row.y);
        dispatch_reflow_test_click(&mut domain, &mut model, &mut reflow_click, area, click);
        let new_hits = board_hit_map(area, &model);
        let moved = new_hits
            .regions
            .iter()
            .find(|hit| {
                matches!(hit.target,
            crate::ui::render::QueueHitTarget::Task(task) if task == id)
            })
            .unwrap()
            .area;
        assert!(moved.y > row.y, "fixture must cross the wrap boundary");
        dispatch_reflow_test_click(&mut domain, &mut model, &mut reflow_click, area, click);
        assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::FullTask);
        assert_eq!(model.edit_target(), Some(id));
    }
}

#[test]
fn app_reflow_double_click_different_cell_keeps_live_task_controls() {
    let (mut domain, mut model) = board_fixture("control routing", None);
    let mut reflow = ReflowRowClick::default();
    let area = Rect::new(0, 0, 130, 24);
    let hits = board_hit_map(area, &model);
    let row = hits
        .regions
        .iter()
        .find(|hit| matches!(hit.target, crate::ui::render::QueueHitTarget::Task(_)))
        .unwrap()
        .area;
    dispatch_reflow_test_click(
        &mut domain,
        &mut model,
        &mut reflow,
        area,
        left_click(80, row.y),
    );
    let hits = board_hit_map(area, &model);
    let control = hits
        .regions
        .iter()
        .find(|hit| matches!(hit.target, crate::ui::render::QueueHitTarget::StepAdd))
        .unwrap()
        .area;
    assert_ne!(control.as_position(), Position::new(80, row.y));
    dispatch_reflow_test_click(
        &mut domain,
        &mut model,
        &mut reflow,
        area,
        click_at(control),
    );
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Rail);
    assert_eq!(model.input_mode(), BoardInputMode::EditStep);
}

#[test]
fn app_reflow_double_click_cancels_for_other_gestures() {
    for event in [
        Event::Key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE)),
        Event::Resize(120, 24),
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            ..left_click(21, 6)
        }),
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            ..left_click(20, 6)
        }),
        Event::Mouse(left_click(21, 6)),
    ] {
        let (mut domain, mut model) = board_fixture("cancel gesture", None);
        let area = Rect::new(0, 0, 130, 24);
        let row = board_hit_map(area, &model)
            .regions
            .into_iter()
            .find(|hit| matches!(hit.target, crate::ui::render::QueueHitTarget::Task(_)))
            .unwrap()
            .area;
        let click = left_click(20, row.y);
        let mut reflow = ReflowRowClick::default();
        dispatch_reflow_test_click(&mut domain, &mut model, &mut reflow, area, click);
        assert!(reflow.target(&model, area, click).is_some());
        assert!(reflow
            .target(&model, Rect::new(0, 0, 129, 24), click)
            .is_none());
        reflow.observe(&event);
        assert!(reflow.target(&model, area, click).is_none(), "{event:?}");
    }
}

#[test]
fn app_reflow_double_click_does_not_arm_on_task_number_copy() {
    let (mut domain, _) = board_fixture("copy number", None);
    domain.assign_numbers_for_persistence();
    let mut model = BoardModel::from_domain(&domain, None);
    let area = Rect::new(0, 0, 130, 24);
    let number = board_hit_map(area, &model)
        .regions
        .into_iter()
        .find(|hit| matches!(hit.target, crate::ui::render::QueueHitTarget::TaskNumber(_)))
        .unwrap()
        .area;
    let mut reflow = ReflowRowClick::default();
    dispatch_reflow_test_click(&mut domain, &mut model, &mut reflow, area, click_at(number));
    assert!(reflow.0.is_none());
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::FullBoard);
}

#[test]
fn app_mouse_click_moves_stage_a_to_g_before_dispatching_same_control() {
    let (mut domain, mut model) = board_fixture("mouse stage", None);
    let area = Rect::new(0, 0, 110, 24);
    stage_right(&mut domain, &mut model, 1);
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Split);
    let task_area =
        crate::ui::tier::resolve_responsive(area.width, area.height, model.wide_stage()).task;
    let hits = crate::ui::board::board_hit_map(area, &model);
    let control = hits
        .regions
        .iter()
        .find(|hit| {
            task_area.contains(hit.area.as_position())
                && matches!(hit.target, crate::ui::render::QueueHitTarget::StepAdd)
        })
        .expect("task-side add-step control in the preview");
    let click = click_at(control.area);
    let (quit, intent) = board_mouse_click_intent_after_focus(
        area,
        &mut model,
        &hits,
        None,
        &mut ReflowRowClick::default(),
        click,
        |model, focus| {
            assert_eq!(focus, BoardIntent::StageRight);
            apply_intent(&mut domain, model, focus, None)?;
            Ok::<bool, DomainError>(false)
        },
    )
    .expect("route click");

    assert!(!quit);
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Rail);
    assert_eq!(
        model.focused_surface(),
        crate::ui::tier::FocusedSurface::Task
    );
    let intent = intent.expect("same click dispatches after the stage change");
    assert_eq!(intent, BoardIntent::BeginAppendStep);
    apply_intent(&mut domain, &mut model, intent, None).expect("apply task control");
    assert_eq!(model.input_mode(), BoardInputMode::EditStep);
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Rail);
}

#[test]
fn app_press_gate_keeps_shared_footer_verbs_outside_the_focused_column() {
    // F-8: the shared footer spans the frame, but the Down gate only accepted presses
    // inside the focused column, so a footer verb painted under the other column died
    // before Up could dispatch it. Stage G: the left 33 cells of the verb bar sit under
    // the rail; stage A: the right cells sit under the preview.
    for (times, stage) in [
        (1, crate::ui::tier::WideStage::Split),
        (2, crate::ui::tier::WideStage::Rail),
    ] {
        let (mut domain, mut model) = board_fixture("footer gate", None);
        stage_right(&mut domain, &mut model, times);
        assert_eq!(model.wide_stage(), stage);
        let area = Rect::new(0, 0, 130, 24);
        let hits = crate::ui::board::board_hit_map(area, &model);
        let focused = focused_mouse_area(&model, area);
        let verb = hits
            .regions
            .iter()
            .find(|hit| {
                matches!(hit.target, crate::ui::render::QueueHitTarget::Verb(_))
                    && !focused.contains(hit.area.as_position())
            })
            .unwrap_or_else(|| panic!("{stage:?}: a footer verb outside the focused column"))
            .area;
        let pos = Position::new(verb.x, verb.y);
        let intent = map_responsive_board_mouse(&model, &hits, area, left_click(verb.x, verb.y));
        assert!(intent.is_some(), "{stage:?}: footer verb maps an intent");
        assert!(
            press_on_focused_surface(&model, &hits, area, pos),
            "{stage:?}: the Down gate keeps a shared-footer press"
        );
    }
}

#[test]
fn app_press_gate_keeps_rail_slides_and_drops_unmapped_presses() {
    let (mut domain, mut model) = board_fixture("gate rail", None);
    stage_right(&mut domain, &mut model, 2);
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Rail);
    let area = Rect::new(0, 0, 110, 24);
    let hits = crate::ui::board::board_hit_map(area, &model);

    // Blank rail space maps a slide and the press gate keeps it.
    let blank = left_click(4, 9);
    let intent = map_responsive_board_mouse(&model, &hits, area, blank);
    assert_eq!(intent, Some(BoardIntent::StageLeft));
    assert!(press_survives_off_focus(
        intent.as_ref(),
        model.input_mode(),
        None
    ));

    // The rule column maps nothing and the press is dropped.
    let rule = left_click(32, 9);
    let intent = map_responsive_board_mouse(&model, &hits, area, rule);
    assert_eq!(intent, None);
    assert!(!press_survives_off_focus(
        intent.as_ref(),
        model.input_mode(),
        None
    ));

    // A rail row still routes its select.
    let row = hits
        .regions
        .iter()
        .find(|hit| matches!(hit.target, crate::ui::render::QueueHitTarget::Task(_)))
        .expect("rail row")
        .area;
    let intent = map_responsive_board_mouse(&model, &hits, area, left_click(row.x, row.y));
    assert!(matches!(
        intent,
        Some(BoardIntent::FocusBoardAndSelectIndex(_))
    ));
    assert!(press_survives_off_focus(
        intent.as_ref(),
        model.input_mode(),
        None
    ));

    // And the whole route lands the board beside the rail.
    apply_intent(&mut domain, &mut model, intent.expect("row intent"), None).expect("apply");
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Split);
}

#[test]
fn app_task_scrollbar_moves_stage_refreshes_bound_and_routes_page_scroll() {
    let (mut domain, mut model) = board_fixture("scrollbar stage", Some("long notes ".repeat(500)));
    // Open the full page, then slide back to A so the page is parked behind the preview.
    apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None).expect("open task page");
    apply_intent(&mut domain, &mut model, BoardIntent::StageLeft, None).expect("F to G");
    apply_intent(&mut domain, &mut model, BoardIntent::StageLeft, None).expect("G to A");
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Split);

    let wide = Rect::new(0, 0, 110, 24);
    let preview_hits = crate::ui::board::board_hit_map(wide, &model);
    let bottom = preview_hits
        .regions
        .iter()
        .filter_map(|hit| match hit.target {
            crate::ui::render::QueueHitTarget::PageScroll(offset) => Some((offset, hit.area)),
            _ => None,
        })
        .max_by_key(|(offset, _)| *offset)
        .expect("task preview scrollbar");
    assert!(bottom.0 > 0);
    model.set_page_scroll_horizon_for_test(0);
    let mut dragging = false;
    let (quit, mode, routed) = board_scrollbar_mouse_route(
        wide,
        &mut model,
        &preview_hits,
        &ReflowRowClick::default(),
        click_at(bottom.1),
        &mut dragging,
        |model, focus| {
            assert_eq!(focus, BoardIntent::StageRight);
            apply_intent(&mut domain, model, focus, None)?;
            Ok::<bool, DomainError>(false)
        },
    )
    .expect("route task scrollbar");

    assert!(!quit);
    assert_eq!(mode, BoardInputMode::TaskPage);
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Rail);
    let ScrollbarMouse::Intent(BoardIntent::PageScrollTo(offset)) = routed else {
        panic!("scrollbar press must route a page scroll, got {routed:?}");
    };
    assert!(offset > 0);
    assert_eq!(
        model.page_scroll_horizon(),
        offset,
        "the bound is refreshed for the stage G column before the offset is applied"
    );
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::PageScrollTo(offset),
        None,
    )
    .expect("apply page scroll");
    assert_eq!(model.page_scroll(), offset);
    assert!(dragging);
}

#[test]
fn default_mode_is_board() {
    assert_eq!(resolve_mode_from(None, ["tsk"]), AppMode::Board);
    assert_eq!(
        resolve_mode_from(None, ["tsk", "--something"]),
        AppMode::Board
    );
    // Non-capture env values do not select Capture.
    assert_eq!(resolve_mode_from(Some("board"), ["tsk"]), AppMode::Board);
}

#[test]
fn capture_arg_selects_capture_mode() {
    assert_eq!(
        resolve_mode_from(None, ["tsk", "capture"]),
        AppMode::Capture
    );
    // Arg still wins when env is absent or non-capture.
    assert_eq!(
        resolve_mode_from(Some("board"), ["tsk", "capture"]),
        AppMode::Capture
    );
}

#[test]
fn capture_env_selects_capture_mode() {
    assert_eq!(
        resolve_mode_from(Some("capture"), ["tsk"]),
        AppMode::Capture
    );
    assert_eq!(
        resolve_mode_from(Some("CAPTURE"), ["tsk", "--something"]),
        AppMode::Capture
    );
}

/// A Home may be called `capture`, and `--home` in front of anything else opens a board.
#[test]
fn a_board_flag_opens_the_board_whatever_the_home_is_called() {
    for (env, args) in [
        (None, &["tsk", "--home", "capture"][..]),
        (None, &["tsk", "--home=capture"]),
        (Some("capture"), &["tsk", "--home", "work"]),
        (Some("capture"), &["tsk", "--home", "capture"]),
    ] {
        assert_eq!(resolve_mode_from(env, args), AppMode::Board, "{args:?}");
    }
    let capture = ["tsk", "capture", "--home", "work"];
    assert_eq!(resolve_mode_from(None, capture), AppMode::Capture);
}

/// requires every listed control to remain operable down to 40x10, so a
/// mutating control must reach its intent through the same route `run_board` drives
/// (surface resolution -> key map -> area gate -> command-surface resolution) at the
/// legacy Resize band and below, not just at Wide/Browse sizes, and it must actually be
/// applied: routing to an intent that is never applied proves nothing moved. Formerly
/// `resize_guidance_blocks_keyboard_task_mutation_but_keeps_quit_reachable`, which
/// asserted the opposite (now-removed) gate.
#[test]
fn compact_controls_operate_down_to_40x10_and_quit_stays_reachable() {
    /// Drive one key through the live route at `area` -- surface resolution, key map,
    /// area gate, command-surface resolution -- and apply the resolved intent, exactly
    /// as `run_board`'s key arm does.
    fn drive(
        domain: &mut DomainState,
        model: &mut BoardModel,
        area: Rect,
        key: KeyEvent,
    ) -> IntentOutcome {
        let mode = resolve_board_surface(area, model);
        let intent = map_key(mode, key)
            .unwrap_or_else(|| panic!("{area:?}: {key:?} must still map to an intent"));
        let intent = board_intent_for_area(area, intent)
            .unwrap_or_else(|| panic!("{area:?}: {key:?}'s intent must route"));
        let intent = resolve_board_command(model, intent).unwrap_or_else(|| {
            panic!("{area:?}: {key:?}'s intent must resolve through the command route")
        });
        apply_intent(domain, model, intent, None)
            .unwrap_or_else(|e| panic!("{area:?}: {key:?} must apply cleanly: {e:?}"))
    }
    let ctrl = |code| KeyEvent::new(code, KeyModifiers::CONTROL);
    let bare = |code| KeyEvent::new(code, KeyModifiers::NONE);

    for area in [
        Rect::new(0, 0, 49, 18),
        Rect::new(0, 0, 50, 17),
        Rect::new(0, 0, 40, 10),
    ] {
        // 'd' (Complete): Todo -> Done, actually applied.
        let mut domain = DomainState::new();
        let id = domain
            .create(
                "Stay todo",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Capture,
                None,
            )
            .expect("create task");
        let mut model = BoardModel::from_domain(&domain, None);
        drive(&mut domain, &mut model, area, ctrl(KeyCode::Char('d')));
        assert_eq!(
            domain.get(id).expect("task").status,
            HumanStatus::Done,
            "{area:?}: 'd' must actually complete the task through the live route"
        );

        // s (PrimaryVerb): Ready -> Started, actually applied.
        let mut domain = DomainState::new();
        let id = domain
            .create(
                "Stay todo",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Capture,
                None,
            )
            .expect("create task");
        let mut model = BoardModel::from_domain(&domain, None);
        drive(&mut domain, &mut model, area, ctrl(KeyCode::Char('s')));
        assert_eq!(
            domain.get(id).expect("task").status,
            HumanStatus::Started,
            "{area:?}: Ctrl+S must actually start the task through the live route"
        );

        // x (SoftDelete): actually applied.
        let mut domain = DomainState::new();
        let id = domain
            .create(
                "Stay todo",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Capture,
                None,
            )
            .expect("create task");
        let mut model = BoardModel::from_domain(&domain, None);
        drive(&mut domain, &mut model, area, ctrl(KeyCode::Char('x')));
        drive(&mut domain, &mut model, area, ctrl(KeyCode::Char('x')));
        assert!(
            domain.get(id).expect("task").soft_deleted,
            "{area:?}: 'x' must actually soft-delete the task through the live route"
        );

        // ':' (OpenCommandPalette): actually applied (opens the palette; not a mutation).
        let mut domain = DomainState::new();
        domain
            .create(
                "Stay todo",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Capture,
                None,
            )
            .expect("create task");
        let mut model = BoardModel::from_domain(&domain, None);
        drive(&mut domain, &mut model, area, bare(KeyCode::Char(':')));
        assert_eq!(
            model.command_surface(),
            CommandSurface::Palette,
            "{area:?}: ':' must actually open the command palette through the live route"
        );

        // Quit remains reachable.
        assert_eq!(
            board_intent_for_area(area, BoardIntent::Quit),
            Some(BoardIntent::Quit),
            "{area:?}: quit remains reachable"
        );
    }
}

/// Minor 3: `board_mouse_intent` now builds `board_hit_map` only
/// for `Down(Left)`, never for a wheel step, since `map_board_mouse` resolves
/// `ScrollUp`/`ScrollDown` through `wheel_board_intent` without ever reading the
/// hit-map parameter. This proves the fast path still dispatches the same intent the
/// keyboard's own selection step does, end to end through `board_mouse_intent` itself
/// -- not just through `map_board_mouse` (already covered at that layer by
/// `wheel_step_matches_the_keyboard_selection_step` in `ui::mouse::tests`).
#[test]
fn board_command_surface_mouse_and_keyboard_dispatch_the_same_intent() {
    use crate::ui::board::{apply_intent, board_hit_map, resolve_board_command};
    use crate::ui::mouse::left_click;
    use crate::ui::render::QueueHitTarget;

    let mut domain = DomainState::new();
    let id = domain
        .create(
            "Command me",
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
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::OpenCommandPalette,
        None,
    )
    .expect("open palette");
    // Narrow to "delete" (the catalog; reopen needs a done selection and Complete is
    // key-only, so this todo fixture's unambiguous, always-available entry is delete).
    for character in "delete".chars() {
        apply_intent(
            &mut domain,
            &mut model,
            BoardIntent::CommandQueryInsert(character),
            None,
        )
        .expect("type query");
    }

    // Live mouse dispatch consumes the same resolved hit-map the renderer uses.
    let area = Rect::new(0, 0, 120, 24);
    let hits = board_hit_map(area, &model);
    assert_eq!(
        model.visible_commands().first().map(|c| c.intent.clone()),
        Some(BoardIntent::SoftDelete)
    );
    let chip = hits
        .regions
        .iter()
        .find(|hit| matches!(hit.target, QueueHitTarget::Command(0)))
        .expect("command hit region");
    let mouse_intent = map_board_mouse(&model, &hits, left_click(chip.area.x + 1, chip.area.y))
        .expect("mouse command intent");

    // the legacy Resize band no longer withholds the command route either; the
    // compact queue frame paints the command surface there, so build the hit map
    // there too and resolve the same click through it -- not just an identity check on
    // the intent already resolved at 120x24 -- before anything closes the surface below.
    let resize = Rect::new(0, 0, 49, 18);
    let resize_hits = board_hit_map(resize, &model);
    let resize_chip = resize_hits
        .regions
        .iter()
        .find(|hit| matches!(hit.target, QueueHitTarget::Command(0)))
        .expect("command hit region at the resize band");
    let resize_mouse_intent = map_board_mouse(
        &model,
        &resize_hits,
        left_click(resize_chip.area.x + 1, resize_chip.area.y),
    )
    .expect("mouse command intent at the resize band");
    assert_eq!(
        resize_mouse_intent, mouse_intent,
        "the resize band must resolve the same command click as 120x24"
    );

    assert_eq!(
        board_intent_for_area(area, mouse_intent.clone()),
        Some(mouse_intent.clone())
    );
    assert_eq!(
        board_intent_for_area(resize, resize_mouse_intent.clone()),
        Some(resize_mouse_intent.clone())
    );

    // a command row click is `SelectCommand(index)`, not the row's own intent
    // directly, so it is not raw-equal to `ConfirmCommand` the way earlier commands here
    // were before that fix (the same reason `SelectIndex`/`SelectProjectOption` are never
    // raw-equal to their keyboard counterparts either). What must still match is what both
    // resolve to and the surface teardown resolving does -- resolve each on its own model
    // clone so resolving one cannot affect the other's outcome.
    let mut mouse_resolved_model = model.clone();
    let resolved_mouse_intent =
        resolve_board_command(&mut mouse_resolved_model, mouse_intent.clone())
            .expect("mouse command resolves to a dispatchable intent");
    let keyboard_intent = resolve_board_command(&mut model, BoardIntent::ConfirmCommand)
        .expect("keyboard command intent");
    assert_eq!(
        resolved_mouse_intent, keyboard_intent,
        "click and Enter must resolve to the same underlying command"
    );
    assert_eq!(
        mouse_resolved_model.command_surface(),
        model.command_surface(),
        "resolving the click must tear the surface down the same way Enter's \
         ConfirmCommand does"
    );
    assert_eq!(domain.get(id).expect("task").status, HumanStatus::Open);
}

#[test]
fn projects_index_row_click_selects_and_a_second_click_opens_slot_2() {
    use crate::ui::board::{apply_intent, board_hit_map};
    use crate::ui::mouse::left_click;
    use crate::ui::render::QueueHitTarget;

    let mut domain = DomainState::new();
    domain
        .create(
            "alpha task",
            None,
            TaskScope::Project {
                path: "/repos/alpha".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create task");
    domain
        .create(
            "beta task",
            None,
            TaskScope::Project {
                path: "/repos/beta".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create other");
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from("/repos/alpha")));
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Projects),
        None,
    )
    .expect("projects index");
    assert_eq!(
        model.selected_project(),
        Some(Path::new("/repos/alpha")),
        "slot 2 retains the invocation project while Projects is active"
    );

    let area = Rect::new(0, 0, 80, 24);
    let row_click = |model: &BoardModel, path: &str| {
        let hits = board_hit_map(area, model);
        let hit = hits
            .regions
            .iter()
            .find(|hit| {
                matches!(hit.target, QueueHitTarget::ProjectRow(index) if model
                    .project_rows()
                    .get(index)
                    .is_some_and(|row| row.path == path))
            })
            .unwrap_or_else(|| panic!("missing index row for {path} in {hits:?}"));
        left_click(hit.area.x, hit.area.y)
    };
    let drive =
        |domain: &mut DomainState, model: &mut BoardModel, mouse: crossterm::event::MouseEvent| {
            let intent = board_mouse_intent(area, model, mouse).expect("click maps to intent");
            apply_intent(domain, model, intent, None).expect("click applies");
        };

    let mouse = row_click(&model, "/repos/beta");
    drive(&mut domain, &mut model, mouse);
    assert_eq!(
        model.selected_project(),
        Some(Path::new("/repos/alpha")),
        "a single index-row click only moves the index cursor"
    );
    assert_eq!(
        model.selected_project_row().map(|row| row.path),
        Some("/repos/beta".to_string()),
        "the clicked row is selected"
    );
    // A click on another mapped control between the two row clicks disarms the
    // pending double-click: the second row click selects again instead of opening.
    let hits = board_hit_map(area, &model);
    let tab = hits
        .regions
        .iter()
        .find(|hit| matches!(hit.target, QueueHitTarget::NavTab(NavTab::Projects)))
        .expect("projects tab hit");
    let tab_click = left_click(tab.area.x, tab.area.y);
    drive(&mut domain, &mut model, tab_click);
    drive(&mut domain, &mut model, mouse);
    assert_eq!(
        model.selected_project(),
        Some(Path::new("/repos/alpha")),
        "an intervening click on the tab disarms the row double-click"
    );

    drive(&mut domain, &mut model, mouse);
    assert_eq!(
        model.selected_project(),
        Some(Path::new("/repos/beta")),
        "a second click on the same row inside the window opens it in slot 2"
    );

    // Index rows are navigation: the click mutated no task, and the pin reanchors
    // onto the opened project's own rows.
    let pinned = model
        .selected_id()
        .and_then(|id| domain.get(id).map(|task| task.scope.clone()));
    assert_eq!(
        pinned,
        Some(TaskScope::Project {
            path: "/repos/beta".into()
        }),
        "the pin lands on a row of the project it opened"
    );
}

/// live dispatch reaches the project selector by mouse and keyboard in
/// every layout that offers it, including the legacy Resize band down to 40x10.
#[test]
fn project_selector_mouse_and_keyboard_dispatch_the_same_intent_at_every_size() {
    use crate::ui::board::board_hit_map;
    use crate::ui::mouse::left_click;
    use crate::ui::render::QueueHitTarget;

    let mut domain = DomainState::new();
    domain
        .create(
            "Project scoped",
            None,
            TaskScope::Project {
                path: "/repos/app".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create task");
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from("/repos/app")));
    model.set_selected_project(Some(PathBuf::from("/repos/app")));

    for area in [
        Rect::new(0, 0, 120, 24),
        Rect::new(0, 0, 50, 18),
        Rect::new(0, 0, 49, 18),
        Rect::new(0, 0, 40, 10),
    ] {
        // Clicking slot 2 while its project is open opens the picker, the way the
        // old chip did.
        let hits = board_hit_map(area, &model);
        let tab2 = hits
            .regions
            .iter()
            .find(|hit| matches!(hit.target, QueueHitTarget::NavTab(NavTab::ProjectBoard)))
            .unwrap_or_else(|| panic!("no slot-2 tab hit region at {area:?}"));
        let mouse_intent = map_board_mouse(&model, &hits, left_click(tab2.area.x + 1, tab2.area.y))
            .expect("slot-2 tab hit");
        assert_eq!(
            mouse_intent,
            BoardIntent::SelectNavTab(NavTab::ProjectBoard),
            "slot-2's click is the tab intent; the reducer opens the picker from it"
        );
        // `p` gives the keyboard the same destination by direct intent.
        let keyboard_intent = map_key(
            board_input_mode_for_area(area, model.input_mode()),
            KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE),
        );
        assert_eq!(
            keyboard_intent,
            Some(BoardIntent::OpenProjectSelector),
            "`p` must open the project selector at {area:?}"
        );
        assert_eq!(
            board_intent_for_area(area, mouse_intent.clone()),
            Some(mouse_intent.clone()),
            "{area:?} must route the project selector"
        );
    }

    // the legacy Resize band paints a project chip too and no longer
    // withholds the route to it.
    assert_eq!(
        board_intent_for_area(RESIZE_AREA, BoardIntent::OpenProjectSelector),
        Some(BoardIntent::OpenProjectSelector),
        "the project selector must remain reachable down to the legacy Resize band"
    );
}

#[test]
fn every_board_mutation_uses_a_real_persisted_baseline() {
    let model = BoardModel::from_domain(&DomainState::new(), None);
    for intent in [
        BoardIntent::ConfirmEdit,
        BoardIntent::ConfirmEditNext,
        BoardIntent::SetStatus(HumanStatus::Blocked),
        BoardIntent::Complete,
        BoardIntent::Reopen,
        BoardIntent::SoftDelete,
        BoardIntent::Undo,
        BoardIntent::PrimaryVerb,
        BoardIntent::ToggleBlock,
        BoardIntent::ToggleReview,
        BoardIntent::ToggleStep,
    ] {
        assert!(
            board_intent_may_persist(&model, &intent),
            "{intent:?} must load the persisted baseline before save recovery"
        );
    }
    assert!(!board_intent_may_persist(&model, &BoardIntent::SelectNext));

    // Editing moves a draft, never the store: only ConfirmEdit above writes.
    for intent in [
        BoardIntent::EditInsert('x'),
        BoardIntent::EditInsertText("x".to_string()),
        BoardIntent::EditInsertLineBreak,
        BoardIntent::EditBackspace,
        BoardIntent::EditDeleteForward,
        BoardIntent::EditMoveLeft,
        BoardIntent::EditMoveRight,
        BoardIntent::EditMoveLineStart,
        BoardIntent::EditMoveLineEnd,
        BoardIntent::EditMoveWordLeft,
        BoardIntent::EditMoveWordRight,
        BoardIntent::EditDeleteWordLeft,
        BoardIntent::EditDeleteWordRight,
        BoardIntent::EditDeleteToLineStart,
        BoardIntent::EditDeleteToLineEnd,
        BoardIntent::QuickAddDeleteWordLeft,
        BoardIntent::QuickAddDeleteWordRight,
        BoardIntent::QuickAddDeleteToLineStart,
        BoardIntent::QuickAddDeleteToLineEnd,
        BoardIntent::CancelEdit,
    ] {
        assert!(
            !board_intent_may_persist(&model, &intent),
            "{intent:?} must not reload a persisted baseline"
        );
    }
}

#[test]
fn t64_dirty_capture_and_parked_task_drafts_refuse_quit_at_the_app_boundary() {
    let temp = TempStore::new("t64-dirty-quit");
    let mut domain = DomainState::new();
    domain
        .create(
            "park me",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("task");
    temp.store.save(&domain).expect("seed store");
    let mut recovery = SaveRecovery::new();

    let mut capture = BoardModel::from_domain(&domain, None);
    apply_intent(&mut domain, &mut capture, BoardIntent::OpenCapture, None).expect("open capture");
    apply_intent(
        &mut domain,
        &mut capture,
        BoardIntent::QuickAddInsertText("captured draft".into()),
        None,
    )
    .expect("type capture");
    apply_intent(&mut domain, &mut capture, BoardIntent::ExpandQuickAdd, None)
        .expect("expand capture");
    assert!(capture.has_unsaved_work());
    assert!(!handle_board_intent(
        &temp.store,
        &mut domain,
        &mut capture,
        BoardIntent::Quit,
        &mut recovery,
        false,
    )
    .expect("refuse capture quit"));
    assert!(capture.board_form_open());
    assert_eq!(
        capture.message(),
        Some("save or cancel edits before switching tasks")
    );

    let mut task = BoardModel::from_domain(&domain, None);
    apply_intent(&mut domain, &mut task, BoardIntent::OpenTaskPage, None).expect("open task page");
    apply_intent(&mut domain, &mut task, BoardIntent::BeginEditTitle, None).expect("edit title");
    apply_intent(&mut domain, &mut task, BoardIntent::EditInsert('!'), None).expect("dirty title");
    for _ in 0..8 {
        if task.input_mode() == BoardInputMode::TaskPage {
            break;
        }
        apply_intent(&mut domain, &mut task, BoardIntent::FormFocusNext, None)
            .expect("park editor inside task page");
    }
    assert_eq!(task.input_mode(), BoardInputMode::TaskPage);
    assert!(task.task_editing());
    for _ in 0..3 {
        apply_intent(&mut domain, &mut task, BoardIntent::StageLeft, None)
            .expect("park page toward board");
    }
    assert_eq!(task.wide_stage(), crate::ui::tier::WideStage::FullBoard);
    assert_eq!(task.input_mode(), BoardInputMode::Normal);
    assert!(task.has_unsaved_work());
    assert!(!handle_board_intent(
        &temp.store,
        &mut domain,
        &mut task,
        BoardIntent::CloseLayer,
        &mut recovery,
        false,
    )
    .expect("refuse root Esc"));
    assert!(task.has_unsaved_work());
    assert_eq!(
        task.message(),
        Some("save or cancel edits before switching tasks")
    );
}

#[test]
fn t64_clean_parked_edit_quits_on_the_first_root_escape() {
    let temp = TempStore::new("t64-clean-parked-quit");
    let (mut domain, mut model) = board_with_one_task();
    temp.store.save(&domain).expect("seed store");
    apply_intent(&mut domain, &mut model, BoardIntent::BeginEditTitle, None)
        .expect("begin unchanged edit");
    for _ in 0..8 {
        if model.input_mode() == BoardInputMode::TaskPage {
            break;
        }
        apply_intent(&mut domain, &mut model, BoardIntent::FormFocusNext, None)
            .expect("park text editor");
    }
    for _ in 0..3 {
        apply_intent(&mut domain, &mut model, BoardIntent::StageLeft, None)
            .expect("return to full board");
    }
    assert!(model.task_editing());
    assert!(model.root_escape_requests_quit());
    assert!(!model.has_unsaved_work());

    apply_intent(&mut domain, &mut model, BoardIntent::FocusSearch, None)
        .expect("search over parked page");
    apply_intent(&mut domain, &mut model, BoardIntent::CloseLayer, None)
        .expect("clear active search");
    assert!(
        !model.has_unsaved_work() && model.root_escape_requests_quit(),
        "closing search must restore the clean parked task-page mode"
    );
    apply_intent(&mut domain, &mut model, BoardIntent::FocusSearch, None)
        .expect("search over parked page again");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SearchQueryInsertText("behind".into()),
        None,
    )
    .expect("type parked-page search");
    apply_intent(&mut domain, &mut model, BoardIntent::PinSearch, None)
        .expect("pin parked-page search");
    assert!(
        !model.has_unsaved_work(),
        "pinning search must restore the clean parked task-page mode"
    );
    apply_intent(&mut domain, &mut model, BoardIntent::CloseLayer, None)
        .expect("clear pinned search");
    assert!(
        model.root_escape_requests_quit(),
        "clearing pinned search must restore root Escape"
    );
    assert!(handle_board_intent(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::CloseLayer,
        &mut SaveRecovery::new(),
        false,
    )
    .expect("first root Esc quits"));
}

#[test]
fn t64_ctrl_q_uses_non_editor_form_modes_before_the_form_mapper() {
    let (mut domain, mut model) = board_with_one_task();
    apply_intent(&mut domain, &mut model, BoardIntent::BeginEditTitle, None)
        .expect("open task form");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::FocusFormField(CaptureField::Scope),
        None,
    )
    .expect("focus scope");
    let ctrl_q = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL);
    assert_eq!(model.input_mode(), BoardInputMode::EditScope);
    assert_eq!(
        board_keyboard_intent(&model, model.input_mode(), ctrl_q),
        Some(BoardIntent::Quit)
    );

    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::OpenFormDropdown(CaptureField::Scope),
        None,
    )
    .expect("open scope picker");
    assert_eq!(model.input_mode(), BoardInputMode::FormDropdown);
    assert_eq!(
        board_keyboard_intent(&model, model.input_mode(), ctrl_q),
        Some(BoardIntent::Quit)
    );

    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::CancelFormDropdown,
        None,
    )
    .expect("close scope picker");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::FocusFormField(CaptureField::Title),
        None,
    )
    .expect("focus title editor");
    assert_eq!(model.input_mode(), BoardInputMode::EditTitle);
    assert_eq!(
        board_keyboard_intent(&model, model.input_mode(), ctrl_q),
        None
    );
}

#[test]
fn t64_escape_closes_help_then_either_split_then_quits() {
    for projects in [false, true] {
        let temp = TempStore::new("t64-split-escape");
        let (mut domain, mut model) = if projects {
            projects_overview_fixture()
        } else {
            board_with_one_task()
        };
        temp.store.save(&domain).expect("seed store");
        stage_right(&mut domain, &mut model, 1);
        assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Split);
        let tab = model.nav_tab();
        apply_intent(&mut domain, &mut model, BoardIntent::OpenHelp, None)
            .expect("Help above split");
        let area = Rect::new(0, 0, 110, 30);
        let mut recovery = SaveRecovery::new();
        for press in 0..3 {
            let mode = resolve_board_surface(area, &mut model);
            let intent = board_keyboard_intent_for_area(
                &model,
                area,
                mode,
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            )
            .expect("Esc route");
            let routed = route_board_intent(&model, intent);
            let quit = dispatch_board_intent(
                &temp.store,
                &mut domain,
                &mut model,
                BoardDispatchRoute {
                    area,
                    target: routed.target,
                },
                routed.intent,
                &mut recovery,
                false,
            )
            .expect("dispatch Esc");
            assert_eq!(quit, press == 2, "projects={projects}, press={press}");
            assert_eq!(
                model.wide_stage(),
                if press == 0 {
                    crate::ui::tier::WideStage::Split
                } else {
                    crate::ui::tier::WideStage::FullBoard
                }
            );
            assert_eq!(model.nav_tab(), tab);
            if projects && press == 1 {
                assert!(
                    model.right_seat().is_none(),
                    "collapsed preview stays closed after app sync"
                );
            }
        }
    }
}

#[test]
fn t64_narrowed_split_root_quits_without_collapsing_hidden_state() {
    for projects in [false, true] {
        for stages in 1..=if projects { 2 } else { 1 } {
            for width in [78, 109] {
                for help in [false, true] {
                    let temp = TempStore::new("t64-narrow-root");
                    let (mut domain, mut model) = if projects {
                        projects_overview_fixture()
                    } else {
                        board_with_one_task()
                    };
                    temp.store.save(&domain).unwrap();
                    stage_right(&mut domain, &mut model, stages);
                    sync_frame_presentation(Rect::new(0, 0, 110, 30), &model);
                    assert!(model.frame_wide());
                    let parked_stage = model.wide_stage();
                    let tab = model.nav_tab();
                    let area = Rect::new(0, 0, width, 30);
                    sync_frame_presentation(area, &model);
                    assert!(!model.frame_wide());
                    assert_eq!(model.input_mode(), BoardInputMode::Normal);
                    if help {
                        apply_intent(&mut domain, &mut model, BoardIntent::OpenHelp, None).unwrap();
                    }
                    for press in 0..=usize::from(help) {
                        let mode = resolve_board_surface(area, &mut model);
                        let intent = board_keyboard_intent_for_area(
                            &model,
                            area,
                            mode,
                            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                        )
                        .unwrap();
                        let routed = route_board_intent(&model, intent);
                        let quit = dispatch_board_intent(
                            &temp.store,
                            &mut domain,
                            &mut model,
                            BoardDispatchRoute {
                                area,
                                target: routed.target,
                            },
                            routed.intent,
                            &mut SaveRecovery::new(),
                            false,
                        )
                        .unwrap();
                        assert_eq!(quit, press == usize::from(help), "projects={projects}, stages={stages}, width={width}, help={help}, press={press}");
                        assert_eq!(
                            model.wide_stage(),
                            parked_stage,
                            "Esc does not mutate an unpainted stage"
                        );
                        assert_eq!(model.nav_tab(), tab);
                        assert_eq!(model.right_seat().is_some(), projects);
                    }
                }
            }
        }
    }
}

#[test]
fn t64_narrow_task_page_is_not_a_board_root() {
    let temp = TempStore::new("t64-narrow-page");
    let (mut domain, mut model) = board_with_one_task();
    temp.store.save(&domain).unwrap();
    stage_right(&mut domain, &mut model, 2);
    sync_frame_presentation(Rect::new(0, 0, 78, 30), &model);
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
    assert!(!model.root_escape_requests_quit());
    assert!(!handle_board_intent(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::CloseLayer,
        &mut SaveRecovery::new(),
        false,
    )
    .unwrap());
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Split);
}

#[test]
fn t64_narrow_header_escape_preserves_the_parked_split() {
    let (mut domain, mut model) = board_with_one_task();
    stage_right(&mut domain, &mut model, 1);
    sync_frame_presentation(Rect::new(0, 0, 110, 30), &model);
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleInboxGroup, None).unwrap();
    assert!(model.inbox_header_selected());
    sync_frame_presentation(Rect::new(0, 0, 78, 30), &model);
    assert_eq!(
        apply_intent(&mut domain, &mut model, BoardIntent::CloseLayer, None).unwrap(),
        IntentOutcome::None
    );
    assert_eq!(
        model.wide_stage(),
        crate::ui::tier::WideStage::Split,
        "a hidden split is not an Escape layer"
    );
    sync_frame_presentation(Rect::new(0, 0, 110, 30), &model);
    assert!(model.frame_wide());
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Split);
}

#[test]
fn t64_narrow_root_refuses_hidden_drafts_and_widening_restores_them() {
    for projects in [false, true] {
        let temp = TempStore::new("t64-narrow-draft");
        let (mut domain, mut model) = if projects {
            projects_overview_fixture()
        } else {
            board_with_one_task()
        };
        temp.store.save(&domain).unwrap();
        stage_right(&mut domain, &mut model, 2);
        sync_frame_presentation(Rect::new(0, 0, 110, 30), &model);
        apply_intent(
            &mut domain,
            model.input_target_mut(),
            BoardIntent::BeginEditTitle,
            None,
        )
        .unwrap();
        apply_intent(
            &mut domain,
            model.input_target_mut(),
            BoardIntent::EditInsert('!'),
            None,
        )
        .unwrap();
        let draft = model.input_target_mut().edit_buffer().to_owned();
        for _ in 0..8 {
            if model.input_mode() == BoardInputMode::TaskPage {
                break;
            }
            apply_intent(
                &mut domain,
                model.input_target_mut(),
                BoardIntent::FormFocusNext,
                None,
            )
            .unwrap();
        }
        assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
        apply_intent(&mut domain, &mut model, BoardIntent::StageLeft, None).unwrap();
        assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Split);
        sync_frame_presentation(Rect::new(0, 0, 78, 30), &model);
        assert_eq!(model.input_mode(), BoardInputMode::Normal);
        assert!(model.has_unsaved_work());
        assert!(!handle_board_intent(
            &temp.store,
            &mut domain,
            &mut model,
            BoardIntent::CloseLayer,
            &mut SaveRecovery::new(),
            false
        )
        .unwrap());
        assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Split);
        assert!(model.has_unsaved_work());
        assert_eq!(
            model.message(),
            Some("save or cancel edits before switching tasks")
        );
        sync_frame_presentation(Rect::new(0, 0, 110, 30), &model);
        stage_right(&mut domain, &mut model, 1);
        apply_intent(
            &mut domain,
            model.input_target_mut(),
            BoardIntent::FocusFormField(CaptureField::Title),
            None,
        )
        .unwrap();
        assert_eq!(model.input_target_mut().edit_buffer(), draft);
    }
}

#[test]
fn t64_split_escape_keeps_parked_drafts() {
    let temp = TempStore::new("t64-split-drafts");
    let (mut domain, mut model) = board_with_one_task();
    temp.store.save(&domain).expect("seed store");
    apply_intent(&mut domain, &mut model, BoardIntent::BeginEditTitle, None).unwrap();
    apply_intent(&mut domain, &mut model, BoardIntent::EditInsert('!'), None).unwrap();
    for _ in 0..8 {
        if model.input_mode() == BoardInputMode::TaskPage {
            break;
        }
        apply_intent(&mut domain, &mut model, BoardIntent::FormFocusNext, None).unwrap();
    }
    for _ in 0..2 {
        apply_intent(&mut domain, &mut model, BoardIntent::StageLeft, None).unwrap();
    }
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Split);
    assert!(model.task_session_dirty());
    assert!(!handle_board_intent(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::CloseLayer,
        &mut SaveRecovery::new(),
        false
    )
    .unwrap());
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::FullBoard);
    assert!(
        model.task_session_dirty(),
        "collapsing a task split parks its draft"
    );
    assert!(!handle_board_intent(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::CloseLayer,
        &mut SaveRecovery::new(),
        false
    )
    .unwrap());
    assert!(
        model.task_session_dirty(),
        "root Esc refuses the parked dirty draft"
    );

    let (mut domain, mut model, _) = projects_preview_fixture();
    apply_intent(
        &mut domain,
        model.input_target_mut(),
        BoardIntent::BeginEditTitle,
        None,
    )
    .unwrap();
    apply_intent(
        &mut domain,
        model.input_target_mut(),
        BoardIntent::EditInsert('!'),
        None,
    )
    .unwrap();
    let draft = model.right_seat().unwrap().edit_buffer().to_owned();
    apply_intent(&mut domain, &mut model, BoardIntent::StageLeft, None).unwrap();
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Split);
    assert_eq!(
        apply_intent(&mut domain, &mut model, BoardIntent::CloseLayer, None).unwrap(),
        IntentOutcome::None
    );
    assert_eq!(
        model.wide_stage(),
        crate::ui::tier::WideStage::Split,
        "a project preview with unsaved work cannot be discarded"
    );
    assert_eq!(model.right_seat().unwrap().edit_buffer(), draft);
    assert_eq!(
        model.message(),
        Some("save or cancel edits before switching tasks")
    );
}

#[test]
fn t64_ctrl_q_from_a_clean_nested_preview_quits_the_whole_board() {
    let temp = TempStore::new("t64-nested-global-quit");
    let (mut domain, mut model, _) = projects_preview_fixture();
    temp.store.save(&domain).expect("seed preview store");
    let area = Rect::new(0, 0, 110, 30);
    let intent = preview_key_intent(
        &mut model,
        area,
        KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL),
    );
    assert_eq!(intent, BoardIntent::Quit);
    let routed = route_board_intent(&model, intent);
    assert_eq!(routed.target, BoardIntentTarget::Focused);

    let mut recovery = SaveRecovery::new();
    assert!(dispatch_board_intent(
        &temp.store,
        &mut domain,
        &mut model,
        BoardDispatchRoute {
            area,
            target: routed.target,
        },
        routed.intent,
        &mut recovery,
        false,
    )
    .expect("nested global quit"));
}

#[test]
fn t64_focused_preview_quit_preserves_a_dirty_outer_task() {
    let temp = TempStore::new("t64-outer-dirty-quit");
    let (mut domain, mut model) = board_with_one_task();
    temp.store.save(&domain).expect("seed store");
    apply_intent(&mut domain, &mut model, BoardIntent::BeginEditTitle, None)
        .expect("edit outer task");
    apply_intent(&mut domain, &mut model, BoardIntent::EditInsert('!'), None)
        .expect("dirty outer title");
    let draft = model.edit_buffer().to_owned();
    for _ in 0..8 {
        if model.input_mode() == BoardInputMode::TaskPage {
            break;
        }
        apply_intent(&mut domain, &mut model, BoardIntent::FormFocusNext, None)
            .expect("park editor");
    }
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
    for _ in 0..3 {
        apply_intent(&mut domain, &mut model, BoardIntent::StageLeft, None)
            .expect("park task page");
    }
    assert!(model.root_escape_requests_quit());
    assert!(model.has_unsaved_work());
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Projects),
        None,
    )
    .expect("switch to projects with outer draft parked");
    stage_right(&mut domain, &mut model, 2);
    let area = Rect::new(0, 0, 110, 30);
    let intent = preview_key_intent(
        &mut model,
        area,
        KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL),
    );
    assert_eq!(intent, BoardIntent::Quit);
    assert!(model.project_right_seat_focused());
    assert!(!model.right_seat().unwrap().has_unsaved_work());
    let routed = route_board_intent(&model, intent);
    assert_eq!(routed.target, BoardIntentTarget::Focused);
    assert!(!dispatch_board_intent(
        &temp.store,
        &mut domain,
        &mut model,
        BoardDispatchRoute {
            area,
            target: routed.target
        },
        routed.intent,
        &mut SaveRecovery::new(),
        false,
    )
    .expect("outer draft refuses focused quit"));
    assert!(model.task_session_dirty());
    assert_eq!(
        model.message(),
        Some("save or cancel edits before switching tasks")
    );
    // Return to the parked task and inspect the actual title, not just a dirty flag.
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::ProjectBoard),
        None,
    )
    .expect("return to outer task");
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::FocusFormField(CaptureField::Title),
        None,
    )
    .expect("inspect parked title");
    assert_eq!(model.edit_buffer(), draft);
}

#[test]
fn t64_quit_over_failed_save_preserves_the_recovery_banner() {
    for capture in [false, true] {
        let temp = TempStore::new("t64-recovery-banner");
        let (mut domain, mut model) = board_with_one_task();
        temp.store.save(&domain).expect("seed store");
        let baseline = domain.clone();
        let save = if capture {
            let snapshot = crate::context::build_snapshot(
                &crate::context::RawHostContext::default(),
                temp.dir.to_str().expect("scratch path"),
            );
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
                BoardIntent::QuickAddInsertText("unsaved capture".into()),
                None,
            )
            .expect("type quick add");
            BoardIntent::QuickAddSave
        } else {
            apply_intent(&mut domain, &mut model, BoardIntent::BeginEditTitle, None)
                .expect("edit task");
            apply_intent(&mut domain, &mut model, BoardIntent::EditInsert('!'), None)
                .expect("dirty task");
            BoardIntent::ConfirmEdit
        };
        let mut recovery = SaveRecovery::new();
        apply_board_intent_with_save_recovery(
            &mut domain,
            &mut model,
            &mut recovery,
            BoardSaveContext {
                baseline,
                intent: save,
                snapshot: None,
            },
            |_| Err("disk full".into()),
        )
        .expect("failed persistence enters recovery");
        assert!(recovery.is_pending());
        assert!(model.has_unsaved_work());
        let banner = model.message().expect("failure banner").to_owned();
        assert!(banner.contains("disk full"));
        apply_intent(&mut domain, &mut model, BoardIntent::OpenHelp, None)
            .expect("Help over failed save");
        for key in ['q', 'c'] {
            let intent = board_keyboard_intent(
                &model,
                model.input_mode(),
                KeyEvent::new(KeyCode::Char(key), KeyModifiers::CONTROL),
            )
            .expect("Help quit shortcut");
            assert_eq!(intent, BoardIntent::Quit);
            assert!(!dispatch_board_intent(
                &temp.store,
                &mut domain,
                &mut model,
                BoardDispatchRoute {
                    area: Rect::new(0, 0, 78, 24),
                    target: BoardIntentTarget::Focused
                },
                intent,
                &mut recovery,
                false,
            )
            .expect("recovery prevents quit"));
            assert_eq!(
                model.message(),
                Some(banner.as_str()),
                "capture={capture}, key={key}"
            );
            assert_eq!(model.input_mode(), BoardInputMode::Help);
            assert!(recovery.is_pending());
            assert!(model.has_unsaved_work());
        }
        apply_intent(&mut domain, &mut model, BoardIntent::CloseLayer, None)
            .expect("Esc closes Help");
        assert_eq!(model.input_mode(), BoardInputMode::SaveRecovery);
        assert_eq!(model.message(), Some(banner.as_str()));
    }
}

#[test]
fn t64_dirty_nested_preview_refuses_global_quit_and_keeps_its_draft() {
    let temp = TempStore::new("t64-nested-dirty-quit");
    let (mut domain, mut model, _) = projects_preview_fixture();
    temp.store.save(&domain).expect("seed preview store");
    apply_intent(
        &mut domain,
        model.input_target_mut(),
        BoardIntent::OpenCapture,
        None,
    )
    .expect("open nested quick add");
    apply_intent(
        &mut domain,
        model.input_target_mut(),
        BoardIntent::QuickAddInsertText("nested draft".into()),
        None,
    )
    .expect("type nested draft");
    apply_intent(&mut domain, &mut model, BoardIntent::StageLeft, None)
        .expect("park nested preview");
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Split);

    let mut recovery = SaveRecovery::new();
    assert!(!handle_board_intent(
        &temp.store,
        &mut domain,
        &mut model,
        BoardIntent::Quit,
        &mut recovery,
        false,
    )
    .expect("refuse nested quit"));
    assert_eq!(
        model.right_seat().map(BoardModel::quick_add_title_value),
        Some("nested draft")
    );
    assert_eq!(
        model.message(),
        Some("save or cancel edits before switching tasks")
    );
}

/// The palette and Help stay usable over a failed save, so their query edits, the word
/// delete included, pass the recovery gate instead of re-raising the failure banner.
#[test]
fn query_word_deletes_pass_the_save_recovery_gate() {
    let mut domain = DomainState::new();
    let mut model = BoardModel::from_domain(&domain, None);
    let mut recovery = SaveRecovery::new();
    recovery.fail(DomainState::new(), DomainState::new(), "save failed");
    model.begin_save_recovery("save failed");
    let mut run = |domain: &mut DomainState, model: &mut BoardModel, intent: BoardIntent| {
        apply_board_intent_with_save_recovery(
            domain,
            model,
            &mut recovery,
            BoardSaveContext {
                baseline: DomainState::new(),
                intent,
                snapshot: None,
            },
            |_| Ok(()),
        )
        .expect("intent over recovery");
    };

    run(&mut domain, &mut model, BoardIntent::OpenCommandPalette);
    assert_eq!(model.input_mode(), BoardInputMode::Palette);
    for character in "new task".chars() {
        run(
            &mut domain,
            &mut model,
            BoardIntent::CommandQueryInsert(character),
        );
    }
    run(&mut domain, &mut model, BoardIntent::CommandQueryDeleteWord);
    assert_eq!(model.input_mode(), BoardInputMode::Palette);
    assert_eq!(model.command_query(), "new ");
    run(&mut domain, &mut model, BoardIntent::CloseCommandSurface);

    run(&mut domain, &mut model, BoardIntent::OpenHelp);
    assert_eq!(model.input_mode(), BoardInputMode::Help);
    for character in "word left".chars() {
        run(
            &mut domain,
            &mut model,
            BoardIntent::HelpQueryInsert(character),
        );
    }
    run(&mut domain, &mut model, BoardIntent::HelpQueryDeleteWord);
    assert_eq!(model.input_mode(), BoardInputMode::Help);
    assert_eq!(model.help_query(), "word ");
}

#[test]
fn t64_save_recovery_refuses_quit_but_quick_capture_keeps_ctrl_c() {
    let temp = TempStore::new("t64-recovery-capture-quit");
    let mut domain = DomainState::new();
    temp.store.save(&domain).expect("seed store");
    let mut model = BoardModel::from_domain(&domain, None);
    let mut recovery = SaveRecovery::new();
    recovery.fail(DomainState::new(), DomainState::new(), "save failed");
    model.begin_save_recovery("save failed");
    apply_intent(&mut domain, &mut model, BoardIntent::OpenHelp, None)
        .expect("open Help over recovery");
    assert_eq!(model.input_mode(), BoardInputMode::Help);
    assert_eq!(
        apply_board_intent_with_save_recovery(
            &mut domain,
            &mut model,
            &mut recovery,
            BoardSaveContext {
                baseline: DomainState::new(),
                intent: BoardIntent::Quit,
                snapshot: None,
            },
            |_| Ok(()),
        )
        .expect("recovery quit is inert"),
        IntentOutcome::None
    );
    assert!(recovery.is_pending());
    assert_eq!(
        model.input_mode(),
        BoardInputMode::Help,
        "Ctrl+Q remains inert without dismissing Help over recovery"
    );
    apply_intent(&mut domain, &mut model, BoardIntent::CloseLayer, None).expect("Esc closes Help");
    assert_eq!(model.input_mode(), BoardInputMode::SaveRecovery);

    let mut recovery = SaveRecovery::new();
    let mut capture = BoardModel::from_domain(&domain, None);
    apply_intent(&mut domain, &mut capture, BoardIntent::OpenCapture, None).expect("open capture");
    apply_intent(
        &mut domain,
        &mut capture,
        BoardIntent::QuickAddInsertText("unsaved popup draft".into()),
        None,
    )
    .expect("type capture");
    apply_intent(&mut domain, &mut capture, BoardIntent::ExpandQuickAdd, None)
        .expect("expand capture");
    apply_intent(&mut domain, &mut capture, BoardIntent::FormFocusNext, None)
        .expect("focus non-editor step selection");
    assert_eq!(capture.input_mode(), BoardInputMode::CapturePage);
    let intent = board_keyboard_intent(
        &capture,
        capture.input_mode(),
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
    )
    .expect("existing Ctrl+C quit shortcut");
    assert!(handle_board_intent(
        &temp.store,
        &mut domain,
        &mut capture,
        intent,
        &mut recovery,
        true,
    )
    .expect("quick capture retains Ctrl+C exit"));
    assert!(capture.board_form_open());
    assert_eq!(capture.message(), None);
}

#[test]
fn copy_task_number_sends_the_exact_displayed_identifier() {
    let temp = TempStore::new("copy-task-number-payload");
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
    let domain = temp.store.load().expect("reload numbered task");
    let mut model = BoardModel::from_domain(&domain, None);
    let mut copied = None;

    copy_task_number_with(&domain, &mut model, id, |text| {
        copied = Some(text.to_string());
        true
    });

    assert_eq!(copied.as_deref(), Some("T1"));
    assert_eq!(model.message(), Some("copy sent: T1"));
}
