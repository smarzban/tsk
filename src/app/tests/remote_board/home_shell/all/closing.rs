//! A Home that closes while the list of all of them shows.

use super::*;

/// What was said of a Home goes with its board, wherever it is said by then, and does not come back. Also
/// what waits under something shorter that this board says of itself.
#[test]
fn nothing_that_was_said_of_a_closed_home_is_heard_again() {
    for (undoes, is_covered) in [(false, false), (true, false), (true, true)] {
        let (both, mut here, [_, id]) = one_each("at work", "canary");
        here.copies("work");
        here.select("personal", id);
        here.ctrl('x');
        here.ctrl('x');
        // The cursor went to the row of the other one, and took the notice along.
        assert_eq!(here.shell.shown(), "work");
        here.shows("Deleted personal:T1 \"canary\"");
        if undoes {
            here.ctrl('u');
            here.shows("personal · undone");
            assert_eq!(here.shell.shown(), "work");
        }
        if is_covered {
            let at = here.place("at work");
            here.click_at((at.0 - 3, at.1));
            here.shows("copy sent: work:T1");
        }
        here.closed_says = Some(match undoes {
            true => "undone",
            false => "canary",
        });
        both.refuse("revoked");
        here.until("it is closed", |it| !it.shell.is_open("personal"));
        here.shows("personal closed ·");
        // Whatever was there before that is not under it either.
        here.shell.session("work").model.end_message_ttl();
        here.until("that is over", |it| {
            !it.screen().contains("personal closed ·")
        });
        here.step();
    }
}

/// The same for what the closed Home said by itself, while the cursor was in another one.
#[test]
fn nothing_that_a_closed_home_said_by_itself_is_heard_again() {
    let (both, mut here, [own, _]) = one_each("at work", "at home");
    here.select("work", own);
    let session = here.shell.session("personal");
    session.model.set_message("canary");
    here.step();
    here.shows("personal · canary");
    assert_eq!(here.shell.shown(), "work");
    here.go_to("personal");
    here.closed_says = Some("canary");
    // The list is back before the message would go by itself.
    both.refuse("revoked");
    here.until("it is closed", |it| !it.shell.is_open("personal"));
    here.go_to(ALL);
    assert_eq!(here.shell.shown(), "work");
    here.step();
}

/// The same for what is on the list of a board that does not show then: the list goes on with it later.
#[test]
fn nothing_that_was_said_behind_another_board_is_heard_again() {
    for undoes in [false, true] {
        let (both, mut here, [_, id]) = one_each("at work", "canary");
        here.select("personal", id);
        here.ctrl('x');
        here.ctrl('x');
        if undoes {
            here.ctrl('u');
            here.shows("personal · undone");
        }
        assert_eq!(here.shell.shown(), "work");
        here.go_to("personal");
        here.closed_says = Some(match undoes {
            true => "undone",
            false => "canary",
        });
        both.refuse("revoked");
        here.until("it is closed", |it| !it.shell.is_open("personal"));
        here.go_to(ALL);
        assert_eq!(here.shell.shown(), "work");
        here.step();
        here.shows("at work");
    }
}

/// What was done last was done in the Home that closed. Something older of another one is not meant.
#[test]
fn undo_is_for_nobody_while_the_home_of_the_last_change_is_closed() {
    let (both, mut here, [at_work, at_home]) = one_each("at work", "at home");
    for (name, id) in [("work", at_work), ("personal", at_home)] {
        here.select(name, id);
        here.ctrl('n');
    }
    both.refuse("revoked");
    here.until("it is closed", |it| !it.shell.is_open("personal"));
    for _ in 0..2 {
        here.ctrl('u');
        here.shows("personal is closed · nothing undone");
        assert_eq!(both.home("work").status(1), HumanStatus::Ready);
    }
    here.press(KeyCode::Char(':'));
    here.write("undo");
    here.shows("undo in personal (closed)");
}

