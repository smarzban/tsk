//! Who is at the other end, settled before the hellos and before a long frame is read. Every way
//! to a board goes through here: HTTPS, and the pipe of `tsk serve --stdio`.
//!
//! A device holds a secret and Home only its SHA-256 digest. Both put the claim, a nonce from
//! each side, Home's identity and the address it was reached at into one transcript. Then
//!
//! 1. Home shows that it has the digest, by an HMAC of the transcript keyed with it;
//! 2. the device, only once that fits, sends its secret under a mask that takes the digest to
//!    make (another HMAC of the transcript), and Home compares the digest of what comes out;
//! 3. Home welcomes it, with an HMAC of the welcome keyed with that secret, and a new token under
//!    a mask made with it. Whoever only passes the frames on has neither the digest nor the
//!    secret: it can read no token and change no word of the welcome.
//!
//! The address is the `https://` authority: the one the device dialled, and the one Home serves.
//! Someone who passes the frames on from an address of their own is noticed at step 1. Over ssh
//! there is none, and ssh itself has checked the host. What follows the exchange is not protected
//! by it, but by TLS or ssh, up to where that ends on Home.
//!
//! This is SCRAM (RFC 5802) without the password hashing that 256 random bits do not need. The
//! secret never crosses in the clear, whoever has no digest learns nothing from any of it, and a
//! copy of Home's registry is not enough to come in as a device. (It is enough to pass as Home, for
//! whoever also gets hold of Home's HTTPS address.) A pairing code is a secret too, and works the
//! same way.

use std::io::{self, BufReader, Read, Write};
use std::sync::mpsc::{sync_channel, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use graviola::hashing::{hmac::Hmac, Hash, Sha256};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tsk_domain::device::{Role, Secret};
use tsk_domain::domain::EnvId;
use uuid::Uuid;

use crate::connection::Streams;
use crate::frame::read_frame;
use crate::message::RpcError;

/// Raised for a change of the exchange that an older side cannot follow.
const VERSION: u32 = 1;

/// The longest frame from someone who has proven nothing.
const MAX_AUTH_FRAME: usize = 4 * 1024;

/// How long the whole exchange may take.
pub const AUTH_TIMEOUT: Duration = Duration::from_secs(10);

/// How much longer Home's answer may take when it had begun to let the caller in just in time.
/// The caller waits for it too.
const COMMIT_GRACE: Duration = Duration::from_secs(1);

/// Which board this is: its machine, and which history of its tasks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Home {
    pub id: EnvId,
    pub generation: Uuid,
}

/// What a caller says it is, before it proves it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Claim {
    /// It has the pairing code, and learns which Home it belongs to.
    Pairing,
    /// It was paired before, with this Home, and wants to work on the board.
    Device { id: Uuid, home: Home },
    /// The same device, and it wants to run agents. It proves that with another secret: neither
    /// opens what the other one does.
    Runner { id: Uuid, home: Home },
}

impl Claim {
    /// The board it says it was paired with.
    fn home(&self) -> Option<&Home> {
        match self {
            Self::Pairing => None,
            Self::Device { home, .. } | Self::Runner { home, .. } => Some(home),
        }
    }
}

/// What Home tells a device it lets in. Home alone decides all of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welcome {
    pub device: Uuid,
    pub name: String,
    pub role: Role,
    pub runner: bool,
    /// The secret for every later link. Only a pairing has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<Secret>,
    /// Which connection of a runner this is. Only a [`Claim::Runner`] has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<u64>,
}

/// What Home knows of its devices.
pub trait Door: Send + 'static {
    fn home(&self) -> Result<Home, RpcError>;

    /// The digest of the secret that `claim` has to be proven with, at `home`. For a pairing this
    /// uses up one of the attempts, whatever comes of it. It may wait until `deadline`.
    fn digest(&mut self, claim: &Claim, home: &Home, deadline: Instant)
        -> Result<Secret, RpcError>;

    /// `claim` was proven to `home`. The last word on it, asked again on what is stored now. It
    /// has to pass `gate` before it changes anything, or whoever it lets in may be gone.
    fn admit(
        &mut self,
        claim: &Claim,
        home: &Home,
        gate: &ExchangeGate,
    ) -> Result<Welcome, RpcError>;
}

