//! The devices a board knows, the code that lets in a new one, and on such a device the way back
//! to its board. Each in a private file of its own beside the store: none of this is in
//! `tsk.json` or `config.toml`, which go into backups.
//!
//! Home never has a device's token, only the digest that a proof is checked with.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::agents::write_secret_file;
use crate::backup::{with_lock_file, with_lock_file_until};
use crate::device::{Role, Secret};
use crate::domain::EnvId;
use crate::store::TaskStore;

/// On Home: who was paired.
pub const DEVICES_FILE: &str = "devices.json";

/// On Home: the one pairing code that is open, while one is.
pub const PAIRING_FILE: &str = "pairing.json";

/// On a device: its Home and its token.
pub const HOME_FILE: &str = "home.json";

/// Held for every change of the two files on Home, so that a code is used up in the same step
/// that adds its device.
const DEVICES_LOCK: &str = "devices.lock";

/// Held on a device while it joins.
const JOIN_LOCK: &str = "join.lock";

/// How long a pairing code can be used.
pub const PAIRING_LIFETIME: Duration = Duration::from_secs(10 * 60);

/// How many attempts a pairing code takes, from everyone together: behind `tailscale serve` all
/// callers have one address.
pub const PAIRING_ATTEMPTS: u32 = 5;

pub(crate) const VERSION: u32 = 1;

/// The version of a `home.json` that lists named Homes ([`crate::homes::Registry`]).
pub(crate) const NAMED_VERSION: u32 = 2;

pub(crate) fn is_private_state_name(name: &str) -> bool {
    [
        DEVICES_FILE,
        PAIRING_FILE,
        HOME_FILE,
        DEVICES_LOCK,
        JOIN_LOCK,
    ]
    .contains(&name)
}

/// One paired device. Times are Unix seconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub id: Uuid,
    pub name: String,
    pub role: Role,
    /// Whether it may be asked to run agents.
    pub runner: bool,
    /// The SHA-256 digest of its token, which is for the board alone.
    pub digest: Secret,
    /// The same of the token it runs agents with, which opens no board.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_digest: Option<Secret>,
    /// Which of its connections as a runner is the last one. Work goes over no other.
    #[serde(default)]
    pub runner_link: u64,
    /// The history of the board it was paired with. After a restore it is no device of the board
    /// any more, whatever it says it knows.
    pub generation: Uuid,
    pub created: u64,
    pub last_seen: Option<u64>,
    pub revoked: Option<u64>,
}

impl Device {
    /// The machine it is on the board: in tasks, checkouts and dispatch records.
    pub fn machine(&self) -> EnvId {
        EnvId::of_device(self.id)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    version: u32,
    devices: Vec<Device>,
}

/// A code that waits for its device. The code itself is nowhere on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pairing {
    version: u32,
    pub id: Uuid,
    pub name: String,
    pub role: Role,
    /// The digest of the secret that the code stands for.
    pub digest: Secret,
    /// The paired device that becomes a runner with it. Without one it lets in a new device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_for: Option<Uuid>,
    expires: u64,
    /// Started ones, so that many at once are no way around the limit. Whichever does not end in
    /// a device was a failed one.
    attempts: u32,
}

impl Pairing {
    fn new(name: &str, role: Role, digest: Secret, runner_for: Option<Uuid>, now: u64) -> Self {
        Self {
            version: VERSION,
            id: Uuid::new_v4(),
            name: name.to_string(),
            role,
            digest,
            runner_for,
            expires: now.saturating_add(PAIRING_LIFETIME.as_secs()),
            attempts: 0,
        }
    }
}

/// What came of a proof that fitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entered {
    /// It is in, as this device.
    Device(Device),
    /// There is no such code or device, or not any more.
    Unknown,
    /// The board has another history than the one it was proven to.
    Restored,
}

/// What `tsk serve revoke` ended.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Revoked {
    pub device: Option<Device>,
    /// A code for a device of that name was open.
    pub code: bool,
}

/// The registry of the board in one state directory.
#[derive(Debug, Clone)]
pub struct Devices {
    state_dir: PathBuf,
    deadline: Option<Instant>,
}

