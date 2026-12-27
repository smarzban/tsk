//! Artifacts: named references attached to a task, an http(s) URL or an absolute file path.
//!
//! tsk stores the reference, never the thing it points at: nothing is fetched, opened, or
//! checked for existence here.

use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::env::{is_absolute_somewhere, is_windows_absolute};
use super::task::{journal, record_event};
use super::{
    DomainError, DomainState, EnvId, EventDetail, Task, TaskEvent, TaskEventKind, UndoEntry,
    BLOCK_TEXT_MAX,
};

/// One reference attached to a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ArtifactWire")]
pub struct Artifact {
    /// An http(s) URL or an absolute file path.
    pub target: String,
    /// An optional short name shown beside the target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// `you`, or the agent profile that attached it.
    pub by: String,
    /// The review round it was attached with, from 1. Zero outside a review.
    #[serde(skip_serializing_if = "is_zero")]
    pub round: u32,
    #[serde(with = "super::time_serde")]
    pub at: SystemTime,
    /// The environment whose disk holds the file; `None` is the board's own machine. It means
    /// nothing on a URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<EnvId>,
}

/// An artifact as a store holds it, before its text is checked.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArtifactWire {
    target: String,
    #[serde(default)]
    label: Option<String>,
    by: String,
    #[serde(default)]
    round: u32,
    #[serde(with = "super::time_serde")]
    at: SystemTime,
    #[serde(default)]
    env: Option<EnvId>,
}

impl TryFrom<ArtifactWire> for Artifact {
    type Error = ArtifactError;

    /// Text that could add a line to `{artifacts}` or a sequence to the terminal never loads,
    /// from a task or from an undo entry. Whether a path is absolute is not checked here: a
    /// store synced between macOS and Windows holds paths only one of them calls absolute.
    fn try_from(wire: ArtifactWire) -> Result<Self, ArtifactError> {
        check_text(&wire.target, ArtifactError::Invalid, ArtifactError::TooLong)?;
        if let Some(label) = &wire.label {
            check_text(
                label,
                ArtifactError::EmptyLabel,
                ArtifactError::LabelTooLong,
            )?;
        }
        Ok(Self {
            target: wire.target,
            label: wire.label,
            by: wire.by,
            round: wire.round,
            at: wire.at,
            env: wire.env,
        })
    }
}

/// The rules every stored target and label meets on any platform: one line, something in it,
/// and at most [`BLOCK_TEXT_MAX`] bytes.
fn check_text(
    text: &str,
    empty: ArtifactError,
    too_long: ArtifactError,
) -> Result<(), ArtifactError> {
    if text.chars().any(char::is_control) {
        Err(ArtifactError::Invalid)
    } else if text.trim().is_empty() {
        Err(empty)
    } else if text.len() > BLOCK_TEXT_MAX {
        Err(too_long)
    } else {
        Ok(())
    }
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

impl Artifact {
    /// The label, when it says something the target does not.
    pub fn distinct_label(&self) -> Option<&str> {
        self.label.as_deref().filter(|label| *label != self.target)
    }

    /// Whether this is the reference to `target` on `env`: the same URL, or the same path on
    /// the same machine. A task holds each one once.
    pub fn refers_to(&self, target: &str, env: Option<&EnvId>) -> bool {
        self.target == target && (is_http_url(target) || self.env.as_ref() == env)
    }

    /// Whether `other` is the same reference, whatever its label.
    pub fn same_reference(&self, other: &Artifact) -> bool {
        self.refers_to(&other.target, other.env.as_ref())
    }
}

/// Why an artifact is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactError {
    /// The target is not an http(s) URL or an absolute path, or it or its label holds a
    /// control character.
    Invalid,
    /// The target is longer than [`BLOCK_TEXT_MAX`] bytes.
    TooLong,
    /// The label was given but is empty after trim.
    EmptyLabel,
    /// The label is longer than [`BLOCK_TEXT_MAX`] bytes.
    LabelTooLong,
    /// The task has no artifact at that position.
    Unknown,
}

impl ArtifactError {
    /// The stable refusal code the CLI prints.
    pub fn code(self) -> &'static str {
        match self {
            Self::Invalid => "invalid-artifact",
            Self::TooLong => "artifact-too-long",
            Self::EmptyLabel => "empty-artifact-label",
            Self::LabelTooLong => "artifact-label-too-long",
            Self::Unknown => "unknown-artifact",
        }
    }
}

impl std::fmt::Display for ArtifactError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid => f.write_str(
                "use an http(s) URL or an absolute local path, with no control characters in it or its label",
            ),
            Self::TooLong => write!(f, "an artifact is at most {BLOCK_TEXT_MAX} bytes"),
            Self::EmptyLabel => f.write_str("the artifact label is empty"),
            Self::LabelTooLong => {
                write!(f, "an artifact label is at most {BLOCK_TEXT_MAX} bytes")
            }
            Self::Unknown => f.write_str("no artifact at that position"),
        }
    }
}

/// Trim and check a target: an http(s) URL with a usable host, or an absolute path of this
/// platform. Control characters refuse, so a stored target never carries terminal sequences.
pub fn validate_target(input: &str) -> Result<String, ArtifactError> {
    // Trimming would hide a control character at either end.
    if input.chars().any(char::is_control) {
        return Err(ArtifactError::Invalid);
    }
    let target = input.trim();
    check_text(target, ArtifactError::Invalid, ArtifactError::TooLong)?;
    let valid = match http_remainder(target) {
        Some(rest) => !rest.contains(char::is_whitespace) && valid_authority(rest),
        None => Path::new(target).is_absolute() && !is_network_path_on(target, cfg!(windows)),
    };
    if valid {
        Ok(target.to_string())
    } else {
        Err(ArtifactError::Invalid)
    }
}

/// Whether a checked target is an http(s) URL rather than a path.
pub fn is_http_url(target: &str) -> bool {
    http_remainder(target).is_some()
}

