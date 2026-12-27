//! A board linked to other machines, on narrow, standard and wide frames: what its rows, its
//! Projects view, its filters and its status row say about them, and that a board of one machine
//! says none of it.

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui_core::backend::TestBackend;
use ratatui_core::style::{Color, Modifier};
use ratatui_core::terminal::Terminal;
use uuid::Uuid;

use tsk_tui::domain::{DomainState, EnvId, HumanStatus, Present, ProvenanceOrigin, TaskScope};
use tsk_tui::ui::board::{apply_intent, draw_board, BoardInputMode, BoardModel, IntentOutcome};
use tsk_tui::ui::input::{map_key, BoardIntent};

const WIDTHS: [u16; 3] = [40, 80, 120];

pub(crate) fn env(id: &str) -> EnvId {
    EnvId::parse(id).expect("id")
}

pub(crate) struct Board {
    pub(crate) domain: DomainState,
    pub(crate) model: BoardModel,
}

impl Board {
    pub(crate) fn new(mut domain: DomainState) -> Self {
        domain.assign_numbers_for_persistence();
        let model = BoardModel::from_domain(&domain, None);
        Self { domain, model }
    }

    pub(crate) fn present(&mut self, connected: Option<&[&str]>) {
        let connected = connected.map(|ids| Present::only(ids.iter().map(|id| env(id))));
        self.model.set_present(connected);
    }

    pub(crate) fn intent(&mut self, intent: BoardIntent) -> IntentOutcome {
        apply_intent(&mut self.domain, &mut self.model, intent, None).expect("intent")
    }

    pub(crate) fn key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        let key = KeyEvent::new(code, modifiers);
        let mode = self.model.input_mode();
        let intent = map_key(mode, key).unwrap_or_else(|| panic!("{code:?} in {mode:?}"));
        self.intent(intent);
    }

    pub(crate) fn keys(&mut self, keys: &str) {
        for key in keys.chars() {
            self.key(KeyCode::Char(key), KeyModifiers::NONE);
        }
    }

    pub(crate) fn enter(&mut self) {
        self.key(KeyCode::Enter, KeyModifiers::NONE);
    }

    pub(crate) fn select(&mut self, id: Uuid) {
        let rows = self.model.visible_ids();
        let index = rows.position(id).expect("a row");
        // A second click on a row is a gesture of its own.
        if self.model.selected_id() != Some(id) {
            self.intent(BoardIntent::SelectIndex(index));
        }
    }

    pub(crate) fn rows(&self, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        terminal
            .draw(|frame| {
                draw_board(frame, &self.model);
            })
            .expect("draw");
        let buffer = terminal.backend().buffer();
        // Mono at every width, also what is offline.
        for cell in buffer.content() {
            assert!(cell.fg == Color::Reset && cell.bg == Color::Reset);
        }
        (0..height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }

    /// The whole frame as one line of single-spaced words, so a wrapped label reads as one.
    pub(crate) fn text(&self, width: u16, height: u16) -> String {
        let rows = self.rows(width, height).join(" ");
        rows.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Whether every cell of `word` on the first row that has it is dim.
    fn is_dim(&self, width: u16, word: &str) -> bool {
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).expect("terminal");
        terminal
            .draw(|frame| {
                draw_board(frame, &self.model);
            })
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let wanted = word.chars().count() as u16;
        let at = (0..24).find_map(|y| {
            (0..width - wanted).find_map(|x| {
                let cells: String = (x..x + wanted).map(|x| buffer[(x, y)].symbol()).collect();
                (cells == word).then_some((x, y))
            })
        });
        let (x, y) = at.unwrap_or_else(|| panic!("no {word}"));
        (x..x + wanted).all(|x| buffer[(x, y)].modifier.contains(Modifier::DIM))
    }
}

fn project(path: &str) -> TaskScope {
    TaskScope::Project { path: path.into() }
}

pub(crate) fn add(state: &mut DomainState, title: &str, scope: TaskScope) -> Uuid {
    let origin = ProvenanceOrigin::Manual;
    state
        .create(title, None, scope, origin, None)
        .expect("task")
}

