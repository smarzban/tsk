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

/// What is deleted where this device may not, or without the Home, is not deleted: nothing offers to undo it,
/// and a click where that would be goes to no other Home.
#[test]
fn a_delete_that_home_does_not_take_offers_no_undo() {
    for is_offline in [false, true] {
        let [work, personal] = [["at work"], ["at home"]].map(|titles| {
            let made = Both::new(&titles, &[]);
            made.home("work").load()
        });
        let role = match is_offline {
            true => Role::Owner,
            false => Role::Editor,
        };
        let both = Both::with_role(&work, role, &personal);
        let mut here = both.open(None, None);
        here.select("personal", nth(&personal, 1));
        here.ctrl('n');
        here.select("work", nth(&work, 1));
        if is_offline {
            both.home("work").way.go_away();
            here.shows("work offline");
        }
        here.never_says = Some(OFFERS_UNDO);
        here.ctrl('x');
        here.ctrl('x');
        here.shows("save failed");
        let row = here.place("save failed").1;
        for column in 0..100 {
            here.click_at((column, row));
        }
        here.press(KeyCode::Char('c'));
        here.shows("T1 at work");
        assert!(!both.home("work").task(1).soft_deleted, "{is_offline}");
        let status = both.home("personal").status(1);
        assert_eq!(status, HumanStatus::Ready, "{is_offline}");
    }
}

/// What a delete notice has to click, and nothing else on these boards.
const OFFERS_UNDO: &str = "ctrl+u undo";

/// Another terminal did something in that Home after a delete. The notice of it is for nothing then, however often
/// it is clicked, and never for what was done before in another Home.
#[test]
fn a_click_on_a_delete_notice_is_for_that_delete_or_for_nothing() {
    let both = Both::new(&["mine", "theirs"], &["at home"]);
    let mut here = both.open(None, None);
    let (work, personal) = (both.home("work"), both.home("personal"));
    let [mine, theirs] = [1, 2].map(|number| work.task(number).id);
    here.select("personal", personal.task(1).id);
    here.ctrl('n');
    here.select("work", mine);
    here.ctrl('x');
    here.ctrl('x');
    let at = here.place(OFFERS_UNDO);
    elsewhere(work, theirs, HumanStatus::Ready);
    here.click_at(at);
    here.shows("something else was done in work since");
    assert!(!here.screen().contains("Deleted"), "{}", here.screen());
    here.click_at(at);
    assert_eq!(personal.status(1), HumanStatus::Ready, "{}", here.screen());

    // Whatever stays on a screen: it names its own Home, where nothing of this terminal is the last now.
    let slot = here.shell.session("work").model.own_slot();
    here.ask(BoardIntent::UndoDeleteIn(slot));
    here.shows("that delete is not undone from here any more");
    assert_eq!(personal.status(1), HumanStatus::Ready);
    assert!(work.load().get(mine).is_none_or(|task| task.soft_deleted));
    // The key is for what was done before, and says so.
    here.ctrl('u');
    here.shows("personal · undone");
}

/// The notice is still there as something is done in the other Home. A click on it is not for that.
#[test]
fn a_click_on_a_delete_notice_is_never_for_a_newer_change_elsewhere() {
    let both = Both::new(&["at work", "another"], &["at home"]);
    let mut here = both.open(None, None);
    let at_home = both.home("personal").task(1).id;
    here.select("work", both.home("work").task(1).id);
    here.ctrl('x');
    here.ctrl('x');
    let at = here.place(OFFERS_UNDO);
    assert_eq!(here.shell.shown(), "work", "beside what is left there");
    let personal = here.shell.session("personal");
    assert!(personal.model.put_cursor(at_home));
    let route = BoardDispatchRoute {
        area: Rect::new(0, 0, 100, 30),
        target: BoardIntentTarget::Outer,
    };
    personal.dispatch(route, BoardIntent::SetStatus(HumanStatus::Ready));
    here.step();
    assert_eq!(here.place(OFFERS_UNDO), at);
    here.click_at(at);
    here.shows("that delete is not undone from here any more");
    assert!(!here.screen().contains(OFFERS_UNDO), "{}", here.screen());
    let status = both.home("personal").status(1);
    assert_eq!(status, HumanStatus::Ready, "{}", here.screen());
}

