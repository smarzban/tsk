//! What `ctrl+u` takes back on the list of all Homes.

use super::*;

/// A board with a task, and an archived one.
fn with_an_archived_one() -> (DomainState, Uuid, Uuid) {
    let mut state = DomainState::new();
    let [live, old] = ["live", "old"].map(|title| {
        let origin = ProvenanceOrigin::Manual;
        let made = state.create(title, None, TaskScope::Global, origin, None);
        made.expect("task")
    });
    state.archive_task(old).expect("archived");
    (state, live, old)
}

/// A click is a choice, also on a row of the same Home and where the cursor was already.
#[test]
fn a_clicked_archived_row_is_restored() {
    for deletes in [false, true] {
        let (state, live, old) = with_an_archived_one();
        let both = Both::with(&DomainState::new(), &state);
        let mut here = both.open(None, None);
        here.press(KeyCode::Char('d'));
        here.ask(BoardIntent::ToggleArchivedGroup);
        here.shows("old");
        if deletes {
            here.select("personal", live);
            here.ctrl('x');
            here.ctrl('x');
            assert_eq!(here.shell.cursor(), ("personal", Some(old)));
        }
        let at = here.place("old  desk");
        here.click_at(at);
        assert_eq!(here.shell.cursor(), ("personal", Some(old)));
        // The palette says it, by the same choice.
        here.press(KeyCode::Char(':'));
        here.write("undo");
        here.shows("undo: unarchive in personal");
        here.press(KeyCode::Esc);
        here.ctrl('u');
        here.shows("personal · ");
        let state = both.home("personal").load();
        assert!(!state.get(old).expect("old").archived, "{}", here.screen());
        let is_deleted = state.get(live).is_none_or(|task| task.soft_deleted);
        assert_eq!(is_deleted, deletes, "nothing else is taken back");
    }
}

/// Somebody else restored it first. The key is then not for what was done last there.
#[test]
fn an_archived_row_that_was_restored_elsewhere_undoes_nothing() {
    let store = TaskStore::new(temp_dir("restored"));
    let (state, live, old) = with_an_archived_one();
    store.save(&state).expect("save");
    let mut state = store.load().expect("load");
    let mut model = BoardModel::from_domain(&state, None).on_all();
    let mut recovery = SaveRecovery::default();
    let mut ask = |state: &mut DomainState, model: &mut BoardModel, intent| {
        let quits = handle_board_intent(&store, state, model, intent, &mut recovery, false);
        assert!(!quits.expect("done"));
    };
    ask(&mut state, &mut model, BoardIntent::ToggleDoneDrawer);
    ask(&mut state, &mut model, BoardIntent::ToggleArchivedGroup);
    assert!(model.put_cursor(old));
    assert_eq!(model.selected_id(), Some(old));
    let changed = store.locked_transition(|state| {
        state.unarchive_task(old).map_err(|it| it.to_string())?;
        let ready = state.change_status(&[live], HumanStatus::Ready, false);
        ready.map(drop).map_err(|it| it.to_string())
    });
    changed.expect("changed elsewhere");
    ask(&mut state, &mut model, BoardIntent::Undo);
    assert_eq!(
        model.message(),
        Some("that task was restored already · nothing undone")
    );
    let state = store.load().expect("load");
    assert_eq!(state.get(live).expect("live").status, HumanStatus::Ready);
    assert!(!state.get(old).expect("old").archived);
}

/// Another terminal did something in that Home since. This one takes back what was done here, or nothing.
#[test]
fn undo_never_takes_back_what_another_terminal_did() {
    let both = Both::new(&["mine", "theirs"], &["at home"]);
    let mut here = both.open(None, None);
    let (work, personal) = (both.home("work"), both.home("personal"));
    let (open, ready) = (HumanStatus::Open, HumanStatus::Ready);
    here.select("personal", personal.task(1).id);
    here.ctrl('n');
    here.select("work", work.task(1).id);
    here.ctrl('n');
    elsewhere(work, work.task(2).id, ready);
    here.ctrl('u');
    here.shows("something else was done in work since; switch to work to undo it");
    let statuses = || [1, 2].map(|number| work.status(number));
    assert_eq!(statuses(), [ready, ready]);
    assert_eq!(personal.status(1), ready);
    // That one is past, and what was done before it can still be taken back.
    here.ctrl('u');
    here.shows("personal · undone");
    assert_eq!(personal.status(1), open);
    assert_eq!(statuses(), [ready, ready]);
}

