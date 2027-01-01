//! The boards of two Homes in one terminal, over the real loop, server, client and transport.

mod all;

use super::*;
use crate::app::home_shell::{AddsFrom, HomeShell, Opening};
use crate::cli::home::link::{Dial, Dialed, News};
use crate::cli::home::route::{boards, ALL};
use crate::cli::home::Failure;
use crate::ui::board::{SyncTask, SyncTrouble};

/// What answers in the place of a Home from now on, when that is something else.
type Instead = Arc<Mutex<Option<Failure>>>;

/// The way to a Home, until something else answers there.
struct Way<D>(D, Instead);

impl<D: Dial> Dial for Way<D> {
    fn dial(&self, news: News) -> Result<Dialed, Failure> {
        match self.1.lock().expect("lock").clone() {
            Some(failure) => Err(failure),
            None => self.0.dial(news),
        }
    }
}

/// A laptop with the Homes `work` and `personal`.
struct Both {
    device: PathBuf,
    homes: [(&'static str, HomeMachine, HomeCredentials); 2],
    /// Of `personal`.
    instead: Instead,
}

impl Drop for Both {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.device);
    }
}

fn settings(me: &str, agent: &str) -> String {
    format!("[board]\nme = \"{me}\"\n\n[agent.{agent}]\ncommand = [\"{agent}\"]\n")
}

impl Both {
    fn new(work: &[&str], personal: &[&str]) -> Self {
        let [work, personal] = [work, personal].map(|titles| {
            let mut state = DomainState::new();
            for title in titles {
                let origin = ProvenanceOrigin::Manual;
                let created = state.create(*title, None, TaskScope::Global, origin, None);
                created.expect("task");
            }
            state
        });
        Self::with(&work, &personal)
    }

    fn with(work: &DomainState, personal: &DomainState) -> Self {
        Self::with_role(work, Role::Owner, personal)
    }

    /// The same, where `work` lets this machine in as `role`.
    fn with_role(work: &DomainState, role: Role, personal: &DomainState) -> Self {
        let device = temp_dir("both");
        let homes = [("work", work), ("personal", personal)].map(|(name, state)| {
            let home = HomeMachine::serving(&format!("https://{name}.example.ts.net"), state);
            let role = match name {
                "work" => role,
                _ => Role::Owner,
            };
            let own = home
                .way
                .join_beside(name, &home.dir, "laptop", role, &device);
            (name, home, own)
        });
        Self {
            device,
            homes,
            instead: Instead::default(),
        }
    }

    /// End the link to `personal`, and have a refusal by `code` answer there from now on.
    fn refuse(&self, code: &str) {
        *self.instead.lock().expect("lock") = Some(Failure::Refused {
            code: code.into(),
            message: format!("it says {code}"),
        });
        self.home("personal").way.go_away();
    }

    /// Nothing answers at `personal` any more, and it is out of reach.
    fn leave(&self) {
        *self.instead.lock().expect("lock") = None;
    }

    fn slot(&self, name: &str) -> PathBuf {
        let root = self.root();
        let home = root.resolve(Some(name)).expect("read").expect("a Home");
        home.home_dir
    }

    fn home(&self, name: &str) -> &HomeMachine {
        let mut homes = self.homes.iter();
        &homes.find(|(is, ..)| *is == name).expect("a Home").1
    }

    fn root(&self) -> ClientRoot {
        ClientRoot::new(&self.device)
    }

    /// What `tsk` opens with `--home` as `flag`, in `directory`. Nobody is waited for.
    fn begin(&self, flag: Option<&str>, directory: Option<&Path>) -> Shell {
        let launch = directory.and_then(Launch::of);
        let found = boards(&self.root(), flag, None, launch.as_ref());
        let found = found.expect("routed").expect("several");
        let opening = found.homes.into_iter().map(|(home, routed)| {
            let routed = routed.expect("its files");
            let its_own = |(name, ..): &&(&str, _, _)| *name == home.name.as_str();
            let (name, at, own) = self.homes.iter().find(its_own).expect("a Home");
            let dir = &routed.home.home_dir;
            let instead = match *name {
                "personal" => Arc::clone(&self.instead),
                _ => Instead::default(),
            };
            let way = Way(at.way.way(own.clone()), instead);
            let link = HomeLink::keeping(way, name, dir, own);
            let guard = Guard::new(self.root(), own.home_id.clone());
            let backend = RemoteBoardBackend::new(link, dir, own.machine(), None)
                .with_settings_in(self.device.clone())
                .guarded_by(guard)
                .called(Some(&home.name));
            Opening {
                home,
                backend,
                routed: Some(routed),
            }
        });
        let area = Rect::new(0, 0, 100, 30);
        let backend = NoCursorReplyBackend(TestBackend::new(area.width, area.height));
        Shell {
            shell: HomeShell::new(
                opening.collect(),
                found.first,
                found.is_all,
                &opened_by(OWNER),
                area,
            )
            .adding_from(AddsFrom {
                root: self.root(),
                launch,
            }),
            terminal: Terminal::new(backend).expect("terminal"),
            input: enable_terminal_input_on(Vec::new(), false).expect("input"),
            events: Script::default(),
            closed_says: None,
            never_says: None,
        }
    }

    /// [`Self::begin`], with both boards open.
    fn open(&self, flag: Option<&str>, directory: Option<&Path>) -> Shell {
        let mut shell = self.begin(flag, directory);
        shell.until("both are open", |it| {
            ["work", "personal"]
                .iter()
                .all(|name| it.shell.is_open(name))
        });
        shell
    }
}

/// Someone at that terminal.
struct Shell {
    shell: HomeShell,
    terminal: Terminal<NoCursorReplyBackend>,
    input: TerminalInputGuard<Vec<u8>>,
    events: Script,
    /// A word that no frame has once the board of `personal` is closed.
    closed_says: Option<&'static str>,
    /// A word that no frame has at all.
    never_says: Option<&'static str>,
}

impl Shell {
    fn step(&mut self) -> Step {
        let step = self
            .shell
            .step(&mut self.terminal, &mut self.input, &mut self.events);
        if let Some(word) = self.closed_says {
            let screen = self.screen();
            let is_seen = screen.contains(word) && !self.shell.is_open("personal");
            assert!(!is_seen, "{word} on a closed board:\n{screen}");
        }
        if let Some(word) = self.never_says {
            let screen = self.screen();
            assert!(!screen.contains(word), "{word} on a frame:\n{screen}");
        }
        step.expect("step")
    }