/// A board with two tasks in one project.
fn with_a_project() -> DomainState {
    let mut state = DomainState::new();
    for title in ["first", "second"] {
        let origin = ProvenanceOrigin::Manual;
        let made = state.create(title, None, project("/w/app"), origin, None);
        made.expect("task");
    }
    state
}

/// The task is back, so the notice of it is gone, also from the project beside the list. A second click there
/// would undo what was done before.
#[test]
fn the_notice_beside_the_list_goes_with_the_delete() {
    for by_key in [false, true] {
        let both = Both::with(&DomainState::new(), &with_a_project());
        let personal = both.home("personal");
        let mut here = both.open(None, None);
        here.resize(160);
        here.open_a_project_of("personal");
        let beside = |here: &mut Shell| {
            let model = &here.shell.session("personal").model;
            assert!(model.project_right_seat_focused(), "{}", here.screen());
        };
        let changed = |personal: &HomeMachine| {
            let state = personal.load();
            // A deleted one may be in the trash already.
            [1, 2].map(|number| {
                let task = state.task_by_number(number);
                task.map(|task| (task.status, task.soft_deleted))
            })
        };
        let before = changed(personal);
        here.ctrl('n');
        let first = changed(personal);
        assert_ne!(first, before, "{}", here.screen());
        here.ctrl('x');
        here.ctrl('x');
        beside(&mut here);
        let at = here.place(OFFERS_UNDO);
        assert_ne!(changed(personal), first);
        match by_key {
            true => here.ctrl('u'),
            false => here.click_at(at),
        }
        here.shows("personal · undone");
        assert_eq!(changed(personal), first, "{}", here.screen());
        assert!(!here.screen().contains(OFFERS_UNDO), "{}", here.screen());
        here.click_at(at);
        assert_eq!(changed(personal), first, "{}", here.screen());
    }
}

/// Nor does it wait on the board of its Home for whoever goes back there.
#[test]
fn the_notice_on_the_board_of_one_home_goes_with_the_delete() {
    let both = Both::new(&["mine", "another"], &["at home"]);
    let mut here = both.open(None, None);
    let work = both.home("work");
    here.go_to("work");
    here.ctrl('n');
    here.ctrl('x');
    here.ctrl('x');
    here.shows(OFFERS_UNDO);
    here.go_to(ALL);
    here.ctrl('u');
    here.shows("work · undone");
    let states = || [1, 2].map(|number| (work.status(number), work.task(number).soft_deleted));
    assert_eq!(states().iter().filter(|(_, gone)| *gone).count(), 0);
    here.go_to("work");
    assert!(!here.screen().contains(OFFERS_UNDO), "{}", here.screen());
}

/// The click does what it says as long as nothing came between, also from the row of the other Home.
#[test]
fn a_click_on_a_delete_notice_brings_the_task_back() {
    let (both, mut here, [_, id]) = one_each("at work", "at home");
    here.select("personal", id);
    here.ctrl('x');
    here.ctrl('x');
    assert_eq!(here.shell.shown(), "work");
    let at = here.place(OFFERS_UNDO);
    here.click_at(at);
    here.shows("personal · undone");
    assert!(!both.home("personal").task(1).soft_deleted);
}

/// Another terminal restored the archived task before this one heard of it. `ctrl+u` on it is for nothing else,
/// also while something is marked and from the palette.
#[test]
fn an_archived_row_that_was_restored_elsewhere_undoes_nothing_while_marks_are_there() {
    for from_palette in [false, true] {
        let (state, live, old) = with_an_archived_one();
        let both = Both::with(&state, &DomainState::new());
        let mut here = both.open(None, None);
        let work = both.home("work");
        // Something that an undo of the last change would take back.
        here.select("work", live);
        here.ctrl('n');
        here.press(KeyCode::Char('d'));
        here.ask(BoardIntent::ToggleArchivedGroup);
        here.shows("old");
        here.select("work", live);
        here.press(KeyCode::Char('M'));
        here.press(KeyCode::Char(' '));
        here.select("work", old);
        assert_eq!(here.marked(), [1, 0], "{}", here.screen());
        if from_palette {
            here.press(KeyCode::Char(':'));
            here.write("undo");
            here.shows("undo: unarchive in work");
        }
        work.change(|state| state.unarchive_task(old).map(drop))
            .expect("restored");
        match from_palette {
            true => here.press(KeyCode::Enter),
            false => here.ctrl('u'),
        }
        assert_eq!(work.status(1), HumanStatus::Ready, "{}", here.screen());
        here.shows("that task was restored already · nothing undone");
        assert_eq!(here.marked(), [1, 0], "nothing was done to them");
    }
}

