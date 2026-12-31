//! The list of names over the quick-add line for `!` title tokens (`!p`, `!t`, `!a`, `!b`, `!w`,
//! `!e`, and a lone `!`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui_core::backend::TestBackend;
use ratatui_core::layout::{Position, Rect};
use ratatui_core::terminal::Terminal;
use tsk_tui::agents::ConfigDocument;
use tsk_tui::context::InvocationSnapshot;
use tsk_tui::domain::{Assignee, DomainState, EnvId, ProvenanceOrigin, Task, TaskScope};
use tsk_tui::scope::{neutral_project_key, remote_project_key, with_projects_elsewhere};
use tsk_tui::ui::board::{
    apply_intent, board_hit_map, draw_board, BoardInputMode, BoardModel, IntentOutcome,
};
use tsk_tui::ui::input::{map_edit_paste, map_key, BoardIntent};
use tsk_tui::ui::mouse::{
    left_click, map_board_mouse, map_responsive_board_mouse, press_on_focused_surface,
};
use tsk_tui::ui::render::QueueHitTarget;
use uuid::Uuid;

use crate::git_base::git_fixture::Fixture;

const ATLAS: &str = "/repos/atlas";
const BOREALIS: &str = "/repos/borealis";

struct Line {
    domain: DomainState,
    model: BoardModel,
}

impl Line {
    /// The quick-add line open on a board with two projects, a thread, two agents and a person.
    fn open() -> Self {
        let mut domain = DomainState::new();
        let mut add = |title: &str, path: &str, thread: Option<&str>, who: Option<Assignee>| {
            let scope = TaskScope::Project { path: path.into() };
            let id = domain
                .create(
                    title,
                    None,
                    scope,
                    ProvenanceOrigin::Manual,
                    thread.map(str::to_string),
                )
                .expect("task");
            if who.is_some() {
                domain.assign(id, who).expect("assign");
            }
        };
        add("Fix login", ATLAS, Some("auth"), None);
        add("Ship notes", BOREALIS, None, Some(Assignee::person("dana")));
        domain.assign_numbers_for_persistence();
        let mut model = BoardModel::from_domain(&domain, None);
        let profiles = ConfigDocument::parse(
            "[agent.claude]\ncommand = [\"true\"]\n[agent.codex]\ncommand = [\"true\"]\n",
        );
        model.set_agent_profiles(&profiles.agent_profiles().expect("profiles"));
        let mut line = Self { domain, model };
        line.apply(BoardIntent::OpenCapture);
        line
    }

    fn apply(&mut self, intent: BoardIntent) -> IntentOutcome {
        let snapshot = InvocationSnapshot {
            default_scope: TaskScope::Global,
            this_repo: None,
            title_prefill: None,
            provenance: ProvenanceOrigin::Capture,
        };
        apply_intent(&mut self.domain, &mut self.model, intent, Some(&snapshot)).expect("apply")
    }

    fn key(&mut self, code: KeyCode) -> IntentOutcome {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        let intent = map_key(BoardInputMode::QuickAdd, key).expect("mapped");
        self.apply(intent)
    }

    fn typed(mut self, text: &str) -> Self {
        for character in text.chars() {
            self.key(KeyCode::Char(character));
        }
        self
    }

    fn labels(&self) -> Vec<&str> {
        let open = self.model.quick_add_completion();
        open.map(|open| open.rows.iter().map(|row| row.label.as_str()).collect())
            .unwrap_or_default()
    }

    fn text(&self) -> &str {
        self.model.quick_add_title_value()
    }

    /// Save with `Enter` and take the new task.
    fn saved(mut self) -> Task {
        assert_eq!(self.key(KeyCode::Enter), IntentOutcome::Persist);
        self.domain.tasks().last().expect("task").as_ref().clone()
    }

    fn screen(&self, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        terminal
            .draw(|frame| {
                draw_board(frame, &self.model);
            })
            .expect("draw");
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }
}

struct TempRepo {
    root: PathBuf,
}

