//! The viewport-only list build against building every row: across sizes, lenses, peeks and
//! a full selection sweep, both must paint the same cells (symbols and styles), declare the
//! same hit map, and leave the same scroll state.

use std::path::PathBuf;

use ratatui_core::backend::TestBackend;
use ratatui_core::buffer::Buffer;
use ratatui_core::terminal::Terminal;

use crate::domain::{
    Assignee, BlockDraft, BlockOn, DomainState, HumanStatus, ProvenanceOrigin, TaskScope,
};
use crate::ui::input::BoardIntent;
use crate::ui::render::{with_full_list_build, QueueHitMap};
use crate::ui::tier::WideStage;

use super::{apply_intent, draw_board, BoardModel};

const REPO: &str = "/repos/oracle";

/// Titles of every length so rows wrap at narrow widths, plus threads, assignees, blocks with
/// live lines, prerequisites, steps, archived tasks and the desk.
fn oracle_domain(count: usize) -> DomainState {
    let mut domain = DomainState::new();
    let words = [
        "fix",
        "the flaky resize test",
        "and the wide split preview that repaints on every frame",
        "audit",
        "migrate the store to the next format while keeping the backups readable by old builds",
    ];
    let mut ids = Vec::new();
    for i in 0..count {
        let scope = match i % 9 {
            0 => TaskScope::Global,
            1 | 2 => TaskScope::Project {
                path: "/repos/other".into(),
            },
            _ => TaskScope::Project { path: REPO.into() },
        };
        let title = format!("{} {}", words[i % words.len()], i);
        let thread = (i % 3 == 0).then(|| format!("thread-{}", i % 4));
        let assignee = match i % 5 {
            0 => Some(Assignee::person("sam")),
            1 => Some(Assignee::agent("pi")),
            _ => None,
        };
        let id = domain
            .create_assigned(
                title,
                None,
                scope,
                ProvenanceOrigin::Manual,
                thread,
                assignee,
            )
            .expect("create");
        if i % 4 == 0 {
            for step in 0..3 {
                let step_id = domain.add_step(id, format!("step {step}")).expect("step");
                if step == 0 {
                    domain.toggle_step(id, step_id).expect("toggle");
                }
            }
        }
        ids.push(id);
    }
    // Number the tasks as a save would, so rows lead with their `T` identifiers.
    domain.assign_numbers_for_persistence();
    for (i, id) in ids.iter().copied().enumerate() {
        match i % 7 {
            0 => domain.set_status(id, HumanStatus::Started).expect("start"),
            1 => domain
                .block(
                    id,
                    BlockDraft {
                        why: Some(
                            "waiting on the API review and a decision about the shape".into(),
                        ),
                        needs: Some("a yes or no".into()),
                        options: Vec::new(),
                        on: BlockOn::You,
                        artifacts: Vec::new(),
                    },
                    "pi",
                )
                .expect("block"),
            2 => domain.set_status(id, HumanStatus::Done).expect("done"),
            3 if i > 10 => {
                let before = ids[i - 5];
                let number = domain
                    .tasks()
                    .iter()
                    .find(|task| task.id == before)
                    .and_then(|task| task.number)
                    .expect("numbered");
                domain.set_after(id, &[number]).expect("after");
            }
            4 => domain.set_status(id, HumanStatus::Review).expect("review"),
            5 if i % 2 == 1 => {
                domain.archive_task(id).expect("archive");
            }
            _ => {}
        }
    }
    domain
}

fn paint(model: &BoardModel, width: u16, height: u16) -> (Buffer, QueueHitMap) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    let mut hits = QueueHitMap::default();
    terminal
        .draw(|frame| hits = draw_board(frame, model))
        .expect("draw");
    (terminal.backend().buffer().clone(), hits)
}