/// Settles whether an exchange ran out of time or let its caller in. Only one of the two can
/// happen: a caller that was hung up on must not have used up a code, and one that was let in must
/// hear of it.
#[derive(Debug)]
pub struct ExchangeGate {
    deadline: Instant,
    state: Mutex<GateState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GateState {
    Open,
    TimedOut,
    Committed,
}

impl ExchangeGate {
    pub fn new(deadline: Instant) -> Self {
        Self {
            deadline,
            state: Mutex::new(GateState::Open),
        }
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// To be asked right before the first change is written. False when it is too late for one.
    /// After true the caller is waited for, so what is left must not take long.
    pub fn commit(&self) -> bool {
        self.settle(match Instant::now() < self.deadline {
            true => GateState::Committed,
            false => GateState::TimedOut,
        }) == GateState::Committed
    }

    /// Nobody waits any more. False when a change was begun before.
    pub fn time_out(&self) -> bool {
        self.settle(GateState::TimedOut) == GateState::TimedOut
    }

    /// Whoever comes first decides.
    fn settle(&self, to: GateState) -> GateState {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if *state == GateState::Open {
            *state = to;
        }
        *state
    }
}

/// Why nobody was let in, or this side would not go in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    /// This machine's CPU lacks the instructions the cryptography is written in.
    UnsupportedCpu,
    /// The system gave no random bytes, or no thread.
    System(String),
    Closed(String),
    TimedOut(Duration),
    /// Something other than tsk answered.
    NotTsk,
    /// Home said no. Nothing proves that it was Home.
    Refused(RpcError),
    /// Home does not have the digest of this side's secret, or it is not that Home. It learned
    /// nothing.
    HomeNotProven,
    /// The caller does not have the secret it claimed.
    CallerNotProven,
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedCpu => {
                f.write_str("this CPU lacks the AES and vector instructions tsk needs for this")
            }
            Self::System(reason) | Self::Closed(reason) => f.write_str(reason),
            Self::TimedOut(after) => write!(f, "no answer within {} seconds", after.as_secs()),
            Self::NotTsk => f.write_str("something other than tsk answered"),
            Self::Refused(error) => f.write_str(&error.message),
            Self::HomeNotProven => f.write_str("what answered did not prove to be your Home"),
            Self::CallerNotProven => f.write_str("the caller did not prove who it is"),
        }
    }
}

impl std::error::Error for AuthError {}

/// graviola panics on its first use on a CPU without these.
fn check_cpu() -> Result<(), AuthError> {
    match graviola::util::is_cpu_supported() {
        true => Ok(()),
        false => Err(AuthError::UnsupportedCpu),
    }
}

fn random<const N: usize>() -> Result<[u8; N], AuthError> {
    check_cpu()?;
    let mut bytes = [0; N];
    graviola::random::fill(&mut bytes)
        .map_err(|_| AuthError::System("the system gave no random bytes".into()))?;
    Ok(bytes)
}

fn sha256(bytes: &[u8]) -> Secret {
    let hash = Sha256::hash(bytes);
    Secret::new(hash.as_ref().try_into().expect("SHA-256 has 32 bytes"))
}

/// What Home keeps of `secret`.
fn digest_of(secret: &Secret) -> Secret {
    sha256(secret.bytes())
}

/// A new token for a device, and what Home keeps of it.
pub fn new_token() -> Result<(Secret, Secret), AuthError> {
    let token = Secret::new(random()?);
    let digest = digest_of(&token);
    Ok((token, digest))
}

