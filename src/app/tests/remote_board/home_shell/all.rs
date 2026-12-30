//! The list of all Homes, over the same loop, servers and links.

mod adding;
mod closing;
mod mouse;
mod undo;

use super::*;
use std::rc::Rc;

use crate::ui::board::AllView;
use crate::ui::input::HomePress;
use crate::ui::queue::{HomeRow, NavTab};
use uuid::Uuid;

const BOTH: [&str; 2] = ["work", "personal"];

/// A board whose `T12` is in the project `app`. Another one made of the very same state has the same
/// tasks: ids, numbers, titles and the project.
fn same() -> DomainState {
    let mut state = DomainState::new();
    for number in 1..=12 {
        let scope = match number {
            12 => project("/w/app"),
            _ => TaskScope::Global,
        };
        let origin = ProvenanceOrigin::Manual;
        let made = state.create(format!("chore {number}"), None, scope, origin, None);
        made.expect("task");
    }
    let last = state.tasks().last().expect("a task").id;
    let started = HumanStatus::Started;
    let changed = state.change_status(&[last], started, false);
    changed.expect("status");
    state
}

/// The id of the task that gets this number once the board is saved.
fn nth(state: &DomainState, number: usize) -> Uuid {
    state.tasks()[number - 1].id
}

/// Both boards with the same `T12`, open in one list.
fn twins() -> (Both, Shell, Uuid) {
    let state = same();
    let both = Both::with(&state, &state);
    let here = both.open(None, None);
    let id = nth(&state, 12);
    (both, here, id)
}

fn other(name: &str) -> &'static str {
    match name {
        "work" => "personal",
        _ => "work",
    }
}

/// Both boards with one task each.
fn one_each(work: &str, personal: &str) -> (Both, Shell, [Uuid; 2]) {
    let both = Both::new(&[work], &[personal]);
    let here = both.open(None, None);
    let ids = BOTH.map(|name| both.home(name).task(1).id);
    (both, here, ids)
}

/// Have another terminal set this task there to `status`.
fn elsewhere(home: &HomeMachine, id: Uuid, status: HumanStatus) {
    home.change(|state| state.change_status(&[id], status, false).map(drop))
        .expect("status");
}

/// What was copied on a board since.
type Copied = Rc<std::cell::RefCell<Vec<String>>>;

impl Shell {
    /// Keep what the board of `name` copies, in place of the clipboard.
    fn copies(&mut self, name: &str) -> Copied {
        let copied = Copied::default();
        let kept = Rc::clone(&copied);
        self.shell.session(name).set_clipboard(move |text| {
            kept.borrow_mut().push(text.to_string());
            true
        });
        copied
    }

    /// Go to the list of projects, and into the first one of `name` beside it. The terminal is wide.
    fn open_a_project_of(&mut self, name: &str) {
        self.press(KeyCode::Char('3'));
        for _ in 0..4 {
            if self.shell.shown() == name {
                break;
            }
            self.press(KeyCode::Down);
        }
        for _ in 0..2 {
            if !self.shell.session(name).model.project_right_seat_focused() {
                self.press(KeyCode::Right);
            }
        }
        let is_in = self.shell.session(name).model.project_right_seat_focused();
        assert!(is_in && self.shell.shown() == name, "{}", self.screen());
    }

    /// The list as it is now. It is the same one until something on it changes.
    fn list(&mut self) -> Rc<AllView> {
        let shown = self.shell.shown().to_string();
        let model = &self.shell.session(&shown).model;
        model.all_view().cloned().expect("the list")
    }

    /// Press the left button and let it go at `at`.
    fn click_at(&mut self, at: (u16, u16)) {
        self.mouse(MouseEventKind::Down(MouseButton::Left), at);
        self.mouse(MouseEventKind::Up(MouseButton::Left), at);
    }

    /// Put the cursor on the task `id` of the Home that is called `name`, with the keys alone.
    fn select(&mut self, name: &str, id: Uuid) {
        for _ in 0..80 {
            if self.shell.cursor() == (name, Some(id)) {
                return;
            }
            self.press(KeyCode::Down);
        }
        panic!("{name} has no such row: {}", self.screen());
    }

    fn slot(&mut self, name: &str) -> Uuid {
        self.shell.session(name).model.own_slot()
    }

    fn place(&self, text: &str) -> (u16, u16) {
        let screen = self.screen();
        assert_eq!(screen.matches(text).count(), 1, "{text}: {screen}");
        let mut rows = screen.lines().enumerate();
        let (row, line) = rows.find(|(_, line)| line.contains(text)).expect("shown");
        let before = line.split(text).next().expect("the start");
        (before.chars().count() as u16 + 1, row as u16)
    }

