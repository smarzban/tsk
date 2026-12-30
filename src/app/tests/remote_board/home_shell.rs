//! The boards of two Homes in one terminal, over the real loop, server, client and transport.

use super::*;
use crate::app::home_shell::{HomeShell, Opening};
use crate::cli::home::route::{boards, ALL};

/// A laptop with the Homes `work` and `personal`.
struct Both {
    device: PathBuf,
    homes: [(&'static str, HomeMachine, HomeCredentials); 2],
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
        let device = temp_dir("both");
        let homes = [("work", work), ("personal", personal)].map(|(name, state)| {
            let home = HomeMachine::serving(&format!("https://{name}.example.ts.net"), state);
            let own = home
                .way
                .join_beside(name, &home.dir, "laptop", Role::Owner, &device);
            (name, home, own)
        });
        Self { device, homes }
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
            let link = HomeLink::keeping(at.way.way(own.clone()), name, dir, own);
            let guard = Guard::new(self.root(), own.home_id.clone());
            let backend = RemoteBoardBackend::new(link, dir, own.machine(), None)
                .with_settings_in(self.device.clone())
                .guarded_by(guard);
            Opening {
                home,
                backend,
                routed: Some(routed),
            }
        });
        let area = Rect::new(0, 0, 100, 30);
        let backend = NoCursorReplyBackend(TestBackend::new(area.width, area.height));
        Shell {
            shell: HomeShell::new(opening.collect(), found.first, &opened_by(OWNER), area),
            terminal: Terminal::new(backend).expect("terminal"),
            input: enable_terminal_input_on(Vec::new(), false).expect("input"),
            events: Script::default(),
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
}

impl Shell {
    fn step(&mut self) -> Step {
        let step = self
            .shell
            .step(&mut self.terminal, &mut self.input, &mut self.events);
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
        assert_eq!(self.shell.shown(), name, "{}", self.screen());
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

/// Its copy is still on this disk, and nobody gets to see it.
#[test]
fn a_home_that_lets_this_machine_in_no_more_shows_nothing_of_its_board() {
    let both = Both::new(&["at work"], &["canary"]);
    let personal = both.home("personal");
    let mut here = both.open(Some("personal"), None);
    here.shows("canary");
    here.press(KeyCode::Char('+'));
    here.write("half a line");
    crate::cli::serve::revoke(&personal.dir, "laptop").expect("revoked");
    // What was begun is not taken away.
    here.shows("half a line");
    here.until("Home says so", |it| {
        it.header().contains("closed") || {
            it.screen().contains("half a line") && it.shell.has_ended("personal")
        }
    });
    here.shows("half a line");
    here.press(KeyCode::Esc);
    here.until("it is closed", |it| !it.shell.is_open("personal"));
    here.shows("no longer lets this machine in");
    assert!(!here.screen().contains("canary"), "{}", here.screen());
    here.go_to("work");
    here.shows("at work");
    here.ctrl('s');
    assert_eq!(both.home("work").status(1), HumanStatus::Started);
    drop(here);

    // Nor without a network, where the kept copy would open.
    personal.way.go_away();
    let mut here = both.begin(Some("personal"), None);
    let asked = Instant::now();
    here.shows("no longer lets this machine in");
    while asked.elapsed() < Duration::from_secs(1) {
        here.step();
        assert!(!here.screen().contains("canary"), "{}", here.screen());
    }
    let screen = here.switcher();
    assert!(screen.contains("personal · closed"), "{screen}");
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
    here.until("it is saved", |_| true);
    let asked = Instant::now();
    while has_failed(&mut here) {
        here.press(KeyCode::Char('r'));
        assert!(asked.elapsed() < WAIT, "{}", here.screen());
        std::thread::sleep(Duration::from_millis(20));
    }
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
        here.shows("is not told of this directory; this is the desk");
        for name in ["work", "personal"] {
            here.go_to_if_elsewhere(name);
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
        if self.shell.shown() != name {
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