    fn key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        let event = Event::Key(KeyEvent::new(code, modifiers));
        self.events.0.push_back(event);
        assert_eq!(self.step(), Step::Continue);
        assert_eq!(self.step(), Step::Continue);
    }

    fn press(&mut self, code: KeyCode) {
        self.key(code, KeyModifiers::NONE);
    }

    fn write(&mut self, text: &str) {
        for letter in text.chars() {
            self.press(KeyCode::Char(letter));
        }
    }

    fn ctrl(&mut self, letter: char) {
        self.key(KeyCode::Char(letter), KeyModifiers::CONTROL);
    }

    /// Whether `ctrl+q` ends it.
    fn quits(&mut self) -> bool {
        let quit = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL);
        self.events.0.push_back(Event::Key(quit));
        self.step() == Step::Quit
    }

    fn screen(&self) -> String {
        let rows = frame_rows(self.terminal.backend().0.buffer());
        let rows: Vec<&str> = rows.iter().map(|row| row.text()).collect();
        rows.join("\n")
    }

    fn header(&self) -> String {
        let screen = self.screen();
        let header = screen.lines().find(|row| row.contains("projects"));
        header.expect("a header").to_string()
    }

    fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let asked = Instant::now();
        while !done(self) {
            assert_eq!(self.step(), Step::Continue);
            assert!(asked.elapsed() < WAIT, "never: {what}\n{}", self.screen());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn shows(&mut self, text: &str) {
        self.until(text, |it| it.screen().contains(text));
    }

    /// Open the switcher and choose the Home that is called `name`.
    fn go_to(&mut self, name: &str) {
        self.press(KeyCode::Char('H'));
        self.write(name);
        self.press(KeyCode::Enter);
        assert_eq!(self.shell.shows_all(), name == ALL, "{}", self.screen());
        if name != ALL {
            assert_eq!(self.shell.shown(), name, "{}", self.screen());
        }
    }

    fn switcher(&mut self) -> String {
        self.press(KeyCode::Char('H'));
        let screen = self.screen();
        self.press(KeyCode::Esc);
        screen
    }

    fn agents(&mut self) -> String {
        self.press(KeyCode::Char('@'));
        let screen = self.screen();
        self.press(KeyCode::Esc);
        screen
    }
}

/// Both boards have the very same task, id and title included, and each Home its own names.
#[test]
fn two_homes_share_a_terminal_and_nothing_else() {
    let mut same = DomainState::new();
    let origin = ProvenanceOrigin::Manual;
    let made = same.create("the same", None, TaskScope::Global, origin, None);
    let id = made.expect("task");
    let assigned = same.assign(id, Some(Assignee::you()));
    assert!(assigned.expect("assign"));
    let both = Both::with(&same, &same);
    let (work, personal) = (both.home("work"), both.home("personal"));
    work.configure(&settings("sam", "heron"));
    personal.configure(&settings("dana", "osprey"));

    let mut here = both.open(Some("work"), None);
    assert_eq!(here.shell.shown(), "work");
    here.press(KeyCode::Enter);
    here.shows("@sam");
    let agents = here.agents();
    assert!(
        agents.contains("heron") && !agents.contains("osprey"),
        "{agents}"
    );

    // The one behind gets another name for its owner, and this one keeps its own.
    personal.configure(&settings("robin", "plover"));
    here.until("the other one hears of it", |it| {
        let mut heard = false;
        crate::domain::with_owner_name(None, || {
            heard = it.shell.owner_of("personal").as_deref() == Some("robin");
        });
        heard
    });
    here.press(KeyCode::Char('?'));
    here.press(KeyCode::Esc);
    let screen = here.screen();
    assert!(
        screen.contains("@sam") && !screen.contains("@robin"),
        "{screen}"
    );
    assert_eq!(
        crate::domain::owner_name(),
        OWNER,
        "nothing is left on the thread"
    );

    // What is done to one is done to that one alone.
    here.press(KeyCode::Esc);
    here.ctrl('s');
    assert_eq!(work.status(1), HumanStatus::Started);
    assert_eq!(personal.status(1), HumanStatus::Open);
    here.go_to("personal");
    let task = here
        .shell
        .session("personal")
        .domain
        .get(id)
        .expect("the task");
    assert_eq!(task.status, HumanStatus::Open);
    here.press(KeyCode::Enter);
    here.shows("@robin");
    let agents = here.agents();
    assert!(
        agents.contains("plover") && !agents.contains("heron"),
        "{agents}"
    );
    here.press(KeyCode::Esc);
    here.ctrl('d');
    assert_eq!(personal.status(1), HumanStatus::Done);
    assert_eq!(work.status(1), HumanStatus::Started);
    assert!(!work.way.heard().contains("robin") && !personal.way.heard().contains("sam"));

    // Each has files of its own, and the settings of the machine are there once.
    let dirs = ["work", "personal"].map(|name| {
        let store = &here.shell.session(name).store;
        assert_eq!(store.machine_dir(), both.device);
        store.home_dir().to_path_buf()
    });
    assert_ne!(dirs[0], dirs[1]);
    assert!(!both.device.join("tsk.json").exists());
}

/// Neither a Home that says nothing nor one that is gone holds up the other one.
#[test]
fn a_home_without_a_board_leaves_the_others_alone_and_opens_later() {
    let both = Both::new(&["at work"], &["at home"]);
    let personal = both.home("personal");
    personal.way.hold_boards();
    let asked = Instant::now();
    let mut here = both.begin(Some("work"), None);
    here.shows("at work");
    assert!(asked.elapsed() < Duration::from_secs(10), "it waited");
    let screen = here.switcher();
    assert!(screen.contains("work · online"), "{screen}");
    assert!(screen.contains("personal · opening"), "{screen}");
    here.ctrl('s');
    assert_eq!(both.home("work").status(1), HumanStatus::Started);

    // Its place says so, and takes no draft that could not be saved.
    here.go_to("personal");
    here.shows("opening the board on personal");
    here.shows("no board to show here");
    here.press(KeyCode::Char('+'));
    assert!(!here.shell.session("personal").has_unsaved_work());
    here.shell.lose_patience();
    here.shows("which cannot be reached");
    assert!(
        here.header().contains("personal · closed"),
        "{}",
        here.header()
    );

    personal.way.let_boards_go();
    here.shows("at home");
    here.until("it is online", |it| it.header().contains("personal ▾"));
    here.press(KeyCode::Char('+'));
    here.write("and more");
    here.press(KeyCode::Enter);
    assert_eq!(personal.titles(), ["at home", "and more"]);

    // One that goes away shows what is kept, and the other one goes on.
    personal.way.go_away();
    here.until("it is offline", |it| {
        it.header().contains("personal · offline")
    });
    here.shows("at home");
    here.go_to("work");
    assert!(!here.header().contains("offline"), "{}", here.header());
    let screen = here.switcher();
    assert!(screen.contains("personal · offline"), "{screen}");
    drop(here);

    // With nothing kept there is only why.
    let never = Both::new(&["at work"], &["at home"]);
    never.home("personal").way.go_away();
    let mut here = never.begin(Some("personal"), None);
    here.shows("no route to host");
    assert!(!here.shell.is_open("personal"));
    here.go_to("work");
    here.shows("at work");
    never.home("personal").way.come_back();
    here.until("it opens", |it| it.shell.is_open("personal"));
}

