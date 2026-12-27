//! The way from a board on Home to a runner that is connected there.
//!
//! The runner is at the other end of a link that some `tsk serve` holds. That process opens a
//! [`Door`] on loopback for as long as the link lasts, and every other process of the owner's goes
//! through it ([`RunnerDoors`]). A port on loopback proves nothing, so both sides prove that they
//! know the secret in the door's file, which only the owner can read. What goes through is passed on
//! as it is: the runner decides on it by itself.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use uuid::Uuid;

use tsk_domain::device::{Role, Secret};

use crate::devices::{Device, Devices};
use crate::domain::EnvId;
use crate::runner::RunnerDoor;
use crate::transport::{
    admit, connect, new_token, prove, CallError, Claim, Connection, Door, ExchangeGate, Handler,
    Hello, Home, Peer, RefuseAll, RpcError, Streams, Welcome, AUTH_TIMEOUT,
};

use super::link::{Connector, LinkError, Linked};
use super::remote::LONGEST;
use super::{ExecutionRouter, OwnerApprovals, METHODS};

/// Loopback answers at once or not at all.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// How soon everyone who came through notices that the runner is gone.
const LOOK_EVERY: Duration = Duration::from_millis(200);

/// How many may be on their way in or inside at once: the owner's own processes.
const MAX_INSIDE: usize = 32;

/// The machines that a board on Home works with. `is_owner` says that whoever gives the commands is
/// the owner in person, for whom the key that is here signs.
pub fn home_router(state_dir: &Path, is_owner: bool) -> ExecutionRouter {
    ExecutionRouter::through(
        RunnerDoors::new(state_dir),
        OwnerApprovals::new(state_dir, is_owner),
    )
}

/// What both sides of a door bind their proof to: the runner, and which of its connections.
fn behind(device: Uuid, link: u64) -> Home {
    Home {
        id: EnvId::of_device(device),
        generation: Uuid::from_u128(link.into()),
    }
}

fn authority(port: u16) -> String {
    format!("127.0.0.1:{port}")
}

/// Goes through the doors that are open in a state directory.
#[derive(Debug, Clone)]
pub struct RunnerDoors {
    state_dir: PathBuf,
}

impl RunnerDoors {
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
        }
    }

    fn runner(&self, env: &EnvId) -> Result<Device, LinkError> {
        let not_set_up = |why: String| Err(LinkError::NotSetUp(why));
        let known = match env.device() {
            Some(id) => Devices::new(&self.state_dir)
                .get(id)
                .map_err(|error| LinkError::NotSetUp(error.to_string()))?,
            None => None,
        };
        let Some(device) = known.filter(|device| device.revoked.is_none()) else {
            return not_set_up(format!("{env} is no device that is paired with this board"));
        };
        if !device.runner {
            let name = &device.name;
            return not_set_up(format!(
                "{name} runs no agents for this board; tsk serve pair --name {name} --runner lets it"
            ));
        }
        Ok(device)
    }
}

impl Connector for RunnerDoors {
    fn connect(&self, env: &EnvId) -> Result<Linked, LinkError> {
        let device = self.runner(env)?;
        let name = device.name;
        let away = |why: &dyn std::fmt::Display| LinkError::Unreachable(format!("{name}: {why}"));
        let not_connected = "it is not connected as a runner; tsk runner start there connects it";
        let door = RunnerDoor::read(&self.state_dir, device.id).map_err(|error| away(&error))?;
        // One that was left behind by a server that was killed leads nowhere.
        let door = door.ok_or_else(|| away(&not_connected))?;
        let at = SocketAddr::from((Ipv4Addr::LOCALHOST, door.port));
        let socket = TcpStream::connect_timeout(&at, CONNECT_TIMEOUT);
        let socket = socket.map_err(|_| away(&not_connected))?;
        let claim = Claim::Device {
            id: device.id,
            home: behind(device.id, door.link),
        };
        let at = authority(door.port);
        let streams = Streams::tcp(socket);
        let proven = prove(streams, claim, door.secret, Some(&at), AUTH_TIMEOUT);
        let (streams, _, _) = proven.map_err(|_| away(&not_connected))?;
        // It says nothing about this side that anyone goes by.
        let hello = Hello::new(env.clone(), &[]);
        let connection = connect(streams, &hello, Some(env), RefuseAll, HELLO_TIMEOUT);
        Ok(Linked {
            connection: connection.map_err(|error| away(&error))?,
            link: door.link,
            name,
        })
    }
}

