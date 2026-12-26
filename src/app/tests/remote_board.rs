//! A board on another machine than its store, beside the one on the store's own: two sessions of
//! the real loop, over the real transport on a loopback socket that a test can cut.

use std::collections::VecDeque;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Value};

use super::*;
use crate::app::backend::{BoardBackend, BoardElsewhere, RemoteBoardBackend};
use crate::app::bootstrap::model_elsewhere;
use crate::app::session::{BoardEvents, BoardSession, SessionEnv, Step};
use crate::cli::env::remote_board::client::{Dial, Dialed, MasterLink, News, NotDialed};
use crate::cli::env::remote_board::serve::{tell_changes, BoardServer};
use crate::dispatch::LAUNCHES_ELSEWHERE;
use crate::domain::{AgentHost, Artifact, Assignee, BlockDraft, Dispatch, EnvId};
use crate::open::Opener;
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
    wire: Arc<Wire>,
    links: Arc<Mutex<Vec<Peer>>>,
}

/// Where the link ends during the next save.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cut {
    BeforeTheSave,
    BeforeTheAnswer,
    /// The board's own link to the relay, which stays and says so.
    BehindTheRelay,
}

/// What a test sees and does between the two machines.
#[derive(Default)]
struct Wire {
    cut: Mutex<Option<Cut>>,
    /// The params of every save that was asked for.
    saves: Mutex<Vec<Value>>,
    /// How many of the next loads fail, as when the store is written over just then.
    failing_loads: AtomicUsize,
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
            wire: Arc::default(),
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

    fn change<T>(&self, change: impl FnOnce(&mut DomainState) -> T) -> T {
        let changed = self.store().locked_transition(|state| Ok(change(state)));
        changed.expect("save")
    }

    fn configure(&self, config: &str) {
        std::fs::write(self.dir.join("config.toml"), config).expect("config");
    }

    fn cut(&self, cut: Cut) {
        *self.wire.cut.lock().expect("cut") = Some(cut);
    }

    fn saves(&self) -> Vec<Value> {
        self.wire.saves.lock().expect("saves").clone()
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
            wire: Arc::clone(&self.wire),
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
    wire: Arc<Wire>,
}

impl Handler for Served {
    fn request(&self, peer: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
        let failing = &self.wire.failing_loads;
        let one_less = |left: usize| left.checked_sub(1);
        if method == "board-load"
            && failing
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, one_less)
                .is_ok()
        {
            return Err(RpcError::new("store-error", "the store is busy"));
        }
        if method != "board-save" {
            return self.board.request(peer, method, params);
        }
        let mut saves = self.wire.saves.lock().expect("saves");
        saves.push(params.clone());
        drop(saves);
        let cut = self.wire.cut.lock().expect("cut").take();
        if cut == Some(Cut::BeforeTheSave) {
            peer.close();
            return Err(RpcError::new("closed", "never read"));
        }
        let answer = self.board.request(peer, method, params);
        if cut == Some(Cut::BeforeTheAnswer) {
            peer.close();
        }
        if cut == Some(Cut::BehindTheRelay) {
            return Err(RpcError::new("unanswered", "the connection ended"));
        }
        answer
    }
}

