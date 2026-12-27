//! The second credential of a device, with which it runs agents and does nothing else.

use uuid::Uuid;

use super::*;
use crate::device::Secret;
use crate::runner::RunnerDoor;

/// What comes of a token that Home does not know for a claim.
const NOT_THAT_TOKEN: &str = "not that token";

/// `laptop`, an editor's device that also runs agents.
struct Rig {
    home: Dir,
    board: Arc<Board>,
    laptop: Dir,
    token: Secret,
}

impl Rig {
    fn new() -> Self {
        let (home, laptop) = (Dir::new(), Dir::new());
        let board = Board::open(&home.0, quiet()).expect("board");
        let code = home.pair("laptop", Role::Editor);
        joins(&laptop, &board, URL, false, &code.shown()).expect("joined");
        let mut rig = Self {
            home,
            board,
            laptop,
            token: Secret::new([0; 32]),
        };
        rig.token = rig.pair();
        rig
    }

    /// Give the laptop a token to run agents with, the way `tsk runner enroll` gets it.
    fn pair(&self) -> Secret {
        let code = pair_runner(&self.home.0, "laptop", true).expect("code");
        assert!(code.runner);
        let secret = code.code.secret().expect("secret");
        let (streams, _) = arrive(&self.board);
        let paired = prove(streams, Claim::Pairing, secret, Some(AT), WAIT);
        let (_, _, welcome) = paired
            .map_err(|error| format!("{error:?}"))
            .expect("paired");
        assert!(welcome.runner);
        welcome.token.expect("a token")
    }

    fn own(&self) -> crate::devices::HomeCredentials {
        read_home(&self.laptop.0).expect("read").expect("paired")
    }

    fn claims(&self, runner: bool) -> Claim {
        let own = self.own();
        let (id, home) = (
            own.device_id,
            Home {
                id: own.home_id,
                generation: own.board_generation,
            },
        );
        match runner {
            true => Claim::Runner { id, home },
            false => Claim::Device { id, home },
        }
    }

    /// Go in as `claim` with `token`. The connection, or the code of the refusal.
    fn goes_in(&self, claim: Claim, token: Secret) -> Result<Connection, String> {
        let (streams, _) = arrive(&self.board);
        let (streams, home, _) =
            prove(streams, claim, token, Some(AT), WAIT).map_err(|error| match error {
                AuthError::Refused(error) => error.code,
                // It is asked first, and proves that it knows the token meant for this claim.
                AuthError::HomeNotProven => NOT_THAT_TOKEN.into(),
                error => panic!("{error:?}"),
            })?;
        let machine = EnvId::of_device(self.own().device_id);
        let hello = Hello::new(machine, &["launch"]);
        Ok(connect(streams, &hello, Some(&home.id), RefuseAll, WAIT).expect("hello"))
    }

    fn runs(&self) -> Result<Connection, String> {
        self.goes_in(self.claims(true), self.token.clone())
    }

    /// The connection whose door is open.
    fn link(&self, device: Uuid) -> Option<u64> {
        let door = RunnerDoor::read(&self.home.0, device).expect("read");
        door.map(|door| door.link)
    }
}

/// Whoever got hold of one token has no way in with it as the other.
#[test]
fn neither_token_is_good_for_what_the_other_does() {
    let rig = Rig::new();
    let board_token = rig.own().token;
    assert_ne!(board_token, rig.token);
    let as_runner = rig.goes_in(rig.claims(true), board_token.clone());
    let as_device = rig.goes_in(rig.claims(false), rig.token.clone());
    for refused in [as_runner, as_device] {
        assert_eq!(refused.err().as_deref(), Some(NOT_THAT_TOKEN));
    }
    let link = rig.goes_in(rig.claims(false), board_token).expect("in");
    link.call("board", Value::Null, WAIT).expect("the board");

    // One that runs agents asks for nothing.
    let runner = rig.runs().expect("in");
    for method in ["board", "change", "ping"] {
        match runner.call(method, Value::Null, WAIT) {
            Err(CallError::Refused(error)) => assert_eq!(error.code, "unknown-method"),
            other => panic!("{method}: {other:?}"),
        }
    }
}

#[test]
fn a_runner_that_comes_back_ends_its_earlier_connection() {
    let rig = Rig::new();
    let device = rig.own().device_id;
    let first = rig.runs().expect("in");
    eventually("the first door", || rig.link(device).is_some());
    let before = rig.link(device);
    let second = rig.runs().expect("in");
    assert!(first.ended_within(WAIT).is_some(), "fenced off");
    eventually("the second door", || rig.link(device) > before);
    assert!(second.ended_within(Duration::from_millis(500)).is_none());
    drop(second);
    eventually("nobody is there", || rig.link(device).is_none());
}

#[test]
fn a_device_that_runs_agents_no_more_still_has_the_board() {
    let mut rig = Rig::new();
    let runner = rig.runs().expect("in");
    let board_token = rig.own().token;
    let link = rig.goes_in(rig.claims(false), board_token).expect("in");
    // A new code ends the token before it.
    let new = rig.pair();
    let old = std::mem::replace(&mut rig.token, new);
    assert!(runner.ended_within(WAIT).is_some());
    let refused = rig.goes_in(rig.claims(true), old);
    assert_eq!(refused.err().as_deref(), Some(NOT_THAT_TOKEN));

    revoke_runner(&rig.home.0, "laptop").expect("ended");
    let refused = rig.runs();
    assert_eq!(refused.err().as_deref(), Some("no-runner"));
    let again = revoke_runner(&rig.home.0, "laptop");
    assert_eq!(code_of(again), "unknown-device");
    assert_eq!(link.call("ping", Value::Null, WAIT), Ok(Value::Null));
}