/// Hold a door open to `runner`, the connection `link` of `device`, for as long as `stays` says so
/// and the runner is there. False when a later connection of it has one already.
pub fn hold_door(
    state_dir: &Path,
    device: &Welcome,
    link: u64,
    runner: Connection,
    stays: impl Fn() -> bool,
) -> io::Result<bool> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    let (secret, digest) = new_token().map_err(io::Error::other)?;
    let door = RunnerDoor {
        version: RunnerDoor::VERSION,
        link,
        port,
        secret,
    };
    if !door.open(state_dir, device.device)? {
        runner.peer().close();
        return Ok(false);
    }
    let hall = Arc::new(Hall {
        device: device.clone(),
        link,
        digest,
        runner,
        inside: AtomicUsize::new(0),
    });
    let accepting = {
        let hall = Arc::clone(&hall);
        thread::Builder::new()
            .name("tsk-runner-door".into())
            .spawn(move || accept(&listener, port, &hall))
    };
    while hall.runner.ended_within(LOOK_EVERY).is_none() {
        if accepting.is_err() || !stays() {
            break;
        }
    }
    hall.runner.peer().close();
    let closed = door.close(state_dir, device.device);
    // It waits for someone to come. Whoever is inside sees by itself that the runner is gone.
    let _ = TcpStream::connect_timeout(
        &SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        CONNECT_TIMEOUT,
    );
    let accepting = accepting?;
    let _ = accepting.join();
    closed.map(|()| true)
}

struct Hall {
    device: Welcome,
    link: u64,
    digest: Secret,
    runner: Connection,
    inside: AtomicUsize,
}

impl Hall {
    fn is_open(&self) -> bool {
        self.runner.ended_within(Duration::ZERO).is_none()
    }
}

/// Whoever is inside, or on the way in.
struct Guest(Arc<Hall>);

impl Drop for Guest {
    fn drop(&mut self) {
        self.0.inside.fetch_sub(1, Ordering::SeqCst);
    }
}

fn accept(listener: &TcpListener, port: u16, hall: &Arc<Hall>) {
    for socket in listener.incoming() {
        if !hall.is_open() {
            return;
        }
        let Ok(socket) = socket else {
            // Out of handles, as a rule. Someone may let go of one.
            thread::sleep(LOOK_EVERY);
            continue;
        };
        let guest = Guest(Arc::clone(hall));
        if hall.inside.fetch_add(1, Ordering::SeqCst) >= MAX_INSIDE {
            continue;
        }
        let _ = thread::Builder::new()
            .name("tsk-runner-guest".into())
            .spawn(move || pass_on(socket, port, &guest.0));
    }
}

/// Let one of the owner's processes in, and pass on what it asks of the runner.
fn pass_on(socket: TcpStream, port: u16, hall: &Arc<Hall>) {
    let at = authority(port);
    let keeper = Keeper(Arc::clone(hall));
    let let_in = admit(Streams::tcp(socket), keeper, Some(&at), AUTH_TIMEOUT, ());
    let Ok((streams, _, _)) = let_in else {
        return;
    };
    let hello = Hello::new(EnvId::of_device(hall.device.device), &METHODS);
    let passes = Passes(Arc::clone(hall));
    let Ok(guest) = connect(streams, &hello, None, passes, HELLO_TIMEOUT) else {
        return;
    };
    while hall.is_open() && guest.ended_within(LOOK_EVERY).is_none() {}
    guest.peer().close();
}