impl Devices {
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            deadline: None,
        }
    }

    /// The same registry for someone who waits until `deadline` only. A change that is not made by
    /// then fails with `TimedOut`, and is not made later either.
    pub fn until(&self, deadline: Instant) -> Self {
        Self {
            deadline: Some(deadline),
            ..self.clone()
        }
    }

    /// Every device there ever was, oldest first.
    pub fn all(&self) -> io::Result<Vec<Device>> {
        let registry: Option<Registry> = read(&self.state_dir, DEVICES_FILE)?;
        let Some(registry) = registry else {
            return Ok(Vec::new());
        };
        check_version(DEVICES_FILE, registry.version)?;
        Ok(registry.devices)
    }

    /// The device `id`, revoked or not.
    pub fn get(&self, id: Uuid) -> io::Result<Option<Device>> {
        Ok(self.all()?.into_iter().find(|device| device.id == id))
    }

    /// Open a pairing for `name` with the code behind `digest`. It takes the place of an earlier
    /// one. False when a device of that name is paired already.
    pub fn open_pairing(
        &self,
        name: &str,
        role: Role,
        digest: Secret,
        now: u64,
    ) -> io::Result<bool> {
        self.locked(|| {
            if named(&self.all()?, name).is_some() {
                return Ok(false);
            }
            self.write_pairing(&Pairing::new(name, role, digest, None, now))?;
            Ok(true)
        })
    }

    /// Open a pairing that makes the device `name` a runner, in place of an earlier one. False when
    /// no such device is paired.
    pub fn open_runner_pairing(&self, name: &str, digest: Secret, now: u64) -> io::Result<bool> {
        self.locked(|| {
            let devices = self.all()?;
            let Some(device) = named(&devices, name) else {
                return Ok(false);
            };
            let pairing = Pairing::new(name, device.role, digest, Some(device.id), now);
            self.write_pairing(&pairing)?;
            Ok(true)
        })
    }

    /// Take one of the attempts at the open pairing. `None` when there is none, or it is used up.
    /// It counts before anything is proven, also when the caller goes away. `now` is asked once
    /// the registry is this caller's, here and below: waiting for it takes time too.
    pub fn attempt_pairing(&self, now: impl FnOnce() -> u64) -> io::Result<Option<Pairing>> {
        self.locked(|| {
            let Some(mut pairing) = self.open_now(now())? else {
                return Ok(None);
            };
            if pairing.attempts >= PAIRING_ATTEMPTS {
                return Ok(None);
            }
            pairing.attempts += 1;
            self.write_pairing(&pairing)?;
            Ok(Some(pairing))
        })
    }

    /// The code of the pairing `id` was proven to the board `generation`: add its device, with the
    /// token behind `digest`, and use the code up. [`Entered::Unknown`], and nothing changes, when
    /// the code was used, replaced or revoked meanwhile, or is too old.
    ///
    /// `commit` is asked last, with everything else settled and nothing written. When it says no
    /// this fails with `TimedOut`.
    pub fn complete_pairing(
        &self,
        id: Uuid,
        digest: Secret,
        generation: Uuid,
        now: impl FnOnce() -> u64,
        commit: impl FnOnce() -> bool,
    ) -> io::Result<Entered> {
        self.locked_at(generation, || {
            let now = now();
            let Some(pairing) = self.open_now(now)?.filter(|open| open.id == id) else {
                return Ok(Entered::Unknown);
            };
            let mut devices = self.all()?;
            let device = match pairing.runner_for {
                Some(id) => {
                    let Some(device) = live(&mut devices, id) else {
                        return Ok(Entered::Unknown);
                    };
                    if device.generation != generation {
                        return Ok(Entered::Restored);
                    }
                    device.runner = true;
                    device.runner_digest = Some(digest);
                    // What came in with the token before it is out of date.
                    device.runner_link += 1;
                    device.clone()
                }
                None => {
                    let device = Device {
                        id: Uuid::new_v4(),
                        name: pairing.name,
                        role: pairing.role,
                        runner: false,
                        digest,
                        runner_digest: None,
                        runner_link: 0,
                        generation,
                        created: now,
                        last_seen: Some(now),
                        revoked: None,
                    };
                    devices.push(device.clone());
                    device
                }
            };
            may(commit)?;
            // Used up first: a code that stays after a failed write would let in another device.
            self.close_pairing()?;
            self.write_devices(devices)?;
            Ok(Entered::Device(device))
        })
    }

    /// Note that the device `id` came in to the board `generation`, and give it back as it is
    /// stored then. [`Entered::Unknown`] when nobody has that id or it is revoked. `commit` is as
    /// for [`Self::complete_pairing`].
    pub fn seen(
        &self,
        id: Uuid,
        generation: Uuid,
        now: impl FnOnce() -> u64,
        commit: impl FnOnce() -> bool,
    ) -> io::Result<Entered> {
        self.entered(id, generation, now, commit, |_| true)
    }

    /// [`Self::seen`] for one that came in as a runner, with the token behind `digest`. Its
    /// connection is the last one from now on, with a number that no earlier one had: whatever
    /// still comes over those is out of date. [`Entered::Unknown`] when it has another token by now.
    pub fn seen_runner(
        &self,
        id: Uuid,
        digest: &Secret,
        generation: Uuid,
        now: impl FnOnce() -> u64,
        commit: impl FnOnce() -> bool,
    ) -> io::Result<Entered> {
        self.entered(id, generation, now, commit, |device| {
            device.runner_link += 1;
            device.runner && device.runner_digest.as_ref() == Some(digest)
        })
    }

    fn entered(
        &self,
        id: Uuid,
        generation: Uuid,
        now: impl FnOnce() -> u64,
        commit: impl FnOnce() -> bool,
        enter: impl FnOnce(&mut Device) -> bool,
    ) -> io::Result<Entered> {
        self.locked_at(generation, || {
            let mut devices = self.all()?;
            let Some(device) = live(&mut devices, id) else {
                return Ok(Entered::Unknown);
            };
            if device.generation != generation {
                return Ok(Entered::Restored);
            }
            if !enter(device) {
                return Ok(Entered::Unknown);
            }
            device.last_seen = Some(now());
            let device = device.clone();
            may(commit)?;
            self.write_devices(devices)?;
            Ok(Entered::Device(device))
        })
    }

    /// End the device `name`, and the code that is open for one. It stays in the registry, and
    /// another may have its name.
    pub fn revoke(&self, name: &str, now: u64) -> io::Result<Revoked> {
        self.locked(|| {
            let mut revoked = Revoked::default();
            let waiting: Option<Pairing> = read(&self.state_dir, PAIRING_FILE)?;
            if waiting.is_some_and(|pairing| pairing.name == name) {
                self.close_pairing()?;
                revoked.code = true;
            }
            let mut devices = self.all()?;
            let device = devices
                .iter_mut()
                .find(|device| device.name == name && device.revoked.is_none());
            if let Some(device) = device {
                device.revoked = Some(now);
                revoked.device = Some(device.clone());
                self.write_devices(devices)?;
            }
            Ok(revoked)
        })
    }

    /// Have the device `name` run no agents any more, and end the code that is open to make it a
    /// runner. It stays a device of the board. False when there was neither.
    pub fn end_runner(&self, name: &str) -> io::Result<bool> {
        self.locked(|| {
            let mut devices = self.all()?;
            let is_it = |device: &&mut Device| device.name == name && device.revoked.is_none();
            let Some(device) = devices.iter_mut().find(is_it) else {
                return Ok(false);
            };
            let waiting: Option<Pairing> = read(&self.state_dir, PAIRING_FILE)?;
            let code = waiting.is_some_and(|open| open.runner_for == Some(device.id));
            if code {
                self.close_pairing()?;
            }
            if !device.runner {
                return Ok(code);
            }
            device.runner = false;
            device.runner_digest = None;
            self.write_devices(devices)?;
            Ok(true)
        })
    }

    /// Run `body` while nobody is let in or revoked: what a device changes on the board is saved
    /// before its revoke, or not at all. `body` may lock the store, and must not change this
    /// registry.
    pub fn while_unchanged<T>(&self, body: impl FnOnce() -> T) -> io::Result<T> {
        self.locked(|| Ok(body()))
    }

    fn locked<T>(&self, body: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        match self.deadline {
            None => with_lock_file(&self.state_dir, DEVICES_LOCK, true, body),
            Some(deadline) => with_lock_file_until(&self.state_dir, DEVICES_LOCK, deadline, body),
        }
    }

    /// The same while the board is the one `generation` names, which no restore can change before
    /// `body` is done. Always in this order: nothing that holds the store's lock takes this one.
    fn locked_at(
        &self,
        generation: Uuid,
        body: impl FnOnce() -> io::Result<Entered>,
    ) -> io::Result<Entered> {
        self.locked(|| {
            let store = TaskStore::new(&self.state_dir);
            let done = store.while_generation_is(generation, self.deadline, body)?;
            Ok(done.unwrap_or(Entered::Restored))
        })
    }

    /// The pairing that is open at `now`.
    fn open_now(&self, now: u64) -> io::Result<Option<Pairing>> {
        let pairing: Option<Pairing> = read(&self.state_dir, PAIRING_FILE)?;
        let Some(pairing) = pairing else {
            return Ok(None);
        };
        check_version(PAIRING_FILE, pairing.version)?;
        if now >= pairing.expires {
            self.close_pairing()?;
            return Ok(None);
        }
        Ok(Some(pairing))
    }

    fn write_pairing(&self, pairing: &Pairing) -> io::Result<()> {
        write(&self.state_dir, PAIRING_FILE, pairing)
    }

    fn close_pairing(&self) -> io::Result<()> {
        remove(&self.state_dir, PAIRING_FILE)
    }

    fn write_devices(&self, devices: Vec<Device>) -> io::Result<()> {
        let registry = Registry {
            version: VERSION,
            devices,
        };
        write(&self.state_dir, DEVICES_FILE, &registry)
    }
}

