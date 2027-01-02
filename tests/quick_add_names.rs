//! The list of names over the quick-add line for `!` title tokens (`!p`, `!t`, `!a`, `!b`, `!c`,
//! `!w`, `!e`, and a lone `!`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui_core::backend::TestBackend;
use ratatui_core::layout::{Position, Rect};
use ratatui_core::terminal::Terminal;
use tsk_tui::agents::ConfigDocument;
use tsk_tui::context::InvocationSnapshot;
use tsk_tui::domain::{
    Assignee, CheckoutMode, DomainState, EnvId, ProvenanceOrigin, Task, TaskScope,
};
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

    fn with_mixed_case(label: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        static BUILT: OnceLock<Fixture> = OnceLock::new();
        let fixture = BUILT.get_or_init(|| {
            Fixture::build(|root, git| {
                git.run(root, &["init", "-q", "-b", "main"]);
                git.run(root, &["commit", "-q", "--allow-empty", "-m", "first"]);
                git.run(root, &["branch", "Release"]);
            })
        });
        let root = std::env::temp_dir().join(format!(
            "tsk-quick-add-mixed-{label}-{}-{}",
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
        ("Fix !c ", vec!["worktree", "branch"]),
        ("Fix !c b", vec!["branch"]),
        ("Fix !c branch", vec![]),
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
            "!c worktree or branch",
            "!w runs after a task",
            "!d due day, 2026-11-30",
        ]
    );
    // `!w` task-title search completes `T1` and saves the prerequisite cleanly (G-9).
    let mut line = Line::open().typed("Fix !w login");
    line.key(KeyCode::Tab);
    assert_eq!(line.text(), "Fix !w T1 ");
    let task = line.saved();
    assert_eq!(task.title, "Fix");
    assert_eq!(task.after, [1]);
}