/// Another terminal did something since and took it back, all before this one heard of the latter.
#[test]
fn undo_goes_by_the_history_as_it_is_at_home_now() {
    let both = Both::new(&["mine", "theirs"], &["at home"]);
    let mut here = both.open(None, None);
    let work = both.home("work");
    here.select("work", work.task(1).id);
    here.ctrl('n');
    let theirs = work.task(2).id;
    elsewhere(work, theirs, HumanStatus::Started);
    here.shows("IN MOTION");
    work.change(|state| state.undo().map(drop)).expect("undone");
    here.ctrl('u');
    here.shows("work · undone");
    let statuses = [1, 2].map(|number| work.status(number));
    assert_eq!(statuses, [HumanStatus::Open; 2]);
}

/// Another terminal did something to the same task as this one saved. That stays, whatever is undone here.
#[test]
fn undo_leaves_what_another_terminal_did_to_the_same_task() {
    let (both, mut here, [id, _]) = one_each("shared", "at home");
    let work = both.home("work");
    here.select("work", id);
    let assigned = |state: &mut DomainState| state.assign(id, Some(Assignee::you())).map(drop);
    // It comes to this machine only with the answer to the change.
    work.way.hold_boards_after(1);
    work.change(assigned).expect("assigned");
    here.ctrl('n');
    work.way.let_boards_go();
    here.until("both are there", |it| it.screen().contains("ON DECK"));
    here.ctrl('u');
    let task = work.task(1);
    assert!(task.assignee.is_some(), "{}", here.screen());
}

/// An undo on the board of one Home lost its answer. The next one, on the list, is for what was done here, and is
/// not taken for the one before.
#[test]
fn an_undo_whose_answer_was_lost_is_not_the_one_that_the_list_asks_for() {
    let both = Both::new(&["mine", "theirs"], &["at home"]);
    let mut here = both.open(None, None);
    let personal = both.home("personal");
    let work = both.home("work");
    here.select("work", work.task(1).id);
    here.ctrl('n');
    elsewhere(work, work.task(2).id, HumanStatus::Started);
    here.shows("IN MOTION");
    here.go_to("work");
    work.way.cut(Cut::BeforeTheAnswer);
    here.ctrl('u');
    let statuses = || [1, 2].map(|number| work.status(number));
    assert_eq!(statuses(), [HumanStatus::Ready, HumanStatus::Open]);
    let asked = Instant::now();
    while !here.shell.session("work").store.is_linked() {
        here.step();
        assert!(asked.elapsed() < WAIT, "never back");
        std::thread::sleep(Duration::from_millis(5));
    }
    here.go_to(ALL);
    here.ctrl('u');
    here.shows("work · undone");
    assert_eq!(statuses(), [HumanStatus::Open; 2]);
    assert_eq!(personal.status(1), HumanStatus::Open);
}

/// The board did not come with the answer to the change, so nobody here can say which entry is its own. What
/// is the last one there may be of another terminal, and stays.
#[test]
fn undo_takes_back_nothing_that_nobody_can_name() {
    let (both, mut here, [id, at_home]) = one_each("at work", "at home");
    let (work, personal) = (both.home("work"), both.home("personal"));
    here.select("personal", at_home);
    here.ctrl('n');
    here.select("work", id);
    work.way.refuse_all("board", "store-error");
    here.ctrl('n');
    assert_eq!(work.status(1), HumanStatus::Ready);
    work.way.refuse_no_more();
    here.ctrl('u');
    here.shows("something else was done in work since; switch to work to undo it");
    assert_eq!(work.status(1), HumanStatus::Ready);
    assert_eq!(personal.status(1), HumanStatus::Ready);
    here.ctrl('u');
    here.shows("personal · undone");
}

/// A Home that this machine is no owner's device of has no history for it. That is no reason to be stuck.
#[test]
fn a_change_in_a_home_of_somebody_else_is_never_what_undo_is_for() {
    let [work, personal] = [["at work"], ["at home"]].map(|titles| {
        let made = Both::new(&titles, &[]);
        made.home("work").load()
    });
    let both = Both::with_role(&work, Role::Editor, &personal);
    let mut here = both.open(None, None);
    here.select("personal", nth(&personal, 1));
    here.ctrl('n');
    here.select("work", nth(&work, 1));
    here.ctrl('n');
    assert_eq!(both.home("work").status(1), HumanStatus::Ready);
    here.ctrl('u');
    here.shows("personal · undone");
    assert_eq!(both.home("personal").status(1), HumanStatus::Open);
    here.ctrl('u');
    here.shows("nothing was done from here yet");
    assert_eq!(both.home("work").status(1), HumanStatus::Ready);
}

