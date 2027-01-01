use super::*;

#[test]
fn projects_preview_opening_is_gated_at_the_app_boundary() {
    let (mut domain, mut model) = projects_overview_fixture();
    let narrow = Rect::new(0, 0, 109, 24);
    let wide = Rect::new(0, 0, 110, 24);

    assert_eq!(
        board_intent_for_presentation(narrow, &model, BoardIntent::StageRight),
        None,
        "a narrow projects index has no preview stage"
    );
    apply_intent(&mut domain, &mut model, BoardIntent::SelectNext, None)
        .expect("move the narrow index cursor");
    auto_open_projects_preview(narrow, &mut model, &BoardIntent::SelectNext);
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::FullBoard);
    assert!(model.right_seat().is_none());

    auto_open_projects_preview(wide, &mut model, &BoardIntent::SelectNext);
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Split);
    assert!(model.right_seat().is_some());
}

#[test]
fn projects_preview_clicking_a_project_row_at_wide_width_opens_the_preview() {
    let (mut domain, mut model) = projects_overview_fixture();
    let area = Rect::new(0, 0, 110, 30);
    sync_frame_presentation(area, &model);
    let hits = board_hit_map(area, &model);
    let row = hits
        .regions
        .iter()
        .find(|hit| matches!(hit.target, crate::ui::render::QueueHitTarget::ProjectRow(1)))
        .expect("second project row hit")
        .area;
    let intent = map_responsive_board_mouse(&model, &hits, area, left_click(row.x, row.y))
        .expect("project row click");
    assert_eq!(intent, BoardIntent::SelectProjectRow(1));

    apply_intent(&mut domain, &mut model, intent, None).expect("select project row");
    auto_open_projects_preview(area, &mut model, &BoardIntent::SelectProjectRow(1));

    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Split);
    assert_eq!(
        model
            .right_seat()
            .and_then(BoardModel::active_project)
            .map(Path::to_path_buf),
        Some(PathBuf::from("/repos/beta"))
    );
}

#[test]
fn projects_preview_rail_parks_on_narrow_resize_and_restores_the_seat() {
    let (mut domain, mut model) = projects_overview_fixture();
    stage_right(&mut domain, &mut model, 2);
    let narrow = Rect::new(0, 0, 109, 30);
    let wide = Rect::new(0, 0, 110, 30);
    let project = model
        .right_seat()
        .and_then(BoardModel::active_project)
        .map(Path::to_path_buf)
        .expect("rail project");
    let selected = model
        .right_seat()
        .and_then(BoardModel::selected_id)
        .expect("rail task selection");
    assert!(model.project_right_seat_focused());

    sync_frame_presentation(narrow, &model);
    assert!(!model.project_right_seat_focused());
    let mode = resolve_board_surface(narrow, &mut model);
    let next = board_keyboard_intent_for_area(
        &model,
        narrow,
        mode,
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
    )
    .expect("narrow index key");
    assert_eq!(next, BoardIntent::SelectNext);
    apply_intent(&mut domain, &mut model, next, None).expect("move the parked index");
    assert_eq!(
        model.projects_cursor(),
        1,
        "narrow keys move the painted index"
    );
    assert_eq!(
        model
            .right_seat()
            .and_then(BoardModel::active_project)
            .map(Path::to_path_buf),
        Some(project.clone()),
        "narrow index movement keeps the parked seat session"
    );
    assert_eq!(
        model.right_seat().and_then(BoardModel::selected_id),
        Some(selected)
    );

    let before = domain.cloned_tasks();
    let mode = resolve_board_surface(narrow, &mut model);
    let complete = board_keyboard_intent_for_area(
        &model,
        narrow,
        mode,
        KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
    )
    .expect("narrow verb key");
    apply_intent(&mut domain, &mut model, complete, None).expect("narrow verb");
    assert_eq!(
        domain.cloned_tasks(),
        before,
        "hidden preview receives no mutation"
    );

    sync_frame_presentation(wide, &model);
    assert!(model.project_right_seat_focused());
    assert_eq!(
        model.right_seat().and_then(BoardModel::selected_id),
        Some(selected)
    );
    assert_eq!(
        model
            .right_seat()
            .and_then(BoardModel::active_project)
            .map(Path::to_path_buf),
        Some(project),
        "widening restores the same rail session"
    );
}

#[test]
fn switching_to_a_project_keeps_the_existing_task_slider_stage() {
    let mut domain = DomainState::new();
    domain
        .create(
            "project task",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("project task");
    let mut model =
        BoardModel::from_tasks(domain.cloned_tasks(), Some(PathBuf::from("/repos/project")));
    apply_intent(&mut domain, &mut model, BoardIntent::StageRight, None).expect("open task pane");
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Split);
    assert_eq!(model.nav_tab(), NavTab::Desk);
    assert!(model.right_seat().is_none());

    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::ProjectBoard),
        None,
    )
    .expect("switch to project tab");
    assert_eq!(
        model.wide_stage(),
        crate::ui::tier::WideStage::Split,
        "switching tabs must not collapse the task slider"
    );
}

#[test]
fn leaving_projects_clears_its_preview_stage_and_seat() {
    let (mut domain, mut model) = projects_overview_fixture();
    stage_right(&mut domain, &mut model, 2);
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Rail);
    assert!(model.right_seat().is_some());

    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Desk),
        None,
    )
    .expect("leave projects");
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::FullBoard);
    assert!(model.right_seat().is_none());
}

#[test]
fn nested_project_routes_keep_escape_and_global_navigation_on_the_outer_board() {
    let (_domain, model, _) = projects_preview_fixture();
    assert!(model.project_right_seat_focused());

    let collapse = route_board_intent(&model, BoardIntent::CollapseDetail);
    assert_eq!(collapse.intent, BoardIntent::StageLeft);
    assert_eq!(collapse.target, BoardIntentTarget::Outer);
    assert!(!collapse.return_to_index);

    let close = route_board_intent(&model, BoardIntent::CloseLayer);
    assert_eq!(close.intent, BoardIntent::CloseLayer);
    assert_eq!(close.target, BoardIntentTarget::Focused);
    assert!(close.return_to_index);

    let navigation = route_board_intent(&model, BoardIntent::SelectNavTab(NavTab::Desk));
    assert_eq!(navigation.target, BoardIntentTarget::Outer);
}