/// What a person carries from Home to a new device: 140 random bits, as letters and digits that
/// are hard to mistake for each other. `Debug` hides it.
#[derive(Clone, PartialEq, Eq)]
pub struct PairingCode(String);

/// Crockford's base32: no I, L, O or U.
const CODE_LETTERS: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const CODE_LENGTH: usize = 28;
const CODE_GROUP: usize = 4;

impl PairingCode {
    pub fn random() -> Result<Self, AuthError> {
        // 32 divides 256, so each letter is as likely as the others.
        let letter = |byte: u8| char::from(CODE_LETTERS[usize::from(byte % 32)]);
        Ok(Self(
            random::<CODE_LENGTH>()?.into_iter().map(letter).collect(),
        ))
    }

    /// Read a code as a person types it: any case, with or without the dashes.
    pub fn parse(typed: &str) -> Option<Self> {
        let letters = typed
            .chars()
            .filter(|letter| *letter != '-' && !letter.is_whitespace());
        let code = letters
            .map(|letter| match letter.to_ascii_uppercase() {
                'O' => Some('0'),
                'I' | 'L' => Some('1'),
                letter => CODE_LETTERS
                    .contains(&u8::try_from(letter).ok()?)
                    .then_some(letter),
            })
            .collect::<Option<String>>()?;
        (code.len() == CODE_LENGTH).then_some(Self(code))
    }

    /// In groups, for the one screen it is meant to be read from.
    pub fn shown(&self) -> String {
        let letters: Vec<char> = self.0.chars().collect();
        let groups: Vec<String> = letters
            .chunks(CODE_GROUP)
            .map(|group| group.iter().collect())
            .collect();
        groups.join("-")
    }

    /// The secret it stands for.
    pub fn secret(&self) -> Result<Secret, AuthError> {
        check_cpu()?;
        Ok(sha256(format!("tsk pairing code\n{}", self.0).as_bytes()))
    }

    /// What Home keeps of it.
    pub fn digest(&self) -> Result<Secret, AuthError> {
        Ok(digest_of(&self.secret()?))
    }
}

impl std::fmt::Debug for PairingCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PairingCode(..)")
    }
}

/// The caller's first frame.
#[derive(Serialize, Deserialize)]
struct Opening {
    tsk_auth: u32,
    claim: Claim,
    nonce: Secret,
}

/// All that is read of an [`Opening`] before its version is known.
#[derive(Deserialize)]
struct AnyOpening {
    tsk_auth: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Challenge {
    Proven {
        nonce: Secret,
        proof: Secret,
        /// For a pairing. A device knows it, and Home tells no stranger.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        home: Option<Home>,
    },
    Refused(RpcError),
}

/// The secret under its mask.
#[derive(Serialize, Deserialize)]
struct Proof {
    proof: Secret,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Verdict {
    Welcome {
        /// Its token is under a mask.
        welcome: Welcome,
        proof: Secret,
    },
    Refused(RpcError),
}

/// What both sides have to agree on, or no proof fits.
struct Transcript<'a> {
    /// The `https://` address of Home, as each side knows it by itself. `None` over ssh.
    authority: Option<&'a str>,
    claim: &'a Claim,
    home: &'a Home,
    caller: &'a Secret,
    server: &'a Secret,
}

impl Transcript<'_> {
    /// An HMAC of it and of `more`, with `key`. `what` keeps one from passing as another.
    fn mac(&self, key: &Secret, what: &str, more: &[&[u8]]) -> Secret {
        let device = match self.claim {
            Claim::Pairing => Vec::new(),
            Claim::Device { id, .. } => id.as_bytes().to_vec(),
            Claim::Runner { id, .. } => [b"runner", id.as_bytes().as_slice()].concat(),
        };
        let mut mac = Hmac::<Sha256>::new(key.bytes());
        let fields = [
            b"tsk-auth".as_slice(),
            &VERSION.to_be_bytes(),
            what.as_bytes(),
            &[u8::from(self.authority.is_some())],
            self.authority.unwrap_or_default().as_bytes(),
            &device,
            self.home.id.as_str().as_bytes(),
            self.home.generation.as_bytes(),
            self.caller.bytes(),
            self.server.bytes(),
        ];
        for field in fields.iter().chain(more) {
            // With its length, so that no two sets of fields run together to the same bytes.
            mac.update((field.len() as u64).to_be_bytes());
            mac.update(field);
        }
        let mac = mac.finish();
        Secret::new(mac.as_ref().try_into().expect("HMAC-SHA-256 has 32 bytes"))
    }