/// What is open on a board as its Home ends that.
#[derive(Debug, Clone, Copy)]
enum Open {
    /// `+` with a line in it.
    NewTask,
    /// The same on its page, with a note.
    NewTaskForm,
    /// A reply under the task that nobody is to see.
    NewReply,
    /// The title and the notes of that task, both with something added.
    Edit,
    /// A new task that could not be saved.
    FailedSave,
    /// A list over the page of that task, and nothing typed.
    Picker,
}

/// Its copy is still on this disk, and nobody gets to see it: not behind a draft, a failed save or a
/// list either. What somebody wrote anew is theirs, and stays until they discard it. A text of the
/// board goes with it, also when somebody changed it.
#[test]
fn a_home_that_lets_this_machine_in_no_more_shows_nothing_of_its_board() {
    for open in [
        Open::NewTask,
        Open::NewTaskForm,
        Open::NewReply,
        Open::Edit,
        Open::FailedSave,
        Open::Picker,
    ] {
        let mut state = DomainState::new();
        let origin = ProvenanceOrigin::Manual;
        let notes = Some("canary in the notes".to_string());
        let made = state.create("canary", notes, TaskScope::Global, origin, None);
        let id = made.expect("task");
        if matches!(open, Open::NewReply) {
            let draft = BlockDraft {
                why: Some("canary why".into()),
                ..Default::default()
            };
            state.block(id, draft, "claude").expect("block");
        }
        let mut work = DomainState::new();
        let made = work.create("at work", None, TaskScope::Global, origin, None);
        made.expect("task");
        let both = Both::with(&work, &state);
        let personal = both.home("personal");
        let mut here = both.open(Some("personal"), None);
        here.shows("canary");
        here.closed_says = Some("canary");
        match open {
            Open::NewTask => {
                here.press(KeyCode::Char('+'));
                here.write("half a line");
            }
            Open::NewTaskForm => {
                here.press(KeyCode::Char('+'));
                here.write("half a line");
                here.press(KeyCode::Tab);
                here.write("and a note");
                here.shows("and a note");
                let session = here.shell.session("personal");
                assert!(session.model.capture_draft_open());
            }
            Open::NewReply => {
                here.press(KeyCode::Char('r'));
                here.write("half a line");
                let session = here.shell.session("personal");
                assert_eq!(session.model.reply_draft(), Some("half a line"));
            }
            Open::Edit => {
                here.press(KeyCode::Enter);
                here.ctrl('e');
                here.write(" half a line");
                here.press(KeyCode::Tab);
                here.write(" and a note");
                here.shows("canary in the notes and a note");
            }
            Open::FailedSave => {
                here.press(KeyCode::Char('+'));
                here.write("half a line");
                personal.way.cut(Cut::BeforeTheSave);
                here.press(KeyCode::Enter);
                here.shows("save failed");
            }
            Open::Picker => {
                here.press(KeyCode::Enter);
                here.press(KeyCode::Char('@'));
                here.shows("assignee");
            }
        }
        crate::cli::serve::revoke(&personal.dir, "laptop").expect("revoked");
        here.until("it is closed", |it| !it.shell.is_open("personal"));
        assert!(!here.screen().contains("canary"), "{open:?}");
        here.shows("no longer lets this machine in");
        assert!(here.header().contains("personal · closed"), "{open:?}");
        if matches!(open, Open::Edit | Open::Picker) {
            assert!(!here.screen().contains("Not saved"), "{open:?}");
        } else {
            here.shows("Not saved");
            here.shows("half a line");
            if matches!(open, Open::NewTaskForm) {
                here.shows("and a note");
            }
            // It holds the end and the switch, like any draft, and is not taken for a save.
            assert!(!here.quits(), "{open:?}");
            here.shows("this text is not saved");
            here.press(KeyCode::Char('H'));
            assert_eq!(here.shell.shown(), "personal");
            here.press(KeyCode::Enter);
            here.shows("half a line");
            here.press(KeyCode::Char('c'));
            here.shows("copy ");
            here.shows("half a line");
            here.press(KeyCode::Esc);
        }
        here.until("nothing is left", |it| !it.screen().contains("half a"));
        here.shows("no board to show here");
        let session = here.shell.session("personal");
        assert!(session.domain.tasks().is_empty() && !session.has_unsaved_work());
        here.go_to("work");
        here.shows("at work");
        here.ctrl('s');
        assert_eq!(both.home("work").status(1), HumanStatus::Started);
        assert_eq!(personal.titles(), ["canary"], "nothing went there");
        drop(here);

        // Nor when it opens again, with the copy still there: before Home said anything, once it did,
        // and without a network after that.
        let slot = both.slot("personal");
        for is_away in [false, true] {
            assert!(slot.join("mirror.json").exists());
            match is_away {
                // Home alone has to say it.
                false => std::fs::remove_file(slot.join("refusal.json")).expect("a refusal"),
                true => personal.way.go_away(),
            }
            let mut here = both.begin(Some("personal"), None);
            here.never_says = Some("canary");
            let asked = Instant::now();
            here.shows("no longer lets this machine in");
            while asked.elapsed() < Duration::from_millis(300) {
                here.step();
                assert!(!here.shell.is_open("personal"), "{is_away}");
            }
            let screen = here.switcher();
            assert!(screen.contains("personal · closed"), "{screen}");
        }
    }
}

/// What answers may also be another machine, another tsk, or nobody that this one trusts. The kept
/// board would hide that, on an open board as on one that opens.
fn closes_when_it_is_told(code: &str, is_offline: bool) {
    let both = Both::new(&["at work"], &["canary"]);
    let mut here = both.open(Some("personal"), None);
    here.shows("canary");
    here.closed_says = Some("canary");
    if is_offline {
        both.home("personal").way.go_away();
        here.until("offline", |it| it.header().contains("personal · offline"));
    }
    here.press(KeyCode::Char('+'));
    here.write("half a line");
    both.refuse(code);
    here.until("it is closed", |it| !it.shell.is_open("personal"));
    here.shows(&format!("it says {code}"));
    here.shows("half a line");
    assert!(here.header().contains("personal · closed"), "{code}");
    here.press(KeyCode::Esc);
    here.go_to("work");
    let screen = here.switcher();
    assert!(screen.contains("personal · closed"), "{screen}");

    // Being out of reach after that brings nothing back, unless a network in between said it.
    both.leave();
    here.go_to("personal");
    if code == "redirected" {
        here.shows("canary");
        here.until("offline", |it| it.header().contains("personal · offline"));
    } else {
        let asked = Instant::now();
        while asked.elapsed() < Duration::from_millis(1200) {
            here.step();
            assert!(!here.shell.is_open("personal"), "{code}");
        }
        here.shows(&format!("it says {code}"));
    }
    both.home("personal").way.come_back();
    here.until("it is back", |it| it.header().contains("personal ▾"));
    here.shows("canary");
}