#[test]
fn projects_preview_escape_clears_right_marks_before_returning_to_the_index() {
    let (mut domain, mut model, _) = projects_preview_fixture();
    apply_intent(
        &mut domain,
        model.input_target_mut(),
        BoardIntent::ToggleMarkMode,
        None,
    )
    .expect("enter right-seat mark mode");
    apply_intent(
        &mut domain,
        model.input_target_mut(),
        BoardIntent::MarkToggle,
        None,
    )
    .expect("mark right-seat task");
    assert_eq!(model.right_seat().expect("right seat").marked_count(), 1);

    let left = route_board_intent(&model, BoardIntent::CollapseDetail);
    assert_eq!(left.intent, BoardIntent::StageLeft);
    assert_eq!(left.target, BoardIntentTarget::Outer);

    let first = route_board_intent(&model, BoardIntent::CloseLayer);
    assert_eq!(first.target, BoardIntentTarget::Focused);
    assert!(
        !first.return_to_index,
        "the first Escape is spent only on marks"
    );
    apply_intent(
        &mut domain,
        board_intent_target_mut(&mut model, first.target),
        first.intent,
        None,
    )
    .expect("clear right-seat marks");
    assert_eq!(model.right_seat().expect("right seat").marked_count(), 0);
    assert!(!model.right_seat().expect("right seat").mark_mode_active());
    assert!(model.project_right_seat_focused());

    let second = route_board_intent(&model, BoardIntent::CloseLayer);
    assert!(second.return_to_index, "the next Escape resumes closing");
}

#[test]
fn empty_projects_preview_mark_mode_spends_escape_before_returning_to_index() {
    let (mut domain, mut model, _) = projects_preview_fixture();
    apply_intent(
        &mut domain,
        model.input_target_mut(),
        BoardIntent::ToggleMarkMode,
        None,
    )
    .expect("enter empty right-seat mark mode");
    let area = Rect::new(0, 0, 110, 30);
    assert_eq!(
        preview_key_intent(
            &mut model,
            area,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        ),
        BoardIntent::MarkClear
    );
    assert_eq!(
        preview_key_intent(
            &mut model,
            area,
            KeyEvent::new(KeyCode::Char('M'), KeyModifiers::SHIFT),
        ),
        BoardIntent::ToggleMarkMode
    );

    let close = route_board_intent(&model, BoardIntent::CloseLayer);
    assert_eq!(close.target, BoardIntentTarget::Focused);
    assert!(!close.return_to_index);
}

#[test]
fn projects_preview_starts_from_the_configured_project_layout() {
    let mut domain = DomainState::new();
    domain
        .create(
            "preview task",
            None,
            TaskScope::Project {
                path: "/repos/preview".into(),
            },
            ProvenanceOrigin::Manual,
            Some("ship".into()),
        )
        .expect("create preview task");
    let mut model = BoardModel::from_domain(&domain, None);
    model.set_layout_defaults(crate::agents::BoardDefaults {
        project_group: crate::ui::queue::GroupBy::Assignee,
        project_sort: crate::ui::queue::SortBy::Title,
        ..Default::default()
    });
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Projects),
        None,
    )
    .expect("open projects overview");
    stage_right(&mut domain, &mut model, 2);
    let right = model.right_seat().expect("preview seat");
    assert_eq!(right.layout().group, crate::ui::queue::GroupBy::Assignee);
    assert_eq!(right.layout().sort, crate::ui::queue::SortBy::Title);
}

#[test]
fn projects_preview_keeps_its_own_group_state() {
    let (mut domain, mut model, _id) = projects_preview_fixture();
    let area = Rect::new(0, 0, 110, 30);
    let intent = preview_key_intent(
        &mut model,
        area,
        KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
    );
    assert_eq!(intent, BoardIntent::OpenGroupPicker);
    apply_intent(&mut domain, model.input_target_mut(), intent, None).expect("open picker");
    let thread = model
        .right_seat()
        .expect("preview seat")
        .visible_list_picker_options()
        .iter()
        .position(|(_, option)| option.label == "thread")
        .expect("a project board offers thread grouping");
    apply_intent(
        &mut domain,
        model.input_target_mut(),
        BoardIntent::SelectListOption(thread),
        None,
    )
    .expect("group the preview");
    let right = model.right_seat().expect("preview seat");
    assert_eq!(right.layout().group, crate::ui::queue::GroupBy::Thread);
    assert_eq!(model.layout().group, crate::ui::queue::GroupBy::None);
}

#[test]
fn projects_preview_header_paints_group_sort_and_filter_controls_that_click_through() {
    let (mut domain, mut model, _id) = projects_preview_fixture();
    let area = Rect::new(0, 0, 110, 30);
    sync_frame_presentation(area, &model);
    assert!(model.project_right_seat_focused());
    let task_column = model.responsive_geometry(area).task;
    for (target, kind) in [
        (
            crate::ui::render::QueueHitTarget::NavGroup,
            crate::ui::board::ListPickerKind::GroupBy,
        ),
        (
            crate::ui::render::QueueHitTarget::NavSort,
            crate::ui::board::ListPickerKind::SortBy,
        ),
        (
            crate::ui::render::QueueHitTarget::NavChip,
            crate::ui::board::ListPickerKind::ThreadFilter,
        ),
    ] {
        let hits = board_hit_map(area, &model);
        let hit = hits
            .regions
            .iter()
            .find(|hit| hit.target == target && task_column.contains(hit.area.into()))
            .unwrap_or_else(|| panic!("the preview header paints {target:?}"))
            .area;
        let click = left_click(hit.x + 1, hit.y);
        let intent = map_responsive_board_mouse(&model, &hits, area, click).expect("control click");
        let seat = mouse_intent_target_mut(&mut model, area, click, &hits, &intent);
        apply_intent(&mut domain, seat, intent, None).expect("open picker");
        let right = model.right_seat().expect("preview seat");
        assert_eq!(right.list_picker_kind(), Some(kind), "{target:?}");
        assert_eq!(model.list_picker_kind(), None, "the index keeps no picker");
        apply_intent(
            &mut domain,
            model.input_target_mut(),
            BoardIntent::CancelListPicker,
            None,
        )
        .expect("close picker");
    }
}

#[test]
fn a_split_click_on_a_preview_header_control_slides_and_opens_the_preview_picker() {
    let (mut domain, mut model) = projects_overview_fixture();
    stage_right(&mut domain, &mut model, 1);
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Split);
    let area = Rect::new(0, 0, 110, 30);
    let task_area = model.responsive_geometry(area).task;
    let hits = board_hit_map(area, &model);
    let control = hits
        .regions
        .iter()
        .find(|hit| {
            task_area.contains(hit.area.as_position())
                && hit.target == crate::ui::render::QueueHitTarget::NavSort
        })
        .expect("the dim Split preview paints its sort control")
        .area;
    let click = click_at(control);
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
    let intent = intent.expect("the same click dispatches after the slide");
    assert_eq!(intent, BoardIntent::OpenSortPicker);
    let seat = mouse_intent_target_mut(&mut model, area, click, &hits, &intent);
    apply_intent(&mut domain, seat, intent, None).expect("open sort picker");
    assert_eq!(
        model.right_seat().and_then(BoardModel::list_picker_kind),
        Some(crate::ui::board::ListPickerKind::SortBy)
    );
    assert_eq!(model.list_picker_kind(), None, "the index keeps no picker");
}

