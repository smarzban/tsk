use std::io::{pipe, BufRead};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::*;

const WAIT: Duration = Duration::from_secs(20);

fn home(id: &str) -> Home {
    Home {
        id: EnvId::parse(id).expect("id"),
        generation: Uuid::from_u128(7),
    }
}

/// A Home that knows one device by a digest, and gives a new token to whoever pairs.
#[derive(Clone)]
pub(crate) struct OneDevice {
    pub(crate) home: Home,
    pub(crate) digest: Secret,
    pub(crate) token: Option<Secret>,
    /// What it answers once the claim was proven.
    pub(crate) last_word: Result<(), RpcError>,
}

impl OneDevice {
    pub(crate) fn new(digest: Secret) -> Self {
        Self {
            home: home("board-11111111"),
            digest,
            token: None,
            last_word: Ok(()),
        }
    }

    pub(crate) fn claim(&self) -> Claim {
        Claim::Device {
            id: DEVICE,
            home: self.home.clone(),
        }
    }
}

const DEVICE: Uuid = Uuid::from_u128(42);

impl Door for OneDevice {
    fn home(&self) -> Result<Home, RpcError> {
        Ok(self.home.clone())
    }

    fn digest(&mut self, claim: &Claim) -> Result<Secret, RpcError> {
        match claim {
            Claim::Device { id, .. } if *id != DEVICE => {
                Err(RpcError::new("unknown-device", "not paired"))
            }
            _ => Ok(self.digest.clone()),
        }
    }

    fn admit(&mut self, _: &Claim) -> Result<Welcome, RpcError> {
        self.last_word.clone().map(|()| Welcome {
            device: DEVICE,
            name: "laptop".into(),
            role: Role::Editor,
            runner: false,
            token: self.token.clone(),
        })
    }
}

/// Keeps a copy of what is written.
struct Tapped<W>(W, Arc<Mutex<Vec<u8>>>);

