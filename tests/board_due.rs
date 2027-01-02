//! Due and overdue badges on board rows: monochrome `due Mar 15` / `overdue Mar 15` formatting
//! (with year when different), omission on done/archived/notice rows, label ordering, narrow
//! wrapping, peek footer handoff, wide split/rail, local-timezone boundaries, and exact
//! midnight repaint scheduling.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ratatui_core::backend::TestBackend;
use ratatui_core::terminal::Terminal;
use tsk_tui::domain::{
    local_day_and_secs_to_midnight, CalendarDay, DomainState, HumanStatus, Notice,
    ProvenanceOrigin, TaskScope,
};
use tsk_tui::ui::board::{apply_intent, draw_board, BoardModel};
use tsk_tui::ui::input::BoardIntent;
use tsk_tui::ui::render::{row_due_label, take_age_change};

const TARGET_DAY: CalendarDay = CalendarDay {
    year: 2026,
    month: 3,
    day: 15,
};

/// An instant guaranteed to fall near local noon on 2026-03-15 in any host timezone (UTC-12
/// through UTC+14, including Pacific/Auckland and Pacific/Kiritimati).
fn local_noon_2026_03_15() -> SystemTime {
    // Start at 2026-03-15 12:00:00 UTC and shift by local offset so the returned instant sits
    // near local 12:00:00 on TARGET_DAY regardless of host TZ.
    let mut probe = UNIX_EPOCH + Duration::from_secs(1_773_576_000);
    for _ in 0..3 {
        let (day, secs_left) = local_day_and_secs_to_midnight(probe);
        if day == TARGET_DAY {
            // Adjust to ~12:00:00 local (43_200s before midnight).
            let target_left = 43_200u64;
            if secs_left > target_left {
                probe += Duration::from_secs(secs_left - target_left);
            } else {
                probe -= Duration::from_secs(target_left - secs_left);
            }
            let (check_day, _) = local_day_and_secs_to_midnight(probe);
            assert_eq!(check_day, TARGET_DAY);
            return probe;
        }
        if day > TARGET_DAY {
            probe -= Duration::from_secs(86_400);
        } else {
            probe += Duration::from_secs(86_400);
        }
    }
    panic!("could not locate local {TARGET_DAY:?}");
}