impl Dial for MasterMachine {
    fn dial(&self, news: News, _: &dyn Fn() -> bool) -> Result<Dialed, NotDialed> {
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
            .map_err(|error| error.to_string().into())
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
        let area = Rect::new(0, 0, 100, 30);
        let env = SessionEnv {
            update_opt_out: true,
            opener,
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
        self.open_with(master, Opener::new(|_| Ok(())))
    }

    fn open_with(&self, master: &MasterMachine, opener: Opener) -> Seat<RemoteBoardBackend> {
        let backend = self.backend(master);
        let domain = backend.latest().expect("a live board");
        let board = BoardElsewhere {
            backend,
            domain,
            read_only: None,
        };
        self.seat_with(board, opener)
    }

    fn seat(&self, board: BoardElsewhere) -> Seat<RemoteBoardBackend> {
        self.seat_with(board, Opener::new(|_| Ok(())))
    }

    fn seat_with(&self, board: BoardElsewhere, opener: Opener) -> Seat<RemoteBoardBackend> {
        let model = crate::scope::with_projects_elsewhere(true, || model_elsewhere(&board, false));
        Seat::with_opener(board.backend, board.domain, model, opener)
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

/// Whether the board took the save before the link ended or not, nobody here can tell.
#[test]
fn a_save_whose_answer_is_lost_is_tried_again_and_applies_once() {
    for cut in [
        Cut::BeforeTheAnswer,
        Cut::BeforeTheSave,
        Cut::BehindTheRelay,
    ] {
        let master = MasterMachine::new(&["the first"]);
        let laptop = Laptop::new();
        let mut here = laptop.open(&master);
        here.press(KeyCode::Char('+'));
        here.write("only once");
        master.cut(cut);
        here.press(KeyCode::Enter);
        here.shows("no answer from box; retry is safe");
        let taken = 1 + usize::from(cut != Cut::BeforeTheSave);
        assert_eq!(master.titles().len(), taken);

        let asked = Instant::now();
        while here.session.model.owns_save_recovery() {
            assert!(asked.elapsed() < WAIT, "{}", here.screen());
            std::thread::sleep(Duration::from_millis(50));
            here.press(KeyCode::Char('r'));
        }
        assert_eq!(master.titles(), ["the first", "only once"]);
        assert_eq!(here.session.domain.tasks(), master.load().tasks());

        // The very same task, not another one like it.
        let saves = master.saves();
        assert_eq!(saves.len(), 2);
        assert_eq!(saves[0], saves[1]);
        let sent = &saves[1]["changes"]["tasks"][0];
        let state = master.load();
        let task = state.task_by_number(2).expect("T2");
        assert_eq!(sent["id"], json!(task.id));
        assert_eq!(sent["revision"], json!(task.revision));
    }
}

/// A project's title has no revision that tells whether it was changed since.
#[test]
fn a_title_whose_answer_was_lost_never_takes_the_place_of_a_later_one() {
    let master = MasterMachine::new(&[]);
    let project = "/w/app";
    master
        .change(|state| {
            let scope = TaskScope::Project {
                path: project.into(),
            };
            let origin = ProvenanceOrigin::Manual;
            state.create("one", None, scope, origin, None).map(drop)
        })
        .expect("task");
    let laptop = Laptop::new();
    let title = || {
        let state = master.load();
        state.project_title(project).map(str::to_string)
    };
    // What the owner does on the master between the two tries, and the title that then stays.
    let cases = [
        (Cut::BeforeTheAnswer, None, "ours"),
        (Cut::BeforeTheSave, None, "ours"),
        (Cut::BeforeTheAnswer, Some("theirs"), "theirs"),
        // Back to what it was before. The title alone looks as if nothing had happened.
        (Cut::BeforeTheAnswer, Some("before"), "before"),
    ];
    for (cut, meanwhile, stays) in cases {
        let taken = meanwhile.is_none();
        master
            .change(|state| state.set_project_title(project, "before").map(drop))
            .expect("title");
        let backend = laptop.backend(&master);
        let mut state = backend.fresh().expect("a live board");
        assert!(state.set_project_title(project, "ours").expect("title"));
        master.cut(cut);
        backend.merge_save(&mut state).expect_err("no answer");
        if let Some(title) = meanwhile {
            let changed = master.change(|state| state.set_project_title(project, title));
            assert!(changed.expect("title"));
        }
        let asked = Instant::now();
        while backend.latest().is_err() {
            assert!(asked.elapsed() < WAIT, "it never came back");
            std::thread::sleep(Duration::from_millis(10));
        }
        // Again and again: a refusal does not wear off.
        for _ in 0..2 {
            let saved = backend.merge_save(&mut state.clone());
            assert_eq!(saved.is_ok(), taken, "{stays}: {saved:?}");
            assert_eq!(title().as_deref(), Some(stays));
        }
        if !taken {
            // Decided on anew, it is another change.
            let mut state = backend.fresh().expect("a live board");
            assert!(state.set_project_title(project, "ours").expect("title"));
            backend.merge_save(&mut state).expect("a new try");
            assert_eq!(title().as_deref(), Some("ours"));
        }
    }
}

/// The news came, and the board could not be read just then. No other news follows.
#[test]
fn a_board_that_could_not_be_loaded_is_asked_for_again() {
    let master = MasterMachine::new(&["the first"]);
    let laptop = Laptop::new();
    let mut here = laptop.open(&master);
    here.shows("the first");
    // Past the look right after opening.
    std::thread::sleep(Duration::from_millis(300));
    master.wire.failing_loads.store(1, Ordering::SeqCst);
    master.change(|state| {
        let id = state.task_by_number(1).expect("T1").id;
        state.set_status(id, HumanStatus::Started).expect("start");
    });
    here.shows("read-only · the store is busy");
    here.until_status(1, HumanStatus::Started);
    here.until("it is live again", |screen| !screen.contains("read-only"));
}

/// The profiles and the owner's name are the master's, whatever this machine calls them.
#[test]
fn the_masters_settings_show_here_and_follow_it() {
    let config = |agent: &str, me: &str| {
        format!("[board]\nme = \"{me}\"\n\n[agent.{agent}]\ncommand = [\"{agent}\"]\n")
    };
    let master = MasterMachine::new(&["the first"]);
    master.configure(&config("heron", "sam"));
    master.change(|state| {
        let id = state.task_by_number(1).expect("T1").id;
        let assigned = state.assign(id, Some(Assignee::you()));
        assert!(assigned.expect("assign"));
    });
    let laptop = Laptop::new();
    std::fs::write(laptop.dir.join("config.toml"), config("local", "dana")).expect("config");
    let mut here = laptop.open(&master);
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
    master.configure(&config("osprey", "alex"));
    here.shows("@alex");
    let screen = picker(&mut here);
    assert!(
        screen.contains("osprey") && !screen.contains("heron"),
        "{screen}"
    );

    // And while the link is down.
    master.go_away();
    here.shows(OFFLINE);
    master.configure(&config("plover", "robin"));
    master.come_back();
    here.shows("@robin");
    assert!(picker(&mut here).contains("plover"));
}

/// The hub runs beside the store. Both boards say what it is connected to, and neither says so
/// once it has ended or, over there, while its machine is away.
#[test]
fn what_the_hub_is_connected_to_shows_on_every_open_board() {
    use crate::environments::{with_hub_lock, HubStatus};
    let master = MasterMachine::new(&[]);
    let gpu = id("gpu-2");
    master.change(|state| {
        for (env, name) in [(id("vps-1"), "vps"), (gpu.clone(), "gpu")] {
            state.register_environment(&env, name).expect("env");
        }
        let origin = ProvenanceOrigin::Manual;
        let task = state.create("far work", None, TaskScope::Global, origin, None);
        let task = task.expect("task");
        state
            .set_env_on_create(task, Some(gpu.clone()))
            .expect("env");
    });
    let laptop = Laptop::new();
    let mut here = at_master(&master);
    let mut there = laptop.open(&master);
    let quiet = |text: &str| !text.contains("connected") && !text.contains("offline");
    here.until("the task", |text| text.contains("gpu") && quiet(text));
    there.until("the task", |text| text.contains("gpu") && quiet(text));
    with_hub_lock(&master.dir, || {
        let status = HubStatus::publish(&master.dir);
        let vps = status.connected(&id("vps-1"));
        let half = |text: &str| text.contains("1/2 connected") && text.contains("gpu offline");
        here.until("one of two", half);
        there.until("one of two", half);
        let gpu = status.connected(&gpu);
        let both = |text: &str| text.contains("2/2 connected") && !text.contains("offline");
        here.until("both", both);
        there.until("both", both);
        drop((vps, gpu));

        master.go_away();
        there.until("nothing of machines nobody can ask", |text| {
            text.contains("read-only · master") && !text.contains("gpu offline")
        });
        master.come_back();
        there.until("none connected", |text| text.contains("0/2 connected"));
    })
    .expect("lock");
    here.until("no hub", quiet);
    there.until("no hub", quiet);
    laptop.has_no_store();
}

/// Which machine runs a program is for the board's own one to say. Its board refuses that change
/// whoever sends it, so it is not offered here to be lost.
#[test]
fn a_board_elsewhere_chooses_no_machine_for_a_task() {
    let master = MasterMachine::new(&["the first"]);
    master.change(|state| {
        state
            .register_environment(&id("vps-1"), "vps")
            .expect("env");
    });
    let laptop = Laptop::new();
    let mut there = laptop.open(&master);
    there.until("the task", |text| text.contains("the first"));
    let first = master.load().task_by_number(1).expect("task").id;
    there.select(first);
    let refusal = crate::linked_branches::RUNS_ELSEWHERE;
    there.write("e");
    there.shows(refusal);
    assert!(!there.screen().contains("run on"));

    there.write("+go !e vps");
    there.press(KeyCode::Enter);
    there.shows(refusal);
    assert!(there.screen().contains("go !e vps"), "the line stays");
    assert!(master.wire.saves.lock().expect("saves").is_empty());
    assert_eq!(master.titles(), ["the first"]);
    assert_eq!(master.load().get(first).expect("task").env, None);
}

#[test]
fn a_file_of_the_master_never_opens_here() {
    let master = MasterMachine::new(&["the first"]);
    let artifact = |target: &str, env: Option<&str>| Artifact {
        target: target.into(),
        label: None,
        by: "claude".into(),
        round: 0,
        at: SystemTime::UNIX_EPOCH,
        env: env.map(id),
    };
    let mut state = serde_json::to_value(master.load()).expect("json");
    state["tasks"][0]["artifacts"] = json!([
        artifact("/srv/master.png", None),
        artifact("https://a.dev/1", None),
        artifact("/srv/laptop.png", Some("mac-11111111")),
    ]);
    let state: DomainState = serde_json::from_value(state).expect("state");
    master.store().save(&state).expect("save");

    let laptop = Laptop::new();
    let opened = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&opened);
    let opener = Opener::new(move |target| {
        record.lock().expect("opened").push(target.to_string());
        Ok(())
    });
    let mut here = laptop.open_with(&master, opener);
    here.press(KeyCode::Enter);
    here.shows("master.png");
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
    let master = MasterMachine::new(&["the first"]);
    master.change(|state| {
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
    let laptop = Laptop::new();
    let mut here = laptop.open(&master);
    here.shows("the first");
    here.press(KeyCode::Enter);
    here.press(KeyCode::Char('r'));
    here.write("the left one");
    here.ctrl('s');
    here.shows(crate::app::dispatch_flow::elsewhere::REPLIES_ELSEWHERE);
    let state = master.load();
    let task = state.task_by_number(1).expect("T1");
    assert_eq!(task.status, HumanStatus::Started);
    assert_eq!(task.past_blocks[0].replies[0].text, "the left one");
    assert!(!task.past_blocks[0].replies[0].sent);
}

#[test]
fn a_task_finished_here_starts_the_one_after_it_there() {
    let master = MasterMachine::new(&["the first", "the second"]);
    let first = master.change(|state| {
        let [first, second] = [1, 2].map(|number| state.task_by_number(number).expect("task").id);
        state.set_after_on_create(second, &[1]).expect("after");
        state.set_status(second, HumanStatus::Ready).expect("ready");
        first
    });
    let laptop = Laptop::new();
    let mut here = laptop.open(&master);
    here.shows("the first");
    here.select(first);
    here.ctrl('d');
    here.shows("T2 started");
    assert_eq!(
        [1, 2].map(|number| master.status(number)),
        [HumanStatus::Done, HumanStatus::Started]
    );
    // One change, undone as one.
    assert_eq!(master.saves().len(), 1);
    here.ctrl('u');
    assert_eq!(
        [1, 2].map(|number| master.status(number)),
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
    let master = MasterMachine::new(&["an agent's", "dispatched"]);
    let mut state = master.load();
    let [first, second] = [1, 2].map(|number| state.task_by_number(number).expect("task").id);
    for id in [first, second] {
        let assigned = state.assign(id, Some(Assignee::agent("claude")));
        assigned.expect("assign");
    }
    let record = a_dispatch();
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