/// A plain undo is for the last change of a Home, whoever made it. No way leads there from the list.
#[test]
fn a_plain_undo_never_runs_on_the_list() {
    let both = Both::new(&["mine", "theirs"], &["at home"]);
    let mut here = both.open(None, None);
    let work = both.home("work");
    elsewhere(work, work.task(2).id, HumanStatus::Ready);
    here.shows("ON DECK");
    here.select("work", work.task(1).id);
    let route = BoardDispatchRoute {
        area: Rect::new(0, 0, 100, 30),
        target: BoardIntentTarget::Outer,
    };
    let session = here.shell.session("work");
    session.dispatch(route, BoardIntent::Undo);
    here.step();
    assert_eq!(work.status(2), HumanStatus::Ready, "{}", here.screen());
}

/// What a click says whose delete is not the last change of its Home any more.
const NOT_FROM_HERE: &str = crate::app::backend::NOT_THAT_DELETE;

/// `T1` of work is ready, and `T2` was deleted on the list right after. The notice is on the row of the
/// other Home, or stays in its own where that has one more task.
fn deleted_on_the_list(is_carried: bool) -> (Both, Shell, Uuid) {
    let titles = ["first", "second", "third"];
    let both = Both::new(&titles[..if is_carried { 2 } else { 3 }], &["at home"]);
    let mut here = both.open(None, None);
    let [first, second] = [1, 2].map(|number| both.home("work").task(number).id);
    here.select("work", first);
    here.ctrl('n');
    here.select("work", second);
    here.ctrl('x');
    here.ctrl('x');
    here.shows(OFFERS_UNDO);
    let is_with = if is_carried { "personal" } else { "work" };
    assert_eq!(here.shell.shown(), is_with, "{}", here.screen());
    (both, here, first)
}

/// Whether `T2` of work is deleted. It may be in the trash by then.
fn is_deleted(work: &HomeMachine) -> bool {
    let state = work.load();
    state.task_by_number(2).is_none_or(|task| task.soft_deleted)
}

/// On its own board the delete is undone, or something else is done. The notice that was left on the list is
/// gone then, also from the row of the other Home, and a click that comes late is for nothing.
#[test]
fn a_notice_that_was_left_on_the_list_is_never_for_another_change() {
    for is_carried in [false, true] {
        for is_undone in [false, true] {
            let (both, mut here, first) = deleted_on_the_list(is_carried);
            let work = both.home("work");
            let at = here.place(OFFERS_UNDO);
            here.go_to("work");
            let status = match is_undone {
                true => {
                    here.ctrl('u');
                    here.shows("undone: delete");
                    HumanStatus::Ready
                }
                false => {
                    here.select("work", first);
                    here.ctrl('o');
                    HumanStatus::Open
                }
            };
            assert_eq!(work.status(1), status, "{}", here.screen());
            if is_carried {
                here.go_to("personal");
            }
            here.go_to(ALL);
            let case = format!("carried: {is_carried}, undone: {is_undone}");
            assert!(
                !here.screen().contains(OFFERS_UNDO),
                "{case}: {}",
                here.screen()
            );
            here.click_at(at);
            let slot = here.slot("work");
            here.ask(BoardIntent::UndoDeleteIn(slot));
            here.shows(NOT_FROM_HERE);
            assert_eq!(work.status(1), status, "{case}: {}", here.screen());
            assert_eq!(is_deleted(work), !is_undone, "{case}");
        }
    }
}