#[test]
fn a_narrow_preview_header_drops_default_controls_before_a_chosen_group() {
    let thread = "x".repeat(40);
    let mut domain = DomainState::new();
    domain
        .create(
            "threaded preview task",
            None,
            TaskScope::Project {
                path: "/repos/preview".into(),
            },
            ProvenanceOrigin::Manual,
            Some(thread.clone()),
        )
        .expect("create");
    let mut model = BoardModel::from_domain(&domain, None);
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Projects),
        None,
    )
    .expect("projects");
    stage_right(&mut domain, &mut model, 2);
    let area = Rect::new(0, 0, 110, 30);
    sync_frame_presentation(area, &model);
    assert!(model.project_right_seat_focused());
    let mut pick = |model: &mut BoardModel, open: BoardIntent, label: &str| {
        apply_intent(&mut domain, model.input_target_mut(), open, None).expect("open");
        let index = model
            .right_seat()
            .expect("preview seat")
            .visible_list_picker_options()
            .iter()
            .position(|(_, option)| option.label.starts_with(label))
            .unwrap_or_else(|| panic!("picker offers {label}"));
        apply_intent(
            &mut domain,
            model.input_target_mut(),
            BoardIntent::SelectListOption(index),
            None,
        )
        .expect("pick");
    };
    pick(&mut model, BoardIntent::OpenGroupPicker, "thread");
    pick(
        &mut model,
        BoardIntent::OpenThreadFilterPicker,
        &format!("#{thread}"),
    );
    let hits = board_hit_map(area, &model);
    let task_area = model.responsive_geometry(area).task;
    let painted: Vec<_> = hits
        .regions
        .iter()
        .filter(|hit| task_area.contains(hit.area.as_position()))
        .map(|hit| hit.target)
        .collect();
    use crate::ui::render::QueueHitTarget::{NavChip, NavGroup, NavSort};
    assert!(
        painted.contains(&NavGroup) && painted.contains(&NavChip),
        "the chosen group and the filter stay: {painted:?}"
    );
    assert!(
        !painted.contains(&NavSort),
        "the default sort drops first: {painted:?}"
    );
}

#[test]
fn projects_preview_keyboard_uses_right_seat_for_task_actions() {
    let (mut domain, mut model, id) = projects_preview_fixture();
    let area = Rect::new(0, 0, 110, 30);
    let intent = preview_key_intent(
        &mut model,
        area,
        KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
    );
    assert_eq!(intent, BoardIntent::Complete);
    apply_intent(&mut domain, model.input_target_mut(), intent, None)
        .expect("complete preview task");
    assert_eq!(
        domain.get(id).map(|task| task.status),
        Some(HumanStatus::Done)
    );
    assert!(
        model.selected_id().is_none(),
        "the index has no task selection"
    );
}

#[test]
fn projects_preview_right_seat_inherits_agent_profiles_when_it_is_created() {
    let temp = TempStore::new("projects-preview-agents");
    std::fs::write(
        temp.dir.join("config.toml"),
        "[agent.reviewer]\ncommand = [\"true\"]\n",
    )
    .expect("write profiles");
    let profiles = crate::agents::AgentProfiles::load(&temp.dir).expect("load profiles");
    let mut domain = DomainState::new();
    let id = domain
        .create(
            "preview assignment",
            None,
            TaskScope::Project {
                path: "/repos/preview".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create preview task");
    let mut model = BoardModel::from_domain(&domain, None);
    model.set_agent_profiles(&profiles);
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Projects),
        None,
    )
    .expect("open projects overview");
    stage_right(&mut domain, &mut model, 2);

    apply_intent(
        &mut domain,
        model.input_target_mut(),
        BoardIntent::OpenAssigneePicker,
        None,
    )
    .expect("open right-seat assignee picker");
    assert_eq!(
        model
            .input_target_mut()
            .selected_list_picker_option()
            .map(|(_, option)| option.label),
        Some("@reviewer".to_string()),
        "the inherited profile is offered"
    );
    assert_eq!(
        apply_intent(
            &mut domain,
            model.input_target_mut(),
            BoardIntent::ConfirmListPicker,
            None,
        )
        .expect("assign in right seat"),
        IntentOutcome::Persist
    );
    assert_eq!(
        domain.get(id).expect("preview task").assignee.as_deref(),
        Some("reviewer")
    );
}

#[test]
fn projects_preview_right_seat_builds_and_spends_its_own_marked_set() {
    let (mut domain, mut model) = projects_preview_open_tasks_fixture();
    let area = Rect::new(0, 0, 110, 30);
    let header = crate::ui::queue::INBOX_HEADER_ROW_ID;
    let tasks: Vec<_> = model
        .right_seat()
        .expect("projects rail has a right seat")
        .visible_ids()
        .into_iter()
        .filter(|id| *id != header)
        .take(2)
        .collect();
    assert_eq!(tasks.len(), 2);
    let activate = preview_key_intent(
        &mut model,
        area,
        KeyEvent::new(KeyCode::Char('M'), KeyModifiers::SHIFT),
    );
    assert_eq!(activate, BoardIntent::ToggleMarkMode);
    apply_intent(&mut domain, model.input_target_mut(), activate, None)
        .expect("enter right-seat mark mode");
    while selected_row(model.right_seat().expect("right seat")) != Some(tasks[0]) {
        apply_intent(
            &mut domain,
            model.input_target_mut(),
            BoardIntent::SelectNext,
            None,
        )
        .expect("select first project task");
    }

    let extend = preview_key_intent(
        &mut model,
        area,
        KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT),
    );
    assert_eq!(
        extend,
        BoardIntent::MarkExtend(crate::ui::input::MarkDirection::Down)
    );
    apply_intent(&mut domain, model.input_target_mut(), extend, None)
        .expect("mark and move in right seat");
    assert!(model
        .right_seat()
        .expect("right seat")
        .marked_ids()
        .contains(&tasks[0]));

    while selected_row(model.right_seat().expect("right seat")) != Some(tasks[1]) {
        apply_intent(
            &mut domain,
            model.input_target_mut(),
            BoardIntent::SelectNext,
            None,
        )
        .expect("select second project task");
    }
    let toggle = preview_key_intent(
        &mut model,
        area,
        KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
    );
    assert_eq!(toggle, BoardIntent::MarkToggle);
    apply_intent(&mut domain, model.input_target_mut(), toggle, None)
        .expect("mark second project task");

    let complete = preview_key_intent(
        &mut model,
        area,
        KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
    );
    apply_intent(&mut domain, model.input_target_mut(), complete, None)
        .expect("complete right-seat marks");
    assert!(tasks
        .iter()
        .all(|id| domain.get(*id).expect("task").status == HumanStatus::Done));
    assert_eq!(model.right_seat().expect("right seat").marked_count(), 0);
}