/// The rows of a drag are kept as they scroll away. Those of a Home that closes are not copied after that.
#[test]
fn a_drag_over_a_closed_home_copies_nothing_of_it() {
    for closes in [false, true] {
        let titles: Vec<String> = (0..60).map(|at| format!("work {at}")).collect();
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        let personal = Both::new(&[], &["canary"]).home("personal").load();
        let work = Both::new(&titles, &[]).home("work").load();
        let both = Both::with(&work, &personal);
        let mut here = both.open(None, None);
        let copied = BOTH.map(|name| here.copies(name));
        here.press(KeyCode::Char('G'));
        here.select("work", nth(&work, 1));
        let at = here.place("canary");
        let at = (at.0 - 1, at.1);
        here.mouse(MouseEventKind::Down(MouseButton::Left), at);
        here.mouse(
            MouseEventKind::Drag(MouseButton::Left),
            (at.0 + 9, at.1 + 1),
        );
        here.shows("canary");
        here.mouse(MouseEventKind::Drag(MouseButton::Left), (at.0 + 9, 27));
        here.until("it scrolled away", |it| !it.screen().contains("canary"));
        if closes {
            both.refuse("revoked");
            here.until("it is closed", |it| !it.shell.is_open("personal"));
        }
        here.mouse(MouseEventKind::Up(MouseButton::Left), (at.0 + 9, 27));
        let copied = copied.map(|copied| copied.borrow().join("\n")).concat();
        assert_eq!(copied.contains("canary"), !closes, "{closes}: {copied}");
    }
}

/// The second click of two opens the row of the first one, also where the list moved meanwhile. Not where it
/// moved as a Home closed: nobody clicked twice on what is there now.
#[test]
fn a_first_click_is_forgotten_as_a_home_closes() {
    for closes in [false, true] {
        let (both, mut here, [_, id]) = one_each("at work", "canary");
        elsewhere(both.home("personal"), id, HumanStatus::Started);
        here.resize(160);
        here.until("it is above", |it| {
            let screen = it.screen();
            screen.find("canary") < screen.find("at work")
        });
        let at = here.place("at work");
        if closes {
            // The next look is half a second away: the click comes right before that, or the second one
            // would be too late to be the second.
            both.refuse("revoked");
            std::thread::sleep(Duration::from_millis(300));
        }
        here.click_at(at);
        assert_eq!(here.shell.shown(), "work");
        if closes {
            here.until("it is closed", |it| !it.shell.is_open("personal"));
        }
        here.click_at(at);
        let is_on_list = here.shell.session("work").model.list_rests();
        assert_eq!(is_on_list, closes, "{}", here.screen());
    }
}

/// What is open on the board that closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum On {
    List,
    Page,
    Draft,
}

const TITLES: [&str; 3] = ["chore b", "chore a", "other"];

/// Look for `chore` by title.
fn look_closer(here: &mut Shell) {
    here.press(KeyCode::Char('s'));
    here.write("title");
    here.press(KeyCode::Enter);
    here.press(KeyCode::Char('/'));
    here.write("chore");
    here.press(KeyCode::Enter);
    is_looked_at_closer(here);
}

fn is_looked_at_closer(here: &Shell) {
    let screen = here.screen();
    assert!(screen.contains("sort: title"), "{screen}");
    assert!(!screen.contains("other"), "{screen}");
    let (a, b) = (screen.find("chore a"), screen.find("chore b"));
    assert!(a.is_some() && a < b, "{screen}");
}

/// How the list is looked at is nobody's: it stays as the Home under the cursor closes, whatever is open
/// there, and when its board comes back.
#[test]
fn the_list_is_looked_at_as_before_once_the_home_under_the_cursor_closed() {
    for open in [On::List, On::Page, On::Draft] {
        let both = Both::new(&TITLES, &TITLES);
        let mut here = both.open(None, None);
        look_closer(&mut here);
        here.select("personal", both.home("personal").task(1).id);
        match open {
            On::List => {}
            On::Page => here.press(KeyCode::Enter),
            On::Draft => {
                here.press(KeyCode::Char('+'));
                here.write("personal");
                here.press(KeyCode::Enter);
                here.write("half a line");
            }
        }
        both.refuse("revoked");
        here.until("it is closed", |it| !it.shell.is_open("personal"));
        if open == On::Draft {
            here.shows("Not saved");
            here.press(KeyCode::Esc);
            here.until("it is gone", |it| !it.screen().contains("Not saved"));
        }
        is_looked_at_closer(&here);
        // The keys are on the list.
        let work = both.home("work").load();
        here.ctrl('n');
        let now = both.home("work").load();
        assert_ne!(now.tasks(), work.tasks(), "{open:?}: {}", here.screen());
        here.ctrl('o');
        both.leave();
        both.home("personal").way.come_back();
        here.until("it is back", |it| it.shell.is_open("personal"));
        is_looked_at_closer(&here);
    }
}

