//! Clicks on what was painted of the list of all Homes.

use super::*;

/// The header of a group opens it with two clicks, on the board of its Home. So does a project.
#[test]
fn two_clicks_open_a_header_and_a_project_in_their_home() {
    for name in BOTH {
        let (_both, mut here, _) = twins();
        here.press(KeyCode::Char('g'));
        here.write("project");
        here.press(KeyCode::Enter);
        let at = here.place(&format!("app · {name} · 1"));
        here.click_at(at);
        assert!(here.shell.shows_all(), "{}", here.screen());
        let header = here.shell.cursor();
        assert!(header.0 == name && header.1.is_some_and(crate::ui::queue::is_group_header_id));
        here.click_at(at);
        assert!(!here.shell.shows_all(), "{}", here.screen());
        assert_eq!(here.shell.shown(), name);
        here.shows("chore 12");
        here.go_to(ALL);

        here.press(KeyCode::Char('3'));
        let screen = here.screen();
        let mut rows = screen.lines();
        let row = rows.position(|row| row.trim() == name).expect("a heading") as u16 + 1;
        here.click_at((5, row));
        assert!(here.shell.shows_all(), "{}", here.screen());
        here.click_at((5, row));
        assert!(!here.shell.shows_all(), "{}", here.screen());
        assert_eq!(here.shell.shown(), name);
    }
}

/// The projects have another order as the button comes up. It is for the one that it went down on, or none.
#[test]
fn a_click_on_a_project_is_for_the_one_it_began_on() {
    let mut state = DomainState::new();
    let make = |state: &mut DomainState, title: &str, path: &str| {
        let origin = ProvenanceOrigin::Manual;
        let made = state.create(title, None, project(path), origin, None);
        made.expect("task");
    };
    make(&mut state, "first", "/w/middle");
    make(&mut state, "second", "/w/zebra");
    let both = Both::with(&state, &state);
    let mut here = both.open(None, None);
    here.press(KeyCode::Char('3'));
    let project_under_the_cursor = |here: &mut Shell| {
        let name = here.shell.shown().to_string();
        let model = &here.shell.session(&name).model;
        let row = model.selected_project_row().expect("a project");
        (name, row.path.clone())
    };
    let personal = |here: &Shell, what: &str| {
        let screen = here.screen();
        let rows = screen.lines().enumerate();
        let mut rows = rows.skip_while(|(_, row)| row.trim() != "personal");
        let (row, _) = rows.find(|(_, row)| row.contains(what)).expect("a row");
        (5, row as u16)
    };
    let at = personal(&here, "zebra");
    // Whichever Home is the first here, the cursor is in the other one.
    let before = ("work".to_string(), "/w/zebra".to_string());
    for _ in 0..4 {
        if project_under_the_cursor(&mut here) == before {
            break;
        }
        here.press(KeyCode::Down);
    }
    assert_eq!(project_under_the_cursor(&mut here), before);
    here.mouse(MouseEventKind::Down(MouseButton::Left), at);
    both.home("personal")
        .change(|state| make(state, "third", "/w/alpha"));
    here.shows("alpha");
    assert_eq!(personal(&here, "middle"), at, "another one is there now");
    here.mouse(MouseEventKind::Up(MouseButton::Left), at);
    assert_eq!(project_under_the_cursor(&mut here), before);
    let at = personal(&here, "zebra");
    here.click_at(at);
    let chosen = project_under_the_cursor(&mut here);
    assert_eq!(chosen, ("personal".into(), "/w/zebra".into()));
}

/// Each painted place of a row, on the twin of the task under the cursor.
#[test]
fn a_click_on_the_twin_is_for_the_twin() {
    let (both, mut here, id) = twins();
    let root = both.root();
    root.locked(|root| root.set_default(Some("work")))
        .expect("a default");
    let copied = BOTH.map(|name| here.copies(name));
    here.select("work", id);
    // Its number.
    let title = here.place("chore 12  app · personal");
    let number = (title.0 - 3, title.1);
    here.click_at(number);
    assert_eq!(*copied[1].borrow(), ["personal:T12"]);
    assert!(copied[0].borrow().is_empty());
    here.shows("copy sent: personal:T12");
    assert_eq!(here.shell.cursor(), ("work", Some(id)));

    // The row, while a line is open for a new task of the other one.
    here.press(KeyCode::Char('+'));
    here.shows("work · desk");
    let title = here.place("chore 12  app · personal");
    here.click_at(title);
    for name in BOTH {
        assert!(!here.shell.session(name).model.quick_add_open(), "{name}");
    }
    assert_eq!(here.shell.cursor(), ("personal", Some(id)));

    // The header of its group.
    here.press(KeyCode::Char('g'));
    here.write("project");
    here.press(KeyCode::Enter);
    here.select("work", id);
    let header = here.place("app · personal · 1");
    here.click_at(header);
    let (name, row) = here.shell.cursor();
    assert_eq!(name, "personal");
    assert!(row.is_some_and(crate::ui::queue::is_group_header_id));
}

/// The list of names over the line does not keep the draft open behind the row.
#[test]
fn a_click_on_a_row_leaves_the_line_with_its_list_of_names_open() {
    let (both, mut here, id) = twins();
    let root = both.root();
    root.locked(|root| root.set_default(Some("work")))
        .expect("a default");
    here.select("work", id);
    here.press(KeyCode::Char('+'));
    here.shows("work · desk");
    here.press(KeyCode::Char('!'));
    let model = &here.shell.session("work").model;
    assert!(model.quick_add_completion().is_some());
    let title = here.place("chore 12  app · personal");
    here.click_at(title);
    for name in BOTH {
        assert!(!here.shell.session(name).model.quick_add_open(), "{name}");
    }
    assert_eq!(here.shell.cursor(), ("personal", Some(id)));
}

/// Beside its page a row is opened with two clicks. The first one goes to its Home, and the second one is
/// still the second.
#[test]
fn two_clicks_on_a_row_of_another_home_open_its_page() {
    let (both, mut here, id) = twins();
    here.resize(160);
    here.select("work", id);
    let at = here.place("chore 12  app · personal");
    here.click_at(at);
    assert_eq!(here.shell.cursor(), ("personal", Some(id)));
    assert!(here.shell.session("personal").model.list_rests());
    here.click_at(at);
    assert_eq!(here.shell.shown(), "personal");
    assert!(
        !here.shell.session("personal").model.list_rests(),
        "{}",
        here.screen()
    );
    here.shows("app · personal");
    here.ctrl('n');
    assert_eq!(
        statuses(&both, 12),
        [HumanStatus::Started, HumanStatus::Ready]
    );
}