    fn home_proof(&self, digest: &Secret) -> Secret {
        self.mac(digest, "home", &[])
    }

    /// Puts the mask on the caller's secret, and takes it off again.
    fn masked(&self, digest: &Secret, secret: &Secret) -> Secret {
        xor(&self.mac(digest, "device", &[]), secret)
    }

    /// Puts the mask on the token of a welcome, and takes it off again. `secret` is the caller's.
    fn masked_token(&self, secret: &Secret, token: &Secret) -> Secret {
        xor(&self.mac(secret, "welcome token", &[]), token)
    }

    /// Of a welcome as it is sent. `secret` is the caller's.
    fn welcome_proof(&self, secret: &Secret, welcome: &Welcome) -> Secret {
        let token = welcome.token.as_ref();
        let link = welcome.link.map(u64::to_be_bytes);
        let (runner, has_token) = ([u8::from(welcome.runner)], [u8::from(token.is_some())]);
        let mut fields: Vec<&[u8]> = vec![
            welcome.device.as_bytes(),
            welcome.name.as_bytes(),
            welcome.role.key().as_bytes(),
            &runner,
            &has_token,
            token.map_or(&[], |token| token.bytes()),
        ];
        fields.extend(link.as_ref().map(|link| link.as_slice()));
        self.mac(secret, "welcome", &fields)
    }
}

fn xor(a: &Secret, b: &Secret) -> Secret {
    Secret::new(std::array::from_fn(|at| a.bytes()[at] ^ b.bytes()[at]))
}

/// Go in as `claim`, which `secret` proves, over a new stream. Nothing but the claim is sent
/// before the other side proved to be Home. `authority` is the address that was dialled
/// ([`crate::LinkUrl::authority`]), `None` over ssh.
pub fn prove(
    streams: Streams,
    claim: Claim,
    secret: Secret,
    authority: Option<&str>,
    timeout: Duration,
) -> Result<(Streams, Home, Welcome), AuthError> {
    let nonce = Secret::new(random()?);
    let authority = authority.map(str::to_string);
    // Home may let this side in at its very last moment. Not to hear of it would lose the token.
    let patience = timeout + COMMIT_GRACE;
    let (streams, (home, welcome)) = within(streams, patience, (), move |line, _| {
        line.send(&Opening {
            tsk_auth: VERSION,
            claim: claim.clone(),
            nonce: nonce.clone(),
        })?;
        let (server, proof, told) = match line.receive()? {
            Challenge::Proven { nonce, proof, home } => (nonce, proof, home),
            Challenge::Refused(error) => return Err(AuthError::Refused(error)),
        };
        // A device goes by the Home it knows, whatever this one says it is.
        let home = match claim.home() {
            Some(home) => home.clone(),
            None => told.ok_or(AuthError::NotTsk)?,
        };
        let transcript = Transcript {
            authority: authority.as_deref(),
            claim: &claim,
            home: &home,
            caller: &nonce,
            server: &server,
        };
        let digest = digest_of(&secret);
        if transcript.home_proof(&digest) != proof {
            return Err(AuthError::HomeNotProven);
        }
        line.send(&Proof {
            proof: transcript.masked(&digest, &secret),
        })?;
        match line.receive()? {
            Verdict::Welcome { mut welcome, proof } => {
                if transcript.welcome_proof(&secret, &welcome) != proof {
                    return Err(AuthError::HomeNotProven);
                }
                let token = welcome.token.take();
                welcome.token = token.map(|token| transcript.masked_token(&secret, &token));
                Ok((home, welcome))
            }
            Verdict::Refused(error) => Err(AuthError::Refused(error)),
        }
    })?;
    Ok((streams, home, welcome))
}