#[test]
fn another_protocol_closes_an_open_board() {
    closes_when_it_is_told("protocol-mismatch", false);
}

#[test]
fn another_home_there_closes_a_board_that_is_offline() {
    closes_when_it_is_told("wrong-home", true);
}

#[test]
fn a_refusal_that_nobody_knows_closes_an_open_board() {
    closes_when_it_is_told("not-let-in", false);
}

#[test]
fn a_network_in_between_closes_a_board_as_long_as_it_is_there() {
    closes_when_it_is_told("redirected", true);
}

/// Nobody was there as the terminal opened, so what is kept here shows. Then something else answers.
#[test]
fn a_board_that_opened_offline_closes_when_another_one_answers() {
    for code in ["protocol-mismatch", "wrong-home"] {
        for is_shown in [true, false] {
            let both = Both::new(&["at work"], &["canary"]);
            drop(both.open(Some("personal"), None));
            assert!(both.slot("personal").join("mirror.json").exists());
            both.home("personal").way.go_away();

            let mut here = both.open(Some("personal"), None);
            here.shows("canary");
            assert!(here.header().contains("personal · offline"));
            if !is_shown {
                here.go_to("work");
                here.shows("at work");
            }
            here.closed_says = Some("canary");
            both.refuse(code);
            here.until("it is closed", |it| !it.shell.is_open("personal"));
            let session = here.shell.session("personal");
            assert!(session.domain.tasks().is_empty());
            // Nor once nobody answers any more.
            both.leave();
            let asked = Instant::now();
            while asked.elapsed() < Duration::from_millis(1200) {
                here.step();
                assert!(!here.shell.is_open("personal"), "{code}");
            }
            if is_shown {
                here.go_to("work");
            }
            let screen = here.switcher();
            assert!(screen.contains("personal · closed"), "{screen}");
            here.go_to("personal");
            here.shows(&format!("it says {code}"));
            assert!(!here.screen().contains("canary"), "{}", here.screen());
        }
    }
}

/// The link was there all along, and the refusal comes over it: as the board itself is asked for, or
/// only which one there is.
fn closes_over_an_open_link(method: &str) {
    let both = Both::new(&["at work"], &["canary"]);
    let personal = both.home("personal");
    let mut here = both.open(Some("personal"), None);
    here.shows("canary");
    here.closed_says = Some("canary");
    personal.way.refuse_all(method, "protocol-mismatch");
    if method == "board" {
        personal.change(|state| {
            let origin = ProvenanceOrigin::Manual;
            let made = state.create("canary two", None, TaskScope::Global, origin, None);
            made.expect("task");
        });
    }
    here.until("it is closed", |it| !it.shell.is_open("personal"));
    here.shows("it says protocol-mismatch");
    personal.way.refuse_no_more();
    here.until("it is back", |it| it.shell.is_open("personal"));
    here.shows("canary");
}

#[test]
fn a_board_that_is_refused_over_an_open_link_closes() {
    closes_over_an_open_link("board");
}

#[test]
fn a_look_that_is_refused_over_an_open_link_closes_the_board() {
    closes_over_an_open_link("watch");
}

/// A store that is busy says nothing against the board, and nothing half done goes for it.
#[test]
fn a_home_that_cannot_read_its_store_now_keeps_its_board_open() {
    let both = Both::new(&["at work"], &["at home"]);
    let mut here = both.open(Some("personal"), None);
    here.press(KeyCode::Char('+'));
    here.write("half a line");
    both.refuse("store-error");
    let asked = Instant::now();
    while asked.elapsed() < Duration::from_millis(1500) {
        here.step();
        assert!(here.shell.is_open("personal"), "{}", here.screen());
    }
    assert!(here.screen().contains("half a line"), "{}", here.screen());
    assert!(here.shell.session("personal").model.quick_add_open());
}

/// The switcher has it from another terminal that a change waits there no more.
#[test]
fn a_closed_home_says_how_many_changes_wait_now() {
    let both = Both::new(&["at work"], &["at home"]);
    let personal = both.home("personal");
    let mut here = both.open(Some("personal"), None);
    personal.way.go_away();
    here.until("offline", |it| it.header().contains("personal · offline"));
    here.press(KeyCode::Char('+'));
    here.write("later");
    here.press(KeyCode::Enter);
    crate::cli::serve::revoke(&personal.dir, "laptop").expect("revoked");
    personal.way.come_back();
    here.until("it is closed", |it| !it.shell.is_open("personal"));
    here.shows("1 change waits");
    here.go_to("work");
    here.press(KeyCode::Char('H'));
    here.shows("personal · closed · 1 waiting");

    let link = crate::spool::Link::of(&both.homes[1].2);
    let dropped = crate::spool::change_waiting(&both.slot("personal"), &link, |waiting| {
        waiting.clear();
        Ok::<_, ()>(())
    });
    assert_eq!(dropped.expect("written"), Some(Ok(())));
    here.until("it is gone", |it| {
        let screen = it.screen();
        screen.contains("personal · closed") && !screen.contains("waiting")
    });
    here.press(KeyCode::Esc);
    here.go_to("personal");
    here.until("nor here", |it| !it.screen().contains("1 change waits"));
}

/// What is done while one is out of reach waits for it alone, and goes once it is back.
#[test]
fn a_change_made_offline_waits_in_the_switcher_until_it_is_sent() {
    let both = Both::new(&["at work"], &["at home"]);
    let personal = both.home("personal");
    let mut here = both.open(Some("personal"), None);
    personal.way.go_away();
    here.until("offline", |it| it.header().contains("personal · offline"));
    here.ctrl('s');
    here.go_to("work");
    here.press(KeyCode::Char('H'));
    here.shows("personal · offline · 1 waiting");
    here.shows("work · online");
    assert_eq!(personal.status(1), HumanStatus::Open);
    personal.way.come_back();
    here.until("it is sent", |it| {
        let screen = it.screen();
        screen.contains("personal · online") && !screen.contains("waiting")
    });
    assert_eq!(personal.status(1), HumanStatus::Started);
    assert_eq!(both.home("work").status(1), HumanStatus::Open);
}