/// What follows `http://` or `https://`, in any case.
fn http_remainder(target: &str) -> Option<&str> {
    ["http://", "https://"].into_iter().find_map(|scheme| {
        target
            .get(..scheme.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(scheme))
            .then(|| &target[scheme.len()..])
    })
}

/// Whether `target` is a network or device path rather than a local one. Opening a share makes
/// Windows sign in to its server, which hands over the user's password hash.
///
/// On Windows that is any path starting with two slashes of either kind, except the long form
/// of a drive path (`\\?\C:\…`). Elsewhere it is exactly two: POSIX leaves `//host` to the
/// system, while three or more mean the root.
fn is_network_path_on(target: &str, windows: bool) -> bool {
    if !windows {
        return target.starts_with(r"\\")
            || (target.starts_with("//") && !target.starts_with("///"));
    }
    let is_slash = |byte: &u8| matches!(byte, b'/' | b'\\');
    match target.as_bytes() {
        [a, b, b'?', c, drive, b':', d, ..]
            if [a, b, c, d].into_iter().all(is_slash) && drive.is_ascii_alphabetic() =>
        {
            false
        }
        [a, b, ..] => is_slash(a) && is_slash(b),
        _ => false,
    }
}

/// Whether the URL text after the scheme starts with a well-formed `user@host:port`. The path,
/// query, and fragment after it are free.
fn valid_authority(rest: &str) -> bool {
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // A second `@` lands in the host and refuses there.
    let host_port = match authority.split_once('@') {
        Some((userinfo, _)) if !valid_userinfo(userinfo) => return false,
        Some((_, host_port)) => host_port,
        None => authority,
    };
    let (host_is_valid, port) = if let Some(bracketed) = host_port.strip_prefix('[') {
        let Some((address, after)) = bracketed.split_once(']') else {
            return false;
        };
        let port = match after.strip_prefix(':') {
            Some(port) => Some(port),
            None if after.is_empty() => None,
            None => return false,
        };
        (address.parse::<Ipv6Addr>().is_ok(), port)
    } else {
        match host_port.split_once(':') {
            Some((host, port)) => (valid_host(host), Some(port)),
            None => (valid_host(host_port), None),
        }
    };
    host_is_valid && port.is_none_or(valid_port)
}

/// RFC 3986 userinfo: unreserved characters, sub-delimiters, `:`, and `%HH` escapes.
fn valid_userinfo(userinfo: &str) -> bool {
    let mut bytes = userinfo.bytes();
    while let Some(byte) = bytes.next() {
        let valid = match byte {
            b'%' => (0..2).all(|_| bytes.next().is_some_and(|hex| hex.is_ascii_hexdigit())),
            _ => byte.is_ascii_alphanumeric() || b"._~-!$&'()*+,;=:".contains(&byte),
        };
        if !valid {
            return false;
        }
    }
    true
}

/// 1 to 65535, digits only: `parse` alone would take `+80`.
fn valid_port(port: &str) -> bool {
    port.bytes().all(|byte| byte.is_ascii_digit()) && port.parse::<u16>().is_ok_and(|port| port > 0)
}

/// An IPv4 address, or a host name: dot-separated labels of letters, digits, `-`, and non-ASCII
/// letters, with at most one trailing dot. A name whose last label is a number is a mistyped
/// address.
fn valid_host(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    if host.parse::<Ipv4Addr>().is_ok() {
        return true;
    }
    let valid_label = |label: &str| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || !c.is_ascii())
    };
    let ends_in_number = host
        .rsplit('.')
        .next()
        .is_some_and(|label| label.bytes().all(|byte| byte.is_ascii_digit()));
    host.split('.').all(valid_label) && !ends_in_number
}

/// Trim and check an optional label. A label that was given must say something.
pub fn validate_label(input: Option<&str>) -> Result<Option<String>, ArtifactError> {
    let Some(input) = input else {
        return Ok(None);
    };
    if input.chars().any(char::is_control) {
        return Err(ArtifactError::Invalid);
    }
    let label = input.trim();
    check_text(
        label,
        ArtifactError::EmptyLabel,
        ArtifactError::LabelTooLong,
    )?;
    Ok(Some(label.to_string()))
}

/// A checked target and label, ready to attach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactDraft {
    target: String,
    label: Option<String>,
    /// The environment whose disk holds the file. Never set for a URL.
    env: Option<EnvId>,
}

impl ArtifactDraft {
    pub fn from_input(target: &str, label: Option<&str>) -> Result<Self, ArtifactError> {
        Self::on(None, target, label)
    }

    /// A draft for a reference given on `env`: a path is one of that machine's, absolute by the
    /// rules of whatever it runs. `None` is this machine.
    pub fn on(
        env: Option<&EnvId>,
        target: &str,
        label: Option<&str>,
    ) -> Result<Self, ArtifactError> {
        let Some(env) = env.filter(|_| !is_http_url(target.trim())) else {
            return Ok(Self {
                target: validate_target(target)?,
                label: validate_label(label)?,
                env: None,
            });
        };
        if target.chars().any(char::is_control) {
            return Err(ArtifactError::Invalid);
        }
        let target = target.trim();
        check_text(target, ArtifactError::Invalid, ArtifactError::TooLong)?;
        let windows = is_windows_absolute(target);
        if !is_absolute_somewhere(target) || is_network_path_on(target, windows) {
            return Err(ArtifactError::Invalid);
        }
        Ok(Self {
            target: target.to_string(),
            label: validate_label(label)?,
            env: Some(env.clone()),
        })
    }

    /// The machine a path is on, `None` for this one and for a URL.
    pub fn env(&self) -> Option<&EnvId> {
        self.env.as_ref()
    }

    /// The trimmed target.
    pub fn target(&self) -> &str {
        &self.target
    }
}

