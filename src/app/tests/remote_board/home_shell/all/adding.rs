//! Whose a new task is that is begun on the list of all Homes.

use super::*;
use crate::ui::capture::CaptureField;

/// The project beside the list has the keys. A new task is for the Home that the directory says all the same.
#[test]
fn a_new_task_beside_the_list_goes_by_the_directory_too() {
    let state = same();
    let both = Both::with(&state, &state);
    let (nobodys, ledger) = (clone_of("nobodys"), clone_of("ledger"));
    drop(both.open(None, None));
    note_ledger(&both, &ledger);
    for directory in [&nobodys, &ledger] {
        let mut here = both.open(Some(ALL), Some(directory));
        here.resize(160);
        here.open_a_project_of("personal");
        here.press(KeyCode::Char('+'));
        if directory == &nobodys {
            here.shows("add to");
            here.write("work");
            here.press(KeyCode::Enter);
            here.shows("work · desk");
        } else {
            here.shows("work · Ledger");
        }
        here.write("over there");
        here.press(KeyCode::Enter);
        let count = |name: &str| {
            let titles = both.home(name).titles();
            titles.iter().filter(|title| *title == "over there").count()
        };
        assert_eq!(count("personal"), 0, "{}", here.screen());
        assert!(count("work") > 0, "{}", here.screen());
    }
    assert_eq!(both.home("work").titles().len(), 14);
    for directory in [&nobodys, &ledger] {
        let _ = std::fs::remove_dir_all(directory);
    }
}

/// Have `work` know `directory` as a checkout of its project Ledger.
fn note_ledger(both: &Both, directory: &Path) {
    let path = Launch::of(directory).expect("a place").place.path;
    let machine = both.homes[0].2.machine();
    both.home("work").change(|state| {
        let key = state.add_neutral_project("Ledger").expect("a project");
        let noted = state.add_checkout(&key, Some(&machine), &path);
        assert!(noted.expect("a checkout"));
    });
    drop(both.open(None, None));
}

/// `!p` offers what the Home of the new task has, and nothing of the other one.
#[test]
fn the_projects_for_a_new_task_are_of_its_home() {
    let both = Both::new(&["at work"], &["at home"]);
    let ledger = clone_of("ledger");
    drop(both.open(None, None));
    // Only a project with a task is on a board.
    for (name, title) in [("work", "Glasshouse"), ("personal", "Garden")] {
        both.home(name).change(|state| {
            let path = state.add_neutral_project(title).expect("a project");
            let (scope, origin) = (TaskScope::Project { path }, ProvenanceOrigin::Manual);
            let made = state.create("a task of it", None, scope, origin, None);
            made.expect("task");
        });
    }
    note_ledger(&both, &ledger);
    let mut here = both.open(Some(ALL), Some(&ledger));
    here.select("personal", both.home("personal").task(1).id);
    here.press(KeyCode::Char('+'));
    here.shows("work · Ledger");
    // What there is to choose from.
    here.write("weeds");
    here.press(KeyCode::Tab);
    here.ask(BoardIntent::OpenFormDropdown(CaptureField::Scope));
    here.shows("Glasshouse");
    let screen = here.screen();
    assert!(!screen.contains("Garden"), "{screen}");
    here.press(KeyCode::Esc);
    here.press(KeyCode::Esc);
    here.shows("add to");
    // What is written.
    here.write(" !p Garden");
    here.press(KeyCode::Enter);
    here.shows("project Garden is not on the board");
    assert_eq!(both.home("work").titles(), ["at work", "a task of it"]);
    for _ in "Garden".chars() {
        here.press(KeyCode::Backspace);
    }
    here.write("Glasshouse");
    here.press(KeyCode::Enter);
    let state = both.home("work").load();
    let made = state.tasks().iter().find(|task| task.title == "weeds");
    let made = made.unwrap_or_else(|| panic!("no such task: {}", here.screen()));
    let TaskScope::Project { path } = &made.scope else {
        panic!("it is on the desk: {}", here.screen());
    };
    assert_eq!(state.project_title(path), Some("Glasshouse"));
    assert_eq!(both.home("personal").titles(), ["at home", "a task of it"]);
    let _ = std::fs::remove_dir_all(&ledger);
}
