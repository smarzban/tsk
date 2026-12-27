//! Which way leads to Home, what a device does when none does, and what it keeps for that.

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use uuid::Uuid;

use super::offline::Keeper;
use super::testing::{route, temp_dir, Cut, TestHome};
use super::*;
use crate::cli::serve::link::serve;
use crate::cli::serve::rpc::change::{
    Change, ChangeSteps, EditTask, NewTask, SetArchived, SetStatus, StepChange, TaskRef, Words,
};
use crate::device::Role;
use crate::domain::{
    BlockDraft, DomainError, DomainState, Handle, HumanStatus, ProvenanceOrigin, TaskEdit,
    TaskScope, OWNER,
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
                route(),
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
/// What was made here on the task as it was does not go over that, whatever they changed.
#[test]
fn what_was_changed_at_home_since_is_not_written_over() {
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

        let sent = keeper.send_waiting(&world.client(), WAIT);
        let sent = sent.expect("answered");
        assert_eq!(sent.count, 1, "{what}: the task is there");
        let waiting = sent.stuck.map(|(waiting, _)| waiting);
        assert_eq!(waiting, Some(1), "{what}");
        assert_eq!(world.at_home().get(id).expect("task").title, "from here");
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

/// Home signs two devices of the owner's the same. One that Home took nothing of knows that.
#[test]
fn a_change_that_home_refused_is_never_found_there_later() {
    let world = World::new(&["one"]);
    world.keep_the_board();
    let keeper = world.keeper();
    let id = world.at_home().tasks()[0].id;
    let away = Failure::Away(String::new());
    let board = keeper.kept(&away).expect("kept").board;
    make(&keeper, on(&board, id, title(id, "edited")));
    at(&world, |state| {
        let edit = TaskEdit {
            title: Some("edited".into()),
            ..TaskEdit::default()
        };
        state.edit_task(id, &edit).map(|_| true)
    });
    for _ in 0..3 {
        let sent = keeper.send_waiting(&world.client(), WAIT);
        let sent = sent.expect("answered");
        assert_eq!((sent.count, sent.stuck.is_some()), (0, true));
    }
}

/// It never got to Home, and someone else did the very same there. Theirs is not taken for it, nor
/// is one of another device that Home signs the same.
#[test]
fn the_same_change_of_someone_else_is_theirs() {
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
    type Make = fn(Uuid) -> Change;
    let cases: [(Role, Make); 2] = [
        (Role::Editor, |id| title(id, "edited")),
        (Role::Owner, blocked),
    ];
    for (role, change) in cases {
        let world = World::of(&["one"], role);
        world.keep_the_board();
        let keeper = world.keeper();
        let id = world.at_home().tasks()[0].id;
        let away = Failure::Away(String::new());
        let board = keeper.kept(&away).expect("kept").board;
        make(&keeper, on(&board, id, change(id)));
        make(&keeper, add(7, "behind it"));
        world.way.cut(Cut::BeforeTheSave);
        keeper.send_waiting(&world.client(), WAIT).expect_err("cut");
        at(&world, |state| match role {
            Role::Owner => {
                let draft = BlockDraft {
                    why: Some("no spade".into()),
                    ..BlockDraft::default()
                };
                state.block(id, draft, OWNER).map(|_| true)
            }
            _ => {
                let edit = TaskEdit {
                    title: Some("edited".into()),
                    ..TaskEdit::default()
                };
                state.edit_task(id, &edit).map(|_| true)
            }
        });
        for _ in 0..2 {
            let sent = keeper.send_waiting(&world.client(), WAIT);
            let sent = sent.expect("answered");
            let waiting = sent.stuck.map(|(waiting, _)| waiting);
            assert_eq!((sent.count, waiting), (0, Some(2)), "{role:?}");
        }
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

/// The time to get to Home is over when a change was sent. Its answer has a time of its own, or
/// what is saved by then would be taken for lost.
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
    let client = trusting_fronts(|| Client::open(&own, Deaf)).map_err(Failure::from);
    let client = client.unwrap_or_else(|failure| panic!("{failure:?}"));
    let (held, changed) = &*gate;
    *held.lock().unwrap() = true;
    let asked = Instant::now();
    let answer = std::thread::scope(|scope| {
        let answer = scope.spawn(|| client.change(&add(7, "only once"), WAIT));
        landed(&world, |home| !home.tasks().is_empty());
        let past = CONNECT_TIMEOUT + Duration::from_millis(500);
        std::thread::sleep(past.saturating_sub(asked.elapsed()));
        assert!(!answer.is_finished(), "it still waits");
        *held.lock().unwrap() = false;
        changed.notify_all();
        answer.join().expect("no panic")
    });
    let done = answer.unwrap_or_else(|failure| panic!("{failure:?}"));
    assert_eq!(done.tasks[0].number, Some(1));
    assert_eq!(world.at_home().tasks().len(), 1);
    assert_eq!(home.called(), 1, "over the one link");
}