/// `/w/app` here and on `vps`, `train` on `gpu` alone, and one started task on each machine.
pub(crate) fn linked() -> (Board, [Uuid; 3]) {
    let mut state = DomainState::new();
    let (vps, gpu) = (env("vps-1"), env("gpu-2"));
    state.register_environment(&vps, "vps").expect("env");
    state.register_environment(&gpu, "gpu").expect("env");
    let checkout = state.add_checkout("/w/app", Some(&vps), "/srv/app");
    checkout.expect("checkout");
    let key = state.add_neutral_project("train").expect("project");
    let added = state.add_checkout(&key, Some(&gpu), "/mnt/train");
    added.expect("checkout");
    let here = add(&mut state, "local work", project("/w/app"));
    let there = add(&mut state, "remote work", project("/w/app"));
    state.set_task_env(there, Some(vps)).expect("env");
    let far = add(&mut state, "far work", project(&key));
    for id in [here, there, far] {
        state.set_status(id, HumanStatus::Started).expect("start");
    }
    (Board::new(state), [here, there, far])
}

/// The one machine's board with the same tasks.
fn alone() -> Board {
    let mut state = DomainState::new();
    for title in ["local work", "remote work"] {
        let id = add(&mut state, title, project("/w/app"));
        state.set_status(id, HumanStatus::Started).expect("start");
    }
    Board::new(state)
}

#[test]
fn rows_name_the_machine_a_task_is_on_and_when_it_is_away() {
    let (mut board, _) = linked();
    for width in WIDTHS {
        let text = board.text(width, 30);
        assert!(text.contains("local work app ON DECK"), "{width}: {text}");
        assert!(text.contains("remote work app · vps"), "{width}: {text}");
        assert!(text.contains("far work train · gpu"), "{width}: {text}");
        assert!(!text.contains("offline"), "nothing is known: {text}");
    }
    board.present(Some(&["vps-1"]));
    for width in WIDTHS {
        let text = board.text(width, 30);
        assert!(text.contains("app · vps "), "{width}: {text}");
        assert!(!text.contains("vps offline"), "{width}: {text}");
        assert!(text.contains("train · gpu offline"), "{width}: {text}");
    }
    assert!(board.is_dim(80, "gpu offline"));

    // Nobody can say any more: what was said goes.
    board.present(None);
    assert!(!board.text(80, 30).contains("offline"));
    // Something asked of it in vain is word enough, until it answers.
    board.model.note_env(Some(&env("gpu-2")), false);
    assert!(board.text(80, 30).contains("gpu offline"));
    board.model.note_env(Some(&env("gpu-2")), true);
    assert!(!board.text(80, 30).contains("offline"));
}

#[test]
fn a_long_label_wraps_with_the_title_and_is_never_cut() {
    let mut state = DomainState::new();
    let far = env("far-1");
    let name = "a-machine-with-a-long-name";
    state.register_environment(&far, name).expect("env");
    let id = add(
        &mut state,
        "a title that takes up more than one row of a narrow board",
        project("/w/a-project-with-a-long-name"),
    );
    state.set_task_env(id, Some(far)).expect("env");
    state.set_status(id, HumanStatus::Started).expect("start");
    let mut board = Board::new(state);
    board.present(Some(&[]));
    for width in WIDTHS {
        for peek in [false, true] {
            if peek {
                board.key(KeyCode::Right, KeyModifiers::NONE);
            }
            let text = board.text(width, 40);
            let label = format!("a-project-with-a-long-name · {name} offline");
            assert!(text.contains(&label), "{width} peek {peek}: {text}");
            if peek {
                board.key(KeyCode::Left, KeyModifiers::NONE);
            }
        }
    }
}

