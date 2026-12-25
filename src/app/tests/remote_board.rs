//! A board on another machine than its store, beside the one on the store's own: two sessions of
//! the real loop, over the real transport on a loopback socket that a test can cut.

use std::collections::VecDeque;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use super::*;
use crate::app::backend::{BoardBackend, BoardElsewhere, RemoteBoardBackend};
use crate::app::bootstrap::model_elsewhere;
use crate::app::session::{BoardEvents, BoardSession, SessionEnv, Step};
use crate::cli::env::remote_board::client::{Dial, Dialed, MasterLink, News};
use crate::cli::env::remote_board::serve::{tell_changes, BoardServer};
use crate::dispatch::LAUNCHES_ELSEWHERE;
use crate::domain::{AgentHost, Assignee, Dispatch, EnvId};
use crate::transport::{connect, Connection, Handler, Hello, Peer, RpcError, Streams};
use crate::ui::mouse::{enable_terminal_input_on, TerminalInputGuard};
use crate::ui::text_select::frame_rows;

const WAIT: Duration = Duration::from_secs(20);

fn temp_dir(label: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "tsk-remote-board-{label}-{}-{seq}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("state dir");
    dir
}

fn id(name: &str) -> EnvId {
    EnvId::parse(name).expect("id")
}

fn streams(socket: TcpStream) -> Streams {
    let [reads, writes, closes] = [(); 3].map(|()| socket.try_clone().expect("clone"));
    Streams::new(reads, writes, move || {
        let _ = closes.shutdown(Shutdown::Both);
    })
}

struct Tidy(PathBuf);

impl Drop for Tidy {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The machine with the store, and the way to it.
#[derive(Clone)]
struct MasterMachine {
    dir: PathBuf,
    /// Removes `dir` with the last clone.
    _tidy: Arc<Tidy>,
    on: Arc<AtomicBool>,
    /// End the link in place of the next answer to a save.
    swallow_answer: Arc<AtomicBool>,
    links: Arc<Mutex<Vec<Peer>>>,
}

impl MasterMachine {
    fn new(titles: &[&str]) -> Self {
        let dir = temp_dir("master");
        let mut state = DomainState::new();
        for title in titles {
            let origin = ProvenanceOrigin::Manual;
            let created = state.create(*title, None, TaskScope::Global, origin, None);
            created.expect("task");
        }
        TaskStore::new(&dir).save(&state).expect("save");
        Self {
            _tidy: Arc::new(Tidy(dir.clone())),
            dir,
            on: Arc::new(AtomicBool::new(true)),
            swallow_answer: Arc::default(),
            links: Arc::default(),
        }
    }

    fn store(&self) -> TaskStore {
        TaskStore::new(&self.dir)
    }

    fn load(&self) -> DomainState {
        self.store().load().expect("load")
    }

    fn status(&self, number: u64) -> HumanStatus {
        self.load().task_by_number(number).expect("task").status
    }

    fn titles(&self) -> Vec<String> {
        let state = self.load();
        state
            .tasks()
            .iter()
            .map(|task| task.title.clone())
            .collect()
    }

    fn go_away(&self) {
        self.on.store(false, Ordering::SeqCst);
        for peer in self.links.lock().expect("links").drain(..) {
            peer.close();
        }
    }

    fn come_back(&self) {
        self.on.store(true, Ordering::SeqCst);
    }

