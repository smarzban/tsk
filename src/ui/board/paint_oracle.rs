//! The viewport-only list build against building every row: across sizes, lenses, peeks and
//! a full selection sweep, both must paint the same cells (symbols and styles), declare the
//! same hit map, and leave the same scroll state.

use std::path::PathBuf;

use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::Terminal;

use crate::domain::{
    Assignee, BlockDraft, BlockOn, DomainState, HumanStatus, ProvenanceOrigin, TaskScope,
};
use crate::ui::input::BoardIntent;
use crate::ui::render::{with_full_list_build, QueueHitMap};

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

#[test]
fn viewport_only_rows_paint_exactly_what_building_every_row_paints() {
    for (width, height) in [
        (40, 24),
        (62, 30),
        (78, 24),
        (80, 24),
        (109, 40),
        (110, 30),
        (160, 50),
    ] {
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