/// The same the other way round: the notice is on the board of the Home, and the list goes on.
#[test]
fn a_notice_that_was_left_on_the_board_of_one_home_is_never_for_another_change() {
    for is_undone in [false, true] {
        let both = Both::new(&["first", "second", "third"], &["at home"]);
        let mut here = both.open(None, None);
        let work = both.home("work");
        let [first, second] = [1, 2].map(|number| work.task(number).id);
        here.go_to("work");
        here.select("work", first);
        here.ctrl('n');
        here.select("work", second);
        here.ctrl('x');
        here.ctrl('x');
        let at = here.place(OFFERS_UNDO);
        here.go_to(ALL);
        let status = match is_undone {
            true => {
                here.ctrl('u');
                here.shows("work · undone");
                HumanStatus::Ready
            }
            false => {
                here.select("work", first);
                here.ctrl('o');
                HumanStatus::Open
            }
        };
        assert_eq!(work.status(1), status, "{}", here.screen());
        here.go_to("work");
        assert!(!here.screen().contains(OFFERS_UNDO), "{}", here.screen());
        here.click_at(at);
        assert_eq!(work.status(1), status, "{}", here.screen());
        assert_eq!(is_deleted(work), !is_undone);
    }
}

/// Nothing was done in between, so the notice is there as the list shows again, and does what it says.
#[test]
fn a_notice_waits_on_the_list_for_whoever_only_looked_elsewhere() {
    let (both, mut here, _) = deleted_on_the_list(false);
    here.go_to("personal");
    here.go_to("work");
    here.go_to(ALL);
    let at = here.place(OFFERS_UNDO);
    here.click_at(at);
    here.shows("work · undone");
    let work = both.home("work");
    assert!(!is_deleted(work));
    assert_eq!(
        work.status(1),
        HumanStatus::Ready,
        "what was done before stays"
    );
}

/// The notice is on the row of the other Home as something else is done where the delete was.
#[test]
fn a_notice_on_the_row_of_another_home_goes_with_the_next_change_in_its_own() {
    let (both, mut here, first) = deleted_on_the_list(true);
    let session = here.shell.session("work");
    assert!(session.model.put_cursor(first));
    let route = BoardDispatchRoute {
        area: Rect::new(0, 0, 100, 30),
        target: BoardIntentTarget::Outer,
    };
    session.dispatch(route, BoardIntent::SetStatus(HumanStatus::Open));
    here.step();
    here.step();
    assert_eq!(both.home("work").status(1), HumanStatus::Open);
    assert_eq!(here.shell.shown(), "personal");
    assert!(!here.screen().contains(OFFERS_UNDO), "{}", here.screen());
}

/// Only the notice goes as a delete is undone on the board of one Home. What that says of it stays.
#[test]
fn what_an_undo_says_on_the_board_of_one_home_stays() {
    let both = Both::new(&["first", "second"], &["at home"]);
    let mut here = both.open(None, None);
    let second = both.home("work").task(2).id;
    here.go_to("work");
    here.select("work", second);
    here.ctrl('x');
    here.ctrl('x');
    here.shows(OFFERS_UNDO);
    here.ctrl('u');
    for _ in 0..3 {
        here.step();
        let screen = here.screen();
        assert!(screen.contains("undone: delete"), "{screen}");
        assert!(!screen.contains(OFFERS_UNDO), "{screen}");
    }
    assert!(!is_deleted(both.home("work")));
}

/// Two are deleted, and the last one is back. A click that comes late is not for the one before, whose notice
/// went as the last one was deleted.
#[test]
fn a_late_click_on_a_delete_notice_is_not_for_an_earlier_delete() {
    let both = Both::new(&["first", "second", "third"], &["at home"]);
    let mut here = both.open(None, None);
    let work = both.home("work");
    for number in [2, 1] {
        here.select("work", work.task(number).id);
        here.ctrl('x');
        here.ctrl('x');
    }
    here.ctrl('u');
    here.shows("work · undone");
    let slot = here.slot("work");
    here.ask(BoardIntent::UndoDeleteIn(slot));
    here.shows(NOT_FROM_HERE);
    assert!(is_deleted(work), "{}", here.screen());
    assert!(!work.task(1).soft_deleted);
}

/// A click on the undo of a delete notice, as the board of one Home gets it.
fn late_click(here: &mut Shell, name: &str) {
    let route = BoardDispatchRoute {
        area: Rect::new(0, 0, 100, 30),
        target: BoardIntentTarget::Outer,
    };
    let session = here.shell.session(name);
    session.dispatch(route, BoardIntent::UndoDelete);
    here.step();
}