/// Whether a change may be written now, asked right before it is.
fn may(commit: impl FnOnce() -> bool) -> io::Result<()> {
    match commit() {
        true => Ok(()),
        false => Err(io::ErrorKind::TimedOut.into()),
    }
}

/// The device `id`, while it is one.
fn live(devices: &mut [Device], id: Uuid) -> Option<&mut Device> {
    let mut devices = devices.iter_mut();
    devices.find(|device| device.id == id && device.revoked.is_none())
}

fn named<'a>(devices: &'a [Device], name: &str) -> Option<&'a Device> {
    devices
        .iter()
        .find(|device| device.name == name && device.revoked.is_none())
}

/// How a device gets to its Home over ssh.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SshRoute {
    pub destination: String,
    /// The path of `tsk` there, when ssh does not find it.
    pub tsk: Option<String>,
}

/// What a device keeps: which Home it belongs to, how to get there, and what proves who it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HomeCredentials {
    pub version: u32,
    pub home_id: EnvId,
    /// Which history of the board it was paired with ([`crate::store::TaskStore::ensure_board_generation`]).
    pub board_generation: Uuid,
    pub device_id: Uuid,
    /// What Home calls this device.
    pub name: String,
    /// The `https://` addresses that lead to that Home.
    pub urls: Vec<String>,
    pub ssh: Option<SshRoute>,
    pub token: Secret,
}