#[test]
fn the_rail_names_the_machine_too() {
    let (mut board, [_, there, _]) = linked();
    board.select(there);
    board.intent(BoardIntent::StageRight);
    board.intent(BoardIntent::StageRight);
    let stage = board.model.wide_stage();
    assert_eq!(stage, tsk_tui::ui::tier::WideStage::Rail);
    let rail: Vec<String> = board
        .rows(140, 30)
        .iter()
        .map(|row| row.chars().take(32).collect())
        .collect();
    let text = rail.join(" ");
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(text.contains("app · vps"), "{text}");
}

#[test]
fn an_agent_at_work_says_where_it_is_not_where_the_task_goes_next() {
    let (mut board, [here, _, _]) = linked();
    let run = tsk_tui::domain::Dispatch {
        argv: vec!["pi".into()],
        worktree: "/wt".into(),
        branch: "t1".into(),
        base: None,
        base_ref: None,
        base_commit: None,
        base_remote: None,
        host: tsk_tui::domain::AgentHost::Herdr,
        session: "w1".into(),
        at: std::time::SystemTime::now(),
        cleaned: false,
        env: Some(env("gpu-2")),
        operation_id: None,
    };
    board.domain.record_dispatch(here, run).expect("dispatch");
    board.model.sync_from_domain(&board.domain);
    assert!(board.text(80, 30).contains("local work app · gpu"));
    let cleaned = tsk_tui::domain::CleanupOutcome::Removed;
    let done = board.domain.record_dispatch_cleaned(here, cleaned);
    done.expect("cleaned");
    board.model.sync_from_domain(&board.domain);
    assert!(!board.text(80, 30).contains("local work app · gpu"));
}

#[test]
fn the_status_row_counts_the_machines_that_are_there() {
    let (mut board, _) = linked();
    let shown = |board: &Board, width| board.text(width, 30);
    for width in WIDTHS {
        assert!(
            !shown(&board, width).contains("connected"),
            "nobody can say"
        );
    }
    board.present(Some(&["vps-1"]));
    for width in WIDTHS {
        let text = shown(&board, width);
        let status = "desk · 1/2 connected · gpu offline";
        assert!(text.contains(status), "{width}: {text}");
    }
    assert!(board.is_dim(80, "1/2 connected · gpu offline"));
    board
        .model
        .set_selected_project(Some(PathBuf::from("/w/app")));
    assert!(shown(&board, 40).contains("app · 1/2 connected"));
    // A message has the row while it is there, and none of them is lost.
    board.model.set_message("saved");
    assert!(!shown(&board, 80).contains("connected"));
    board.model.clear_message();
    board.present(Some(&["vps-1", "gpu-2"]));
    let text = shown(&board, 80);
    assert!(text.contains("2/2 connected"), "{text}");
    assert!(!text.contains("offline"), "{text}");

    // While nobody can say, what failed is said, and nothing of the others.
    board.present(None);
    board.model.note_env(Some(&env("vps-1")), false);
    for width in WIDTHS {
        let text = shown(&board, width);
        assert!(text.contains("app · vps offline"), "{width}: {text}");
        assert!(!text.contains("connected"), "{width}: {text}");
    }
    board.model.note_env(None, false);
    board.model.note_env(Some(&env("vps-1")), true);
    assert!(!shown(&board, 80).contains("offline"));
}

#[test]
fn the_projects_view_has_one_row_for_a_project_and_says_where_it_is() {
    let (mut board, _) = linked();
    board.intent(BoardIntent::SelectNavTab(
        tsk_tui::ui::queue::NavTab::Projects,
    ));
    board.present(Some(&["vps-1"]));
    let rows = board.rows(120, 30);
    let named = |name: &str| -> Vec<&String> {
        let named = |row: &&String| row.split_whitespace().any(|word| word == name);
        rows.iter().filter(named).collect()
    };
    let app = named("app");
    assert_eq!(app.len(), 1, "one row: {rows:#?}");
    assert!(app[0].contains("local · vps"), "{}", app[0]);
    assert!(named("train")[0].contains("gpu offline"), "{rows:#?}");
    assert!(rows.iter().any(|row| row.contains("ENVIRONMENTS")));

    // The status row names every checkout, whatever the width, and no key of the store.
    for width in WIDTHS {
        let text = board.text(width, 30);
        let paths = "local: /w/app · vps: /srv/app · 1/2 connected · gpu offline";
        assert!(text.contains(paths), "{width}: {text}");
    }
    board.key(KeyCode::Down, KeyModifiers::NONE);
    for width in WIDTHS {
        let text = board.text(width, 30);
        assert!(text.contains("gpu offline: /mnt/train"), "{width}: {text}");
        assert!(!text.contains("tsk-env"), "{width}: {text}");
    }

    // `/` finds a machine's projects, by a name that is in neither of their keys.
    board.keys("/vps");
    let text = board.text(80, 30);
    assert!(text.contains("local: /w/app · vps: /srv/app"), "{text}");
    assert!(!text.contains("train"), "{text}");
}