#[test]
fn each_home_keeps_its_view_while_another_one_shows() {
    let both = Both::new(&["alpha", "beta", "gamma"], &["one", "two"]);
    let mut here = both.open(Some("work"), None);
    here.press(KeyCode::Char('/'));
    here.write("a");
    here.press(KeyCode::Enter);
    here.press(KeyCode::Down);
    let selected = here.shell.session("work").model.selected_id();
    assert!(selected.is_some());
    here.go_to("personal");
    let screen = here.screen();
    assert!(
        screen.contains("one") && !screen.contains("alpha"),
        "{screen}"
    );
    here.press(KeyCode::Char('3'));
    assert_eq!(
        here.shell.session("personal").model.nav_tab(),
        NavTab::Projects
    );

    // A smaller terminal, and a new task there meanwhile.
    here.terminal.backend_mut().0.resize(80, 24);
    here.events.0.push_back(Event::Resize(80, 24));
    here.step();
    both.home("work").change(|state| {
        let origin = ProvenanceOrigin::Manual;
        let made = state.create("delta", None, TaskScope::Global, origin, None);
        made.expect("task");
    });
    here.go_to("work");
    let model = &here.shell.session("work").model;
    assert_eq!(model.selected_id(), selected);
    assert_eq!(model.search_query(), "a");
    assert_eq!(model.nav_tab(), NavTab::Desk);
    here.shows("delta");
    assert!(here.screen().lines().all(|row| row.chars().count() <= 80));
    here.go_to("personal");
    assert_eq!(
        here.shell.session("personal").model.nav_tab(),
        NavTab::Projects
    );
}

/// A filter and the place in a long list are there again, to the row.
#[test]
fn a_filtered_list_that_was_scrolled_is_as_it_was() {
    let mut state = DomainState::new();
    for at in 0..60 {
        let origin = ProvenanceOrigin::Manual;
        let thread = ["chores", "errands"][at % 2];
        let title = format!("{thread} number {at:02}");
        let made = state.create(title, None, TaskScope::Global, origin, Some(thread.into()));
        made.expect("task");
    }
    let both = Both::with(&state, &DomainState::new());
    let mut here = both.open(Some("work"), None);
    here.press(KeyCode::Char('t'));
    here.write("chores");
    here.press(KeyCode::Enter);
    for _ in 0..25 {
        here.press(KeyCode::Down);
    }
    let rows = |here: &Shell| -> Vec<String> {
        let screen = here.screen();
        let rows = screen.lines().filter(|row| row.contains("number"));
        rows.map(str::to_string).collect()
    };
    let before = (here.header(), rows(&here));
    let model = &here.shell.session("work").model;
    let (scroll, selected) = (model.list_scroll(), model.selected_id());
    assert!(scroll > 0, "{}", here.screen());
    assert!(before.1.len() > 10 && before.1.len() < 30);
    assert!(before.1.iter().all(|row| row.contains("chores")));
    assert!(before.0.contains("#chores"), "{}", before.0);

    here.go_to("personal");
    assert!(rows(&here).is_empty(), "{}", here.screen());
    here.press(KeyCode::Down);
    here.go_to("work");
    here.step();
    assert_eq!(rows(&here), before.1);
    assert_eq!(here.header(), before.0);
    let model = &here.shell.session("work").model;
    assert_eq!(
        (model.list_scroll(), model.selected_id()),
        (scroll, selected)
    );
}

/// The palette and the header's chip lead there too, and nothing half done is left out of sight.
#[test]
fn a_draft_a_failed_save_and_an_open_card_hold_the_switch_and_the_end() {
    let both = Both::new(&["at work"], &["at home"]);
    let mut here = both.open(Some("work"), None);
    here.press(KeyCode::Char(':'));
    here.write("switch home");
    here.press(KeyCode::Enter);
    here.shows("personal · online");
    here.press(KeyCode::Esc);

    let route = BoardDispatchRoute {
        area: Rect::new(0, 0, 100, 30),
        target: BoardIntentTarget::Focused,
    };
    let asks = |here: &mut Shell| {
        let session = here.shell.session("work");
        session.dispatch(route, BoardIntent::OpenHomePicker);
        let opened = session.model.list_picker_open();
        here.step();
        opened
    };
    here.press(KeyCode::Char('+'));
    here.write("half");
    assert!(!asks(&mut here));
    here.shows("half");
    assert_eq!(here.shell.shown(), "work");

    // The answer is lost: whether it was saved is for a person to say.
    both.home("work").way.cut(Cut::BeforeTheSave);
    here.press(KeyCode::Enter);
    let has_failed = |it: &mut Shell| it.shell.session("work").has_unsaved_work();
    assert!(has_failed(&mut here), "{}", here.screen());
    assert!(!asks(&mut here));
    assert_eq!(here.shell.shown(), "work");
    assert_eq!(both.home("work").titles(), ["at work"], "not saved yet");
    let asked = Instant::now();
    while has_failed(&mut here) {
        here.press(KeyCode::Char('r'));
        assert!(asked.elapsed() < WAIT, "{}", here.screen());
        std::thread::sleep(Duration::from_millis(20));
    }
    // Without a link it waits here first, and is sent once.
    here.until("it is at Home", |_| both.home("work").titles().len() > 1);
    here.until("nothing waits", |it| !it.screen().contains("to send"));
    assert_eq!(both.home("work").titles(), ["at work", "half"]);
    assert_eq!(both.home("personal").titles(), ["at home"]);
    assert!(asks(&mut here), "{}", here.screen());
    here.press(KeyCode::Esc);

    // A draft that is not on the screen.
    here.go_to("personal");
    let work = here.shell.session("work");
    work.dispatch(route, BoardIntent::OpenCapture);
    work.dispatch(route, BoardIntent::QuickAddInsert('x'));
    assert!(!here.quits());
    assert_eq!(here.shell.shown(), "work", "it shows what would be lost");
    here.step();
    assert!(here.screen().contains('x'), "{}", here.screen());
    here.press(KeyCode::Esc);
    assert!(here.quits(), "{}", here.screen());
}