#[test]
fn person_shadowed_by_agent_profile_is_omitted_from_assignee_list() {
    let mut line = Line::open();
    line.key(KeyCode::Esc);
    let id = line
        .domain
        .create(
            "Assigned to person sam",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("task");
    line.domain
        .assign(id, Some(Assignee::person("sam")))
        .expect("assign person sam");
    let profiles = ConfigDocument::parse(
        "[agent.claude]\ncommand = [\"true\"]\n[agent.sam]\ncommand = [\"true\"]\n",
    );
    line.model
        .set_agent_profiles(&profiles.agent_profiles().expect("profiles"));
    line.model.sync_from_domain(&line.domain);
    line.apply(BoardIntent::OpenCapture);

    let line = line.typed("Fix !a sa");
    let open = line.model.quick_add_completion().expect("list");
    let pairs: Vec<(&str, &str)> = open
        .rows
        .iter()
        .map(|row| (row.label.as_str(), row.detail.as_str()))
        .collect();
    assert_eq!(
        pairs,
        [("sam", "agent")],
        "shadowed person sam must not duplicate agent sam"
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
fn tab_picks_highlighted_row_after_arrows_and_only_expands_without_a_list() {
    let mut line = Line::open().typed("Fix !p atl");
    line.key(KeyCode::Tab);
    assert_eq!(line.text(), "Fix !p atlas ");
    assert_eq!(line.model.input_mode(), BoardInputMode::QuickAdd);
    line.key(KeyCode::Tab);
    assert_ne!(line.model.input_mode(), BoardInputMode::QuickAdd);

    // Navigating with Down/Up and pressing Tab inserts the highlighted non-first row (G-8).
    let mut line = Line::open().typed("Fix !a ");
    line.key(KeyCode::Down);
    line.key(KeyCode::Down);
    line.key(KeyCode::Up);
    assert_eq!(line.model.quick_add_completion().expect("list").selected, 1);
    line.key(KeyCode::Tab);
    assert_eq!(line.text(), "Fix !a codex ");
    assert_eq!(line.saved().agent_assignee(), Some("codex"));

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
    // Dismissing on an initially-empty query: Tab immediately expands to full draft (G-8).
    let mut line = Line::open().typed("Fix !a ");
    line.key(KeyCode::Esc);
    assert!(line.labels().is_empty() && line.model.quick_add_open());
    line.key(KeyCode::Tab);
    assert_ne!(
        line.model.input_mode(),
        BoardInputMode::QuickAdd,
        "Tab after Esc dismissal must expand to the full draft"
    );

    // Dismissing on an initially-empty query, typing `cl`, then backspacing to empty clears the
    // dismissal so typing `cl` again reopens the list (G-2).
    let mut line = Line::open().typed("Fix !a ");
    line.key(KeyCode::Esc);
    assert!(line.labels().is_empty());
    line.key(KeyCode::Char('c'));
    line.key(KeyCode::Char('l'));
    assert!(line.labels().is_empty(), "stays closed while growing");
    line.key(KeyCode::Backspace);
    line.key(KeyCode::Backspace);
    assert_eq!(line.labels(), ["claude", "codex", "you", "dana"]);
    line.key(KeyCode::Char('c'));
    line.key(KeyCode::Char('l'));
    assert_eq!(line.labels(), ["claude"]);

    // Dismissing on a non-empty word: Tab expands, and second Esc discards quick-add.
    let mut line = Line::open().typed("Fix !a c");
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
    let remote_unique = remote_project_key(&vps, "/srv/unique-remote").expect("remote key");
    let remote_ambig = remote_project_key(&vps, "/srv/shared-name").expect("remote ambig");
    let local_ambig = "/repos/shared-name".to_string();
    for path in [
        &neutral_multi,
        &neutral_one,
        &remote_unique,
        &remote_ambig,
        &local_ambig,
    ] {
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
    line.domain
        .set_project_title(&remote_ambig, "Shared Remote")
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
    assert!(
        !labels.contains(&"Shared Remote"),
        "ambiguous multi-word remote project must not fall back to raw tsk-env:// key: {labels:?}"
    );
    let open = all.model.quick_add_completion().expect("list");
    for row in &open.rows {
        assert!(
            !row.label.contains("tsk-proj://")
                && !row.detail.contains("tsk-proj://")
                && !row.label.contains("tsk-env://")
                && !row.detail.contains("tsk-env://")
                && !row.detail.contains("00000000-"),
            "raw key leaked: {row:?}"
        );
    }

    // Complete Orbit and unique-remote with Tab and save to verify the exact scopes (G-7).
    let mut orbit = all;
    orbit.key(KeyCode::Esc);
    orbit.key(KeyCode::Esc);
    orbit.apply(BoardIntent::OpenCapture);
    let mut orbit = orbit.typed("Ship !p Orb");
    orbit.key(KeyCode::Tab);
    assert_eq!(orbit.text(), "Ship !p Orbit ");
    let saved_orbit = orbit.saved();
    assert_eq!(
        saved_orbit.scope,
        TaskScope::Project {
            path: neutral_one.clone()
        }
    );

    let mut line2 = Line::open();
    line2.key(KeyCode::Esc);
    line2.domain.register_environment(&vps, "vps").expect("env");
    line2
        .domain
        .create(
            "Seed",
            None,
            TaskScope::Project {
                path: remote_unique.clone(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("task");
    line2.model.sync_from_domain(&line2.domain);
    line2.apply(BoardIntent::OpenCapture);
    let mut rem = line2.typed("Ship !p unique-r");
    rem.key(KeyCode::Tab);
    assert_eq!(rem.text(), "Ship !p unique-remote ");
    assert_eq!(
        rem.saved().scope,
        TaskScope::Project {
            path: remote_unique
        }
    );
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
fn sync_from_domain_refreshes_open_list_destination_and_keeps_selection_across_shifts() {
    // 1) Highlight `dana` (index 3), insert `adam` BEFORE it: index shifts to 4 while highlight
    // stays on `dana`, and Tab inserts `dana` (G-11).
    let mut line = Line::open().typed("Fix !a ");
    for _ in 0..3 {
        line.key(KeyCode::Down);
    }
    assert_eq!(line.labels()[3], "dana");
    assert_eq!(line.model.quick_add_completion().expect("list").selected, 3);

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
        .assign(id, Some(Assignee::person("adam")))
        .expect("assign adam");
    line.model.sync_from_domain(&line.domain);

    let open = line.model.quick_add_completion().expect("list");
    assert_eq!(
        open.selected, 4,
        "selected index must follow dana past adam"
    );
    assert_eq!(open.rows[open.selected].label, "dana");
    line.key(KeyCode::Tab);
    assert_eq!(line.text(), "Fix !a dana ");

    // 2) Typing `!p newproj` before `newproj` exists updates destination on sync without a key (G-12).
    let mut line2 = Line::open().typed("Fix !p newproj");
    assert!(line2.screen(80, 24).join("\n").contains("add to desk"));
    line2
        .domain
        .create(
            "Seed newproj",
            None,
            TaskScope::Project {
                path: "/repos/newproj".into(),
            },
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("task");
    line2.model.sync_from_domain(&line2.domain);
    assert!(
        line2.screen(80, 24).join("\n").contains("add to newproj"),
        "destination must refresh on sync_from_domain without another keystroke"
    );

    // 3) Highlighted pending `L-…` task stays selected after Home numbers it `T3` and a newer
    // `T4` arrives above it in the same scope (G-16).
    let mut line3 = Line::open();
    line3.key(KeyCode::Esc);
    let pending_id = line3
        .domain
        .create(
            "Pending work",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("pending task");
    let handle = line3.domain.handle_of(pending_id);
    line3
        .domain
        .set_handles(std::collections::BTreeMap::from([(handle, pending_id)]));
    line3.model.sync_from_domain(&line3.domain);
    line3.apply(BoardIntent::OpenCapture);
    let mut line3 = line3.typed("Follow !w ");
    let pending_pos = line3
        .labels()
        .iter()
        .position(|label| label.contains("Pending work"))
        .expect("pending row");
    assert!(
        line3.labels()[pending_pos].starts_with("L-"),
        "expected unnumbered L- handle before numbering: {:?}",
        line3.labels()[pending_pos]
    );
    for _ in 0..pending_pos {
        line3.key(KeyCode::Down);
    }
    // Home numbers the pending task as T3, then a newer T4 arrives in Global scope (sorting ahead).
    line3.domain.assign_numbers_for_persistence();
    line3
        .domain
        .create(
            "Newer task",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("newer task");
    line3.domain.assign_numbers_for_persistence();
    line3.model.sync_from_domain(&line3.domain);

    let open = line3.model.quick_add_completion().expect("list");
    assert_eq!(
        open.rows[open.selected].label, "T3 Pending work",
        "highlight must stay on the same task after numbering and T4 arrival"
    );
    assert_eq!(open.rows[0].label, "T4 Newer task", "T4 sorted ahead of T3");
    assert_eq!(open.selected, 1, "selected index shifted to follow T3");
    line3.key(KeyCode::Tab);
    assert_eq!(line3.text(), "Follow !w T3 ");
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
fn long_suggestions_wrap_expand_scroll_and_wrap_details_cleanly() {
    let mut line = Line::open();
    line.key(KeyCode::Esc);
    let tail_44x30 = "TALL_TAIL_44X30";
    let tall_title = format!(
        "{} {tail_44x30}",
        "Refactor authentication middleware across every gateway and verify".repeat(5)
    );
    line.domain
        .create(
            &tall_title,
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("task");
    line.domain.assign_numbers_for_persistence();
    line.model.sync_from_domain(&line.domain);
    line.apply(BoardIntent::OpenCapture);

    // 1) At 44x30, a 10+ line suggestion expands past 8 rows so its tail renders unclipped (G-18).
    let line = line.typed("Fix !w ");
    let rows_30 = line.screen(44, 30);
    let joined_30 = rows_30.join("\n");
    assert!(
        joined_30.contains(tail_44x30),
        "tall suggestion at 44x30 must expand and paint its tail unclipped:\n{joined_30}"
    );
    let hits_30 = board_hit_map(Rect::new(0, 0, 44, 30), &line.model);
    let sug0_hits: Vec<_> = hits_30
        .regions
        .iter()
        .filter(|hit| hit.target == QueueHitTarget::QuickAddSuggestion(0))
        .collect();
    assert!(
        sug0_hits.len() > 8,
        "expanded tall suggestion must register hits on >8 wrapped rows: {}",
        sug0_hits.len()
    );

    // 2) At 40x10 (tight height), Down scrolls vertically within the tall suggestion until its
    // tail marker appears, Up scrolls back, and clicking any painted line still picks it (G-18).
    let mut line_tiny = line;
    let first_tiny = line_tiny.screen(40, 10).join("\n");
    assert!(!first_tiny.contains(tail_44x30), "tail starts below fold");
    assert!(
        line_tiny
            .model
            .quick_add_completion()
            .expect("list")
            .max_line_offset
            .get()
            > 0
    );
    let mut saw_tail = false;
    for _ in 0..20 {
        line_tiny.key(KeyCode::Down);
        let screen = line_tiny.screen(40, 10).join("\n");
        if screen.contains(tail_44x30) {
            saw_tail = true;
            // Bottom border shows the slice indicator.
            assert!(screen.contains('/'), "{screen}");
            break;
        }
    }
    assert!(
        saw_tail,
        "Down must scroll through the tail of a tall row at 40x10"
    );
    // Click any painted line of the scrolled tall row to accept it.
    let area_tiny = Rect::new(0, 0, 40, 10);
    let hits_tiny = board_hit_map(area_tiny, &line_tiny.model);
    let tall_hit = hits_tiny
        .regions
        .iter()
        .find(|hit| hit.target == QueueHitTarget::QuickAddSuggestion(0))
        .expect("tall row hit")
        .area;
    assert_eq!(
        map_board_mouse(
            &line_tiny.model,
            &hits_tiny,
            left_click(tall_hit.x + 2, tall_hit.y)
        ),
        Some(BoardIntent::QuickAddCompleteAt(0))
    );
    let offset_before_up = line_tiny
        .model
        .quick_add_completion()
        .expect("list")
        .line_offset
        .get();
    assert!(offset_before_up > 0, "must have scrolled down before Up");
    let screen_before_up = line_tiny.screen(40, 10).join("\n");
    line_tiny.key(KeyCode::Up);
    let offset_after_up = line_tiny
        .model
        .quick_add_completion()
        .expect("list")
        .line_offset
        .get();
    assert_eq!(
        offset_after_up,
        offset_before_up - 1,
        "Up must decrement line_offset by exactly 1"
    );
    let screen_after_up = line_tiny.screen(40, 10).join("\n");
    assert_ne!(
        screen_after_up, screen_before_up,
        "Up must visibly scroll the tall row slice upward"
    );

    // 3) Wrapped detail continuation line on narrow width is fully visible and clickable (G-14).
    let mut line_detail = Line::open();
    line_detail.key(KeyCode::Esc);
    let detail_tail = "deep_folder_tail_88";
    let long_a = format!("/very/long/workspace/path/one/{detail_tail}/shared");
    let long_b = "/very/long/workspace/path/two/shared".to_string();
    for path in [&long_a, &long_b] {
        line_detail
            .domain
            .create(
                "Seed",
                None,
                TaskScope::Project { path: path.clone() },
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("task");
    }
    line_detail
        .domain
        .set_project_title(&long_a, "Long Display Project Title")
        .expect("title");
    line_detail.model.sync_from_domain(&line_detail.domain);
    line_detail.apply(BoardIntent::OpenCapture);
    let mut line_detail = line_detail.typed("Fix !p Long");
    let detail_rows_text = line_detail.screen(40, 24);
    let popup_inner: String = detail_rows_text
        .iter()
        .filter(|row| row.starts_with('│'))
        .map(|row| row.trim_matches(['│', ' ']))
        .collect();
    assert!(
        popup_inner.contains(&long_a),
        "wrapped detail must show full fallback path without truncation:\n{}",
        detail_rows_text.join("\n")
    );
    let hits_detail = board_hit_map(Rect::new(0, 0, 40, 24), &line_detail.model);
    let detail_rows: Vec<_> = hits_detail
        .regions
        .iter()
        .filter(|hit| hit.target == QueueHitTarget::QuickAddSuggestion(0))
        .collect();
    assert!(
        detail_rows.len() >= 2,
        "detail wrapped onto continuation row"
    );
    let last_row = detail_rows.last().expect("continuation").area;
    let intent = map_board_mouse(
        &line_detail.model,
        &hits_detail,
        left_click(last_row.x + 2, last_row.y),
    )
    .expect("click on detail continuation");
    line_detail.apply(intent);
    assert_eq!(line_detail.text(), format!("Fix !p {long_a} "));

    // 4) A wrapped quick-add title still keeps its `add to ...` destination row visible.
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
fn branches_complete_case_sensitively_refresh_on_sync_and_recover_from_failed_reads() {
    // 1) Mixed-case branch `Release`: `!b release` stays open and Tab inserts `Release` (G-3).
    let mixed = TempRepo::with_mixed_case("case");
    let typed = format!("Fix !p {} !b release", mixed.root.display());
    let mut line = Line::open().typed(&typed);
    assert_eq!(
        line.labels(),
        ["Release"],
        "case mismatch must keep list open so Tab fixes branch case"
    );
    line.key(KeyCode::Tab);
    assert_eq!(
        line.text(),
        format!("Fix !p {} !b Release ", mixed.root.display())
    );
    assert_eq!(line.saved().base.as_deref(), Some("Release"));

    // Exact case closes the list so Tab opens details.
    let exact = format!("Fix !p {} !b Release", mixed.root.display());
    assert!(Line::open().typed(&exact).labels().is_empty());

    // 2) Creating/deleting a local branch refreshes the open `!b ` list on sync_from_domain (G-4).
    let repo = TempRepo::new("sync-refresh");
    let typed = format!("Fix !p {} !b ", repo.root.display());
    let mut line = Line::open().typed(&typed);
    assert_eq!(line.labels(), ["main", "release"]);
    let head = std::fs::read_to_string(repo.root.join(".git/refs/heads/main")).expect("main ref");
    std::fs::write(repo.root.join(".git/refs/heads/hotfix"), &head).expect("create hotfix");
    std::fs::remove_file(repo.root.join(".git/refs/heads/release")).expect("delete release");
    line.model.sync_from_domain(&line.domain);
    assert_eq!(
        line.labels(),
        ["hotfix", "main"],
        "local branch cache must refresh on sync_from_domain"
    );

    // 3) Failed local Git read caches Failure on the same `!b` token (no per-keystroke stall,
    // V1-R2), and recovers on reopening `!b` or on `sync_from_domain` for BOTH repo roots AND
    // nested subdirectories inside a Git repo (F-26).
    static FAIL_SEQ: AtomicU64 = AtomicU64::new(0);
    let copy_fixture = Fixture::build(|root, git| {
        git.run(root, &["init", "-q", "-b", "main"]);
        git.run(root, &["commit", "-q", "--allow-empty", "-m", "first"]);
    });
    for nested in [false, true] {
        let base = std::env::temp_dir().join(format!(
            "tsk-quick-add-broken-git-{}-{}",
            std::process::id(),
            FAIL_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let target = if nested {
            base.join("packages/subpkg")
        } else {
            base.clone()
        };
        std::fs::create_dir_all(base.join(".git")).expect("broken .git dir");
        std::fs::create_dir_all(&target).expect("target dir");

        let mut line = Line::open().typed(&format!("Fix !p {} !b ", target.display()));
        assert!(line.labels().is_empty(), "broken git returns empty");

        // Repair the repository on disk while staying on the SAME `!b` token: typing `m` must NOT
        // synchronously re-query Git (V1-R2).
        std::fs::remove_dir_all(&base).expect("remove broken");
        copy_fixture.write_to(&base);
        if nested {
            std::fs::create_dir_all(&target).expect("recreate nested dir");
        }
        line = line.typed("m");
        assert!(
            line.labels().is_empty(),
            "nested={nested}: staying on the same !b token after failure must not re-query Git per keystroke"
        );

        // Erasing `!b m` back off `!b` and reopening `!b ` DOES retry and recovers (F-26).
        for _ in 0..4 {
            line.key(KeyCode::Backspace);
        }
        line = line.typed("!b ");
        assert_eq!(
            line.labels(),
            ["main"],
            "nested={nested}: reopening !b must clear Failed cache and recover"
        );

        // Also verify `sync_from_domain` recovers directly without reopening `!b` (F-26).
        std::fs::remove_dir_all(&base).expect("remove repaired");
        std::fs::create_dir_all(base.join(".git")).expect("broken again");
        std::fs::create_dir_all(&target).expect("target again");
        let mut line2 = Line::open().typed(&format!("Fix !p {} !b ", target.display()));
        assert!(line2.labels().is_empty());
        std::fs::remove_dir_all(&base).expect("remove broken again");
        copy_fixture.write_to(&base);
        if nested {
            std::fs::create_dir_all(&target).expect("recreate nested again");
        }
        line2.model.sync_from_domain(&line2.domain);
        assert_eq!(
            line2.labels(),
            ["main"],
            "nested={nested}: sync_from_domain must clear Failed cache and recover"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// Scrolling down a tall `!w` row in a tight pane (`40x10`) and then resizing taller (`80x30`)
/// or shortening its title on `sync_from_domain` must clamp `line_offset` immediately so a single
/// `Up` moves straight to the previous suggestion with zero dead presses (V1-R1).
#[test]
fn tall_row_scroll_offset_clamps_on_resize_and_sync_without_dead_up_presses() {
    let make_board = || {
        let long_title = format!(
            "{} LONG_TAIL",
            "Very long task title that wraps across many screen lines at 40x10".repeat(4)
        );
        let mut domain = DomainState::new();
        let tall_id = domain
            .create(
                &long_title,
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("tall T1");
        domain
            .create(
                "Short top",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("short T2");
        domain.assign_numbers_for_persistence();
        let model = BoardModel::from_domain(&domain, None);
        let mut line = Line { domain, model };
        line.apply(BoardIntent::OpenCapture);
        (line.typed("Follow !w "), tall_id)
    };

    // 1) Resize from 40x10 (tall row scrolled down) to 80x30 (fits cleanly): one Up selects row 0.
    let (mut line, _) = make_board();
    assert_eq!(line.labels()[0], "T2 Short top");
    line.key(KeyCode::Down);
    assert_eq!(line.model.quick_add_completion().expect("list").selected, 1);
    line.screen(40, 10);
    for _ in 0..3 {
        line.key(KeyCode::Down);
        line.screen(40, 10);
    }
    assert!(
        line.model
            .quick_add_completion()
            .expect("list")
            .line_offset
            .get()
            > 0
    );
    // Resize to 80x30: T1 fits without scrolling, clamping line_offset back to 0.
    line.screen(80, 30);
    assert_eq!(
        line.model
            .quick_add_completion()
            .expect("list")
            .line_offset
            .get(),
        0
    );
    line.key(KeyCode::Up);
    assert_eq!(
        line.model.quick_add_completion().expect("list").selected,
        0,
        "one Up after resize must immediately select T2"
    );
    line.key(KeyCode::Tab);
    assert_eq!(line.text(), "Follow !w T2 ");

    // 2) Sync shortens T1's title while staying in 40x10 so it fits: one Up selects row 0.
    let (mut line, tall_id) = make_board();
    line.key(KeyCode::Down);
    assert_eq!(line.model.quick_add_completion().expect("list").selected, 1);
    line.screen(40, 10);
    for _ in 0..3 {
        line.key(KeyCode::Down);
        line.screen(40, 10);
    }
    assert!(
        line.model
            .quick_add_completion()
            .expect("list")
            .line_offset
            .get()
            > 0
    );
    line.domain
        .edit(tall_id, "Now short", None, TaskScope::Global, None)
        .expect("shorten title");
    line.model.sync_from_domain(&line.domain);
    line.screen(40, 10);
    assert_eq!(
        line.model
            .quick_add_completion()
            .expect("list")
            .line_offset
            .get(),
        0
    );
    line.key(KeyCode::Up);
    assert_eq!(
        line.model.quick_add_completion().expect("list").selected,
        0,
        "one Up after sync shortens tall row must immediately select T2"
    );
    line.key(KeyCode::Tab);
    assert_eq!(line.text(), "Follow !w T2 ");

    // 3) Pressing Up immediately after `sync_from_domain` (before any repaint) must still clamp
    // `line_offset` inside `move_completion` and move straight to row 0 without dead presses.
    let (mut line, tall_id) = make_board();
    line.key(KeyCode::Down);
    assert_eq!(line.model.quick_add_completion().expect("list").selected, 1);
    line.screen(40, 10);
    for _ in 0..3 {
        line.key(KeyCode::Down);
        line.screen(40, 10);
    }
    assert!(
        line.model
            .quick_add_completion()
            .expect("list")
            .line_offset
            .get()
            > 0
    );
    line.domain
        .edit(tall_id, "Now short", None, TaskScope::Global, None)
        .expect("shorten title");
    line.model.sync_from_domain(&line.domain);
    // Do NOT call `line.screen(...)` before pressing Up: exercises `move_completion`'s clamp.
    line.key(KeyCode::Up);
    assert_eq!(
        line.model.quick_add_completion().expect("list").selected,
        0,
        "one Up immediately after sync (before repaint) must select T2"
    );
    assert_eq!(
        line.model
            .quick_add_completion()
            .expect("list")
            .line_offset
            .get(),
        0
    );
    line.key(KeyCode::Tab);
    assert_eq!(line.text(), "Follow !w T2 ");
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
/// Assert both full tail visibility and exact right-border alignment at every width (G-19).
#[test]
fn a_long_title_with_emoji_wraps_cleanly_at_every_width() {
    let mut line = Line::open();
    line.key(KeyCode::Esc);
    let tail = "EMOJI_TAIL_END";
    let title = format!("⚠️ ⚠️ careful ⚠️ with this ⚠️ long title ⚠️ {tail}");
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
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).expect("terminal");
        terminal
            .draw(|frame| {
                draw_board(frame, &line.model);
            })
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let rows: Vec<String> = (0..24)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect();
        let joined = rows.join("\n");
        assert!(
            joined.contains("▸ T3") && joined.contains("careful") && joined.contains(tail),
            "width {width}: emoji suggestion must paint tail without truncation:\n{joined}"
        );
        // Every row of the popup box (`┌`, `│`, `└`) must align its right border at the exact
        // same column in the terminal buffer.
        let top_y = (0..24)
            .find(|&y| (0..width).any(|x| buffer[(x, y)].symbol() == "┌"))
            .expect("top border");
        let bot_y = (top_y..24)
            .find(|&y| (0..width).any(|x| buffer[(x, y)].symbol() == "└"))
            .expect("bottom border");
        let right_col = (0..width)
            .rev()
            .find(|&x| buffer[(x, top_y)].symbol() == "┐")
            .expect("top-right corner");
        assert_eq!(
            buffer[(right_col, bot_y)].symbol(),
            "┘",
            "width {width}: bottom-right corner misaligned:\n{joined}"
        );
        for y in (top_y + 1)..bot_y {
            assert_eq!(
                buffer[(right_col, y)].symbol(),
                "│",
                "width {width} row {y}: right border misaligned:\n{joined}"
            );
        }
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

/// `!c` says where the agent works, `!b` from which branch. Each keeps to its own.
#[test]
fn the_checkout_token_is_saved_cleared_and_kept_apart_from_the_base_branch() {
    for (typed, expected) in [
        ("Fix !c branch", Some(CheckoutMode::Branch)),
        ("Fix !c worktree", Some(CheckoutMode::Worktree)),
        ("Fix !c branch !c", None),
        ("Fix", None),
    ] {
        let task = Line::open().typed(typed).saved();
        assert_eq!(
            (task.title.as_str(), task.checkout),
            ("Fix", expected),
            "{typed}"
        );
        assert_eq!(task.base, None, "{typed}");
    }
    // Completed from the list.
    let mut line = Line::open().typed("Fix !c b");
    line.key(KeyCode::Tab);
    assert_eq!(line.text(), "Fix !c branch ");
    assert_eq!(line.saved().checkout, Some(CheckoutMode::Branch));
    // A branch name there is a slip, and the line stays.
    let mut line = Line::open().typed("Fix !c main");
    assert_eq!(line.key(KeyCode::Enter), IntentOutcome::None);
    assert_eq!(line.text(), "Fix !c main");
    let message = line.model.message().unwrap_or_default();
    assert!(message.contains("!b is the base branch"), "{message}");
    // The expanded draft keeps it.
    let mut line = Line::open().typed("Fix !c branch");
    line.apply(BoardIntent::ExpandQuickAdd);
    line.apply(BoardIntent::ConfirmEdit);
    let checkout = line.domain.tasks().last().expect("saved").checkout;
    assert_eq!(checkout, Some(CheckoutMode::Branch));
}
