//! The board's inline project title editor (T459): `ctrl+e` on a Projects view row or a
//! project picker row, and the palette's **set project title…** on a project tab.

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui_core::backend::TestBackend;
use ratatui_core::terminal::Terminal;
use tsk_tui::app::{apply_board_intent_with_save_recovery, BoardSaveContext};
use tsk_tui::domain::{DomainState, ProvenanceOrigin, TaskScope};
use tsk_tui::save_recovery::SaveRecovery;
use tsk_tui::ui::board::{
    apply_intent, draw_board, resolve_board_command, BoardInputMode, BoardModel, IntentOutcome,
    ProjectScopeOption,
};
use tsk_tui::ui::input::{map_key, BoardIntent};
use tsk_tui::ui::queue::NavTab;

const SITE_A: &str = "/w/site-a/wp-content";
const SITE_B: &str = "/w/site-b/wp-content";

fn press(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::CONTROL)
}

fn board() -> (DomainState, BoardModel) {
    let mut domain = DomainState::new();
    for path in [SITE_A, SITE_B] {
        domain
            .create(
                "seed",
                None,
                TaskScope::Project { path: path.into() },
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
    }
    let model = BoardModel::from_domain(&domain, None);
    (domain, model)
}

fn apply(domain: &mut DomainState, model: &mut BoardModel, intent: BoardIntent) -> IntentOutcome {
    apply_intent(domain, model, intent, None).expect("intent applies")
}

/// Press `key` in the board's current mode, as the keyboard boundary maps it.
fn key(domain: &mut DomainState, model: &mut BoardModel, key: KeyEvent) -> IntentOutcome {
    let intent = map_key(model.input_mode(), key).expect("the key maps");
    apply(domain, model, intent)
}

fn type_text(domain: &mut DomainState, model: &mut BoardModel, text: &str) {
    for character in text.chars() {
        key(domain, model, press(KeyCode::Char(character)));
    }
}

fn clear_draft(domain: &mut DomainState, model: &mut BoardModel) {
    apply(domain, model, BoardIntent::EditDeleteToLineStart);
    apply(domain, model, BoardIntent::EditDeleteToLineEnd);
}

fn rendered(model: &BoardModel, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    terminal
        .draw(|frame| {
            let _ = draw_board(frame, model);
        })
        .expect("draw");
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn projects_view_on(domain: &mut DomainState, model: &mut BoardModel, path: &str) {
    apply(domain, model, BoardIntent::SelectNavTab(NavTab::Projects));
    for _ in 0..4 {
        if model
            .selected_project_row()
            .is_some_and(|row| row.path == path)
        {
            return;
        }
        apply(domain, model, BoardIntent::SelectNext);
    }
    panic!("no Projects row for {path}");
}

#[test]
fn ctrl_e_on_a_projects_row_titles_it_and_a_duplicate_keeps_the_editor_open() {
    let (mut domain, mut model) = board();
    projects_view_on(&mut domain, &mut model, SITE_A);

    assert_eq!(
        key(&mut domain, &mut model, ctrl(KeyCode::Char('e'))),
        IntentOutcome::None
    );
    assert_eq!(model.input_mode(), BoardInputMode::EditProjectTitle);
    let frame = rendered(&model, 100, 24);
    assert!(
        frame.contains(SITE_A),
        "the footer names the full path while editing:\n{frame}"
    );

    clear_draft(&mut domain, &mut model);
    type_text(&mut domain, &mut model, "Site A");
    assert_eq!(
        key(&mut domain, &mut model, press(KeyCode::Enter)),
        IntentOutcome::Persist
    );
    assert_eq!(domain.project_title(SITE_A), Some("Site A"));
    assert_eq!(
        model.input_mode(),
        BoardInputMode::EditProjectTitle,
        "the editor outlives the save call until the confirmed sync"
    );
    model.sync_from_domain(&domain);
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    assert_eq!(
        model.selected_project_row().map(|row| row.path),
        Some(SITE_A.to_string()),
        "the cursor stays on the renamed project"
    );
    let frame = rendered(&model, 100, 24);
    assert!(
        frame.contains("Site A"),
        "the row shows the title:\n{frame}"
    );

    // The other project cannot take the title, in any case: refusal on the status row, the
    // editor and its draft stay.
    projects_view_on(&mut domain, &mut model, SITE_B);
    key(&mut domain, &mut model, ctrl(KeyCode::Char('e')));
    clear_draft(&mut domain, &mut model);
    type_text(&mut domain, &mut model, "site a");
    assert_eq!(
        key(&mut domain, &mut model, press(KeyCode::Enter)),
        IntentOutcome::None
    );
    assert_eq!(model.input_mode(), BoardInputMode::EditProjectTitle);
    assert_eq!(
        model.message(),
        Some(format!("title site a is used by {SITE_A}").as_str())
    );
    assert_eq!(domain.project_title(SITE_B), None);
    let frame = rendered(&model, 100, 24);
    assert!(frame.contains("title site a is used by"), "{frame}");

    // Esc cancels: nothing saved, the row keeps its folder name.
    key(&mut domain, &mut model, press(KeyCode::Esc));
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    assert_eq!(domain.project_title(SITE_B), None);

    // ctrl+u undoes the title as one entry.
    let undo = map_key(BoardInputMode::Normal, ctrl(KeyCode::Char('u'))).expect("ctrl+u");
    assert_eq!(apply(&mut domain, &mut model, undo), IntentOutcome::Persist);
    assert_eq!(domain.project_title(SITE_A), None);
    assert_eq!(
        model.message(),
        Some("project title undone \u{b7} wp-content")
    );
}

#[test]
fn an_unchanged_folder_name_saves_nothing_and_an_empty_draft_clears() {
    let (mut domain, mut model) = board();
    projects_view_on(&mut domain, &mut model, SITE_A);
    key(&mut domain, &mut model, ctrl(KeyCode::Char('e')));
    assert_eq!(
        key(&mut domain, &mut model, press(KeyCode::Enter)),
        IntentOutcome::None,
        "the prefilled folder name is not a title"
    );
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    assert!(domain.projects().is_empty());

    domain.set_project_title(SITE_A, "Site A").expect("title");
    model.sync_from_domain(&domain);
    key(&mut domain, &mut model, ctrl(KeyCode::Char('e')));
    clear_draft(&mut domain, &mut model);
    assert_eq!(
        key(&mut domain, &mut model, press(KeyCode::Enter)),
        IntentOutcome::Persist
    );
    assert_eq!(domain.project_title(SITE_A), None, "empty clears the title");
}

#[test]
fn ctrl_e_in_the_picker_titles_the_highlighted_project_and_ctrl_u_undoes_it_there() {
    let (mut domain, mut model) = board();
    apply(&mut domain, &mut model, BoardIntent::OpenProjectSelector);
    let target = ProjectScopeOption::Project(PathBuf::from(SITE_B));
    while model.project_options()[model.project_picker_index().expect("index")] != target {
        apply(&mut domain, &mut model, BoardIntent::ProjectPickerNext);
    }
    key(&mut domain, &mut model, ctrl(KeyCode::Char('e')));
    assert_eq!(model.input_mode(), BoardInputMode::EditProjectTitle);
    clear_draft(&mut domain, &mut model);
    type_text(&mut domain, &mut model, "Site B");
    let frame = rendered(&model, 100, 24);
    assert!(frame.contains("Site B"), "the row edits in place:\n{frame}");
    assert!(
        frame.contains(SITE_B),
        "the footer names the path:\n{frame}"
    );
    assert_eq!(
        key(&mut domain, &mut model, press(KeyCode::Enter)),
        IntentOutcome::Persist
    );
    model.sync_from_domain(&domain);
    assert_eq!(
        model.input_mode(),
        BoardInputMode::ProjectPicker,
        "the picker stays open"
    );
    assert_eq!(
        model.project_options()[model.project_picker_index().expect("index")],
        target,
        "the highlight follows the renamed project"
    );
    let frame = rendered(&model, 100, 24);
    assert!(
        frame.contains("Site B"),
        "the picker lists the title:\n{frame}"
    );

    key(&mut domain, &mut model, ctrl(KeyCode::Char('u')));
    assert_eq!(
        domain.project_title(SITE_B),
        None,
        "ctrl+u undoes it in the picker"
    );
    assert_eq!(model.input_mode(), BoardInputMode::ProjectPicker);
}

const BRAVO: &str = "/w/bravo";
const DELTA: &str = "/w/delta";

/// The picker row the cursor marks on screen, read off the painted frame.
fn marked_row(model: &BoardModel) -> String {
    let frame = rendered(model, 100, 24);
    let row = frame
        .lines()
        .find(|line| line.contains("\u{2502} \u{25b8} "));
    row.unwrap_or_else(|| panic!("no marked row:\n{frame}"))
        .trim_matches(|c: char| c == '\u{2502}' || c == '\u{25b8}' || c == ' ')
        .to_string()
}

/// Move the picker's cursor down to `path`'s row.
fn mark(domain: &mut DomainState, model: &mut BoardModel, path: &str) {
    let target = ProjectScopeOption::Project(PathBuf::from(path));
    let at = model.project_options().iter().position(|o| *o == target);
    for _ in 0..at.expect("listed") {
        apply(domain, model, BoardIntent::ProjectPickerNext);
    }
}

fn add_project(domain: &mut DomainState, path: &str) {
    domain
        .create(
            "from another agent",
            None,
            TaskScope::Project { path: path.into() },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
}

/// Another process adds or files projects while the picker is open. The highlight stays on
/// its project, and each key acts on the row the frame marks.
#[test]
fn a_project_added_under_the_open_picker_never_moves_what_a_key_acts_on() {
    let open_on = |path: &str| {
        let mut domain = DomainState::new();
        add_project(&mut domain, BRAVO);
        add_project(&mut domain, DELTA);
        let mut model = BoardModel::from_domain(&domain, None);
        apply(&mut domain, &mut model, BoardIntent::OpenProjectSelector);
        mark(&mut domain, &mut model, path);
        (domain, model)
    };
    let (alpha, zulu) = ("/w/alpha", "/w/zulu");

    // Enter opens the marked project, though a newer one now sorts above it.
    let (mut domain, mut model) = open_on(DELTA);
    add_project(&mut domain, alpha);
    add_project(&mut domain, zulu);
    model.sync_from_domain(&domain);
    let frame = rendered(&model, 100, 24);
    assert!(frame.contains("alpha") && frame.contains("zulu"), "{frame}");
    let marked = marked_row(&model);
    assert!(marked.contains("delta"), "{marked}");
    apply(&mut domain, &mut model, BoardIntent::ConfirmProjectChoice);
    assert_eq!(model.active_project(), Some(std::path::Path::new(DELTA)));

    // ctrl+f files the marked project.
    let (mut domain, mut model) = open_on(DELTA);
    add_project(&mut domain, alpha);
    model.sync_from_domain(&domain);
    key(&mut domain, &mut model, ctrl(KeyCode::Char('f')));
    assert!(domain.is_project_archived(DELTA));
    assert!(!domain.is_project_archived(alpha) && !domain.is_project_archived(BRAVO));

    // A click opens the row it lands on.
    let (mut domain, mut model) = open_on(DELTA);
    add_project(&mut domain, alpha);
    model.sync_from_domain(&domain);
    let at = model
        .project_options()
        .iter()
        .position(|option| *option == ProjectScopeOption::Project(PathBuf::from(alpha)))
        .expect("listed");
    apply(
        &mut domain,
        &mut model,
        BoardIntent::SelectProjectOption(at),
    );
    assert_eq!(model.active_project(), Some(std::path::Path::new(alpha)));

    // The marked project itself is filed elsewhere: the cursor stays in the list.
    let (mut domain, mut model) = open_on(DELTA);
    domain.archive_project(DELTA).expect("archive");
    model.sync_from_domain(&domain);
    let marked = marked_row(&model);
    assert!(!marked.contains("delta"), "{marked}");
    apply(&mut domain, &mut model, BoardIntent::ConfirmProjectChoice);
    match model.active_project() {
        Some(path) => assert!(marked.contains("bravo") && path == std::path::Path::new(BRAVO)),
        None => assert!(marked.contains("desk"), "{marked}"),
    }
}

/// A title draft in the picker survives whatever another process does to the list, on its own
/// project's row.
#[test]
fn an_open_title_draft_keeps_its_row_when_the_list_changes() {
    let editing = |draft: &str| {
        let mut domain = DomainState::new();
        add_project(&mut domain, BRAVO);
        add_project(&mut domain, DELTA);
        let mut model = BoardModel::from_domain(&domain, None);
        apply(&mut domain, &mut model, BoardIntent::OpenProjectSelector);
        mark(&mut domain, &mut model, DELTA);
        key(&mut domain, &mut model, ctrl(KeyCode::Char('e')));
        clear_draft(&mut domain, &mut model);
        type_text(&mut domain, &mut model, draft);
        (domain, model)
    };
    let saves = |mut domain: DomainState, mut model: BoardModel| {
        assert_eq!(model.input_mode(), BoardInputMode::EditProjectTitle);
        let marked = marked_row(&model);
        assert!(marked.contains("Draft D"), "{marked}");
        assert_eq!(
            key(&mut domain, &mut model, press(KeyCode::Enter)),
            IntentOutcome::Persist
        );
        model.sync_from_domain(&domain);
        assert_eq!(domain.project_title(DELTA), Some("Draft D"));
        assert_eq!(model.input_mode(), BoardInputMode::ProjectPicker);
        let marked = marked_row(&model);
        assert!(marked.contains("Draft D"), "{marked}");
    };

    // Another project appears above it.
    let (mut domain, mut model) = editing("Draft D");
    add_project(&mut domain, "/w/alpha");
    model.sync_from_domain(&domain);
    saves(domain, model);

    // Its project is archived: the draft moves to the archived tab with it.
    let (mut domain, mut model) = editing("Draft D");
    domain.archive_project(DELTA).expect("archive");
    model.sync_from_domain(&domain);
    saves(domain, model);

    // Its last task is deleted: the draft keeps its row, and esc lets the row go.
    let (mut domain, mut model) = editing("Draft D");
    let id = domain
        .tasks()
        .iter()
        .find(|task| task.scope == TaskScope::Project { path: DELTA.into() })
        .expect("task")
        .id;
    domain.soft_delete(id).expect("delete");
    model.sync_from_domain(&domain);
    assert!(marked_row(&model).contains("Draft D"));
    key(&mut domain, &mut model, press(KeyCode::Esc));
    assert_eq!(model.input_mode(), BoardInputMode::ProjectPicker);
    let frame = rendered(&model, 100, 24);
    assert!(
        !frame.contains("Draft D") && !frame.contains("delta"),
        "{frame}"
    );

    // Enter on an unchanged name, the folder's or a title, saves nothing and lets the row go
    // the same way.
    for title in [None, Some("Named D")] {
        let (mut domain, mut model) = editing(title.unwrap_or("delta"));
        if let Some(title) = title {
            domain.set_project_title(DELTA, title).expect("title");
        }
        let id = domain
            .tasks()
            .iter()
            .find(|task| task.scope == TaskScope::Project { path: DELTA.into() })
            .expect("task")
            .id;
        domain.soft_delete(id).expect("delete");
        model.sync_from_domain(&domain);
        let name = title.unwrap_or("delta");
        assert!(marked_row(&model).contains(name));
        assert_eq!(
            key(&mut domain, &mut model, press(KeyCode::Enter)),
            IntentOutcome::None
        );
        assert_eq!(model.input_mode(), BoardInputMode::ProjectPicker);
        let frame = rendered(&model, 100, 24);
        assert!(!frame.contains(name), "{frame}");
    }
}

#[test]
fn the_palette_on_a_project_tab_edits_its_title_in_the_picker_and_closes_it() {
    let (mut domain, mut model) = board();
    apply(&mut domain, &mut model, BoardIntent::OpenProjectSelector);
    let target = ProjectScopeOption::Project(PathBuf::from(SITE_A));
    while model.project_options()[model.project_picker_index().expect("index")] != target {
        apply(&mut domain, &mut model, BoardIntent::ProjectPickerNext);
    }
    apply(&mut domain, &mut model, BoardIntent::ConfirmProjectChoice);

    // Drive the real palette: `:`, type the command's name, Enter.
    apply(&mut domain, &mut model, BoardIntent::OpenCommandPalette);
    apply(
        &mut domain,
        &mut model,
        BoardIntent::CommandQueryInsertText("set project title".into()),
    );
    let enter = map_key(model.input_mode(), press(KeyCode::Enter)).expect("enter maps");
    let resolved = resolve_board_command(&mut model, enter).expect("the palette runs a command");
    apply(&mut domain, &mut model, resolved);
    assert_eq!(model.input_mode(), BoardInputMode::EditProjectTitle);
    clear_draft(&mut domain, &mut model);
    type_text(&mut domain, &mut model, "Alpha");
    key(&mut domain, &mut model, press(KeyCode::Enter));
    model.sync_from_domain(&domain);
    assert_eq!(
        model.input_mode(),
        BoardInputMode::Normal,
        "the picker closed"
    );
    assert_eq!(domain.project_title(SITE_A), Some("Alpha"));
    let frame = rendered(&model, 100, 24);
    assert!(
        frame.contains("Alpha"),
        "the project tab shows the title:\n{frame}"
    );
}

#[test]
fn the_projects_view_footer_offers_ctrl_e_title_and_a_click_opens_the_editor() {
    let (mut domain, mut model) = board();
    projects_view_on(&mut domain, &mut model, SITE_A);
    let frame = rendered(&model, 100, 24);
    assert!(frame.contains("ctrl+e title"), "{frame}");
    let hits =
        tsk_tui::ui::board::board_hit_map(ratatui_core::layout::Rect::new(0, 0, 100, 24), &model);
    let index = tsk_tui::ui::board::board_verb_items(&model)
        .iter()
        .position(|entry| entry.label == "title")
        .expect("title verb");
    let area = hits
        .regions
        .iter()
        .find(|hit| hit.target == tsk_tui::ui::render::QueueHitTarget::Verb(index))
        .expect("title verb hit")
        .area;
    let intent = tsk_tui::ui::mouse::map_board_mouse(
        &model,
        &hits,
        tsk_tui::ui::mouse::left_click(area.x, area.y),
    )
    .expect("the click maps");
    apply(&mut domain, &mut model, intent);
    assert_eq!(model.input_mode(), BoardInputMode::EditProjectTitle);
}

#[test]
fn the_picker_and_the_projects_view_sort_by_the_title() {
    let (mut domain, mut model) = board();
    // By folder path, site-a sorts first; titles reverse that under name A-Z.
    domain.set_project_title(SITE_A, "Zulu").expect("title A");
    domain.set_project_title(SITE_B, "Alpha").expect("title B");
    model.sync_from_domain(&domain);
    assert_eq!(
        model.project_options(),
        vec![
            ProjectScopeOption::Home,
            ProjectScopeOption::Project(PathBuf::from(SITE_B)),
            ProjectScopeOption::Project(PathBuf::from(SITE_A)),
        ],
        "the picker sorts by the shown name"
    );
    apply(
        &mut domain,
        &mut model,
        BoardIntent::SelectNavTab(NavTab::Projects),
    );
    let rows: Vec<String> = model
        .queue_view()
        .projects
        .clone()
        .into_iter()
        .map(|row| row.path)
        .collect();
    assert_eq!(rows, vec![SITE_B.to_string(), SITE_A.to_string()]);
}

#[test]
fn ctrl_e_on_the_taskless_here_row_refuses_without_opening_the_editor() {
    let mut domain = DomainState::new();
    domain
        .create(
            "seed",
            None,
            TaskScope::Project {
                path: SITE_A.into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from("/w/here")));
    projects_view_on(&mut domain, &mut model, "/w/here");
    key(&mut domain, &mut model, ctrl(KeyCode::Char('e')));
    assert_eq!(model.input_mode(), BoardInputMode::Normal);
    assert_eq!(
        model.message(),
        Some("here has no tasks yet: add one, then title it")
    );
    assert!(domain.projects().is_empty());
}

#[test]
fn a_failed_save_keeps_the_editor_and_its_draft_through_cancel() {
    let (mut domain, mut model) = board();
    projects_view_on(&mut domain, &mut model, SITE_A);
    key(&mut domain, &mut model, ctrl(KeyCode::Char('e')));
    clear_draft(&mut domain, &mut model);
    type_text(&mut domain, &mut model, "Site A");
    let mut recovery = SaveRecovery::new();
    let baseline = domain.clone();
    let outcome = apply_board_intent_with_save_recovery(
        &mut domain,
        &mut model,
        &mut recovery,
        BoardSaveContext {
            baseline: baseline.clone(),
            intent: BoardIntent::ConfirmProjectTitle,
            snapshot: None,
        },
        |_| Err("disk full".to_string()),
    )
    .expect("the save fails into recovery");
    assert_eq!(outcome, IntentOutcome::None);
    assert_eq!(model.input_mode(), BoardInputMode::SaveRecovery);

    apply_board_intent_with_save_recovery(
        &mut domain,
        &mut model,
        &mut recovery,
        BoardSaveContext {
            baseline,
            intent: BoardIntent::CancelSave,
            snapshot: None,
        },
        |_| Err("disk full".to_string()),
    )
    .expect("cancel");
    assert_eq!(domain.project_title(SITE_A), None, "nothing saved");
    assert_eq!(
        model.input_mode(),
        BoardInputMode::EditProjectTitle,
        "the editor is still open"
    );
    let frame = rendered(&model, 100, 24);
    assert!(frame.contains("Site A"), "the draft survives:\n{frame}");
}