#[test]
fn projects_preview_search_uses_the_focused_right_seat() {
    let (mut domain, mut model, _) = projects_preview_fixture();
    let area = Rect::new(0, 0, 110, 30);
    let search = preview_key_intent(
        &mut model,
        area,
        KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
    );
    assert_eq!(search, BoardIntent::FocusSearch);
    apply_intent(&mut domain, model.input_target_mut(), search, None)
        .expect("focus right-seat search");
    assert_eq!(model.input_mode(), BoardInputMode::Search);
    assert_eq!(
        model.right_seat().map(BoardModel::input_mode),
        Some(BoardInputMode::Search)
    );
    apply_intent(
        &mut domain,
        model.input_target_mut(),
        BoardIntent::SearchQueryInsertText("missing".into()),
        None,
    )
    .expect("filter right-seat tasks");
    assert!(model
        .right_seat()
        .expect("right seat")
        .visible_ids()
        .is_empty());
    assert_eq!(
        model.project_rows().len(),
        1,
        "left index remains unfiltered"
    );

    apply_intent(
        &mut domain,
        model.input_target_mut(),
        BoardIntent::PinSearch,
        None,
    )
    .expect("pin right-seat search");
    let arrow = route_board_intent(&model, BoardIntent::CollapseDetail);
    assert_eq!(arrow.intent, BoardIntent::StageLeft);
    assert_eq!(arrow.target, BoardIntentTarget::Outer);
    assert!(
        !arrow.return_to_index,
        "left arrow leaves Rail even while search is pinned"
    );
    let routed = route_board_intent(&model, BoardIntent::CloseLayer);
    assert_eq!(routed.target, BoardIntentTarget::Focused);
    assert!(
        !routed.return_to_index,
        "pinned search clears before leaving"
    );
    apply_intent(&mut domain, model.input_target_mut(), routed.intent, None)
        .expect("clear right-seat search");
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Rail);
    assert_eq!(model.right_seat().map(BoardModel::search_query), Some(""));
}

#[test]
fn projects_preview_right_seat_selection_stays_on_visible_task_after_sync() {
    let (mut domain, mut model) = projects_preview_open_tasks_fixture();
    let area = Rect::new(0, 0, 110, 30);
    let header = crate::ui::queue::INBOX_HEADER_ROW_ID;
    let visible = model
        .right_seat()
        .expect("projects rail has a right seat")
        .visible_ids();
    let first_task = visible
        .iter()
        .copied()
        .find(|id| *id != header)
        .expect("open task is visible");
    let second_task = visible
        .iter()
        .copied()
        .find(|id| *id != header && *id != first_task)
        .expect("second open task is visible");

    // Make the task immediately below the inbox heading the selected row. Completing it
    // must reanchor to the surviving task, not to the heading that sits between them.
    while selected_row(model.right_seat().expect("projects rail has a right seat"))
        != Some(first_task)
    {
        apply_intent(
            &mut domain,
            model.input_target_mut(),
            BoardIntent::SelectNext,
            None,
        )
        .expect("advance right-seat selection");
    }
    assert_eq!(selected_row(model.right_seat().unwrap()), Some(first_task));

    let intent = preview_key_intent(
        &mut model,
        area,
        KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
    );
    let routed = route_board_intent(&model, intent);
    assert_eq!(routed.target, BoardIntentTarget::Focused);
    assert_eq!(routed.intent, BoardIntent::Complete);
    apply_intent(
        &mut domain,
        board_intent_target_mut(&mut model, routed.target),
        routed.intent,
        None,
    )
    .expect("complete right-seat task");

    let recovery = SaveRecovery::<DomainState>::new();
    sync_focused_project_preview(&mut model, &domain, &recovery);

    let right = model.right_seat().expect("projects rail has a right seat");
    assert_eq!(right.selected_id(), Some(second_task));
    assert!(
        right.visible_ids().contains(&second_task),
        "right-seat selection must remain on a painted row"
    );
    assert_ne!(selected_row(right), Some(header));
}

#[test]
fn projects_preview_inert_click_disarms_the_right_seat_cleanup_card_double_click() {
    let area = Rect::new(0, 0, 110, 30);
    let (_domain, mut model) = projects_preview_open_tasks_fixture();
    sync_frame_presentation(area, &model);
    assert!(model.project_right_seat_focused());
    let task = model
        .right_seat()
        .and_then(BoardModel::selected_id)
        .expect("right seat task");
    let row = CleanupRow {
        in_folder: false,
        merge_check: None,
        check_failed: false,
        pr: crate::ui::board::CleanupPr::default(),
        unreachable_remote: None,
        inspected: None,
        task_id: task,
        number: 1,
        worktree: "/tmp/tsk-t1-preview".into(),
        branch: "tsk/t1-preview".into(),
        base: "main".into(),
        dirty: false,
        dirty_files: Vec::new(),
        checked_out_elsewhere: false,
        branch_merged: true,
        base_available: true,
        warning: None,
        workspace_exists: true,
    };
    let seat = model.input_target_mut();
    seat.begin_cleanup_prompt(crate::ui::board::CleanupPrompt::single(row));
    seat.cleanup_prompt_mut()
        .expect("card")
        .selector
        .option_click = Some((
        std::time::Instant::now(),
        crate::ui::board::CleanupChoice::Clean,
    ));
    // A press on the card's verdict line, above its first option, through the real mouse
    // boundary.
    let option = board_hit_map(area, &model)
        .regions
        .iter()
        .find(|hit| hit.target == crate::ui::render::QueueHitTarget::CleanupOption(0))
        .expect("first option painted")
        .area;
    assert_eq!(
        board_mouse_intent(area, &mut model, left_click(option.x, option.y - 1)),
        None
    );
    assert_eq!(
        model
            .right_seat()
            .and_then(BoardModel::cleanup_prompt)
            .expect("card stays open")
            .selector
            .option_click,
        None,
        "the preview's card must lose its pending double click"
    );
}

/// `z` in the focused preview seat reaches the outer board, so the next seat it opens
/// keeps the same message lines.
#[test]
fn z_in_the_focused_preview_seat_reaches_the_outer_board() {
    let area = Rect::new(0, 0, 110, 30);
    let temp = TempStore::new("projects-preview-messages");
    let (mut domain, mut model) = projects_preview_open_tasks_fixture();
    sync_frame_presentation(area, &model);
    assert!(model.project_right_seat_focused());
    let mut recovery = SaveRecovery::new();
    dispatch_board_intent(
        &temp.store,
        &mut domain,
        &mut model,
        BoardDispatchRoute {
            area,
            target: BoardIntentTarget::Focused,
        },
        BoardIntent::ToggleMessages,
        &mut recovery,
        false,
    )
    .expect("z in the preview seat");
    assert!(model.right_seat().expect("seat").messages_hidden());
    assert!(model.messages_hidden());
}