/// What did not get through is asked for again of the same Home, and nothing older of another one instead.
#[test]
fn undo_stays_with_a_home_that_does_not_answer_now() {
    for cut in [None, Some(Cut::BeforeTheSave), Some(Cut::BeforeTheAnswer)] {
        let (both, mut here, [at_work, at_home]) = one_each("at work", "at home");
        let personal = both.home("personal");
        for (name, id) in [("work", at_work), ("personal", at_home)] {
            here.select(name, id);
            here.ctrl('n');
        }
        match cut {
            Some(cut) => {
                personal.way.cut(cut);
                here.ctrl('u');
                here.shows("retry is safe");
            }
            None => {
                personal.way.go_away();
                here.shows("personal offline");
                here.ctrl('u');
                here.shows("undo needs Home, which cannot be reached");
                personal.way.come_back();
            }
        }
        let asked = Instant::now();
        while !here.shell.session("personal").store.is_linked() {
            here.step();
            assert!(asked.elapsed() < WAIT, "never back");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(both.home("work").status(1), HumanStatus::Ready, "{cut:?}");
        here.ctrl('u');
        assert_eq!(
            personal.status(1),
            HumanStatus::Open,
            "{cut:?}: {}",
            here.screen()
        );
        assert_eq!(both.home("work").status(1), HumanStatus::Ready, "{cut:?}");
        here.ctrl('u');
        here.shows("work · undone");
        assert_eq!(both.home("work").status(1), HumanStatus::Open, "{cut:?}");
    }
}

/// A change that did not get through is settled first: an undo would show the board without it.
#[test]
fn undo_waits_for_a_save_that_failed() {
    let (both, mut here, [id, _]) = one_each("at work", "at home");
    let work = both.home("work");
    here.select("work", id);
    here.ctrl('n');
    work.way.cut(Cut::BeforeTheSave);
    here.ctrl('s');
    let has_failed = |it: &mut Shell| it.shell.session("work").has_failed_save();
    assert!(has_failed(&mut here), "{}", here.screen());
    let asked = Instant::now();
    while !here.shell.session("work").store.is_linked() {
        here.step();
        assert!(asked.elapsed() < WAIT, "never back");
        std::thread::sleep(Duration::from_millis(5));
    }
    here.ask(BoardIntent::Undo);
    assert!(has_failed(&mut here), "{}", here.screen());
    assert_eq!(work.status(1), HumanStatus::Ready, "{}", here.screen());
}

/// Chosen on the palette, it closes that, and ends the marks of that Home like any verb.
#[test]
fn undo_from_the_palette_leaves_the_list_as_a_key_does() {
    let (both, mut here, [id, _]) = one_each("at work", "at home");
    here.select("work", id);
    here.ctrl('n');
    here.press(KeyCode::Char('M'));
    here.press(KeyCode::Char(' '));
    assert_eq!(here.marked(), [1, 0], "{}", here.screen());
    here.press(KeyCode::Char(':'));
    here.write("undo in work");
    here.press(KeyCode::Enter);
    here.shows("work · undone");
    assert_eq!(both.home("work").status(1), HumanStatus::Open);
    assert_eq!(here.marked(), [0, 0]);
    let mode = here.shell.session("work").model.input_mode();
    assert_eq!(mode, BoardInputMode::Normal);
}

/// What went wrong shows, and not what was said of the deleted task before.
#[test]
fn an_undo_that_failed_is_said_in_the_place_of_the_delete() {
    let (both, mut here, [id, _]) = one_each("at work", "at home");
    let work = both.home("work");
    here.select("work", id);
    here.ctrl('x');
    here.ctrl('x');
    here.shows("Deleted work:T1");
    work.way.cut(Cut::BeforeTheSave);
    here.ctrl('u');
    here.shows("retry is safe");
}

/// A change made without its Home has no entry there that anybody here knows of.
#[test]
fn a_change_that_waits_is_not_what_undo_is_for() {
    let (both, mut here, [at_work, at_home]) = one_each("at work", "at home");
    here.select("work", at_work);
    here.ctrl('n');
    both.home("personal").way.go_away();
    here.shows("personal offline");
    here.select("personal", at_home);
    here.ctrl('n');
    here.shows("1 waiting");
    here.ctrl('u');
    here.shows("work · undone");
}

/// The palette of the project beside the list says what is so by now.
#[test]
fn the_palette_beside_the_list_says_whose_undo_it_is_now() {
    let (_both, mut here, _) = twins();
    here.resize(160);
    here.open_a_project_of("personal");
    let is_focused = |here: &mut Shell| {
        let model = &here.shell.session("personal").model;
        assert!(model.project_right_seat_focused());
        let beside = model.right_seat().expect("a project").all_view();
        let list = model.all_view().expect("the list");
        assert!(Rc::ptr_eq(beside.expect("the list"), list), "an older one");
    };
    is_focused(&mut here);
    here.ctrl('n');
    is_focused(&mut here);
    here.press(KeyCode::Char(':'));
    here.write("undo");
    here.shows("undo in personal");
}