/// Paint `model` both ways and require identical output and scroll state.
fn assert_same_paint(model: &BoardModel, width: u16, height: u16, what: &str) {
    let mut lazy_model = model.clone();
    let mut full_model = model.clone();
    // Both paints read one instant, so ages cannot tick between them.
    let now = Some(std::time::SystemTime::now());
    lazy_model.set_clock(now);
    full_model.set_clock(now);
    let (lazy, lazy_hits) = paint(&lazy_model, width, height);
    let (full, full_hits) = with_full_list_build(|| paint(&full_model, width, height));
    if lazy != full {
        let row = |buffer: &Buffer, y: u16| {
            (0..width)
                .map(|x| {
                    let cell = &buffer[(x, y)];
                    format!("{}{:?}", cell.symbol(), cell.modifier)
                })
                .collect::<String>()
        };
        let differing: Vec<String> = (0..height)
            .filter(|&y| row(&lazy, y) != row(&full, y))
            .map(|y| {
                let text = |buffer: &Buffer| {
                    (0..width)
                        .map(|x| buffer[(x, y)].symbol().to_string())
                        .collect::<String>()
                };
                format!("row {y}\n lazy: {}\n full: {}", text(&lazy), text(&full))
            })
            .collect();
        panic!(
            "{what} at {width}x{height}: cells differ\n{}",
            differing.join("\n")
        );
    }
    assert_eq!(
        lazy_hits, full_hits,
        "{what} at {width}x{height}: hit maps differ"
    );
    assert_eq!(
        (
            lazy_model.list_scroll.get(),
            lazy_model.list_max_scroll.get()
        ),
        (
            full_model.list_scroll.get(),
            full_model.list_max_scroll.get()
        ),
        "{what} at {width}x{height}: scroll state differs"
    );
}

/// Walk the selection over every row, painting both ways after each step, then do it again
/// with the peek open on each row.
fn sweep(domain: &mut DomainState, model: &mut BoardModel, width: u16, height: u16, what: &str) {
    // Every row near the top and the wrap-around, every third row in between.
    let rows = model.visible_ids().len().max(1);
    for step in 0..rows + 2 {
        if step < 12 || step % 3 == 0 || step + 3 > rows {
            assert_same_paint(model, width, height, &format!("{what} step {step}"));
        }
        apply_intent(domain, model, BoardIntent::SelectNext, None).expect("next");
    }
    for step in 0..rows.min(24) {
        apply_intent(domain, model, BoardIntent::SelectPrev, None).expect("prev");
        if step % 2 == 0 {
            let _ = apply_intent(domain, model, BoardIntent::PeekDetail, None);
            assert_same_paint(model, width, height, &format!("{what} peek {step}"));
            let _ = apply_intent(domain, model, BoardIntent::PeekDetail, None);
        }
    }
}

fn assert_viewport_matches_full_paint(width: u16, height: u16) {
    let mut domain = oracle_domain(90);
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO)));
    sweep(&mut domain, &mut model, width, height, "project board");

    let mut model = BoardModel::from_domain(&domain, None);
    sweep(&mut domain, &mut model, width, height, "desk");

    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO)));
    let _ = apply_intent(&mut domain, &mut model, BoardIntent::ToggleDoneDrawer, None);
    let _ = apply_intent(&mut domain, &mut model, BoardIntent::ToggleMessages, None);
    sweep(
        &mut domain,
        &mut model,
        width,
        height,
        "drawer, messages hidden",
    );
}

#[test]
fn viewport_only_rows_paint_matches_full_build_at_40x24() {
    assert_viewport_matches_full_paint(40, 24);
}

#[test]
fn viewport_only_rows_paint_matches_full_build_at_62x30() {
    assert_viewport_matches_full_paint(62, 30);
}

#[test]
fn viewport_only_rows_paint_matches_full_build_at_78x24() {
    assert_viewport_matches_full_paint(78, 24);
}

#[test]
fn viewport_only_rows_paint_matches_full_build_at_80x24() {
    assert_viewport_matches_full_paint(80, 24);
}

#[test]
fn viewport_only_rows_paint_matches_full_build_at_109x40() {
    assert_viewport_matches_full_paint(109, 40);
}

#[test]
fn viewport_only_rows_paint_matches_full_build_at_110x30() {
    assert_viewport_matches_full_paint(110, 30);
}

#[test]
fn viewport_only_rows_paint_matches_full_build_at_160x50() {
    assert_viewport_matches_full_paint(160, 50);
}