/// Let in whoever is at the other end of a new stream, if `door` knows it. There is no other
/// way in: being on this machine, or logged in to it, proves nothing here.
///
/// `authority` is the address that Home serves for this stream, `None` when it came over ssh. Never
/// what the caller says it is.
///
/// `held` is what the caller takes up until it has proven who it is. It goes only once nothing
/// works for that caller any more, which may be after this gave up on it.
pub fn admit(
    streams: Streams,
    mut door: impl Door,
    authority: Option<&str>,
    timeout: Duration,
    held: impl Send + 'static,
) -> Result<(Streams, Claim, Welcome), AuthError> {
    let nonce = Secret::new(random()?);
    let authority = authority.map(str::to_string);
    let (streams, (claim, welcome)) = within(streams, timeout, held, move |line, gate| {
        let opening = line.frame()?;
        let any: AnyOpening = decode(&opening)?;
        if any.tsk_auth != VERSION {
            let theirs = any.tsk_auth;
            let reason = format!(
                "this tsk speaks auth version {VERSION}, not {theirs}; update the older one"
            );
            return line.refuse(
                Challenge::Refused,
                RpcError::new("protocol-mismatch", reason),
            );
        }
        let Opening {
            claim,
            nonce: caller,
            ..
        } = decode(&opening)?;
        let asked = door.home().and_then(|home| {
            if let Some(theirs) = claim.home() {
                check_home(&home, theirs)?;
            }
            Ok((door.digest(&claim, &home, gate.deadline())?, home))
        });
        let (digest, home) = match asked {
            Ok(asked) => asked,
            Err(error) => return line.refuse(Challenge::Refused, error),
        };
        let transcript = Transcript {
            authority: authority.as_deref(),
            claim: &claim,
            home: &home,
            caller: &caller,
            server: &nonce,
        };
        line.send(&Challenge::Proven {
            nonce: nonce.clone(),
            proof: transcript.home_proof(&digest),
            home: (claim == Claim::Pairing).then(|| home.clone()),
        })?;
        let Proof { proof } = line.receive()?;
        let secret = transcript.masked(&digest, &proof);
        if digest_of(&secret) != digest {
            let error = RpcError::new("not-proven", "that is not the secret");
            let _ = line.send(&Verdict::Refused(error));
            return Err(AuthError::CallerNotProven);
        }
        let mut welcome = match door.admit(&claim, &home, gate) {
            Ok(welcome) => welcome,
            Err(error) => return line.refuse(Verdict::Refused, error),
        };
        let token = welcome.token.take();
        let sent = Welcome {
            token: token.map(|token| transcript.masked_token(&secret, &token)),
            ..welcome.clone()
        };
        line.send(&Verdict::Welcome {
            proof: transcript.welcome_proof(&secret, &sent),
            welcome: sent,
        })?;
        Ok((claim, welcome))
    })?;
    Ok((streams, claim, welcome))
}

/// Whether `theirs`, which a device was paired with, is this very board.
fn check_home(ours: &Home, theirs: &Home) -> Result<(), RpcError> {
    if ours.id != theirs.id {
        return Err(RpcError::new(
            "other-home",
            "another Home answers there than the one this machine is paired with",
        ));
    }
    if ours.generation != theirs.generation {
        return Err(RpcError::new(
            "board-restored",
            "the board was restored since this machine was paired; pair it again",
        ));
    }
    Ok(())
}