#[test]
fn a_name_removed_in_the_focused_preview_leaves_the_outer_board_in_step() {
    let area = Rect::new(0, 0, 110, 30);
    let temp = TempStore::new("projects-preview-hide-name");
    let (mut domain, mut model) = projects_preview_open_tasks_fixture();
    for id in domain
        .tasks()
        .iter()
        .map(|task| task.id)
        .collect::<Vec<_>>()
    {
        domain
            .assign(id, Some(crate::domain::Assignee::person("dana")))
            .expect("assign dana");
    }
    model.sync_from_domain(&domain);
    temp.store.save(&domain).expect("persist preview tasks");
    sync_frame_presentation(area, &model);
    assert!(model.project_right_seat_focused());

    let mut recovery = SaveRecovery::new();
    let mut press = |domain: &mut DomainState, model: &mut BoardModel, key: KeyEvent| {
        let intent = preview_key_intent(model, area, key);
        let quit = dispatch_board_intent(
            &temp.store,
            domain,
            model,
            BoardDispatchRoute {
                area,
                target: BoardIntentTarget::Focused,
            },
            intent,
            &mut recovery,
            false,
        )
        .expect("dispatch preview key");
        assert!(!quit);
    };
    press(
        &mut domain,
        &mut model,
        KeyEvent::new(KeyCode::Char('@'), KeyModifiers::NONE),
    );
    for _ in 0..8 {
        let on_dana = model
            .right_seat()
            .and_then(BoardModel::assignee_picker_person)
            .is_some_and(|name| name == "dana");
        if on_dana {
            break;
        }
        press(
            &mut domain,
            &mut model,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        );
    }
    assert_eq!(
        model
            .right_seat()
            .and_then(BoardModel::assignee_picker_person)
            .as_deref(),
        Some("dana"),
        "the preview's assignee picker rests on dana"
    );
    press(
        &mut domain,
        &mut model,
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
    );

    assert!(domain.hidden_assignees().contains("dana"));
    assert!(
        model.hidden_assignee_names().contains("dana"),
        "the outer board took the removal the preview made"
    );
}

#[test]
fn projects_preview_rail_mouse_dispatch_targets_right_seat_and_syncs_after_action() {
    let area = Rect::new(0, 0, 110, 30);
    let temp = TempStore::new("projects-preview-mouse");
    let (mut domain, mut model) = projects_preview_open_tasks_fixture();
    for id in domain
        .tasks()
        .iter()
        .map(|task| task.id)
        .collect::<Vec<_>>()
    {
        domain
            .set_status(id, HumanStatus::Ready)
            .expect("ready preview task");
    }
    model.sync_from_domain(&domain);
    temp.store.save(&domain).expect("persist preview tasks");
    sync_frame_presentation(area, &model);
    assert!(model.project_right_seat_focused());

    let right_visible = model
        .right_seat()
        .expect("projects rail has a right seat")
        .visible_ids();
    let task_ids: Vec<_> = right_visible
        .into_iter()
        .filter(|id| *id != crate::ui::queue::INBOX_HEADER_ROW_ID)
        .collect();
    let second_task = *task_ids.get(1).expect("second preview task");
    let hits = board_hit_map(area, &model);
    let task_hit = hits
        .regions
        .iter()
        .find(|hit| hit.target == crate::ui::render::QueueHitTarget::Task(second_task))
        .expect("right-seat task hit")
        .area;
    let task_click = left_click(task_hit.x, task_hit.y);
    let task_intent =
        map_responsive_board_mouse(&model, &hits, area, task_click).expect("right-seat task click");
    assert!(
        matches!(task_intent, BoardIntent::SelectIndex(_)),
        "right-seat task click mapped to {task_intent:?}"
    );

    let mut recovery = SaveRecovery::new();
    let task_target = mouse_intent_target(&model, area, task_click, &hits, &task_intent);
    assert_eq!(task_target, BoardIntentTarget::Focused);
    let nested_selection_before = model.right_seat().and_then(BoardModel::selected_id);
    assert_eq!(
        mouse_intent_target_mut(&mut model, area, task_click, &hits, &task_intent).selected_id(),
        nested_selection_before,
        "the Rail mouse target must be the nested board"
    );
    let quit = dispatch_board_intent(
        &temp.store,
        &mut domain,
        &mut model,
        BoardDispatchRoute {
            area,
            target: task_target,
        },
        task_intent,
        &mut recovery,
        false,
    )
    .expect("dispatch right-seat task click");
    assert!(!quit);
    assert_eq!(
        model.selected_id(),
        None,
        "the projects index stays unselected"
    );
    assert_eq!(
        model.right_seat().and_then(BoardModel::selected_id),
        Some(second_task),
        "the task click must select the nested board's task"
    );

    let hits = board_hit_map(area, &model);
    let verb_hit = hits
        .regions
        .iter()
        .find(|hit| {
            matches!(hit.target, crate::ui::render::QueueHitTarget::Verb(_))
                && map_responsive_board_mouse(
                    &model,
                    &hits,
                    area,
                    left_click(hit.area.x, hit.area.y),
                ) == Some(BoardIntent::Complete)
        })
        .expect("right-seat complete verb hit")
        .area;
    assert!(
        hits.footer
            .is_some_and(|footer| footer.contains(verb_hit.as_position())),
        "the complete verb must be painted in the shared footer"
    );
    let verb_click = left_click(verb_hit.x, verb_hit.y);
    let verb_intent = map_responsive_board_mouse(&model, &hits, area, verb_click)
        .expect("right-seat footer click");
    assert_eq!(verb_intent, BoardIntent::Complete);
    let verb_target = mouse_intent_target(&model, area, verb_click, &hits, &verb_intent);
    assert_eq!(verb_target, BoardIntentTarget::Focused);
    let quit = dispatch_board_intent(
        &temp.store,
        &mut domain,
        &mut model,
        BoardDispatchRoute {
            area,
            target: verb_target,
        },
        verb_intent,
        &mut recovery,
        false,
    )
    .expect("dispatch right-seat footer action");
    assert!(!quit);

    assert_eq!(
        domain.get(second_task).map(|task| task.status),
        Some(HumanStatus::Done)
    );
    let outer_view = model.queue_view();
    let outer_row = outer_view
        .projects
        .iter()
        .find(|row| row.path == "/repos/preview")
        .expect("outer project row after completion");
    assert_eq!(
        outer_row.on_deck, 1,
        "post-dispatch sync must refresh the outer project's ON DECK count"
    );
    let right = model.right_seat().expect("right seat after completion");
    assert!(
        right
            .selected_id()
            .is_some_and(|id| right.visible_ids().contains(&id)),
        "post-dispatch sync must leave the nested selection on a visible task"
    );
}