/// The only board there is closes, and opens again. The keys are on the list then, also where a page was open.
#[test]
fn the_list_is_looked_at_as_before_once_any_board_is_there_again() {
    for on_page in [false, true] {
        let both = Both::new(&["at work"], &TITLES);
        both.home("work").way.hold_boards();
        let mut here = both.begin(None, None);
        here.until("personal is open", |it| it.shell.is_open("personal"));
        look_closer(&mut here);
        if on_page {
            here.resize(160);
            here.press(KeyCode::Enter);
            assert!(!here.shell.session("personal").model.list_rests());
        }
        both.refuse("revoked");
        here.until("it is closed", |it| !it.shell.is_open("personal"));
        assert!(!here.shell.is_open("work"));
        both.leave();
        both.home("personal").way.come_back();
        here.until("it is back", |it| it.shell.is_open("personal"));
        is_looked_at_closer(&here);
        assert!(here.shell.session("personal").model.list_rests());
        both.home("work").way.let_boards_go();
    }
}

/// The board of one Home by itself is looked at in its own way, also when it opens after the list closed it.
#[test]
fn how_the_list_was_looked_at_is_not_for_the_board_of_one_home() {
    let both = Both::new(&TITLES, &TITLES);
    let mut here = both.open(None, None);
    here.select("personal", both.home("personal").task(1).id);
    look_closer(&mut here);
    both.refuse("revoked");
    here.until("it is closed", |it| !it.shell.is_open("personal"));
    here.go_to("personal");
    both.leave();
    both.home("personal").way.come_back();
    here.until("it is back", |it| it.shell.is_open("personal"));
    here.shows("other");
    assert!(!here.screen().contains("sort: title"), "{}", here.screen());
    here.go_to(ALL);
    is_looked_at_closer(&here);
    // The list said that on the row of the other one. It is no word of that one, and past.
    assert!(
        !here.screen().contains("personal closed"),
        "{}",
        here.screen()
    );
}

/// So does a search that is being written.
#[test]
fn a_search_goes_on_as_the_home_under_the_cursor_closes() {
    let both = Both::new(&["chore", "other"], &["chore"]);
    let mut here = both.open(None, None);
    here.select("personal", both.home("personal").task(1).id);
    here.press(KeyCode::Char('/'));
    here.write("cho");
    both.refuse("revoked");
    here.until("it is closed", |it| !it.shell.is_open("personal"));
    here.write("re");
    here.press(KeyCode::Enter);
    let screen = here.screen();
    assert!(
        screen.contains("/chore") && !screen.contains("other"),
        "{screen}"
    );
}

/// A key that came while the terminal was drawn larger is for what showed then. The cursor may go to a board
/// that opens just now, and the key does not wait on the other one for another task.
#[test]
fn a_key_of_a_resize_is_never_for_another_row() {
    // The first task of all is of `personal`.
    let personal = Both::new(&[], &["one", "two"]).home("personal").load();
    let work = Both::new(&["one", "two"], &[]).home("work").load();
    let both = Both::with(&work, &personal);
    both.home("personal").way.hold_boards();
    let mut here = both.begin(None, None);
    here.until("work is open", |it| it.shell.is_open("work"));
    here.step();
    assert_eq!(here.shell.cursor(), ("work", Some(nth(&work, 1))));
    here.events.0.push_back(Event::Resize(100, 30));
    let done = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
    here.events.0.push_back(Event::Key(done));
    here.step();
    assert!(here.events.0.is_empty(), "the key was read with the resize");
    both.home("personal").way.let_boards_go();
    let asked = Instant::now();
    while here.shell.session("personal").store.latest().is_err() {
        assert!(asked.elapsed() < WAIT, "it never opens");
        std::thread::sleep(Duration::from_millis(5));
    }
    here.step();
    assert_eq!(here.shell.shown(), "personal", "{}", here.screen());
    here.select("work", nth(&work, 2));
    here.step();
    for name in BOTH {
        let statuses = [1, 2].map(|number| both.home(name).status(number));
        assert_eq!(statuses, [HumanStatus::Open; 2], "{name}");
    }
}
