use std::io::{pipe, BufRead, Cursor};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};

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
    /// Of the secret that the same device runs agents with.
    pub(crate) runner_digest: Option<Secret>,
    /// What it answers once the claim was proven.
    pub(crate) last_word: Result<(), RpcError>,
}

impl OneDevice {
    pub(crate) fn new(digest: Secret) -> Self {
        Self {
            home: home("board-11111111"),
            digest,
            token: None,
            runner_digest: None,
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

    fn digest(&mut self, claim: &Claim, _: &Home, _: Instant) -> Result<Secret, RpcError> {
        match claim {
            Claim::Device { id, .. } if *id != DEVICE => {
                Err(RpcError::new("unknown-device", "not paired"))
            }
            Claim::Runner { .. } => self
                .runner_digest
                .clone()
                .ok_or_else(|| RpcError::new("no-runner", "it runs no agents")),
            _ => Ok(self.digest.clone()),
        }
    }

    fn admit(&mut self, claim: &Claim, _: &Home, _: &ExchangeGate) -> Result<Welcome, RpcError> {
        let link = matches!(claim, Claim::Runner { .. }).then_some(7);
        self.last_word.clone().map(|()| Welcome {
            link,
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
    ends: (Streams, Streams),
    claim: Claim,
    secret: &Secret,
    door: OneDevice,
) -> (Proven, Admitted) {
    meet_at((None, None), ends, claim, secret, door)
}

/// [`meet`], where the caller dialled one address and Home serves another, or the same.
fn meet_at(
    (dialled, served): (Option<&'static str>, Option<&'static str>),
    (caller, server): (Streams, Streams),
    claim: Claim,
    secret: &Secret,
    door: OneDevice,
) -> (Proven, Admitted) {
    let admitting = thread::spawn(move || admit(server, door, served, WAIT, ()));
    let proven = prove(caller, claim, secret.clone(), dialled, WAIT);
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
        assert!(!shows(&said, &token), "not on its way to the device either");
    }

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
        let refused = prove(caller, claim, token.clone(), None, WAIT).err();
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
        let admitting = thread::spawn(move || admit(server, guard, None, WAIT, ()));
        let mut line = Line {
            reader: BufReader::new(caller.reader),
            writer: caller.writer,
        };
        line.send(&opening).expect("opening");
        let Challenge::Proven { nonce, .. } = line.receive().expect("challenge") else {
            panic!("refused");
        };
        let transcript = Transcript {
            authority: None,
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
                authority: None,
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
        let refused = prove(caller, claim, token.clone(), None, WAIT).err();
        assert_eq!(refused, Some(AuthError::HomeNotProven), "{code}");
        assert!(quiet.join().expect("home").is_some(), "{code}: no proof");
    }
}

/// Feeds `bytes` and then waits, until it is closed. What the bytes come from has no room that
/// could fill up, however long they are.
fn sends(bytes: &[u8]) -> (Streams, impl Read) {
    let (reads, held) = pipe().expect("pipe");
    let (answer, writes) = pipe().expect("pipe");
    let held = Mutex::new(Some(held));
    let close = move || drop(held.lock().unwrap().take());
    let feed = Cursor::new(bytes.to_vec()).chain(reads);
    (Streams::new(feed, writes, close), answer)
}

#[test]
fn a_stranger_has_little_room_and_little_time() {
    let (_, digest) = new_token().expect("token");
    let door = OneDevice::new(digest);
    let long = vec![b'a'; MAX_AUTH_FRAME + 1];
    let nested = [vec![b'['; MAX_AUTH_FRAME], vec![b'\n']].concat();
    for bytes in [&long[..], &nested, b"{}\n", b"GET / HTTP/1.1\r\n\r\n"] {
        let (streams, mut answer) = sends(bytes);
        let refused = admit(streams, door.clone(), None, WAIT, ()).err();
        assert_eq!(refused, Some(AuthError::NotTsk));
        let mut told = String::new();
        answer.read_to_string(&mut told).expect("the end");
        assert_eq!(told, "", "a stranger is told nothing");
    }
    let (streams, mut answer) = sends(b"{\"tsk_auth\":9,\"claim\":\"later\"}\n");
    let refused = admit(streams, door.clone(), None, WAIT, ()).err();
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
    let refused = admit(streams, door, None, limit, ()).err();
    assert_eq!(refused, Some(AuthError::TimedOut(limit)));
    // Its end is closed too, so nothing keeps waiting for it.
    answer.read_to_string(&mut String::new()).expect("the end");
    assert!(started.elapsed() < WAIT);
}

#[test]
fn a_code_has_140_random_bits_and_reads_back_as_typed() {
    let code = PairingCode::random().expect("code");
    let shown = code.shown();
    // In numbers of its own, not those of the code under test: 28 letters, each one of 32.
    let letters: Vec<char> = shown.chars().filter(|letter| *letter != '-').collect();
    assert_eq!((letters.len(), shown.len()), (28, 34));
    let mut seen = std::collections::BTreeSet::new();
    let mut codes = std::collections::BTreeSet::new();
    for _ in 0..200 {
        let code = PairingCode::random().expect("code").shown();
        assert_eq!(code.replace('-', "").len(), 28);
        seen.extend(code.chars().filter(|letter| *letter != '-'));
        assert!(codes.insert(code), "twice the same");
    }
    // 5600 letters miss one of 32 about once in 10^75 runs.
    let alphabet: std::collections::BTreeSet<char> =
        "0123456789ABCDEFGHJKMNPQRSTVWXYZ".chars().collect();
    assert_eq!((seen.len(), &seen), (32, &alphabet));
    let bits = letters.len() as u32 * (seen.len() as u32).ilog2();
    assert!(bits >= 128, "{bits}");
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

/// Passes every line on between the two ends, and keeps what it saw. `change` may alter one of
/// Home's.
fn relayed(
    caller_side: (impl Read + Send + 'static, impl Write + Send + 'static),
    home_side: (impl Read + Send + 'static, impl Write + Send + 'static),
    change: impl Fn(String) -> String + Send + 'static,
) -> Tap {
    let seen = Tap::default();
    let pass =
        |from, mut to: Box<dyn Write + Send>, change: Box<dyn Fn(String) -> String + Send>| {
            let seen = Arc::clone(&seen);
            let from: Box<dyn Read + Send> = from;
            thread::spawn(move || {
                for line in BufReader::new(from).lines().map_while(Result::ok) {
                    seen.lock().unwrap().extend_from_slice(line.as_bytes());
                    seen.lock().unwrap().push(b'\n');
                    if writeln!(to, "{}", change(line)).is_err() {
                        return;
                    }
                }
            });
        };
    let ((from_caller, to_caller), (from_home, to_home)) = (caller_side, home_side);
    pass(
        Box::new(from_caller),
        Box::new(to_home),
        Box::new(|line| line),
    );
    pass(Box::new(from_home), Box::new(to_caller), Box::new(change));
    seen
}

/// Pair through someone in the middle who has Home's own address.
fn pair_relayed(
    code: &PairingCode,
    door: OneDevice,
    change: impl Fn(String) -> String + Send + 'static,
) -> (Proven, Admitted, String) {
    let secret = code.secret().expect("secret");
    go_in_relayed((AT, AT), Claim::Pairing, &secret, door, change)
}

const AT: Option<&str> = Some("home.example.ts.net:18443");

/// Go in at the address `at.0` of someone who passes it all on to Home, which serves `at.1`.
fn go_in_relayed(
    at: (Option<&'static str>, Option<&'static str>),
    claim: Claim,
    secret: &Secret,
    door: OneDevice,
    change: impl Fn(String) -> String + Send + 'static,
) -> (Proven, Admitted, String) {
    let (caller_reads, to_caller) = pipe().expect("pipe");
    let (from_caller, caller_writes) = pipe().expect("pipe");
    let (home_reads, to_home) = pipe().expect("pipe");
    let (from_home, home_writes) = pipe().expect("pipe");
    let seen = relayed((from_caller, to_caller), (from_home, to_home), change);
    let ends = (
        Streams::new(caller_reads, caller_writes, || {}),
        Streams::new(home_reads, home_writes, || {}),
    );
    let (proven, admitted) = meet_at(at, ends, claim, secret, door);
    let seen = text(&seen);
    (proven, admitted, seen)
}

/// Someone who holds the port that the address leads to can pass every frame on to the real Home.
/// The pairing succeeds, and they are left with nothing they could use.
#[test]
fn a_relay_in_the_middle_of_a_pairing_gets_no_token() {
    let code = PairingCode::random().expect("code");
    let (token, digest) = new_token().expect("token");
    let mut door = OneDevice::new(code.digest().expect("digest"));
    door.token = Some(token.clone());
    let (proven, admitted, seen) = pair_relayed(&code, door.clone(), |line| line);
    let (_, home, welcome) = proven.expect("paired");
    assert_eq!((&home, welcome.token.as_ref()), (&door.home, Some(&token)));
    admitted.expect("admitted");
    assert_eq!(seen.lines().count(), 4, "all of it went by: {seen}");
    assert!(!shows(&seen, &token) && !shows(&seen, &digest), "{seen}");
    // Nothing that went by is a secret it could come in with.
    let paired = OneDevice::new(digest);
    let mut tried = 0;
    let words = seen.split(|letter: char| !letter.is_ascii_hexdigit());
    for word in words.filter_map(Secret::from_hex) {
        tried += 1;
        let (proven, _) = meet(tapped().0, paired.claim(), &word, paired.clone());
        assert_eq!(proven.err(), Some(AuthError::HomeNotProven));
    }
    assert_eq!(
        tried, 6,
        "two nonces, two proofs, the token and the welcome's"
    );

    // And it can change nothing of what Home says.
    let id = DEVICE.to_string();
    type Change = fn(&str) -> String;
    let changes: [(&str, Change); 5] = [
        ("role", |line| line.replace("\"editor\"", "\"owner\"")),
        ("runner", |line| {
            line.replace("\"runner\":false", "\"runner\":true")
        }),
        ("name", |line| line.replace("laptop", "phone")),
        ("device", |line| {
            line.replace(&DEVICE.to_string(), &Uuid::from_u128(1).to_string())
        }),
        ("token", |line| {
            let mut said: serde_json::Value = serde_json::from_str(line).expect("json");
            let welcome = &mut said["welcome"]["welcome"];
            let masked = welcome["token"].as_str().expect("token");
            let first = if masked.starts_with('0') { "1" } else { "0" };
            welcome["token"] = format!("{first}{}", &masked[1..]).into();
            said.to_string()
        }),
    ];
    for (what, change) in changes {
        let (proven, ..) = pair_relayed(&code, door.clone(), {
            let id = id.clone();
            move |line| {
                if !line.contains("welcome") {
                    return line;
                }
                assert!(line.contains(&id));
                let changed = change(&line);
                assert_ne!(changed, line);
                changed
            }
        });
        assert_eq!(proven.err(), Some(AuthError::HomeNotProven), "{what}");
    }
}

/// A device was given the address of someone else's machine, and that one passes every frame on to
/// the real Home. Its address must not come to be kept as one of Home's.
#[test]
fn a_relay_at_another_address_gets_nobody_in() {
    let code = PairingCode::random().expect("code");
    let (token, digest) = new_token().expect("token");
    let mut pairs = OneDevice::new(code.digest().expect("digest"));
    pairs.token = Some(token.clone());
    let known = OneDevice::new(digest);
    let code = code.secret().expect("secret");
    let (evil, port) = (
        Some("evil.example.ts.net:18443"),
        Some("home.example.ts.net"),
    );
    for (dialled, served, same) in [
        (AT, AT, true),
        (None, None, true),
        (evil, AT, false),
        // Another service of the same machine.
        (port, AT, false),
        // Over ssh to someone who dials Home, and the other way round.
        (None, AT, false),
        (AT, None, false),
        (Some(""), None, false),
    ] {
        for (door, claim, secret) in [
            (&pairs, Claim::Pairing, &code),
            (&known, known.claim(), &token),
        ] {
            let what = format!("{dialled:?} for {served:?}, {claim:?}");
            let at = (dialled, served);
            let (proven, admitted, seen) =
                go_in_relayed(at, claim, secret, door.clone(), |line| line);
            if same {
                proven.expect(&what);
                admitted.expect(&what);
                continue;
            }
            assert_eq!(proven.err(), Some(AuthError::HomeNotProven), "{what}");
            assert!(admitted.is_err(), "{what}");
            assert_eq!(seen.lines().count(), 2, "{what}: no secret, masked or not");
        }
    }
}

#[test]
fn an_exchange_times_out_or_lets_in_and_never_both() {
    let later = || ExchangeGate::new(Instant::now() + WAIT);
    let gate = later();
    assert!(gate.commit() && gate.commit());
    assert!(!gate.time_out() && gate.commit(), "it is done already");
    let gate = later();
    assert!(gate.time_out() && gate.time_out());
    assert!(!gate.commit() && gate.time_out(), "nobody waits any more");
    // Nobody looked yet, but it is too late.
    let gate = ExchangeGate::new(Instant::now());
    assert!(!gate.commit() && gate.time_out());
    // All at once: whatever it is, everyone hears the same.
    for _ in 0..200 {
        let gate = later();
        let (committed, timed_out) = thread::scope(|scope| {
            let commits = scope.spawn(|| gate.commit());
            let times_out = scope.spawn(|| gate.time_out());
            (commits.join().unwrap(), times_out.join().unwrap())
        });
        assert_ne!(committed, timed_out);
    }
}

/// What `F` does when the claim was proven.
struct LastWord<F>(OneDevice, F);

impl<F: FnMut(&ExchangeGate) + Send + 'static> Door for LastWord<F> {
    fn home(&self) -> Result<Home, RpcError> {
        self.0.home()
    }

    fn digest(&mut self, claim: &Claim, home: &Home, at: Instant) -> Result<Secret, RpcError> {
        self.0.digest(claim, home, at)
    }

    fn admit(
        &mut self,
        claim: &Claim,
        home: &Home,
        gate: &ExchangeGate,
    ) -> Result<Welcome, RpcError> {
        (self.1)(gate);
        self.0.admit(claim, home, gate)
    }
}

/// Its code is used up by then, so it has to get its token, although the time is over.
#[test]
fn a_caller_let_in_at_the_last_moment_hears_of_it() {
    let (token, digest) = new_token().expect("token");
    let mut door = OneDevice::new(digest);
    door.token = Some(new_token().expect("token").0);
    let given = door.token.clone();
    let claim = door.claim();
    let limit = Duration::from_secs(2);
    let slow = |gate: &ExchangeGate| {
        assert!(gate.commit());
        let left = gate.deadline().saturating_duration_since(Instant::now());
        thread::sleep(left + Duration::from_millis(100));
    };
    let ((caller, server), _) = tapped();
    let door = LastWord(door, slow);
    let admitting = thread::spawn(move || admit(server, door, None, limit, ()));
    let (_, _, welcome) = prove(caller, claim, token, None, limit).expect("let in");
    assert_eq!(welcome.token, given);
    admitting.join().expect("home").expect("let in");
}

/// And one that was hung up on is not let in behind its back.
#[test]
fn a_caller_that_was_hung_up_on_is_not_let_in() {
    let (token, digest) = new_token().expect("token");
    let door = OneDevice::new(digest);
    let claim = door.claim();
    let limit = Duration::from_secs(1);
    let ((go_on, wait), (tell, told)) = (channel::<()>(), channel());
    let wait = Mutex::new(wait);
    let late = move |gate: &ExchangeGate| {
        let _ = wait.lock().unwrap().recv();
        // Settled by the timeout, not left to the clock: that one may have been read just before.
        let settled = *gate.state.lock().unwrap();
        tell.send((settled, gate.commit())).expect("the test");
    };
    let ((caller, server), _) = tapped();
    let proving = thread::spawn(move || prove(caller, claim, token, None, WAIT).err());
    let refused = admit(server, LastWord(door, late), None, limit, ()).err();
    assert_eq!(refused, Some(AuthError::TimedOut(limit)));
    go_on.send(()).expect("it waits");
    assert_eq!(told.recv_timeout(WAIT), Ok((GateState::TimedOut, false)));
    // These pipes stay open until the door is done, as a socket would not.
    let _ = proving.join().expect("caller");
}

/// Says when it goes.
struct Held(Arc<AtomicBool>);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// A door that waits for a word before it answers.
struct Stuck(OneDevice, Mutex<std::sync::mpsc::Receiver<()>>);

impl Door for Stuck {
    fn home(&self) -> Result<Home, RpcError> {
        self.0.home()
    }

    fn digest(&mut self, claim: &Claim, home: &Home, at: Instant) -> Result<Secret, RpcError> {
        let _ = self.1.lock().unwrap().recv();
        self.0.digest(claim, home, at)
    }

    fn admit(
        &mut self,
        claim: &Claim,
        home: &Home,
        gate: &ExchangeGate,
    ) -> Result<Welcome, RpcError> {
        self.0.admit(claim, home, gate)
    }
}

/// Or a store that hangs would let in more and more callers who prove nothing.
#[test]
fn a_caller_keeps_its_place_until_nothing_works_for_it() {
    let (_, digest) = new_token().expect("token");
    let door = OneDevice::new(digest);
    let opening = Opening {
        tsk_auth: VERSION,
        claim: door.claim(),
        nonce: Secret::new([1; 32]),
    };
    let mut opening = serde_json::to_vec(&opening).expect("json");
    opening.push(b'\n');
    let (streams, _answer) = sends(&opening);
    let (go_on, wait) = channel();
    let gone = Arc::new(AtomicBool::new(false));
    let limit = Duration::from_millis(100);
    let stuck = Stuck(door, Mutex::new(wait));
    let refused = admit(streams, stuck, None, limit, Held(Arc::clone(&gone))).err();
    assert_eq!(refused, Some(AuthError::TimedOut(limit)));
    assert!(!gone.load(Ordering::SeqCst), "the door is at work yet");
    go_on.send(()).expect("it waits");
    let asked = Instant::now();
    while !gone.load(Ordering::SeqCst) {
        assert!(asked.elapsed() < WAIT, "it never went");
        thread::sleep(Duration::from_millis(5));
    }
}

/// One device, two secrets: each opens its own way in, and is worth nothing at the other.
#[test]
fn a_board_token_runs_no_agents_and_a_runner_token_opens_no_board() {
    let (board, board_digest) = new_token().expect("token");
    let (runner, runner_digest) = new_token().expect("token");
    let mut door = OneDevice::new(board_digest);
    let as_runner = Claim::Runner {
        id: DEVICE,
        home: door.home.clone(),
    };
    let go = |claim: Claim, secret: &Secret, door: &OneDevice| {
        meet(tapped().0, claim, secret, door.clone())
    };
    let (refused, _) = go(as_runner.clone(), &runner, &door);
    assert!(matches!(refused, Err(AuthError::Refused(error)) if error.code == "no-runner"));

    door.runner_digest = Some(runner_digest);
    for (claim, right, wrong) in [
        (door.claim(), &board, &runner),
        (as_runner.clone(), &runner, &board),
    ] {
        let (proven, admitted) = go(claim.clone(), wrong, &door);
        assert_eq!(proven.err(), Some(AuthError::HomeNotProven), "{claim:?}");
        assert!(admitted.is_err(), "{claim:?}");
        let (proven, admitted) = go(claim.clone(), right, &door);
        let (_, _, welcome) = proven.expect("in");
        let link = (claim == as_runner).then_some(7);
        assert_eq!(welcome.link, link, "{claim:?}");
        assert_eq!(admitted.expect("in").1, claim);
    }
}