impl TempRepo {
    fn new(label: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        static BUILT: OnceLock<Fixture> = OnceLock::new();
        let fixture = BUILT.get_or_init(|| {
            Fixture::build(|root, git| {
                git.run(root, &["init", "-q", "-b", "main"]);
                git.run(root, &["commit", "-q", "--allow-empty", "-m", "first"]);
                git.run(root, &["branch", "release"]);
            })
        });
        let root = std::env::temp_dir().join(format!(
            "tsk-quick-add-{label}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fixture.write_to(&root);
        Self { root }
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn each_token_lists_the_names_the_board_knows() {
    for (typed, expected) in [
        ("Fix !a c", vec!["claude", "codex"]),
        ("Fix !a ", vec!["claude", "codex", "you", "dana"]),
        ("Fix !p a", vec!["atlas", "borealis"]),
        ("Fix !p bor", vec!["borealis"]),
        ("Fix !t ", vec!["auth"]),
        ("Fix !w ", vec!["T2 Ship notes", "T1 Fix login"]),
        ("Fix !w login", vec!["T1 Fix login"]),
        // Nothing to complete.
        ("Fix !p atlas", vec![]),
        ("Fix !d ", vec![]),
        ("Fix !t #urgent", vec![]),
        // Bare punctuation and one-sign words never open the list.
        ("Fix @c", vec![]),
        ("Fix #a", vec![]),
        ("Fix +atl", vec![]),
        ("Fix =main", vec![]),
        ("Fix >T1", vec![]),
        ("Fix #12", vec![]),
        ("a > ", vec![]),
        ("mail me@c", vec![]),
    ] {
        assert_eq!(Line::open().typed(typed).labels(), expected, "{typed:?}");
    }
    let tokens = Line::open().typed("Fix !");
    assert_eq!(
        tokens.labels(),
        [
            "!p project",
            "!t thread",
            "!a assignee",
            "!b base branch",
            "!w runs after a task",
            "!d due day, 2026-11-30",
        ]
    );
}

#[test]
fn literal_prose_and_sign_words_stay_untouched_in_the_title() {
    for title in [
        "Fix @claude #auth +atlas =main >T2",
        "Fix #123 and #later",
        "Compare @claude and @codex",
        "Ask @someone about c++ and a >= b and a => b",
        "Latency >5 for +1 user",
        "x = y > z + 1 # 2 @ 3",
    ] {
        let task = Line::open().typed(title).saved();
        assert_eq!(task.title, title, "{title}");
        assert_eq!(task.assignee, None, "{title}");
        assert_eq!(task.thread, None, "{title}");
        assert_eq!(task.base, None, "{title}");
        assert!(task.after.is_empty(), "{title}");
        assert_eq!(task.scope, TaskScope::Global, "{title}");
    }
    // Existing bare-token semantics: `!t #urgent` leaves `#urgent` in the title.
    let task = Line::open().typed("ship !t #urgent").saved();
    assert_eq!(task.title, "ship #urgent");
    assert_eq!(task.thread, None);
}

#[test]
fn tab_picks_the_name_and_only_opens_the_details_without_a_list() {
    let mut line = Line::open().typed("Fix !p atl");
    line.key(KeyCode::Tab);
    assert_eq!(line.text(), "Fix !p atlas ");
    assert_eq!(line.model.input_mode(), BoardInputMode::QuickAdd);
    line.key(KeyCode::Tab);
    assert_ne!(line.model.input_mode(), BoardInputMode::QuickAdd);

    // A token from the `!` list opens the list of its names.
    let mut line = Line::open().typed("Fix !");
    line.key(KeyCode::Tab);
    assert_eq!(line.text(), "Fix !p ");
    assert_eq!(line.labels(), ["atlas", "borealis"]);
}

#[test]
fn enter_and_shift_enter_always_save_as_typed_even_after_moving_in_the_list() {
    let task = Line::open().typed("Fix !a c").saved();
    assert_eq!(task.assignee.as_deref(), Some("c"));

    // Arrow navigation moves the highlight for Tab, never hijacking Enter.
    let mut line = Line::open().typed("Fix !a c");
    line.key(KeyCode::Down);
    assert_eq!(line.model.quick_add_completion().expect("list").selected, 1);
    let task = line.saved();
    assert_eq!(task.assignee.as_deref(), Some("c"));

    // shift+Enter saves unconditionally too.
    let mut line = Line::open().typed("Fix !a c");
    line.key(KeyCode::Down);
    assert_eq!(
        line.apply(BoardIntent::QuickAddSaveNext),
        IntentOutcome::Persist
    );
    let task = line.domain.tasks().last().expect("task");
    assert_eq!(task.assignee.as_deref(), Some("c"));
}

#[test]
fn esc_closes_the_list_first_and_erasing_re_enables_completion() {
    let mut line = Line::open().typed("Fix !a c");
    line.key(KeyCode::Esc);
    assert!(line.labels().is_empty() && line.model.quick_add_open());
    // While typing on the same dismissed word, the list stays closed and Tab expands.
    line.key(KeyCode::Char('l'));
    assert!(line.labels().is_empty());
    // Erasing the dismissed word back to empty clears the dismissal so retyping opens the list.
    line.key(KeyCode::Backspace);
    line.key(KeyCode::Backspace);
    assert_eq!(line.labels(), ["claude", "codex", "you", "dana"]);
    line.key(KeyCode::Char('c'));
    assert_eq!(line.labels(), ["claude", "codex"]);

    // Second Esc discards quick-add.
    line.key(KeyCode::Esc);
    assert!(line.model.quick_add_open());
    line.key(KeyCode::Esc);
    assert!(!line.model.quick_add_open());
}

#[test]
fn a_project_with_a_title_of_several_words_goes_in_by_its_folder() {
    let mut line = Line::open();
    line.key(KeyCode::Esc);
    line.domain
        .set_project_title(ATLAS, "World Map")
        .expect("title");
    line.model.sync_from_domain(&line.domain);
    line.apply(BoardIntent::OpenCapture);
    let mut line = line.typed("Fix !p world");
    assert_eq!(line.labels(), ["World Map"]);
    line.key(KeyCode::Tab);
    assert_eq!(line.text(), "Fix !p atlas ");
    assert_eq!(
        line.saved().scope,
        TaskScope::Project { path: ATLAS.into() }
    );
}

#[test]
fn neutral_and_remote_projects_never_insert_raw_keys_or_uuids() {
    let mut line = Line::open();
    line.key(KeyCode::Esc);
    let neutral_multi = neutral_project_key(Uuid::from_u128(0xdead_beef));
    let neutral_one = neutral_project_key(Uuid::from_u128(0xcafe_babe));
    let vps = EnvId::parse("vps-1").expect("env");
    line.domain.register_environment(&vps, "vps").expect("env");
    let remote = remote_project_key(&vps, "/srv/unique-remote").expect("remote key");
    for path in [&neutral_multi, &neutral_one, &remote] {
        line.domain
            .create(
                "Seed",
                None,
                TaskScope::Project { path: path.clone() },
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("task");
    }
    line.domain
        .set_project_title(&neutral_multi, "Two Words")
        .expect("title");
    line.domain
        .set_project_title(&neutral_one, "Orbit")
        .expect("title");
    line.model.sync_from_domain(&line.domain);
    line.apply(BoardIntent::OpenCapture);

    let all = line.typed("Fix !p ");
    let labels = all.labels();
    assert!(labels.contains(&"Orbit"), "{labels:?}");
    assert!(labels.contains(&"unique-remote"), "{labels:?}");
    assert!(
        !labels.contains(&"Two Words"),
        "multi-word neutral key must not offer raw UUID: {labels:?}"
    );
    let open = all.model.quick_add_completion().expect("list");
    for row in &open.rows {
        assert!(
            !row.label.contains("tsk-proj://")
                && !row.detail.contains("tsk-proj://")
                && !row.detail.contains("00000000-"),
            "raw neutral key leaked: {row:?}"
        );
    }
}

#[test]
fn paired_device_hides_base_token_and_offers_no_branches() {
    let repo = TempRepo::new("elsewhere");
    let path = repo.root.to_string_lossy().into_owned();
    let mut line = Line::open();
    line.key(KeyCode::Esc);
    line.domain
        .create(
            "Seed",
            None,
            TaskScope::Project { path: path.clone() },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("task");
    line.model.sync_from_domain(&line.domain);

    with_projects_elsewhere(true, || {
        line.apply(BoardIntent::OpenCapture);
        let tokens = line.typed("Fix !");
        assert!(
            !tokens.labels().iter().any(|label| label.starts_with("!b")),
            "!b must be hidden when projects_elsewhere() is true: {:?}",
            tokens.labels()
        );
    });

    with_projects_elsewhere(true, || {
        let mut line = Line::open();
        line.key(KeyCode::Esc);
        line.domain
            .create(
                "Seed",
                None,
                TaskScope::Project { path: path.clone() },
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("task");
        line.model.sync_from_domain(&line.domain);
        line.apply(BoardIntent::OpenCapture);
        let line = line.typed(&format!("Fix !p {path} !b "));
        assert!(
            line.labels().is_empty(),
            "branches must stay empty when projects_elsewhere() is true"
        );
    });
}

#[test]
fn active_scope_from_project_token_ranks_threads_and_after_tasks_first() {
    let mut line = Line::open();
    line.key(KeyCode::Esc);
    line.domain
        .create(
            "Borealis work",
            None,
            TaskScope::Project {
                path: BOREALIS.into(),
            },
            ProvenanceOrigin::Manual,
            Some("zebra".into()),
        )
        .expect("task");
    line.domain.assign_numbers_for_persistence();
    line.model.sync_from_domain(&line.domain);

    // Default scope is desk, so `!p borealis` must put borealis's thread (`zebra`) and
    // tasks (`T3`, `T2`) ahead of atlas's (`auth`, `T1`) despite alphabetical/number order.
    line.apply(BoardIntent::OpenCapture);
    let threads = line.typed("Fix !p borealis !t ");
    assert_eq!(threads.labels(), ["zebra", "auth"]);

    let mut line2 = Line::open();
    line2.key(KeyCode::Esc);
    line2
        .domain
        .create(
            "Borealis work",
            None,
            TaskScope::Project {
                path: BOREALIS.into(),
            },
            ProvenanceOrigin::Manual,
            Some("zebra".into()),
        )
        .expect("task");
    line2.domain.assign_numbers_for_persistence();
    line2.model.sync_from_domain(&line2.domain);
    line2.apply(BoardIntent::OpenCapture);
    let after = line2.typed("Fix !p atlas !w ");
    assert_eq!(
        after.labels(),
        ["T1 Fix login", "T3 Borealis work", "T2 Ship notes"]
    );
}

#[test]
fn sync_from_domain_refreshes_open_list_without_a_keystroke_and_keeps_selection() {
    let mut line = Line::open().typed("Fix !a ");
    // Select `codex` (index 1).
    line.key(KeyCode::Down);
    assert_eq!(line.labels()[1], "codex");
    assert_eq!(line.model.quick_add_completion().expect("list").selected, 1);

    // A new person arrives on the board while the list is open.
    let id = line
        .domain
        .create(
            "Arrived",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("task");
    line.domain
        .assign(id, Some(Assignee::person("zara")))
        .expect("assign");
    line.model.sync_from_domain(&line.domain);

    // Without any keystroke, `zara` is in the open list and `codex` stays highlighted.
    assert!(line.labels().contains(&"zara"), "{:?}", line.labels());
    let open = line.model.quick_add_completion().expect("list");
    assert_eq!(open.rows[open.selected].label, "codex");
}

#[test]
fn picking_in_the_middle_of_a_line_keeps_what_follows() {
    let mut line = Line::open().typed("Fix !a  now");
    for _ in 0..4 {
        line.key(KeyCode::Left);
    }
    let mut line = line.typed("cod");
    line.key(KeyCode::Tab);
    assert_eq!(line.text(), "Fix !a codex now");
    assert_eq!(line.typed("right ").text(), "Fix !a codex right now");
}

#[test]
fn the_list_sits_right_above_its_word_and_fits_every_size() {
    let line = Line::open().typed("Fix !a c");
    for (width, height) in [(140, 40), (80, 24), (41, 12)] {
        let rows = line.screen(width, height);
        let input = rows
            .iter()
            .position(|row| row.contains("▎ Fix !a c"))
            .expect("input row");
        let column = |row: &str, text: &str| row.find(text).map(|at| row[..at].chars().count());
        let word = column(&rows[input], "!a c").map(|at| at + 3);
        assert!(rows[input - 1].contains("add to"), "{rows:#?}");
        assert_eq!(column(&rows[input - 2], "└"), word, "{rows:#?}");
        assert!(rows[input - 3].contains("codex"), "{rows:#?}");
        assert!(rows[input - 4].contains("▸ claude"), "{rows:#?}");
        assert!(
            rows[input..].iter().any(|row| row.contains("tab complete")),
            "{rows:#?}"
        );
    }
    // A word at the right edge moves the list left instead of cutting it.
    let line = Line::open().typed("A title that is about as wide as !a c");
    let rows = line.screen(44, 14);
    assert!(
        rows.iter().any(|row| row.contains("▸ claude  agent ")),
        "{rows:#?}"
    );
}

#[test]
fn long_suggestions_wrap_instead_of_truncating_and_wrapped_titles_keep_destination() {
    let mut line = Line::open();
    line.key(KeyCode::Esc);
    let tail_marker = "TAILMARKER99";
    let long_title =
        format!("Refactor authentication middleware across every gateway and verify {tail_marker}");
    line.domain
        .create(
            &long_title,
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("task");
    line.domain.assign_numbers_for_persistence();
    line.model.sync_from_domain(&line.domain);
    line.apply(BoardIntent::OpenCapture);

    // Narrow width forces wrapping: the full tail marker must paint without truncation.
    let line = line.typed("Fix !w ");
    let rows = line.screen(44, 24);
    let joined = rows.join("\n");
    assert!(
        joined.contains(tail_marker),
        "long suggestion must wrap rather than truncate:\n{joined}"
    );
    // Every wrapped screen row of suggestion 0 is clickable.
    let hits = board_hit_map(Rect::new(0, 0, 44, 24), &line.model);
    let sug0_hits: Vec<_> = hits
        .regions
        .iter()
        .filter(|hit| hit.target == QueueHitTarget::QuickAddSuggestion(0))
        .collect();
    assert!(
        sug0_hits.len() >= 2,
        "wrapped suggestion must register hits on every wrapped row: {sug0_hits:?}"
    );

    // A wrapped quick-add title still keeps its `add to ...` destination row visible.
    let long_input = "word ".repeat(22);
    let wrapped = Line::open().typed(&format!("{long_input}!p atlas !a c"));
    let rows = wrapped.screen(60, 24);
    let joined = rows.join("\n");
    assert!(
        joined.contains("add to atlas"),
        "wrapped quick-add draft must keep destination visible:\n{joined}"
    );
    assert!(
        joined.contains("▸ claude"),
        "completion popup must still paint above wrapped destination:\n{joined}"
    );
}

#[test]
fn a_list_longer_than_its_rows_scrolls_and_counts() {
    let mut line = Line::open();
    line.key(KeyCode::Esc);
    for number in 10..30 {
        let path = format!("/repos/project-{number}");
        line.domain
            .create(
                "Task",
                None,
                TaskScope::Project { path },
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("task");
    }
    line.model.sync_from_domain(&line.domain);
    line.apply(BoardIntent::OpenCapture);
    let mut line = line.typed("Fix !p project");
    let shown = |line: &Line| {
        let rows = line.screen(80, 24);
        let names = rows.iter().filter(|row| row.contains("project-")).count();
        (names, rows.join("\n"))
    };
    let (names, screen) = shown(&line);
    assert_eq!(names, 8, "{screen}");
    assert!(screen.contains(" 1/20 ┘"), "{screen}");
    for _ in 0..11 {
        line.key(KeyCode::Down);
    }
    let (names, screen) = shown(&line);
    assert_eq!(names, 8, "{screen}");
    assert!(screen.contains(" 12/20 ┘"), "{screen}");
    let picked = &line.model.quick_add_completion().expect("list").rows[11].label;
    assert!(screen.contains(&format!("▸ {picked}")), "{screen}");
    // A list that fits has no count.
    let (_, screen) = shown(&line.typed("-11"));
    assert!(!screen.contains('/'), "{screen}");
}

#[test]
fn a_click_on_a_name_picks_it_and_every_footer_verb_hit_has_an_intent() {
    let mut line = Line::open().typed("Fix !a c");
    let area = Rect::new(0, 0, 80, 24);
    let hits = board_hit_map(area, &line.model);

    // Every Verb hit emitted on the completion footer maps to a real intent (no inert `↑↓` verb).
    let verb_hits: Vec<_> = hits
        .regions
        .iter()
        .filter(|hit| matches!(hit.target, QueueHitTarget::Verb(_)))
        .collect();
    assert_eq!(verb_hits.len(), 3, "tab, enter, esc: {verb_hits:?}");
    for hit in verb_hits {
        let mapped = map_board_mouse(&line.model, &hits, left_click(hit.area.x, hit.area.y));
        assert!(
            mapped.is_some(),
            "footer verb hit must be actionable: {hit:?}"
        );
    }
    // Clicking the `↑↓ move` hint hits ModalChrome and keeps the draft open.
    let arrow_hint = hits
        .regions
        .iter()
        .find(|hit| hit.target == QueueHitTarget::ModalChrome && hit.area.y == 23)
        .expect("↑↓ hint registered as inert ModalChrome");
    assert_eq!(
        map_board_mouse(
            &line.model,
            &hits,
            left_click(arrow_hint.area.x, arrow_hint.area.y)
        ),
        None
    );

    let row = hits
        .regions
        .iter()
        .find(|hit| hit.target == QueueHitTarget::QuickAddSuggestion(1))
        .expect("a row to click")
        .area;
    let intent = map_board_mouse(&line.model, &hits, left_click(row.x + 2, row.y));
    assert_eq!(intent, Some(BoardIntent::QuickAddCompleteAt(1)));
    line.apply(intent.expect("intent"));
    assert_eq!(line.text(), "Fix !a codex ");
}

#[test]
fn branches_of_the_named_project_complete_from_disk_cache() {
    let repo = TempRepo::new("branches");
    let typed = format!("Fix !p {} !b ", repo.root.display());
    let mut line = Line::open().typed(&typed);
    assert_eq!(line.labels(), ["main", "release"]);
    line = line.typed("rel");
    line.key(KeyCode::Tab);
    let task = line.saved();
    assert_eq!(
        (task.title.as_str(), task.base.as_deref()),
        ("Fix", Some("release"))
    );
}

#[test]
fn a_name_typed_in_full_closes_the_list_so_tab_opens_details() {
    let mut line = Line::open();
    line.key(KeyCode::Esc);
    for number in 3..=12 {
        let scope = TaskScope::Global;
        let title = format!("Task {number}");
        line.domain
            .create(&title, None, scope, ProvenanceOrigin::Manual, None)
            .expect("task");
    }
    line.domain.assign_numbers_for_persistence();
    line.model.sync_from_domain(&line.domain);
    for typed in ["Fix !w T1", "Fix !w 1"] {
        line.apply(BoardIntent::OpenCapture);
        line = line.typed(typed);
        assert!(line.labels().is_empty(), "{typed}: {:?}", line.labels());
        line.key(KeyCode::Esc);
    }
}

#[test]
fn a_titled_project_goes_by_its_folder_too() {
    let mut line = Line::open();
    line.key(KeyCode::Esc);
    line.domain.set_project_title(ATLAS, "Maps").expect("title");
    line.model.sync_from_domain(&line.domain);
    for typed in ["Fix !p atla", "Fix !p map"] {
        line.apply(BoardIntent::OpenCapture);
        line = line.typed(typed);
        assert_eq!(line.labels(), ["Maps"], "{typed}");
        line.key(KeyCode::Tab);
        assert_eq!(line.key(KeyCode::Enter), IntentOutcome::Persist);
        let task = line.domain.tasks().last().expect("task");
        assert_eq!(task.title, "Fix", "{typed}");
        assert_eq!(task.scope, TaskScope::Project { path: ATLAS.into() });
        line.model.sync_from_domain(&line.domain);
    }
}

#[test]
fn your_own_configured_name_is_you() {
    tsk_tui::domain::with_owner_name(Some("sam".into()), || {
        let mut line = Line::open().typed("Buy milk !a sa");
        assert_eq!(line.labels(), ["sam"]);
        line.key(KeyCode::Tab);
        let task = line.saved();
        assert_eq!(task.title, "Buy milk");
        assert_eq!(task.assignee.as_deref(), Some("you"));
    });
}

#[test]
fn pasted_text_with_signs_stays_literal() {
    let mut line = Line::open();
    let paste = map_edit_paste(BoardInputMode::QuickAdd, "cc @claude #auth +atlas").expect("paste");
    line.apply(paste);
    assert!(line.labels().is_empty());
    assert_eq!(line.saved().title, "cc @claude #auth +atlas");
}

#[test]
fn a_click_outside_discards_the_draft_with_or_without_a_list() {
    for typed in ["Fix it", "Fix !a c"] {
        let mut line = Line::open().typed(typed);
        let hits = board_hit_map(Rect::new(0, 0, 80, 24), &line.model);
        let intent = map_board_mouse(&line.model, &hits, left_click(70, 12)).expect("intent");
        line.apply(intent);
        assert!(!line.model.quick_add_open(), "{typed}");
    }
}

#[test]
fn a_refused_save_says_why_under_the_open_list() {
    let mut line = Line::open().typed("Fix !p atl");
    line.key(KeyCode::Enter);
    let screen = line.screen(80, 24).join("\n");
    assert!(screen.contains("▸ atlas"), "{screen}");
    assert!(
        screen.contains("project atl is not on the board"),
        "{screen}"
    );
}

/// An emoji with a variation selector is wider as a whole than its characters are one by one.
#[test]
fn a_long_title_with_emoji_wraps_cleanly_at_every_width() {
    let mut line = Line::open();
    line.key(KeyCode::Esc);
    let title = "⚠️ ⚠️ careful ⚠️ with this ⚠️ long title ⚠️ ".repeat(2);
    line.domain
        .create(
            &title,
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("task");
    line.domain.assign_numbers_for_persistence();
    line.model.sync_from_domain(&line.domain);
    line.apply(BoardIntent::OpenCapture);
    let line = line.typed("Fix !w ");
    for width in 40..120 {
        let rows = line.screen(width, 24);
        let joined = rows.join("\n");
        assert!(
            joined.contains("▸ T3") && joined.contains("careful"),
            "width {width}: emoji suggestion must render cleanly:\n{joined}"
        );
    }
}

#[test]
fn a_click_on_the_list_counts_over_the_other_column_of_a_wide_board() {
    let mut line = Line::open();
    line.key(KeyCode::Esc);
    let area = Rect::new(0, 0, 160, 40);
    line.model.set_frame_wide(true);
    line.apply(BoardIntent::StageRight);
    line.apply(BoardIntent::OpenCapture);
    let filler =
        "a title that reaches over the middle of a very wide board, as some titles do, yes";
    let line = line.typed(&format!("{filler} !a c"));
    let hits = board_hit_map(area, &line.model);
    let row = hits
        .regions
        .iter()
        .find(|hit| hit.target == QueueHitTarget::QuickAddSuggestion(1))
        .expect("a row to click")
        .area;
    let click = left_click(row.x + 2, row.y);
    assert!(press_on_focused_surface(
        &line.model,
        &hits,
        area,
        Position::new(click.column, click.row)
    ));
    assert_eq!(
        map_responsive_board_mouse(&line.model, &hits, area, click),
        Some(BoardIntent::QuickAddCompleteAt(1))
    );
}