#[test]
fn viewport_only_rows_match_deep_in_a_long_list_and_after_a_scrollbar_drag() {
    let mut domain = oracle_domain(600);
    for (width, height) in [(80, 24), (120, 40)] {
        let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO)));
        // Long strides reach deep into the list without painting every row on the way.
        for _ in 0..12 {
            for _ in 0..23 {
                apply_intent(&mut domain, &mut model, BoardIntent::SelectNext, None).expect("next");
            }
            assert_same_paint(&model, width, height, "600 tasks");
        }
        // A scrollbar drag parks the viewport away from the selection.
        for offset in [0, 1, 17, 250, 600, usize::MAX] {
            model.follow_list.set(false);
            model.list_scroll.set(offset);
            assert_same_paint(&model, width, height, &format!("scroll {offset}"));
        }
    }
}

/// The board loop paints a frame once and then waits for something to change, so one paint
/// must settle it: a second paint of the same model, with whatever the first one recorded,
/// paints the same cells and declares the same hits.
#[test]
fn one_paint_settles_every_surface() {
    let mut domain = oracle_domain(120);
    let script: Vec<(&str, Vec<BoardIntent>)> = vec![
        ("first frame", vec![]),
        ("down the list", vec![BoardIntent::SelectNext; 9]),
        ("peek", vec![BoardIntent::PeekDetail]),
        ("peek further down", vec![BoardIntent::SelectNext; 14]),
        ("collapse", vec![BoardIntent::CollapseDetail]),
        ("deep scroll", vec![BoardIntent::ListScrollTo(60)]),
        ("back up", vec![BoardIntent::SelectPrev; 30]),
        ("task page", vec![BoardIntent::OpenTaskPage]),
        (
            "page scroll",
            vec![BoardIntent::PageScrollDown, BoardIntent::PageScrollDown],
        ),
        ("trail", vec![BoardIntent::ToggleTrail]),
        (
            "back to the list",
            vec![BoardIntent::CloseLayer, BoardIntent::StageLeft],
        ),
        ("help", vec![BoardIntent::OpenHelp]),
        ("help scrolled", vec![BoardIntent::HelpScrollDown; 5]),
        ("close help", vec![BoardIntent::CloseHelp]),
        ("palette", vec![BoardIntent::OpenCommandPalette]),
        ("palette moved", vec![BoardIntent::CommandNext; 3]),
        ("close palette", vec![BoardIntent::CloseCommandSurface]),
        ("drawer", vec![BoardIntent::ToggleDoneDrawer]),
        ("drawer list", vec![BoardIntent::SelectNext; 5]),
        (
            "desk",
            vec![BoardIntent::SelectNavTab(crate::ui::queue::NavTab::Desk)],
        ),
    ];
    for (width, height) in [(80, 24), (62, 30), (120, 40)] {
        let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO)));
        model.set_clock(Some(std::time::SystemTime::now()));
        for (what, intents) in &script {
            for intent in intents.iter() {
                let _ = apply_intent(&mut domain, &mut model, intent.clone(), None);
            }
            let (first, first_hits) = paint(&model, width, height);
            let (second, second_hits) = paint(&model, width, height);
            assert_eq!(
                first, second,
                "{what} at {width}x{height}: a second paint differs"
            );
            assert_eq!(first_hits, second_hits, "{what} at {width}x{height}: hits");
        }
    }
}

/// A wide board whose task column is closed paints no page, so it builds none, however the
/// selection moves.
#[test]
fn a_closed_task_column_builds_no_page() {
    let mut domain = oracle_domain(40);
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO)));
    model.set_clock(Some(std::time::SystemTime::now()));
    assert_eq!(model.wide_stage(), WideStage::FullBoard);
    for _ in 0..5 {
        paint(&model, 140, 40);
        let _ = apply_intent(&mut domain, &mut model, BoardIntent::SelectNext, None);
    }
    assert!(model.selected_id().is_some());
    assert_eq!(model.preview_form_builds(), 0);
    // Opening the column paints the selection at once.
    model.wide_stage = WideStage::Split;
    paint(&model, 140, 40);
    assert_eq!(model.preview_form_builds(), 1);
}

