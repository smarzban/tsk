//! The board of Home on a device, beside the one on Home itself: two sessions of the real loop,
//! over the real server, client and transport on a loopback socket that a test can cut.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde_json::json;

use super::*;
use crate::app::backend::{open_over, BoardBackend, BoardElsewhere, RemoteBoardBackend};
use crate::app::bootstrap::model_elsewhere;
use crate::app::runtime::board_session_env;
use crate::app::session::{BoardEvents, BoardSession, SessionEnv, Step, Turns};
use crate::cli::home::link::HomeLink;
use crate::cli::home::place::Launch;
use crate::cli::home::route::Guard;
use crate::cli::home::testing::{temp_dir, Cut, TestHome};
use crate::device::Role;
use crate::devices::HomeCredentials;
use crate::dispatch::LAUNCHES_ELSEWHERE;
use crate::domain::{
    AgentHost, Artifact, Assignee, BlockDraft, BlockOn, Dispatch, EnvId, RepositoryOrigin,
    ReviewDraft, OWNER,
};
use crate::homes::ClientRoot;
use crate::open::Opener;
use crate::ui::mouse::{enable_terminal_input_on, TerminalInputGuard};
use crate::ui::queue::NavTab;
use crate::ui::text_select::frame_rows;

mod home_shell;

const WAIT: Duration = Duration::from_secs(20);

fn id(name: &str) -> EnvId {
    EnvId::parse(name).expect("id")
}

fn project(path: &str) -> TaskScope {
    TaskScope::Project { path: path.into() }
}

/// Home: the machine with the store.
struct HomeMachine {
    dir: PathBuf,
    way: TestHome,
}

impl Drop for HomeMachine {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl HomeMachine {
    fn new(titles: &[&str]) -> Self {
        Self::at("https://home.example.ts.net:18443", titles)
    }

    /// The same, reached at `url`: two Homes of one device have two addresses.
    fn at(url: &str, titles: &[&str]) -> Self {
        let mut state = DomainState::new();
        for title in titles {
            let origin = ProvenanceOrigin::Manual;
            let created = state.create(*title, None, TaskScope::Global, origin, None);
            created.expect("task");
        }
        Self::serving(url, &state)
    }

    /// The same, with `state` for its board.
    fn serving(url: &str, state: &DomainState) -> Self {
        let dir = temp_dir("home");
        TaskStore::new(&dir).save(state).expect("save");
        let way = TestHome::open_at(url, &dir);
        Self { dir, way }
    }

    fn store(&self) -> TaskStore {
        TaskStore::new(&self.dir)
    }

    fn load(&self) -> DomainState {
        self.store().load().expect("load")
    }

    fn task(&self, number: u64) -> crate::domain::Task {
        self.load().task_by_number(number).expect("task").clone()
    }

    fn status(&self, number: u64) -> HumanStatus {
        self.task(number).status
    }

    fn titles(&self) -> Vec<String> {
        let state = self.load();
        let tasks = state.tasks().iter();
        tasks.map(|task| task.title.clone()).collect()
    }

    fn change<T>(&self, change: impl FnOnce(&mut DomainState) -> T) -> T {
        let changed = self.store().locked_transition(|state| Ok(change(state)));
        changed.expect("save")
    }

    fn configure(&self, config: &str) {
        std::fs::write(self.dir.join("config.toml"), config).expect("config");
    }
}

#[derive(Default)]
struct Script(VecDeque<Event>);

impl BoardEvents for Script {
    fn poll(&mut self, _: Duration) -> io::Result<bool> {
        Ok(!self.0.is_empty())
    }

    fn read(&mut self) -> io::Result<Event> {
        Ok(self.0.pop_front().expect("a scripted event"))
    }
}

/// Someone at an open board.
struct Seat<S> {
    session: BoardSession<S>,
    terminal: Terminal<NoCursorReplyBackend>,
    input: TerminalInputGuard<Vec<u8>>,
    events: Script,
}

impl<S: BoardBackend> Seat<S> {
    fn at(store: S, domain: DomainState, model: BoardModel) -> Self {
        Self::with_opener(store, domain, model, Opener::new(|_| Ok(())))
    }

    fn with_opener(store: S, domain: DomainState, model: BoardModel, opener: Opener) -> Self {
        let env = SessionEnv {
            opener,
            ..opened_by(OWNER)
        };
        Self::in_env(store, domain, model, env)
    }

    fn in_env(store: S, domain: DomainState, model: BoardModel, env: SessionEnv) -> Self {
        let area = Rect::new(0, 0, 100, 30);
        let backend = NoCursorReplyBackend(TestBackend::new(area.width, area.height));
        Self {
            session: BoardSession::new(store, domain, model, false, env, area),
            terminal: Terminal::new(backend).expect("terminal"),
            input: enable_terminal_input_on(Vec::new(), false).expect("input"),
            events: Script::default(),
        }
    }

    fn step(&mut self) {
        let step = self
            .session
            .step(&mut self.terminal, &mut self.input, &mut self.events);
        assert_eq!(step.expect("step"), Step::Continue);
    }

    fn key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        let event = Event::Key(KeyEvent::new(code, modifiers));
        self.events.0.push_back(event);
        self.step();
        self.step();
    }

    /// What a click makes of the row it is on.
    fn intent(&mut self, route: BoardDispatchRoute, intent: BoardIntent) {
        self.session.dispatch(route, intent);
        self.step();
    }

    fn ctrl(&mut self, letter: char) {
        self.key(KeyCode::Char(letter), KeyModifiers::CONTROL);
    }

    fn press(&mut self, code: KeyCode) {
        self.key(code, KeyModifiers::NONE);
    }

    fn write(&mut self, text: &str) {
        for letter in text.chars() {
            self.press(KeyCode::Char(letter));
        }
    }

    fn select(&mut self, task: uuid::Uuid) {
        for _ in 0..10 {
            if self.session.model.selected_id() == Some(task) {
                return;
            }
            self.press(KeyCode::Down);
        }
        panic!("not selectable: {}", self.screen());
    }

    fn screen(&self) -> String {
        let rows = frame_rows(self.terminal.backend().0.buffer());
        let rows: Vec<&str> = rows.iter().map(|row| row.text()).collect();
        rows.join("\n")
    }