/// Detail of an artifact event: the target, the environment that holds it, and the label it had
/// or gained.
fn artifact_detail(artifact: &Artifact) -> Option<EventDetail> {
    Some(EventDetail {
        artifact: Some(artifact.target.clone()),
        label: artifact.label.clone(),
        env: artifact.env.clone(),
        ..EventDetail::default()
    })
}

/// Attach `drafts` to `task`, returning one event per change and leaving the revision to the
/// caller. A target already on the task is not added twice: a new label replaces its label,
/// and anything else about it, its round included, stays.
pub(super) fn attach(
    task: &mut Task,
    drafts: &[ArtifactDraft],
    round: u32,
    by: &str,
    at: SystemTime,
) -> Vec<TaskEvent> {
    let mut events = Vec::new();
    for draft in drafts {
        let existing = task
            .artifacts
            .iter_mut()
            .find(|artifact| artifact.refers_to(&draft.target, draft.env()));
        let (kind, detail) = match existing {
            Some(existing) => {
                if draft.label.is_none() || existing.label == draft.label {
                    continue;
                }
                existing.label = draft.label.clone();
                (TaskEventKind::ArtifactLabeled, artifact_detail(existing))
            }
            None => {
                let artifact = Artifact {
                    target: draft.target.clone(),
                    label: draft.label.clone(),
                    by: by.to_string(),
                    round,
                    at,
                    env: draft.env.clone(),
                };
                let detail = artifact_detail(&artifact);
                task.artifacts.push(artifact);
                (TaskEventKind::ArtifactAdded, detail)
            }
        };
        events.push(TaskEvent {
            kind,
            at,
            by: Some(by.to_string()),
            detail,
        });
    }
    events
}

/// Record `events` as one mutation of `task`: one new revision, whatever their number.
fn record_all(task: &mut Task, at: SystemTime, events: Vec<TaskEvent>) {
    let mut events = events.into_iter();
    let Some(first) = events.next() else {
        return;
    };
    record_event(task, first.kind, at, first.by.as_deref(), first.detail);
    journal(task, events);
}

impl DomainState {
    /// Attach one artifact, or relabel the one already attached to the same target. `round` is
    /// the open review round it comes with, or zero. Repeating an add with nothing new changes
    /// nothing. One event and one undo entry. Returns whether it changed.
    pub fn add_artifact(
        &mut self,
        id: Uuid,
        target: &str,
        label: Option<&str>,
        round: u32,
        by: &str,
    ) -> Result<bool, DomainError> {
        let draft = ArtifactDraft::from_input(target, label).map_err(DomainError::Artifact)?;
        self.add_artifact_draft(id, draft, round, by)
    }

    /// [`Self::add_artifact`], for a draft that is checked already.
    pub fn add_artifact_draft(
        &mut self,
        id: Uuid,
        draft: ArtifactDraft,
        round: u32,
        by: &str,
    ) -> Result<bool, DomainError> {
        self.check_takes_artifacts(id)?;
        let previous = self.task_mut(id)?.artifacts.clone();
        if self.attach_as_one_change(id, &[draft], round, by)? == 0 {
            return Ok(false);
        }
        let expected_revision = self.task_mut(id)?.revision;
        self.undo_stack.push(UndoEntry::Artifacts {
            id,
            previous,
            expected_revision,
        });
        Ok(true)
    }

    /// Attach `drafts` in one revision, with no undo entry. Returns how many changed.
    pub(super) fn attach_as_one_change(
        &mut self,
        id: Uuid,
        drafts: &[ArtifactDraft],
        round: u32,
        by: &str,
    ) -> Result<usize, DomainError> {
        self.check_takes_artifacts(id)?;
        let at = SystemTime::now();
        let task = self.task_mut(id)?;
        let events = attach(task, drafts, round, by, at);
        let changed = events.len();
        if changed > 0 {
            record_all(task, at, events);
        }
        Ok(changed)
    }

    /// Remove the artifact at `position`, counted from 1 in listed order. One event and one
    /// undo entry. Returns the removed artifact.
    pub fn remove_artifact(
        &mut self,
        id: Uuid,
        position: usize,
        by: &str,
    ) -> Result<Artifact, DomainError> {
        self.check_takes_artifacts(id)?;
        let task = self.task_mut(id)?;
        let index = position
            .checked_sub(1)
            .filter(|index| *index < task.artifacts.len())
            .ok_or(DomainError::Artifact(ArtifactError::Unknown))?;
        let previous = task.artifacts.clone();
        let removed = task.artifacts.remove(index);
        record_event(
            task,
            TaskEventKind::ArtifactRemoved,
            SystemTime::now(),
            Some(by),
            artifact_detail(&removed),
        );
        let expected_revision = task.revision;
        self.undo_stack.push(UndoEntry::Artifacts {
            id,
            previous,
            expected_revision,
        });
        Ok(removed)
    }

    /// Refuse an artifact change on a deleted task or a notice row.
    pub(super) fn check_takes_artifacts(&self, id: Uuid) -> Result<(), DomainError> {
        let task = self.get(id).ok_or(DomainError::UnknownId(id))?;
        if task.soft_deleted {
            return Err(DomainError::SoftDeleted(id));
        }
        if task.is_notice() {
            return Err(DomainError::NoticeTask(id));
        }
        Ok(())
    }