/// A change that waited for its Home comes after the delete there, once that is back. The notice that was left on
/// the other view went as the change was made, and a click that comes late takes nothing back.
#[test]
fn a_notice_that_was_left_goes_with_a_change_that_waits() {
    for from_list in [false, true] {
        let both = Both::new(&["first", "second", "third"], &["at home"]);
        let mut here = both.open(None, None);
        let work = both.home("work");
        let [first, second] = [1, 2].map(|number| work.task(number).id);
        let (deletes, changes) = match from_list {
            true => (ALL, "work"),
            false => ("work", ALL),
        };
        if !from_list {
            here.go_to(deletes);
        }
        here.select("work", second);
        here.ctrl('x');
        here.ctrl('x');
        here.shows(OFFERS_UNDO);
        here.go_to(changes);
        here.select("work", first);
        work.way.go_away();
        here.until("offline", |it| it.screen().contains("offline"));
        here.ctrl('n');
        here.until("it waits", |it| {
            let screen = it.screen();
            screen.contains("1 waiting") || screen.contains("1 change to send")
        });
        assert_eq!(work.status(1), HumanStatus::Open);
        // Before anything else could take it down.
        here.go_to(deletes);
        assert!(!here.screen().contains(OFFERS_UNDO), "{}", here.screen());
        work.way.come_back();
        here.until("it is sent", |_| work.status(1) == HumanStatus::Ready);
        here.until("online", |it| !it.screen().contains("offline"));
        match from_list {
            true => here.ask(BoardIntent::UndoDelete),
            false => late_click(&mut here, "work"),
        }
        here.shows(NOT_FROM_HERE);
        assert_eq!(work.status(1), HumanStatus::Ready, "{}", here.screen());
        assert!(is_deleted(work));
    }
}

/// On the list, a click that names no Home is for the one with the cursor, and for no more than the other one.
#[test]
fn a_click_that_names_no_home_is_no_plain_undo_on_the_list() {
    let (both, mut here, first) = deleted_on_the_list(false);
    let work = both.home("work");
    here.ask(BoardIntent::UndoDelete);
    here.shows("work · undone");
    assert!(!is_deleted(work));
    here.ask(BoardIntent::UndoDelete);
    here.shows(NOT_FROM_HERE);
    assert_eq!(work.task(1).id, first);
    assert_eq!(work.status(1), HumanStatus::Ready, "{}", here.screen());
}

/// A conflict is settled on the list, so a change that waited comes after the delete.
#[test]
fn a_notice_that_was_left_goes_as_a_conflict_is_settled() {
    let both = Both::new(&["first", "second"], &["at home"]);
    let mut here = both.open(None, None);
    let work = both.home("work");
    let [first, second] = [1, 2].map(|number| work.task(number).id);
    here.go_to("work");
    here.select("work", first);
    work.way.go_away();
    here.until("offline", |it| it.screen().contains("offline"));
    here.press(KeyCode::Enter);
    here.ctrl('e');
    here.write(" from here");
    here.key(KeyCode::Enter, KeyModifiers::SHIFT);
    for _ in 0..3 {
        if here.shell.session("work").model.list_rests() {
            break;
        }
        here.press(KeyCode::Esc);
    }
    work.change(|state| {
        let edited = state.edit(first, "changed there", None, TaskScope::Global, None);
        edited.map(drop)
    })
    .expect("a title");
    work.way.come_back();
    here.until("a conflict", |it| it.screen().contains("settles it"));
    here.select("work", second);
    here.ctrl('x');
    here.ctrl('x');
    here.shows(OFFERS_UNDO);
    here.go_to(ALL);
    here.press(KeyCode::Char(':'));
    here.write("settle sync conflict");
    here.press(KeyCode::Enter);
    here.shows("make the change on what work has now");
    here.press(KeyCode::Char('m'));
    here.go_to("work");
    assert!(!here.screen().contains(OFFERS_UNDO), "{}", here.screen());
    here.until("it is made", |_| work.titles()[0] == "first from here");
    late_click(&mut here, "work");
    assert_eq!(work.titles()[0], "first from here", "{}", here.screen());
    assert!(is_deleted(work));
}