/// The wide split previews the selected task from a page built once per snapshot and task.
#[test]
fn the_wide_preview_builds_its_page_once_per_task() {
    let mut domain = oracle_domain(40);
    let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO)));
    model.set_clock(Some(std::time::SystemTime::now()));
    model.wide_stage = WideStage::Split;
    let (first, _) = paint(&model, 140, 40);
    let built = model.preview_form_builds();
    assert!(built >= 1, "the split previews the selection");
    for _ in 0..5 {
        assert_eq!(paint(&model, 140, 40).0, first);
    }
    assert_eq!(
        model.preview_form_builds(),
        built,
        "repaints reuse the page"
    );

    let _ = apply_intent(&mut domain, &mut model, BoardIntent::SelectNext, None);
    paint(&model, 140, 40);
    assert_eq!(
        model.preview_form_builds(),
        built + 1,
        "a new selection builds once"
    );
    paint(&model, 140, 40);
    assert_eq!(model.preview_form_builds(), built + 1);

    let id = model.selected_id().expect("selection");
    let task = domain.get(id).expect("task").clone();
    domain
        .edit(
            id,
            "renamed under the preview",
            task.notes.clone(),
            task.scope.clone(),
            task.thread.clone(),
        )
        .expect("rename");
    model.sync_from_domain(&domain);
    let (renamed, _) = paint(&model, 140, 40);
    assert_eq!(
        model.preview_form_builds(),
        built + 2,
        "a new snapshot builds again"
    );
    let text: String = renamed.content().iter().map(|cell| cell.symbol()).collect();
    assert!(text.contains("renamed under the preview"));
}

/// Notes rows carry their fenced-code state down the page; every scroll position must paint
/// what counting the fences above each row paints.
#[test]
fn carried_fence_state_paints_what_counting_every_fence_paints() {
    let mut notes = String::new();
    for block in 0..12 {
        notes.push_str(&format!("**bold {block}** and `code` with a [link](x)\n"));
        notes.push_str("```rust\n");
        for line in 0..block % 4 {
            notes.push_str(&format!("let **not_bold** = {line}; // inside the fence\n"));
        }
        notes.push_str("  ```\n");
        notes.push_str(&format!(
            "- [ ] step-like line {block} that is long enough to wrap at a narrow width\n"
        ));
    }
    // An unclosed fence at the end.
    notes.push_str("```\nunclosed **body**\n");
    let mut domain = DomainState::new();
    let id = domain
        .create(
            "fenced notes",
            Some(notes),
            TaskScope::Project { path: REPO.into() },
            ProvenanceOrigin::Capture,
            None,
        )
        .expect("task");
    for (width, height) in [(80, 24), (50, 20), (120, 40)] {
        let mut model = BoardModel::from_domain(&domain, Some(PathBuf::from(REPO)));
        model.set_clock(Some(std::time::SystemTime::now()));
        assert_eq!(model.selected_id(), Some(id));
        let _ = apply_intent(&mut domain, &mut model, BoardIntent::OpenTaskPage, None);
        for step in 0..40 {
            assert_same_paint(
                &model,
                width,
                height,
                &format!("fences, scroll step {step}"),
            );
            let _ = apply_intent(&mut domain, &mut model, BoardIntent::PageScrollDown, None);
        }
    }
}

/// A frame's index answers what scanning every task answers.
#[test]
fn frame_links_match_scanning_every_task() {
    use crate::ui::render::{before_numbers, FrameLinks};
    let mut domain = oracle_domain(300);
    // Deleted and notice tasks must not count as running after anything.
    let ids: Vec<_> = domain.tasks().iter().map(|task| task.id).collect();
    for id in ids.iter().step_by(17) {
        let _ = domain.soft_delete(*id);
    }
    // Neither do archived ones.
    let linked_ids: Vec<_> = domain
        .tasks()
        .iter()
        .filter(|task| !task.after.is_empty() && !task.soft_deleted)
        .map(|task| task.id)
        .collect();
    assert!(linked_ids.len() > 6);
    for id in linked_ids.iter().step_by(3) {
        domain.archive_task(*id).expect("archive");
    }
    let tasks = domain.tasks();
    let links = FrameLinks::build(tasks);
    let mut linked = 0;
    for task in tasks {
        let before = before_numbers(task, tasks);
        linked += usize::from(!before.is_empty());
        assert_eq!(links.before(task), before, "T{:?}", task.number);
        let found = tasks
            .iter()
            .find(|other| other.id == task.id)
            .map(|t| t.as_ref());
        assert!(std::ptr::eq(
            links.task(tasks, task.id).expect("indexed"),
            found.expect("found")
        ));
    }
    assert!(linked > 10, "the domain has `after` links to check");
    assert!(links.task(tasks, uuid::Uuid::new_v4()).is_none());
}
