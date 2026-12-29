//! The owner's signature on what an agent on another machine may do ([`LaunchManifest`]).
//!
//! The key is a private file on the machine where the owner approves, which need not be Home. A
//! runner has only the public half, given to it there by a person: nothing that comes over a link
//! says which key is the owner's.

use std::io;
use std::path::Path;

use graviola::hashing::{Hash, Sha256};
use graviola::signing::eddsa::{Ed25519SigningKey, Ed25519VerifyingKey};
use serde::{Deserialize, Serialize};

use crate::agents::write_secret_file;
use crate::backup::{with_lock_file, with_lock_file_in};
use crate::device::Secret;
use crate::devices::{check_version, read, read_home, VERSION};
use crate::domain::{EnvId, LaunchManifest, SignedManifest};

/// The owner's private key.
pub const OWNER_KEY_FILE: &str = "owner-key.json";

/// Held while a key is made, so that two at once do not make two.
pub(crate) const OWNER_KEY_LOCK: &str = "owner-key.lock";

/// Keeps a signature of this from passing as one of anything else.
const PURPOSE: &[u8] = b"tsk launch manifest\n";

pub(crate) fn is_private_state_name(name: &str) -> bool {
    [OWNER_KEY_FILE, OWNER_KEY_LOCK].contains(&name)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyFile {
    version: u32,
    seed: Secret,
}

/// What a runner knows the owner by: 32 bytes, as 64 hex digits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct OwnerPublicKey([u8; 32]);

impl OwnerPublicKey {
    /// Read a key as a person pastes it. `None` when it is none.
    pub fn parse(text: &str) -> Option<Self> {
        let bytes = *Secret::from_hex(&text.trim().to_ascii_lowercase())?.bytes();
        check_cpu().ok()?;
        Ed25519VerifyingKey::from_bytes(&bytes).ok()?;
        Some(Self(bytes))
    }
}

impl std::fmt::Display for OwnerPublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&hex(&self.0))
    }
}

impl TryFrom<String> for OwnerPublicKey {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::parse(&text).ok_or("not a public key")
    }
}

impl From<OwnerPublicKey> for String {
    fn from(key: OwnerPublicKey) -> Self {
        key.to_string()
    }
}

/// The owner's key, on the machine where they approve.
pub struct OwnerKey(Ed25519SigningKey);

impl OwnerKey {
    /// The key in `state_dir`, if there is one.
    pub fn read(state_dir: &Path) -> io::Result<Option<Self>> {
        let file: Option<KeyFile> = read(state_dir, OWNER_KEY_FILE)?;
        let Some(file) = file else {
            return Ok(None);
        };
        check_version(OWNER_KEY_FILE, file.version)?;
        check_cpu()?;
        let key = Ed25519SigningKey::from_bytes(file.seed.bytes());
        key.map(|key| Some(Self(key))).map_err(crypto)
    }

    /// The key in `state_dir`, made now when there is none.
    pub fn read_or_make(state_dir: &Path) -> io::Result<Self> {
        with_lock_file(state_dir, OWNER_KEY_LOCK, true, || {
            // The key moved with its Home, when the Homes got names meanwhile: another one here would
            // be nobody's.
            read_home(state_dir)?;
            Self::read_or_make_here(state_dir)
        })
    }

    fn read_or_make_here(state_dir: &Path) -> io::Result<Self> {
        if let Some(key) = Self::read(state_dir)? {
            return Ok(key);
        }
        check_cpu()?;
        let key = Ed25519SigningKey::generate().map_err(crypto)?;
        let mut content = serde_json::to_string_pretty(&KeyFile {
            version: VERSION,
            seed: Secret::new(key.as_seed()),
        })?;
        content.push('\n');
        write_secret_file(state_dir, OWNER_KEY_FILE, &content)?;
        Ok(Self(key))
    }

    /// The key for the board of `home`, whose files are in `home_dir`. Fails once that Home is not there
    /// any more: a key of an earlier one signs nothing for it.
    pub fn read_of(home_dir: &Path, home: &EnvId) -> io::Result<Option<Self>> {
        check_is_there(home_dir, home)?;
        Self::read(home_dir)
    }

    /// [`Self::read_of`], made now when there is none. Where that Home was forgotten meanwhile, neither
    /// a key nor its directory is made again.
    pub fn read_or_make_of(home_dir: &Path, home: &EnvId) -> io::Result<Self> {
        check_is_there(home_dir, home)?;
        with_lock_file_in(home_dir, OWNER_KEY_LOCK, || {
            // Whoever forgets it has this lock too.
            check_is_there(home_dir, home)?;
            Self::read_or_make_here(home_dir)
        })
    }

    pub fn public(&self) -> OwnerPublicKey {
        OwnerPublicKey(self.0.public_key().as_bytes())
    }

    pub fn sign(&self, manifest: &LaunchManifest) -> SignedManifest {
        let manifest = manifest.canonical();
        SignedManifest {
            signature: hex(&self.0.sign(&message(&manifest))),
            manifest,
        }
    }
}

fn check_is_there(home_dir: &Path, home: &EnvId) -> io::Result<()> {
    match read_home(home_dir)? {
        Some(kept) if kept.home_id == *home => Ok(()),
        _ => Err(io::Error::other(
            "this machine left that Home meanwhile, and has no key for it",
        )),
    }
}