    /// Reverse an artifact change: put `previous` back, journaling each artifact it adds back,
    /// removes, or relabels.
    pub(crate) fn restore_artifacts(
        &mut self,
        id: Uuid,
        previous: Vec<Artifact>,
    ) -> Result<(), DomainError> {
        let by = super::current_actor();
        let at = SystemTime::now();
        let task = self.task_mut(id)?;
        let event = |kind, artifact: &Artifact| TaskEvent {
            kind,
            at,
            by: Some(by.clone()),
            detail: artifact_detail(artifact),
        };
        let mut events: Vec<TaskEvent> = previous
            .iter()
            .filter_map(|artifact| {
                let current = task
                    .artifacts
                    .iter()
                    .find(|current| current.same_reference(artifact));
                match current {
                    None => Some(event(TaskEventKind::ArtifactAdded, artifact)),
                    Some(current) if current.label != artifact.label => {
                        Some(event(TaskEventKind::ArtifactLabeled, artifact))
                    }
                    Some(_) => None,
                }
            })
            .collect();
        events.extend(
            task.artifacts
                .iter()
                .filter(|current| !previous.iter().any(|old| old.same_reference(current)))
                .map(|current| event(TaskEventKind::ArtifactRemoved, current)),
        );
        task.artifacts = previous;
        record_all(task, at, events);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{
        BlockDraft, BlockOn, BlockPatch, HumanStatus, ProvenanceOrigin, ReviewDraft, ReviewPatch,
        TaskScope,
    };

    const PR: &str = "https://example.com/pull/42";
    const DEPLOY: &str = "https://example.com/deploy";
    #[cfg(not(windows))]
    const SHOT: &str = "/tmp/my shot.png";
    #[cfg(windows)]
    const SHOT: &str = "C:\\tmp\\my shot.png";

    fn sample(state: &mut DomainState) -> Uuid {
        state
            .create(
                "Fix flake",
                None,
                TaskScope::Global,
                ProvenanceOrigin::Manual,
                None,
            )
            .expect("task")
    }

    fn draft(target: &str) -> ArtifactDraft {
        ArtifactDraft::from_input(target, None).expect("draft")
    }

    fn targets(state: &DomainState, id: Uuid) -> Vec<(&str, u32)> {
        state
            .get(id)
            .expect("task")
            .artifacts
            .iter()
            .map(|artifact| (artifact.target.as_str(), artifact.round))
            .collect()
    }

    fn kinds(state: &DomainState, id: Uuid) -> Vec<TaskEventKind> {
        state
            .get(id)
            .expect("task")
            .history
            .iter()
            .map(|event| event.kind)
            .collect()
    }

    #[test]
    fn targets_are_http_urls_or_absolute_paths_within_the_cap() {
        for (input, stored) in [
            (" https://example.com/pull/42 ", PR),
            ("HTTPS://example.com", "HTTPS://example.com"),
            ("http://host", "http://host"),
            (SHOT, SHOT),
        ] {
            assert_eq!(validate_target(input).as_deref(), Ok(stored), "{input:?}");
        }
        for bad in [
            "",
            "   ",
            "docs/readme.md",
            "./shot.png",
            "~/shot.png",
            "https://",
            "http://  ",
            "https://example.com/a b",
            "https://example.com/a\u{a0}b",
            "file:///tmp/shot.png",
            "ftp://host/file",
            "javascript:alert(1)",
            "https:/example.com",
            "https://example.com/\n",
            "https://example.com/\u{1b}]8;;x",
            "/tmp/a\u{7}b",
            "/tmp/a\u{9b}b",
            "é",
        ] {
            assert_eq!(
                validate_target(bad),
                Err(ArtifactError::Invalid),
                "{bad:?} must refuse"
            );
        }
        let at_cap = format!("https://{}", "a".repeat(BLOCK_TEXT_MAX - 8));
        assert_eq!(validate_target(&at_cap).as_deref(), Ok(at_cap.as_str()));
        assert_eq!(
            validate_target(&format!("{at_cap}a")),
            Err(ArtifactError::TooLong)
        );
    }

    #[test]
    fn labels_trim_and_refuse_empty_control_and_long_text() {
        assert_eq!(validate_label(None), Ok(None));
        assert_eq!(validate_label(Some(" PR #42 ")), Ok(Some("PR #42".into())));
        assert_eq!(validate_label(Some("  ")), Err(ArtifactError::EmptyLabel));
        assert_eq!(validate_label(Some("a\tb")), Err(ArtifactError::Invalid));
        assert_eq!(
            validate_label(Some(&"a".repeat(BLOCK_TEXT_MAX + 1))),
            Err(ArtifactError::LabelTooLong)
        );
    }

    #[test]
    fn repeating_an_add_changes_nothing_and_a_new_label_replaces_only_the_label() {
        let mut state = DomainState::new();
        let id = sample(&mut state);
        assert!(state.add_artifact(id, PR, None, 0, "claude").expect("add"));
        let added = state.get(id).expect("task").artifacts[0].clone();
        let (revision, undo) = (state.get(id).expect("task").revision, state.undo_len());

        assert!(!state.add_artifact(id, PR, None, 0, "you").expect("repeat"));
        assert!(!state.add_artifact(id, PR, None, 3, "you").expect("round"));
        assert_eq!(state.get(id).expect("task").revision, revision);
        assert_eq!(state.undo_len(), undo);

        assert!(state
            .add_artifact(id, PR, Some("PR #42"), 0, "you")
            .expect("label"));
        assert!(!state
            .add_artifact(id, PR, Some(" PR #42 "), 0, "you")
            .expect("same label"));
        assert!(!state.add_artifact(id, PR, None, 0, "you").expect("keep"));
        assert_eq!(
            state.get(id).expect("task").artifacts,
            [Artifact {
                label: Some("PR #42".into()),
                ..added
            }]
        );
        assert_eq!(state.undo_len(), undo + 1);
        assert_eq!(
            kinds(&state, id),
            [
                TaskEventKind::Created,
                TaskEventKind::ArtifactAdded,
                TaskEventKind::ArtifactLabeled
            ]
        );
        let relabel = state.get(id).expect("task").history.last().cloned();
        let detail = relabel.and_then(|event| event.detail).expect("detail");
        assert_eq!(detail.artifact.as_deref(), Some(PR));
        assert_eq!(detail.label.as_deref(), Some("PR #42"));

        state.undo().expect("undo the label");
        assert_eq!(state.get(id).expect("task").artifacts[0].label, None);
        assert_eq!(
            kinds(&state, id).last(),
            Some(&TaskEventKind::ArtifactLabeled)
        );
    }

    #[test]
    fn remove_counts_from_one_and_undo_puts_it_back_in_place() {
        let mut state = DomainState::new();
        let id = sample(&mut state);
        for target in [PR, DEPLOY, SHOT] {
            state.add_artifact(id, target, None, 0, "you").expect("add");
        }
        let undo = state.undo_len();
        for position in [0, 4] {
            assert_eq!(
                state.remove_artifact(id, position, "you"),
                Err(DomainError::Artifact(ArtifactError::Unknown))
            );
        }
        assert_eq!(state.undo_len(), undo, "a refusal records nothing");
        let removed = state.remove_artifact(id, 2, "claude").expect("remove");
        assert_eq!(removed.target, DEPLOY);
        assert_eq!(targets(&state, id), [(PR, 0), (SHOT, 0)]);
        let event = state.get(id).expect("task").history.last().cloned();
        let event = event.expect("event");
        assert_eq!(event.kind, TaskEventKind::ArtifactRemoved);
        assert_eq!(event.by.as_deref(), Some("claude"));
        assert_eq!(
            event.detail.and_then(|detail| detail.artifact).as_deref(),
            Some(DEPLOY)
        );

        state.undo().expect("undo");
        assert_eq!(targets(&state, id), [(PR, 0), (DEPLOY, 0), (SHOT, 0)]);
        assert_eq!(
            kinds(&state, id).last(),
            Some(&TaskEventKind::ArtifactAdded)
        );
    }

    #[test]
    fn deleted_tasks_and_notices_refuse_artifacts() {
        let mut state = DomainState::new();
        let id = sample(&mut state);
        state.add_artifact(id, PR, None, 0, "you").expect("add");
        state.soft_delete(id).expect("delete");
        assert_eq!(
            state.add_artifact(id, DEPLOY, None, 0, "you"),
            Err(DomainError::SoftDeleted(id))
        );
        assert_eq!(
            state.remove_artifact(id, 1, "you"),
            Err(DomainError::SoftDeleted(id))
        );
        let notice = state
            .create_notice(
                "announcement:1",
                "What's new",
                None,
                HumanStatus::Ready,
                TaskScope::Global,
                Vec::new(),
            )
            .expect("notice");
        assert_eq!(
            state.add_artifact(notice, PR, None, 0, "you"),
            Err(DomainError::NoticeTask(notice))
        );
        assert_eq!(
            state.remove_artifact(notice, 1, "you"),
            Err(DomainError::NoticeTask(notice))
        );
    }

    #[test]
    fn a_review_with_artifacts_is_one_revision_and_no_undo_step() {
        let mut state = DomainState::new();
        let id = sample(&mut state);
        state
            .add_artifact(id, DEPLOY, None, 0, "you")
            .expect("earlier artifact");
        state.set_status(id, HumanStatus::Started).expect("start");
        let undo = state.undo_len();
        let review = ReviewDraft {
            artifacts: vec![draft(PR), draft(SHOT), draft(PR), draft(DEPLOY)],
            ..ReviewDraft::from_input(Some("done"), &[], None, BlockOn::You).expect("draft")
        };
        state.review(id, review, "claude").expect("review");

        let task = state.get(id).expect("task");
        assert_eq!(task.status, HumanStatus::Review);
        assert_eq!(task.block.as_ref().expect("round").round, 1);
        assert_eq!(targets(&state, id), [(DEPLOY, 0), (PR, 1), (SHOT, 1)]);
        assert_eq!(state.undo_len(), undo);
    }

    #[test]
    fn a_block_attaches_outside_any_round_and_is_no_undo_step() {
        let mut state = DomainState::new();
        let id = sample(&mut state);
        let block = BlockDraft {
            artifacts: vec![draft(PR)],
            ..BlockDraft::from_input(Some("which?"), None, &[], BlockOn::You).expect("draft")
        };
        state.block(id, block, "claude").expect("block");
        assert_eq!(targets(&state, id), [(PR, 0)]);
        assert_eq!(state.undo_len(), 0);
    }

    /// The delete is the person's last action: an agent's hand-back afterwards must leave it on
    /// top of the undo stack, or it moves to trash and `ctrl+u` reverses the hand-back instead.
    #[test]
    fn a_hand_back_with_artifacts_leaves_the_last_delete_undoable() {
        type HandBack = fn(&mut DomainState, Uuid);
        let hand_backs: [(&str, HandBack); 4] = [
            ("review", |state, id| {
                let review = ReviewDraft {
                    artifacts: vec![draft(PR)],
                    ..ReviewDraft::default()
                };
                state.review(id, review, "claude").expect("review");
            }),
            ("block", |state, id| {
                let block = BlockDraft {
                    artifacts: vec![draft(PR)],
                    ..BlockDraft::default()
                };
                state.block(id, block, "claude").expect("block");
            }),
            ("review again", |state, id| {
                let review = ReviewDraft::default();
                state.review(id, review, "claude").expect("review");
                let patch = ReviewPatch {
                    done: Some(Some("B".into())),
                    artifacts: vec![draft(PR)],
                    ..ReviewPatch::default()
                };
                assert!(state.edit_review(id, patch).expect("edit"));
            }),
            ("block again", |state, id| {
                let block = BlockDraft::default();
                state.block(id, block, "claude").expect("block");
                let patch = BlockPatch {
                    why: Some(Some("B".into())),
                    artifacts: vec![draft(PR)],
                    ..BlockPatch::default()
                };
                assert!(state.edit_block(id, patch).expect("edit"));
            }),
        ];
        for (label, hand_back) in hand_backs {
            let mut state = DomainState::new();
            let (deleted, id) = (sample(&mut state), sample(&mut state));
            state.soft_delete(deleted).expect("delete");
            hand_back(&mut state, id);
            assert_eq!(state.get(id).expect("task").artifacts.len(), 1, "{label}");
            let trashed = state.trash_eligible(SystemTime::now());
            assert!(trashed.is_empty(), "{label}: the delete can be undone");
            state.undo().expect(label);
            assert!(!state.get(deleted).expect("task").soft_deleted, "{label}");
            assert!(state.get(id).expect("task").block.is_some(), "{label}");
        }
    }

    #[test]
    fn a_marked_set_attaches_to_every_task_in_one_undo() {
        let mut state = DomainState::new();
        let ids = [sample(&mut state), sample(&mut state)];
        let review = ReviewDraft {
            artifacts: vec![draft(PR)],
            ..ReviewDraft::default()
        };
        state.review_batch(&ids, &review, "you").expect("review");
        for id in ids {
            assert_eq!(targets(&state, id), [(PR, 1)]);
        }
        assert_eq!(state.undo_len(), 1);
        state.undo().expect("one undo");
        for id in ids {
            assert!(state.get(id).expect("task").artifacts.is_empty());
        }
    }

    #[test]
    fn a_round_keeps_its_artifacts_when_a_later_one_names_the_same_target() {
        let mut state = DomainState::new();
        let id = sample(&mut state);
        let review = |targets: &[&str]| ReviewDraft {
            artifacts: targets.iter().map(|target| draft(target)).collect(),
            ..ReviewDraft::default()
        };
        state.review(id, review(&[PR]), "claude").expect("round 1");
        state
            .set_status(id, HumanStatus::Started)
            .expect("send back");
        state
            .review(id, review(&[PR, DEPLOY]), "claude")
            .expect("round 2");
        assert_eq!(targets(&state, id), [(PR, 1), (DEPLOY, 2)]);
    }

    #[test]
    fn re_running_a_review_or_block_attaches_to_the_open_record() {
        let mut state = DomainState::new();
        let id = sample(&mut state);
        state
            .review(id, ReviewDraft::default(), "claude")
            .expect("review");
        let patch = ReviewPatch {
            artifacts: vec![draft(PR)],
            ..ReviewPatch::default()
        };
        assert!(state.edit_review(id, patch.clone()).expect("attach"));
        assert_eq!(targets(&state, id), [(PR, 1)]);
        assert_eq!(
            state
                .get(id)
                .expect("task")
                .block
                .as_ref()
                .unwrap()
                .edited_at,
            None,
            "the round's own text did not change"
        );
        assert!(!state.edit_review(id, patch).expect("repeat"));

        state
            .block(id, BlockDraft::default(), "claude")
            .expect("block");
        let patch = BlockPatch {
            why: Some(Some("which?".into())),
            artifacts: vec![draft(DEPLOY)],
            ..BlockPatch::default()
        };
        assert!(state.edit_block(id, patch).expect("attach"));
        assert_eq!(targets(&state, id), [(PR, 1), (DEPLOY, 0)]);
        let block = state.get(id).expect("task").block.clone().expect("block");
        assert_eq!(block.why.as_deref(), Some("which?"));
        assert!(block.edited_at.is_some());
    }

    /// What tsk 0.15 stored for a review edited together with an artifact: the text from before
    /// the edit and the artifacts from before it, as one entry.
    fn stored_record_edit(state: &mut DomainState, id: Uuid) {
        let before = state.get(id).expect("task").clone();
        let patch = ReviewPatch {
            done: Some(Some("B".into())),
            artifacts: vec![draft(DEPLOY)],
            ..ReviewPatch::default()
        };
        assert!(state.edit_review(id, patch).expect("edit"));
        let expected_revision = state.get(id).expect("task").revision;
        let previous = Box::new(crate::domain::Block {
            replies: Vec::new(),
            ..before.block.expect("round")
        });
        state.undo_stack.push(UndoEntry::Batch {
            entries: vec![
                UndoEntry::EditRecord {
                    id,
                    previous,
                    expected_revision,
                },
                UndoEntry::Artifacts {
                    id,
                    previous: before.artifacts,
                    expected_revision,
                },
            ],
        });
    }

    #[test]
    fn a_stored_edit_of_the_open_record_and_its_artifacts_still_undoes_as_one() {
        let mut state = DomainState::new();
        let id = sample(&mut state);
        let review = ReviewDraft {
            artifacts: vec![draft(PR)],
            ..ReviewDraft::from_input(Some("A"), &[], None, BlockOn::You).expect("draft")
        };
        state.review(id, review, "claude").expect("review");
        state.reply(id, "look again", "you").expect("reply");
        let before = state.get(id).expect("task").clone();
        stored_record_edit(&mut state, id);
        assert_eq!(targets(&state, id), [(PR, 1), (DEPLOY, 1)]);
        let mut state: DomainState =
            serde_json::from_value(serde_json::to_value(&state).expect("encode")).expect("decode");
        state.undo().expect("undo");
        let after = state.get(id).expect("task");
        assert_eq!(after.block, before.block, "summary A, its reply kept");
        assert_eq!(after.artifacts, before.artifacts);
    }

    #[test]
    fn undoing_a_stored_record_edit_never_makes_a_sent_reply_unsent() {
        let mut state = DomainState::new();
        let id = sample(&mut state);
        state
            .review(id, ReviewDraft::default(), "claude")
            .expect("review");
        state.reply(id, "look again", "you").expect("reply");
        stored_record_edit(&mut state, id);
        // A delivery marks the reply without a new revision, so the undo is still live.
        state
            .task_mut(id)
            .expect("task")
            .block
            .as_mut()
            .expect("round")
            .replies[0]
            .sent = true;
        state.undo().expect("undo");
        let block = state.get(id).expect("task").block.clone().expect("round");
        assert_eq!(block.done, None);
        assert!(block.replies[0].sent);
    }

    #[test]
    fn a_url_needs_a_well_formed_host_and_a_real_port() {
        for good in [
            "http://localhost:3000/app",
            "https://example.com/pull/42?a=1&b=$(id);x",
            "https://example.com?q=a:b",
            "https://example.com/@user:x",
            "https://example.com#a@b",
            "https://example.com./a",
            "https://a-b.example-1.com:65535",
            "https://1password.com",
            "https://3com.123.example",
            "https://bücher.example/",
            "https://127.0.0.1:8080",
            "https://[::1]:8080/x",
            "https://[2001:db8::1]",
            "https://user:pass@example.org/p",
            "https://me%40work:p!$&'()*+,;=._~-@example.org:1/p",
            "https://user@[::1]:80",
        ] {
            assert_eq!(validate_target(good).as_deref(), Ok(good));
        }
        for bad in [
            // No host.
            "https://?x",
            "https://#frag",
            "https:///path",
            "https://:80",
            "https://user@",
            "https://user@:80/x",
            // Ports.
            "https://example.org:",
            "https://example.org:0",
            "https://example.org:bad",
            "https://example.org:99999",
            "https://example.org:+80",
            "https://a:1:2",
            "https://[::1]:",
            "https://[::1]:0",
            // Labels.
            "https://.",
            "https://..",
            "https://...",
            "https://.example.org",
            "https://example..org",
            "https://example.org..",
            "https://-bad.example",
            "https://bad-.example",
            "https://-",
            // Characters.
            "https://foo!bar",
            "https://foo<bar>",
            "https://foo\"bar",
            "https://foo_bar",
            "https://foo%20bar",
            "https://foo\\bar",
            "https://\\\\server",
            // Userinfo.
            "https://a@b@example.org",
            "https://user\\x@example.org",
            "https://user<x>@example.org",
            "https://us[er@example.org",
            "https://user%4@example.org",
            "https://user%zz@example.org",
            "https://üser@example.org",
            // Addresses.
            "https://1.2.3.999",
            "https://999.999.999.999",
            "https://1.2.3",
            "https://127.0.0.1.5",
            "https://[::1]extra",
            "https://[::1",
            "https://[]",
            "https://[nope]",
            "https://x[::1]",
        ] {
            assert_eq!(validate_target(bad), Err(ArtifactError::Invalid), "{bad:?}");
        }
    }

    #[test]
    fn a_network_path_refuses_and_a_local_one_in_long_form_does_not() {
        for (target, on_unix, on_windows) in [
            // Local on both, or local where the platform has such a path.
            ("/tmp/shot.png", false, false),
            (r"C:\work\shot.png", false, false),
            ("C:/work/shot.png", false, false),
            ("/", false, false),
            ("", false, false),
            // Three or more slashes are the root on Unix; Windows reads two as a share.
            ("///tmp/shot.png", false, true),
            ("////tmp/shot.png", false, true),
            // Shares.
            ("//server/share/a.png", true, true),
            ("//", true, true),
            (r"\\server\share\a.png", true, true),
            (r"\/server/share/a.png", false, true),
            (r"/\server\share\a.png", false, true),
            // The long form of a drive path is local; every other long or device path is not.
            (r"\\?\C:\work\shot.png", true, false),
            ("//?/c:/work/shot.png", true, false),
            (r"\\?\UNC\server\share\a.png", true, true),
            (r"\\?\Volume{1}\a.png", true, true),
            (r"\\?\C:", true, true),
            (r"\\?\é:\a.png", true, true),
            (r"\\.\C:\a.png", true, true),
            (r"\\.\pipe\x", true, true),
        ] {
            assert_eq!(is_network_path_on(target, false), on_unix, "Unix {target}");
            assert_eq!(
                is_network_path_on(target, true),
                on_windows,
                "Windows {target}"
            );
        }
        // The rule reaches the check itself.
        let (local, share) = if cfg!(windows) {
            (r"\\?\C:\work\shot.png", r"\\server\share\a.png")
        } else {
            ("///tmp/shot.png", "//server/share/a.png")
        };
        assert_eq!(validate_target(local).as_deref(), Ok(local));
        assert_eq!(validate_target(share), Err(ArtifactError::Invalid));
    }

    #[test]
    fn a_path_given_on_another_machine_is_that_machines_by_its_own_rules() {
        let there = EnvId::parse("linux").expect("id");
        let mut state = DomainState::new();
        let id = sample(&mut state);
        for target in ["/srv/shot.png", r"C:\work\shot.png", PR] {
            let draft = ArtifactDraft::on(Some(&there), target, None).expect(target);
            assert_eq!(draft.env().is_some(), target != PR, "{target}");
            assert_eq!(state.add_artifact_draft(id, draft, 0, "claude"), Ok(true));
        }
        let again = ArtifactDraft::on(Some(&there), "/srv/shot.png", None).expect("draft");
        assert_eq!(state.add_artifact_draft(id, again, 0, "claude"), Ok(false));
        let artifacts = &state.get(id).expect("task").artifacts;
        let envs: Vec<_> = artifacts.iter().map(|one| one.env.clone()).collect();
        assert_eq!(envs, [Some(there.clone()), Some(there.clone()), None]);
        // On this machine only this one's rules count, whichever way it is added.
        let (ours, theirs) = if cfg!(windows) {
            (r"C:\work\shot.png", "/srv/shot.png")
        } else {
            ("/srv/shot.png", r"C:\work\shot.png")
        };
        assert_eq!(state.add_artifact(id, ours, None, 0, "you"), Ok(true));
        assert_eq!(
            state.add_artifact(id, theirs, None, 0, "you"),
            Err(DomainError::Artifact(ArtifactError::Invalid))
        );
        for target in [
            "shot.png",
            "~/shot.png",
            "//server/a",
            r"\\server\a",
            "/a\nb",
        ] {
            assert_eq!(
                ArtifactDraft::on(Some(&there), target, None),
                Err(ArtifactError::Invalid),
                "{target}"
            );
        }
    }

    #[test]
    fn a_stored_artifact_with_broken_text_refuses_to_load_wherever_it_sits() {
        let long = "x".repeat(BLOCK_TEXT_MAX + 1);
        let artifact = |target: &str, label: &str| serde_json::json!({ "target": target, "label": label, "by": "you", "at": [0, 0] });
        // A path of either platform loads on both, so a synced store keeps opening.
        for target in ["/Users/me/a.png", "C:\\Users\\me\\a.png", PR] {
            assert!(serde_json::from_value::<Artifact>(artifact(target, "ok")).is_ok());
        }
        let mut state = DomainState::new();
        let id = sample(&mut state);
        state.add_artifact(id, PR, None, 0, "you").expect("add");
        state.remove_artifact(id, 1, "you").expect("remove");
        state.add_artifact(id, DEPLOY, None, 0, "you").expect("add");
        let store = serde_json::to_value(&state).expect("encode");
        assert!(serde_json::from_value::<DomainState>(store.clone()).is_ok());
        for (target, label) in [
            ("https://a.dev/\n- injected", "ok"),
            (PR, "ok\n- injected"),
            ("  ", "ok"),
            (PR, " "),
            (&long, "ok"),
            (PR, &long),
        ] {
            let broken = artifact(target, label);
            assert!(serde_json::from_value::<Artifact>(broken.clone()).is_err());
            let mut on_task = store.clone();
            on_task["tasks"][0]["artifacts"][0] = broken.clone();
            assert!(serde_json::from_value::<DomainState>(on_task).is_err());
            // The remove's entry holds the list from before it.
            let mut in_undo = store.clone();
            let entry = &mut in_undo["undo_stack"][1]["artifacts"]["previous"][0];
            assert_eq!(entry["target"], PR);
            *entry = broken;
            assert!(serde_json::from_value::<DomainState>(in_undo).is_err());
        }
    }

    #[test]
    fn the_same_path_on_another_environment_is_another_artifact_and_a_url_is_not() {
        let mut state = DomainState::new();
        let id = sample(&mut state);
        state.add_artifact(id, SHOT, None, 0, "you").expect("file");
        state.add_artifact(id, PR, None, 0, "you").expect("url");
        for artifact in &mut state.task_mut(id).expect("task").artifacts {
            artifact.env = Some(EnvId::parse("linux").expect("id"));
        }
        assert_eq!(state.add_artifact(id, PR, None, 0, "you"), Ok(false));
        assert_eq!(
            state.add_artifact(id, SHOT, Some("mine"), 0, "you"),
            Ok(true)
        );
        let labels = |state: &DomainState| -> Vec<Option<String>> {
            let artifacts = &state.get(id).expect("task").artifacts;
            artifacts.iter().map(|a| a.label.clone()).collect()
        };
        assert_eq!(labels(&state), [None, None, Some("mine".into())]);
        state.undo().expect("undo the last add");
        assert_eq!(labels(&state), [None, None]);
        assert_eq!(
            kinds(&state, id).last(),
            Some(&TaskEventKind::ArtifactRemoved)
        );
    }

    /// Every change to a remote file's artifact names its environment, beside a local copy with
    /// the same path and label, and undoing its removal is a change of its own.
    #[test]
    fn a_remote_copy_is_journaled_with_its_environment_and_comes_back_by_undo() {
        let linux = EnvId::parse("linux").expect("id");
        let mut state = DomainState::new();
        let id = sample(&mut state);
        state
            .add_artifact(id, SHOT, Some("shot"), 0, "you")
            .expect("local");
        let last = |state: &DomainState| {
            let event = state.get(id).expect("task").history.last().cloned();
            let event = event.expect("event");
            (event.kind, event.detail.expect("detail").env)
        };
        assert_eq!(last(&state), (TaskEventKind::ArtifactAdded, None));
        let mut remote = state.get(id).expect("task").artifacts[0].clone();
        remote.env = Some(linux.clone());
        state
            .task_mut(id)
            .expect("task")
            .artifacts
            .push(remote.clone());
        let both = state.get(id).expect("task").artifacts.clone();

        assert_eq!(state.remove_artifact(id, 2, "you"), Ok(remote));
        assert_eq!(
            last(&state),
            (TaskEventKind::ArtifactRemoved, Some(linux.clone()))
        );
        let removed_at = state.get(id).expect("task").revision;

        state.undo().expect("undo the removal");
        let task = state.get(id).expect("task");
        assert_eq!(task.artifacts, both);
        assert_ne!(task.revision, removed_at);
        assert_eq!(
            last(&state),
            (TaskEventKind::ArtifactAdded, Some(linux.clone()))
        );

        // A label that comes back is journaled for the copy it is on.
        let mut relabeled = both.clone();
        relabeled[1].label = Some("other".into());
        state.restore_artifacts(id, relabeled).expect("relabel");
        assert_eq!(last(&state), (TaskEventKind::ArtifactLabeled, Some(linux)));
    }

    #[test]
    fn the_wire_omits_defaults_and_refuses_unknown_fields() {
        let artifact = Artifact {
            target: PR.into(),
            label: None,
            by: "you".into(),
            round: 0,
            at: SystemTime::UNIX_EPOCH,
            env: None,
        };
        let wire = serde_json::json!({ "target": PR, "by": "you", "at": [0, 0] });
        assert_eq!(serde_json::to_value(&artifact).expect("encode"), wire);
        assert_eq!(
            serde_json::from_value::<Artifact>(wire.clone()).expect("decode"),
            artifact
        );
        let mut extra = wire;
        extra["size"] = 3.into();
        assert!(serde_json::from_value::<Artifact>(extra).is_err());

        let mut state = DomainState::new();
        let id = sample(&mut state);
        let task = serde_json::to_value(state.get(id).expect("task")).expect("encode");
        assert!(task.get("artifacts").is_none(), "{task}");
    }
}
