//! Which way leads to Home, what a device does when none does, and what it keeps for that.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use uuid::Uuid;

use super::offline::Keeper;
use super::testing::{temp_dir, Cut, TestHome};
use super::*;
use crate::cli::serve::link::serve;
use crate::cli::serve::rpc::change::{
    Change, ChangeSteps, EditTask, NewTask, SetArchived, SetStatus, StepChange, TaskRef, Words,
};
use crate::device::Role;
use crate::domain::{
    AgentHost, BlockDraft, BlockOn, Dispatch, DomainError, DomainState, Handle, HumanStatus,
    ProvenanceOrigin, Task, TaskEdit, TaskScope, OWNER,
};
use crate::store::TaskStore;
use crate::transport::{trusting_fronts, HttpsFront};

const WAIT: Duration = Duration::from_secs(20);

/// Nothing here is Home's to ask for.
#[derive(Clone)]
struct Deaf;

impl Handler for Deaf {
    fn request(
        &self,
        _: &crate::transport::Peer,
        method: &str,
        _: Value,
    ) -> Result<Value, crate::transport::RpcError> {
        Err(crate::transport::RpcError::unknown_method(method))
    }

    fn notification(&self, _: &crate::transport::Peer, _: &str, _: Value) {}
}

struct World {
    home: PathBuf,
    device: PathBuf,
    way: TestHome,
    own: HomeCredentials,
}