/// What `signed` allows, when one of `keys` signed exactly that.
pub fn verify(
    signed: &SignedManifest,
    keys: &[OwnerPublicKey],
) -> Result<LaunchManifest, &'static str> {
    const NOT_SIGNED: &str = "the approval is not signed by an owner key that is trusted here";
    let signature = unhex(&signed.signature).ok_or(NOT_SIGNED)?;
    check_cpu().map_err(|_| "this CPU lacks the instructions tsk checks signatures with")?;
    let message = message(&signed.manifest);
    let is_by = |key: &OwnerPublicKey| {
        Ed25519VerifyingKey::from_bytes(&key.0)
            .is_ok_and(|key| key.verify(&signature, &message).is_ok())
    };
    // Read only once it is known to be the owner's.
    match keys.iter().any(is_by) {
        true => LaunchManifest::parse(&signed.manifest),
        false => Err(NOT_SIGNED),
    }
}

/// The SHA-256 of `text`, in hex.
pub fn digest_of(text: &str) -> String {
    let digest = Sha256::hash(text.as_bytes());
    let bytes = digest.as_ref().iter();
    bytes.map(|byte| format!("{byte:02x}")).collect()
}

/// What is signed for `manifest`: its digest, and what for.
fn message(manifest: &str) -> Vec<u8> {
    let digest = Sha256::hash(manifest.as_bytes());
    [PURPOSE, digest.as_ref()].concat()
}

/// graviola panics on its first use on a CPU without these.
fn check_cpu() -> io::Result<()> {
    match graviola::util::is_cpu_supported() {
        true => Ok(()),
        false => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this CPU lacks the AES and vector instructions tsk needs for this",
        )),
    }
}

fn crypto(_: graviola::Error) -> io::Error {
    io::Error::other("the owner key could not be made or read")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<[u8; 64]> {
    let halves = text.split_at_checked(64)?;
    let half = |text| Secret::from_hex(text).map(|half| *half.bytes());
    let halves = [half(halves.0)?, half(halves.1)?];
    halves.concat().try_into().ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::domain::{ApprovedAction, Brief, MergeWay, MANIFEST_VERSION};
    use crate::runner::tests::TempDir;

    pub(crate) fn manifest(action: ApprovedAction) -> LaunchManifest {
        LaunchManifest {
            version: MANIFEST_VERSION,
            approval_id: Uuid::new_v4(),
            operation_id: Uuid::new_v4(),
            board_generation: Uuid::new_v4(),
            task_id: Uuid::new_v4(),
            number: 12,
            execution_generation: 3,
            runner_device_id: Uuid::new_v4(),
            project_id: "/w/app".into(),
            profile_name: "claude".into(),
            action,
        }
    }

    pub(crate) fn every_action() -> [ApprovedAction; 5] {
        let brief = Brief {
            title: "Fix it".into(),
            notes: Some("carefully".into()),
            steps: Vec::new(),
            artifacts: Vec::new(),
            after: vec![7],
        };
        let dispatch = Uuid::new_v4();
        [
            ApprovedAction::Launch {
                base: Some("main".into()),
                base_commit: Some("ab".repeat(20)),
                brief: brief.clone(),
            },
            ApprovedAction::Relaunch { dispatch, brief },
            ApprovedAction::Deliver {
                dispatch,
                text: "go on".into(),
            },
            ApprovedAction::Clean { dispatch },
            ApprovedAction::MergePr {
                dispatch,
                pr: 42,
                head: "cd".repeat(20),
                way: MergeWay::Squash,
            },
        ]
    }

    #[test]
    fn only_what_the_owner_signed_verifies_for_every_action() {
        let dir = TempDir::new("signing");
        let owner = OwnerKey::read_or_make(&dir.0).expect("key");
        let home = OwnerKey(Ed25519SigningKey::generate().expect("another key"));
        let trusted = [owner.public()];
        for action in every_action() {
            let manifest = manifest(action);
            let what = manifest.action.name();
            let signed = owner.sign(&manifest);
            assert_eq!(verify(&signed, &trusted), Ok(manifest.clone()), "{what}");
            // Nobody is trusted until a person says so.
            assert!(verify(&signed, &[]).is_err(), "{what}");
            assert!(verify(&home.sign(&manifest), &trusted).is_err(), "{what}");
            for signature in [String::new(), "00".repeat(64), "é".repeat(64)] {
                let manifest = signed.manifest.clone();
                let unsigned = SignedManifest {
                    manifest,
                    signature,
                };
                assert!(verify(&unsigned, &trusted).is_err(), "{what}");
            }
            // One digit of every field, the words of the action among them.
            let text = &signed.manifest;
            let places = text
                .char_indices()
                .filter(|(_, c)| c.is_ascii_alphanumeric());
            for (at, was) in places {
                let mut tampered = signed.clone();
                let other = if was == '1' { "2" } else { "1" };
                tampered.manifest.replace_range(at..at + 1, other);
                assert!(verify(&tampered, &trusted).is_err(), "{what}: {at}");
            }
        }
    }

    #[test]
    fn a_key_is_made_once_and_shows_nowhere() {
        let dir = TempDir::new("owner-key");
        assert!(OwnerKey::read(&dir.0).expect("none").is_none());
        let made = OwnerKey::read_or_make(&dir.0).expect("made").public();
        let again = OwnerKey::read_or_make(&dir.0).expect("read").public();
        assert_eq!(made, again);
        assert_eq!(OwnerPublicKey::parse(&format!(" {made}\n")), Some(made));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file = std::fs::metadata(dir.0.join(OWNER_KEY_FILE)).expect("file");
            assert_eq!(file.permissions().mode() & 0o777, 0o600);
        }
        std::fs::write(
            dir.0.join(OWNER_KEY_FILE),
            "{\"version\":1,\"seed\":\"s3cret\"}",
        )
        .expect("write");
        let error = OwnerKey::read(&dir.0).err().expect("malformed").to_string();
        assert!(!error.contains("s3cret"), "{error}");
    }
}