#[test]
fn a_wide_footer_makes_room_for_every_checkout() {
    let mut state = DomainState::new();
    let ids = ["one-1", "two-2", "three-3"];
    for id in ids {
        let env = env(id);
        state.register_environment(&env, id).expect("env");
        let path = format!("/home/somebody/code/checkouts/{id}/application");
        let checkout = state.add_checkout("/w/app", Some(&env), &path);
        checkout.expect("checkout");
    }
    add(&mut state, "work", project("/w/app"));
    let mut board = Board::new(state);
    board.intent(BoardIntent::SelectNavTab(
        tsk_tui::ui::queue::NavTab::Projects,
    ));
    for stage in [
        tsk_tui::ui::tier::WideStage::FullBoard,
        tsk_tui::ui::tier::WideStage::Split,
    ] {
        if stage == tsk_tui::ui::tier::WideStage::Split {
            assert!(board.model.open_project_preview());
        }
        let text = board.text(120, 30);
        for id in ids {
            let path = format!("{id}: /home/somebody/code/checkouts/{id}/application");
            assert!(text.contains(&path), "{stage:?}: {text}");
        }
    }
}

#[test]
fn the_project_picker_says_where_the_highlighted_project_is() {
    let (mut board, _) = linked();
    board.keys("p");
    assert_eq!(board.model.input_mode(), BoardInputMode::ProjectPicker);
    board.key(KeyCode::Down, KeyModifiers::NONE);
    for width in WIDTHS {
        let text = board.text(width, 30);
        assert!(text.contains("local: /w/app · vps: /srv/app"), "{text}");
    }
    board.key(KeyCode::Down, KeyModifiers::NONE);
    let text = board.text(80, 30);
    assert!(text.contains("gpu: /mnt/train"), "{text}");
    assert!(!text.contains("tsk-env"), "{text}");
}

#[test]
fn a_project_added_on_another_machine_shows_before_its_first_task() {
    let (mut board, _) = linked();
    let key = board.domain.add_neutral_project("fresh").expect("project");
    let added = board
        .domain
        .add_checkout(&key, Some(&env("gpu-2")), "/mnt/fresh");
    added.expect("checkout");
    board.model.sync_from_domain(&board.domain);
    board.keys("p");
    assert!(board.text(80, 30).contains("fresh"));
    board.key(KeyCode::Esc, KeyModifiers::NONE);
    board.intent(BoardIntent::SelectNavTab(
        tsk_tui::ui::queue::NavTab::Projects,
    ));
    assert!(board.text(80, 30).contains("fresh"));
}

/// `t`, then the machine `name` on the tab that is one step back from the first.
fn look_at(board: &mut Board, key: &str, name: &str) {
    board.keys(key);
    board.key(KeyCode::Left, KeyModifiers::NONE);
    board.keys(name);
    board.enter();
}

fn shown(board: &Board) -> Vec<&'static str> {
    let text = board.text(80, 30);
    ["local work", "remote work", "far work", "desk work"]
        .into_iter()
        .filter(|title| text.contains(title))
        .collect()
}