impl HomeCredentials {
    pub const VERSION: u32 = VERSION;

    /// What the board calls this machine ([`Device::machine`]).
    pub fn machine(&self) -> EnvId {
        EnvId::of_device(self.device_id)
    }
}

/// The Home whose files are in `state_dir`, if any: that of a machine with one Home that has no
/// name, or a directory of [`crate::homes`]. Where named Homes are listed it is an error, and never
/// `None`: whoever began before they had names would take the machine for one that joined nothing.
pub fn read_home(state_dir: &Path) -> io::Result<Option<HomeCredentials>> {
    #[derive(Deserialize)]
    struct Head {
        version: u32,
    }
    let head: Option<Head> = read(state_dir, HOME_FILE)?;
    if head.is_some_and(|head| head.version == NAMED_VERSION) {
        return Err(io::Error::other(
            "the Homes of this machine have names now; run it again",
        ));
    }
    let home: Option<HomeCredentials> = read(state_dir, HOME_FILE)?;
    if let Some(home) = &home {
        check_version(HOME_FILE, home.version)?;
    }
    Ok(home)
}

/// Run `body` as the only one that joins from here, or fail at once while another does.
pub fn with_join_lock<T>(state_dir: &Path, body: impl FnOnce() -> T) -> io::Result<T> {
    with_lock_file(state_dir, JOIN_LOCK, false, || Ok(body()))
}

/// Keep `home`, in place of any other. Under [`with_join_lock`].
pub fn write_home(state_dir: &Path, home: &HomeCredentials) -> io::Result<()> {
    write(state_dir, HOME_FILE, home)
}

pub(crate) fn read<T: DeserializeOwned>(state_dir: &Path, name: &str) -> io::Result<Option<T>> {
    let path = state_dir.join(name);
    let content = match fs::read(&path) {
        Ok(content) => content,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    crate::fsperm::tighten_file(&path);
    // Only where, never serde's own words: they may quote the file.
    let malformed = |error: serde_json::Error| {
        let (line, column) = (error.line(), error.column());
        io::Error::other(format!(
            "{name} is malformed at line {line}, column {column}"
        ))
    };
    serde_json::from_slice(&content)
        .map(Some)
        .map_err(malformed)
}

pub(crate) fn write(state_dir: &Path, name: &str, value: &impl Serialize) -> io::Result<()> {
    let mut content = serde_json::to_string_pretty(value)?;
    content.push('\n');
    write_secret_file(state_dir, name, &content)
}

fn remove(state_dir: &Path, name: &str) -> io::Result<()> {
    match fs::remove_file(state_dir.join(name)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

pub(crate) fn check_version(name: &str, version: u32) -> io::Result<()> {
    if version == VERSION {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "{name} has version {version}, which this tsk does not know"
    )))
}

#[cfg(test)]
mod tests;
