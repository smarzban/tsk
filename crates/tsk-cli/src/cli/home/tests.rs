//! Which way leads to Home, what a device does when none does, and what it keeps for that.

use std::cell::Cell;
use std::path::PathBuf;
use std::time::Instant;

use uuid::Uuid;

use super::offline::Keeper;
use super::testing::{route, temp_dir, Cut, TestHome};
use super::*;
use crate::cli::serve::rpc::change::{Change, EditTask, NewTask, TaskRef};
use crate::device::Role;
use crate::domain::{DomainState, Handle, HumanStatus, ProvenanceOrigin, TaskScope};
use crate::store::TaskStore;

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
        let (home, device) = (temp_dir("home"), temp_dir("laptop"));
        let mut state = DomainState::new();
        for title in titles {
            let origin = ProvenanceOrigin::Manual;
            let made = state.create(*title, None, TaskScope::Global, origin, None);
            made.expect("task");
        }
        TaskStore::new(&home).save(&state).expect("save");
        let way = TestHome::open(&home);
        let own = way.join(&home, "laptop", Role::Owner, &device);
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

/// The real way there. However many addresses there are, they have one short time between them, and
/// the board that is kept is there after that.
#[test]
fn addresses_that_lead_nowhere_share_their_time() {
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
    let asked = Instant::now();
    let session = HomeSession::open(&own, world.device.clone());
    let took = asked.elapsed();
    let session = session.unwrap_or_else(|failure| panic!("{failure:?}"));
    assert!(session.is_offline());
    assert_eq!(session.state().tasks().len(), 1);
    assert_eq!(CONNECT_TIMEOUT, Duration::from_secs(3));
    assert!(took < CONNECT_TIMEOUT + Duration::from_secs(2), "{took:?}");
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

/// It came through, its answer did not, and someone at Home changed it before this device was back.
/// What was made here on the task as it was does not go over that.
#[test]
fn what_was_changed_at_home_since_is_not_written_over() {
    let world = World::new(&[]);
    world.keep_the_board();
    let keeper = world.keeper();
    let id = Uuid::from_u128(7);
    let board = make(&keeper, add(7, "from here"));
    let mut edit = changes(Change::Edit(EditTask {
        title: Some("edited here".into()),
        ..nothing(id)
    }));
    edit.expect
        .insert(id, board.state.get(id).expect("task").revision);
    make(&keeper, edit);
    world.way.cut(Cut::BeforeTheAnswer);
    keeper.send_waiting(&world.client(), WAIT).expect_err("cut");
    let asked = Instant::now();
    let store = TaskStore::new(&world.home);
    while store.load().expect("load").tasks().is_empty() {
        assert!(asked.elapsed() < WAIT, "it never got there");
        std::thread::sleep(Duration::from_millis(5));
    }
    let changed = store.locked_transition(|state| {
        let edited = state.set_status(id, HumanStatus::Ready);
        edited.map_err(|error| error.to_string())
    });
    changed.expect("save");

    let sent = keeper
        .send_waiting(&world.client(), WAIT)
        .expect("answered");
    assert_eq!(sent.count, 1, "the task is there");
    assert!(sent.stuck.is_some_and(|(waiting, _)| waiting == 1));
    let there = world.at_home();
    assert_eq!(there.get(id).expect("task").title, "from here");
}

/// Everything that is kept is for this user alone, and nothing of it is a store.
#[cfg(unix)]
#[test]
fn what_is_kept_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let world = World::new(&["one"]);
    world.keep_the_board();
    make(&world.keeper(), add(7, "made here"));
    let mode = |name: &str| {
        let file = world.device.join(name).metadata();
        file.expect(name).permissions().mode() & 0o777
    };
    for name in ["mirror.json", "outbox.jsonl", "aliases.json"] {
        assert_eq!(mode(name), 0o600, "{name}");
    }
    assert!(!world.device.join("tsk.json").exists());
}