#[test]
fn a_machine_view_shows_the_desk_and_the_projects_checked_out_there() {
    let (mut board, _) = linked();
    let desk = add(&mut board.domain, "desk work", TaskScope::Global);
    let started = board.domain.set_status(desk, HumanStatus::Started);
    started.expect("start");
    board.model.sync_from_domain(&board.domain);
    let before = board.domain.clone();
    board.keys("t");
    for width in WIDTHS {
        let text = board.text(width, 30);
        for tab in ["threads", "projects", "@assignees", "environments"] {
            assert!(text.contains(tab), "{width}: {text}");
        }
    }
    board.key(KeyCode::Left, KeyModifiers::NONE);
    let text = board.text(80, 30);
    for row in ["all 4 ✓", "local 3", "gpu 2", "vps 3"] {
        assert!(text.contains(row), "{row}: {text}");
    }
    board.keys("vps");
    board.enter();
    assert_eq!(shown(&board), ["local work", "remote work", "desk work"]);
    let text = board.text(80, 30);
    assert!(text.contains("vps ▾"), "the header says it: {text}");
    // Its project has work on two machines, so the rows still say where.
    assert!(text.contains("remote work app · vps"), "{text}");
    assert!(!text.contains("local work app ·"), "{text}");

    // It is the view of the whole board, not of one of its surfaces.
    let projects = BoardIntent::SelectNavTab(tsk_tui::ui::queue::NavTab::Projects);
    board.intent(projects.clone());
    let text = board.text(120, 30);
    assert!(text.contains("Overview vps ▾"), "{text}");
    assert!(text.contains("/w/app") && !text.contains("train"), "{text}");
    look_at(&mut board, "v", "gpu");
    let text = board.text(120, 30);
    assert!(text.contains("Overview gpu ▾"), "{text}");
    assert!(text.contains("train") && !text.contains("/w/app"), "{text}");
    board.keys("p");
    let text = board.text(80, 30);
    assert!(text.contains("train") && !text.contains(" app "), "{text}");
    board.key(KeyCode::Esc, KeyModifiers::NONE);

    let app = Some(PathBuf::from("/w/app"));
    board.model.set_selected_project(app);
    assert_eq!(shown(&board), <[&str; 0]>::default(), "it is not on gpu");
    assert!(board.text(80, 30).contains("gpu ▾"));
    look_at(&mut board, "t", "vps");
    assert_eq!(shown(&board), ["local work", "remote work"]);
    look_at(&mut board, "t", "all");
    assert_eq!(shown(&board), ["local work", "remote work"]);
    assert_eq!(
        board.domain.tasks(),
        before.tasks(),
        "nothing was sent anywhere"
    );

    // Unlinked: a view nobody could leave any more goes with its tab.
    look_at(&mut board, "t", "gpu");
    board.domain.unregister_environment(&env("vps-1"));
    board.domain.unregister_environment(&env("gpu-2"));
    board.model.sync_from_domain(&board.domain);
    assert_eq!(shown(&board), ["local work", "remote work"]);
}

