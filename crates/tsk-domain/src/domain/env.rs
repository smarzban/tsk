//! Environments: the machines a board's tasks can run on, their stable ids, and the paths a
//! project has on each.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// How the id of every paired device's machine begins.
const DEVICE: &str = "device-";

/// The longest environment id, in bytes.
const ENV_ID_MAX: usize = 64;

/// The stable id of one machine's tsk: lowercase letters and digits with single interior
/// hyphens. Every backup `machine-id` is one.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct EnvId(String);

impl EnvId {
    pub fn parse(id: &str) -> Result<Self, InvalidEnvId> {
        let valid = (1..=ENV_ID_MAX).contains(&id.len())
            && id
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
            && !id.starts_with('-')
            && !id.ends_with('-')
            && !id.contains("--");
        if valid {
            Ok(Self(id.to_string()))
        } else {
            Err(InvalidEnvId)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The machine of the paired device `id`. Made from the id that Home gave it, so no device can
    /// say that it is another one, or Home.
    pub fn of_device(id: Uuid) -> Self {
        Self(format!("{DEVICE}{}", id.simple()))
    }

    /// The paired device that is this machine. `None` for one that was never paired.
    pub fn device(&self) -> Option<Uuid> {
        let id = Uuid::try_parse(self.0.strip_prefix(DEVICE)?).ok()?;
        (Self::of_device(id) == *self).then_some(id)
    }
}

impl std::fmt::Display for EnvId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for EnvId {
    type Error = InvalidEnvId;

    fn try_from(id: String) -> Result<Self, InvalidEnvId> {
        Self::parse(&id)
    }
}

impl From<EnvId> for String {
    fn from(id: EnvId) -> Self {
        id.0
    }
}

/// The machines that are connected to the board's own, as far as whoever is asked can say.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Present {
    pub machines: BTreeSet<EnvId>,
    /// Nobody else is connected. Without it one that is not named may still be there.
    pub complete: bool,
}

impl Present {
    /// These machines and no others.
    pub fn only(machines: impl IntoIterator<Item = EnvId>) -> Self {
        Self {
            machines: machines.into_iter().collect(),
            complete: true,
        }
    }

    /// Whether `env` is known not to be there.
    pub fn lacks(&self, env: &EnvId) -> bool {
        self.complete && !self.machines.contains(env)
    }
}

/// The text is not an environment id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidEnvId;

impl std::fmt::Display for InvalidEnvId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "an environment id is up to {ENV_ID_MAX} lowercase letters, digits, and single \
             hyphens between them"
        )
    }
}

impl std::error::Error for InvalidEnvId {}

/// One known environment, keyed by its [`EnvId`] in the document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvRecord {
    /// The name people use for it, by the thread-name rules.
    pub name: String,
    /// The last change from this environment the board has applied; 0 before the first.
    pub applied_seq: u64,
    /// The link `applied_seq` counts in, as the other machine's marker names it. `None` for a
    /// link made before the board kept it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<Uuid>,
    /// The change that `applied_seq` counts, for a machine that never got the answer to it. A
    /// machine sends its oldest change first and goes on only once that was answered, so nobody
    /// asks after an earlier one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<AppliedChange>,
}

/// A change of another environment that the board has, and what came of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppliedChange {
    /// The name that machine gave it.
    pub id: Uuid,
    /// The numbers its new tasks got. They may be gone from the board by the time someone asks.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub numbers: BTreeMap<Uuid, u64>,
}

/// One change another environment made, by its place in that machine's outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationId {
    pub env: EnvId,
    /// The link it was made under. A change from an earlier link never applies.
    pub link: Uuid,
    pub seq: u64,
    /// Names it for good: a machine that lost its outbox may give the same `seq` twice.
    pub id: Uuid,
}

/// Whether the board takes a change from another environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    /// Not seen before.
    New,
    /// The board has it, and this is what came of it.
    Applied(AppliedChange),
    /// Another change has this number, or a later one: the last that was applied. Nothing says
    /// that the board has this one.
    Behind(u64),
    /// Made under a link that is not the current one.
    OtherLink,
}

/// Whether `path` is absolute on the machine that has it, whatever that machine runs:
/// `/home/…`, `C:\…`, `C:/…`, or `\\server\share`. [`std::path::Path::is_absolute`] knows only
/// this machine's form.
pub(crate) fn is_absolute_somewhere(path: &str) -> bool {
    path.starts_with('/') || is_windows_absolute(path)
}

/// Whether `path` is an absolute Windows path, on any host.
pub(crate) fn is_windows_absolute(path: &str) -> bool {
    match path.as_bytes() {
        [b'\\', b'\\', ..] => true,
        [drive, b':', b'/' | b'\\', ..] => drive.is_ascii_alphabetic(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_lowercase_words_joined_by_single_hyphens() {
        for id in ["a", "linux", "devbox-664a1c4a", &"a".repeat(64)] {
            assert_eq!(EnvId::parse(id).expect(id).as_str(), id);
        }
        for id in [
            "",
            "-a",
            "a-",
            "a--b",
            "Linux",
            "a/b",
            "a.b",
            "a b",
            "é",
            &"a".repeat(65),
        ] {
            assert_eq!(EnvId::parse(id), Err(InvalidEnvId), "{id:?}");
            assert!(
                serde_json::from_value::<EnvId>(id.into()).is_err(),
                "{id:?}"
            );
        }
    }

    #[test]
    fn a_path_is_absolute_by_the_rules_of_either_system_on_any_host() {
        for path in ["/", "/home/a", r"C:\work", "c:/work", r"\\srv\share"] {
            assert!(is_absolute_somewhere(path), "{path}");
        }
        for path in ["", "work", "./a", "~/a", "C:", "C:work", r"\work", "1:/a"] {
            assert!(!is_absolute_somewhere(path), "{path}");
        }
    }
}