struct Keeper(Arc<Hall>);

impl Door for Keeper {
    fn home(&self) -> Result<Home, RpcError> {
        Ok(behind(self.0.device.device, self.0.link))
    }

    fn digest(&mut self, claim: &Claim, _: &Home, _: Instant) -> Result<Secret, RpcError> {
        match claim {
            Claim::Device { id, .. } if *id == self.0.device.device => Ok(self.0.digest.clone()),
            _ => Err(RpcError::new("other-runner", "another runner is here")),
        }
    }

    fn admit(&mut self, _: &Claim, _: &Home, gate: &ExchangeGate) -> Result<Welcome, RpcError> {
        if !gate.commit() {
            return Err(RpcError::new("too-late", "that took too long"));
        }
        Ok(Welcome {
            role: Role::Owner,
            ..self.0.device.clone()
        })
    }
}

struct Passes(Arc<Hall>);

impl Handler for Passes {
    fn request(&self, _: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
        if !METHODS.contains(&method) {
            return Err(RpcError::unknown_method(method));
        }
        let answer = self.0.runner.call(method, params, LONGEST);
        answer.map_err(|error| match error {
            CallError::Refused(refusal) => refusal,
            // It may have been done, which this code says to whoever asked.
            CallError::TimedOut | CallError::Closed(_) => {
                RpcError::new("internal", error.to_string())
            }
            CallError::Busy | CallError::TooLong => RpcError::new("not-sent", error.to_string()),
        })
    }

    fn notification(&self, _: &Peer, method: &str, params: Value) {
        if METHODS.contains(&method) {
            let _ = self.0.runner.peer().notify(method, params);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;

    use super::*;
    use crate::dispatch::exec::{BaseWord, EnvironmentExecutor};

    const WAIT: Duration = Duration::from_secs(20);

    struct Runner(Arc<Mutex<Vec<Value>>>);

    impl Handler for Runner {
        fn request(&self, home: &Peer, method: &str, params: Value) -> Result<Value, RpcError> {
            self.0.lock().unwrap().push(json!([method, params]));
            match method {
                // Its link ends in the middle of these.
                "launch" | "undo-launch" => {
                    home.close();
                    Err(RpcError::new("host-failed", "nobody hears this"))
                }
                "launch-ready" => Ok(json!("herdr")),
                _ => Err(RpcError::new("unknown-base", "no such branch")),
            }
        }
    }

    struct Rig {
        state: PathBuf,
        device: Uuid,
        asked: Arc<Mutex<Vec<Value>>>,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.state);
        }
    }