/// The two directions of a stream during the exchange, one short frame at a time.
struct Line {
    reader: BufReader<Box<dyn Read + Send>>,
    writer: Box<dyn Write + Send>,
}

impl Line {
    fn send(&mut self, message: &impl Serialize) -> Result<(), AuthError> {
        let mut frame = serde_json::to_vec(message).expect("a message is serializable");
        frame.push(b'\n');
        let sent = self.writer.write_all(&frame);
        sent.and_then(|()| self.writer.flush()).map_err(closed)
    }

    fn frame(&mut self) -> Result<Vec<u8>, AuthError> {
        match read_frame(&mut self.reader, MAX_AUTH_FRAME) {
            Ok(Some(frame)) => Ok(frame),
            Ok(None) => Err(AuthError::Closed(
                "the other side closed the connection".into(),
            )),
            Err(error) if error.kind() == io::ErrorKind::InvalidData => Err(AuthError::NotTsk),
            Err(error) => Err(closed(error)),
        }
    }

    fn receive<T: DeserializeOwned>(&mut self) -> Result<T, AuthError> {
        decode(&self.frame()?)
    }

    fn refuse<T, M: Serialize>(
        &mut self,
        wrap: impl FnOnce(RpcError) -> M,
        error: RpcError,
    ) -> Result<T, AuthError> {
        let _ = self.send(&wrap(error.clone()));
        Err(AuthError::Refused(error))
    }
}

fn decode<T: DeserializeOwned>(frame: &[u8]) -> Result<T, AuthError> {
    // Its reason could quote what was sent.
    serde_json::from_slice(frame).map_err(|_| AuthError::NotTsk)
}

fn closed(error: io::Error) -> AuthError {
    AuthError::Closed(format!("the connection ended: {error}"))
}

/// Run `exchange` on `streams` and give them back, or end them when it fails or takes longer than
/// `timeout`. However slowly the other side sends, all of it together may take no longer. Only one
/// that passed its gate in time gets [`COMMIT_GRACE`] to say so. `held` is let go of when
/// `exchange` is over, also when that is after the timeout.
fn within<T: Send + 'static>(
    streams: Streams,
    timeout: Duration,
    held: impl Send + 'static,
    exchange: impl FnOnce(&mut Line, &ExchangeGate) -> Result<T, AuthError> + Send + 'static,
) -> Result<(Streams, T), AuthError> {
    let Streams {
        reader,
        writer,
        close,
    } = streams;
    let gate = Arc::new(ExchangeGate::new(Instant::now() + timeout));
    let (send, done) = sync_channel(1);
    let passed = Arc::clone(&gate);
    let started = thread::Builder::new()
        .name("tsk-link-auth".into())
        .spawn(move || {
            let mut line = Line {
                reader: BufReader::new(reader),
                writer,
            };
            let result = exchange(&mut line, &passed);
            drop(held);
            // Without the streams a failure ends them, and what was said last still goes out.
            let _ = send.send(result.map(|value| (line, value)));
        });
    let result = match started {
        Err(error) => Err(AuthError::System(format!(
            "could not start a thread: {error}"
        ))),
        Ok(_) => {
            let left = gate.deadline().saturating_duration_since(Instant::now());
            let result = match done.recv_timeout(left) {
                Err(RecvTimeoutError::Timeout) if !gate.time_out() => {
                    done.recv_timeout(COMMIT_GRACE)
                }
                result => result,
            };
            result.unwrap_or_else(|error| {
                Err(match error {
                    RecvTimeoutError::Timeout => AuthError::TimedOut(timeout),
                    RecvTimeoutError::Disconnected => {
                        AuthError::System("the exchange failed".into())
                    }
                })
            })
        }
    };
    match result {
        Ok((line, value)) => {
            // The buffer may hold the start of what follows.
            let streams = Streams {
                reader: Box::new(line.reader),
                writer: line.writer,
                close,
            };
            Ok((streams, value))
        }
        Err(error) => {
            close();
            Err(error)
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