/// The repository of one Home, and one that no Home has heard of.
#[test]
fn a_home_hears_of_no_directory_that_is_not_its_own() {
    let both = Both::new(&["at work"], &["at home"]);
    let [theirs, nobodys] = ["ledger", "canary"].map(|name| {
        let clone = temp_dir(name);
        let mut git = crate::process::git_command(&clone);
        assert!(git.args(["init", "-q"]).status().expect("git").success());
        clone
    });
    let path = Launch::of(&theirs).expect("a place").place.path;
    let machine = both.homes[0].2.machine();
    // This machine is on both boards from here on.
    drop(both.open(None, None));
    both.home("work").change(|state| {
        let key = state.add_neutral_project("Ledger").expect("a project");
        let noted = state.add_checkout(&key, Some(&machine), &path);
        assert!(noted.expect("a checkout"));
    });
    // A copy of each is kept from here on.
    drop(both.open(None, None));
    let add = |here: &mut Shell, title: &str| {
        here.press(KeyCode::Char('+'));
        here.write(title);
        here.press(KeyCode::Enter);
    };
    let heard = |name: &str, word: &str| both.home(name).way.heard().contains(word);

    // It opens on the one that has it.
    let mut here = both.open(None, Some(&theirs));
    assert_eq!(here.shell.shown(), "work");
    add(&mut here, "the books");
    here.go_to("personal");
    here.shows("this is the desk");
    add(&mut here, "the plumber");
    drop(here);
    let scope = |name: &str, title: &str| {
        let state = both.home(name).load();
        let task = state.tasks().iter().find(|task| task.title == title);
        task.unwrap_or_else(|| panic!("no {title}")).scope.clone()
    };
    assert_ne!(scope("work", "the books"), TaskScope::Global);
    assert_eq!(scope("personal", "the plumber"), TaskScope::Global);
    assert!(!heard("personal", "ledger"));

    // One that nobody has is told to nobody, also not to the one that shows.
    for flag in [None, Some(ALL)] {
        let mut here = both.open(flag, Some(&nobodys));
        assert!(here.shell.shows_all());
        for name in ["work", "personal"] {
            // Nobody but a person says whose the new task is.
            here.press(KeyCode::Char('+'));
            here.shows("add to");
            here.write(name);
            here.press(KeyCode::Enter);
            here.shows(&format!("{name} · desk"));
            here.write("somewhere");
            here.press(KeyCode::Enter);
        }
        for name in ["work", "personal"] {
            here.go_to(name);
            here.shows("is not told of this directory; this is the desk");
            add(&mut here, "somewhere");
        }
    }
    assert!(!heard("work", "canary") && !heard("personal", "canary"));
    assert_eq!(scope("work", "somewhere"), TaskScope::Global);

    // A person who names a Home has that one told, and only that one.
    let mut here = both.open(Some("personal"), Some(&nobodys));
    add(&mut here, "over there");
    here.go_to("work");
    add(&mut here, "not here");
    assert_ne!(scope("personal", "over there"), TaskScope::Global);
    assert_eq!(scope("work", "not here"), TaskScope::Global);
    assert!(heard("personal", "canary") && !heard("work", "canary"));
    for dir in [&theirs, &nobodys] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

impl Shell {
    fn go_to_if_elsewhere(&mut self, name: &str) {
        if self.shell.shows_all() || self.shell.shown() != name {
            self.go_to(name);
        }
    }
}

/// Which Homes open together, and which one shows, by what is said and what is kept here.
#[test]
fn a_pinned_board_opens_alone_and_a_named_one_shows_first() {
    let both = Both::new(&[], &[]);
    let root = both.root();
    let find = |flag: Option<&str>, pin: Option<&str>| boards(&root, flag, pin, None);
    let first = |flag: Option<&str>| {
        let found = find(flag, None).expect("routed").expect("several");
        assert_eq!(found.homes.len(), 2);
        let mut homes = found.homes.into_iter();
        let home = homes.find(|(home, _)| home.slot == found.first);
        home.expect("a Home").0.name.to_string()
    };
    assert_eq!(first(Some("personal")), "personal");
    assert_eq!([first(None), first(Some(ALL))], ["work", "work"]);
    root.locked(|root| root.set_default(Some("personal")))
        .expect("a default");
    assert_eq!([first(None), first(Some(ALL))], ["personal", "personal"]);
    // Which one is first is only what the list of all goes back to.
    let is_all = |flag| find(flag, None).expect("routed").expect("several").is_all;
    assert_eq!(
        [None, Some(ALL), Some("work")].map(is_all),
        [true, true, false]
    );
    for flag in [None, Some("work"), Some("personal")] {
        assert!(find(flag, Some("work")).expect("one alone").is_none());
    }
    let refused = |flag, pin, word: &str| {
        let why = find(flag, pin).expect_err("refused");
        assert!(why.message().contains(word), "{}", why.message());
    };
    refused(Some(ALL), Some("work"), "TSK_HOME is work");
    refused(Some("wrok"), None, "no Home here is called wrok");
}

/// Outside of repositories there is nothing to say of the directory, and still nobody is told of it.
#[test]
fn a_plain_directory_opens_every_desk_without_a_word() {
    let both = Both::new(&["at work"], &["at home"]);
    let plain = temp_dir("canary");
    let mut here = both.open(None, Some(&plain));
    for (name, title) in [("work", "at work"), ("personal", "at home")] {
        here.go_to_if_elsewhere(name);
        here.shows(title);
        let screen = here.screen();
        assert!(!screen.contains("told of"), "{screen}");
        here.press(KeyCode::Char('+'));
        here.write("more");
        here.press(KeyCode::Enter);
        assert!(!both.home(name).way.heard().contains("canary"));
    }
    let _ = std::fs::remove_dir_all(&plain);
}

impl Shell {
    fn resize(&mut self, width: u16) {
        self.terminal.backend_mut().0.resize(width, 30);
        self.events.0.push_back(Event::Resize(width, 30));
        self.step();
        self.step();
    }

    /// Click the place where `text` begins, which shows once.
    fn click(&mut self, text: &str) {
        let screen = self.screen();
        assert_eq!(screen.matches(text).count(), 1, "{text}: {screen}");
        let (row, line) = screen
            .lines()
            .enumerate()
            .find(|(_, line)| line.contains(text))
            .expect("shown");
        let before = line.split(text).next().expect("the start");
        let (column, row) = (before.chars().count() as u16 + 1, row as u16);
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            let modifiers = KeyModifiers::NONE;
            self.events.0.push_back(Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers,
            }));
            self.step();
            self.step();
        }
    }
}

