//! Artifacts on the board: the row badge, the task page's ARTIFACTS section, the open review's
//! own Artifacts, and the Tab ring through both.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui_core::backend::TestBackend;
use ratatui_core::layout::Rect;
use ratatui_core::terminal::Terminal;
use tsk_tui::domain::{
    ArtifactDraft, BlockOn, DomainState, HumanStatus, ProvenanceOrigin, ReviewDraft, TaskScope,
};
use tsk_tui::ui::board::{
    apply_intent, board_hit_map, board_intent_may_persist, draw_board, BlockTarget, BoardInputMode,
    BoardModel,
};
use tsk_tui::ui::input::{intent_repeats, map_key, BoardIntent};
use tsk_tui::ui::render::QueueHitTarget;
use uuid::Uuid;

const OLD: &str = "https://example.com/run/1";
const NEW: &str = "https://example.com/pull/42";

fn one_task(title: &str) -> (DomainState, Uuid) {
    let mut domain = DomainState::new();
    let id = domain
        .create(
            title,
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("task");
    domain.assign_numbers_for_persistence();
    (domain, id)
}

fn review(domain: &mut DomainState, id: Uuid, checks: &[String], targets: &[(&str, Option<&str>)]) {
    let draft = ReviewDraft {
        artifacts: targets
            .iter()
            .map(|(target, label)| ArtifactDraft::from_input(target, *label).expect("draft"))
            .collect(),
        ..ReviewDraft::from_input(Some("built it"), checks, None, BlockOn::You).expect("review")
    };
    domain.review(id, draft, "claude").expect("review");
}

fn rows(model: &BoardModel, width: u16, height: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    terminal
        .draw(|frame| {
            let _ = draw_board(frame, model);
        })
        .expect("draw");
    let buffer = terminal.backend().buffer();
    tsk_tui::ui::render::assert_buffer_mono(buffer);
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect()
}

fn page(domain: &mut DomainState) -> BoardModel {
    let mut model = BoardModel::from_domain(domain, None);
    apply_intent(domain, &mut model, BoardIntent::OpenTaskPage, None).expect("open page");
    // Tab reads the rows the last paint recorded.
    rows(&model, 80, 40);
    model
}

fn key(domain: &mut DomainState, model: &mut BoardModel, code: KeyCode) {
    let event = KeyEvent::new(code, KeyModifiers::NONE);
    let intent = map_key(model.input_mode(), event).expect("mapped");
    apply_intent(domain, model, intent, None).expect("apply");
    rows(model, 80, 40);
}

fn row_of(rows: &[String], text: &str) -> usize {
    rows.iter()
        .position(|row| row.contains(text))
        .unwrap_or_else(|| panic!("{text:?} on screen:\n{}", rows.join("\n")))
}

fn count(rows: &[String], text: &str) -> usize {
    rows.join("\n").matches(text).count()
}

#[test]
fn a_board_row_counts_its_artifacts_beside_its_label_and_none_paints_nothing() {
    let (mut domain, id) = one_task("ship it");
    let model = BoardModel::from_domain(&domain, None);
    assert_eq!(count(&rows(&model, 80, 24), "◆"), 0);
    domain.add_artifact(id, NEW, None, 0, "you").expect("add");
    domain.add_artifact(id, OLD, None, 0, "you").expect("add");
    let mut model = BoardModel::from_domain(&domain, None);
    let screen = rows(&model, 80, 24);
    assert!(
        screen[row_of(&screen, "ship it")].contains("◆2"),
        "{screen:#?}"
    );
    // The peek drops the row's own label, so its closing line carries the count instead.
    apply_intent(&mut domain, &mut model, BoardIntent::PeekDetail, None).expect("peek");
    assert_eq!(count(&rows(&model, 80, 24), "◆2"), 1);
}

#[test]
fn a_badge_a_row_has_no_room_for_wraps_instead_of_vanishing() {
    let (mut domain, id) = one_task("a title that fills the whole of a very narrow board row");
    domain.add_artifact(id, NEW, None, 0, "you").expect("add");
    let model = BoardModel::from_domain(&domain, None);
    for width in [24, 30, 40] {
        assert_eq!(count(&rows(&model, width, 30), "◆1"), 1, "at {width}");
    }
}

#[test]
fn an_artifact_paints_its_target_once_with_who_and_when() {
    let (mut domain, id) = one_task("ship it");
    domain
        .add_artifact(id, NEW, Some("PR #42"), 0, "claude")
        .expect("add");
    domain
        .add_artifact(id, OLD, None, 0, "claude")
        .expect("add");
    let same = "https://example.com/same";
    domain
        .add_artifact(id, same, Some(same), 0, "claude")
        .expect("add");
    let model = page(&mut domain);
    let screen = rows(&model, 100, 40);
    row_of(&screen, "ARTIFACTS · 3");
    let labeled = &screen[row_of(&screen, NEW)];
    assert!(
        labeled.contains(&format!("◆ PR #42   {NEW}   @claude · ")),
        "{labeled}"
    );
    let plain = &screen[row_of(&screen, OLD)];
    assert!(plain.contains(&format!("◆ {OLD}   @claude · ")), "{plain}");
    for target in [NEW, OLD, same] {
        assert_eq!(count(&screen, target), 1, "{target}");
    }
}

#[test]
fn an_open_review_shows_its_own_artifacts_and_the_section_only_the_rest() {
    let (mut domain, id) = one_task("ship it");
    review(&mut domain, id, &[], &[(NEW, Some("PR #42"))]);
    // Every artifact belongs to the open round: no section at all.
    let screen = rows(&page(&mut domain), 80, 40);
    assert!(row_of(&screen, "Artifacts") < row_of(&screen, NEW));
    assert_eq!(count(&screen, "ARTIFACTS"), 0, "{screen:#?}");
    assert_eq!(count(&screen, NEW), 1);

    // An artifact from outside the round stays below, and neither one paints twice.
    domain.add_artifact(id, OLD, None, 0, "you").expect("add");
    let screen = rows(&page(&mut domain), 80, 40);
    let section = row_of(&screen, "ARTIFACTS · 1");
    assert!(row_of(&screen, NEW) < section && section < row_of(&screen, OLD));
    assert_eq!((count(&screen, NEW), count(&screen, OLD)), (1, 1));

    // The round closed: both are the task's.
    domain.set_status(id, HumanStatus::Started).expect("close");
    let screen = rows(&page(&mut domain), 80, 40);
    let section = row_of(&screen, "ARTIFACTS · 2");
    assert!(section < row_of(&screen, NEW) && section < row_of(&screen, OLD));
    assert_eq!(count(&screen, "Artifacts"), 0);

    // A second round without artifacts does not claim the first round's.
    review(&mut domain, id, &[], &[]);
    let screen = rows(&page(&mut domain), 80, 40);
    row_of(&screen, "ARTIFACTS · 2");
    assert_eq!(count(&screen, "Artifacts"), 0);
}

#[test]
fn tab_walks_the_reviews_artifacts_its_checks_then_the_section_and_back() {
    let (mut domain, id) = one_task("ship it");
    domain.add_artifact(id, OLD, None, 0, "you").expect("add");
    review(&mut domain, id, &["it works".into()], &[(NEW, None)]);
    let mut model = page(&mut domain);
    // The page opens on the first check; the artifact of the round is one stop above it.
    assert_eq!(model.block_target(), Some(BlockTarget::Check(0)));
    let mut seen = Vec::new();
    for code in [
        KeyCode::BackTab,
        KeyCode::BackTab,
        KeyCode::Tab,
        KeyCode::Tab,
        KeyCode::Tab,
    ] {
        key(&mut domain, &mut model, code);
        seen.push(model.block_target().expect("a stop"));
    }
    assert_eq!(
        seen,
        [
            BlockTarget::Artifact(1),
            BlockTarget::Heading,
            BlockTarget::Artifact(1),
            BlockTarget::Check(0),
            BlockTarget::Artifact(0),
        ]
    );
    assert_eq!(model.selected_artifact().expect("selected").target, OLD);
    let screen = rows(&model, 80, 40);
    assert!(screen[row_of(&screen, OLD)].contains("▸ ◆"), "{screen:#?}");
    // Past the section come the steps.
    key(&mut domain, &mut model, KeyCode::Tab);
    assert_eq!(model.block_target(), None);
    assert!(model.selected_artifact().is_none());
}

#[test]
fn artifacts_alone_give_a_page_its_ring_but_no_reply_box() {
    let (mut domain, id) = one_task("ship it");
    domain.add_artifact(id, OLD, None, 0, "you").expect("add");
    let mut model = page(&mut domain);
    assert_eq!(model.block_target(), None, "the page opens unselected");
    assert!(!model.page_section_open());
    assert!(!model.open_page_reply_box());
    key(&mut domain, &mut model, KeyCode::Tab);
    assert_eq!(model.block_target(), Some(BlockTarget::Artifact(0)));
    // `+ step` leads back into the section with Shift+Tab.
    key(&mut domain, &mut model, KeyCode::Tab);
    assert_eq!(model.block_target(), None);
    key(&mut domain, &mut model, KeyCode::BackTab);
    assert_eq!(model.block_target(), Some(BlockTarget::Artifact(0)));
}

#[test]
fn an_edit_session_hides_the_section_and_its_clicks() {
    let (mut domain, id) = one_task("ship it");
    domain.add_artifact(id, OLD, None, 0, "you").expect("add");
    let mut model = page(&mut domain);
    apply_intent(&mut domain, &mut model, BoardIntent::BeginEditTitle, None).expect("edit");
    assert_eq!(count(&rows(&model, 80, 40), "ARTIFACTS"), 0);
    assert!(!model.select_artifact(0));
    assert!(!model.page_shows_artifacts());
}

#[test]
fn every_painted_artifact_row_is_clickable_and_opening_saves_and_repeats_nothing() {
    let (mut domain, id) = one_task("ship it");
    let long = format!("https://example.com/{}", "segment/".repeat(20));
    domain.add_artifact(id, &long, None, 0, "you").expect("add");
    review(&mut domain, id, &[], &[(NEW, None)]);
    let mut model = page(&mut domain);
    let hits = board_hit_map(Rect::new(0, 0, 80, 40), &model);
    let hit_rows = |index: usize| {
        hits.regions
            .iter()
            .filter(|hit| hit.target == QueueHitTarget::Artifact(index))
            .count()
    };
    assert_eq!(hit_rows(1), 1);
    assert!(hit_rows(0) > 1, "a wrapped artifact is clickable all over");
    for intent in [BoardIntent::OpenArtifact, BoardIntent::OpenArtifactAt(0)] {
        assert!(!board_intent_may_persist(&model, &intent));
        assert!(!intent_repeats(&intent), "a held key opens once");
        let before = serde_json::to_string(&domain).expect("state");
        apply_intent(&mut domain, &mut model, intent, None).expect("apply");
        assert_eq!(serde_json::to_string(&domain).expect("state"), before);
    }
}

/// Two artifacts, the page open, and the second write another process would make.
fn two_artifact_page() -> (DomainState, BoardModel, Uuid) {
    let (mut domain, id) = one_task("ship it");
    domain.add_artifact(id, OLD, None, 0, "you").expect("add");
    domain.add_artifact(id, NEW, None, 0, "you").expect("add");
    let model = page(&mut domain);
    (domain, model, id)
}

#[test]
fn a_refresh_that_removes_the_selected_artifact_selects_no_other() {
    let (mut domain, mut model, id) = two_artifact_page();
    key(&mut domain, &mut model, KeyCode::Tab);
    assert_eq!(model.selected_artifact().expect("first").target, OLD);
    domain.remove_artifact(id, 1, "claude").expect("remove");
    model.sync_from_domain(&domain);
    assert_eq!(model.selected_artifact(), None, "{NEW} took its place");
    assert_eq!(model.block_target(), None);
}

#[test]
fn a_refresh_that_shifts_the_selected_artifact_keeps_it_selected() {
    let (mut domain, mut model, id) = two_artifact_page();
    key(&mut domain, &mut model, KeyCode::Tab);
    key(&mut domain, &mut model, KeyCode::Tab);
    assert_eq!(model.block_target(), Some(BlockTarget::Artifact(1)));
    domain.remove_artifact(id, 1, "claude").expect("remove");
    model.sync_from_domain(&domain);
    assert_eq!(model.block_target(), Some(BlockTarget::Artifact(0)));
    assert_eq!(model.selected_artifact().expect("still").target, NEW);
}

#[test]
fn shift_tab_as_the_first_key_wraps_to_the_last_stop_and_starts_no_edit() {
    let (mut domain, id) = one_task("ship it");
    domain.add_artifact(id, OLD, None, 0, "you").expect("add");
    let mut model = page(&mut domain);
    key(&mut domain, &mut model, KeyCode::BackTab);
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
    assert!(!model.task_editing());
    assert_eq!(model.block_target(), Some(BlockTarget::TrailHeading));
}

#[test]
fn ctrl_u_reverts_an_artifact_change_and_a_stale_one_says_so() {
    let undo = |domain: &mut DomainState, model: &mut BoardModel| {
        model.sync_from_domain(domain);
        let event = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        let intent = map_key(model.input_mode(), event).expect("mapped");
        // A refusal is an error the app shows; either way the message is on the model.
        let refused = apply_intent(domain, model, intent, None).err();
        let shown = model.message().map(str::to_string);
        (refused, shown.unwrap_or_default())
    };
    let (mut domain, id) = one_task("ship it");
    domain.add_artifact(id, OLD, None, 0, "you").expect("add");
    let mut model = BoardModel::from_domain(&domain, None);
    let (refused, message) = undo(&mut domain, &mut model);
    assert_eq!(refused, None);
    assert!(message.contains("artifacts undone"), "{message}");
    assert!(domain.get(id).expect("task").artifacts.is_empty());

    domain.add_artifact(id, NEW, None, 0, "you").expect("add");
    domain
        .edit(id, "renamed elsewhere", None, TaskScope::Global, None)
        .expect("edit");
    let (_, message) = undo(&mut domain, &mut model);
    assert!(message.contains("since its artifact change"), "{message:?}");
    assert_eq!(domain.get(id).expect("task").artifacts.len(), 1);
}
