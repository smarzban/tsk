//! The list of names over the quick-add line, and the one-sign forms of its tokens.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui_core::backend::TestBackend;
use ratatui_core::layout::Rect;
use ratatui_core::terminal::Terminal;
use tsk_tui::agents::ConfigDocument;
use tsk_tui::context::InvocationSnapshot;
use tsk_tui::domain::{Assignee, DomainState, ProvenanceOrigin, Task, TaskScope};
use tsk_tui::ui::board::{
    apply_intent, board_hit_map, draw_board, BoardInputMode, BoardModel, IntentOutcome,
};
use tsk_tui::ui::input::{map_edit_paste, map_key, BoardIntent};
use tsk_tui::ui::mouse::{
    left_click, map_board_mouse, map_responsive_board_mouse, press_on_focused_surface,
};
use tsk_tui::ui::render::QueueHitTarget;

const ATLAS: &str = "/repos/atlas";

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
        add(
            "Ship notes",
            "/repos/borealis",
            None,
            Some(Assignee::person("dana")),
        );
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

#[test]
fn each_token_and_its_sign_list_the_names_the_board_knows() {
    for (typed, expected) in [
        ("Fix !a c", vec!["claude", "codex"]),
        ("Fix @c", vec!["claude", "codex", "c"]),
        ("Fix !p a", vec!["atlas", "borealis"]),
        ("Fix +bor", vec!["borealis"]),
        ("Fix !t ", vec!["auth"]),
        ("Fix #", vec!["auth"]),
        ("Fix !w ", vec!["T2 Ship notes", "T1 Fix login"]),
        ("Fix >login", vec!["T1 Fix login"]),
        ("Fix @", vec!["claude", "codex", "you", "dana"]),
        // Nothing to complete.
        ("Fix !p atlas", vec![]),
        ("Fix !d ", vec![]),
        ("Fix #12", vec![]),
        ("a > ", vec![]),
        ("mail me@c", vec![]),
    ] {
        assert_eq!(Line::open().typed(typed).labels(), expected, "{typed:?}");
    }
    let tokens = Line::open().typed("Fix !");
    assert_eq!(tokens.labels().first(), Some(&"!p project"));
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
fn enter_saves_as_typed_until_the_list_is_entered() {
    let task = Line::open().typed("Fix !a c").saved();
    assert_eq!(task.assignee.as_deref(), Some("c"));

    let mut line = Line::open().typed("Fix !a c");
    line.key(KeyCode::Down);
    line.key(KeyCode::Down);
    assert_eq!(line.key(KeyCode::Enter), IntentOutcome::None);
    assert_eq!(line.text(), "Fix !a codex ");
    assert_eq!(line.saved().assignee.as_deref(), Some("codex"));
}

#[test]
fn signs_of_known_names_are_tokens_and_leave_the_title() {
    let task = Line::open()
        .typed("Fix @Claude the +atlas #auth form >T2")
        .saved();
    assert_eq!(task.title, "Fix the form");
    assert_eq!(task.agent_assignee(), Some("claude"));
    assert_eq!(task.thread.as_deref(), Some("auth"));
    assert_eq!(task.after, [2]);
    assert_eq!(task.scope, TaskScope::Project { path: ATLAS.into() });
    let task = Line::open().typed("Mine @me").saved();
    assert_eq!(task.assignee.as_deref(), Some("you"));
    let task = Line::open().typed("Both !a @claude").saved();
    assert_eq!(
        (task.title.as_str(), task.agent_assignee()),
        ("Both", Some("claude"))
    );
}

#[test]
fn any_other_word_with_a_sign_stays_in_the_title() {
    for title in [
        "Fix #123 and #later",
        "Ask @someone about c++ and a >= b",
        "Latency >5 for +1 user",
        "x = y > z + 1 # 2 @ 3",
    ] {
        let task = Line::open().typed(title).saved();
        assert_eq!(task.title, title);
        assert_eq!((task.assignee, task.thread), (None, None), "{title}");
    }
}

#[test]
fn a_new_name_counts_once_it_is_picked() {
    let mut line = Line::open().typed("Fix #later");
    assert_eq!(line.labels(), ["later"]);
    line.key(KeyCode::Tab);
    let task = line.saved();
    assert_eq!(
        (task.title.as_str(), task.thread.as_deref()),
        ("Fix", Some("later"))
    );
}

#[test]
fn esc_closes_the_list_first_and_keeps_the_word_as_text() {
    let mut line = Line::open().typed("Ask @claude");
    line.key(KeyCode::Esc);
    assert!(line.labels().is_empty() && line.model.quick_add_open());
    let task = line.typed(" about it").saved();
    assert_eq!(
        (task.title.as_str(), task.assignee),
        ("Ask @claude about it", None)
    );

    let mut line = Line::open().typed("Fix !a c");
    line.key(KeyCode::Esc);
    assert!(line.model.quick_add_open());
    line.key(KeyCode::Esc);
    assert!(!line.model.quick_add_open());
}

#[test]
fn pasted_signs_stay_text() {
    let mut line = Line::open();
    let paste = map_edit_paste(BoardInputMode::QuickAdd, "cc @claude #auth").expect("paste");
    line.apply(paste);
    assert!(line.labels().is_empty());
    assert_eq!(line.saved().title, "cc @claude #auth");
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
    let mut line = line.typed("Fix +world");
    assert_eq!(line.labels(), ["World Map"]);
    line.key(KeyCode::Tab);
    assert_eq!(line.text(), "Fix +atlas ");
    assert_eq!(
        line.saved().scope,
        TaskScope::Project { path: ATLAS.into() }
    );
}

#[test]
fn picking_in_the_middle_of_a_line_keeps_what_follows() {
    let mut line = Line::open().typed("Fix  now");
    for _ in 0..4 {
        line.key(KeyCode::Left);
    }
    let mut line = line.typed("@cod");
    line.key(KeyCode::Tab);
    assert_eq!(line.text(), "Fix @codex now");
    assert_eq!(line.typed("right ").text(), "Fix @codex right now");
}

#[test]
fn the_list_sits_right_above_its_word_and_fits_every_size() {
    let line = Line::open().typed("Fix @c");
    for (width, height) in [(140, 40), (80, 24), (41, 12)] {
        let rows = line.screen(width, height);
        let input = rows
            .iter()
            .position(|row| row.contains("▎ Fix @c"))
            .expect("input row");
        let column = |row: &str, text: &str| row.find(text).map(|at| row[..at].chars().count());
        let word = column(&rows[input], "@c");
        assert!(rows[input - 1].contains("add to"), "{rows:#?}");
        assert_eq!(column(&rows[input - 2], "└"), word, "{rows:#?}");
        assert!(rows[input - 4].contains("codex"), "{rows:#?}");
        assert!(rows[input - 5].contains("▸ claude"), "{rows:#?}");
        assert!(
            rows[input..].iter().any(|row| row.contains("tab complete")),
            "{rows:#?}"
        );
    }
    // A word at the right edge moves the list left instead of cutting it.
    let line = Line::open().typed("A title that is about as wide as this @c");
    let rows = line.screen(44, 14);
    assert!(
        rows.iter().any(|row| row.contains("▸ claude  agent ")),
        "{rows:#?}"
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
    let mut line = line.typed("Fix +project");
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
fn a_click_on_a_name_picks_it() {
    let mut line = Line::open().typed("Fix @c");
    let area = Rect::new(0, 0, 80, 24);
    let hits = board_hit_map(area, &line.model);
    let row = hits
        .regions
        .iter()
        .find(|hit| hit.target == QueueHitTarget::QuickAddSuggestion(1))
        .expect("a row to click")
        .area;
    let intent = map_board_mouse(&line.model, &hits, left_click(row.x + 2, row.y));
    assert_eq!(intent, Some(BoardIntent::QuickAddCompleteAt(1)));
    line.apply(intent.expect("intent"));
    assert_eq!(line.text(), "Fix @codex ");
}

#[test]
fn branches_of_the_named_project_complete() {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let repo: PathBuf = std::env::temp_dir().join(format!(
        "tsk-quick-add-names-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&repo).expect("mkdir");
    let git = |args: &[&str]| {
        let run = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.email=t@t", "-c", "user.name=t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .expect("git");
        assert!(run.status.success(), "{run:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "first"]);
    git(&["branch", "release"]);
    let typed = format!("Fix !p {} =", repo.display());
    let mut line = Line::open().typed(&typed);
    assert_eq!(line.labels(), ["main", "release"]);
    line = line.typed("rel");
    line.key(KeyCode::Tab);
    let task = line.saved();
    std::fs::remove_dir_all(&repo).expect("remove");
    assert_eq!(
        (task.title.as_str(), task.base.as_deref()),
        ("Fix", Some("release"))
    );
}

/// `=dev` means a branch of the project the line names by then, wherever the words stand.
#[test]
fn a_branch_follows_the_project_of_the_line() {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let repo: PathBuf = std::env::temp_dir().join(format!(
        "tsk-quick-add-place-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&repo).expect("mkdir");
    let git = |args: &[&str]| {
        let run = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.email=t@t", "-c", "user.name=t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .expect("git");
        assert!(run.status.success(), "{run:?}");
    };
    git(&["init", "-q", "-b", "dev"]);
    git(&["commit", "-q", "--allow-empty", "-m", "first"]);
    let folder = repo
        .file_name()
        .expect("name")
        .to_string_lossy()
        .into_owned();
    let mut line = Line::open();
    line.key(KeyCode::Esc);
    let path = repo.to_string_lossy().into_owned();
    line.domain
        .create(
            "Seed",
            None,
            TaskScope::Project { path },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("task");
    line.model.sync_from_domain(&line.domain);
    line.apply(BoardIntent::OpenCapture);

    // The project comes after its branch.
    let mut line = line.typed(&format!("Fix =dev +{folder} "));
    let screen = line.screen(140, 24).join("\n");
    assert!(screen.contains(" · =dev · +"), "{screen}");
    // Without the project it is text again, and the task goes to the desk.
    for _ in 0..folder.chars().count() + 2 {
        line.key(KeyCode::Backspace);
    }
    let screen = line.screen(140, 24).join("\n");
    assert!(screen.contains(" add to desk "), "{screen}");
    let task = line.saved();
    std::fs::remove_dir_all(&repo).expect("remove");
    assert_eq!((task.title.as_str(), task.base), ("Fix =dev", None));
}

#[test]
fn a_name_typed_in_full_comes_before_longer_ones() {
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
    // Complete as typed: `Tab` opens the details.
    for typed in ["Fix !w T1", "Fix !w 1"] {
        line.apply(BoardIntent::OpenCapture);
        line = line.typed(typed);
        assert!(line.labels().is_empty(), "{typed}: {:?}", line.labels());
        line.key(KeyCode::Esc);
    }
    line.apply(BoardIntent::OpenCapture);
    let mut line = line.typed("Fix >T1");
    line.key(KeyCode::Tab);
    assert_eq!(line.text(), "Fix >T1 ");
    assert_eq!(line.saved().after, [1]);
}

#[test]
fn a_new_name_is_offered_below_the_ones_that_hold_it() {
    let mut line = Line::open().typed("Fix #aut");
    assert_eq!(line.labels(), ["auth", "aut"]);
    line.key(KeyCode::Down);
    line.key(KeyCode::Tab);
    assert_eq!(line.saved().thread.as_deref(), Some("aut"));
}

#[test]
fn a_titled_project_goes_by_its_folder_too() {
    let mut line = Line::open();
    line.key(KeyCode::Esc);
    line.domain.set_project_title(ATLAS, "Maps").expect("title");
    line.model.sync_from_domain(&line.domain);
    for typed in ["Fix +atlas", "Fix +maps"] {
        line.apply(BoardIntent::OpenCapture);
        line = line.typed(typed);
        assert_eq!(line.labels(), ["Maps"], "{typed}");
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
        let line = Line::open().typed("Buy milk @sa");
        assert_eq!(line.labels(), ["sam", "sa"]);
        let task = line.typed("m").saved();
        assert_eq!(task.title, "Buy milk");
        assert_eq!(task.assignee.as_deref(), Some("you"));
    });
}

#[test]
fn a_paste_leaves_the_signs_that_were_typed() {
    let mut line = Line::open().typed("Fix #auth ");
    line.apply(BoardIntent::QuickAddInsertText("see #auth @claude".into()));
    let task = line.saved();
    assert_eq!(task.thread.as_deref(), Some("auth"));
    assert_eq!(
        (task.title.as_str(), task.assignee),
        ("Fix see @claude", None)
    );

    // Once the pasted word is gone, it can be typed.
    let mut line = Line::open().typed("Fix ");
    line.apply(BoardIntent::QuickAddInsertText("@claude".into()));
    for _ in 0..7 {
        line.key(KeyCode::Backspace);
    }
    assert_eq!(
        line.typed("@claude").saved().agent_assignee(),
        Some("claude")
    );
}

#[test]
fn a_word_whose_list_was_closed_stays_text_while_it_grows() {
    let mut line = Line::open().typed("Ask @cl");
    line.key(KeyCode::Esc);
    let task = line.typed("aude about it").saved();
    assert_eq!(task.title, "Ask @claude about it");
    assert_eq!(task.assignee, None);
}

#[test]
fn a_click_outside_discards_the_draft_with_or_without_a_list() {
    for typed in ["Fix it", "Fix @claude"] {
        let mut line = Line::open().typed(typed);
        let hits = board_hit_map(Rect::new(0, 0, 80, 24), &line.model);
        let intent = map_board_mouse(&line.model, &hits, left_click(70, 12)).expect("intent");
        line.apply(intent);
        assert!(!line.model.quick_add_open(), "{typed}");
    }
}

#[test]
fn shift_enter_takes_the_marked_name_too() {
    let mut line = Line::open().typed("Fix !a c");
    line.key(KeyCode::Down);
    assert_eq!(
        line.apply(BoardIntent::QuickAddSaveNext),
        IntentOutcome::None
    );
    assert_eq!(line.text(), "Fix !a codex ");
}

#[test]
fn names_that_arrive_while_the_line_is_open_count() {
    let mut line = Line::open().typed("Fix >T1");
    line.domain
        .create(
            "New",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("task");
    line.domain.assign_numbers_for_persistence();
    line.model.sync_from_domain(&line.domain);
    line.key(KeyCode::Backspace);
    assert_eq!(line.typed("3").saved().after, [3]);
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
fn a_long_title_with_emoji_paints_at_every_width() {
    let mut line = Line::open();
    line.key(KeyCode::Esc);
    let title = "⚠️ ⚠️ careful ⚠️ with this ⚠️ long title ⚠️ ".repeat(4);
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
    let line = line.typed("Fix >");
    for width in 40..120 {
        line.screen(width, 24);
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
    let line = line.typed(&format!("{filler} @c"));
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
        ratatui_core::layout::Position::new(click.column, click.row)
    ));
    assert_eq!(
        map_responsive_board_mouse(&line.model, &hits, area, click),
        Some(BoardIntent::QuickAddCompleteAt(1))
    );
}