    impl Rig {
        /// A Home with one runner, `mini`.
        fn new(name: &str) -> Self {
            let state = std::env::temp_dir().join(format!("tsk-door-{name}-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&state).expect("directory");
            crate::store::TaskStore::new(&state)
                .ensure_board_generation()
                .expect("board");
            let generation = crate::store::TaskStore::new(&state).load().expect("load");
            let generation = generation.board_generation().expect("generation");
            let devices = Devices::new(&state);
            let mut device = None;
            for runner in [false, true] {
                let (_, digest) = new_token().expect("token");
                let opened = match runner {
                    false => devices.open_pairing("mini", Role::Worker, digest.clone(), 1),
                    true => devices.open_runner_pairing("mini", digest.clone(), 1),
                };
                assert!(opened.expect("open"));
                let open = devices.attempt_pairing(|| 1).expect("attempt");
                let paired = devices.complete_pairing(
                    open.expect("pairing").id,
                    digest,
                    generation,
                    || 1,
                    || true,
                );
                let crate::devices::Entered::Device(it) = paired.expect("pair") else {
                    panic!("not paired");
                };
                device = Some(it.id);
            }
            Self {
                state,
                device: device.expect("device"),
                asked: Arc::default(),
            }
        }

        fn env(&self) -> EnvId {
            EnvId::of_device(self.device)
        }

        fn welcome(&self, link: u64) -> Welcome {
            Welcome {
                device: self.device,
                name: "mini".into(),
                role: Role::Worker,
                runner: true,
                token: None,
                link: Some(link),
            }
        }

        /// The runner connects for the `link`th time: its own end, and the server that holds it.
        fn runner(&self, link: u64) -> (Connection, thread::JoinHandle<bool>) {
            let (home_reads, there_writes) = std::io::pipe().expect("pipe");
            let (there_reads, home_writes) = std::io::pipe().expect("pipe");
            let (state, welcome) = (self.state.clone(), self.welcome(link));
            let env = self.env();
            let held = thread::spawn(move || {
                let streams = Streams::new(home_reads, home_writes, || {});
                let hello = Hello::new(EnvId::parse("home-1").expect("id"), &[]);
                let runner = connect(streams, &hello, Some(&env), RefuseAll, WAIT);
                let runner = runner.expect("connect");
                hold_door(&state, &welcome, link, runner, || true).expect("door")
            });
            let streams = Streams::new(there_reads, there_writes, || {});
            let hello = Hello::new(self.env(), &METHODS);
            let handler = Runner(Arc::clone(&self.asked));
            let there = connect(streams, &hello, None, handler, WAIT).expect("connect");
            (there, held)
        }

        fn door(&self) -> Option<RunnerDoor> {
            RunnerDoor::read(&self.state, self.device).expect("read")
        }

        fn wait_for_door(&self, link: u64) -> RunnerDoor {
            let asked = Instant::now();
            loop {
                match self.door() {
                    Some(door) if door.link == link => return door,
                    _ => assert!(asked.elapsed() < WAIT, "no door"),
                }
                thread::sleep(Duration::from_millis(2));
            }
        }
    }

    #[test]
    fn a_board_reaches_a_runner_through_the_door_of_its_connection() {
        let rig = Rig::new("through");
        let router = home_router(&rig.state, true);
        let mut there = router.remote(&rig.env());
        let app = Path::new("/w/app");
        let away = there.ready(app).expect_err("not there");
        assert_eq!(away.code(), "unreachable");
        assert!(away.to_string().contains("not connected"), "{away}");

        let (runner, held) = rig.runner(1);
        rig.wait_for_door(1);
        // Another process of the owner's.
        let router = home_router(&rig.state, true);
        let mut there = router.remote(&rig.env());
        assert_eq!(there.ready(app), Ok(crate::domain::AgentHost::Herdr));
        let refused = there.knows_base(app, "nope");
        assert_eq!(refused, BaseWord::Unknown("mini: no such branch".into()));
        let asked = std::mem::take(&mut *rig.asked.lock().unwrap());
        let params = json!({"link": 1, "ask": {"project": "/w/app", "base": null}});
        assert_eq!(asked[0], json!(["launch-ready", params]));

        runner.peer().close();
        assert!(held.join().expect("server"));
        assert_eq!(rig.door(), None);
        let gone = there.ready(app).expect_err("gone");
        assert_eq!(gone.code(), "unreachable", "{gone}");
    }

    /// The runner came back while the server of its first connection had not noticed yet.
    #[test]
    fn only_the_last_connection_of_a_runner_has_a_door() {
        let rig = Rig::new("fence");
        let (_later, _held) = rig.runner(2);
        let later = rig.wait_for_door(2);
        let (_, earlier) = rig.runner(1);
        assert!(!earlier.join().expect("server"), "turned away");
        assert_eq!(rig.door(), Some(later));
        let (_last, _held) = rig.runner(3);
        rig.wait_for_door(3);
    }

    /// Something else has the port, or a stranger comes to it.
    #[test]
    fn nobody_gets_through_without_the_secret() {
        let rig = Rig::new("strangers");
        let (_runner, _held) = rig.runner(1);
        let door = rig.wait_for_door(1);
        let doors = RunnerDoors::new(&rig.state);
        let wrong = RunnerDoor {
            secret: new_token().expect("token").0,
            ..door.clone()
        };
        assert!(wrong.open(&rig.state, rig.device).expect("write"));
        assert!(matches!(
            doors.connect(&rig.env()),
            Err(LinkError::Unreachable(_))
        ));
        // It is asked for a proof before it is told anything.
        let impostor = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let port = impostor.local_addr().expect("address").port();
        let heard = thread::spawn(move || {
            use std::io::{BufRead, BufReader, Write};
            let (socket, _) = impostor.accept().expect("accept");
            let mut line = String::new();
            let mut reader = BufReader::new(&socket);
            reader.read_line(&mut line).expect("read");
            (&socket).write_all(b"{\"refused\":{}}\n").expect("write");
            line
        });
        let moved = RunnerDoor {
            port,
            ..door.clone()
        };
        assert!(moved.open(&rig.state, rig.device).expect("write"));
        assert!(doors.connect(&rig.env()).is_err());
        let heard = heard.join().expect("impostor");
        assert!(!heard.contains(&door.secret.to_hex()), "{heard}");
        assert!(rig.asked.lock().unwrap().is_empty());
    }

    /// The runner may have launched by then. So nobody hears that it did not.
    #[test]
    fn a_runner_that_goes_in_the_middle_of_a_launch_leaves_it_uncertain() {
        let rig = Rig::new("mid-launch");
        let (there_reads, home_writes) = std::io::pipe().expect("pipe");
        let (home_reads, there_writes) = std::io::pipe().expect("pipe");
        let (hello, asked) = (Hello::new(rig.env(), &METHODS), Arc::clone(&rig.asked));
        let there = thread::spawn(move || {
            let streams = Streams::new(there_reads, there_writes, || {});
            let there = connect(streams, &hello, None, Runner(asked), WAIT);
            there.expect("connect").wait()
        });
        let hello = Hello::new(EnvId::parse("home-1").expect("id"), &[]);
        let streams = Streams::new(home_reads, home_writes, || {});
        let runner = connect(streams, &hello, Some(&rig.env()), RefuseAll, WAIT);
        let hall = Hall {
            device: rig.welcome(1),
            link: 1,
            digest: new_token().expect("token").1,
            runner: runner.expect("connect"),
            inside: AtomicUsize::new(0),
        };
        let guest = hall.runner.peer().clone();
        let answer = Passes(Arc::new(hall)).request(&guest, "launch", json!({"link": 1}));
        assert_eq!(answer.expect_err("no answer").code, "internal");
        there.join().expect("runner");
        assert_eq!(rig.asked.lock().unwrap().len(), 1);

        // And so it reads for the board at the other end of the door.
        let (_runner, held) = rig.runner(1);
        rig.wait_for_door(1);
        let router = home_router(&rig.state, true);
        let query = crate::dispatch::exec::LaunchQuery {
            operation_id: Uuid::new_v4(),
            task: Uuid::new_v4(),
            number: 12,
            title: "Greet".into(),
        };
        let taken_back = router.remote(&rig.env()).undo_launch(&query);
        let why = taken_back.expect_err("nobody can say");
        assert_eq!(why.code(), "unreachable", "{why}");
        assert!(held.join().expect("server"));
    }

    #[test]
    fn a_device_that_is_no_runner_any_more_is_not_asked() {
        let rig = Rig::new("ended");
        let (_runner, _held) = rig.runner(1);
        rig.wait_for_door(1);
        let doors = RunnerDoors::new(&rig.state);
        assert!(doors.connect(&rig.env()).is_ok());
        let devices = Devices::new(&rig.state);
        assert!(devices.end_runner("mini").expect("end"));
        let Err(LinkError::NotSetUp(why)) = doors.connect(&rig.env()) else {
            panic!("asked");
        };
        assert!(why.contains("tsk serve pair --name mini --runner"), "{why}");
        let other = EnvId::parse("box-22222222").expect("id");
        assert!(matches!(doors.connect(&other), Err(LinkError::NotSetUp(_))));
    }
}