/// The name shows once at each width, and leads to the others also from a project's preview.
#[test]
fn the_home_in_the_header_is_clicked_and_shows_once_at_every_width() {
    let mut state = DomainState::new();
    for title in ["water", "dig"] {
        let origin = ProvenanceOrigin::Manual;
        let made = state.create(title, None, project("/w/garden"), origin, None);
        made.expect("task");
    }
    let both = Both::with(&state, &DomainState::new());
    let mut here = both.open(Some("work"), None);
    for width in [40, 80, 100, 140] {
        here.resize(width);
        for tab in ['3', '1'] {
            here.press(KeyCode::Char(tab));
            assert_eq!(here.shell.shown(), "work");
            let screen = here.screen();
            assert_eq!(
                screen.matches("work ▾").count(),
                1,
                "{width} {tab}: {screen}"
            );
        }
        here.click("work ▾");
        here.write("personal");
        here.press(KeyCode::Enter);
        assert_eq!(here.shell.shown(), "personal", "{width}: {}", here.screen());
        here.go_to("work");
    }

    // The preview of a project beside the list, and then with the keys.
    here.press(KeyCode::Char('3'));
    here.press(KeyCode::Down);
    here.press(KeyCode::Right);
    here.press(KeyCode::Right);
    let model = &here.shell.session("work").model;
    assert!(model.project_right_seat_focused(), "{}", here.screen());
    here.go_to("personal");
    here.go_to("work");
    let model = &here.shell.session("work").model;
    assert!(model.project_right_seat_focused(), "{}", here.screen());
    here.press(KeyCode::Char(':'));
    here.write("switch home");
    here.press(KeyCode::Enter);
    here.write("personal");
    here.press(KeyCode::Enter);
    assert_eq!(here.shell.shown(), "personal", "{}", here.screen());
}

/// A change that Home did not take, for a card.
fn trouble() -> SyncTrouble {
    SyncTrouble {
        slot: uuid::Uuid::nil(),
        link: crate::spool::Link {
            home_id: EnvId::parse("home-664a1c4a").expect("an id"),
            board_generation: uuid::Uuid::nil(),
            device_id: uuid::Uuid::nil(),
        },
        seq: 5,
        home: "work".into(),
        is_conflict: false,
        why: "no such task".into(),
        tasks: vec![SyncTask {
            name: "T12".into(),
            title: "Fix login".into(),
            parts: Vec::new(),
        }],
        can_keep_mine: true,
        gone: false,
        behind: 0,
    }
}

/// A card waits for an answer, on the board and on the preview of a project. Nobody would be asked
/// for it on another board.
#[test]
fn an_open_card_is_answered_before_the_switch() {
    let mut state = DomainState::new();
    let origin = ProvenanceOrigin::Manual;
    let made = state.create("water", None, project("/w/garden"), origin, None);
    made.expect("task");
    for on_preview in [false, true] {
        let both = Both::with(&state, &DomainState::new());
        let mut here = both.open(Some("work"), None);
        here.resize(140);
        if on_preview {
            here.press(KeyCode::Char('3'));
            here.press(KeyCode::Down);
            here.press(KeyCode::Right);
            here.press(KeyCode::Right);
        }
        let model = &mut here.shell.session("work").model;
        assert_eq!(model.project_right_seat_focused(), on_preview);
        let asked = model.input_target_mut();
        asked.set_sync_trouble(Some(trouble()));
        assert!(asked.open_sync_card());
        here.press(KeyCode::Null);
        here.shows("Change #5");

        // No key of the card leads away, and what else might do it is refused.
        here.press(KeyCode::Char('H'));
        assert!(!here.shell.session("work").has_unsaved_work());
        let area = Rect::new(0, 0, 140, 30);
        for target in [BoardIntentTarget::Focused, BoardIntentTarget::Outer] {
            let session = here.shell.session("work");
            let route = BoardDispatchRoute { area, target };
            session.dispatch(route, BoardIntent::OpenHomePicker);
            assert!(!session.model.list_picker_open());
            here.shows("answer the open card first");
            assert_eq!(here.shell.shown(), "work");
            here.shows("Change #5");
        }
        let model = &mut here.shell.session("work").model;
        assert!(model.input_target_mut().sync_card().is_some());
        here.press(KeyCode::Char('c'));
        let model = &mut here.shell.session("work").model;
        assert!(model.input_target_mut().sync_card().is_none());
        here.go_to("personal");
        here.go_to("work");
        here.until("the refusal went with the card", |it| {
            !it.screen().contains("answer the open card first")
        });
    }
}

/// `shift+H` on a page, and whose page it is: that shows at every width, and in every place a page has.
#[test]
fn a_page_says_whose_it_is_and_leads_to_the_others() {
    let both = Both::new(&["at work"], &["at home"]);
    let mut here = both.open(Some("work"), None);
    // Who is there comes a moment after the board, and would change the screens that are compared.
    here.shows("1/1 connected");
    for width in [40, 80, 100, 140] {
        here.resize(width);
        here.press(KeyCode::Enter);
        // Beside the list, beside the narrow one, and alone.
        for _ in 0..3 {
            let screen = here.screen();
            assert_eq!(
                screen.matches("work ▾").count() + screen.matches("· work ").count(),
                1,
                "{width}: {screen}"
            );
            here.press(KeyCode::Right);
        }
        assert_eq!(
            here.shell.session("work").model.input_mode(),
            BoardInputMode::TaskPage
        );
        let screen = here.screen();
        here.press(KeyCode::Char('H'));
        here.shows("personal · online");
        here.press(KeyCode::Esc);
        assert_eq!(here.screen(), screen, "{width}: the page is as it was");
        here.go_to("personal");
        assert!(here.screen().contains("at home"), "{}", here.screen());
        here.go_to("work");
        assert_eq!(here.screen(), screen, "{width}");
        if width < 110 {
            here.click("work ▾");
            here.shows("personal · online");
            here.press(KeyCode::Esc);
        }
        // An editor takes the letter.
        here.ctrl('e');
        here.press(KeyCode::Char('H'));
        here.shows("at workH");
        for _ in 0..6 {
            here.press(KeyCode::Esc);
            if here.shell.session("work").model.input_mode() == BoardInputMode::Normal {
                break;
            }
        }
    }
    // The page of a new task has it too.
    here.resize(80);
    here.press(KeyCode::Char('+'));
    here.press(KeyCode::Tab);
    here.shows("work ▾");
    drop(here);

    // With one Home the key does nothing, and the row above a title is empty.
    let home = HomeMachine::new(&["the first"]);
    let laptop = Laptop::new(&home);
    let mut alone = laptop.open(&home);
    alone.shows("the first");
    alone.shows("1/1 connected");
    alone.press(KeyCode::Enter);
    let screen = alone.screen();
    assert_eq!(screen.lines().next().map(str::trim), Some(""), "{screen}");
    alone.press(KeyCode::Char('H'));
    assert_eq!(alone.screen(), screen);
}