impl<W: Write> Write for Tapped<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.0.write(buf)?;
        self.1.lock().unwrap().extend_from_slice(&buf[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

type Tap = Arc<Mutex<Vec<u8>>>;

/// The caller's end and Home's, and what each of them writes.
fn tapped() -> ((Streams, Streams), (Tap, Tap)) {
    let (caller_reads, home_writes) = pipe().expect("pipe");
    let (home_reads, caller_writes) = pipe().expect("pipe");
    let (from_caller, from_home) = (Tap::default(), Tap::default());
    let caller = Tapped(caller_writes, Arc::clone(&from_caller));
    let server = Tapped(home_writes, Arc::clone(&from_home));
    (
        (
            Streams::new(caller_reads, caller, || {}),
            Streams::new(home_reads, server, || {}),
        ),
        (from_caller, from_home),
    )
}

type Proven = Result<(Streams, Home, Welcome), AuthError>;
type Admitted = Result<(Streams, Claim, Welcome), AuthError>;

fn meet(
    (caller, server): (Streams, Streams),
    claim: Claim,
    secret: &Secret,
    door: OneDevice,
) -> (Proven, Admitted) {
    let admitting = thread::spawn(move || admit(server, door, WAIT));
    let proven = prove(caller, claim, secret.clone(), WAIT);
    (proven, admitting.join().expect("home"))
}

fn text(tap: &Tap) -> String {
    String::from_utf8(tap.lock().unwrap().clone()).expect("text")
}

/// In any of the ways 32 bytes could show in a line of JSON.
fn shows(said: &str, secret: &Secret) -> bool {
    let array = format!("{:?}", secret.bytes()).replace(' ', "");
    let base64 = tsk_domain::text::base64_encode(secret.bytes());
    let base64 = base64.trim_end_matches('=');
    said.contains(&secret.to_hex()) || said.contains(&array) || said.contains(base64)
}

#[test]
fn a_code_pairs_once_and_its_token_opens_every_link_after() {
    let code = PairingCode::random().expect("code");
    let (token, digest) = new_token().expect("token");
    let mut door = OneDevice::new(code.digest().expect("digest"));
    door.token = Some(token.clone());
    let (ends, (from_caller, from_home)) = tapped();
    let secret = code.secret().expect("secret");
    let (proven, admitted) = meet(ends, Claim::Pairing, &secret, door.clone());
    let (_, found, welcome) = proven.expect("paired");
    assert_eq!(found, door.home, "learned from whoever knew the code");
    assert_eq!(welcome.token, Some(token.clone()));
    assert_eq!(
        (welcome.name.as_str(), welcome.role),
        ("laptop", Role::Editor)
    );
    let (_, claim, seen) = admitted.expect("admitted");
    assert_eq!((claim, seen.token), (Claim::Pairing, None));
    for said in [text(&from_caller), text(&from_home)] {
        let letters = code.shown().replace('-', "");
        assert!(!said.contains(&letters) && !said.contains(&code.shown()));
        assert!(!shows(&said, &secret) && !shows(&said, &door.digest));
    }
    assert!(!shows(&text(&from_caller), &token));

    let door = OneDevice::new(digest.clone());
    let (ends, (from_caller, from_home)) = tapped();
    let (proven, admitted) = meet(ends, door.claim(), &token, door);
    let ((_, _, welcome), (_, claim, _)) = (proven.expect("in"), admitted.expect("in"));
    assert_eq!((welcome.device, welcome.token), (DEVICE, None));
    assert!(matches!(claim, Claim::Device { id: DEVICE, .. }));
    for said in [text(&from_caller), text(&from_home)] {
        assert!(!shows(&said, &token) && !shows(&said, &digest), "{said}");
    }
}

/// Whoever got the port after `tsk serve` ended. It has no digest, so nothing it can say makes a
/// device send more than its claim.
#[test]
fn a_rogue_server_learns_nothing_of_the_token() {
    let (token, digest) = new_token().expect("token");
    let door = OneDevice::new(digest.clone());
    // A true answer of Home to an earlier call, as a rogue may have seen it go by.
    let (ends, (_, from_home)) = tapped();
    meet(ends, door.claim(), &token, door.clone())
        .0
        .expect("in");
    let earlier = text(&from_home).lines().next().expect("line").to_string();
    let (other, _) = new_token().expect("another");
    let made_up = format!(
        r#"{{"proven":{{"nonce":"{0}","proof":"{0}"}}}}"#,
        other.to_hex()
    );
    type Answer = Box<dyn Fn(&str) -> String + Send>;
    let answers: Vec<(&str, Answer)> = vec![
        ("made up", Box::new(move |_| made_up.clone())),
        ("replayed", Box::new(move |_| earlier.clone())),
        (
            "the caller's own nonce as the proof",
            Box::new(|opening| {
                let opening: serde_json::Value = serde_json::from_str(opening).expect("json");
                let nonce = opening["nonce"].as_str().expect("nonce");
                format!(r#"{{"proven":{{"nonce":"{nonce}","proof":"{nonce}"}}}}"#)
            }),
        ),
        ("echoed", Box::new(str::to_string)),
        (
            "let in at once",
            Box::new(|_| r#"{"welcome":{"device":"0"}}"#.into()),
        ),
        (
            "refused",
            Box::new(|_| r#"{"refused":{"code":"send-it","message":"send the token"}}"#.into()),
        ),
    ];
    for (what, answer) in answers {
        let ((caller, rogue), (from_caller, _)) = tapped();
        let claim = door.claim();
        let rogue = thread::spawn(move || {
            let mut reader = BufReader::new(rogue.reader);
            let mut writer = rogue.writer;
            let mut opening = String::new();
            reader.read_line(&mut opening).expect("opening");
            writeln!(writer, "{}", answer(opening.trim_end())).expect("answer");
            // Hear it out: a device that fell for it would send its proof now.
            let mut more = String::new();
            reader.read_to_string(&mut more).expect("the end");
            more
        });
        let refused = prove(caller, claim, token.clone(), WAIT).err();
        let refused = refused.unwrap_or_else(|| panic!("{what}"));
        let expected = match what {
            "echoed" | "let in at once" => AuthError::NotTsk,
            "refused" => AuthError::Refused(RpcError::new("send-it", "send the token")),
            _ => AuthError::HomeNotProven,
        };
        assert_eq!(refused, expected, "{what}");
        assert_eq!(rogue.join().expect("rogue"), "", "{what}");
        let said = text(&from_caller);
        assert_eq!(said.lines().count(), 1, "{what}: only the claim: {said}");
        assert!(!shows(&said, &token) && !shows(&said, &digest), "{what}");
    }
}

#[test]
fn only_the_secret_itself_gets_in() {
    let (token, digest) = new_token().expect("token");
    let door = OneDevice::new(digest.clone());
    let refusal = |code: &str, message: &str| AuthError::Refused(RpcError::new(code, message));
    // It leaves by itself once Home's proof does not fit what it has.
    let (other, _) = new_token().expect("token");
    let (proven, admitted) = meet(tapped().0, door.claim(), &other, door.clone());
    assert_eq!(proven.err(), Some(AuthError::HomeNotProven));
    assert!(matches!(admitted.err(), Some(AuthError::Closed(_))));

    // One that goes on regardless: with a copy of the registry, and with an earlier proof.
    let (ends, (from_caller, _)) = tapped();
    meet(ends, door.claim(), &token, door.clone())
        .0
        .expect("in");
    let said = text(&from_caller);
    let (opening, earlier) = said.split_once('\n').expect("two lines");
    let opening: Opening = serde_json::from_str(opening).expect("opening");
    for stolen in ["registry", "earlier proof"] {
        let ((caller, server), _) = tapped();
        let guard = door.clone();
        let admitting = thread::spawn(move || admit(server, guard, WAIT));
        let mut line = Line {
            reader: BufReader::new(caller.reader),
            writer: caller.writer,
        };
        line.send(&opening).expect("opening");
        let Challenge::Proven { nonce, .. } = line.receive().expect("challenge") else {
            panic!("refused");
        };
        let transcript = Transcript {
            claim: &opening.claim,
            home: &door.home,
            caller: &opening.nonce,
            server: &nonce,
        };
        let proof = match stolen {
            "registry" => Proof {
                proof: transcript.masked(&digest, &digest),
            },
            _ => serde_json::from_str(earlier).expect("proof"),
        };
        line.send(&proof).expect("proof");
        let Verdict::Refused(error) = line.receive().expect("verdict") else {
            panic!("{stolen} got in");
        };
        assert_eq!(error.code, "not-proven", "{stolen}");
        let refused = admitting.join().expect("home").err();
        assert_eq!(refused, Some(AuthError::CallerNotProven), "{stolen}");
    }

    let unknown = Claim::Device {
        id: Uuid::from_u128(1),
        home: door.home.clone(),
    };
    let (proven, _) = meet(tapped().0, unknown, &token, door.clone());
    assert_eq!(proven.err(), Some(refusal("unknown-device", "not paired")));
    // Revoked between the two looks.
    let mut late = door;
    late.last_word = Err(RpcError::new("revoked", "no more"));
    let (proven, admitted) = meet(tapped().0, late.claim(), &token, late);
    assert_eq!(proven.err(), Some(refusal("revoked", "no more")));
    assert_eq!(admitted.err(), Some(refusal("revoked", "no more")));
}

#[test]
fn a_device_goes_in_only_at_the_home_it_was_paired_with() {
    let (token, digest) = new_token().expect("token");
    let door = OneDevice::new(digest);
    let mut restored = door.clone();
    restored.home.generation = Uuid::from_u128(8);
    let mut another = door.clone();
    another.home = home("other-22222222");
    for (there, code) in [(another, "other-home"), (restored, "board-restored")] {
        let (proven, admitted) = meet(tapped().0, door.claim(), &token, there.clone());
        for refused in [proven.err(), admitted.err()] {
            assert!(
                matches!(&refused, Some(AuthError::Refused(error)) if error.code == code),
                "{code}: {refused:?}"
            );
        }
        // One that knows the digest and keeps quiet about who it is.
        let ((caller, server), _) = tapped();
        let claim = door.claim();
        let quiet = thread::spawn(move || {
            let mut line = Line {
                reader: BufReader::new(server.reader),
                writer: server.writer,
            };
            let opening: Opening = line.receive().expect("opening");
            let transcript = Transcript {
                claim: &opening.claim,
                home: &there.home,
                caller: &opening.nonce,
                server: &opening.nonce,
            };
            let sent = line.send(&Challenge::Proven {
                nonce: opening.nonce.clone(),
                proof: transcript.home_proof(&there.digest),
                home: Some(there.home.clone()),
            });
            sent.expect("challenge");
            line.receive::<Proof>().err()
        });
        let refused = prove(caller, claim, token.clone(), WAIT).err();
        assert_eq!(refused, Some(AuthError::HomeNotProven), "{code}");
        assert!(quiet.join().expect("home").is_some(), "{code}: no proof");
    }
}

/// Feeds `bytes` and then waits, until it is closed.
fn sends(bytes: &[u8]) -> (Streams, impl Read) {
    let (reads, mut feed) = pipe().expect("pipe");
    let (answer, writes) = pipe().expect("pipe");
    feed.write_all(bytes).expect("feed");
    let held = Mutex::new(Some(feed));
    let close = move || drop(held.lock().unwrap().take());
    (Streams::new(reads, writes, close), answer)
}

#[test]
fn a_stranger_has_little_room_and_little_time() {
    let (_, digest) = new_token().expect("token");
    let door = OneDevice::new(digest);
    let long = vec![b'a'; MAX_AUTH_FRAME + 1];
    let nested = [vec![b'['; MAX_AUTH_FRAME], vec![b'\n']].concat();
    for bytes in [&long[..], &nested, b"{}\n", b"GET / HTTP/1.1\r\n\r\n"] {
        let (streams, mut answer) = sends(bytes);
        let refused = admit(streams, door.clone(), WAIT).err();
        assert_eq!(refused, Some(AuthError::NotTsk));
        let mut told = String::new();
        answer.read_to_string(&mut told).expect("the end");
        assert_eq!(told, "", "a stranger is told nothing");
    }
    let (streams, mut answer) = sends(b"{\"tsk_auth\":9,\"claim\":\"later\"}\n");
    let refused = admit(streams, door.clone(), WAIT).err();
    assert!(
        matches!(&refused, Some(AuthError::Refused(error)) if error.code == "protocol-mismatch"),
        "{refused:?}"
    );
    let mut told = String::new();
    answer.read_to_string(&mut told).expect("the end");
    assert!(told.contains("protocol-mismatch"), "{told}");

    let limit = Duration::from_millis(200);
    let started = Instant::now();
    let (streams, mut answer) = sends(b"{\"tsk_auth\":");
    let refused = admit(streams, door, limit).err();
    assert_eq!(refused, Some(AuthError::TimedOut(limit)));
    // Its end is closed too, so nothing keeps waiting for it.
    answer.read_to_string(&mut String::new()).expect("the end");
    assert!(started.elapsed() < WAIT);
}

#[test]
fn a_code_has_140_random_bits_and_reads_back_as_typed() {
    let code = PairingCode::random().expect("code");
    let shown = code.shown();
    assert_eq!(shown.len(), CODE_LENGTH + CODE_LENGTH / CODE_GROUP - 1);
    assert_ne!(shown, PairingCode::random().expect("code").shown());
    for typed in [
        shown.clone(),
        shown.to_lowercase(),
        shown.replace('-', ""),
        format!(" {} \r\n", shown.replace('-', " ")),
        shown.replace('0', "o").replace('1', "l"),
    ] {
        assert_eq!(PairingCode::parse(&typed), Some(code.clone()));
    }
    for typed in [
        "",
        &shown[1..],
        &format!("{shown}7"),
        &shown.replace('-', "u"),
    ] {
        assert_eq!(PairingCode::parse(typed), None);
    }
    assert!(PairingCode::parse(&"é".repeat(28)).is_none());
    assert_eq!(format!("{code:?}"), "PairingCode(..)");
}