/// The tabs beside it still filter within what the machine has, and follow each other in a circle.
#[test]
fn the_other_filters_count_and_work_under_a_machine_view() {
    let (mut board, _) = linked();
    let tab = |board: &Board, rows: &[&str]| {
        let text = board.text(80, 30);
        for row in rows {
            assert!(text.contains(row), "{row}: {text}");
        }
    };
    let right = |board: &mut Board| board.key(KeyCode::Right, KeyModifiers::NONE);

    // Each tab counts the open tasks of the whole board, whatever else is in force.
    for machine in ["all", "vps"] {
        look_at(&mut board, "t", machine);
        board.keys("t");
        tab(&board, &["All threads 3 ✓", "Without a thread 3"]);
        right(&mut board);
        tab(&board, &["All projects 3 ✓", "desk 0", "app 2", "train 1"]);
        right(&mut board);
        tab(&board, &["All assignees 3 ✓", "unassigned 3"]);
        right(&mut board);
        let looked_at = format!("{machine} {} ✓", if machine == "all" { 3 } else { 2 });
        tab(&board, &["all 3", "local 2", "gpu 1", "vps 2", &looked_at]);
        right(&mut board);
        tab(&board, &["All threads 3 ✓", "Without a thread 3"]);
        board.key(KeyCode::Esc, KeyModifiers::NONE);
    }

    // A project board has no tab of projects.
    look_at(&mut board, "t", "all");
    let app = Some(PathBuf::from("/w/app"));
    board.model.set_selected_project(app);
    board.keys("t");
    tab(&board, &["Without a thread 2"]);
    right(&mut board);
    tab(&board, &["unassigned 2"]);
    right(&mut board);
    tab(&board, &["all 2 ✓", "local 2", "gpu 0", "vps 2"]);
    right(&mut board);
    tab(&board, &["Without a thread 2"]);
    board.key(KeyCode::Left, KeyModifiers::NONE);
    board.keys("vps");
    board.enter();
    assert_eq!(shown(&board), ["local work", "remote work"]);
    tab(&board, &["vps ▾", "remote work", "app · vps"]);

    // One of them on top of the machine filters what that shows, and lets go again.
    board.keys("t");
    right(&mut board);
    board.keys("unassigned");
    board.enter();
    assert_eq!(shown(&board), ["local work", "remote work"]);
    look_at(&mut board, "t", "gpu");
    assert_eq!(shown(&board), <[&str; 0]>::default());
}

/// What is made while the board is looked at for a machine is sent to none, and neither is what
/// is changed there.
#[test]
fn work_under_a_machine_view_goes_where_it_went_before() {
    let (mut board, [here, there, _]) = linked();
    look_at(&mut board, "t", "vps");
    board.select(here);
    board.intent(BoardIntent::SetStatus(HumanStatus::Ready));
    let task = |board: &Board, id| board.domain.get(id).expect("task").clone();
    assert_eq!(task(&board, here).status, HumanStatus::Ready);
    assert_eq!(task(&board, here).env, None);
    look_at(&mut board, "t", "local");
    assert_eq!(task(&board, there).env, Some(env("vps-1")));
    for scope in [TaskScope::Global, project("/w/app")] {
        let snapshot = tsk_tui::context::InvocationSnapshot {
            default_scope: scope.clone(),
            this_repo: None,
            title_prefill: None,
            provenance: ProvenanceOrigin::Manual,
        };
        let open = BoardIntent::OpenCapture;
        let opened = apply_intent(&mut board.domain, &mut board.model, open, Some(&snapshot));
        opened.expect("quick add");
        board.keys("made here");
        board.enter();
        let made = board.domain.tasks().last().expect("a task").clone();
        assert_eq!((made.title.as_str(), &made.scope), ("made here", &scope));
        assert_eq!(made.env, None);
        board.model.sync_from_domain(&board.domain);
    }
}

/// The links go while the picker is open, or one of them does.
#[test]
fn an_open_filter_picker_follows_the_links() {
    for on_desk in [true, false] {
        let open = || {
            let (mut board, _) = linked();
            if !on_desk {
                let project = Some(PathBuf::from("/w/app"));
                board.model.set_selected_project(project);
            }
            board.keys("t");
            board.key(KeyCode::Left, KeyModifiers::NONE);
            assert!(board.text(80, 30).contains("local 2"));
            board
        };
        // One is left: its row stays under the cursor, and the other one is gone.
        let mut board = open();
        board.keys("vps");
        let far = board.domain.tasks()[2].id;
        let sent = board.domain.set_task_env(far, Some(env("vps-1")));
        sent.expect("send");
        assert!(board.domain.unregister_environment(&env("gpu-2")));
        board.model.sync_from_domain(&board.domain);
        assert_eq!(board.model.list_picker_query(), Some("vps"));
        for _ in 0..3 {
            board.key(KeyCode::Backspace, KeyModifiers::NONE);
        }
        assert!(!board.text(80, 30).contains("gpu"), "desk {on_desk}");
        board.keys("vps");
        board.enter();
        let text = board.text(80, 30);
        assert!(text.contains("vps ▾"), "desk {on_desk}: {text}");

        // None is left, and neither is the tab. What it had under the cursor filters nothing.
        let mut board = open();
        board.keys("vps");
        for id in ["vps-1", "gpu-2"] {
            assert!(board.domain.unregister_environment(&env(id)));
        }
        board.model.sync_from_domain(&board.domain);
        assert!(board.model.list_picker_open());
        let text = board.text(80, 30);
        assert!(!text.contains("environments"), "desk {on_desk}: {text}");
        assert!(text.contains("Without a thread"), "the first tab: {text}");
        board.enter();
        assert!(!board.model.list_picker_open());
        let text = board.text(80, 30);
        for title in ["local work", "remote work"] {
            assert!(text.contains(title), "desk {on_desk}: {text}");
        }
    }
}