    fn serve(&self, socket: TcpStream) {
        let hello = Hello::new(id("box-664a1c4a"), &[]);
        let handler = Served {
            board: BoardServer::for_owner(&self.dir),
            swallow_answer: Arc::clone(&self.swallow_answer),
        };
        let Ok(connection) = connect(streams(socket), &hello, None, handler, WAIT) else {
            return;
        };
        let peer = connection.peer().clone();
        self.links.lock().expect("links").push(peer);
        tell_changes(&self.dir, &connection);
    }
}

struct Served {
    board: BoardServer,
    swallow_answer: Arc<AtomicBool>,
}

impl Handler for Served {
    fn request(&self, peer: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
        let answer = self.board.request(peer, method, params);
        if method == "board-save" && self.swallow_answer.swap(false, Ordering::SeqCst) {
            peer.close();
        }
        answer
    }
}

impl Dial for MasterMachine {
    fn dial(&self, news: News, _: &dyn Fn() -> bool) -> Result<Dialed, String> {
        if !self.on.load(Ordering::SeqCst) {
            return Err("no route to host".into());
        }
        let listener = TcpListener::bind("127.0.0.1:0").expect("listen");
        let here = TcpStream::connect(listener.local_addr().expect("address")).expect("connect");
        let (there, _) = listener.accept().expect("accept");
        let machine = self.clone();
        std::thread::spawn(move || machine.serve(there));
        let hello = Hello::new(id("mac-11111111"), &[]);
        connect(streams(here), &hello, None, news, WAIT)
            .map(|connection: Connection| Dialed {
                connection,
                link: None,
            })
            .map_err(|error| error.to_string())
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
        let area = Rect::new(0, 0, 100, 30);
        let env = SessionEnv {
            update_opt_out: true,
            ..SessionEnv::detect()
        };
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

fn at_master(master: &MasterMachine) -> Seat<TaskStore> {
    let domain = master.load();
    let model = BoardModel::from_domain(&domain, None);
    Seat::at(master.store(), domain, model)
}

struct Laptop {
    dir: PathBuf,
}

impl Drop for Laptop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Laptop {
    fn new() -> Self {
        Self {
            dir: temp_dir("laptop"),
        }
    }

    fn backend(&self, master: &MasterMachine) -> RemoteBoardBackend {
        let link = MasterLink::through(master.clone(), "box");
        link.opened_within(WAIT);
        RemoteBoardBackend::new(link, &self.dir, id("mac-11111111"))
    }

    fn open(&self, master: &MasterMachine) -> Seat<RemoteBoardBackend> {
        let backend = self.backend(master);
        let domain = backend.latest().expect("a live board");
        self.seat(BoardElsewhere {
            backend,
            domain,
            read_only: None,
        })
    }

    fn seat(&self, board: BoardElsewhere) -> Seat<RemoteBoardBackend> {
        let model = crate::scope::with_projects_elsewhere(true, || model_elsewhere(&board, false));
        Seat::at(board.backend, board.domain, model)
    }

    fn has_no_store(&self) {
        assert!(!self.dir.join("tsk.json").exists());
    }
}

const OFFLINE: &str = "read-only · master box offline";

#[test]
fn two_open_boards_follow_each_other_and_keep_their_drafts() {
    let master = MasterMachine::new(&["the first"]);
    let laptop = Laptop::new();
    let (mut there, mut here) = (at_master(&master), laptop.open(&master));
    here.shows("the first");

    here.ctrl('s');
    assert_eq!(master.status(1), HumanStatus::Started, "saved there");
    there.until_status(1, HumanStatus::Started);

    // A change there, while a line is being written here.
    here.press(KeyCode::Char('+'));
    here.write("half a tho");
    there.ctrl('d');
    assert_eq!(master.status(1), HumanStatus::Done);
    here.until_status(1, HumanStatus::Done);
    here.shows("half a tho");
    here.write("ught");
    here.press(KeyCode::Enter);
    assert_eq!(master.titles(), ["the first", "half a thought"]);
    there.shows("half a thought");

    // One history: what was done there is undone here.
    here.ctrl('u');
    assert_eq!(master.status(1), HumanStatus::Started, "{}", here.screen());
    there.until_status(1, HumanStatus::Started);
    assert_eq!(there.session.domain.tasks(), here.session.domain.tasks());
    laptop.has_no_store();
}

#[test]
fn a_board_whose_master_goes_away_is_read_only_until_it_is_back() {
    let master = MasterMachine::new(&["the first"]);
    let laptop = Laptop::new();
    let mut here = laptop.open(&master);
    here.shows("the first");
    here.press(KeyCode::Char('+'));
    here.write("a draft");

    master.go_away();
    here.shows(OFFLINE);
    here.press(KeyCode::Enter);
    here.shows(OFFLINE);
    assert!(here.screen().contains("a draft"), "{}", here.screen());
    assert_eq!(master.titles(), ["the first"]);
    laptop.has_no_store();

    master.come_back();
    here.until("it is live again", |screen| !screen.contains(OFFLINE));
    here.press(KeyCode::Enter);
    assert_eq!(master.titles(), ["the first", "a draft"]);
    laptop.has_no_store();
}

/// With the copy this machine kept, and nobody to ask.
#[test]
fn a_board_opened_while_its_master_is_away_shows_the_copy_and_catches_up() {
    let master = MasterMachine::new(&["the first"]);
    let laptop = Laptop::new();
    let kept = master.load();
    master.go_away();
    let mut state = master.load();
    let later = state.create(
        "later",
        None,
        TaskScope::Global,
        ProvenanceOrigin::Manual,
        None,
    );
    later.expect("task");
    master.store().save(&state).expect("save");

    let backend = laptop.backend(&master);
    let away = backend.latest().expect_err("away").to_string();
    assert_eq!(away, OFFLINE);
    let mut here = laptop.seat(BoardElsewhere {
        backend,
        domain: kept,
        read_only: Some(away),
    });
    here.shows("the first");
    here.shows(OFFLINE);
    here.ctrl('s');
    here.shows(OFFLINE);
    assert_eq!(here.status(1), HumanStatus::Open);
    assert_eq!(master.status(1), HumanStatus::Open);
    laptop.has_no_store();

    master.come_back();
    here.shows("later");
    assert!(!here.screen().contains(OFFLINE), "{}", here.screen());
    here.ctrl('s');
    assert_eq!(
        [1, 2].map(|number| master.status(number)),
        [HumanStatus::Started, HumanStatus::Open],
        "the selection stayed on the task it was on"
    );
    laptop.has_no_store();
}

/// The board took the save, and the link ended before it could say so.
#[test]
fn a_save_whose_answer_is_lost_is_tried_again_and_applies_once() {
    let master = MasterMachine::new(&["the first"]);
    let laptop = Laptop::new();
    let mut here = laptop.open(&master);
    here.press(KeyCode::Char('+'));
    here.write("only once");
    master.swallow_answer.store(true, Ordering::SeqCst);
    here.press(KeyCode::Enter);
    here.shows("no answer from box");
    assert_eq!(master.titles(), ["the first", "only once"]);

    let asked = Instant::now();
    while here.session.model.owns_save_recovery() {
        assert!(asked.elapsed() < WAIT, "{}", here.screen());
        std::thread::sleep(Duration::from_millis(50));
        here.press(KeyCode::Char('r'));
    }
    assert_eq!(master.titles(), ["the first", "only once"]);
    assert_eq!(here.session.domain.tasks(), master.load().tasks());
}

#[test]
fn a_board_elsewhere_launches_cleans_and_sends_nothing() {
    let master = MasterMachine::new(&["an agent's", "dispatched"]);
    let mut state = master.load();
    let [first, second] = [1, 2].map(|number| state.task_by_number(number).expect("task").id);
    for id in [first, second] {
        let assigned = state.assign(id, Some(Assignee::agent("claude")));
        assigned.expect("assign");
    }
    let record = Dispatch {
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
    };
    state
        .record_dispatch(second, record.clone())
        .expect("record");
    master.store().save(&state).expect("save");

    let laptop = Laptop::new();
    let mut here = laptop.open(&master);
    here.shows("an agent's");
    here.select(first);
    here.ctrl('s');
    here.shows(LAUNCHES_ELSEWHERE);
    assert_eq!(master.status(1), HumanStatus::Open);

    // Its agent and worktree stay for the board's own machine, and no card asks about them.
    here.select(second);
    here.ctrl('d');
    assert_eq!(master.status(2), HumanStatus::Done, "{}", here.screen());
    let after = master.load();
    let kept = after.task_by_number(2).expect("task").dispatch.clone();
    assert_eq!(kept, Some(record));
    laptop.has_no_store();
}