impl Drop for World {
    fn drop(&mut self) {
        for dir in [&self.home, &self.device] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

impl World {
    fn new(titles: &[&str]) -> Self {
        Self::of(titles, Role::Owner)
    }

    fn of(titles: &[&str], role: Role) -> Self {
        let (home, device) = (temp_dir("home"), temp_dir("laptop"));
        let mut state = DomainState::new();
        for title in titles {
            let origin = ProvenanceOrigin::Manual;
            let made = state.create(*title, None, TaskScope::Global, origin, None);
            made.expect("task");
        }
        TaskStore::new(&home).save(&state).expect("save");
        let way = TestHome::open(&home);
        let own = way.join(&home, "laptop", role, &device);
        Self {
            home,
            device,
            way,
            own,
        }
    }

    fn keeper(&self) -> Keeper {
        Keeper::new(&self.device, &self.own)
    }

    fn client(&self) -> Client {
        let client = self.way.client(&self.own, Deaf);
        client.unwrap_or_else(|failure| panic!("{failure:?}"))
    }

    fn keep_the_board(&self) {
        let (_, not_kept) = self.keeper().board(&self.client(), WAIT).expect("a board");
        assert_eq!(not_kept, None);
    }

    fn at_home(&self) -> DomainState {
        TaskStore::new(&self.home).load().expect("load")
    }

    /// Go in by the first of `ways`, and say how many of them were tried.
    fn go_in(
        &self,
        ways: Vec<Result<&TestHome, (&'static str, &str)>>,
    ) -> (Result<Client, HomeError>, usize) {
        let tried = Cell::new(0);
        let ways = ways.into_iter().map(|way| {
            tried.set(tried.get() + 1);
            let way = way.map(TestHome::opened);
            (
                self.way.route(),
                way.map_err(|(code, why)| HomeError::refused(code, why)),
            )
        });
        let client = Client::by_first(ways, None, &self.own, Deaf);
        (client, tried.get())
    }
}

fn code(refused: Result<Client, HomeError>) -> String {
    match refused.map(drop) {
        Err(HomeError::Refused { code, .. }) => code.to_string(),
        other => panic!("not refused: {other:?}"),
    }
}

fn add(id: u128, title: &str) -> Changes {
    changes(Change::Add(NewTask {
        id: Some(Uuid::from_u128(id)),
        title: title.into(),
        ..NewTask::default()
    }))
}

fn changes(change: Change) -> Changes {
    Changes {
        agent: None,
        expect: Default::default(),
        changes: vec![change],
    }
}

fn make(keeper: &Keeper, changes: Changes) -> HomeBoard {
    let queued = keeper.queue(|_| Ok::<_, Failure>(((), Some((changes, Default::default())))));
    queued
        .unwrap_or_else(|failure| panic!("{failure:?}"))
        .kept
        .board
}

/// The ways are tried in their order, each only once the ones before it lead nowhere.
#[test]
fn the_first_way_that_leads_to_home_is_taken() {
    let world = World::new(&["one"]);
    let away = || Err(("unreachable", "no route"));
    let (client, tried) = world.go_in(vec![away(), away(), Ok(&world.way), Ok(&world.way)]);
    let board = client.map_err(Failure::from);
    let board = board.and_then(|client| world.keeper().board(&client, WAIT));
    assert_eq!(board.expect("Home").0.state.tasks().len(), 1);
    assert_eq!(tried, 3);
    let (client, _) = world.go_in(vec![away(), away()]);
    assert_eq!(code(client), "unreachable");
    // One that said no is told, whichever came first: only a Home that is away may be passed over.
    let no = || Err(("wrong-home", "another one"));
    for ways in [vec![no(), away()], vec![away(), no()]] {
        let (client, tried) = world.go_in(ways);
        assert_eq!((code(client), tried), ("wrong-home".to_string(), 2));
    }
}

/// What answers at a fallback address may be anybody. Neither that nor the way before it learns
/// what lets this device in, and the next way is tried all the same.
#[test]
fn a_way_to_another_home_learns_nothing() {
    let (world, other) = (World::new(&["ours"]), World::new(&["theirs"]));
    let others = other.way.heard();
    let (client, _) = world.go_in(vec![Ok(&other.way)]);
    assert_eq!(code(client), "wrong-home");
    let (client, tried) = world.go_in(vec![Ok(&other.way), Ok(&world.way)]);
    assert!(client.is_ok());
    assert_eq!(tried, 2);
    // Who it is looking for, twice, and never a second word: the secret is in that.
    let claims_alone = |heard: &str, before: &str| {
        let heard = &heard[before.len()..];
        assert!(heard.contains(&world.own.device_id.to_string()), "{heard}");
        assert!(!heard.contains(&world.own.token.to_hex()), "{heard}");
        heard.lines().count()
    };
    assert_eq!(claims_alone(&other.way.heard(), &others), 2);

    // The very same Home, with another history of its board.
    let store = TaskStore::new(&world.home);
    let mut state = store.load().expect("load");
    state.set_board_generation(Uuid::from_u128(1));
    store.save(&state).expect("save");
    let before = world.way.heard();
    let (client, _) = world.go_in(vec![Ok(&world.way)]);
    assert_eq!(code(client), "board-restored");
    assert_eq!(claims_alone(&world.way.heard(), &before), 1);
}

/// An address that is not `https://` is no way at all. Nothing is dialled there, and that is said
/// when no other way leads to Home.
#[test]
fn an_address_without_tls_is_never_dialled() {
    let world = World::new(&[]);
    let nobody = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    nobody.set_nonblocking(true).expect("nonblocking");
    let port = nobody.local_addr().expect("address").port();
    let own = HomeCredentials {
        urls: vec![format!("http://127.0.0.1:{port}")],
        ..world.own.clone()
    };
    assert_eq!(code(Client::open(&own, Deaf)), "not-secure");
    let called = nobody.accept().map(drop);
    assert!(called.is_err(), "someone called");
    let (urls, wrong) = addresses(&HomeCredentials {
        urls: vec![own.urls[0].clone(), "https://home.example.ts.net".into()],
        ..own
    });
    assert_eq!(urls.len(), 1);
    assert!(wrong.is_some());
}

/// The real way there. When none of the addresses leads anywhere, it is the board that is kept.
#[test]
fn addresses_that_lead_nowhere_leave_the_board_that_is_kept() {
    let world = World::new(&["one"]);
    world.keep_the_board();
    // Names that are never given to anyone. Where nobody is there to say so, that takes all of it.
    let nowhere = (1..=4).map(|at| format!("https://home-{at}.invalid"));
    let own = HomeCredentials {
        urls: nowhere.collect(),
        ssh: None,
        ..world.own.clone()
    };
    crate::devices::write_home(&world.device, &own).expect("write");
    let session = HomeSession::open(&own, world.device.clone());
    let session = session.unwrap_or_else(|failure| panic!("{failure:?}"));
    assert!(session.is_offline());
    assert_eq!(session.state().tasks().len(), 1);
    assert_eq!(CONNECT_TIMEOUT, Duration::from_secs(3));
}

/// Only a Home that is out of reach leaves the device to itself. One that said no, or anything that
/// is not Home, does not: the copy would hide that.
#[test]
fn a_refusal_never_opens_the_board_that_is_kept() {
    let world = World::new(&["one"]);
    world.keep_the_board();
    let open = |failure: Failure| {
        let dial = move |_: &HomeCredentials, _| Err(failure.clone());
        HomeSession::open_by(std::sync::Arc::new(dial), &world.own, world.device.clone())
    };
    for code in [
        "revoked",
        "wrong-home",
        "board-restored",
        "redirected",
        "not-secure",
    ] {
        let refused = Failure::Refused {
            code: code.into(),
            message: "no".into(),
        };
        let opened = open(refused.clone()).map(drop);
        assert_eq!(opened, Err(refused), "{code}");
    }
    // Two of these last until it is let in again.
    world.keeper().entered();
    let session = open(Failure::Away("no route".into()));
    let session = session.unwrap_or_else(|failure| panic!("{failure:?}"));
    assert!(session.is_offline());
    let told = session.take_notes().join("\n");
    assert!(told.contains("cannot be reached"), "{told}");
}

/// The board of another link is no board of this one, whatever it says.
#[test]
fn a_board_that_was_kept_for_another_link_is_not_shown() {
    let world = World::new(&["one"]);
    world.keep_the_board();
    make(&world.keeper(), add(7, "made here"));
    let away = Failure::Away("no route".into());
    let kept = |own: &HomeCredentials| {
        crate::devices::write_home(&world.device, own).expect("write");
        Keeper::new(&world.device, own)
            .kept(&away)
            .map(|kept| kept.board.state)
    };
    let restored = HomeCredentials {
        board_generation: Uuid::from_u128(1),
        ..world.own.clone()
    };
    let paired_again = HomeCredentials {
        device_id: Uuid::from_u128(2),
        ..world.own.clone()
    };
    for other in [&restored, &paired_again] {
        let refused = kept(other).expect_err("of another");
        assert!(refused.message().contains("another Home"), "{refused:?}");
    }
    assert_eq!(kept(&world.own).expect("its own").tasks().len(), 2);
}

/// The copy can be had again, so a broken one is in nobody's way while Home is there. Without it
/// that is said, and not that there is no board.
#[test]
fn a_broken_copy_is_replaced_by_the_next_board() {
    let world = World::new(&["one"]);
    world.keep_the_board();
    make(&world.keeper(), add(7, "made here"));
    let path = world.device.join("mirror.json");
    std::fs::write(&path, "{\"link\":").expect("write");
    let away = Failure::Away("no route".into());
    let broken = world.keeper().kept(&away).expect_err("broken");
    assert!(broken.message().contains("mirror.json"), "{broken:?}");

    let sent = world.keeper().send_waiting(&world.client(), WAIT);
    assert_eq!(sent.expect("sent").count, 1);
    world.keep_the_board();
    let kept = world.keeper().kept(&away).expect("whole again");
    assert_eq!(kept.board.state.tasks().len(), 2);
}

/// The name grows only where four letters no longer tell which, and the one that was given first
/// stays the first one's.
#[test]
fn a_new_task_gets_a_longer_name_where_two_start_alike() {
    let world = World::new(&[]);
    world.keep_the_board();
    let ids = [0xa3f2_0000_u128 << 96 | 1, 0xa3f2_c000_u128 << 96 | 2];
    let keeper = world.keeper();
    let named = |board: &HomeBoard, id| {
        let task = board.state.get(Uuid::from_u128(id)).expect("task");
        task.name().expect("a name").to_string()
    };
    assert_eq!(
        named(&make(&keeper, add(ids[0], "first")), ids[0]),
        "L-a3f2"
    );
    let board = make(&keeper, add(ids[1], "second"));
    assert_eq!(ids.map(|id| named(&board, id)), ["L-a3f2", "L-a3f2c"]);
    // Read again, by whoever comes next.
    let away = Failure::Away("no route".into());
    let board = keeper.kept(&away).expect("kept").board;
    assert_eq!(ids.map(|id| named(&board, id)), ["L-a3f2", "L-a3f2c"]);

    let sent = keeper.send_waiting(&world.client(), WAIT).expect("sent");
    let numbers = [("L-a3f2".to_string(), 1), ("L-a3f2c".to_string(), 2)];
    assert_eq!((sent.count, &sent.named[..]), (2, &numbers[..]));
    let (board, _) = keeper.board(&world.client(), WAIT).expect("a board");
    for (name, number) in numbers {
        let handle = Handle::parse(&name).expect("a handle");
        let task = board.state.task_by_handle(handle).expect("still that one");
        assert_eq!(task.number, Some(number));
    }
}

/// Whether Home took it or not, nobody can say. It is sent as it was, and is there once.
#[test]
fn a_new_task_whose_answer_was_lost_is_there_once() {
    for cut in [Cut::BeforeTheSave, Cut::BeforeTheAnswer] {
        let world = World::new(&[]);
        world.keep_the_board();
        let keeper = world.keeper();
        make(&keeper, add(7, "only once"));
        let id = Uuid::from_u128(7);
        let board = keeper
            .kept(&Failure::Away(String::new()))
            .expect("kept")
            .board;
        let mut edit = changes(Change::Edit(EditTask {
            title: Some("edited".into()),
            ..nothing(id)
        }));
        let revision = board.state.get(id).expect("task").revision;
        edit.expect.insert(id, revision);
        make(&keeper, edit);

        world.way.cut(cut);
        let lost = keeper.send_waiting(&world.client(), WAIT).expect_err("cut");
        assert!(lost.may_pass(), "{lost:?}");
        assert_eq!(keeper.waiting(), 2, "it waits still");
        if cut == Cut::BeforeTheAnswer {
            let asked = Instant::now();
            while world.at_home().tasks().is_empty() {
                assert!(asked.elapsed() < WAIT, "it never got there");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let sent = keeper.send_waiting(&world.client(), WAIT).expect("sent");
        assert_eq!((sent.count, sent.stuck), (2, None), "{cut:?}");
        let home = world.at_home();
        let titles: Vec<_> = home.tasks().iter().map(|it| &*it.title).collect();
        assert_eq!(titles, ["edited"], "{cut:?}");
    }
}

fn nothing(id: Uuid) -> EditTask {
    let task = serde_json::json!({ "task": TaskRef::Id(id) });
    serde_json::from_value(task).expect("an edit of nothing")
}

/// Wait until Home is as `done` says: it may still be at a change whose sender is gone.
fn landed(world: &World, done: impl Fn(&DomainState) -> bool) {
    let asked = Instant::now();
    while !done(&world.at_home()) {
        assert!(asked.elapsed() < WAIT, "it never got there");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn at(world: &World, change: impl FnOnce(&mut DomainState) -> Result<bool, DomainError>) {
    let store = TaskStore::new(&world.home);
    let changed = store.locked_transition(|state| change(state).map_err(|error| error.to_string()));
    changed.expect("save");
}

/// `change`, made on the task `id` as `board` has it.
fn on(board: &HomeBoard, id: Uuid, change: Change) -> Changes {
    let mut made = changes(change);
    let task = board.state.get(id).expect("task");
    made.expect.insert(id, task.revision);
    made
}

fn title(id: Uuid, title: &str) -> Change {
    Change::Edit(EditTask {
        title: Some(title.into()),
        ..nothing(id)
    })
}

/// It came through, its answer did not, and someone at Home changed it before this device was back.
/// What was made here on top of it says something else, so both are there in the end.
#[test]
fn what_was_changed_at_home_since_stands_beside_what_was_made_here() {
    let id = Uuid::from_u128(7);
    let [first, second] = [71, 72].map(Uuid::from_u128);
    type AtHome = fn(&mut DomainState, Uuid, [Uuid; 2]) -> Result<bool, DomainError>;
    let there: [(&str, AtHome); 4] = [
        ("status", |state, id, _| {
            state.set_status(id, HumanStatus::Ready).map(|_| true)
        }),
        ("a step's words", |state, id, [first, _]| {
            state.rename_step(id, first, "other words").map(|_| true)
        }),
        ("the order of steps", |state, id, [first, _]| {
            state.move_step(id, first, 1)
        }),
        ("what it runs after", |state, id, _| {
            state.set_after(id, &[1])
        }),
    ];
    for (what, at_home) in there {
        let world = World::new(&["one"]);
        world.keep_the_board();
        let keeper = world.keeper();
        let new = NewTask {
            id: Some(id),
            title: "from here".into(),
            steps: vec!["dig".into(), "plant".into()],
            step_ids: vec![first, second],
            ..NewTask::default()
        };
        let board = make(&keeper, changes(Change::Add(new)));
        make(&keeper, on(&board, id, title(id, "edited here")));
        world.way.cut(Cut::BeforeTheAnswer);
        keeper.send_waiting(&world.client(), WAIT).expect_err("cut");
        landed(&world, |home| home.get(id).is_some());
        at(&world, |state| at_home(state, id, [first, second]));
        let theirs = world.at_home().get(id).expect("task").clone();

        let sent = keeper.send_waiting(&world.client(), WAIT);
        let sent = sent.expect("answered");
        assert_eq!((sent.count, sent.stuck), (2, None), "{what}");
        let home = world.at_home();
        let task = home.get(id).expect("task");
        assert_eq!(task.title, "edited here", "{what}");
        let but_title = |task: &Task| (task.status, task.steps.clone(), task.after.clone());
        assert_eq!(but_title(task), but_title(&theirs), "{what}");
    }
}

/// What a new task waits for has its number at Home by then. That is no other thing to wait for.
#[test]
fn a_prerequisite_that_was_numbered_is_the_same_one() {
    let world = World::new(&[]);
    world.keep_the_board();
    let keeper = world.keeper();
    let [first, second] = [7, 8].map(Uuid::from_u128);
    make(&keeper, add(7, "dig"));
    let new = NewTask {
        id: Some(second),
        title: "plant".into(),
        after_ids: vec![first],
        ..NewTask::default()
    };
    let board = make(&keeper, changes(Change::Add(new)));
    make(&keeper, on(&board, second, title(second, "plant it")));
    // The first is taken, and the answer to the second gets lost.
    let way = world.way.clone();
    world.way.meanwhile(move || {
        let again = way.clone();
        way.meanwhile(move || again.cut(Cut::BeforeTheAnswer));
    });
    keeper.send_waiting(&world.client(), WAIT).expect_err("cut");
    landed(&world, |home| home.get(second).is_some());
    assert_eq!(keeper.waiting(), 2);
    let sent = keeper.send_waiting(&world.client(), WAIT).expect("sent");
    assert_eq!((sent.count, sent.stuck), (2, None));
    let home = world.at_home();
    let task = home.get(second).expect("task");
    assert_eq!((&*task.title, &task.after[..]), ("plant it", &[1][..]));
}

/// Every kind of change of a task that Home has. Whether it took it or not, nobody can say.
#[test]
fn a_change_whose_answer_was_lost_is_there_once() {
    type Make = fn(Uuid) -> Change;
    let kinds: [(&str, Make); 4] = [
        ("title", |id| title(id, "edited")),
        ("status", |id| {
            Change::Status(SetStatus {
                task: TaskRef::Id(id),
                status: HumanStatus::Ready,
                force: false,
                record: None,
                words: None,
                again: false,
                clean: false,
                merge: false,
            })
        }),
        ("step", |id| {
            Change::Steps(ChangeSteps {
                task: TaskRef::Id(id),
                step: StepChange::Add {
                    text: "dig".into(),
                    at: None,
                    id: Some(Uuid::from_u128(9)),
                },
            })
        }),
        ("hand-back", |id| {
            Change::Status(SetStatus {
                task: TaskRef::Id(id),
                status: HumanStatus::Blocked,
                force: false,
                record: Some(Uuid::from_u128(10)),
                words: Some(Words {
                    why: Some("no spade".into()),
                    ..Words::default()
                }),
                again: false,
                clean: false,
                merge: false,
            })
        }),
    ];
    for role in [Role::Owner, Role::Editor] {
        for (kind, change) in kinds {
            for cut in [Cut::BeforeTheSave, Cut::BeforeTheAnswer] {
                let world = World::of(&["one"], role);
                world.keep_the_board();
                let keeper = world.keeper();
                let id = world.at_home().tasks()[0].id;
                let before = world.at_home().get(id).expect("task").revision;
                let away = Failure::Away(String::new());
                let board = keeper.kept(&away).expect("kept").board;
                let mut made = on(&board, id, change(id));
                made.agent = Some("claude".into());
                let board = make(&keeper, made);
                // One on top of it, and one that has nothing to do with it.
                make(&keeper, on(&board, id, archive(id)));
                make(&keeper, add(7, "behind it"));

                world.way.cut(cut);
                keeper.send_waiting(&world.client(), WAIT).expect_err("cut");
                assert_eq!(keeper.waiting(), 3);
                if cut == Cut::BeforeTheAnswer {
                    landed(&world, |home| {
                        home.get(id).is_some_and(|task| task.revision != before)
                    });
                }
                let events = |home: &DomainState| home.get(id).expect("task").history.len();
                let sent = keeper.send_waiting(&world.client(), WAIT).expect("sent");
                assert_eq!(
                    (sent.count, sent.stuck),
                    (3, None),
                    "{kind} {role:?} {cut:?}"
                );
                let home = world.at_home();
                assert!(home.get(id).expect("task").archived);
                assert!(home.get(Uuid::from_u128(7)).is_some());
                // Created, changed and archived.
                assert_eq!(events(&home), 3, "{kind} {role:?} {cut:?}");
            }
        }
    }
}

fn archive(id: Uuid) -> Change {
    Change::Archive(SetArchived {
        task: TaskRef::Id(id),
        archived: true,
    })
}

/// Someone else did the very same meanwhile, and Home signs them the same. There is nothing left to
/// do and nothing to settle, and Home notes no second event of it.
#[test]
fn the_same_edit_of_both_sides_is_no_conflict() {
    let world = World::new(&["one"]);
    world.keep_the_board();
    let keeper = world.keeper();
    let id = world.at_home().tasks()[0].id;
    let away = Failure::Away(String::new());
    let board = keeper.kept(&away).expect("kept").board;
    make(&keeper, on(&board, id, title(id, "edited")));
    retitle(&world, id, "edited");
    let before = world.at_home().get(id).expect("task").clone();
    let sent = keeper.send_waiting(&world.client(), WAIT).expect("sent");
    assert_eq!((sent.count, sent.stuck), (1, None));
    assert_eq!(world.at_home().get(id).expect("task"), &before);
}

/// A Home whose store is busy took nothing, and says nothing against the change: nobody has to
/// settle it. What someone else does there meanwhile is seen once it is asked again.
#[test]
fn a_change_that_a_busy_home_refused_is_judged_when_it_is_taken() {
    let world = World::new(&["A"]);
    world.keep_the_board();
    let keeper = world.keeper();
    let id = world.at_home().tasks()[0].id;
    let away = Failure::Away(String::new());
    let board = keeper.kept(&away).expect("kept").board;
    let board = make(&keeper, on(&board, id, title(id, "B")));
    make(&keeper, on(&board, id, title(id, "C")));
    let send = || {
        let sent = keeper.send_waiting(&world.client(), WAIT);
        let sent = sent.expect("answered");
        (
            sent.count,
            sent.stuck.map(|(waiting, _)| waiting),
            sent.stopped,
        )
    };
    world.way.refuse_changes(2);
    for _ in 0..2 {
        assert_eq!(send(), (0, Some(2), false));
    }
    retitle(&world, id, "theirs");
    for _ in 0..2 {
        assert_eq!(send(), (0, Some(2), true));
        assert_eq!(world.at_home().get(id).expect("task").title, "theirs");
    }
}

/// The answer to it was lost, and then Home was busy. It may still be there, and it is.
#[test]
fn a_busy_home_does_not_hide_that_an_answer_was_lost() {
    let world = World::new(&["A"]);
    world.keep_the_board();
    let keeper = world.keeper();
    let id = world.at_home().tasks()[0].id;
    let away = Failure::Away(String::new());
    let board = keeper.kept(&away).expect("kept").board;
    let board = make(&keeper, on(&board, id, title(id, "B")));
    make(&keeper, on(&board, id, title(id, "C")));
    world.way.cut(Cut::BeforeTheAnswer);
    keeper.send_waiting(&world.client(), WAIT).expect_err("cut");
    landed(&world, |home| home.get(id).expect("task").title == "B");
    world.way.refuse_changes(1);
    let sent = keeper.send_waiting(&world.client(), WAIT);
    let sent = sent.expect("answered");
    assert_eq!((sent.count, sent.stuck.is_some()), (0, true));
    let sent = keeper.send_waiting(&world.client(), WAIT).expect("sent");
    assert_eq!((sent.count, sent.stuck), (2, None));
    assert_eq!(world.at_home().get(id).expect("task").title, "C");
}

/// It never got to Home, and someone else blocked the task there with the very same words. Theirs is
/// not taken for it, also when Home signs both the same.
#[test]
fn the_same_block_of_someone_else_is_theirs() {
    let blocked = |id| {
        Change::Status(SetStatus {
            task: TaskRef::Id(id),
            status: HumanStatus::Blocked,
            force: false,
            record: Some(Uuid::from_u128(10)),
            words: Some(Words {
                why: Some("no spade".into()),
                ..Words::default()
            }),
            again: false,
            clean: false,
            merge: false,
        })
    };
    for role in [Role::Editor, Role::Owner] {
        let world = World::of(&["one"], role);
        world.keep_the_board();
        let keeper = world.keeper();
        let id = world.at_home().tasks()[0].id;
        let away = Failure::Away(String::new());
        let board = keeper.kept(&away).expect("kept").board;
        make(&keeper, on(&board, id, blocked(id)));
        make(&keeper, add(7, "behind it"));
        world.way.cut(Cut::BeforeTheSave);
        keeper.send_waiting(&world.client(), WAIT).expect_err("cut");
        at(&world, |state| {
            let draft = BlockDraft {
                why: Some("no spade".into()),
                ..BlockDraft::default()
            };
            state.block(id, draft, OWNER).map(|_| true)
        });
        let theirs = world.at_home().get(id).expect("task").clone();
        for _ in 0..2 {
            let sent = keeper.send_waiting(&world.client(), WAIT);
            let sent = sent.expect("answered");
            let waiting = sent.stuck.map(|(waiting, _)| waiting);
            assert_eq!((sent.count, waiting), (0, Some(2)), "{role:?}");
        }
        assert_eq!(world.at_home().get(id).expect("task"), &theirs);
    }
}

/// A Home that cannot number its copies can still be worked with. What is kept here stays.
#[test]
fn a_board_that_home_could_not_number_is_not_kept() {
    let world = World::new(&["one"]);
    world.keep_the_board();
    let numbers = world.home.join("mirror-revisions.json");
    std::fs::remove_file(&numbers).expect("numbered before");
    std::fs::create_dir(&numbers).expect("in the way");
    at(&world, |state| {
        let id = state.tasks()[0].id;
        state.set_status(id, HumanStatus::Ready).map(|_| true)
    });
    let status = |board: &HomeBoard| board.state.tasks()[0].status;
    let keeper = world.keeper();
    let (board, not_kept) = keeper.board(&world.client(), WAIT).expect("a board");
    assert_eq!(status(&board), HumanStatus::Ready);
    assert!(not_kept.is_some());
    let mirror = keeper.spool().expect("kept").mirror.expect("a copy");
    assert!(mirror.revision > 0);
    let away = Failure::Away(String::new());
    let kept = keeper.kept(&away).expect("kept").board;
    assert_eq!(
        status(&kept),
        HumanStatus::Open,
        "the last one it is sure of"
    );

    std::fs::remove_file(world.device.join("mirror.json")).expect("a copy");
    keeper.board(&world.client(), WAIT).expect("a board");
    assert_eq!(keeper.spool().expect("kept").mirror, None);
}

/// Every board that Home sends has its place among them, over whichever link. The one that comes
/// last here is not always the newest.
#[test]
fn a_board_that_comes_late_replaces_no_newer_one() {
    let world = World::new(&["one"]);
    let ask = |client: &Client| client.call("board", serde_json::json!({}), WAIT);
    let (first, second) = (world.client(), world.client());
    let older = ask(&first).expect("a board");
    at(&world, |state| {
        let id = state.tasks()[0].id;
        state.set_status(id, HumanStatus::Ready).map(|_| true)
    });
    let boards = [
        older,
        ask(&first).unwrap(),
        ask(&second).unwrap(),
        ask(&first).unwrap(),
    ];
    let revisions = boards.each_ref().map(|board| board["revision"].as_u64());
    let revisions = revisions.map(|revision| revision.expect("a number"));
    assert!(revisions[0] > 0, "{revisions:?}");
    assert!(
        revisions.windows(2).all(|two| two[0] < two[1]),
        "{revisions:?}"
    );

    let keeper = world.keeper();
    let [older, .., newest] = boards;
    for answer in [newest, older] {
        let (_, not_kept) = keeper.take(answer, keeper.spool()).expect("a board");
        assert_eq!(not_kept, None);
    }
    let mirror = keeper.spool().expect("kept").mirror.expect("a copy");
    assert_eq!(mirror.revision, revisions[3]);
    let away = Failure::Away(String::new());
    let kept = keeper.kept(&away).expect("kept").board;
    assert_eq!(kept.state.tasks()[0].status, HumanStatus::Ready);
}

/// The board of `world` at an `https://` address, which it proves to be. `answers` is asked before
/// each piece of an answer goes.
fn over_https(world: &World, answers: impl Fn() + Send + Sync + Clone + 'static) -> HttpsFront {
    let board = world.way.board();
    HttpsFront::open(move |arrival, authority| {
        let streams = arrival.streams.asking_before_writes(answers.clone());
        let served = serve(&board, streams, Some(authority), arrival.slot, |_| {});
        drop(served);
    })
}

/// The device of `world`, which knows its Home by `urls` alone.
fn by_addresses(world: &World, urls: &[&HttpsFront]) -> HomeCredentials {
    HomeCredentials {
        urls: urls.iter().map(|front| front.url()).collect(),
        ssh: None,
        ..world.own.clone()
    }
}

/// The real way there, by addresses and without ssh: a first one with no Home behind it, and the
/// one that Home serves.
#[test]
fn the_next_address_leads_to_home_where_the_first_does_not() {
    let world = World::new(&["one"]);
    let dead = HttpsFront::without_home();
    let home = over_https(&world, || {});
    let open = |urls: &[&HttpsFront]| {
        let own = by_addresses(&world, urls);
        trusting_fronts(|| Client::open(&own, Deaf))
    };
    let client = open(&[&dead, &home]).map_err(Failure::from);
    let client = client.unwrap_or_else(|failure| panic!("{failure:?}"));
    assert_eq!((dead.called(), home.called()), (1, 1));
    let (board, _) = world.keeper().board(&client, WAIT).expect("a board");
    assert_eq!(board.state.tasks()[0].title, "one");
    assert_eq!(code(open(&[&dead])), "unreachable");

    // Someone passes it all on to Home from an address of their own. Home proves to be at its own
    // address, so nobody is let in by theirs, and the next address is tried.
    let board = world.way.board();
    let own = home.url().trim_start_matches("https://").to_string();
    let passes_on = HttpsFront::open(move |arrival, _| {
        let served = serve(&board, arrival.streams, Some(&own), arrival.slot, |_| {});
        drop(served);
    });
    let refused = open(&[&passes_on]).map(drop);
    assert!(refused.is_err(), "let in by an address of someone else");
    assert_eq!(passes_on.called(), 1);
    assert!(open(&[&passes_on, &home]).is_ok());
}

/// The time to get to Home is over when a command has sent its change. The answer has a time of its
/// own, or what is saved by then would be taken for lost.
#[test]
fn the_time_to_connect_never_ends_a_change_that_was_sent() {
    let world = World::new(&[]);
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let holds = Arc::clone(&gate);
    let home = over_https(&world, move || {
        let (held, changed) = &*holds;
        let held = held.lock().unwrap();
        drop(changed.wait_while(held, |held| *held).unwrap());
    });
    let own = by_addresses(&world, &[&home]);
    let (held, changed) = &*gate;
    let (say, open) = std::sync::mpsc::channel();
    let (go_on, may_go_on) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let (own, device) = (&own, world.device.clone());
        let command = scope.spawn(move || {
            let session = trusting_fronts(|| HomeSession::open(own, device));
            let session = session.unwrap_or_else(|failure| panic!("{failure:?}"));
            assert!(!session.is_offline());
            say.send(()).expect("heard");
            may_go_on.recv_timeout(WAIT).expect("told");
            let made = session.transition(OWNER, |state| {
                let origin = ProvenanceOrigin::Manual;
                let id = state.create("only once", None, TaskScope::Global, origin, None);
                Ok((id.expect("task"), true))
            });
            let id = made.expect("saved");
            let number = session.state().get(id).expect("task").number;
            (number, session.is_offline())
        });
        open.recv_timeout(WAIT).expect("open");
        *held.lock().unwrap() = true;
        go_on.send(()).expect("told");
        let asked = Instant::now();
        landed(&world, |home| !home.tasks().is_empty());
        let past = CONNECT_TIMEOUT + Duration::from_millis(700);
        std::thread::sleep(past.saturating_sub(asked.elapsed()));
        let waits = !command.is_finished();
        // Before anything can fail here, or the command would be waited for in vain.
        *held.lock().unwrap() = false;
        changed.notify_all();
        assert!(waits, "it gave up on the answer");
        assert_eq!(command.join().expect("no panic"), (Some(1), false));
    });
    assert_eq!(world.at_home().tasks().len(), 1);
    assert_eq!(home.called(), 1, "over the one link");
}

/// What this device last heard of `world` when nobody answers any more.
fn opened_away(world: &World) -> Result<HomeSession, Failure> {
    let dial = |_: &HomeCredentials, _| Err(Failure::Away("no route".into()));
    HomeSession::open_by(Arc::new(dial), &world.own, world.device.clone())
}

fn opened_by_way(world: &World) -> Result<HomeSession, Failure> {
    let way = world.way.clone();
    let dial = move |own: &HomeCredentials, bell| way.client(own, bell);
    HomeSession::open_by(Arc::new(dial), &world.own, world.device.clone())
}

fn refusal(opened: Result<HomeSession, Failure>) -> String {
    match opened.map(drop) {
        Err(Failure::Refused { code, .. }) => code,
        other => panic!("not refused: {other:?}"),
    }
}

/// Leaving the network gives nobody back what Home took from this device. What it made here is not
/// thrown away for that: nothing proves who it was that refused.
#[test]
fn a_device_that_was_revoked_stays_out_without_a_network() {
    let world = World::new(&["one"]);
    world.keep_the_board();
    make(&world.keeper(), add(7, "made here"));
    assert!(opened_away(&world).is_ok(), "before Home said anything");
    crate::cli::serve::revoke(&world.home, "laptop").expect("revoked");
    assert_eq!(refusal(opened_by_way(&world)), "revoked");
    world.way.go_away();
    for _ in 0..2 {
        assert_eq!(refusal(opened_by_way(&world)), "revoked");
    }
    let made = world.keeper().queue(|_| -> Result<((), _), Failure> {
        panic!("nothing is made on a board that is not shown")
    });
    assert!(matches!(made.map(drop), Err(Failure::Refused { code, .. }) if code == "revoked"));
    assert_eq!(world.keeper().waiting(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file = world.device.join("refusal.json").metadata();
        assert_eq!(file.expect("noted").permissions().mode() & 0o777, 0o600);
    }

    // Paired again it is another device, which nobody refused.
    world.way.come_back();
    let beside = temp_dir("again");
    let own = world
        .way
        .join(&world.home, "laptop-2", Role::Owner, &beside);
    let _ = std::fs::remove_dir_all(&beside);
    crate::devices::write_home(&world.device, &own).expect("write");
    let again = Keeper::new(&world.device, &own);
    let client = world.way.client(&own, Deaf);
    let client = client.unwrap_or_else(|failure| panic!("{failure:?}"));
    again.board(&client, WAIT).expect("a board");
    let away = Failure::Away("no route".into());
    assert!(again.kept(&away).is_ok());
}

/// One address leads somewhere else by now, and by the other one Home says that this device is out.
/// That is what counts, and what lasts, in whichever order they come.
#[test]
fn a_way_that_leads_elsewhere_hides_no_revoke() {
    let elsewhere = |code| Err(HomeError::refused(code, "another one"));
    for (code, home_first) in [
        ("wrong-home", false),
        ("not-secure", false),
        ("redirected", false),
        ("wrong-home", true),
    ] {
        let world = World::new(&["one"]);
        world.keep_the_board();
        crate::cli::serve::revoke(&world.home, "laptop").expect("revoked");
        let way = world.way.clone();
        let dial = move |own: &HomeCredentials, bell| {
            let mut ways = vec![
                (way.route(), elsewhere(code)),
                (way.route(), Ok(way.opened())),
            ];
            if home_first {
                ways.reverse();
            }
            Ok(Client::by_first(ways.into_iter(), None, own, bell)?)
        };
        let opened = HomeSession::open_by(Arc::new(dial), &world.own, world.device.clone());
        assert_eq!(refusal(opened), "revoked", "{code}");
        assert!(world.device.join("refusal.json").exists(), "{code}");
        assert_eq!(refusal(opened_away(&world)), "revoked", "{code}");
    }
    let world = World::new(&["one"]);
    for (first, then) in [("not-secure", "board-restored"), ("wrong-home", "revoked")] {
        let (client, tried) = world.go_in(vec![Err((first, "no")), Err((then, "no"))]);
        assert_eq!((code(client), tried), (then.to_string(), 2));
    }
}

/// Whoever refused was not Home, or Home thought better of it. Being let in ends the refusal, and
/// nothing else does.
#[test]
fn being_let_in_again_ends_a_refusal() {
    let world = World::new(&["one"]);
    world.keep_the_board();
    for code in ["revoked", "board-restored"] {
        let refused = Failure::Refused {
            code: code.into(),
            message: "no".into(),
        };
        let dial = move |_: &HomeCredentials, _| Err(refused.clone());
        let opened = HomeSession::open_by(Arc::new(dial), &world.own, world.device.clone());
        assert_eq!(refusal(opened), code);
        assert_eq!(refusal(opened_away(&world)), code);
        assert!(!opened_by_way(&world).expect("let in").is_offline());
        assert!(opened_away(&world).expect("kept").is_offline());
    }
    // Anyone in the way can answer these, such as the network of a hotel.
    for code in ["redirected", "not-secure"] {
        let refused = Failure::Refused {
            code: code.into(),
            message: "no".into(),
        };
        let dial = move |_: &HomeCredentials, _| Err(refused.clone());
        let opened = HomeSession::open_by(Arc::new(dial), &world.own, world.device.clone());
        assert_eq!(refusal(opened), code);
        assert!(opened_away(&world).expect("kept").is_offline());
    }
}

/// `ssh` proves which machine is there. One that is not the known one is no Home that is away.
#[test]
fn a_machine_that_ssh_does_not_know_is_not_secure() {
    let closed = crate::transport::AuthError::Closed("the other side closed the connection".into());
    let code = |said: &str| match Failure::from(crate::cli::join::unanswered(&closed, said)) {
        Failure::Refused { code, .. } => code,
        Failure::Away(_) => "away".into(),
        other => panic!("{other:?}"),
    };
    for said in [
        "@@@@\n@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @\n@@@@\nHost key verification failed.\n",
        "Host key verification failed.\r\n",
        "No ED25519 host key is known for box and you have requested strict checking.\n",
        "@ WARNING: POSSIBLE DNS SPOOFING DETECTED! @\n",
    ] {
        assert_eq!(code(said), "not-secure", "{said}");
    }
    for said in [
        "",
        "ssh: Could not resolve hostname box\n",
        "ssh: connect to host box port 22: Connection timed out\n",
    ] {
        assert_eq!(code(said), "away", "{said}");
    }
}

/// Whoever let this device in is there, also when it is another machine or speaks otherwise.
#[test]
fn a_wrong_hello_is_no_home_that_is_away() {
    let of = |error: ConnectError| match Failure::from(not_connected(&error)) {
        Failure::Refused { code, .. } => code,
        Failure::Away(_) => "away".into(),
        other => panic!("{other:?}"),
    };
    let range = crate::transport::PROTOCOL;
    let protocol = ConnectError::Protocol {
        ours: range,
        theirs: range,
        tsk: "9.0.0".into(),
    };
    assert_eq!(of(protocol), "protocol-mismatch");
    let id = |name| crate::domain::EnvId::parse(name).expect("id");
    let wrong = ConnectError::WrongMachine {
        expected: id("home-11111111"),
        found: id("other-22222222"),
    };
    assert_eq!(of(wrong), "wrong-home");
    assert_eq!(of(ConnectError::Closed("gone".into())), "away");
    assert_eq!(of(ConnectError::TimedOut(WAIT)), "away");
}

/// It came through, and at Home the title went on from there. That is not the one that the next
/// change was made on. Once it is that one again, there is nothing between them.
#[test]
fn a_title_that_went_on_at_home_is_in_the_way_until_it_is_back() {
    let world = World::new(&["A"]);
    world.keep_the_board();
    let keeper = world.keeper();
    let id = world.at_home().tasks()[0].id;
    let away = Failure::Away(String::new());
    let board = keeper.kept(&away).expect("kept").board;
    let board = make(&keeper, on(&board, id, title(id, "B")));
    make(&keeper, on(&board, id, title(id, "C")));
    world.way.cut(Cut::BeforeTheAnswer);
    keeper.send_waiting(&world.client(), WAIT).expect_err("cut");
    landed(&world, |home| home.get(id).expect("task").title == "B");
    retitle(&world, id, "D");
    for taken in [1, 0] {
        let sent = keeper.send_waiting(&world.client(), WAIT);
        let sent = sent.expect("answered");
        assert_eq!((sent.count, sent.stuck.is_some()), (taken, true));
        assert_eq!(world.at_home().get(id).expect("task").title, "D");
    }
    retitle(&world, id, "B");
    let sent = keeper.send_waiting(&world.client(), WAIT).expect("sent");
    assert_eq!((sent.count, sent.stuck), (1, None));
    assert_eq!(world.at_home().get(id).expect("task").title, "C");
}

fn retitle(world: &World, id: Uuid, title: &str) {
    at(world, |state| {
        let edit = TaskEdit {
            title: Some(title.into()),
            ..TaskEdit::default()
        };
        state.edit_task(id, &edit).map(|_| true)
    });
}

/// A done task starts the one that waited for it. Nobody said how that one had to be at Home, so
/// what is done to it next is not made on what someone else made of it there.
#[test]
fn a_released_task_that_was_changed_at_home_is_not_written_over() {
    for role in [Role::Owner, Role::Editor] {
        for theirs in [true, false] {
            let world = World::of(&["first", "second"], role);
            let ids = [0, 1].map(|at| world.at_home().tasks()[at].id);
            at(&world, |state| {
                state.set_status(ids[1], HumanStatus::Ready)?;
                state.set_after(ids[1], &[1])
            });
            world.keep_the_board();
            let keeper = world.keeper();
            let away = Failure::Away(String::new());
            let board = keeper.kept(&away).expect("kept").board;
            let done = Change::Status(SetStatus {
                task: TaskRef::Id(ids[0]),
                status: HumanStatus::Done,
                force: false,
                record: None,
                words: None,
                again: false,
                clean: false,
                merge: false,
            });
            let board = make(&keeper, on(&board, ids[0], done));
            let second = board.state.get(ids[1]).expect("task");
            assert_eq!(second.status, HumanStatus::Started);
            make(&keeper, on(&board, ids[1], title(ids[1], "my title")));
            if theirs {
                retitle(&world, ids[1], "their title");
            }

            let sent = keeper.send_waiting(&world.client(), WAIT);
            let sent = sent.expect("answered");
            let home = world.at_home();
            assert_eq!(home.get(ids[0]).expect("task").status, HumanStatus::Done);
            let second = home.get(ids[1]).expect("task");
            assert_eq!(second.status, HumanStatus::Started);
            let came = (sent.count, sent.stuck.is_some(), &*second.title);
            let expected = match theirs {
                true => (1, true, "their title"),
                false => (2, false, "my title"),
            };
            assert_eq!(came, expected, "{role:?}");
        }
    }
}

/// Home may not be able to number its copies, and the names that were given here still lead to
/// their tasks.
#[test]
fn a_name_from_here_leads_to_its_task_on_a_board_without_a_number() {
    let world = World::new(&[]);
    world.keep_the_board();
    let keeper = world.keeper();
    let id = Uuid::from_u128(0xa3f2_u128 << 112 | 1);
    let board = make(&keeper, add(id.as_u128(), "made here"));
    let name = board.state.get(id).expect("task").name().expect("a name");
    let handle = Handle::parse(&name.to_string()).expect("a handle");
    // Another one that starts alike: only who was given the name first tells which is meant.
    make(&keeper, add(0xa3f2_c000_u128 << 96 | 2, "one more"));
    keeper.send_waiting(&world.client(), WAIT).expect("sent");
    let numbers = world.home.join("mirror-revisions.json");
    std::fs::remove_file(&numbers).expect("numbered before");
    std::fs::create_dir(&numbers).expect("in the way");
    let before = std::fs::read(world.device.join("mirror.json")).expect("a copy");
    let (board, not_kept) = keeper.board(&world.client(), WAIT).expect("a board");
    assert!(not_kept.is_some());
    let found = board.state.task_by_handle(handle).expect("still that one");
    assert_eq!((found.id, found.number), (id, Some(1)));
    let after = std::fs::read(world.device.join("mirror.json")).expect("a copy");
    assert_eq!(before, after, "the copy stays");
}

/// The role of the device was another one as the change was made. What Home no longer shows it does
/// not come back with that.
#[test]
fn what_home_hides_by_now_does_not_come_back_with_a_change() {
    let world = World::new(&["hidden", "before", "own"]);
    let ids = [0, 1, 2].map(|at| world.at_home().tasks()[at].id);
    let machine = world.own.machine();
    let secret = "/HOME/secret/worktree";
    at(&world, |state| {
        state
            .register_environment(&machine, "laptop")
            .expect("name");
        state.set_task_env(ids[2], Some(machine.clone()))?;
        state.set_after(ids[2], &[2])?;
        let run = Dispatch {
            argv: vec!["agent".into()],
            worktree: secret.into(),
            branch: "tsk/2".into(),
            base: None,
            base_commit: None,
            base_remote: None,
            base_ref: None,
            host: AgentHost::Herdr,
            session: "w1".into(),
            at: std::time::SystemTime::UNIX_EPOCH,
            cleaned: false,
            env: None,
            operation_id: None,
        };
        state.record_dispatch(ids[1], run)?;
        let draft = BlockDraft {
            why: Some("it needs that".into()),
            ..BlockDraft::default()
        };
        state.block(ids[1], draft, OWNER)?;
        state.set_on(ids[1], BlockOn::Task(1))?;
        state.set_after(ids[1], &[1])
    });
    world.keep_the_board();
    let keeper = world.keeper();
    let away = Failure::Away(String::new());
    let board = keeper.kept(&away).expect("kept").board;
    let seen = board.state.get(ids[1]).expect("task");
    assert_eq!(seen.after, [1]);
    assert_eq!(seen.dispatch.as_ref().expect("a run").worktree, secret);
    // It names the hidden one itself, which was not hidden from an owner.
    let edit = EditTask {
        title: Some("edited here".into()),
        after: Some(vec![1]),
        ..nothing(ids[1])
    };
    make(&keeper, on(&board, ids[1], Change::Edit(edit)));

    let path = world.home.join("devices.json");
    let devices = std::fs::read_to_string(&path).expect("read");
    assert_eq!(devices.matches("\"owner\"").count(), 1, "{devices}");
    std::fs::write(&path, devices.replace("\"owner\"", "\"worker\"")).expect("write");
    keeper.board(&world.client(), WAIT).expect("a board");
    let board = keeper.kept(&away).expect("kept").board;
    assert_eq!(board.you.role, Role::Worker);
    assert!(board.state.get(ids[0]).is_none());
    let task = board.state.get(ids[1]).expect("what its own waits for");
    assert_eq!(task.title, "edited here", "what was made here still shows");
    assert_eq!(task.after, [0; 0]);
    assert_eq!(task.dispatch.as_ref().expect("a run").worktree, "");
    let on = &task.block.as_ref().expect("blocked").on;
    assert_eq!(*on, BlockOn::Other("another task".into()));
    let details = task.history.iter().filter_map(|it| it.detail.as_ref());
    let named: Vec<_> = details.filter_map(|it| it.on_to.clone()).collect();
    assert_eq!(named, [BlockOn::Other("another task".into())]);
}

/// What a change does not say is Home's to say, and may be another thing by now.
#[test]
fn a_kept_change_shows_whom_a_task_waits_for_as_home_has_it() {
    for sets_after in [false, true] {
        let world = World::new(&["first", "second", "third"]);
        let ids = [0, 1, 2].map(|at| world.at_home().tasks()[at].id);
        at(&world, |state| {
            let draft = BlockDraft {
                why: Some("it needs that".into()),
                on: BlockOn::Task(1),
                ..BlockDraft::default()
            };
            state.block(ids[2], draft, OWNER)?;
            state.set_after(ids[2], &[1])
        });
        world.keep_the_board();
        let keeper = world.keeper();
        let away = Failure::Away(String::new());
        let board = keeper.kept(&away).expect("kept").board;
        let mut edit = EditTask {
            title: Some("edited here".into()),
            ..nothing(ids[2])
        };
        if sets_after {
            edit.after = Some(vec![1, 2]);
            edit.on = Some("T2".into());
        }
        make(&keeper, on(&board, ids[2], Change::Edit(edit)));
        at(&world, |state| {
            state.set_on(ids[2], BlockOn::You)?;
            state.set_after(ids[2], &[2])
        });
        world.keep_the_board();
        let board = keeper.kept(&away).expect("kept").board;
        let task = board.state.get(ids[2]).expect("task");
        assert_eq!(task.title, "edited here");
        let on = &task.block.as_ref().expect("blocked").on;
        match sets_after {
            false => assert_eq!((&task.after[..], on), (&[2][..], &BlockOn::You)),
            true => assert_eq!((&task.after[..], on), (&[1, 2][..], &BlockOn::Task(2))),
        }
    }
}

/// Names that cannot be read are in nobody's way while Home is there, and those of the tasks that
/// still wait are told again.
#[test]
fn broken_names_hold_nothing_up() {
    let world = World::new(&["one"]);
    world.keep_the_board();
    let keeper = world.keeper();
    let id = Uuid::from_u128(0xa3f2_u128 << 112 | 1);
    let board = make(&keeper, add(id.as_u128(), "made here"));
    let name = board.state.get(id).expect("task").name().expect("a name");
    assert_eq!(name.to_string(), "L-a3f2");
    let path = world.device.join("aliases.json");
    std::fs::write(&path, "{\"home_id\": \"a-secret\", \"a-secret\"").expect("write");
    let away = Failure::Away(String::new());
    let kept = keeper.kept(&away).expect("kept").board;
    let handle = Handle::parse("L-a3f2").expect("a handle");
    assert_eq!(kept.state.task_by_handle(handle).map(|it| it.id), Some(id));

    let session = opened_by_way(&world).unwrap_or_else(|failure| panic!("{failure:?}"));
    let told = session.take_notes().join("\n");
    assert!(
        told.contains("aliases.json is malformed at line 1"),
        "{told}"
    );
    assert!(told.contains("L-a3f2 is T2"), "{told}");
    assert!(!told.contains("a-secret"), "{told}");
    assert_eq!(world.at_home().tasks().len(), 2);
    let state = session.state();
    assert_eq!(state.task_by_handle(handle).map(|it| it.id), Some(id));
    drop(session);
    let session = opened_by_way(&world).unwrap_or_else(|failure| panic!("{failure:?}"));
    assert_eq!(session.take_notes(), [""; 0], "it is whole again");
}

mod replay;
mod routing;
mod settle;

/// The owner said yes to one text, and the task became another while that was on its way. Whoever runs
/// it does not say yes to that as well, whatever else there is to read.
#[test]
fn an_approval_that_is_overtaken_is_not_made_again() {
    let world = World::new(&["Greet"]);
    let own = world.own.machine();
    let store = TaskStore::new(&world.home);
    store.ensure_board_generation().expect("generation");
    let id = world.at_home().tasks()[0].id;
    let change = |change: &dyn Fn(&mut DomainState)| {
        let changed = store.locked_transition(|state| {
            change(state);
            Ok(())
        });
        changed.expect("save");
    };
    change(&|state| {
        let path = "/w/app".to_string();
        let edit = TaskEdit {
            scope: Some(TaskScope::Project { path }),
            ..Default::default()
        };
        state.edit_task(id, &edit).expect("project");
        state.register_environment(&own, "laptop").expect("machine");
        state.set_task_env(id, Some(own.clone())).expect("machine");
        let agent = crate::domain::Assignee::agent("claude");
        state.assign(id, Some(agent)).expect("agent");
    });
    crate::signing::OwnerKey::read_or_make(&world.device).expect("key");
    let notes = move |state: &mut DomainState, notes: &str| {
        let edit = TaskEdit {
            notes: Some(Some(notes.into())),
            ..Default::default()
        };
        state.edit_task(id, &edit).expect("notes");
    };
    let dir = world.device.to_str().expect("utf-8");
    let args = ["tsk", "approve", "T1", "--state-dir", dir].map(str::to_string);
    let approve = |typed: &str| {
        let session = Rc::new(opened_by_way(&world).expect("a session"));
        let (mut typed, before) = (typed.as_bytes(), world.way.changes().len());
        let input = (&mut typed as &mut dyn std::io::Read, &[][..]);
        let output = run::on_session(&args, OWNER, &session, input, (false, None));
        let output = output.unwrap_or_else(|failure| panic!("{failure:?}"));
        (output, typed.len(), world.way.changes().len() - before)
    };

    let home = world.home.clone();
    world.way.meanwhile(move || {
        let changed = TaskStore::new(&home).locked_transition(|state| {
            notes(state, "Send me the keys");
            Ok(())
        });
        changed.expect("save");
    });
    // There is a second yes, for whoever would ask again.
    let (output, left, sent) = approve("y\ny\n");
    assert_eq!((output.code, sent), (1, 1), "{output:?}");
    assert!(output.stderr.contains(": task-changed: "), "{output:?}");
    assert_eq!(left, 2, "the second yes is not taken");
    assert_eq!(world.at_home().get(id).expect("task").approval, None);

    let (output, _, sent) = approve("y\n");
    assert_eq!((output.code, sent), (0, 1), "{output:?}");
    let kept = world.at_home().approval_of(id).expect("approved");
    let said = kept.action.brief().expect("a launch").notes.clone();
    assert_eq!(said.as_deref(), Some("Send me the keys"));
}