#[test]
fn projects_preview_h_and_l_keep_the_narrow_peek_keymap() {
    let (mut domain, mut model, _) = projects_preview_fixture();
    let area = Rect::new(0, 0, 110, 30);
    let peek = preview_key_intent(
        &mut model,
        area,
        KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE),
    );
    assert_eq!(peek, BoardIntent::PeekDetail);
    apply_intent(&mut domain, model.input_target_mut(), peek, None).expect("peek nested task");
    assert!(model
        .right_seat()
        .and_then(BoardModel::detail_open)
        .is_some());

    let collapse = preview_key_intent(
        &mut model,
        area,
        KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE),
    );
    assert_eq!(collapse, BoardIntent::CollapseDetail);
    apply_intent(&mut domain, model.input_target_mut(), collapse, None)
        .expect("collapse nested task peek");
    assert!(model
        .right_seat()
        .and_then(BoardModel::detail_open)
        .is_none());
    assert_eq!(
        model.right_seat().map(BoardModel::wide_stage),
        Some(crate::ui::tier::WideStage::FullBoard)
    );
}

#[test]
fn projects_preview_esc_leaves_task_page_then_returns_to_index() {
    let (mut domain, mut model, _) = projects_preview_fixture();
    let area = Rect::new(0, 0, 110, 30);
    let enter = preview_key_intent(
        &mut model,
        area,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    );
    apply_intent(&mut domain, model.input_target_mut(), enter, None).expect("open preview task");
    assert_eq!(
        model.right_seat().map(BoardModel::wide_stage),
        Some(crate::ui::tier::WideStage::FullTask)
    );

    let close = preview_key_intent(
        &mut model,
        area,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
    );
    assert_eq!(close, BoardIntent::CloseLayer);
    apply_intent(&mut domain, model.input_target_mut(), close, None)
        .expect("close preview task page");
    assert_eq!(
        model.right_seat().map(BoardModel::wide_stage),
        Some(crate::ui::tier::WideStage::FullBoard)
    );

    let outer_close = preview_key_intent(
        &mut model,
        area,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
    );
    let routed = route_board_intent(&model, outer_close);
    assert_eq!(routed.intent, BoardIntent::CloseLayer);
    assert_eq!(routed.target, BoardIntentTarget::Focused);
    assert!(routed.return_to_index);
    assert_eq!(
        apply_intent(
            &mut domain,
            board_intent_target_mut(&mut model, routed.target),
            routed.intent,
            None,
        )
        .expect("close the nested preview board"),
        IntentOutcome::None,
        "Esc leaves the preview, never the process"
    );
    if routed.return_to_index {
        apply_intent(&mut domain, &mut model, BoardIntent::StageLeft, None)
            .expect("return to index");
    }
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Split);
    assert!(!model.project_right_seat_focused());
}

/// A held key repeats moves, scrolls and text edits, the way a press does. A verb, a
/// confirm or a quit fires once per press, however long the key is held.
#[test]
fn a_held_key_repeats_moves_but_never_a_verb() {
    let mut domain = DomainState::new();
    for title in ["one", "two", "three"] {
        domain
            .create(
                title,
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
    }
    let mut model = BoardModel::from_domain(&domain, None);
    let area = Rect::new(0, 0, 80, 24);
    let key = |code, modifiers, kind| KeyEvent::new_with_kind(code, modifiers, kind);
    let intent = |model: &mut BoardModel, key: KeyEvent| {
        board_takes_key(&key)
            .then(|| board_key_intent(model, area, key))
            .flatten()
            .map(|routed| routed.intent)
    };
    let (none, ctrl) = (KeyModifiers::NONE, KeyModifiers::CONTROL);
    let (press, repeat) = (KeyEventKind::Press, KeyEventKind::Repeat);

    assert_eq!(
        intent(&mut model, key(KeyCode::Down, none, repeat)),
        Some(BoardIntent::SelectNext),
        "a held arrow keeps moving"
    );
    for (code, modifiers, once) in [
        (KeyCode::Char('d'), ctrl, BoardIntent::Complete),
        (KeyCode::Char('x'), ctrl, BoardIntent::SoftDelete),
        (KeyCode::Char('q'), ctrl, BoardIntent::Quit),
    ] {
        assert_eq!(
            intent(&mut model, key(code, modifiers, press)),
            Some(once.clone())
        );
        assert_eq!(
            intent(&mut model, key(code, modifiers, repeat)),
            None,
            "{once:?} fires once per press"
        );
    }
    assert_eq!(
        intent(&mut model, key(KeyCode::Down, none, KeyEventKind::Release)),
        None
    );
}

#[test]
fn only_ctrl_l_requests_a_redraw() {
    assert!(is_redraw_request(&Event::Key(KeyEvent::new(
        KeyCode::Char('l'),
        KeyModifiers::CONTROL
    ))));
    for other in [
        Event::FocusGained,
        Event::FocusLost,
        Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::ALT)),
        Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('l'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        )),
        Event::Resize(80, 24),
    ] {
        assert!(!is_redraw_request(&other), "{other:?}");
    }
}

/// `ctrl+l` on a screen and modes the host terminal dropped sends every mode again,
/// the alternate screen and keyboard flags included, and repaints the whole board
/// rather than just the cells that changed. It never asks for the cursor position: a
/// terminal that does not answer would otherwise end the board with an error.
#[test]
fn ctrl_l_restores_the_modes_and_a_screen_the_host_terminal_dropped() {
    let area = Rect::new(0, 0, 110, 30);
    let (_domain, model, _) = projects_preview_fixture();
    let backend = NoCursorReplyBackend(TestBackend::new(area.width, area.height));
    let mut terminal = Terminal::new(backend).expect("test terminal");
    let mut out = Vec::new();
    // crossterm refuses keyboard flags on Windows, and the board never enables them there.
    let keyboard = cfg!(not(windows));
    let mut input =
        crate::ui::mouse::enable_terminal_input_on(&mut out, keyboard).expect("input guard");
    terminal
        .draw(|frame| drop(draw_board(frame, &model)))
        .expect("draw");
    let painted = terminal.backend().0.buffer().clone();

    // The host drops the screen behind tsk's back.
    ratatui_core::backend::Backend::clear(&mut terminal.backend_mut().0).expect("host clear");
    terminal
        .draw(|frame| drop(draw_board(frame, &model)))
        .expect("diff draw");
    assert_ne!(
        terminal.backend().0.buffer(),
        &painted,
        "a diff paint alone leaves it blank"
    );

    input.take_written();
    let ctrl_l = Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    assert!(redraw_on_request(&mut terminal, &mut input, &ctrl_l).expect("redraw"));
    let resent = String::from_utf8(input.take_written()).expect("utf8");
    assert!(
        resent.contains("\x1b[?1049h"),
        "alternate screen in {resent:?}"
    );
    assert!(resent.contains("\x1b[?2004h"), "paste in {resent:?}");
    // On Windows crossterm turns mouse capture on through the console API, not a code.
    if cfg!(not(windows)) {
        assert!(resent.contains("\x1b[?1000h"), "mouse in {resent:?}");
    }
    if keyboard {
        assert!(resent.contains("\x1b[>1u"), "keyboard push in {resent:?}");
    }
    terminal
        .draw(|frame| drop(draw_board(frame, &model)))
        .expect("full draw");
    assert_eq!(terminal.backend().0.buffer(), &painted);

    for other in [
        Event::FocusGained,
        Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE)),
    ] {
        assert!(!redraw_on_request(&mut terminal, &mut input, &other).expect("noop"));
    }
    assert!(input.take_written().is_empty(), "other events send nothing");
}