fn render_at(model: &mut BoardModel, width: u16, height: u16, now: SystemTime) -> Vec<String> {
    model.set_clock(Some(now));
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

fn row_of(rows: &[String], text: &str) -> usize {
    rows.iter()
        .position(|row| row.contains(text))
        .unwrap_or_else(|| panic!("{text:?} on screen:\n{}", rows.join("\n")))
}

fn count(rows: &[String], text: &str) -> usize {
    rows.join("\n").matches(text).count()
}

#[test]
fn live_board_rows_show_due_and_overdue_monochrome_and_omit_done() {
    let now = local_noon_2026_03_15();
    let mut domain = DomainState::new();
    let add = |domain: &mut DomainState, title: &str, due: Option<&str>| {
        let id = domain
            .create(
                title,
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("create");
        if let Some(day) = due {
            domain.set_due_on_create(id, Some(day.into())).expect("due");
        }
        id
    };

    let future = add(&mut domain, "Future same year", Some("2026-04-05"));
    let today = add(&mut domain, "Due today task", Some("2026-03-15"));
    let overdue = add(&mut domain, "Past due task", Some("2026-03-14"));
    let next_year = add(&mut domain, "Next year task", Some("2027-06-15"));
    let last_year = add(&mut domain, "Last year task", Some("2025-12-20"));
    let undated = add(&mut domain, "Undated task", None);
    let done_dated = add(&mut domain, "Done dated task", Some("2026-03-01"));
    domain
        .set_status(done_dated, HumanStatus::Done)
        .expect("done");
    for id in [future, today, overdue, next_year, last_year, undated] {
        domain.set_status(id, HumanStatus::Ready).expect("ready");
    }
    domain.assign_numbers_for_persistence();

    let mut model = BoardModel::from_domain(&domain, None);
    // Open done drawer so done_dated is rendered too.
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleDoneDrawer, None).expect("drawer");

    let screen = render_at(&mut model, 100, 40, now);
    assert!(
        screen[row_of(&screen, "Future same year")].contains("due Apr 5"),
        "{screen:#?}"
    );
    assert!(
        screen[row_of(&screen, "Due today task")].contains("due Mar 15")
            && !screen[row_of(&screen, "Due today task")].contains("overdue"),
        "{screen:#?}"
    );
    assert!(
        screen[row_of(&screen, "Past due task")].contains("overdue Mar 14"),
        "{screen:#?}"
    );
    assert!(
        screen[row_of(&screen, "Next year task")].contains("due Jun 15 2027"),
        "{screen:#?}"
    );
    assert!(
        screen[row_of(&screen, "Last year task")].contains("overdue Dec 20 2025"),
        "{screen:#?}"
    );
    let undated_row = &screen[row_of(&screen, "Undated task")];
    assert!(
        !undated_row.contains("due ") && !undated_row.contains("overdue "),
        "{undated_row}"
    );
    let done_row = &screen[row_of(&screen, "Done dated task")];
    assert!(
        !done_row.contains("due ") && !done_row.contains("overdue "),
        "done tasks must omit due/overdue badges: {done_row}"
    );

    // Archived tasks and notices return None from row_due_label too.
    let mut archived = domain.get(future).expect("task").clone();
    archived.archived = true;
    assert_eq!(row_due_label(&archived, now), None);

    let mut notice = domain.get(future).expect("task").clone();
    notice.notice = Some(Notice {
        catalog_id: "welcome".into(),
        number: Some(1),
    });
    assert_eq!(row_due_label(&notice, now), None);
}

#[test]
fn due_badge_orders_between_steps_and_artifacts_moves_into_peek_and_wraps_narrow() {
    let now = local_noon_2026_03_15();
    let mut domain = DomainState::new();
    let id = domain
        .create(
            "Ship build",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            Some("release".into()),
        )
        .expect("create");
    domain
        .set_due_on_create(id, Some("2026-03-10".into()))
        .expect("due");
    let step = domain.add_step(id, "check CI").expect("step");
    domain.add_step(id, "tag").expect("step");
    domain.toggle_step(id, step).expect("check");
    domain
        .add_artifact(id, "https://example.com/pull/42", None, 0, "you")
        .expect("artifact");
    domain
        .set_status(id, HumanStatus::Started)
        .expect("started");
    domain.assign_numbers_for_persistence();

    let mut model = BoardModel::from_domain(&domain, None);
    let wide_row = render_at(&mut model, 100, 24, now);
    assert!(
        wide_row[row_of(&wide_row, "Ship build")]
            .contains("steps 1/2 · overdue Mar 10 · ◆1 · #release"),
        "{wide_row:#?}"
    );

    // Opening a peek suppresses the row's inline label and carries the badge on the peek footer.
    apply_intent(&mut domain, &mut model, BoardIntent::PeekDetail, None).expect("peek");
    let peeked = render_at(&mut model, 90, 30, now);
    assert_eq!(
        count(&peeked, "overdue Mar 10"),
        1,
        "peek should show due badge once on its footer:\n{}",
        peeked.join("\n")
    );
    assert!(
        peeked[row_of(&peeked, "└─")].contains("overdue Mar 10 · ◆1 · #release"),
        "peek footer should carry overdue badge before artifacts:\n{}",
        peeked.join("\n")
    );

    // Narrow widths wrap the badge instead of truncating or dropping it.
    let mut narrow_domain = DomainState::new();
    let long_id = narrow_domain
        .create(
            "a title that fills the whole of a very narrow board row",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    narrow_domain
        .set_due_on_create(long_id, Some("2026-03-10".into()))
        .expect("due");
    narrow_domain
        .set_status(long_id, HumanStatus::Ready)
        .expect("ready");
    narrow_domain.assign_numbers_for_persistence();
    let mut narrow_model = BoardModel::from_domain(&narrow_domain, None);
    for width in [24, 30, 40] {
        let screen = render_at(&mut narrow_model, width, 30, now);
        assert_eq!(
            count(&screen, "overdue Mar 10"),
            1,
            "at width {width}:\n{}",
            screen.join("\n")
        );
    }
}

#[test]
fn wide_rail_carries_due_badge_page_keeps_iso_and_idle_schedules_midnight_wakeup() {
    let now = local_noon_2026_03_15();
    let mut domain = DomainState::new();
    let id = domain
        .create(
            "Ship milestone",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("create");
    domain
        .set_due_on_create(id, Some("2026-03-10".into()))
        .expect("due");
    domain.set_status(id, HumanStatus::Ready).expect("ready");
    domain.assign_numbers_for_persistence();

    // Wide layout (120 cols) in Split and Rail stages: left board/rail shows `overdue Mar 10`
    // while the right task-page footer keeps exact ISO `due 2026-03-10`.
    let mut model = BoardModel::from_domain(&domain, None);
    let _ = render_at(&mut model, 120, 30, now);
    for stage in ["split", "rail"] {
        apply_intent(&mut domain, &mut model, BoardIntent::StageRight, None).expect(stage);
        let wide = render_at(&mut model, 120, 30, now);
        assert!(
            wide.iter().any(|row| row.contains("overdue Mar 10")),
            "wide {stage} left column must show overdue badge:\n{}",
            wide.join("\n")
        );
        assert!(
            wide.iter().any(|row| row.contains("due 2026-03-10")),
            "wide {stage} task page footer must keep ISO due date:\n{}",
            wide.join("\n")
        );
    }

    // Five seconds before local midnight: painting a board frame must schedule its idle wakeup
    // at ~5s (not a 1-hour fallback), so `due` flips to `overdue` right at midnight.
    let (_, secs_left) = local_day_and_secs_to_midnight(now);
    let five_secs_before_midnight = now + Duration::from_secs(secs_left - 5);
    let mut midnight_model = BoardModel::from_domain(&domain, None);
    let _ = take_age_change();
    let start = Instant::now();
    let _ = render_at(&mut midnight_model, 80, 24, five_secs_before_midnight);
    let wake_near = take_age_change()
        .expect("dated board frame must schedule midnight wakeup")
        .saturating_duration_since(start);
    assert!(
        wake_near >= Duration::from_secs(3) && wake_near <= Duration::from_secs(7),
        "expected ~5s wakeup near midnight, got {wake_near:?}"
    );
    assert!(take_age_change().is_none(), "taking clears it");

    // At local noon (12h before midnight), wakeup is capped at 1 hour so DST or timezone shifts
    // are picked up without waking every second.
    let start = Instant::now();
    let _ = render_at(&mut midnight_model, 80, 24, now);
    let wake_noon = take_age_change()
        .expect("dated board frame must schedule periodic wakeup")
        .saturating_duration_since(start);
    assert!(
        wake_noon >= Duration::from_secs(3590) && wake_noon <= Duration::from_secs(3605),
        "expected ~3600s capped wakeup at noon, got {wake_noon:?}"
    );
}

#[cfg(unix)]
#[test]
fn local_timezone_governs_due_and_overdue_boundaries() {
    const CHILD_ENV: &str = "TSK_BOARD_DUE_TZ_CHILD";
    if let Some(case) = std::env::var_os(CHILD_ENV) {
        let case = case.to_string_lossy();
        match case.as_ref() {
            "ny" => {
                // 2026-01-15 02:00:00 UTC is 2026-01-14 21:00:00 EST (UTC-5) in New York:
                // still Jan 14 locally (3h to midnight), whereas UTC is already Jan 15.
                let instant = UNIX_EPOCH + Duration::from_secs(1_768_442_400);
                let (day, secs_left) = local_day_and_secs_to_midnight(instant);
                assert_eq!(
                    day,
                    CalendarDay {
                        year: 2026,
                        month: 1,
                        day: 14,
                    }
                );
                assert_eq!(secs_left, 3 * 3600);
                let mut domain = DomainState::new();
                let id = domain
                    .create(
                        "Evening task",
                        None,
                        TaskScope::Global,
                        ProvenanceOrigin::Manual,
                        None,
                    )
                    .expect("create");
                domain
                    .set_due_on_create(id, Some("2026-01-14".into()))
                    .expect("due");
                let task = domain.get(id).expect("task");
                assert_eq!(
                    row_due_label(task, instant).as_deref(),
                    Some("due Jan 14"),
                    "in New York at 21:00 EST Jan 14 is still due today, not overdue"
                );
            }
            "auckland" => {
                // 2026-01-15 12:00:00 UTC is 2026-01-16 01:00:00 NZDT (UTC+13) in Auckland:
                // already Jan 16 locally, so Jan 15 is overdue.
                let instant = UNIX_EPOCH + Duration::from_secs(1_768_478_400);
                let (day, secs_left) = local_day_and_secs_to_midnight(instant);
                assert_eq!(
                    day,
                    CalendarDay {
                        year: 2026,
                        month: 1,
                        day: 16,
                    }
                );
                assert_eq!(secs_left, 23 * 3600);
                let mut domain = DomainState::new();
                let id = domain
                    .create(
                        "Morning task",
                        None,
                        TaskScope::Global,
                        ProvenanceOrigin::Manual,
                        None,
                    )
                    .expect("create");
                domain
                    .set_due_on_create(id, Some("2026-01-15".into()))
                    .expect("due");
                let task = domain.get(id).expect("task");
                assert_eq!(
                    row_due_label(task, instant).as_deref(),
                    Some("overdue Jan 15"),
                    "in Auckland at 01:00 NZDT Jan 16, Jan 15 is already overdue"
                );
                // Also prove our main board fixture succeeds under UTC+13.
                live_board_rows_show_due_and_overdue_monochrome_and_omit_done();
            }
            other => panic!("unexpected child case {other}"),
        }
        return;
    }

    // Use POSIX TZ strings (no tzdata/zoneinfo files required on minimal Unix images):
    // `EST5` is UTC-5 (5h west of UTC) and `NZDT-13` is UTC+13 (13h east of UTC).
    for (case, tz) in [("ny", "EST5"), ("auckland", "NZDT-13")] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "board_due::local_timezone_governs_due_and_overdue_boundaries",
                "--nocapture",
            ])
            .env(CHILD_ENV, case)
            .env("TZ", tz)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "case {case} (TZ={tz}) failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