/// An approval is signed for the Home that shows, which is said before, on the page and after.
#[test]
fn an_approval_says_which_home_it_is_for() {
    let both = Both::new(&[], &["at home"]);
    let machine = both.homes[0].2.machine();
    // This machine is on both boards from here on.
    drop(both.open(None, None));
    let id = both.home("work").change(|state| {
        let origin = ProvenanceOrigin::Manual;
        let created = state.create("greet", None, project("/w/app"), origin, None);
        let id = created.expect("task");
        let assigned = state.assign(id, Some(Assignee::agent("claude")));
        assigned.expect("assign");
        state.set_task_env(id, Some(machine)).expect("env");
        id
    });
    let mut here = both.open(Some("work"), None);
    let app = Some(PathBuf::from("/w/app"));
    here.shell.session("work").model.set_selected_project(app);
    // Nothing asks for a frame when a test sets it, and a new size does.
    here.resize(140);
    here.shows("greet");
    here.press(KeyCode::Enter);
    // The page alone, which has no list with a header beside it.
    here.press(KeyCode::Right);
    here.press(KeyCode::Right);
    here.shows("open · app · work ");
    let approve = |here: &mut Shell| {
        here.press(KeyCode::Char(':'));
        here.write("approve launch");
        here.shows("approve launch for work");
        here.press(KeyCode::Enter);
    };
    approve(&mut here);
    here.shows("tsk approve --key --home work makes one");
    assert_eq!(both.home("work").load().launch_approved(id), Some(false));
    crate::signing::OwnerKey::read_or_make(&both.slot("work")).expect("key");
    here.resize(100);
    approve(&mut here);
    here.shows("approved T1 on work for laptop");
    assert!(here.screen().contains("work ▾"), "{}", here.screen());
    assert_eq!(both.home("work").load().launch_approved(id), Some(true));
}

/// A board-supplied completion inserted into quick-add leaves with a revoked Home: it never
/// survives on `Not saved` or reaches the clipboard, whether left on the line, edited further,
/// expanded to the full draft, or held behind save recovery. A static `!` token pick without any
/// board name keeps the user's own typed text.
#[test]
fn completed_board_names_on_quick_add_never_survive_home_revocation() {
    #[derive(Debug, Clone, Copy)]
    enum Case {
        /// Pick a board project name via `!p` and keep typing on the line.
        LineCompleted,
        /// Pick a board thread name via `!t`, expand with `Tab`, and add fresh notes.
        ExpandedWithFreshNotes,
        /// Pick a board project name via `!p`, fail the save (`SaveRecovery`), then revoke.
        FailedSaveCompleted,
        /// Pick only a static token (`!p`) from the lone `!` menu — no board text inserted.
        StaticTokenOnly,
        /// Complete a board name, save-and-next (`shift+Enter`), then type fresh user-only text.
        SaveAndNextFreshLine,
    }

    for case in [
        Case::LineCompleted,
        Case::ExpandedWithFreshNotes,
        Case::FailedSaveCompleted,
        Case::StaticTokenOnly,
        Case::SaveAndNextFreshLine,
    ] {
        let mut work = DomainState::new();
        work.create(
            "at work",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        )
        .expect("work task");
        let mut state = DomainState::new();
        state
            .create(
                "secret task",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                Some("canarythr".into()),
            )
            .expect("personal desk task");
        state
            .create(
                "project task",
                None,
                project("/repos/canaryproj"),
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("personal project task");
        let both = Both::with(&work, &state);
        let personal = both.home("personal");
        let mut here = both.open(Some("personal"), None);
        here.shows("secret task");
        here.closed_says = Some("canary");

        here.press(KeyCode::Char('+'));
        match case {
            Case::LineCompleted => {
                here.write("draft !p can");
                here.shows("canaryproj");
                here.press(KeyCode::Tab);
                here.write("more words");
                assert!(
                    here.shell
                        .session("personal")
                        .model
                        .quick_add_title_value()
                        .contains("canaryproj"),
                    "completion must have inserted board project name"
                );
            }
            Case::ExpandedWithFreshNotes => {
                here.write("draft !t can");
                here.shows("canarythr");
                here.press(KeyCode::Tab);
                // Now expand to Notes and type user-owned notes.
                here.press(KeyCode::Tab);
                here.write("user owned note");
                here.shows("user owned note");
            }
            Case::FailedSaveCompleted => {
                here.write("draft !p can");
                here.shows("canaryproj");
                here.press(KeyCode::Tab);
                personal.way.cut(Cut::BeforeTheSave);
                here.press(KeyCode::Enter);
                here.shows("save failed");
            }
            Case::StaticTokenOnly => {
                here.write("my own draft !");
                here.shows("!p project");
                here.press(KeyCode::Tab);
                // Dismiss the `!p` name list without picking any board name.
                here.press(KeyCode::Esc);
            }
            Case::SaveAndNextFreshLine => {
                here.write("first !p can");
                here.shows("canaryproj");
                here.press(KeyCode::Tab);
                here.key(KeyCode::Enter, KeyModifiers::SHIFT);
                here.until("first task saved and next line ready", |it| {
                    it.screen().contains("title…")
                });
                here.write("fresh user line");
            }
        }

        crate::cli::serve::revoke(&personal.dir, "laptop").expect("revoked");
        here.until("it is closed", |it| !it.shell.is_open("personal"));
        let screen = here.screen();
        assert!(
            !screen.contains("canary"),
            "{case:?}: leaked to screen:\n{screen}"
        );
        let kept = here.shell.session("personal").model.typed_text().plain();
        assert!(
            !kept.contains("canary"),
            "{case:?}: leaked to typed_text: {kept:?}"
        );

        match case {
            Case::LineCompleted | Case::FailedSaveCompleted => {
                assert!(
                    !screen.contains("Not saved"),
                    "{case:?}: board-tainted line must not open Not saved:\n{screen}"
                );
            }
            Case::ExpandedWithFreshNotes => {
                here.shows("Not saved");
                here.shows("user owned note");
                assert!(
                    !kept.contains("draft"),
                    "{case:?}: tainted title must stay out"
                );
                assert!(
                    !kept.contains("canarythr"),
                    "{case:?}: tainted thread must stay out"
                );
                assert!(
                    kept.contains("user owned note"),
                    "{case:?}: fresh notes kept"
                );
                here.press(KeyCode::Char('c'));
                here.shows("copy ");
                here.press(KeyCode::Esc);
            }
            Case::StaticTokenOnly => {
                here.shows("Not saved");
                here.shows("my own draft !p");
                here.press(KeyCode::Esc);
            }
            Case::SaveAndNextFreshLine => {
                here.shows("Not saved");
                here.shows("fresh user line");
                assert!(
                    kept.contains("fresh user line"),
                    "fresh post-shift+Enter line must be preserved: {kept:?}"
                );
                here.press(KeyCode::Esc);
            }
        }
    }
}