    fn mouse(&mut self, kind: MouseEventKind, (column, row): (u16, u16)) {
        self.events.0.push_back(Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
        self.step();
        self.step();
    }

    fn marked(&mut self) -> [usize; 2] {
        BOTH.map(|name| self.shell.session(name).model.marked_count())
    }

    /// Have the shell do `intent`, as a click or a key would ask for it.
    fn ask(&mut self, intent: BoardIntent) {
        let name = self.shell.shown().to_string();
        let area = Rect::new(0, 0, 100, 30);
        let target = BoardIntentTarget::Outer;
        let route = BoardDispatchRoute { area, target };
        self.shell.session(&name).ask(route, intent);
        self.step();
        self.step();
    }
}

fn statuses(both: &Both, number: u64) -> [HumanStatus; 2] {
    BOTH.map(|name| both.home(name).status(number))
}

/// Each row says whose it is, and a verb is for that one alone, in whichever order they come.
#[test]
fn the_same_task_of_two_homes_is_two_rows_and_a_verb_is_for_one() {
    for name in BOTH {
        let (both, mut here, id) = twins();
        assert!(here.shell.shows_all());
        assert!(here.header().contains("all ▾"), "{}", here.header());
        let screen = here.screen();
        for row in ["T12 chore 12  app · work", "T12 chore 12  app · personal"] {
            assert_eq!(screen.matches(row).count(), 1, "{row}: {screen}");
        }
        for clicked in [other(name), name] {
            here.click(&format!("chore 12  app · {clicked}"));
            assert_eq!(here.shell.cursor(), (clicked, Some(id)));
        }
        here.ctrl('n');
        let changed = both.home(name).status(12);
        assert_eq!(changed, HumanStatus::Ready, "{}", here.screen());
        assert_eq!(both.home(other(name)).status(12), HumanStatus::Started);

        // Its page is of the same Home, and what is done there too.
        here.select(other(name), id);
        here.press(KeyCode::Enter);
        assert!(
            here.header_or_first().contains(other(name)),
            "{}",
            here.screen()
        );
        here.ctrl('d');
        assert_eq!(both.home(other(name)).status(12), HumanStatus::Done);
        assert_eq!(both.home(name).status(12), HumanStatus::Ready);
    }
}

impl Shell {
    /// The first row, which a page has instead of the header.
    fn header_or_first(&self) -> String {
        self.screen().lines().next().unwrap_or_default().to_string()
    }
}

/// The page beside the list is of the row under the cursor, with the names and people of its Home.
#[test]
fn the_page_beside_the_list_goes_with_the_cursor_to_the_other_home() {
    let mut state = same();
    let id = nth(&state, 12);
    let assigned = state.assign(id, Some(Assignee::you()));
    assert!(assigned.expect("assigned"));
    let both = Both::with(&state, &state);
    both.home("work").configure(&settings("sam", "heron"));
    both.home("personal").configure(&settings("dana", "osprey"));
    let mut here = both.open(None, None);
    here.resize(160);
    here.press(KeyCode::Right);
    for (name, is, agent, not) in [
        ("work", "@sam", "heron", "osprey"),
        ("personal", "@dana", "osprey", "heron"),
        ("work", "@sam", "heron", "osprey"),
    ] {
        here.select(name, id);
        let screen = here.screen();
        let page: Vec<&str> = screen
            .lines()
            .filter_map(|row| row.split('│').nth(1))
            .collect();
        let page = page.join("\n");
        assert!(page.contains(&format!("app · {name}")), "{screen}");
        assert!(page.contains(is), "{screen}");
        let agents = here.agents();
        assert!(agents.contains(agent) && !agents.contains(not), "{agents}");
    }
    let [work, personal] = BOTH.map(|name| both.home(name).way.heard());
    assert!(!work.contains("osprey") && !personal.contains("heron"));
}

/// Every list to choose from has what that one Home has.
#[test]
fn what_a_task_waits_for_is_chosen_from_its_own_home() {
    let mut mine = same();
    let mut theirs = same();
    for (state, title) in [(&mut mine, "only at work"), (&mut theirs, "only at home")] {
        let origin = ProvenanceOrigin::Manual;
        let made = state.create(title, None, TaskScope::Global, origin, None);
        made.expect("task");
    }
    let both = Both::with(&mine, &theirs);
    let mut here = both.open(None, None);
    for (name, state, has, lacks) in [
        ("work", &mine, "only at work", "only at home"),
        ("personal", &theirs, "only at home", "only at work"),
    ] {
        here.select(name, nth(state, 1));
        here.press(KeyCode::Char(':'));
        here.write("set after");
        here.press(KeyCode::Enter);
        here.write("only at");
        // The list is behind the card, so only its own rows are looked at.
        let options = here.shell.session(name).model.visible_list_picker_options();
        let options = options.into_iter().map(|(_, option)| option.label);
        let options: Vec<String> = options.collect();
        assert!(options.iter().any(|row| row.contains(has)), "{options:?}");
        assert!(
            !options.iter().any(|row| row.contains(lacks)),
            "{options:?}"
        );
        here.press(KeyCode::Enter);
        here.key(KeyCode::Enter, KeyModifiers::SHIFT);
        let after = |name: &str| both.home(name).task(1).after.len();
        assert_eq!(after(name), 1, "{}", here.screen());
    }
    assert_eq!(both.home("work").task(1).after, [13]);
    assert_eq!(both.home("personal").task(1).after, [13]);
}

/// Marks are in one Home, whichever way another row is marked, and a refusal takes none away.
#[test]
fn marked_tasks_are_of_one_home() {
    let (both, mut here, id) = twins();
    here.resize(100);
    let mark = "the marked tasks are in work";
    here.select("work", id);
    here.press(KeyCode::Char('M'));
    here.press(KeyCode::Char(' '));
    assert_eq!(here.marked(), [1, 0]);

    // With the keys.
    here.select("personal", id);
    here.shows("multi-select · 1 in work selected");
    here.press(KeyCode::Char(' '));
    here.shows(mark);
    assert_eq!(here.marked(), [1, 0]);
    // As a range, from the one row to the other and on.
    for direction in [KeyCode::Up, KeyCode::Down] {
        here.key(direction, KeyModifiers::SHIFT);
        assert_eq!(here.marked(), [1, 0], "{}", here.screen());
    }
    here.select("work", id);
    for direction in [KeyCode::Up, KeyCode::Down] {
        here.key(direction, KeyModifiers::SHIFT);
        assert_eq!(here.marked()[1], 0, "{}", here.screen());
        assert_eq!(
            here.shell.shown(),
            "work",
            "it ends where the other one begins"
        );
    }
    let marked = here.marked()[0];
    // With the mouse.
    here.click("T12 chore 12  app · personal");
    here.shows(mark);
    assert_eq!(here.marked(), [marked, 0]);
    // A whole group.
    here.press(KeyCode::Char('g'));
    here.write("project");
    here.press(KeyCode::Enter);
    let headers = BOTH.map(|name| {
        let model = &here.shell.session(name).model;
        let mut rows = model.visible_ids().to_vec().into_iter();
        rows.find(|row| crate::ui::queue::is_group_header_id(*row))
            .expect("a group")
    });
    here.select("work", headers[0]);
    here.press(KeyCode::Char('M'));
    let marked = here.marked();
    assert!(marked[0] > 0 && marked[1] == 0, "{marked:?}");
    here.select("personal", headers[1]);
    here.press(KeyCode::Char('M'));
    here.shows(mark);
    assert_eq!(here.marked(), marked);

    // And the verb is for those, wherever the cursor is by now.
    let before = both.home("personal").load();
    here.ctrl('d');
    let state = both.home("work").load();
    let done = state
        .tasks()
        .iter()
        .filter(|task| task.status == HumanStatus::Done);
    assert_eq!(done.count(), marked[0], "{}", here.screen());
    assert_eq!(both.home("personal").load().tasks(), before.tasks());
    assert_eq!(here.marked(), [0, 0]);

    // They end with the list, and so does the mode.
    here.select("personal", id);
    here.press(KeyCode::Char('M'));
    here.press(KeyCode::Char(' '));
    assert_eq!(here.marked(), [0, 1]);
    here.go_to("personal");
    here.go_to(ALL);
    assert_eq!(here.marked(), [0, 0]);
    let model = &here.shell.session("personal").model;
    assert!(!model.mark_mode_active(), "{}", here.screen());
}

/// `ctrl+u` goes back through what was done here, each time in the Home where that was. After a delete the
/// cursor is on a row of the other one, which says nothing.
#[test]
fn undo_is_for_the_home_where_something_was_done_last() {
    let (both, mut here, id) = twins();
    here.ctrl('u');
    here.shows("nothing was done from here yet");
    // Something that leaves the row where it is.
    let first = both.home("personal").task(1).id;
    here.select("personal", first);
    here.ctrl('n');
    here.select("work", id);
    here.ctrl('x');
    here.ctrl('x');
    here.shows("Deleted work:T12");
    let is_deleted = || both.home("work").load().get(id).expect("T12").soft_deleted;
    assert!(is_deleted());
    // Its row is gone, and the one next to it is of the other Home.
    assert_eq!(here.shell.shown(), "personal", "{}", here.screen());

    here.ctrl('u');
    here.shows("work · undone");
    assert!(!here.screen().contains("Deleted"), "{}", here.screen());
    assert!(!is_deleted());
    assert_eq!(both.home("personal").status(1), HumanStatus::Ready);
    here.ctrl('u');
    here.shows("personal · undone");
    assert_eq!(both.home("personal").status(1), HumanStatus::Open);
    assert_eq!(statuses(&both, 12), [HumanStatus::Started; 2]);
    here.ctrl('u');
    here.shows("nothing was done from here yet");
    // The palette says it before.
    here.select("personal", id);
    here.ctrl('n');
    here.press(KeyCode::Char(':'));
    here.write("undo");
    here.shows("undo in personal");
    here.press(KeyCode::Esc);
}

/// What is done and undone on the board of one Home counts too: it is the same terminal.
#[test]
fn undo_on_the_list_knows_what_was_done_on_the_board_of_one_home() {
    let (both, mut here, _) = twins();
    let ids = [1, 2].map(|number| both.home("work").task(number).id);
    let statuses = || [1, 2].map(|number| both.home("work").status(number));
    let (open, ready) = (HumanStatus::Open, HumanStatus::Ready);
    // This one is of another terminal, and stays.
    both.home("work").change(|state| {
        let done = state.change_status(&[ids[1]], ready, false);
        done.expect("status");
    });
    here.select("work", ids[0]);
    here.ctrl('n');
    assert_eq!(statuses(), [ready, ready]);
    here.go_to("work");
    here.ctrl('u');
    assert_eq!(statuses(), [open, ready], "{}", here.screen());
    here.go_to(ALL);
    here.ctrl('u');
    here.shows("nothing was done from here yet");
    assert_eq!(statuses(), [open, ready], "{}", here.screen());

    here.go_to("personal");
    here.select("personal", ids[0]);
    here.ctrl('n');
    assert_eq!(both.home("personal").status(1), ready);
    here.go_to(ALL);
    here.select("work", ids[1]);
    here.ctrl('u');
    here.shows("personal · undone");
    assert_eq!(both.home("personal").status(1), open);
    assert_eq!(statuses(), [open, ready]);
}

/// An archived row is taken back by itself, in its own Home, and is never what another undo falls on.
#[test]
fn undo_on_an_archived_row_is_for_that_row() {
    let mut state = same();
    let id = nth(&state, 5);
    state.archive_task(id).expect("archived");
    let both = Both::with(&state, &state);
    let mut here = both.open(None, None);
    let last = nth(&state, 12);
    here.select("work", last);
    here.ctrl('n');
    here.press(KeyCode::Char('d'));
    here.ask(BoardIntent::ToggleArchivedGroup);
    here.select("personal", id);
    here.ctrl('u');
    let archived = |name: &str| both.home(name).task(5).archived;
    assert!(
        !archived("personal") && archived("work"),
        "{}",
        here.screen()
    );
    assert_eq!(both.home("work").status(12), HumanStatus::Ready);

    // The board of work finds itself a row as it hears of a change, which may be the archived one.
    here.ask(BoardIntent::SelectNext);
    here.select("personal", last);
    here.ctrl('o');
    here.shell.session("work").model.put_cursor(id);
    here.ctrl('u');
    here.shows("personal · undone");
    here.ctrl('u');
    here.shows("work · undone");
    assert!(archived("work") && !archived("personal"));
    assert_eq!(statuses(&both, 12), [HumanStatus::Started; 2]);
    here.ctrl('u');
    here.shows("nothing was done from here yet");
    assert!(archived("work") && !archived("personal"));
}

/// A deleted row may leave the cursor on an archived one. Nobody chose that, so the delete is what is undone.
#[test]
fn undo_is_not_for_an_archived_row_that_the_cursor_fell_on() {
    let mut state = DomainState::new();
    let origin = ProvenanceOrigin::Manual;
    let [live, old] = ["live", "old"].map(|title| {
        let made = state.create(title, None, TaskScope::Global, origin, None);
        made.expect("task")
    });
    state.archive_task(old).expect("archived");
    let both = Both::with(&DomainState::new(), &state);
    let mut here = both.open(None, None);
    here.press(KeyCode::Char('d'));
    here.ask(BoardIntent::ToggleArchivedGroup);
    here.shows("old");
    here.select("personal", live);
    here.ctrl('x');
    here.ctrl('x');
    assert_eq!(
        here.shell.cursor(),
        ("personal", Some(old)),
        "{}",
        here.screen()
    );
    here.ctrl('u');
    here.shows("personal · undone");
    let state = both.home("personal").load();
    assert!(!state.get(live).expect("live").soft_deleted);
    assert!(state.get(old).expect("old").archived);
}

/// Of a Home that closes nothing is on the next frame, whatever is open, and its draft stays.
fn is_hidden_at_once(code: &str) {
    for (open, width) in [
        ("list", 100),
        ("page", 100),
        ("beside", 160),
        ("draft", 100),
    ] {
        let mut state = DomainState::new();
        let origin = ProvenanceOrigin::Manual;
        let made = state.create("canary", None, project("/w/canary"), origin, None);
        let id = made.expect("task");
        let started = HumanStatus::Started;
        state.change_status(&[id], started, false).expect("status");
        let mut work = DomainState::new();
        let made = work.create("at work", None, TaskScope::Global, origin, None);
        made.expect("task");
        let both = Both::with(&work, &state);
        let mut here = both.open(None, None);
        here.resize(width);
        here.select("personal", id);
        match open {
            "page" => here.press(KeyCode::Enter),
            "beside" => here.press(KeyCode::Right),
            "draft" => {
                here.press(KeyCode::Char('+'));
                here.write("personal");
                here.press(KeyCode::Enter);
                here.write("half a line");
            }
            _ => {}
        }
        here.shows(if open == "draft" {
            "half a line"
        } else {
            "canary"
        });
        here.closed_says = Some("canary");
        both.refuse(code);
        here.until("it is closed", |it| !it.shell.is_open("personal"));
        assert!(here.shell.shows_all());
        here.shows("at work");
        here.shows("personal closed");
        assert!(
            here.header().contains("all (1/2) ▾"),
            "{open}: {}",
            here.header()
        );
        assert!(
            !here.screen().contains("canary"),
            "{open}: {}",
            here.screen()
        );
        if open == "draft" {
            here.shows("Not saved");
            here.shows("half a line");
            assert!(!here.quits());
            here.press(KeyCode::Esc);
            here.until("it is gone", |it| !it.screen().contains("half a"));
        }
        // The other one goes on.
        here.ctrl('s');
        assert_eq!(both.home("work").status(1), HumanStatus::Started);
        assert_eq!(both.home("personal").titles(), ["canary"]);
    }
}

#[test]
fn a_home_that_lets_nobody_in_any_more_is_off_the_list_at_once() {
    is_hidden_at_once("revoked");
}

#[test]
fn a_home_with_another_board_is_off_the_list_at_once() {
    is_hidden_at_once("board-restored");
}

#[test]
fn a_home_of_another_protocol_is_off_the_list_at_once() {
    is_hidden_at_once("protocol-mismatch");
}

#[test]
fn another_home_in_its_place_is_off_the_list_at_once() {
    is_hidden_at_once("wrong-home");
}

#[test]
fn a_home_that_says_what_nobody_knows_is_off_the_list_at_once() {
    is_hidden_at_once("not-let-in");
}

/// An edit of a text of that board goes with it.
#[test]
fn an_edit_on_the_list_goes_with_the_board_that_closes() {
    let both = Both::new(&["at work"], &["canary"]);
    let mut here = both.open(None, None);
    let id = both.home("personal").task(1).id;
    here.select("personal", id);
    here.press(KeyCode::Enter);
    here.ctrl('e');
    here.write(" half a line");
    here.shows("canary half a line");
    here.closed_says = Some("canary");
    both.refuse("revoked");
    here.until("it is closed", |it| !it.shell.is_open("personal"));
    here.shows("at work");
    let screen = here.screen();
    assert!(
        !screen.contains("Not saved") && !screen.contains("half a"),
        "{screen}"
    );
}

/// Text on the view of a board that does not show is no less somebody's: it holds the end, and stays when
/// the board closes.
#[test]
fn a_draft_behind_the_list_is_not_lost() {
    let both = Both::new(&["at work"], &["at home"]);
    for is_closed in [false, true] {
        let mut here = both.open(None, None);
        here.go_to("work");
        let area = Rect::new(0, 0, 100, 30);
        let target = BoardIntentTarget::Outer;
        for intent in [
            BoardIntent::OpenCapture,
            BoardIntent::QuickAddInsertText("half a line".into()),
        ] {
            let route = BoardDispatchRoute { area, target };
            let behind = here.shell.session("personal").run(route, intent);
            behind.expect("done");
        }
        here.go_to(ALL);
        assert!(!here.screen().contains("half a line"));
        if is_closed {
            both.refuse("revoked");
            here.until("it is closed", |it| !it.shell.is_open("personal"));
        }
        assert!(!here.quits());
        here.shows("half a line");
    }
}

/// What is half done on one board holds the cursor there.
#[test]
fn a_draft_holds_the_cursor_in_its_home() {
    let (both, mut here, id) = twins();
    here.resize(160);
    here.select("work", id);
    here.press(KeyCode::Right);
    here.press(KeyCode::Right);
    here.ctrl('e');
    here.write(" and more");
    here.press(KeyCode::Char('H'));
    let slot = here.slot("personal");
    here.ask(BoardIntent::PressHomeRow(
        HomeRow { home: slot, id },
        HomePress::Focus,
    ));
    assert_eq!(here.shell.shown(), "work");
    here.shows("save or cancel edits before switching tasks");
    here.shows("and moreH");
    here.key(KeyCode::Enter, KeyModifiers::SHIFT);
    assert_eq!(both.home("work").task(12).title, "chore 12 and moreH");
    assert_eq!(both.home("personal").task(12).title, "chore 12");
}

/// The button goes down on one row, and a task of the other Home is there as it comes up.
#[test]
fn a_click_is_for_the_row_that_it_began_on() {
    let both = Both::new(&["at work"], &["at home"]);
    let mut here = both.open(None, None);
    here.press(KeyCode::Down);
    let at = here.place("at home");
    here.mouse(MouseEventKind::Down(MouseButton::Left), at);
    let last = here.shell.cursor();
    let (last, row) = (last.0.to_string(), last.1);
    both.home("work").change(|state| {
        for title in ["one more", "two more", "three more"] {
            let origin = ProvenanceOrigin::Manual;
            let made = state.create(title, None, project("/w/app"), origin, None);
            let id = made.expect("task");
            let started = HumanStatus::Started;
            state.change_status(&[id], started, false).expect("status");
        }
    });
    here.shows("three more");
    let screen = here.screen();
    let line = screen.lines().nth(at.1.into()).expect("a row");
    assert!(line.contains(" · work"), "{screen}");
    here.mouse(MouseEventKind::Up(MouseButton::Left), at);
    assert_eq!(
        here.shell.cursor(),
        (last.as_str(), row),
        "{}",
        here.screen()
    );
    // On a frame that stays, it is for that row.
    let at = here.place("at home");
    here.mouse(MouseEventKind::Down(MouseButton::Left), at);
    here.mouse(MouseEventKind::Up(MouseButton::Left), at);
    let id = both.home("personal").task(1).id;
    assert_eq!(here.shell.cursor(), ("personal", Some(id)));
}

/// A row that is no more is no other one, by click or by key.
#[test]
fn a_verb_for_a_task_that_went_away_is_for_none() {
    let both = Both::new(&["first", "second"], &["first", "second"]);
    let mut here = both.open(None, None);
    let ids = [1, 2].map(|number| both.home("work").task(number).id);
    here.select("work", ids[0]);
    // It is moved to the trash there, and this machine has not heard of it.
    both.home("work").way.hold_boards();
    let gone = both.home("work").change(|state| state.soft_delete(ids[0]));
    gone.expect("deleted");
    here.ctrl('d');
    for name in BOTH {
        assert_eq!(
            both.home(name).status(2),
            HumanStatus::Open,
            "{}",
            here.screen()
        );
    }
    assert_eq!(both.home("personal").status(1), HumanStatus::Open);
    both.home("work").way.let_boards_go();
    here.until("it is gone", |it| it.screen().matches("first").count() == 1);

    let slot = here.slot("work");
    for press in [HomePress::Select, HomePress::Focus, HomePress::Mark] {
        let row = HomeRow {
            home: slot,
            id: ids[0],
        };
        here.ask(BoardIntent::PressHomeRow(row, press));
        here.shows("that task is no longer here");
    }
}

/// The number of a task says whose it is, on the clipboard as on the screen.
#[test]
fn a_number_is_copied_with_its_home() {
    let (_both, mut here, id) = twins();
    for name in BOTH {
        let home = here.slot(name);
        let row = HomeRow { home, id };
        here.ask(BoardIntent::PressHomeRow(row, HomePress::CopyNumber));
        let screen = here.screen();
        assert!(
            screen.contains(&format!("copy sent: {name}:T12")) || screen.contains("copy failed"),
            "{screen}"
        );
        let session = here.shell.session(name);
        let mut copied = String::new();
        crate::app::selection_drag::copy_task_number_with(
            &session.domain,
            &mut session.model,
            id,
            |text| {
                copied = text.to_string();
                true
            },
        );
        assert_eq!(copied, format!("{name}:T12"));
    }
}

/// A row that is unfolded has the name that its own Home has for the owner, among those of the other one.
#[test]
fn a_row_has_the_names_of_its_own_home() {
    let mut state = same();
    let id = nth(&state, 1);
    let assigned = state.assign(id, Some(Assignee::you()));
    assert!(assigned.expect("assigned"));
    let both = Both::with(&state, &state);
    both.home("work").configure(&settings("sam", "heron"));
    both.home("personal").configure(&settings("dana", "osprey"));
    let mut here = both.open(None, None);
    for (name, me, not) in [("work", "@sam", "@dana"), ("personal", "@dana", "@sam")] {
        here.select(name, id);
        here.press(KeyCode::Right);
        let screen = here.screen();
        assert!(screen.contains(me) && !screen.contains(not), "{screen}");
    }
    // Also where people head the groups.
    here.press(KeyCode::Char('g'));
    here.write("assignee");
    here.press(KeyCode::Enter);
    for (name, me) in [("work", "@sam"), ("personal", "@dana")] {
        here.select(name, id);
        here.press(KeyCode::Up);
        here.shows(&format!("{me} · {name} · 1"));
    }
    assert_eq!(crate::domain::owner_name(), OWNER);
}

/// The board in the store may be a newer one than the list shows. A verb is then for the task that was under
/// the cursor or for none, and never for the one that comes after it.
#[test]
fn a_verb_is_for_the_task_that_was_seen_or_for_none() {
    let store = TaskStore::new(temp_dir("bound"));
    let mut state = DomainState::new();
    let origin = ProvenanceOrigin::Manual;
    for title in ["first", "second"] {
        let made = state.create(title, None, TaskScope::Global, origin, None);
        made.expect("task");
    }
    store.save(&state).expect("save");
    for intent in [
        BoardIntent::Complete,
        BoardIntent::SetStatus(HumanStatus::Started),
        BoardIntent::File,
    ] {
        let mut state = store.load().expect("load");
        let mut model = BoardModel::from_domain(&state, None).on_all();
        let id = nth(&state, 1);
        model.put_cursor(id);
        assert_eq!(model.selected_id(), Some(id));
        let gone =
            store.locked_transition(|state| state.soft_delete(id).map_err(|it| it.to_string()));
        gone.expect("deleted");
        let before = store.load().expect("load");
        let mut recovery = SaveRecovery::default();
        let quits =
            handle_board_intent(&store, &mut state, &mut model, intent, &mut recovery, false);
        assert!(!quits.expect("done"));
        assert_eq!(model.message(), Some("that task is no longer here"));
        assert_eq!(store.load().expect("load").tasks(), before.tasks());
        let back = store.locked_transition(|state| state.undo().map_err(|it| it.to_string()));
        back.expect("back");
    }
}

fn clone_of(name: &str) -> PathBuf {
    let clone = temp_dir(name);
    let mut git = crate::process::git_command(&clone);
    assert!(git.args(["init", "-q"]).status().expect("git").success());
    clone
}

impl Shell {
    fn add(&mut self, title: &str) {
        self.press(KeyCode::Char('+'));
        self.write(title);
        self.press(KeyCode::Enter);
    }
}

/// Outside of repositories a new task is for the default Home. In one that no Home has it is for nobody
/// until somebody says so, and that Home does not hear of the directory.
#[test]
fn a_new_task_goes_to_the_default_home_or_asks() {
    let both = Both::new(&["at work"], &["at home"]);
    let (plain, nobodys) = (temp_dir("canary-plain"), clone_of("canary-clone"));
    drop(both.open(None, None));
    // Without a default one it asks, and nothing is typed before that is said.
    let mut here = both.open(None, Some(&plain));
    here.press(KeyCode::Char('+'));
    here.shows("add to");
    assert!(BOTH
        .iter()
        .all(|name| !here.shell.session(name).model.quick_add_open()));
    here.press(KeyCode::Esc);
    assert!(BOTH
        .iter()
        .all(|name| !here.shell.session(name).model.quick_add_open()));
    drop(here);

    let root = both.root();
    root.locked(|root| root.set_default(Some("personal")))
        .expect("a default");
    let mut here = both.open(None, Some(&plain));
    let id = both.home("work").task(1).id;
    here.select("work", id);
    here.press(KeyCode::Char('+'));
    here.shows("personal · desk");
    here.press(KeyCode::Esc);
    assert_eq!(here.shell.cursor(), ("work", Some(id)), "it is back");
    here.add("the plumber");
    assert_eq!(both.home("personal").titles(), ["at home", "the plumber"]);
    let new = both.home("personal").task(2).id;
    assert_eq!(
        here.shell.cursor(),
        ("personal", Some(new)),
        "{}",
        here.screen()
    );
    drop(here);

    // The default one gets nothing of a repository that it does not have.
    let mut here = both.open(None, Some(&nobodys));
    assert!(here.shell.shows_all());
    here.press(KeyCode::Char('+'));
    here.shows("add to");
    here.write("work");
    here.press(KeyCode::Enter);
    here.shows("work · desk");
    here.write("over there");
    here.press(KeyCode::Enter);
    assert_eq!(both.home("work").titles(), ["at work", "over there"]);
    assert_eq!(both.home("personal").titles().len(), 2);
    for name in BOTH {
        assert!(!both.home(name).way.heard().contains("canary"), "{name}");
    }
    // One that is closed takes none, and nobody else gets it in its place.
    both.refuse("revoked");
    here.until("it is closed", |it| !it.shell.is_open("personal"));
    drop(here);
    let mut here = both.begin(None, Some(&plain));
    here.until("work is open", |it| it.shell.is_open("work"));
    here.press(KeyCode::Char('+'));
    here.shows("personal has no board to add to now");
    assert_eq!(both.home("work").titles().len(), 2);
    for dir in [&plain, &nobodys] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// In a directory of one Home that one's board shows, and a new task from the list is for it, also with
/// the cursor on a row of another one. What `!p` names is looked for there alone.
#[test]
fn a_new_task_goes_to_the_home_that_has_the_directory() {
    let both = Both::new(&["at work"], &["at home"]);
    let theirs = clone_of("ledger");
    let path = Launch::of(&theirs).expect("a place").place.path;
    let machine = both.homes[0].2.machine();
    drop(both.open(None, None));
    both.home("work").change(|state| {
        let key = state.add_neutral_project("Ledger").expect("a project");
        let noted = state.add_checkout(&key, Some(&machine), &path);
        assert!(noted.expect("a checkout"));
    });
    both.home("personal").change(|state| {
        state.add_neutral_project("Garden").expect("a project");
    });
    drop(both.open(None, None));
    let here = both.open(None, Some(&theirs));
    assert!(!here.shell.shows_all() && here.shell.shown() == "work");
    drop(here);
    let mut here = both.open(Some(ALL), Some(&theirs));
    assert!(here.shell.shows_all());
    here.select("personal", both.home("personal").task(1).id);
    here.add("the books");
    here.press(KeyCode::Char('+'));
    here.shows("work · Ledger");
    here.write("weeds !p Garden ");
    here.press(KeyCode::Enter);
    let titles = both.home("personal").titles();
    assert_eq!(titles, ["at home"], "{}", here.screen());
    let books = both.home("work").task(2);
    assert_eq!(books.title, "the books");
    assert_ne!(books.scope, TaskScope::Global);
    assert!(!both.home("personal").way.heard().contains("ledger"));
    let _ = std::fs::remove_dir_all(&theirs);
}

/// Both Homes have a change that they did not take, with the same number. Each is settled on its own card.
#[test]
fn a_conflict_is_settled_in_the_home_that_has_it() {
    let both = Both::new(&["at work"], &["at home"]);
    let mut here = both.open(None, None);
    for name in BOTH {
        both.home(name).way.go_away();
    }
    here.shows("work offline");
    here.shows("personal offline");
    for name in BOTH {
        here.select(name, both.home(name).task(1).id);
        here.press(KeyCode::Enter);
        here.ctrl('e');
        here.write(" from here");
        here.key(KeyCode::Enter, KeyModifiers::SHIFT);
        for _ in 0..3 {
            if here.shell.session(name).model.list_rests() {
                break;
            }
            here.press(KeyCode::Esc);
        }
        both.home(name).change(|state| {
            let id = state.tasks()[0].id;
            let edited = state.edit(id, "changed there", None, TaskScope::Global, None);
            edited.expect("a title");
        });
    }
    for name in BOTH {
        both.home(name).way.come_back();
    }
    let trouble = |it: &mut Shell, name: &str| {
        let model = &it.shell.session(name).model;
        model.sync_trouble().cloned()
    };
    let asked = Instant::now();
    while BOTH.iter().any(|name| trouble(&mut here, name).is_none()) {
        here.step();
        assert!(asked.elapsed() < WAIT, "{}", here.screen());
        std::thread::sleep(Duration::from_millis(5));
    }
    let [mine, theirs] = BOTH.map(|name| trouble(&mut here, name).expect("a conflict"));
    assert_eq!(mine.seq, theirs.seq, "the numbers say nothing of the Home");
    assert!(mine.slot != theirs.slot && mine.link != theirs.link);

    // The card of one is nothing to the other, whatever is chosen on it. All that it says may be the same:
    // whose it is, and for which link, is looked at by itself.
    let (mut of_slot, mut of_link) = (mine.clone(), mine.clone());
    of_slot.slot = theirs.slot;
    of_link.link = theirs.link.clone();
    for other in [&theirs, &of_slot, &of_link] {
        for keep_mine in [true, false] {
            let store = &here.shell.session("work").store;
            let before = store.waiting();
            store.settle_sync(other.clone(), keep_mine);
            assert_eq!(store.waiting(), before, "the change is still there");
        }
        here.shows("it changed meanwhile");
        here.ask(BoardIntent::CloseLayer);
        assert_eq!(trouble(&mut here, "work").as_ref(), Some(&mine));
        assert_eq!(both.home("work").titles(), ["changed there"]);
    }

    here.press(KeyCode::Char(':'));
    here.write("settle sync");
    here.shows("settle sync conflict in work…");
    here.shows("settle sync conflict in personal…");
    here.write(" conflict in personal");
    here.press(KeyCode::Enter);
    here.shows("make the change on what personal has now");
    here.press(KeyCode::Char('m'));
    here.until("it is made", |_| {
        both.home("personal").titles() == ["at home from here"]
    });
    assert_eq!(both.home("work").titles(), ["changed there"]);
    assert!(trouble(&mut here, "work").is_some());
}

/// The projects of each Home are under its name. One of them opens on the board of its own Home, and the
/// list is as it was after that.
#[test]
fn a_project_opens_in_the_home_that_has_it() {
    let (both, mut here, id) = twins();
    both.home("personal").change(|state| {
        let origin = ProvenanceOrigin::Manual;
        let made = state.create("only at home", None, project("/w/app"), origin, None);
        made.expect("task");
    });
    for width in [80, 160] {
        here.resize(width);
        here.press(KeyCode::Char('3'));
        let screen = here.screen();
        let at = |what: &str| {
            let mut rows = screen.lines();
            rows.position(|row| row.trim() == what)
                .unwrap_or_else(|| panic!("no {what}: {screen}"))
        };
        assert!(at("work") < at("personal"), "{screen}");
        for _ in 0..3 {
            if here.shell.shown() == "personal" {
                break;
            }
            here.press(KeyCode::Down);
        }
        here.shows("personal · /w/app");
        for (name, at) in [("work", at("work") + 1), ("personal", at("personal") + 1)] {
            for kind in [
                MouseEventKind::Down(MouseButton::Left),
                MouseEventKind::Up(MouseButton::Left),
            ] {
                here.mouse(kind, (5, at as u16));
            }
            assert_eq!(here.shell.shown(), name, "{}", here.screen());
        }
        if width == 160 {
            // It is beside the list, and says whose it is.
            here.shows("app · personal");
            here.shows("only at home");
            here.press(KeyCode::Right);
            let model = &here.shell.session("personal").model;
            assert!(model.project_right_seat_focused(), "{}", here.screen());
            here.press(KeyCode::Left);
        }
        here.press(KeyCode::Enter);
        here.shows("only at home");
        assert!(!here.shell.shows_all());
        assert_eq!(here.shell.shown(), "personal");
        assert!(here.header().contains("personal ▾"), "{}", here.header());
        here.ctrl('n');
        assert_eq!(both.home("work").status(12), HumanStatus::Started);
        here.go_to(ALL);
        assert!(here.header().contains("all ▾"));
        here.press(KeyCode::Char('1'));
        here.select("work", id);
    }
}

/// How the list is looked at holds for every Home on it.
#[test]
fn a_search_an_order_a_fold_and_the_drawer_are_for_all() {
    let (both, mut here, id) = twins();
    here.press(KeyCode::Char('/'));
    here.write("chore 12");
    let rows = |here: &Shell| here.screen().matches("chore").count();
    // The query is in the input as well.
    assert_eq!(rows(&here), 3, "{}", here.screen());
    here.press(KeyCode::Enter);
    here.select("personal", id);
    here.select("work", id);
    here.press(KeyCode::Esc);
    assert!(rows(&here) > 10, "{}", here.screen());

    here.press(KeyCode::Char('s'));
    here.write("title");
    here.press(KeyCode::Enter);
    let titles: Vec<String> = here
        .screen()
        .lines()
        .skip_while(|row| !row.contains("inbox"))
        .filter(|row| row.contains("chore"))
        .map(|row| {
            row.split("chore")
                .nth(1)
                .expect("a title")
                .trim()
                .to_string()
        })
        .collect();
    assert!(titles.len() > 8, "{titles:?}");
    for pair in titles.chunks_exact(2) {
        let title = |row: &String| row.split_whitespace().next().map(str::to_string);
        assert_eq!(title(&pair[0]), title(&pair[1]), "{titles:?}");
    }

    here.press(KeyCode::Char('F'));
    assert_eq!(rows(&here), 2, "{}", here.screen());
    here.press(KeyCode::Char('F'));
    assert!(rows(&here) > 10, "{}", here.screen());

    for name in BOTH {
        here.select(name, id);
        here.ctrl('d');
    }
    assert!(!here.screen().contains("chore 12"), "{}", here.screen());
    here.press(KeyCode::Char('d'));
    here.press(KeyCode::Char('/'));
    here.write("chore 12");
    here.press(KeyCode::Enter);
    let screen = here.screen();
    assert!(screen.contains("DONE"), "{screen}");
    for name in BOTH {
        assert!(
            screen.contains(&format!("chore 12  app · {name}")),
            "{screen}"
        );
    }
    assert_eq!(statuses(&both, 12), [HumanStatus::Done; 2]);
}

/// What looks through one Home's threads and projects is not offered for all of them.
#[test]
fn a_filter_is_for_one_home() {
    let (_both, mut here, _) = twins();
    here.press(KeyCode::Char('t'));
    here.shows("a filter is for one Home");
    here.press(KeyCode::Char('3'));
    here.press(KeyCode::Char('v'));
    here.shows("a filter is for one Home");
    here.press(KeyCode::Char('1'));
    // There is no project of all, so its place leads to those there are.
    here.press(KeyCode::Char('2'));
    here.shows("PROJECT ");
    assert!(here.shell.shows_all());
}

/// The rows say whose they are at every width, uncut, and which task it is.
#[test]
fn the_list_fits_at_every_width() {
    let (_both, mut here, id) = twins();
    here.select("personal", id);
    for width in [40, 80, 109, 110, 160] {
        here.resize(width);
        for key in ['1', '3'] {
            here.press(KeyCode::Char(key));
            let screen = here.screen();
            assert_eq!(screen.matches("all ▾").count(), 1, "{width}: {screen}");
            for name in BOTH {
                assert!(screen.contains(name), "{width}: {screen}");
            }
        }
        here.press(KeyCode::Char('1'));
        here.select("personal", id);
        // Each row ends with the whole name of its Home, and nothing is painted past it.
        let screen = here.screen();
        let list = screen
            .lines()
            .map(|row| row.split('│').next().unwrap_or(row));
        let list = list.map(|row| row.trim_end_matches(['▌', ' ']));
        let rows: Vec<&str> = list.filter(|row| row.contains("T12")).collect();
        assert_eq!(rows.len(), 2, "{width}: {screen}");
        for name in BOTH {
            let end = format!("app · {name}");
            let of_it: Vec<_> = rows.iter().filter(|row| row.ends_with(&end)).collect();
            assert_eq!(of_it.len(), 1, "{width}: {screen}");
            if width >= 80 {
                assert!(of_it[0].contains("T12 chore 12 "), "{width}: {screen}");
            }
        }
    }
    let screen = here.switcher();
    assert!(screen.contains("work · online") && screen.contains("personal · online"));
    here.go_to("work");
    assert!(!here.screen().contains("· personal"), "{}", here.screen());
    here.go_to(ALL);
    here.shows("app · personal");
}

/// What tsk says itself on a board is on none of this.
#[test]
fn a_notice_is_not_on_the_list() {
    let mut state = same();
    let review = HumanStatus::Review;
    let made = state.create_notice("9", "What is new", None, review, TaskScope::Global, vec![]);
    made.expect("a notice");
    let both = Both::with(&state, &state);
    let mut here = both.open(None, None);
    assert!(!here.screen().contains("What is new"), "{}", here.screen());
    here.go_to("work");
    here.shows("What is new");
}

/// An approval is signed for the Home of the row, which every word of it says.
#[test]
fn an_approval_on_the_list_is_for_the_home_of_the_row() {
    let state = same();
    let both = Both::with(&state, &state);
    drop(both.open(None, None));
    let id = nth(&state, 12);
    for (at, name) in BOTH.iter().enumerate() {
        let machine = both.homes[at].2.machine();
        both.home(name).change(|state| {
            let assigned = state.assign(id, Some(Assignee::agent("claude")));
            assigned.expect("assign");
            state.set_task_env(id, Some(machine)).expect("env");
            state
                .change_status(&[id], HumanStatus::Blocked, false)
                .expect("status");
        });
    }
    let mut here = both.open(None, None);
    here.select("personal", id);
    let approve = |here: &mut Shell| {
        here.press(KeyCode::Char(':'));
        here.write("approve launch");
        here.shows("approve launch for personal");
        here.press(KeyCode::Enter);
    };
    approve(&mut here);
    here.shows("tsk approve --key --home personal makes one");
    crate::signing::OwnerKey::read_or_make(&both.slot("personal")).expect("key");
    approve(&mut here);
    here.shows("approved T12 on personal for laptop");
    let approved = |name: &str| both.home(name).load().launch_approved(id);
    assert_eq!(approved("personal"), Some(true));
    assert_eq!(approved("work"), Some(false));
}

/// A change of one Home makes the rows of that one anew. While nothing changes, nor is the list.
#[test]
fn only_the_home_that_changed_is_looked_at_again() {
    let both = Both::new(&["at work"], &["at home"]);
    let mut here = both.open(None, None);
    here.resize(100);
    // Who is connected makes the rows anew as well.
    let asked = Instant::now();
    while BOTH
        .iter()
        .any(|name| here.shell.session(name).store.present().is_none())
    {
        here.step();
        assert!(asked.elapsed() < WAIT, "nobody says who is there");
        std::thread::sleep(Duration::from_millis(5));
    }
    let rows = |here: &mut Shell| BOTH.map(|name| here.shell.session(name).model.queue_view());
    // More of that may still come in, and make another list. It is over once nothing did for a while.
    let (mut before, mut last, mut idle) = (rows(&mut here), here.list(), 0);
    while idle < 20 {
        here.step();
        idle += 1;
        if !Rc::ptr_eq(&last, &here.list()) {
            (before, last, idle) = (rows(&mut here), here.list(), 0);
        }
        assert!(asked.elapsed() < WAIT, "it never rests");
        std::thread::sleep(Duration::from_millis(5));
    }
    both.home("work").change(|state| {
        let made = state.create(
            "more",
            None,
            TaskScope::Global,
            ProvenanceOrigin::Manual,
            None,
        );
        made.expect("task");
    });
    here.shows("more");
    let after = rows(&mut here);
    assert!(!Rc::ptr_eq(&last, &here.list()));
    assert!(!Rc::ptr_eq(&before[0], &after[0]));
    assert!(Rc::ptr_eq(&before[1], &after[1]));
}

/// An idle list is not gone through again for the row of its cursor, used or not.
#[test]
fn an_idle_list_looks_for_no_row() {
    let (_both, mut here, _) = one_each("at work", "at home");
    for is_used in [false, true] {
        if is_used {
            here.press(KeyCode::Down);
        }
        // Who is connected may still come in, and make another list. It is idle as long as that is the same.
        let (mut idle, asked) = (0, Instant::now());
        while idle < 20 {
            let (last, looked) = (here.list(), here.shell.looked());
            here.step();
            if Rc::ptr_eq(&last, &here.list()) {
                assert_eq!(here.shell.looked(), looked, "used: {is_used}");
                idle += 1;
            }
            assert!(asked.elapsed() < WAIT, "it never rests");
        }
    }
}

/// Neither task says where it runs, so that is where its project is. The same machine has another name in
/// either Home.
#[test]
fn a_row_runs_where_its_own_home_says() {
    let machine = crate::domain::EnvId::parse(&uuid::Uuid::from_u128(7).to_string());
    let machine = machine.expect("an id");
    let mut state = DomainState::new();
    let path = crate::scope::remote_project_key(&machine, "/w/app").expect("a key");
    let (scope, origin) = (TaskScope::Project { path }, ProvenanceOrigin::Manual);
    let id = state
        .create("the same", None, scope, origin, None)
        .expect("task");
    let started = HumanStatus::Started;
    state.change_status(&[id], started, false).expect("status");
    let [work, personal] = ["heron", "osprey"].map(|name| {
        let mut state = state.clone();
        let new = state.register_environment(&machine, name);
        assert!(new.expect("a machine"));
        state
    });
    let both = Both::with(&work, &personal);
    let mut here = both.open(None, None);
    here.shows("heron");
    for (name, is, not) in [("work", "heron", "osprey"), ("personal", "osprey", "heron")] {
        assert_eq!(both.home(name).task(1).env, None);
        let screen = here.screen();
        let row = |row: &&str| row.contains("T1 ") && row.contains(name);
        let row = screen.lines().find(row).expect("the row");
        assert!(row.contains(is) && !row.contains(not), "{screen}");
        here.select(name, id);
        here.press(KeyCode::Char('e'));
        let options = here.shell.session(name).model.visible_list_picker_options();
        let options: Vec<String> = options.into_iter().map(|(_, it)| it.label).collect();
        assert!(options.iter().any(|it| it.contains(is)), "{options:?}");
        assert!(!options.iter().any(|it| it.contains(not)), "{options:?}");
        here.press(KeyCode::Esc);
    }
}

/// `Enter` on a header opens what it names, on the board of the Home that has the group.
#[test]
fn a_group_opens_in_the_home_that_has_it() {
    let mut state = same();
    let id = nth(&state, 1);
    let named = state.edit(
        id,
        "chore 1",
        None,
        TaskScope::Global,
        Some("reviews".into()),
    );
    named.expect("a thread");
    let assigned = state.assign(id, Some(Assignee::you()));
    assert!(assigned.expect("assigned"));
    for (group, header) in [("thread", "#reviews"), ("assignee", "@you")] {
        for name in BOTH {
            let both = Both::with(&state, &state);
            let mut here = both.open(None, None);
            here.press(KeyCode::Char('g'));
            here.write(group);
            here.press(KeyCode::Enter);
            here.select(name, id);
            here.press(KeyCode::Up);
            here.shows(&format!("{header} · {name} · 1"));
            here.press(KeyCode::Enter);
            assert!(!here.shell.shows_all(), "{}", here.screen());
            assert_eq!(here.shell.shown(), name);
            let screen = here.screen();
            assert!(
                screen.contains("chore 1 ") && !screen.contains("chore 2"),
                "{screen}"
            );
            assert!(screen.contains(header), "{screen}");
        }
    }
}

/// The list is where it was before, once somebody comes back from what it led to in one Home, also after a
/// look at another one. It is still of all Homes, and the next key stays on it.
#[test]
fn the_list_is_where_it_was_after_it_led_to_one_home() {
    let mut state = same();
    let first = nth(&state, 1);
    let named = state.edit(
        first,
        "chore 1",
        None,
        TaskScope::Global,
        Some("reviews".into()),
    );
    named.expect("a thread");
    assert!(state
        .assign(first, Some(Assignee::you()))
        .expect("assigned"));
    let in_project = nth(&state, 12);
    // A project from the list of them, and what a group on the desk is of.
    let groups = [
        None,
        Some(("thread", first)),
        Some(("assignee", first)),
        Some(("project", in_project)),
    ];
    for group in groups {
        for (width, by) in [
            (100, None),
            (100, Some("work")),
            (160, None),
            (160, Some("work")),
        ] {
            let both = Both::with(&state, &state);
            let mut here = both.open(None, None);
            here.resize(width);
            match group {
                None => here.press(KeyCode::Char('3')),
                Some((group, id)) => {
                    here.press(KeyCode::Char('g'));
                    here.write(group);
                    here.press(KeyCode::Enter);
                    here.select("personal", id);
                    here.press(KeyCode::Up);
                }
            }
            here.press(KeyCode::Enter);
            assert!(!here.shell.shows_all(), "{group:?}: {}", here.screen());
            if let Some(name) = by {
                here.go_to(name);
            }
            here.go_to(ALL);
            for _ in 0..3 {
                let name = here.shell.shown().to_string();
                let model = &here.shell.session(&name).model;
                let (tab, is_past_all) = (model.nav_tab(), model.is_past_all());
                let is = match group {
                    None => NavTab::Projects,
                    Some(_) => NavTab::Desk,
                };
                assert_eq!(tab, is, "{group:?}, {by:?}: {}", here.screen());
                assert!(!is_past_all, "{group:?}, {by:?}: {}", here.screen());
                if group.is_none() {
                    let screen = here.screen();
                    for name in BOTH {
                        // Beside it is a project on a wide terminal.
                        let list = |row: &str| row.split('│').next().map(str::trim) == Some(name);
                        let is_there = screen.lines().any(list);
                        assert!(is_there, "{name}: {screen}");
                    }
                }
                // Whatever is done next is done on the list.
                here.press(KeyCode::Down);
                assert!(
                    here.shell.shows_all(),
                    "{group:?}, {by:?}: {}",
                    here.screen()
                );
            }
        }
    }
}

/// What is sorted by its project here is of another machine. A directory of the same path on this one, which
/// is that of another project of that Home by some link, has no say in it.
#[test]
fn the_order_of_the_projects_never_asks_this_disk() {
    let here = temp_dir("here");
    std::fs::create_dir_all(here.join("zoo")).expect("directory");
    // As text: Windows takes the dots out of a path that is joined to a canonical one.
    let titled = here.join("zoo").to_str().expect("utf-8").to_string();
    let other = format!("{titled}/../zoo");
    assert_ne!(titled, other);
    let is_same = || crate::scope::paths_equivalent(&titled, &other);
    assert!(is_same(), "one directory, for whoever looks");
    assert!(
        !crate::scope::with_projects_elsewhere(true, is_same),
        "two as text"
    );
    let mut state = DomainState::new();
    let origin = ProvenanceOrigin::Manual;
    for (title, path) in [
        ("in the zoo", &other),
        ("in the middle", &"/w/middle".to_string()),
    ] {
        let scope = TaskScope::Project { path: path.clone() };
        let id = state
            .create(title, None, scope, origin, None)
            .expect("task");
        let started = HumanStatus::Started;
        state.change_status(&[id], started, false).expect("status");
    }
    let made = state.create(
        "titled",
        None,
        TaskScope::Project {
            path: titled.clone(),
        },
        origin,
        None,
    );
    made.expect("task");
    state
        .set_project_title(&titled, "aardvark")
        .expect("a title");
    let both = Both::with(&state, &DomainState::new());
    let mut list = both.open(None, None);
    let lookups = crate::scope::disk_lookups();
    list.press(KeyCode::Char('s'));
    list.write("project");
    list.press(KeyCode::Enter);
    let screen = list.screen();
    assert_eq!(crate::scope::disk_lookups(), lookups, "it asked this disk");
    let at = |what: &str| {
        screen
            .find(what)
            .unwrap_or_else(|| panic!("no {what}: {screen}"))
    };
    assert!(at("in the middle") < at("in the zoo"), "{screen}");
    let _ = std::fs::remove_dir_all(&here);
}