/// `train` is on `gpu`, which owns its key, and on `vps`. Nothing says where its task runs.
#[test]
fn a_task_that_may_go_to_two_machines_shows_under_both() {
    let mut state = DomainState::new();
    let (vps, gpu) = (env("vps-1"), env("gpu-2"));
    state.register_environment(&vps, "vps").expect("env");
    state.register_environment(&gpu, "gpu").expect("env");
    let key = tsk_tui::scope::remote_project_key(&gpu, "/mnt/train").expect("key");
    let id = add(&mut state, "train it", project(&key));
    state.set_status(id, HumanStatus::Started).expect("start");
    let checkout = state.add_checkout(&key, Some(&vps), "/srv/train");
    checkout.expect("checkout");
    let mut board = Board::new(state);
    board.select(id);
    for width in WIDTHS {
        let text = board.text(width, 30);
        assert!(text.contains("train · gpu or vps"), "{width}: {text}");
    }
    // The page says the same.
    board.intent(BoardIntent::OpenTaskPage);
    assert!(board.text(80, 30).contains("runs on gpu or vps"));
    board.intent(BoardIntent::CloseLayer);

    board.keys("t");
    board.key(KeyCode::Left, KeyModifiers::NONE);
    let text = board.text(80, 30);
    for row in ["all 1", "local 0", "gpu 1", "vps 1"] {
        assert!(text.contains(row), "{row}: {text}");
    }
    board.key(KeyCode::Esc, KeyModifiers::NONE);
    for (name, shows) in [
        ("gpu", true),
        ("local", false),
        ("vps", true),
        ("all", true),
    ] {
        look_at(&mut board, "t", name);
        let text = board.text(80, 30);
        assert_eq!(text.contains("train · gpu or vps"), shows, "{name}: {text}");
    }
    board.keys("/vps");
    assert!(board.text(80, 30).contains("train it"), "as its row says");
}

#[test]
fn search_finds_the_tasks_of_a_machine() {
    let (mut board, _) = linked();
    board.keys("/gpu");
    let text = board.text(80, 30);
    assert!(
        text.contains("far work") && !text.contains("local work"),
        "{text}"
    );
}

#[test]
fn a_board_of_one_machine_says_nothing_about_machines() {
    let mut board = alone();
    // Whoever is there and whatever failed, there is nothing to say it about.
    board.present(Some(&["vps-1"]));
    let frame =
        |board: &Board| -> Vec<Vec<String>> { WIDTHS.map(|width| board.rows(width, 30)).to_vec() };
    let with_present = frame(&board);
    board.present(None);
    assert_eq!(with_present, frame(&board));
    board.keys("t");
    assert!(!board.text(80, 30).contains("environments"));
    board.key(KeyCode::Esc, KeyModifiers::NONE);
    board.intent(BoardIntent::SelectNavTab(
        tsk_tui::ui::queue::NavTab::Projects,
    ));
    let text = board.text(120, 30);
    assert!(
        !text.contains("ENVIRONMENTS") && !text.contains("local"),
        "{text}"
    );
    assert!(
        text.contains(" /w/app ") && !text.contains("connected"),
        "{text}"
    );
}