#[test]
fn projects_preview_task_page_paints_its_wide_column_header() {
    let area = Rect::new(0, 0, 110, 30);
    let (mut domain, mut model, _) = projects_preview_fixture();
    let enter = preview_key_intent(
        &mut model,
        area,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    );
    apply_intent(&mut domain, model.input_target_mut(), enter, None).expect("open preview task");

    let mut terminal =
        Terminal::new(TestBackend::new(area.width, area.height)).expect("test terminal");
    let mut hits = crate::ui::render::QueueHitMap::default();
    terminal
        .draw(|frame| hits = draw_board(frame, &model))
        .expect("draw preview task page");
    let buffer = terminal.backend().buffer();
    let task_area = model.responsive_geometry(area).task;
    let rendered = (task_area.y..task_area.bottom())
        .map(|y| {
            (task_area.x..task_area.right())
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\\n");
    assert!(
        rendered.contains("preview task"),
        "task page header should retain the selected task title:\\n{rendered}"
    );
    assert!(hits
        .regions
        .iter()
        .any(|hit| matches!(hit.target, crate::ui::render::QueueHitTarget::FormTitle)));
}

/// A project preview owns the expanded capture form in the right seat. Its title must stay
/// in the column header, and the active notes line must retain the editor's bold treatment.
#[test]
fn projects_preview_expanded_quick_add_paints_title_and_active_notes() {
    let area = Rect::new(0, 0, 110, 30);
    let (mut domain, mut model, _) = projects_preview_fixture();
    apply_intent(&mut domain, &mut model, BoardIntent::SelectNext, None)
        .expect("select preview project");
    apply_intent(&mut domain, &mut model, BoardIntent::StageRight, None)
        .expect("focus preview project");
    assert!(model.project_right_seat_focused());

    apply_intent(
        &mut domain,
        model.input_target_mut(),
        BoardIntent::OpenCapture,
        None,
    )
    .expect("open preview capture");
    apply_intent(
        &mut domain,
        model.input_target_mut(),
        BoardIntent::QuickAddInsertText("preview draft".to_string()),
        None,
    )
    .expect("type preview title");
    apply_intent(
        &mut domain,
        model.input_target_mut(),
        BoardIntent::ExpandQuickAdd,
        None,
    )
    .expect("expand preview capture");
    assert_eq!(model.input_mode(), BoardInputMode::EditNotes);
    apply_intent(
        &mut domain,
        model.input_target_mut(),
        BoardIntent::EditInsertText("first note".to_string()),
        None,
    )
    .expect("type preview note");

    let mut terminal =
        Terminal::new(TestBackend::new(area.width, area.height)).expect("test terminal");
    terminal
        .draw(|frame| {
            let _ = draw_board(frame, &model);
        })
        .expect("draw expanded preview capture");
    let buffer = terminal.backend().buffer();
    let task_area = model.responsive_geometry(area).task;
    let rendered = (task_area.y..task_area.bottom())
        .map(|y| {
            (task_area.x..task_area.right())
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\\n");
    assert!(
        rendered.contains("preview draft"),
        "expanded preview title missing from the right column:\\n{rendered}"
    );
    assert!(
        rendered.contains("first note"),
        "expanded preview notes missing from the right column:\\n{rendered}"
    );

    let (note_y, note_x) = (task_area.y..task_area.bottom())
        .find_map(|y| {
            (task_area.x..task_area.right()).find_map(|x| {
                let remaining = task_area.right().saturating_sub(x) as usize;
                let text = (0..remaining)
                    .map(|offset| buffer[(x + offset as u16, y)].symbol())
                    .collect::<String>();
                text.starts_with("first note").then_some((y, x))
            })
        })
        .expect("painted note row");
    for offset in 0.."first note".chars().count() {
        let cell = &buffer[(note_x + offset as u16, note_y)];
        assert!(
            cell.modifier.contains(Modifier::BOLD),
            "active notes cell should be bold: {:?}",
            cell.symbol()
        );
    }
}

#[test]
fn projects_preview_save_recovery_maps_retry_and_cancel_in_the_right_seat() {
    let area = Rect::new(0, 0, 110, 30);
    let (mut domain, mut model, _) = projects_preview_fixture();
    let mut recovery = SaveRecovery::new();
    let baseline = domain.clone();
    let outcome = apply_board_intent_with_save_recovery(
        &mut domain,
        model.input_target_mut(),
        &mut recovery,
        BoardSaveContext {
            baseline,
            intent: BoardIntent::Complete,
            snapshot: None,
        },
        |_| Err("preview save failed".into()),
    )
    .expect("failed preview save enters recovery");
    assert_eq!(outcome, IntentOutcome::None);
    assert!(recovery.is_pending());
    assert_eq!(model.input_mode(), BoardInputMode::SaveRecovery);
    let retry = preview_key_intent(
        &mut model,
        area,
        KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE),
    );
    assert_eq!(retry, BoardIntent::RetrySave);
    apply_board_intent_with_save_recovery(
        &mut domain,
        model.input_target_mut(),
        &mut recovery,
        BoardSaveContext {
            baseline: DomainState::new(),
            intent: retry,
            snapshot: None,
        },
        |_| Ok(()),
    )
    .expect("retry preview save");
    assert!(!recovery.is_pending());

    let (mut domain, mut model, _) = projects_preview_fixture();
    let mut recovery = SaveRecovery::new();
    let baseline = domain.clone();
    apply_board_intent_with_save_recovery(
        &mut domain,
        model.input_target_mut(),
        &mut recovery,
        BoardSaveContext {
            baseline,
            intent: BoardIntent::Complete,
            snapshot: None,
        },
        |_| Err("preview save failed".into()),
    )
    .expect("failed preview save enters recovery");
    let cancel = preview_key_intent(
        &mut model,
        area,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE),
    );
    assert_eq!(cancel, BoardIntent::CancelSave);
    apply_board_intent_with_save_recovery(
        &mut domain,
        model.input_target_mut(),
        &mut recovery,
        BoardSaveContext {
            baseline: DomainState::new(),
            intent: cancel,
            snapshot: None,
        },
        |_| panic!("CancelSave must not persist"),
    )
    .expect("cancel preview save");
    assert!(!recovery.is_pending());
}

#[test]
fn projects_preview_dirty_draft_refuses_every_project_switch_route() {
    let (mut domain, mut model) = projects_overview_fixture();
    stage_right(&mut domain, &mut model, 2);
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
    let draft = model
        .right_seat()
        .map(BoardModel::quick_add_title_value)
        .expect("preview draft");
    assert_eq!(draft, "keep this draft");
    assert!(model.has_unsaved_work());

    // Rail row changes are refused before the nested session can be rebound.
    let rail_project = model
        .right_seat()
        .and_then(BoardModel::active_project)
        .map(Path::to_path_buf);
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectProjectRow(1),
        None,
    )
    .expect("refuse rail project switch");
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Rail);
    assert_eq!(
        model.right_seat().and_then(BoardModel::active_project),
        rail_project.as_deref()
    );
    assert_eq!(
        model.right_seat().map(BoardModel::quick_add_title_value),
        Some("keep this draft")
    );
    assert_eq!(
        model.message(),
        Some("save or cancel edits before switching tasks")
    );

    // Returning to Split keeps the dirty seat parked, so every index-level route below is
    // tested against the same retained draft rather than a clean replacement.
    apply_intent(&mut domain, &mut model, BoardIntent::StageLeft, None)
        .expect("park dirty preview");
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Split);
    assert!(model.has_unsaved_work());

    let assert_refused = |domain: &mut DomainState, model: &mut BoardModel, intent: BoardIntent| {
        apply_intent(domain, model, intent.clone(), None).expect("dirty route refusal");
        assert_eq!(
            model.message(),
            Some("save or cancel edits before switching tasks"),
            "{intent:?} must explain why the dirty preview stayed put"
        );
        assert_eq!(
            model.right_seat().map(BoardModel::quick_add_title_value),
            Some("keep this draft")
        );
        assert!(model.has_unsaved_work());
    };

    assert_refused(&mut domain, &mut model, BoardIntent::SelectProjectRow(1));
    assert_refused(&mut domain, &mut model, BoardIntent::OpenTaskPage);
    assert_refused(&mut domain, &mut model, BoardIntent::OpenProjectSelector);
    assert_refused(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Desk),
    );
    assert_refused(&mut domain, &mut model, BoardIntent::SearchQueryInsert('b'));
    assert_refused(
        &mut domain,
        &mut model,
        BoardIntent::SearchQueryInsertText("beta".into()),
    );
    assert_refused(&mut domain, &mut model, BoardIntent::SearchQueryBackspace);
    assert_refused(&mut domain, &mut model, BoardIntent::StageLeft);

    // A same-row second click is also a project-board jump once the double-click window is
    // satisfied, and must not bypass the dirty-seat guard.
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::SelectProjectRow(0),
        None,
    )
    .expect("first same-row click");
    assert_refused(&mut domain, &mut model, BoardIntent::SelectProjectRow(0));

    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::OpenProjectsViewPicker,
        None,
    )
    .expect("open projects view picker");
    assert_refused(&mut domain, &mut model, BoardIntent::ConfirmListPicker);
}