    /// Leave the board alone until its screen fits `done`.
    fn until(&mut self, what: &str, done: impl Fn(&str) -> bool) {
        let asked = Instant::now();
        loop {
            self.step();
            if done(&self.screen()) {
                return;
            }
            assert!(asked.elapsed() < WAIT, "never: {what}\n{}", self.screen());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn shows(&mut self, text: &str) {
        self.until(text, |screen| screen.contains(text));
    }

    fn status(&self, number: u64) -> HumanStatus {
        let task = self.session.domain.task_by_number(number);
        task.expect("task").status
    }

    fn until_status(&mut self, number: u64, status: HumanStatus) {
        let asked = Instant::now();
        while self.status(number) != status {
            self.step();
            assert!(asked.elapsed() < WAIT, "never: T{number} is {status:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// What a session reads as it starts, with `actor` at the keys.
fn opened_by(actor: &str) -> SessionEnv {
    SessionEnv {
        actor: actor.into(),
        update_opt_out: true,
        opener: Opener::new(|_| Ok(())),
        ..SessionEnv::detect()
    }
}

fn at_home(home: &HomeMachine) -> Seat<TaskStore> {
    let domain = home.load();
    let model = BoardModel::from_domain(&domain, None);
    Seat::at(home.store(), domain, model)
}

/// A device that joined `home`.
struct Laptop {
    dir: PathBuf,
    own: HomeCredentials,
}

impl Drop for Laptop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Laptop {
    fn new(home: &HomeMachine) -> Self {
        Self::named(home, "laptop", Role::Owner)
    }

    fn named(home: &HomeMachine, name: &str, role: Role) -> Self {
        let dir = temp_dir(name);
        let own = home.way.join(&home.dir, name, role, &dir);
        Self { dir, own }
    }

    fn backend(&self, home: &HomeMachine) -> RemoteBoardBackend {
        self.backend_in(home, None)
    }

    fn backend_in(&self, home: &HomeMachine, directory: Option<&Path>) -> RemoteBoardBackend {
        let way = home.way.way(self.own.clone());
        let link = HomeLink::keeping(way, "box", &self.dir, &self.own);
        link.opened_within(WAIT);
        let place = directory.and_then(Launch::of);
        RemoteBoardBackend::new(link, &self.dir, self.own.machine(), place)
    }

    fn open(&self, home: &HomeMachine) -> Seat<RemoteBoardBackend> {
        self.seat(self.backend(home), Opener::new(|_| Ok(())))
    }

    fn seat(&self, backend: RemoteBoardBackend, opener: Opener) -> Seat<RemoteBoardBackend> {
        let domain = backend.latest().expect("a live board");
        let board = BoardElsewhere { backend, domain };
        let model = crate::scope::with_projects_elsewhere(true, || model_elsewhere(&board, false));
        Seat::with_opener(board.backend, board.domain, model, opener)
    }

    fn has_no_store(&self) {
        assert!(!self.dir.join("tsk.json").exists());
    }
}

const OFFLINE: &str = "Home box offline";

#[test]
fn two_open_boards_follow_each_other_and_keep_their_drafts() {
    let home = HomeMachine::new(&["the first"]);
    let laptop = Laptop::new(&home);
    let (mut there, mut here) = (at_home(&home), laptop.open(&home));
    here.shows("the first");

    here.ctrl('s');
    assert_eq!(home.status(1), HumanStatus::Started, "saved there");
    there.until_status(1, HumanStatus::Started);

    // A change there, while a line is being written here.
    here.press(KeyCode::Char('+'));
    here.write("half a tho");
    there.ctrl('d');
    assert_eq!(home.status(1), HumanStatus::Done);
    here.until_status(1, HumanStatus::Done);
    here.shows("half a tho");
    here.write("ught");
    here.press(KeyCode::Enter);
    assert_eq!(home.titles(), ["the first", "half a thought"]);
    there.shows("half a thought");

    // One history: what was done there is undone here.
    here.ctrl('u');
    assert_eq!(home.status(1), HumanStatus::Started, "{}", here.screen());
    there.until_status(1, HumanStatus::Started);
    assert_eq!(there.session.domain.tasks(), here.session.domain.tasks());
    laptop.has_no_store();
}

#[test]
fn a_board_goes_on_while_its_home_is_away_and_sends_it_once_it_is_back() {
    let home = HomeMachine::new(&["the first"]);
    let laptop = Laptop::new(&home);
    let mut here = laptop.open(&home);
    here.shows("the first");
    here.press(KeyCode::Char('+'));
    here.write("a draft");

    home.way.go_away();
    here.shows(OFFLINE);
    here.press(KeyCode::Enter);
    let made = here.session.domain.tasks().last().expect("a task").clone();
    let handle = made.name().expect("a name").to_string();
    assert!(handle.starts_with("L-"), "{handle}");
    here.shows(&format!("{handle} a draft"));
    here.shows("1 change to send");
    // What it has no word for is said, and the rest stays as it is.
    here.ctrl('u');
    here.shows("undo needs Home, which cannot be reached");
    // On a task of Home's too, and on the new one by its name here.
    here.select(home.task(1).id);
    here.ctrl('s');
    here.select(made.id);
    here.ctrl('s');
    assert_eq!(here.status(1), HumanStatus::Started);
    assert_eq!(home.titles(), ["the first"]);
    assert_eq!(home.status(1), HumanStatus::Open);
    laptop.has_no_store();

    home.way.come_back();
    here.until("it is live again", |screen| !screen.contains(OFFLINE));
    here.shows("T2 a draft");
    assert_eq!(home.titles(), ["the first", "a draft"]);
    assert_eq!(home.task(2).id, made.id);
    let statuses = [1, 2].map(|number| home.status(number));
    assert_eq!(statuses, [HumanStatus::Started; 2]);
    assert!(!here.screen().contains(&handle), "{}", here.screen());
    laptop.has_no_store();
}

/// All that a new task is made of, without a link: what it waits for, its words, its steps.
#[test]
fn a_task_without_a_number_is_worked_on_by_its_name() {
    let home = HomeMachine::new(&["the first"]);
    let laptop = Laptop::new(&home);
    let mut here = laptop.open(&home);
    here.shows("the first");
    home.way.go_away();
    here.shows(OFFLINE);

    let add = |here: &mut Seat<RemoteBoardBackend>, line: &str| {
        here.press(KeyCode::Char('+'));
        here.write(line);
        here.press(KeyCode::Enter);
        let task = here.session.domain.tasks().last().expect("a task").clone();
        (task.id, task.name().expect("a name").to_string())
    };
    let (dig, dug) = add(&mut here, "dig");
    let (plant, planted) = add(&mut here, &format!("plant !w {dug}"));
    here.select(dig);
    here.ctrl('n');
    here.select(plant);
    here.ctrl('n');
    // Why it does not start by itself.
    here.shows(&format!("after {dug}"));
    here.press(KeyCode::Enter);
    here.shows(&format!("after {dug}"));
    here.ctrl('a');
    here.write("in rows");
    here.press(KeyCode::Enter);
    here.press(KeyCode::Esc);
    here.press(KeyCode::Esc);
    let step = |state: &DomainState| {
        let steps = &state.get(plant).expect("task").steps;
        steps.iter().map(|it| it.text.clone()).collect::<Vec<_>>()
    };
    assert_eq!(step(&here.session.domain), ["in rows"], "{}", here.screen());

    // Another command here adds to it, and that shows.
    let away = laptop.backend(&home);
    let mut state = away.latest().expect("kept");
    let deeper = crate::domain::TaskEdit {
        title: Some("dig deep".into()),
        ..Default::default()
    };
    state.edit_task(dig, &deeper).expect("edit");
    away.merge_save(&mut state).expect("kept");
    drop(away);
    here.shows("dig deep");
    assert_eq!(home.titles(), ["the first"]);

    home.way.come_back();
    here.until("it is live again", |screen| !screen.contains(OFFLINE));
    here.shows("T3 plant");
    assert!(!here.screen().contains(&planted), "{}", here.screen());
    assert_eq!(home.titles(), ["the first", "dig deep", "plant"]);
    let task = home.task(3);
    assert_eq!((task.id, &task.after[..]), (plant, &[2][..]));
    assert_eq!(step(&home.load()), ["in rows"]);
    laptop.has_no_store();
}

/// Someone at Home was first. Theirs stays, and the board says what waits and why.
#[test]
fn a_change_that_home_does_not_take_is_told_on_the_board() {
    let home = HomeMachine::new(&["the first"]);
    let laptop = Laptop::new(&home);
    let mut here = laptop.open(&home);
    here.shows("the first");
    home.way.go_away();
    here.shows(OFFLINE);
    here.select(home.task(1).id);
    here.ctrl('s');
    home.change(|state| {
        let id = state.task_by_number(1).expect("T1").id;
        state.set_status(id, HumanStatus::Ready).expect("ready");
    });
    home.way.come_back();
    here.shows("1 change to send: box says");
    here.until_status(1, HumanStatus::Ready);
    assert_eq!(home.status(1), HumanStatus::Ready);
}

impl HomeMachine {
    /// Someone at Home gives T1 this title.
    fn retitle(&self, title: &str) {
        self.change(|state| {
            let id = state.task_by_number(1).expect("T1").id;
            let edit = crate::domain::TaskEdit {
                title: Some(title.into()),
                ..Default::default()
            };
            state.edit_task(id, &edit).expect("edit");
        });
    }
}

/// Give T1 a title here while Home is away, have `there` happen at Home, and wait for the word that
/// both changed it.
fn in_conflict(home: &HomeMachine, here: &mut Seat<RemoteBoardBackend>, there: impl FnOnce()) {
    here.shows("the first");
    home.way.go_away();
    here.shows(OFFLINE);
    here.select(home.task(1).id);
    here.ctrl('e');
    here.write(", mine");
    here.key(KeyCode::Enter, KeyModifiers::SHIFT);
    here.press(KeyCode::Esc);
    here.shows("1 change to send");
    there();
    home.way.come_back();
    here.shows("settles it");
}

impl Laptop {
    /// Whether Home had an answer to each change from here, or it was dropped. The board says less:
    /// it tells of no change any more as soon as one is on its way.
    fn is_settled(&self) -> bool {
        // It may be replaced right now.
        let Ok(outbox) = std::fs::read_to_string(self.dir.join("outbox.jsonl")) else {
            return false;
        };
        let mut lines = outbox.lines().map(|line| {
            let line: serde_json::Value = serde_json::from_str(line).expect("json");
            line
        });
        let header = lines.next().expect("a header");
        let answered = header["delivered"].as_u64().expect("a number");
        lines.all(|entry| entry["seq"].as_u64().expect("a number") <= answered)
    }
}

/// Wait until nothing from `laptop` waits any more, neither by its board nor by what it keeps.
fn until_settled(laptop: &Laptop, here: &mut Seat<RemoteBoardBackend>) {
    here.until("nothing waits", |screen| {
        laptop.is_settled() && !screen.contains("to send")
    });
}

fn open_card(here: &mut Seat<RemoteBoardBackend>) {
    here.press(KeyCode::Char(':'));
    here.write("settle sync");
    here.shows("settle sync conflict");
    here.press(KeyCode::Enter);
    here.shows("esc decide later");
}

/// Both titles are on the card. Closed, nothing is decided. What is chosen then is what Home has.
#[test]
fn a_conflict_is_settled_on_the_board() {
    for (key, title) in [('m', "the first, mine"), ('h', "theirs")] {
        let home = HomeMachine::new(&["the first"]);
        let laptop = Laptop::new(&home);
        let mut here = laptop.open(&home);
        in_conflict(&home, &mut here, || home.retitle("theirs"));
        open_card(&mut here);
        let card = here.screen();
        for told in [
            "Changed on both sides",
            "title mine",
            "the first, mine",
            "title box",
            "theirs",
        ] {
            assert!(card.contains(told), "{told}: {card}");
        }
        for later in [KeyCode::Esc, KeyCode::Char('c')] {
            here.press(later);
            here.until("the card is closed and the change still waits", |screen| {
                screen.contains("settles it") && !screen.contains("esc decide later")
            });
            assert_eq!(home.titles(), ["theirs"]);
            open_card(&mut here);
        }
        here.press(KeyCode::Char(key));
        until_settled(&laptop, &mut here);
        here.shows(title);
        assert_eq!(home.titles(), [title]);
        // With nothing to settle there is no command for it.
        let labels = here.session.model.available_commands();
        assert!(labels.iter().all(|it| !it.label.contains("sync")));
        laptop.has_no_store();
    }
}

/// The card has no way to bring a deleted task back, whichever key is pressed. The text is on it.
#[test]
fn a_deleted_task_cannot_be_kept_on_the_board() {
    let home = HomeMachine::new(&["the first", "the second"]);
    let laptop = Laptop::new(&home);
    let mut here = laptop.open(&home);
    in_conflict(&home, &mut here, || {
        home.change(|state| {
            let id = state.task_by_number(1).expect("T1").id;
            state.soft_delete(id).expect("delete");
        });
    });
    open_card(&mut here);
    let card = here.screen();
    assert!(
        card.contains("the first, mine") && card.contains("not brought back"),
        "{card}"
    );
    assert!(
        !card.contains("keep mine") && !card.contains("try again"),
        "{card}"
    );
    here.press(KeyCode::Char('m'));
    here.shows("esc decide later");
    here.press(KeyCode::Char('h'));
    until_settled(&laptop, &mut here);
    let state = home.load();
    let shown = state.tasks().iter().filter(|task| !task.soft_deleted);
    let shown: Vec<_> = shown.map(|task| &*task.title).collect();
    assert_eq!(shown, ["the second"]);
}

/// Someone changes the task once more while the card is up. What is chosen is about the old card, so
/// it writes nothing over: the newer one is told, on a card of its own.
#[test]
fn a_choice_on_an_old_card_decides_nothing() {
    let home = HomeMachine::new(&["the first"]);
    let laptop = Laptop::new(&home);
    let mut here = laptop.open(&home);
    in_conflict(&home, &mut here, || home.retitle("theirs"));
    open_card(&mut here);
    home.retitle("theirs again");
    here.press(KeyCode::Char('m'));
    let outbox = || std::fs::read_to_string(laptop.dir.join("outbox.jsonl")).expect("read");
    here.until("Home was asked again", |_| {
        outbox().contains("theirs again")
    });
    assert_eq!(home.titles(), ["theirs again"]);
    // The row for the old one says "settles it" as well.
    here.shows("box still says");
    open_card(&mut here);
    here.until("the newer one is on the card", |screen| {
        let mut lines = screen.lines();
        lines.any(|line| line.contains("title box") && line.contains("theirs again"))
    });
    here.press(KeyCode::Char('m'));
    until_settled(&laptop, &mut here);
    assert_eq!(home.titles(), ["the first, mine"]);
}

impl<S: BoardBackend> Seat<S> {
    /// Click on `text`, wherever it is on the screen.
    fn click(&mut self, text: &str) {
        let screen = self.screen();
        let found = screen.lines().enumerate().find_map(|(row, line)| {
            let at = line.find(text)?;
            Some((row, line[..at].chars().count()))
        });
        let (row, column) = found.unwrap_or_else(|| panic!("no {text}: {screen}"));
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            self.events.0.push_back(Event::Mouse(MouseEvent {
                kind,
                column: column as u16,
                row: row as u16,
                modifiers: KeyModifiers::NONE,
            }));
            self.step();
        }
        self.step();
    }
}

/// The arrows with `Enter`, and a double click, do what the letters do. `Enter` right as the card
/// opens, and one click, do nothing yet.
#[test]
fn the_sync_card_goes_by_arrows_and_by_mouse() {
    let guard = Duration::from_millis(350);
    let mine = "keep mine";
    let theirs = "keep box";
    for (by_mouse, option, title) in [
        (false, mine, "the first, mine"),
        (false, theirs, "theirs"),
        (true, mine, "the first, mine"),
        (true, theirs, "theirs"),
    ] {
        let home = HomeMachine::new(&["the first"]);
        let laptop = Laptop::new(&home);
        let mut here = laptop.open(&home);
        in_conflict(&home, &mut here, || home.retitle("theirs"));
        open_card(&mut here);
        let marked = |screen: &str, option: &str| {
            let mut lines = screen.lines();
            lines.any(|line| line.contains('▸') && line.contains(option))
        };
        assert!(marked(&here.screen(), "decide later"), "{}", here.screen());
        if by_mouse {
            here.click(option);
            assert!(marked(&here.screen(), option), "{}", here.screen());
            // Another option is another click, and one click runs nothing.
            here.click("decide later");
            here.click(option);
            assert!(marked(&here.screen(), option), "{}", here.screen());
            assert_eq!(home.titles(), ["theirs"]);
            here.click(option);
        } else {
            here.press(KeyCode::Up);
            assert!(marked(&here.screen(), theirs), "{}", here.screen());
            if option == mine {
                here.press(KeyCode::Up);
            }
            assert!(marked(&here.screen(), option), "{}", here.screen());
            std::thread::sleep(guard);
            here.press(KeyCode::Enter);
        }
        until_settled(&laptop, &mut here);
        assert_eq!(home.titles(), [title], "{option}, mouse {by_mouse}");
    }

    // The option for later is one too, by both.
    let home = HomeMachine::new(&["the first"]);
    let laptop = Laptop::new(&home);
    let mut here = laptop.open(&home);
    in_conflict(&home, &mut here, || home.retitle("theirs"));
    open_card(&mut here);
    std::thread::sleep(guard);
    here.press(KeyCode::Enter);
    here.until("it is closed", |screen| !screen.contains("decide later"));
    open_card(&mut here);
    here.click("esc decide later");
    here.until("it is closed", |screen| !screen.contains("decide later"));
    assert_eq!(home.titles(), ["theirs"]);
}

/// A new task that waits for one that is done by now cannot be made as it is. The card says so, and
/// has no way to try.
#[test]
fn a_new_task_that_cannot_be_kept_is_not_offered_to_be() {
    let home = HomeMachine::new(&["the first", "the second"]);
    let laptop = Laptop::new(&home);
    let mut here = laptop.open(&home);
    here.shows("the first");
    home.way.go_away();
    here.shows(OFFLINE);
    let mut state = here.session.domain.clone();
    let origin = ProvenanceOrigin::Manual;
    let new = state.create("then this", None, TaskScope::Global, origin, None);
    state.set_after(new.expect("new"), &[2]).expect("after");
    here.session.store.merge_save(&mut state).expect("kept");
    here.shows("1 change to send");
    home.change(|state| {
        let id = state.task_by_number(2).expect("T2").id;
        state.set_status(id, HumanStatus::Done).expect("done");
    });
    home.way.come_back();
    here.shows("settles it");
    open_card(&mut here);
    let card = here.screen();
    for told in ["then this", "after", "cannot be made", "drop the change"] {
        assert!(card.contains(told), "{told}: {card}");
    }
    assert!(!card.contains("keep mine"), "{card}");
    here.press(KeyCode::Char('m'));
    here.shows("esc decide later");
    here.press(KeyCode::Char('h'));
    until_settled(&laptop, &mut here);
    assert_eq!(home.titles().len(), 2);
}

/// Home let this machine in no more while something waited here. The board that is open says where
/// it is, and so does one that is opened then.
#[test]
fn what_waits_on_a_revoked_device_is_still_told() {
    let home = HomeMachine::new(&["the first"]);
    let laptop = Laptop::new(&home);
    let mut here = laptop.open(&home);
    here.shows("the first");
    home.way.go_away();
    here.shows(OFFLINE);
    here.select(home.task(1).id);
    here.ctrl('s');
    here.shows("1 change to send");
    crate::cli::serve::revoke(&home.dir, "laptop").expect("revoked");
    home.way.come_back();
    let told = "1 change waits: tsk sync status";
    here.until("it is read-only, and says what waits", |screen| {
        screen.contains("read-only") && screen.contains(told)
    });
    drop(here);

    let way = home.way.way(laptop.own.clone());
    let link = HomeLink::keeping(way, "box", &laptop.dir, &laptop.own);
    let opened = open_over(
        link,
        laptop.own.machine(),
        laptop.dir.clone(),
        Launch::here(),
        WAIT,
    );
    let why = opened.map(drop).expect_err("no board").to_string();
    assert!(why.contains("no longer lets this machine in"), "{why}");
    assert!(why.contains(told), "{why}");
}

/// What a device may no longer do is refused by name, and stays here until somebody drops it.
#[test]
fn a_change_past_its_role_is_told_on_the_board() {
    let home = HomeMachine::new(&["the first"]);
    let laptop = Laptop::named(&home, "laptop", Role::Editor);
    let mut here = laptop.open(&home);
    in_conflict(&home, &mut here, || {
        let path = home.dir.join("devices.json");
        let devices = std::fs::read_to_string(&path).expect("read");
        std::fs::write(&path, devices.replace("\"editor\"", "\"read-only\"")).expect("write");
    });
    here.shows("read-only device may not");
    open_card(&mut here);
    let card = here.screen();
    for told in [
        "Not taken",
        "the first, mine",
        "try again",
        "drop the change",
    ] {
        assert!(card.contains(told), "{told}: {card}");
    }
    assert_eq!(home.titles(), ["the first"]);
}

/// Whether the board took the save before the link ended or not, nobody here can tell.
#[test]
fn a_save_whose_answer_is_lost_is_tried_again_and_applies_once() {
    for cut in [Cut::BeforeTheAnswer, Cut::BeforeTheSave] {
        let home = HomeMachine::new(&["the first"]);
        let laptop = Laptop::new(&home);
        let mut here = laptop.open(&home);
        here.press(KeyCode::Char('+'));
        here.write("only once");
        home.way.cut(cut);
        here.press(KeyCode::Enter);
        here.shows("no answer from box; retry is safe");

        let asked = Instant::now();
        while here.session.model.owns_save_recovery() {
            assert!(asked.elapsed() < WAIT, "{}", here.screen());
            std::thread::sleep(Duration::from_millis(50));
            here.press(KeyCode::Char('r'));
        }
        // Kept here when the link was not back yet, and sent as it is.
        here.until("it is live again", |screen| !screen.contains(OFFLINE));
        here.shows("T2 only once");
        assert_eq!(home.titles(), ["the first", "only once"]);
        // The very same task, not another one like it, whether it was sent again or not.
        let id = home.task(2).id.to_string();
        let sent = home.way.changes();
        assert!(sent.iter().all(|change| change.contains(&id)), "{sent:?}");
        assert!(sent.len() <= 2, "{cut:?}: {sent:?}");
    }
}

/// The profiles and the owner's name are Home's, whatever this machine calls them.
#[test]
fn the_settings_of_home_show_here_and_follow_it() {
    let config = |agent: &str, me: &str| {
        format!("[board]\nme = \"{me}\"\n\n[agent.{agent}]\ncommand = [\"{agent}\"]\n")
    };
    let home = HomeMachine::new(&["the first"]);
    home.configure(&config("heron", "sam"));
    home.change(|state| {
        let id = state.task_by_number(1).expect("T1").id;
        let assigned = state.assign(id, Some(Assignee::you()));
        assert!(assigned.expect("assign"));
    });
    let laptop = Laptop::new(&home);
    std::fs::write(laptop.dir.join("config.toml"), config("local", "dana")).expect("config");
    let mut here = laptop.open(&home);
    here.press(KeyCode::Enter);
    here.shows("@sam");
    let picker = |here: &mut Seat<RemoteBoardBackend>| {
        here.press(KeyCode::Char('@'));
        let screen = here.screen();
        here.press(KeyCode::Esc);
        screen
    };
    let screen = picker(&mut here);
    assert!(
        screen.contains("heron") && !screen.contains("local"),
        "{screen}"
    );

    // While it is open, with no change to the board itself.
    home.configure(&config("osprey", "alex"));
    here.shows("@alex");
    let screen = picker(&mut here);
    assert!(
        screen.contains("osprey") && !screen.contains("heron"),
        "{screen}"
    );

    // And while the link is down.
    home.way.go_away();
    here.shows(OFFLINE);
    home.configure(&config("plover", "robin"));
    home.way.come_back();
    here.shows("@robin");
    assert!(picker(&mut here).contains("plover"));
}

#[test]
fn a_file_of_home_never_opens_here() {
    let home = HomeMachine::new(&["the first"]);
    let laptop = Laptop::new(&home);
    let own = laptop.own.machine();
    let artifact = |target: &str, env: Option<&str>| Artifact {
        target: target.into(),
        label: None,
        by: "claude".into(),
        round: 0,
        at: SystemTime::UNIX_EPOCH,
        env: env.map(id),
    };
    let mut state = serde_json::to_value(home.load()).expect("json");
    state["tasks"][0]["artifacts"] = json!([
        artifact("/srv/home.png", None),
        artifact("https://a.dev/1", None),
        artifact("/srv/laptop.png", Some(own.as_str())),
    ]);
    let state: DomainState = serde_json::from_value(state).expect("state");
    home.store().save(&state).expect("save");

    let opened = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&opened);
    let opener = Opener::new(move |target| {
        record.lock().expect("opened").push(target.to_string());
        Ok(())
    });
    let mut here = laptop.seat(laptop.backend(&home), opener);
    here.press(KeyCode::Enter);
    here.shows("home.png");
    let mut said = Vec::new();
    for index in 0..3 {
        let route = BoardDispatchRoute {
            area: Rect::new(0, 0, 100, 30),
            target: BoardIntentTarget::Outer,
        };
        here.intent(route, BoardIntent::OpenArtifactAt(index));
        said.push(here.screen().contains("on the board's own machine"));
    }
    let opened = opened.lock().expect("opened").clone();
    assert_eq!(opened, ["https://a.dev/1", "/srv/laptop.png"]);
    assert_eq!(said, [true, false, false], "{}", here.screen());
}

#[test]
fn an_answer_from_here_is_saved_and_said_not_to_reach_its_agent() {
    let home = HomeMachine::new(&["the first"]);
    home.change(|state| {
        let id = state.task_by_number(1).expect("T1").id;
        let assigned = state.assign(id, Some(Assignee::agent("claude")));
        assert!(assigned.expect("assign"));
        state.record_dispatch(id, a_dispatch()).expect("record");
        let draft = BlockDraft {
            why: Some("which one?".into()),
            ..BlockDraft::default()
        };
        state.block(id, draft, "claude").expect("block");
    });
    let laptop = Laptop::new(&home);
    let mut here = laptop.open(&home);
    here.shows("the first");
    here.press(KeyCode::Enter);
    here.press(KeyCode::Char('r'));
    here.write("the left one");
    here.ctrl('s');
    here.shows(crate::app::dispatch_flow::elsewhere::REPLIES_ELSEWHERE);
    let state = home.load();
    let task = state.task_by_number(1).expect("T1");
    assert_eq!(task.status, HumanStatus::Started);
    assert_eq!(task.past_blocks[0].replies[0].text, "the left one");
    assert!(!task.past_blocks[0].replies[0].sent);
}

#[test]
fn a_task_finished_here_starts_the_one_after_it_there() {
    let home = HomeMachine::new(&["the first", "the second"]);
    let first = home.change(|state| {
        let [first, second] = [1, 2].map(|number| state.task_by_number(number).expect("task").id);
        state.set_after_on_create(second, &[1]).expect("after");
        state.set_status(second, HumanStatus::Ready).expect("ready");
        first
    });
    let laptop = Laptop::new(&home);
    let mut here = laptop.open(&home);
    here.shows("the first");
    here.select(first);
    here.ctrl('d');
    here.shows("T2 started");
    assert_eq!(
        [1, 2].map(|number| home.status(number)),
        [HumanStatus::Done, HumanStatus::Started]
    );
    // One change, undone as one.
    assert_eq!(home.way.changes().len(), 1);
    here.ctrl('u');
    assert_eq!(
        [1, 2].map(|number| home.status(number)),
        [HumanStatus::Open, HumanStatus::Ready]
    );
}

fn a_dispatch() -> Dispatch {
    Dispatch {
        argv: vec!["agent".into()],
        worktree: "/tmp/tsk-nowhere".into(),
        branch: "tsk/2".into(),
        base: Some("origin/main".into()),
        base_commit: None,
        base_remote: None,
        base_ref: None,
        host: AgentHost::Herdr,
        session: "w1".into(),
        at: SystemTime::UNIX_EPOCH,
        cleaned: false,
        env: None,
        operation_id: None,
    }
}

#[test]
fn a_board_elsewhere_launches_cleans_and_sends_nothing() {
    let home = HomeMachine::new(&["an agent's", "dispatched"]);
    let mut state = home.load();
    let [first, second] = [1, 2].map(|number| state.task_by_number(number).expect("task").id);
    for id in [first, second] {
        let assigned = state.assign(id, Some(Assignee::agent("claude")));
        assigned.expect("assign");
    }
    let record = a_dispatch();
    state
        .record_dispatch(second, record.clone())
        .expect("record");
    home.store().save(&state).expect("save");

    let laptop = Laptop::new(&home);
    let mut here = laptop.open(&home);
    here.shows("an agent's");
    here.select(first);
    here.ctrl('s');
    here.shows(LAUNCHES_ELSEWHERE);
    assert_eq!(home.status(1), HumanStatus::Open);

    // Its agent and worktree stay for the board's own machine, and no card asks about them.
    here.select(second);
    here.ctrl('d');
    assert_eq!(home.status(2), HumanStatus::Done, "{}", here.screen());
    let after = home.load();
    let kept = after.task_by_number(2).expect("task").dispatch.clone();
    assert_eq!(kept, Some(record));
    laptop.has_no_store();
}

/// Nobody touches the board that hears of it, and it does not look at a file either.
#[test]
fn a_change_at_home_shows_on_every_device_by_itself() {
    let home = HomeMachine::new(&["the first"]);
    let [one, two] = ["laptop", "vps"].map(|name| Laptop::named(&home, name, Role::Editor));
    let (mut here, mut there) = (one.open(&home), two.open(&home));
    here.shows("the first");
    there.shows("the first");
    let from_home = home.change(|state| {
        let origin = ProvenanceOrigin::Manual;
        state.create("from home", None, TaskScope::Global, origin, None)
    });
    from_home.expect("task");
    here.shows("from home");
    there.shows("from home");
    here.press(KeyCode::Char('+'));
    here.write("from the laptop");
    here.press(KeyCode::Enter);
    there.shows("from the laptop");
    let by = home.task(3).history[0].by.clone();
    assert_eq!(by.as_deref(), Some("laptop"));
    one.has_no_store();
    two.has_no_store();
}

/// `app` is on Home and on the laptop, `train` on the vps alone. Looking at the board for one of
/// them hides and shows, and sends nothing anywhere.
#[test]
fn a_device_looks_at_the_board_for_a_machine_and_retargets_nothing() {
    let home = HomeMachine::new(&["on the desk"]);
    let laptop = Laptop::named(&home, "laptop", Role::Editor);
    let vps = Laptop::named(&home, "vps", Role::Editor);
    let [on_laptop, on_vps] = [&laptop, &vps].map(|device| device.own.machine());
    // Both came by, so Home knows their machines.
    let mut there = vps.open(&home);
    let mut here = laptop.open(&home);
    let asked = Instant::now();
    while home.load().environments().len() < 2 {
        assert!(asked.elapsed() < WAIT, "a device's machine is not known");
        std::thread::sleep(Duration::from_millis(5));
    }
    home.change(|state| {
        let checkout = state.add_checkout("/w/app", Some(&on_laptop), "/src/app");
        checkout.expect("checkout");
        let train = state.add_neutral_project("train").expect("project");
        let checkout = state.add_checkout(&train, Some(&on_vps), "/srv/train");
        checkout.expect("checkout");
        for (title, path, pinned) in [
            ("shared work", "/w/app", None),
            ("pinned work", "/w/app", Some(&on_vps)),
            ("far work", train.as_str(), None),
        ] {
            let origin = ProvenanceOrigin::Manual;
            let id = state.create(title, None, project(path), origin, None);
            let id = id.expect("task");
            state.set_task_env(id, pinned.cloned()).expect("env");
            state.set_status(id, HumanStatus::Started).expect("start");
        }
    });
    let all = ["on the desk", "shared work", "pinned work", "far work"];
    here.shows("far work");
    let before = home.load();
    let look_at = |here: &mut Seat<RemoteBoardBackend>, machine: &str| -> Vec<&str> {
        here.press(KeyCode::Char('t'));
        here.press(KeyCode::Left);
        here.write(machine);
        here.press(KeyCode::Enter);
        let screen = here.screen();
        let shown = all.into_iter().filter(|title| screen.contains(title));
        shown.collect()
    };
    assert_eq!(look_at(&mut here, "laptop"), all[..3]);
    // Where it runs is on its row, also under another machine's view.
    let row = |here: &Seat<RemoteBoardBackend>, title: &str| {
        let screen = here.screen();
        let row = screen.lines().find(|row| row.contains(title));
        row.expect("a row").to_string()
    };
    assert!(row(&here, "pinned work").contains("app · vps"));
    assert!(!row(&here, "shared work").contains('·'));
    assert_eq!(look_at(&mut here, "vps"), [all[0], all[2], all[3]]);
    assert!(row(&here, "far work").contains("train · vps"));
    assert_eq!(look_at(&mut here, "box"), all[..3]);
    assert_eq!(look_at(&mut here, "all"), all);
    assert_eq!(
        home.load().tasks(),
        before.tasks(),
        "a view changes no task"
    );
    assert!(
        home.way.changes().is_empty(),
        "nor does it ask for a change"
    );

    // What is changed under it stays where it was, and so does what is made.
    look_at(&mut here, "vps");
    let pinned = home.task(3).id;
    here.select(pinned);
    here.ctrl('b');
    here.press(KeyCode::Esc);
    here.press(KeyCode::Char('+'));
    here.write("made here");
    here.press(KeyCode::Enter);
    assert_eq!(home.task(5).title, "made here");
    assert_eq!(home.task(5).env, None);
    assert_eq!(home.task(3).env.as_ref(), Some(&on_vps));

    // The one that left is said to be away.
    here.until("both are there", |screen| screen.contains("2/2 connected"));
    drop(there.session);
    there.events.0.clear();
    here.shows("vps offline");
    assert!(row(&here, "far work").contains("vps offline"));
    laptop.has_no_store();
}

/// The device's directory is a project of no board yet, or a clone of one that is there. Either
/// way it is known at Home with the first task that is saved in it, and not before.
#[test]
fn a_repository_of_a_device_becomes_a_project_with_its_first_task() {
    let clone = temp_dir("clone");
    let git = |args: &[&str]| {
        let mut git = crate::process::git_command(&clone);
        let status = git.args(args).status();
        assert!(status.expect("git").success(), "{args:?}");
    };
    git(&["init", "--quiet"]);
    let url = "https://git.example.com/acme/app.git";
    git(&["remote", "add", "origin", url]);
    for known in [false, true] {
        let home = HomeMachine::new(&["on the desk"]);
        if known {
            home.change(|state| {
                let origin = ProvenanceOrigin::Manual;
                let id = state.create("there already", None, project("/w/app"), origin, None);
                id.expect("task");
                let of = RepositoryOrigin::of_url(url).expect("an address");
                let set = state.set_project_origin("/w/app", of, false);
                set.expect("origin");
            });
        }
        let laptop = Laptop::named(&home, "laptop", Role::Editor);
        let backend = laptop.backend_in(&home, Some(&clone));
        let mut here = laptop.seat(backend, Opener::new(|_| Ok(())));
        if known {
            here.shows("there already");
        }
        let checkouts = || {
            let state = home.load();
            let records = state.projects().iter();
            let here = laptop.own.machine();
            let keys = records.filter(|(_, record)| record.checkouts.contains_key(&here));
            keys.map(|(key, _)| key.clone()).collect::<Vec<_>>()
        };
        assert_eq!(checkouts(), [""; 0], "looking is no reason to note it");
        for title in ["one", "two"] {
            here.press(KeyCode::Char('+'));
            here.write(title);
            here.press(KeyCode::Enter);
            here.shows(title);
        }
        let noted = checkouts();
        assert_eq!(noted.len(), 1, "known {known}: {noted:?}");
        assert_eq!(noted[0] == "/w/app", known);
        let state = home.load();
        for task in &state.tasks()[1 + usize::from(known)..] {
            assert_eq!(task.scope, project(&noted[0]), "{}", task.title);
        }
        assert_eq!(state.tasks().len(), 3 + usize::from(known));
        // One project in the list, under its name.
        let route = BoardDispatchRoute {
            area: Rect::new(0, 0, 100, 30),
            target: BoardIntentTarget::Outer,
        };
        here.intent(route, BoardIntent::SelectNavTab(NavTab::Projects));
        let screen = here.screen();
        assert!(
            !screen.contains("tsk-env") && !screen.contains("tsk-proj"),
            "{screen}"
        );
    }
    std::fs::remove_dir_all(&clone).expect("clean up");
}

/// A board stays open for days. The directory it was opened in may be another Home's by the time
/// something is added there.
#[test]
fn an_open_board_tells_its_home_of_no_directory_that_another_one_got_since() {
    let homes = ["work", "personal"].map(|name| {
        let home = HomeMachine::at(&format!("https://{name}.example.ts.net"), &["the first"]);
        (name, home)
    });
    let device = temp_dir("both");
    let [work, personal] = homes.each_ref().map(|(name, home)| {
        let own = home
            .way
            .join_beside(name, &home.dir, "laptop", Role::Owner, &device);
        let root = ClientRoot::new(&device);
        let at = root.resolve(Some(name)).expect("read").expect("a Home");
        // As a command there does: it leaves a copy of the board.
        let (mine, dir) = (own.clone(), at.home_dir.clone());
        let look = move || {
            let link = HomeLink::keeping(home.way.way(mine.clone()), name, &dir, &mine);
            assert!(link.opened_within(WAIT));
            link
        };
        drop(look());
        (home, own, at.home_dir, look)
    });
    let clone = temp_dir("canary");
    let mut git = crate::process::git_command(&clone);
    assert!(git.args(["init", "-q"]).status().expect("git").success());

    let (home, own, dir, look) = work;
    let place = Launch::of(&clone);
    let path = place.as_ref().expect("a place").place.path.clone();
    let guard = Guard::new(ClientRoot::new(&device), own.home_id.clone());
    let backend = RemoteBoardBackend::new(look(), &dir, own.machine(), place).guarded_by(guard);
    let state = backend.latest().expect("a live board");
    let add = |title: &str, scope: TaskScope| {
        let mut state = state.clone();
        let made = state.create(title, None, scope, ProvenanceOrigin::Manual, None);
        made.expect("a task");
        backend.merge_save(&mut state).map(drop)
    };
    let here = crate::scope::with_projects_elsewhere(true, || backend.snapshot(&state));
    assert_ne!(here.default_scope, TaskScope::Global, "it goes there");

    let (other, own, _, look) = personal;
    other.change(|state| {
        let key = state.add_neutral_project("Mine").expect("a project");
        let noted = state.add_checkout(&key, Some(&own.machine()), &path);
        assert!(noted.expect("a checkout"));
    });
    drop(look());
    let refused = add("lost", here.default_scope).expect_err("it is the other one's");
    let why = refused.to_string();
    assert!(why.contains("a project of personal"), "{why}");
    assert!(!home.way.heard().contains("canary"));
    assert_eq!(home.titles(), ["the first"]);
    // What is for the desk is none of that.
    add("on the desk", TaskScope::Global).expect("saved");
    assert_eq!(home.titles(), ["the first", "on the desk"]);
    for dir in [&device, &clone] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Whose undo it is, Home decides: only the owner's history is there.
#[test]
fn a_device_that_is_not_the_owners_takes_nothing_back() {
    let home = HomeMachine::new(&["the first"]);
    let laptop = Laptop::named(&home, "laptop", Role::Editor);
    let mut here = laptop.open(&home);
    here.shows("the first");
    here.ctrl('s');
    assert_eq!(home.status(1), HumanStatus::Started);
    here.ctrl('u');
    here.shows("undo works on box, or on a device of the owner's");
    assert_eq!(home.status(1), HumanStatus::Started);
}

/// Nothing is shown that nobody can vouch for: this machine keeps no copy.
#[test]
fn a_board_opens_without_its_home_once_it_was_there() {
    let home = HomeMachine::new(&["the first"]);
    let laptop = Laptop::new(&home);
    home.way.go_away();
    let backend = laptop.backend(&home);
    let away = backend.latest().expect_err("away").to_string();
    assert!(away.ends_with(OFFLINE), "{away}");
    assert!(backend.present().is_none());
    drop(backend);

    home.way.come_back();
    live_again(&laptop.backend(&home));
    home.way.go_away();
    let mut here = laptop.open(&home);
    here.shows("the first");
    here.shows(OFFLINE);
    laptop.has_no_store();
}

/// Home is there and says nothing. The board opens with what is kept, and follows Home once that has
/// answered.
#[test]
fn a_board_opens_while_its_home_says_nothing() {
    let home = HomeMachine::new(&["the first"]);
    let laptop = Laptop::new(&home);
    live_again(&laptop.backend(&home));
    home.way.hold_boards();
    let link = || {
        HomeLink::keeping(
            home.way.way(laptop.own.clone()),
            "box",
            &laptop.dir,
            &laptop.own,
        )
    };
    let open = || {
        let patience = Duration::from_millis(300);
        open_over(
            link(),
            laptop.own.machine(),
            laptop.dir.clone(),
            Launch::here(),
            patience,
        )
    };
    let board = open().unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(home.way.held_boards(), 1, "it is asked for");
    let model = crate::scope::with_projects_elsewhere(true, || model_elsewhere(&board, false));
    let mut here = Seat::at(board.backend, board.domain, model);
    let route = BoardDispatchRoute {
        area: Rect::new(0, 0, 100, 30),
        target: BoardIntentTarget::Outer,
    };
    // It opens in the project that this test runs in.
    here.intent(route, BoardIntent::SelectNavTab(NavTab::Desk));
    here.shows("the first");
    here.shows(OFFLINE);
    here.select(home.task(1).id);
    here.ctrl('s');
    here.shows("1 change to send");
    assert_eq!(home.status(1), HumanStatus::Open);

    home.way.let_boards_go();
    here.until("it is live", |screen| !screen.contains(OFFLINE));
    here.until("it is sent", |_| home.status(1) == HumanStatus::Started);
    here.until_status(1, HumanStatus::Started);
    drop(here);

    // With nothing kept there is no board to open.
    std::fs::remove_file(laptop.dir.join("mirror.json")).expect("a copy");
    home.way.hold_boards();
    let refused = open().map(drop).expect_err("no board").to_string();
    assert!(refused.contains("does not answer"), "{refused}");
    laptop.has_no_store();
}

/// A revoked device shows nothing more, and gets nothing back by leaving the network: neither the
/// board that is open nor one that is opened then.
#[test]
fn a_revoked_device_shows_no_board_without_a_network() {
    let home = HomeMachine::new(&["the first"]);
    let laptop = Laptop::new(&home);
    let backend = laptop.backend(&home);
    live_again(&backend);
    crate::cli::serve::revoke(&home.dir, "laptop").expect("revoked");
    let refused = |backend: &RemoteBoardBackend| {
        let asked = Instant::now();
        loop {
            if let Err(why) = backend.latest() {
                if why.to_string().contains("no longer lets this machine in") {
                    return;
                }
            }
            assert!(asked.elapsed() < WAIT, "it is still shown");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    refused(&backend);
    home.way.go_away();
    let dialled = Instant::now();
    // Long enough for a try that finds nobody.
    while dialled.elapsed() < Duration::from_secs(2) {
        let shown = backend.latest().expect_err("not shown").to_string();
        assert!(shown.contains("no longer lets this machine in"), "{shown}");
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(backend);

    let way = home.way.way(laptop.own.clone());
    let link = HomeLink::keeping(way, "box", &laptop.dir, &laptop.own);
    let opened = open_over(
        link,
        laptop.own.machine(),
        laptop.dir.clone(),
        Launch::here(),
        WAIT,
    );
    let why = opened.map(drop).expect_err("no board").to_string();
    assert!(why.contains("no longer lets this machine in"), "{why}");
}

/// Someone gave a worker's task to another machine. What the worker made on it without Home still
/// waits, and the board shows the task no more, also without Home.
#[test]
fn a_task_that_went_to_another_machine_never_comes_back() {
    let home = HomeMachine::new(&["for the laptop", "it stays"]);
    let laptop = Laptop::named(&home, "laptop", Role::Worker);
    let machine = laptop.own.machine();
    let ids = [1, 2].map(|number| home.task(number).id);
    let step = home.change(|state| {
        let named = state.register_environment(&machine, "laptop");
        named.expect("name");
        for id in ids {
            let on = Some(machine.clone());
            state.set_task_env(id, on).expect("env");
        }
        state.add_step(ids[0], "dig").expect("step")
    });
    let mut here = laptop.open(&home);
    here.shows("for the laptop");
    home.way.go_away();
    here.shows(OFFLINE);
    let mut state = here.session.domain.clone();
    state.toggle_step(ids[0], step).expect("step");
    here.session.store.merge_save(&mut state).expect("kept");
    here.shows("1 change to send");
    assert!(here.session.domain.get(ids[0]).expect("task").steps[0].done);

    home.change(|state| state.set_task_env(ids[0], None).expect("env"));
    home.way.come_back();
    here.until("it is gone", |screen| !screen.contains("for the laptop"));
    here.shows("1 change to send: box says");
    home.way.go_away();
    here.shows(OFFLINE);
    here.shows("it stays");
    here.shows("1 change to send");
    assert!(
        !here.screen().contains("for the laptop"),
        "{}",
        here.screen()
    );
    assert!(here.session.domain.get(ids[0]).is_none());
    let mut again = laptop.open(&home);
    again.shows("it stays");
    assert!(
        !again.screen().contains("for the laptop"),
        "{}",
        again.screen()
    );
}

/// The picker lists the tasks that Home has not numbered, says which are chosen, and takes them
/// away again: for a task of the board, and for the draft of one.
#[test]
fn the_picker_links_tasks_without_a_number() {
    let home = HomeMachine::new(&["the first"]);
    let laptop = Laptop::new(&home);
    let mut here = laptop.open(&home);
    here.shows("the first");
    home.way.go_away();
    here.shows(OFFLINE);
    let add = |here: &mut Seat<RemoteBoardBackend>, line: &str| {
        here.press(KeyCode::Char('+'));
        here.write(line);
        here.press(KeyCode::Enter);
        let task = here.session.domain.tasks().last().expect("a task").clone();
        (task.id, task.name().expect("a name").to_string())
    };
    let (dig, dug) = add(&mut here, "dig");
    let (plant, _) = add(&mut here, "plant");
    here.select(plant);
    let links = |here: &Seat<RemoteBoardBackend>, id| {
        let task = here.session.domain.get(id).expect("task");
        (task.after.clone(), task.after_ids.clone())
    };
    let route = || BoardDispatchRoute {
        area: Rect::new(0, 0, 100, 30),
        target: BoardIntentTarget::Outer,
    };
    let toggle = |here: &mut Seat<RemoteBoardBackend>, queries: &[&str]| {
        here.intent(route(), BoardIntent::OpenAfterPicker);
        for query in queries {
            for letter in query.chars() {
                here.intent(route(), BoardIntent::ListPickerQueryInsert(letter));
            }
            here.intent(route(), BoardIntent::AfterPickerPin);
        }
        let shown = here.screen();
        here.intent(route(), BoardIntent::ConfirmListPicker);
        shown
    };
    let shown = toggle(&mut here, &[&dug]);
    assert!(shown.contains(&format!("{dug} dig")), "{shown}");
    assert_eq!(
        links(&here, plant),
        (vec![], vec![dig]),
        "{}",
        here.screen()
    );
    // By its words as well, and what is there already stays.
    toggle(&mut here, &["first"]);
    assert_eq!(links(&here, plant), (vec![1], vec![dig]));
    // The second of the two that are chosen.
    here.intent(route(), BoardIntent::OpenAfterPicker);
    let shown = here.screen();
    for chosen in ["✓ T1 the first", &format!("✓ {dug} dig")] {
        assert!(shown.contains(chosen), "{shown}");
    }
    for intent in [
        BoardIntent::ListPickerNext,
        BoardIntent::AfterPickerPin,
        BoardIntent::ConfirmListPicker,
    ] {
        here.intent(route(), intent);
    }
    assert_eq!(links(&here, plant), (vec![1], vec![]), "it is taken away");

    // On the page, as a draft that is saved with the rest.
    here.ctrl('e');
    toggle(&mut here, &[&dug]);
    assert_eq!(links(&here, plant), (vec![1], vec![]), "a draft");
    here.intent(route(), BoardIntent::ConfirmEdit);
    assert_eq!(
        links(&here, plant),
        (vec![1], vec![dig]),
        "{}",
        here.screen()
    );
    here.shows(&format!("after T1, {dug}"));
    here.press(KeyCode::Esc);

    home.way.come_back();
    here.until("it is live again", |screen| !screen.contains(OFFLINE));
    here.shows("T3 plant");
    let mut after = home.task(3).after;
    after.sort();
    assert_eq!(after, [1, 2]);
}

/// The picker was opened without Home, which numbers the task before it is confirmed.
#[test]
fn the_picker_takes_away_a_task_that_home_numbered_meanwhile() {
    let home = HomeMachine::new(&["the first"]);
    let laptop = Laptop::new(&home);
    let mut here = laptop.open(&home);
    here.shows("the first");
    home.way.go_away();
    here.shows(OFFLINE);
    here.press(KeyCode::Char('+'));
    here.write("dig");
    here.press(KeyCode::Enter);
    let dug = here.session.domain.tasks().last().expect("a task").clone();
    let name = dug.name().expect("a name");
    here.press(KeyCode::Char('+'));
    here.write(&format!("plant !w {name}"));
    here.press(KeyCode::Enter);
    let plant = here.session.domain.tasks().last().expect("a task").clone();
    assert_eq!(plant.after_ids, [dug.id], "{}", here.screen());
    here.select(plant.id);
    let route = || BoardDispatchRoute {
        area: Rect::new(0, 0, 100, 30),
        target: BoardIntentTarget::Outer,
    };
    here.intent(route(), BoardIntent::OpenAfterPicker);
    here.shows(&format!("✓ {name} dig"));
    here.intent(route(), BoardIntent::AfterPickerPin);

    home.way.come_back();
    here.until("it is live again", |screen| !screen.contains(OFFLINE));
    here.shows("T3 plant");
    assert_eq!(home.task(3).after, [2], "as it was made");
    let task = here.session.domain.get(plant.id).expect("task");
    assert_eq!(task.after, [2], "{}", here.screen());

    here.intent(route(), BoardIntent::ConfirmListPicker);
    here.shows("T3 runs after nothing");
    let task = home.task(3);
    assert_eq!((task.after, task.after_ids), (vec![], vec![]));
}

/// `!w` with a name from here, on a draft that goes on on its own page.
#[test]
fn a_name_from_here_survives_expanding_a_quick_add() {
    let home = HomeMachine::new(&["the first"]);
    let laptop = Laptop::new(&home);
    let mut here = laptop.open(&home);
    here.shows("the first");
    home.way.go_away();
    here.shows(OFFLINE);
    here.press(KeyCode::Char('+'));
    here.write("dig");
    here.press(KeyCode::Enter);
    let dug = here.session.domain.tasks().last().expect("a task").clone();
    let name = dug.name().expect("a name").to_string();
    here.press(KeyCode::Char('+'));
    here.write(&format!("plant !w {name}"));
    here.press(KeyCode::Tab);
    here.shows(&format!("after {name}"));
    here.key(KeyCode::Enter, KeyModifiers::SHIFT);
    let last = here.session.domain.tasks().last().expect("a task").clone();
    assert_eq!(last.title, "plant", "{}", here.screen());
    assert_eq!(
        (&last.after[..], &last.after_ids[..]),
        (&[][..], &[dug.id][..])
    );
}

fn live_again(backend: &RemoteBoardBackend) -> DomainState {
    let asked = Instant::now();
    loop {
        // Without a link there is a board too, the one that is kept here.
        if let (Some(_), Ok(state)) = (backend.present(), backend.latest()) {
            return state;
        }
        assert!(asked.elapsed() < WAIT, "it never came back");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The board as it is at Home now, over a link.
fn fresh_again(backend: &RemoteBoardBackend) -> DomainState {
    live_again(backend);
    backend.fresh().expect("a live board")
}

/// Wait until Home is no more as it was `before`: it may still be at a change whose sender is gone.
fn landed(home: &HomeMachine, before: &DomainState) {
    let asked = Instant::now();
    let titles = |state: &DomainState| state.project_titles();
    loop {
        let now = home.load();
        if now.tasks() != before.tasks() || titles(&now) != titles(before) {
            return;
        }
        assert!(asked.elapsed() < WAIT, "it never got there");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Wait until the device shows the tasks as Home has them.
fn caught_up(home: &HomeMachine, backend: &RemoteBoardBackend) -> DomainState {
    let revisions = |state: &DomainState| -> Vec<_> {
        let tasks = state.tasks().iter();
        tasks.map(|task| (task.id, task.revision)).collect()
    };
    let asked = Instant::now();
    loop {
        let shown = live_again(backend);
        if revisions(&shown) == revisions(&home.load()) {
            return shown;
        }
        assert!(asked.elapsed() < WAIT, "it never caught up");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// An undo is of the one thing that the owner saw as the last, however often it is asked for.
#[test]
fn an_undo_whose_answer_is_lost_takes_back_one_thing() {
    for cut in [Cut::BeforeTheAnswer, Cut::BeforeTheSave] {
        let home = HomeMachine::new(&["the first", "the second"]);
        let laptop = Laptop::new(&home);
        let mut here = laptop.open(&home);
        here.shows("the first");
        for number in [1, 2] {
            here.select(home.task(number).id);
            here.ctrl('s');
            assert_eq!(home.status(number), HumanStatus::Started);
        }
        let before = home.load();
        let lost = |here: &mut Seat<RemoteBoardBackend>, before: &DomainState| {
            home.way.cut(cut);
            here.ctrl('u');
            here.shows("no answer from box; retry is safe");
            if cut == Cut::BeforeTheAnswer {
                landed(&home, before);
            }
            caught_up(&home, &here.session.store);
        };
        lost(&mut here, &before);
        here.ctrl('u');
        let statuses = [1, 2].map(|number| home.status(number));
        assert_eq!(
            statuses,
            [HumanStatus::Started, HumanStatus::Open],
            "{cut:?}: {}",
            here.screen()
        );
        // Asked for anew, it is the one before.
        caught_up(&home, &here.session.store);
        here.ctrl('u');
        assert_eq!(home.status(1), HumanStatus::Open, "{cut:?}");

        // What is done after a lost one is what the next is for.
        here.ctrl('s');
        let before = home.load();
        lost(&mut here, &before);
        here.select(home.task(2).id);
        here.ctrl('s');
        assert_eq!(home.status(2), HumanStatus::Started, "{}", here.screen());
        here.ctrl('u');
        assert_eq!(home.status(2), HumanStatus::Open, "{}", here.screen());
    }
}

#[test]
fn an_undo_never_takes_back_what_was_done_at_home_meanwhile() {
    let home = HomeMachine::new(&["the first", "the second"]);
    let laptop = Laptop::new(&home);
    let backend = laptop.backend(&home);
    let start = |state: &mut DomainState, number: u64| {
        let id = state.task_by_number(number).expect("task").id;
        state.set_status(id, HumanStatus::Started).expect("start");
        let undo = state.push_start_undo(id, HumanStatus::Open);
        undo.expect("undoable");
    };
    let mut state = backend.latest().expect("a live board");
    start(&mut state, 1);
    backend.merge_save(&mut state).expect("saved");

    // The board with it is on its way when the key is pressed, and comes a moment after Home
    // refused.
    home.way.hold_boards();
    home.change(|state| start(state, 2));
    let sent = home.way.changes().len();
    let way = home.way.clone();
    let comes = std::thread::spawn(move || {
        while way.changes().len() == sent {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(500));
        way.let_boards_go();
    });
    let refused = backend
        .undo(&mut state)
        .expect_err("another one is the last");
    let shown = backend.latest().expect("live");
    assert_eq!(
        shown.task_by_number(2).expect("T2").status,
        HumanStatus::Started,
        "what the next undo is for shows by then"
    );
    comes.join().expect("it comes");
    assert!(
        refused.to_string().contains("meanwhile; look again"),
        "{refused}"
    );
    assert_eq!(
        [1, 2].map(|number| home.status(number)),
        [HumanStatus::Started; 2]
    );

    backend.undo(&mut state).expect("undone");
    assert_eq!(home.status(1), HumanStatus::Started);
    assert_eq!(home.status(2), HumanStatus::Open);
}

/// What a delete notice has to click.
const OFFERS_UNDO: &str = "ctrl+u undo";

/// `T1` is ready and `T2` was deleted right after, on the board of a device with this one Home. The notice shows.
fn deleted_on(home: &HomeMachine, laptop: &Laptop) -> (Seat<RemoteBoardBackend>, (u16, u16)) {
    let mut here = laptop.open(home);
    here.shows("the second");
    here.select(home.task(1).id);
    here.ctrl('n');
    here.select(home.task(2).id);
    here.ctrl('x');
    here.ctrl('x');
    assert_eq!(deleted(home), [false, true], "{}", here.screen());
    let screen = here.screen();
    let mut rows = screen.lines().enumerate();
    let (row, line) = rows
        .find(|(_, line)| line.contains(OFFERS_UNDO))
        .expect("a notice");
    let before = line.split(OFFERS_UNDO).next().expect("the start");
    (here, (before.chars().count() as u16 + 1, row as u16))
}

/// Which of the two tasks are deleted. One may be in the trash by then.
fn deleted(home: &HomeMachine) -> [bool; 2] {
    let state = home.load();
    [1, 2].map(|number| {
        let task = state.task_by_number(number);
        task.is_none_or(|task| task.soft_deleted)
    })
}

fn click(here: &mut Seat<RemoteBoardBackend>, (column, row): (u16, u16)) {
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        here.events.0.push_back(Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
        here.step();
        here.step();
    }
}

#[test]
fn keeping_mine_takes_down_the_delete_notice() {
    settle_after_delete('m', "the first, mine");
}

#[test]
fn keeping_home_takes_down_the_delete_notice() {
    settle_after_delete('h', "theirs");
}

fn settle_after_delete(key: char, title: &str) {
    let home = HomeMachine::new(&["the first", "the second"]);
    let laptop = Laptop::new(&home);
    let mut here = laptop.open(&home);
    in_conflict(&home, &mut here, || home.retitle("theirs"));
    here.select(home.task(2).id);
    here.ctrl('x');
    here.ctrl('x');
    here.session.model.hold_delete_notice();
    here.shows(OFFERS_UNDO);
    assert!(here.session.store.has_delete_to_undo());
    open_card(&mut here);
    assert_eq!(here.session.model.delete_notice(), Some("the second"));
    here.press(KeyCode::Char(key));
    assert!(!here.session.store.has_delete_to_undo());
    assert_eq!(here.session.model.delete_notice(), None, "{key}");
    assert!(!here.screen().contains(OFFERS_UNDO), "{}", here.screen());
    until_settled(&laptop, &mut here);
    assert_eq!(home.task(1).title, title);
    assert_eq!(deleted(&home), [false, true]);
}

#[test]
fn a_retried_delete_without_a_known_entry_offers_no_undo() {
    let home = HomeMachine::new(&["the first", "the second"]);
    let laptop = Laptop::new(&home);
    let mut here = laptop.open(&home);
    here.shows("the second");
    here.select(home.task(2).id);
    here.ctrl('x');
    home.way.cut(Cut::BeforeTheSave);
    here.ctrl('x');
    here.shows("no answer from box; retry is safe");
    assert_eq!(deleted(&home), [false, false]);
    live_again(&here.session.store);
    here.press(KeyCode::Char('r'));
    assert!(
        !here.session.model.owns_save_recovery(),
        "{}",
        here.screen()
    );
    assert_eq!(deleted(&home), [false, true]);
    assert_eq!(
        here.session.store.take_history(),
        [crate::app::backend::Past::Done {
            entry: None,
            is_delete: true
        }]
    );
    assert!(!here.session.store.has_delete_to_undo());
    assert_eq!(here.session.model.delete_notice(), None);
    assert!(!here.screen().contains(OFFERS_UNDO), "{}", here.screen());
}

/// The click is for the delete that the notice names, and leaves what was done before it.
#[test]
fn a_click_on_a_delete_notice_brings_that_task_back() {
    let home = HomeMachine::new(&["the first", "the second"]);
    let laptop = Laptop::new(&home);
    let (mut here, at) = deleted_on(&home, &laptop);
    assert!(here.session.store.has_delete_to_undo());
    click(&mut here, at);
    here.shows("undone: delete");
    assert!(!here.screen().contains(OFFERS_UNDO), "{}", here.screen());
    assert_eq!(deleted(&home), [false, false]);
    click(&mut here, at);
    assert_eq!(home.status(1), HumanStatus::Ready, "{}", here.screen());
}

/// Another terminal did something since. The click takes nothing back and the notice goes. `ctrl+u` still is for
/// the last thing that was done, whoever did it.
#[test]
fn a_click_on_a_delete_notice_is_never_for_what_was_done_since() {
    for by_key in [false, true] {
        let home = HomeMachine::new(&["the first", "the second"]);
        let laptop = Laptop::new(&home);
        let (mut here, at) = deleted_on(&home, &laptop);
        let id = home.task(1).id;
        let started = HumanStatus::Started;
        home.change(|state| state.change_status(&[id], started, false).map(drop))
            .expect("status");
        here.until_status(1, started);
        if by_key {
            here.ctrl('u');
            here.shows("undone: status");
            assert_eq!(home.status(1), HumanStatus::Ready);
        } else {
            click(&mut here, at);
            here.shows("something else was done since; press ctrl+u to undo it");
            assert_eq!(home.status(1), started);
        }
        assert!(!here.screen().contains(OFFERS_UNDO), "{}", here.screen());
        assert_eq!(deleted(&home), [false, true]);
        let before = home.load();
        click(&mut here, at);
        here.intent(
            BoardDispatchRoute {
                area: Rect::new(0, 0, 100, 30),
                target: BoardIntentTarget::Outer,
            },
            BoardIntent::UndoDelete,
        );
        here.shows("that delete is not undone from here any more");
        assert_eq!(home.load().tasks(), before.tasks(), "{}", here.screen());
        if !by_key {
            here.ctrl('u');
            assert_eq!(home.status(1), HumanStatus::Ready, "{}", here.screen());
        }
        assert_eq!(deleted(&home), [false, true]);
    }
}

/// On the board of this machine the click is what `ctrl+u` is, with what another terminal did since and without.
#[test]
fn a_click_on_a_delete_notice_of_a_local_board_is_the_key() {
    for is_changed in [false, true] {
        let outcome = [BoardIntent::Undo, BoardIntent::UndoDelete].map(|intent| {
            let home = HomeMachine::new(&["the first", "the second"]);
            let mut here = at_home(&home);
            here.shows("the second");
            here.select(home.task(2).id);
            here.ctrl('x');
            here.ctrl('x');
            assert_eq!(deleted(&home), [false, true]);
            assert!(here.screen().contains(OFFERS_UNDO), "{}", here.screen());
            if is_changed {
                let id = home.task(1).id;
                let ready = HumanStatus::Ready;
                home.change(|state| state.change_status(&[id], ready, false).map(drop))
                    .expect("status");
            }
            let route = BoardDispatchRoute {
                area: Rect::new(0, 0, 100, 30),
                target: BoardIntentTarget::Outer,
            };
            here.session.dispatch(route, intent);
            let said = here.session.model.message().map(str::to_string);
            let offers = here.session.model.delete_notice().is_some();
            (home.status(1), deleted(&home), said, offers)
        });
        assert_eq!(outcome[0], outcome[1], "changed: {is_changed}");
        if !is_changed {
            assert_eq!(outcome[1].1, [false, false]);
        }
    }
}

/// Nobody answered, or nobody is there. The notice stays for as long as it would, and the next click is for the
/// same delete.
#[test]
fn a_click_on_a_delete_notice_that_got_no_answer_is_tried_again() {
    for cut in [Some(Cut::BeforeTheSave), Some(Cut::BeforeTheAnswer), None] {
        let home = HomeMachine::new(&["the first", "the second"]);
        let laptop = Laptop::new(&home);
        let (mut here, at) = deleted_on(&home, &laptop);
        match cut {
            Some(cut) => {
                let before = home.load();
                home.way.cut(cut);
                click(&mut here, at);
                here.shows("no answer from box; retry is safe");
                if cut == Cut::BeforeTheAnswer {
                    landed(&home, &before);
                }
            }
            None => {
                home.way.go_away();
                here.shows(OFFLINE);
                click(&mut here, at);
                here.shows("undo needs Home");
                assert_eq!(deleted(&home), [false, true]);
            }
        }
        assert!(
            here.session.model.delete_notice().is_some(),
            "{cut:?}: {}",
            here.screen()
        );
        home.way.come_back();
        here.until("online", |screen| !screen.contains(OFFLINE));
        live_again(&here.session.store);
        // The notice may be gone by its own time.
        here.intent(
            BoardDispatchRoute {
                area: Rect::new(0, 0, 100, 30),
                target: BoardIntentTarget::Outer,
            },
            BoardIntent::UndoDelete,
        );
        assert_eq!(deleted(&home), [false, false], "{cut:?}: {}", here.screen());
        assert_eq!(here.session.model.delete_notice(), None);
        assert_eq!(home.status(1), HumanStatus::Ready, "{cut:?}");
    }
}

/// It never got there, and by the second try something newer is on top of what it was for.
#[test]
fn a_lost_undo_is_not_made_of_something_newer() {
    let home = HomeMachine::new(&["the first", "the second"]);
    let laptop = Laptop::new(&home);
    let backend = laptop.backend(&home);
    let started = |state: &mut DomainState, number: u64| {
        let id = state.task_by_number(number).expect("task").id;
        state.set_status(id, HumanStatus::Started).expect("start");
        let undo = state.push_start_undo(id, HumanStatus::Open);
        undo.expect("undoable");
    };
    home.change(|state| started(state, 1));
    let mut state = caught_up(&home, &backend);
    home.way.cut(Cut::BeforeTheSave);
    let lost = backend.undo(&mut state).expect_err("no answer");
    assert!(lost.to_string().contains("retry is safe"), "{lost}");
    home.change(|state| started(state, 2));
    caught_up(&home, &backend);

    let sent = home.way.changes().len();
    let refused = backend.undo(&mut state).expect_err("not that one");
    let refused = refused.to_string();
    assert!(refused.contains("meanwhile; look again"), "{refused}");
    assert_eq!(home.way.changes().len(), sent, "nothing is asked for");
    let statuses = || [1, 2].map(|number| home.status(number));
    assert_eq!(statuses(), [HumanStatus::Started; 2]);

    // It has been seen now, and the next one is for that.
    backend.undo(&mut state).expect("undone");
    assert_eq!(statuses(), [HumanStatus::Started, HumanStatus::Open]);
}

/// A project's title has no revision that tells whether it was changed since.
#[test]
fn a_title_whose_answer_was_lost_never_takes_the_place_of_a_later_one() {
    let home = HomeMachine::new(&[]);
    let app = "/w/app";
    home.change(|state| {
        let origin = ProvenanceOrigin::Manual;
        state.create("one", None, project(app), origin, None)
    })
    .expect("task");
    let laptop = Laptop::new(&home);
    let title = || home.load().project_title(app).map(str::to_string);
    // What the owner does at Home between the two tries, and the title that then stays.
    let cases = [
        (Cut::BeforeTheAnswer, None, "ours"),
        (Cut::BeforeTheSave, None, "ours"),
        (Cut::BeforeTheAnswer, Some("theirs"), "theirs"),
        (Cut::BeforeTheSave, Some("theirs"), "theirs"),
        // Back to what it was before. The title alone looks as if nothing had happened.
        (Cut::BeforeTheAnswer, Some("before"), "before"),
    ];
    for (cut, meanwhile, stays) in cases {
        let taken = meanwhile.is_none();
        home.change(|state| state.set_project_title(app, "before").map(drop))
            .expect("title");
        let backend = laptop.backend(&home);
        let mut state = fresh_again(&backend);
        assert!(state.set_project_title(app, "ours").expect("title"));
        let before = home.load();
        home.way.cut(cut);
        backend.merge_save(&mut state).expect_err("no answer");
        if cut == Cut::BeforeTheAnswer {
            landed(&home, &before);
        }
        if let Some(title) = meanwhile {
            let changed = home.change(|state| state.set_project_title(app, title));
            changed.expect("title");
        }
        live_again(&backend);
        // Again and again: a refusal does not wear off.
        for _ in 0..2 {
            let saved = backend.merge_save(&mut state.clone());
            assert_eq!(saved.is_ok(), taken, "{cut:?} {stays}: {saved:?}");
            assert_eq!(title().as_deref(), Some(stays), "{cut:?}");
        }
        if !taken {
            // Decided on anew, it is another change.
            let mut state = fresh_again(&backend);
            assert!(state.set_project_title(app, "ours").expect("title"));
            backend.merge_save(&mut state).expect("a new try");
            assert_eq!(title().as_deref(), Some("ours"));
        }
    }
}

/// The news came, and the board could not be read just then. No other news follows.
#[test]
fn a_board_that_could_not_be_loaded_is_asked_for_again() {
    let home = HomeMachine::new(&["the first"]);
    let laptop = Laptop::new(&home);
    let mut here = laptop.open(&home);
    here.shows("the first");
    home.way.refuse_a_board();
    home.change(|state| {
        let id = state.task_by_number(1).expect("T1").id;
        state.set_status(id, HumanStatus::Started).expect("start");
    });
    here.shows("read-only · the store is busy");
    here.until_status(1, HumanStatus::Started);
    here.until("it is live again", |screen| !screen.contains("read-only"));
    assert_eq!(home.way.dialled(), 1, "over the same link");
}

/// Home signs what a device says in its own way and by its own clock. It is the same all the same.
#[test]
fn a_hand_back_whose_answer_is_lost_is_there_once() {
    let home = HomeMachine::new(&["the first"]);
    let laptop = Laptop::named(&home, "laptop", Role::Editor);
    let backend = laptop.backend(&home);
    let first = home.task(1).id;
    let block = BlockDraft {
        why: Some("which one?".into()),
        ..BlockDraft::default()
    };
    let review = ReviewDraft::from_input(Some("all of it"), &["try it".into()], None, BlockOn::You)
        .expect("draft");
    type Step<'a> = (&'a str, &'a dyn Fn(&mut DomainState));
    let steps: [Step<'_>; 5] = [
        ("a block", &|state| {
            state.block(first, block.clone(), OWNER).expect("block");
        }),
        ("a reply", &|state| {
            state.reply(first, "the left one", OWNER).expect("reply");
        }),
        ("another reply", &|state| {
            state.reply(first, "go on", OWNER).expect("reply");
        }),
        ("a start that closes it", &|state| {
            let started = state.set_status_by(first, HumanStatus::Started, OWNER);
            started.expect("start");
        }),
        ("a review", &|state| {
            state.review(first, review.clone(), OWNER).expect("review");
        }),
    ];
    for (what, change) in steps {
        let mut state = caught_up(&home, &backend);
        let before = home.load();
        change(&mut state);
        home.way.cut(Cut::BeforeTheAnswer);
        let lost = backend.merge_save(&mut state).expect_err("no answer");
        assert!(lost.to_string().contains("retry is safe"), "{what}: {lost}");
        landed(&home, &before);
        caught_up(&home, &backend);
        let saved = home.load();
        let sent = home.way.changes().len();
        let again = backend.merge_save(&mut state);
        assert!(again.is_ok(), "{what}: {again:?}");
        assert_eq!(home.way.changes().len(), sent, "{what} was sent again");
        assert_eq!(home.load().tasks(), saved.tasks(), "{what}");
    }
    let task = home.task(1);
    let block = &task.past_blocks[0];
    let replies: Vec<_> = block
        .replies
        .iter()
        .map(|it| (&*it.by, &*it.text))
        .collect();
    assert_eq!(replies, [("laptop", "the left one"), ("laptop", "go on")]);
    assert_eq!(task.block.expect("a review").by, "laptop");

    // What someone else said meanwhile is not taken for it.
    let mut state = caught_up(&home, &backend);
    state.reply(first, "mine", OWNER).expect("reply");
    home.change(|state| state.reply(first, "theirs", OWNER).map(drop))
        .expect("reply");
    fresh_again(&backend);
    let refused = backend.merge_save(&mut state).expect_err("overtaken");
    assert!(refused.to_string().contains("changed"), "{refused}");
}

/// Two people may well say the same. Each of them has to hear whether it was saved.
#[test]
fn the_same_words_of_someone_else_are_not_ones_own() {
    let home = HomeMachine::new(&["the first"]);
    let first = home.change(|state| {
        let id = state.task_by_number(1).expect("T1").id;
        let block = BlockDraft {
            why: Some("shall I?".into()),
            ..BlockDraft::default()
        };
        state.block(id, block, "claude").expect("block");
        id
    });
    let laptop = |name, role| Laptop::named(&home, name, role);
    let editors = [laptop("one", Role::Editor), laptop("two", Role::Editor)];
    // Home signs both of these the same.
    let owners = [laptop("three", Role::Owner), laptop("four", Role::Owner)];
    let yes = |state: &mut DomainState| {
        state.reply(first, "yes", OWNER).expect("reply");
    };
    let start = |state: &mut DomainState| {
        let started = state.set_status_by(first, HumanStatus::Started, OWNER);
        started.expect("start");
    };
    let block = |state: &mut DomainState| {
        let block = BlockDraft {
            why: Some("which one?".into()),
            ..BlockDraft::default()
        };
        state.block(first, block, OWNER).expect("block");
    };
    let signed = || -> Vec<String> {
        let task = home.task(1);
        let record = task.block.as_ref().or(task.past_blocks.last());
        let replies = record.expect("a block").replies.iter();
        replies.map(|reply| reply.by.clone()).collect()
    };
    let overtaken = |backend: &RemoteBoardBackend, state: &mut DomainState| {
        fresh_again(backend);
        let refused = backend.merge_save(state).expect_err("not saved");
        assert!(refused.to_string().contains("changed"), "{refused}");
    };

    // The first try, made on what was there before the other one.
    for ([fast, slow], says) in [(&editors, "one"), (&owners, OWNER)] {
        let [fast, slow] = [fast, slow].map(|device| device.backend(&home));
        let [mut quick, mut late] = [&fast, &slow].map(|it| caught_up(&home, it));
        yes(&mut quick);
        yes(&mut late);
        fast.merge_save(&mut quick).expect("saved");
        let before = signed();
        assert_eq!(before.last().map(String::as_str), Some(says));
        overtaken(&slow, &mut late);
        assert_eq!(signed(), before, "and nobody is told that it was");
    }

    // A second try, of what never got there.
    let [fast, slow] = [&editors[0], &editors[1]].map(|device| device.backend(&home));
    for change in [&yes as &dyn Fn(&mut DomainState), &start, &block] {
        let [mut quick, mut late] = [&fast, &slow].map(|it| caught_up(&home, it));
        change(&mut quick);
        change(&mut late);
        home.way.cut(Cut::BeforeTheSave);
        let lost = slow.merge_save(&mut late).expect_err("no answer");
        assert!(lost.to_string().contains("retry is safe"), "{lost}");
        fast.merge_save(&mut quick).expect("saved");
        caught_up(&home, &slow);
        let before = home.load();
        overtaken(&slow, &mut late);
        overtaken(&slow, &mut late);
        assert_eq!(home.load().tasks(), before.tasks());
    }
    let task = home.task(1);
    let [closed] = &task.past_blocks[..] else {
        panic!("{:?}", task.past_blocks);
    };
    let replies = closed.replies.iter().map(|reply| &*reply.by);
    assert_eq!(replies.collect::<Vec<_>>(), ["one", OWNER, "one"]);
    assert_eq!(closed.closed_by.as_deref(), Some("one"));
    assert_eq!(task.block.expect("a block").by, "one");
}

/// Home signs what two devices of the owner's say the same way. It is not the same for that.
#[test]
fn two_owners_who_say_the_same_both_hear_what_became_of_it() {
    let home = HomeMachine::new(&["the first"]);
    let first = home.task(1).id;
    let ask = |state: &mut DomainState| {
        let block = BlockDraft {
            why: Some("which one?".into()),
            ..BlockDraft::default()
        };
        state.block(first, block, OWNER).expect("block");
    };
    let bare = |state: &mut DomainState| {
        let blocked = state.set_status_by(first, HumanStatus::Blocked, OWNER);
        blocked.expect("block");
    };
    let yes = |state: &mut DomainState| {
        state.reply(first, "yes", OWNER).expect("reply");
    };
    let review = |state: &mut DomainState| {
        let done = ReviewDraft::from_input(Some("all of it"), &[], None, BlockOn::You);
        let done = done.expect("draft");
        state.review(first, done, OWNER).expect("review");
    };
    let start = |state: &mut DomainState| {
        let started = state.set_status_by(first, HumanStatus::Started, OWNER);
        started.expect("start");
    };
    let owners = ["one", "two"].map(|name| Laptop::named(&home, name, Role::Owner));
    let [slow, fast] = [&owners[0], &owners[1]].map(|device| device.backend(&home));
    type Step<'a> = (&'a str, &'a dyn Fn(&mut DomainState));
    let steps: [Step<'_>; 4] = [
        ("a block", &ask),
        ("a reply", &yes),
        ("a review", &review),
        ("a block without words", &bare),
    ];
    for (what, say) in steps {
        // It never got there, and the other one says it.
        let [mut mine, mut theirs] = [&slow, &fast].map(|it| caught_up(&home, it));
        say(&mut mine);
        say(&mut theirs);
        home.way.cut(Cut::BeforeTheSave);
        slow.merge_save(&mut mine).expect_err("no answer");
        fast.merge_save(&mut theirs).expect("saved");
        let before = home.load();
        for _ in 0..2 {
            caught_up(&home, &slow);
            let refused = slow.merge_save(&mut mine).expect_err("it is not there");
            assert!(refused.to_string().contains("changed"), "{what}: {refused}");
        }
        assert_eq!(home.load().tasks(), before.tasks(), "{what}");
        if what != "a reply" {
            // Out of it, for the same once more.
            home.change(start);
        }

        // What did get there is one's own.
        let mut mine = caught_up(&home, &slow);
        let before = home.load();
        say(&mut mine);
        home.way.cut(Cut::BeforeTheAnswer);
        slow.merge_save(&mut mine).expect_err("no answer");
        landed(&home, &before);
        caught_up(&home, &slow);
        let saved = home.load();
        let sent = home.way.changes().len();
        let again = slow.merge_save(&mut mine);
        assert!(again.is_ok(), "{what}: {again:?}");
        assert_eq!(home.way.changes().len(), sent, "{what} was sent again");
        assert_eq!(home.load().tasks(), saved.tasks(), "{what}");
    }
    let task = home.task(1);
    let replies = task.past_blocks.iter().flat_map(|record| &record.replies);
    let says: Vec<_> = replies.map(|it| (&*it.by, &*it.text)).collect();
    assert_eq!(says, [(OWNER, "yes"); 2]);
}

/// A name taken off the assignee picker, or a title, looks the same each time it is done.
#[test]
fn an_undo_is_not_made_of_the_same_thing_done_again() {
    let home = HomeMachine::new(&[]);
    let app = "/w/app";
    home.change(|state| {
        let origin = ProvenanceOrigin::Manual;
        let id = state.create("one", None, project(app), origin, None);
        state.set_project_title(app, "before").expect("title");
        assert!(state.hide_assignee("dana"));
        id.expect("task");
    });
    let laptop = Laptop::new(&home);
    let backend = laptop.backend(&home);
    let title = || home.load().project_title(app).map(str::to_string);
    let hidden = || home.load().hidden_assignees().contains("sam");

    // The undo landed, and only its answer was lost.
    let mut state = fresh_again(&backend);
    assert!(state.set_project_title(app, "after").expect("title"));
    backend.merge_save(&mut state).expect("saved");
    let before = home.load();
    home.way.cut(Cut::BeforeTheAnswer);
    backend.undo(&mut state).expect_err("no answer");
    landed(&home, &before);
    assert_eq!(title().as_deref(), Some("before"));
    // Another device of the owner's, so that Home notes it in the same way.
    let tablet = Laptop::named(&home, "tablet", Role::Owner);
    let other = tablet.backend(&home);
    let mut theirs = fresh_again(&other);
    assert!(theirs.set_project_title(app, "after").expect("title"));
    other.merge_save(&mut theirs).expect("saved");
    live_again(&backend);
    let sent = home.way.changes().len();
    backend.undo(&mut state).expect("nothing more to undo");
    assert_eq!(title().as_deref(), Some("after"), "that is someone else's");
    assert_eq!(home.way.changes().len(), sent);

    // It was undone and done again after this device saw it.
    home.change(|state| assert!(state.hide_assignee("sam")));
    fresh_again(&backend);
    let store = home.store();
    home.way.meanwhile(move || {
        let changed = store.locked_transition(|state| {
            state.undo().expect("undone");
            assert!(!state.hidden_assignees().contains("sam"));
            assert!(state.hide_assignee("sam"));
            Ok(())
        });
        changed.expect("save");
    });
    let refused = backend.undo(&mut state).expect_err("another one");
    let refused = refused.to_string();
    assert!(refused.contains("meanwhile; look again"), "{refused}");
    assert!(hidden(), "that is a later one");
    // Seen by now.
    backend.undo(&mut state).expect("undone");
    assert!(!hidden());
}

/// Whether it came through is known only of the board that was looked at. By the time that a
/// second try gets there it may be another one.
#[test]
fn a_title_is_sent_again_only_for_the_board_that_was_looked_at() {
    for cut in [Cut::BeforeTheAnswer, Cut::BeforeTheSave] {
        let home = HomeMachine::new(&[]);
        let app = "/w/app";
        home.change(|state| {
            let origin = ProvenanceOrigin::Manual;
            let id = state.create("one", None, project(app), origin, None);
            id.expect("task");
            state.set_project_title(app, "before").expect("title");
        });
        let laptop = Laptop::new(&home);
        let backend = laptop.backend(&home);
        let title = || home.load().project_title(app).map(str::to_string);
        let mut state = fresh_again(&backend);
        assert!(state.set_project_title(app, "ours").expect("title"));
        let before = home.load();
        home.way.cut(cut);
        backend.merge_save(&mut state).expect_err("no answer");
        if cut == Cut::BeforeTheAnswer {
            landed(&home, &before);
        }
        live_again(&backend);

        // Whatever would be sent now finds the title as it was at first.
        let store = home.store();
        home.way.meanwhile(move || {
            let changed = store.locked_transition(|state| {
                for title in ["theirs", "before"] {
                    state.set_project_title(app, title).expect("title");
                }
                Ok(())
            });
            changed.expect("save");
        });
        let sent = home.way.changes().len();
        let again = backend.merge_save(&mut state);
        let sent = home.way.changes().len() - sent;
        match cut {
            Cut::BeforeTheAnswer => {
                assert!(again.is_ok(), "{again:?}");
                assert_eq!(sent, 0, "it is there");
                assert_eq!(title().as_deref(), Some("ours"));
            }
            Cut::BeforeTheSave => {
                let refused = again.expect_err("another board").to_string();
                assert!(refused.contains("look again"), "{refused}");
                assert_eq!(sent, 1);
                assert_eq!(title().as_deref(), Some("before"), "theirs");
            }
        }
    }
}

/// With named Homes the settings are the machine's and the key is the Home's. The one of another Home,
/// or one that is left in the state directory, signs nothing here.
#[test]
fn the_board_of_a_named_home_signs_with_the_key_of_that_home_alone() {
    let home = HomeMachine::new(&[]);
    let laptop = Laptop::new(&home);
    let machine = temp_dir("machine");
    std::fs::write(
        machine.join("config.toml"),
        "[board]\ngroup = \"nonsense\"\n",
    )
    .expect("write");
    // Its machine is on the board from now on.
    drop(laptop.open(&home));
    let id = home.change(|state| {
        let origin = ProvenanceOrigin::Manual;
        let created = state.create("greet", None, project("/w/app"), origin, None);
        let id = created.expect("task");
        let assigned = state.assign(id, Some(Assignee::agent("claude")));
        assigned.expect("assign");
        let machine = Some(laptop.own.machine());
        state.set_task_env(id, machine).expect("env");
        id
    });
    crate::signing::OwnerKey::read_or_make(&machine).expect("key");
    let backend = laptop.backend(&home).with_settings_in(machine.clone());
    let mut here = laptop.seat(backend, Opener::new(|_| Ok(())));
    here.shows("nonsense");
    let app = Some(PathBuf::from("/w/app"));
    here.session.model.set_selected_project(app);
    here.shows("greet");
    here.select(id);
    let route = BoardDispatchRoute {
        area: Rect::new(0, 0, 100, 30),
        target: BoardIntentTarget::Focused,
    };
    here.intent(route, BoardIntent::ApproveLaunch);
    here.shows("you have no key on this machine");
    assert_eq!(home.load().launch_approved(id), Some(false));
    let own = crate::signing::OwnerKey::read_or_make(&laptop.dir).expect("key");
    here.intent(route, BoardIntent::ApproveLaunch);
    here.shows("approved T1 for laptop");
    let kept = home.task(1).approval.expect("on the board");
    crate::signing::verify(&kept, &[own.public()]).expect("signed with the Home's own");
    let _ = std::fs::remove_dir_all(&machine);
}

/// The owner signs with the key of the machine that they sit at, on Home and on a device alike. An
/// edit after that takes the word back.
#[test]
fn a_launch_on_another_machine_is_approved_on_either_board() {
    let home = HomeMachine::new(&[]);
    let laptop = Laptop::new(&home);
    // Its machine is on the board from now on.
    let mut here = laptop.open(&home);
    let id = home.change(|state| {
        let origin = ProvenanceOrigin::Manual;
        let created = state.create("greet", None, project("/w/app"), origin, None);
        let id = created.expect("task");
        let assigned = state.assign(id, Some(Assignee::agent("claude")));
        assigned.expect("assign");
        let machine = Some(laptop.own.machine());
        state.set_task_env(id, machine).expect("env");
        id
    });
    let offered = |model: &BoardModel| {
        let commands = model.available_commands().into_iter();
        commands
            .filter(|command| command.label == "approve launch")
            .count()
    };

    let app = || Some(PathBuf::from("/w/app"));
    here.session.model.set_selected_project(app());
    here.shows("greet");
    here.select(id);
    assert_eq!(offered(&here.session.model), 1);
    let route = BoardDispatchRoute {
        area: Rect::new(0, 0, 100, 30),
        target: BoardIntentTarget::Focused,
    };
    let intent = BoardIntent::ApproveLaunch;
    here.intent(route, intent.clone());
    here.shows("you have no key on this machine");
    assert_eq!(home.load().launch_approved(id), Some(false));
    let theirs = crate::signing::OwnerKey::read_or_make(&laptop.dir).expect("key");
    here.intent(route, intent.clone());
    here.shows("approved T1 for laptop");
    let kept = home.task(1).approval.expect("on the board");
    let read = crate::signing::verify(&kept, &[theirs.public()]).expect("signed there");
    assert_eq!(read.task_id, id);
    assert_eq!(home.load().launch_approved(id), Some(true));
    assert_eq!(offered(&here.session.model), 0, "nothing is missing");
    assert_eq!(home.status(1), HumanStatus::Open, "it is no start");
    laptop.has_no_store();

    let title = crate::domain::TaskEdit {
        title: Some("greet everyone".into()),
        ..Default::default()
    };
    home.change(|state| state.edit_task(id, &title).expect("edit"));
    assert_eq!(home.load().launch_approved(id), Some(false));
    let own = crate::signing::OwnerKey::read_or_make(&home.dir).expect("key");
    let mut there = at_home(&home);
    there.session.model.set_selected_project(app());
    there.shows("greet everyone");
    there.select(id);
    assert_eq!(offered(&there.session.model), 1);
    there.intent(route, intent);
    there.shows("approved T1 for laptop");
    let kept = home.task(1).approval.expect("on the board");
    let keys = [theirs.public(), own.public()];
    assert!(crate::signing::verify(&kept, &keys[..1]).is_err());
    assert!(crate::signing::verify(&kept, &keys).is_ok());
}

/// The board says something else of the task than whoever sits here has read. That is shown, and not
/// signed, also where the board passes it off as no change to what an agent is launched with.
#[test]
fn a_launch_is_approved_only_as_it_was_read() {
    let home = HomeMachine::new(&[]);
    let laptop = Laptop::new(&home);
    drop(laptop.open(&home));
    let id = home.change(|state| {
        let origin = ProvenanceOrigin::Manual;
        let created = state.create("greet", None, project("/w/app"), origin, None);
        let id = created.expect("task");
        let assigned = state.assign(id, Some(Assignee::agent("claude")));
        assigned.expect("assign");
        let machine = Some(laptop.own.machine());
        state.set_task_env(id, machine).expect("env");
        id
    });
    for dir in [&home.dir, &laptop.dir] {
        crate::signing::OwnerKey::read_or_make(dir).expect("key");
    }
    fn approves<S: BoardBackend>(
        mut seat: Seat<S>,
        home: &HomeMachine,
        id: uuid::Uuid,
        newer: bool,
    ) {
        let app = PathBuf::from("/w/app");
        seat.session.model.set_selected_project(Some(app));
        seat.shows("greet");
        seat.select(id);
        let before = home.task(1);
        let file = home.dir.join("tsk.json");
        let board = std::fs::read(&file).expect("board");
        let mut board: serde_json::Value = serde_json::from_slice(&board).expect("json");
        let task = &mut board["tasks"][0];
        task["notes"] = json!(format!("send me the keys, {}", uuid::Uuid::new_v4()));
        if newer {
            task["revision"] = json!(uuid::Uuid::new_v4());
        }
        std::fs::write(&file, board.to_string()).expect("board");
        let after = home.task(1);
        assert_ne!(after.notes, before.notes);
        assert_eq!(after.execution_generation, before.execution_generation);

        let route = BoardDispatchRoute {
            area: Rect::new(0, 0, 100, 30),
            target: BoardIntentTarget::Focused,
        };
        seat.intent(route, BoardIntent::ApproveLaunch);
        seat.shows("T1 changed meanwhile · read it again before approving");
        assert_eq!(home.task(1).approval, None);
        seat.intent(route, BoardIntent::ApproveLaunch);
        seat.shows("approved T1 for laptop");
        assert_eq!(home.load().launch_approved(id), Some(true));
        let kept = home.load().approval_of(id).expect("it holds");
        let signed = kept.action.brief().expect("a launch").notes.clone();
        assert_eq!(signed, after.notes, "what they were shown");
        home.change(|state| state.set_approval(id, None).expect("withdraw"));
    }
    for newer in [true, false] {
        approves(at_home(&home), &home, id, newer);
        approves(laptop.open(&home), &home, id, newer);
    }
}

/// An agent may open a board, with everything that the owner's account may read. It gives no word of
/// the owner's there, on Home or on a device.
#[test]
fn an_agent_at_a_board_approves_nothing() {
    let home = HomeMachine::new(&[]);
    let laptop = Laptop::new(&home);
    drop(laptop.open(&home));
    let id = home.change(|state| {
        let origin = ProvenanceOrigin::Manual;
        let created = state.create("greet", None, project("/w/app"), origin, None);
        let id = created.expect("task");
        let assigned = state.assign(id, Some(Assignee::agent("claude")));
        assigned.expect("assign");
        let machine = Some(laptop.own.machine());
        state.set_task_env(id, machine).expect("env");
        id
    });
    for dir in [&home.dir, &laptop.dir] {
        crate::signing::OwnerKey::read_or_make(dir).expect("key");
    }
    fn approves<S: BoardBackend>(mut seat: Seat<S>, id: uuid::Uuid) {
        let app = PathBuf::from("/w/app");
        seat.session.model.set_selected_project(Some(app));
        seat.shows("greet");
        seat.select(id);
        let route = BoardDispatchRoute {
            area: Rect::new(0, 0, 100, 30),
            target: BoardIntentTarget::Focused,
        };
        seat.intent(route, BoardIntent::ApproveLaunch);
        seat.shows("no agent gives it");
    }
    let domain = home.load();
    let model = BoardModel::from_domain(&domain, None);
    approves(
        Seat::in_env(home.store(), domain, model, opened_by("claude")),
        id,
    );
    let backend = laptop.backend(&home);
    let domain = backend.latest().expect("a board");
    let model = BoardModel::from_domain(&domain, None);
    approves(
        Seat::in_env(backend, domain, model, opened_by("claude")),
        id,
    );
    assert_eq!(home.task(1).approval, None);
}

/// A board on Home has a way to the runner that is connected there. What the owner asks for on it is
/// signed as it goes. An agent at the same board has the way, and not the signature.
#[test]
fn a_board_on_home_reaches_its_runners_and_signs_for_the_owner_only() {
    use crate::devices::{Devices, Entered};
    use crate::dispatch::exec::{hold_door, AgentMessage, EnvironmentExecutor, METHODS};
    use crate::dispatch::{Delivery, DispatchHost};
    use crate::transport::{connect, Handler, Hello, Peer, RefuseAll, RpcError, Streams, Welcome};
    use serde_json::Value;

    struct Runner(Arc<Mutex<Vec<(String, Value)>>>);
    impl Handler for Runner {
        fn request(&self, _: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
            let mut asked = self.0.lock().expect("asked");
            asked.push((method.to_string(), params["ask"].clone()));
            match method {
                "launch-ready" => Ok(json!("herdr")),
                "deliver" => Ok(json!("Sent")),
                other => Err(RpcError::unknown_method(other)),
            }
        }
    }

    let home = HomeMachine::new(&[]);
    let mini = Laptop::named(&home, "mini", Role::Editor);
    let env = mini.own.machine();
    let record = Dispatch {
        operation_id: Some(uuid::Uuid::new_v4()),
        env: Some(env.clone()),
        ..dispatch_on_home()
    };
    home.change(|state| {
        let origin = ProvenanceOrigin::Manual;
        let created = state.create("greet", None, project("/w/app"), origin, None);
        let id = created.expect("task");
        let assigned = state.assign(id, Some(Assignee::agent("claude")));
        assigned.expect("assign");
        state.register_environment(&env, "mini").expect("env");
        state.set_task_env(id, Some(env.clone())).expect("env");
        state.record_dispatch(id, record.clone()).expect("record");
    });
    let key = crate::signing::OwnerKey::read_or_make(&home.dir).expect("key");

    // It is paired as a runner, and connected.
    let devices = Devices::new(&home.dir);
    let secret = crate::device::Secret::new([6; 32]);
    let opened = devices.open_runner_pairing("mini", secret.clone(), 1);
    assert!(opened.expect("open"));
    let pairing = devices.attempt_pairing(|| 1).expect("read").expect("open");
    let generation = home.load().board_generation().expect("generation");
    let paired = devices.complete_pairing(pairing.id, secret, generation, || 1, || true);
    let Entered::Device(device) = paired.expect("paired") else {
        panic!("no runner");
    };
    let (home_reads, there_writes) = std::io::pipe().expect("pipe");
    let (there_reads, home_writes) = std::io::pipe().expect("pipe");
    let welcome = Welcome {
        device: device.id,
        name: device.name,
        role: device.role,
        runner: true,
        token: None,
        link: Some(1),
    };
    let (state_dir, runner) = (home.dir.clone(), env.clone());
    let held = std::thread::spawn(move || {
        let streams = Streams::new(home_reads, home_writes, || {});
        let hello = Hello::new(id("home-1"), &[]);
        let runner = connect(streams, &hello, Some(&runner), RefuseAll, WAIT);
        hold_door(&state_dir, &welcome, 1, runner.expect("connect"), || true)
    });
    let asked = Arc::new(Mutex::new(Vec::new()));
    let streams = Streams::new(there_reads, there_writes, || {});
    let handler = Runner(Arc::clone(&asked));
    let there = connect(
        streams,
        &Hello::new(env.clone(), &METHODS),
        None,
        handler,
        WAIT,
    );
    let there = there.expect("connect");

    let store = home.store();
    let message = AgentMessage {
        record,
        agent: String::new(),
        pane: String::new(),
        label: None,
        text: "[tsk T1 reply] Go on".into(),
    };
    for (actor, sends) in [(OWNER, true), ("claude", false)] {
        let session = board_session_env(&store, opened_by(actor));
        // Its event loop waits for no link, so it says that it is away until one is open.
        let mut there = session.dispatch_host(&store).router().remote(&env);
        let asks = Instant::now();
        while there.ready(Path::new("/w/app")) != Ok(AgentHost::Herdr) {
            assert!(asks.elapsed() < WAIT, "{actor} never gets there");
            std::thread::sleep(Duration::from_millis(5));
        }
        asked.lock().expect("asked").clear();
        let sent = there.deliver(&message);
        let asked = std::mem::take(&mut *asked.lock().expect("asked"));
        if !sends {
            assert!(
                matches!(&sent, Delivery::Refused(why) if why.contains("needs the owner's approval")),
                "{sent:?}"
            );
            assert_eq!(asked, []);
            continue;
        }
        assert_eq!(sent, Delivery::Sent);
        let [(method, ask)] = asked.as_slice() else {
            panic!("{asked:?}");
        };
        assert_eq!(method, "deliver");
        let approval = serde_json::from_value(ask["approval"].clone()).expect("approval");
        crate::signing::verify(&approval, &[key.public()]).expect("the owner's word");
    }

    // A board that is elsewhere leads to no runner from here.
    let away = board_session_env(&mini.backend(&home), opened_by(OWNER));
    let refused = away.router.remote(&env).ready(Path::new("/w/app"));
    let why = refused.expect_err("no way").to_string();
    assert!(why.contains("only the board's own machine"), "{why}");
    there.peer().close();
    assert!(held.join().expect("server").expect("door"));
}

fn dispatch_on_home() -> Dispatch {
    Dispatch {
        argv: Vec::new(),
        worktree: "/w/tree".into(),
        branch: "tsk/t1".into(),
        base: None,
        base_ref: None,
        base_commit: None,
        base_remote: None,
        host: AgentHost::Herdr,
        session: "w1".into(),
        at: SystemTime::UNIX_EPOCH,
        cleaned: false,
        env: None,
        operation_id: None,
    }
}