/// Number keys pick a block option on the page, including the wide task column while it
/// owns focus. While the board owns focus (stage 0 and the split) they stay its tab keys.
#[test]
fn number_keys_pick_an_option_in_the_focused_wide_task_column() {
    use crate::ui::queue::NavTab;
    let (mut domain, mut model) = board_fixture("digits wide", None);
    let id = model.selected_id().expect("selection");
    domain
        .block(
            id,
            crate::domain::BlockDraft::from_input(
                Some("which one?"),
                None,
                &["one".into(), "two".into()],
                Default::default(),
            )
            .expect("draft"),
            "builder",
        )
        .expect("block");
    model.sync_from_domain(&domain);
    let wide = Rect::new(0, 0, 130, 30);
    let route = |model: &mut BoardModel, code| {
        let mode = resolve_board_surface(wide, model);
        board_keyboard_intent_for_area(model, wide, mode, KeyEvent::new(code, KeyModifiers::NONE))
    };
    assert_eq!(
        route(&mut model, KeyCode::Char('2')),
        Some(BoardIntent::SelectNavTab(NavTab::ProjectBoard))
    );
    stage_right(&mut domain, &mut model, 1);
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Split);
    assert_eq!(
        route(&mut model, KeyCode::Char('2')),
        Some(BoardIntent::SelectNavTab(NavTab::ProjectBoard)),
        "the board column keeps its tab keys"
    );
    stage_right(&mut domain, &mut model, 1);
    assert_eq!(model.wide_stage(), crate::ui::tier::WideStage::Rail);
    let pick = route(&mut model, KeyCode::Char('2')).expect("mapped");
    assert_eq!(pick, BoardIntent::PickOption(1));
    apply_intent(&mut domain, &mut model, pick, None).expect("pick");
    assert_eq!(model.input_mode(), BoardInputMode::EditReply);
    assert_eq!(model.reply_draft(), Some("two"));
}

/// Clicking a quick-add completion row painted over the left column routes to the focused
/// right-hand Projects preview through full app `mouse_intent_target_mut` dispatch.
#[test]
fn projects_preview_quick_add_completion_click_over_left_column_routes_to_preview() {
    let (mut domain, mut model) = projects_overview_fixture();
    let profiles = crate::agents::ConfigDocument::parse(
        "[agent.claude]\ncommand = [\"true\"]\n[agent.codex]\ncommand = [\"true\"]\n",
    );
    let profiles = profiles.agent_profiles().expect("profiles");
    model.set_agent_profiles(&profiles);

    let area = Rect::new(0, 0, 140, 30);
    sync_frame_presentation(area, &model);
    stage_right(&mut domain, &mut model, 2);
    assert!(model.project_right_seat_focused());

    // Open quick-add in the focused right-hand preview and type a short draft so the completion
    // popup paints over the left column, well above the footer.
    apply_intent(
        &mut domain,
        model.input_target_mut(),
        BoardIntent::OpenCapture,
        None,
    )
    .expect("open quick-add in preview");
    for ch in "Fix !a c".chars() {
        apply_intent(
            &mut domain,
            model.input_target_mut(),
            BoardIntent::QuickAddInsert(ch),
            None,
        )
        .expect("type in preview quick-add");
    }

    let hits = board_hit_map(area, &model);
    let responsive = model.responsive_geometry(area);
    let split_x = responsive.board.x + responsive.board.width;
    let footer_top = hits.footer.expect("footer").y;
    let row = hits
        .regions
        .iter()
        .find(|hit| hit.target == crate::ui::render::QueueHitTarget::QuickAddSuggestion(1))
        .expect("codex suggestion row")
        .area;
    assert!(
        row.x < split_x && row.y < footer_top,
        "suggestion must paint over the left column above the footer: row={row:?} split_x={split_x} footer_top={footer_top}"
    );

    let click = left_click(row.x + 2, row.y);
    let intent =
        map_responsive_board_mouse(&model, &hits, area, click).expect("completion click intent");
    assert_eq!(intent, BoardIntent::QuickAddCompleteAt(1));
    let seat = mouse_intent_target_mut(&mut model, area, click, &hits, &intent);
    apply_intent(&mut domain, seat, intent, None).expect("apply completion click");

    assert_eq!(
        model
            .right_seat()
            .expect("right seat")
            .quick_add_title_value(),
        "Fix !a codex "
    );
    assert!(
        !model.quick_add_open(),
        "left index seat must remain untouched"
    );
}
