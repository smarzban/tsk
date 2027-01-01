//! Task/branch/workspace naming, detached agent naming, and platform launch gate.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use crate::domain::{Artifact, Brief, Step, Task};

#[cfg(windows)]
use super::UNSUPPORTED_PLATFORM;
use super::{
    caps,
    system::{agent_detection_timeout, AGENT_DETECTION_POLL},
    AgentNaming, DispatchError, HostKind,
};

/// Name the dispatched agent on a detached thread so neither the board nor the save waits on
/// Herdr's detection. Best effort: every failure leaves the agent unnamed. The thread dies
/// with its process, so only the long-lived board uses it; the CLI starts
/// [`spawn_agent_naming_process`] instead.
pub fn spawn_agent_naming(host_kind: HostKind, naming: AgentNaming) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let _ = name_agent_when_detected(host_kind, &naming);
    })
}

/// Name the dispatched agent from a detached `tsk --name-agent` process, so `tsk dispatch`
/// returns as soon as its output is written while the helper waits for Herdr's detection.
pub fn spawn_agent_naming_process(naming: &AgentNaming) -> Result<(), String> {
    let executable =
        std::env::current_exe().map_err(|error| format!("could not find tsk: {error}"))?;
    agent_naming_command(&executable, naming)
        .spawn()
        .map(drop)
        .map_err(|error| format!("could not start agent naming: {error}"))
}

/// Flag for the detached helper `tsk dispatch` spawns to name a Herdr agent.
pub const NAME_AGENT_FLAG: &str = "--name-agent";

/// The detached helper's command: no stdio, and out of the caller's process group so the
/// caller's exit or Ctrl+C does not end it. On Windows it gets a console of its own that is
/// never shown: without one (`DETACHED_PROCESS`), every `herdr` it runs would open a
/// visible console window.
pub fn agent_naming_command(executable: &Path, naming: &AgentNaming) -> Command {
    let mut command = Command::new(executable);
    command
        .args([NAME_AGENT_FLAG, &naming.pane_id, &naming.name])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    command
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// The `tsk --name-agent` helper's whole job. Best effort: every failure leaves the agent
/// unnamed. The helper is Herdr's: only a Herdr dispatch starts it, and it reads no
/// environment to find its host.
pub fn name_agent(pane_id: &str, name: &str) {
    let _ = name_agent_when_detected(
        HostKind::Herdr,
        &AgentNaming {
            pane_id: pane_id.into(),
            name: name.into(),
        },
    );
}

fn name_agent_when_detected(host_kind: HostKind, naming: &AgentNaming) -> Result<(), String> {
    let timeout = agent_detection_timeout();
    let started = Instant::now();
    let named = rename_when_detected_within(
        timeout,
        || {
            // Each call gets only what is left of the window: a stalled Herdr is killed at
            // the deadline instead of holding the naming (and a CLI helper) open forever.
            let left = timeout
                .saturating_sub(started.elapsed())
                .max(AGENT_DETECTION_POLL.min(timeout));
            host_kind.rename_agent(naming, left)
        },
        || started.elapsed(),
        std::thread::sleep,
    );
    anchor_named_pane(named, || host_kind.label_named_pane(naming))
}

/// After the naming attempt: label the pane with the agent's name only once the agent carries
/// it, so the label never claims a pane whose naming failed, timed out, or was refused
/// (`agent_name_taken`). Best effort: a failed label leaves the naming's result as it was.
pub(super) fn anchor_named_pane(
    named: Result<(), String>,
    label: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    if named.is_ok() {
        let _ = label();
    }
    named
}

/// One attempt to name the agent (`herdr agent rename` in Herdr).
pub(super) enum Rename {
    /// The pane has no agent yet (`agent_not_found`).
    Undetected(String),
    /// Named, or refused for good.
    Final(Result<(), String>),
}

/// Herdr detects the agent some time after the launch line runs; until then the pane has no
/// agent and rename answers `agent_not_found`. Any other refusal, such as `agent_name_taken`
/// by an agent elsewhere, is final: the agent stays unnamed.
#[cfg(test)]
pub(super) fn rename_when_detected(
    rename: impl FnMut() -> Rename,
    elapsed: impl FnMut() -> Duration,
    sleep: impl FnMut(Duration),
) -> Result<(), String> {
    rename_when_detected_within(
        super::system::AGENT_DETECTION_TIMEOUT,
        rename,
        elapsed,
        sleep,
    )
}

fn rename_when_detected_within(
    timeout: Duration,
    mut rename: impl FnMut() -> Rename,
    mut elapsed: impl FnMut() -> Duration,
    mut sleep: impl FnMut(Duration),
) -> Result<(), String> {
    loop {
        match rename() {
            Rename::Final(result) => return result,
            Rename::Undetected(error) if elapsed() >= timeout => return Err(error),
            Rename::Undetected(_) => sleep(AGENT_DETECTION_POLL),
        }
    }
}

/// Refuse dispatch where the launch cannot run: on Windows the launcher needs the stock
/// Windows PowerShell. Checked at the board and CLI boundaries, before any worktree or
/// workspace is created.
pub fn ensure_platform_supported() -> Result<(), DispatchError> {
    #[cfg(windows)]
    if crate::net::windows_powershell_path().is_err() {
        return Err(DispatchError::UnsupportedPlatform(
            UNSUPPORTED_PLATFORM.into(),
        ));
    }
    Ok(())
}

/// Herdr agent name for a dispatched task, e.g. `t105-claude`. Assignees are lowercase
/// thread-style names; Herdr refuses dots and names over 32 characters, so dots become hyphens
/// and the assignee part is truncated to fit.
pub fn agent_name(number: u64, assignee: &str) -> String {
    const MAX: usize = 32;
    let prefix = format!("t{number}-");
    let room = MAX.saturating_sub(prefix.len());
    let profile: String = assignee.replace('.', "-").chars().take(room).collect();
    let name = format!("{prefix}{}", profile.trim_end_matches('-'));
    name.trim_end_matches('-').to_string()
}

/// The `{artifacts}` value: one line per artifact, `- <label>: <target>`, or `- <target>`
/// without a label. Empty when the task has none.
pub(super) fn rendered_artifacts(task: &Task) -> String {
    artifacts_text(&task.artifacts)
}

fn artifacts_text(artifacts: &[Artifact]) -> String {
    artifacts
        .iter()
        .map(|artifact| match artifact.distinct_label() {
            Some(label) => format!("- {label}: {}", artifact.target),
            None => format!("- {}", artifact.target),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn rendered_steps(task: &Task) -> String {
    steps_text(&task.steps)
}

fn steps_text(steps: &[Step]) -> String {
    steps
        .iter()
        .map(|step| format!("[{}] {}", if step.done { 'x' } else { ' ' }, step.text))
        .collect::<Vec<_>>()
        .join("\n")
}

/// What the owner approved, for the end of the prompt of an agent on another machine. The board may
/// say something else by the time the agent reads it there.
pub fn approved_brief(number: u64, brief: &Brief) -> String {
    let mut text = format!(
        "The owner approved T{number} as it is written here, and this is your brief. Where the \
         board says something else, go by this text.\n\nTitle: {}",
        brief.title
    );
    let mut add = |name: &str, what: String| {
        if !what.trim().is_empty() {
            text.push_str(&format!("\n\n{name}:\n{what}"));
        }
    };
    add("Notes", brief.notes.clone().unwrap_or_default());
    add("Steps", steps_text(&brief.steps));
    add("Artifacts", artifacts_text(&brief.artifacts));
    let after = brief.after.iter().map(|number| format!("T{number}"));
    add("Runs after", after.collect::<Vec<_>>().join(", "));
    text
}

/// Longest slug a dispatch name carries, before any `-2` collision suffix.
const SLUG_MAX: usize = 30;

/// Branch, worktree directory, and Herdr workspace label for a first dispatch, cut from one rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchNames {
    /// Git-safe title component, possibly empty (a title of only symbols).
    pub slug: String,
    /// Herdr workspace label: `T<n>` plus the title words the slug kept, `…` when cut.
    pub label: String,
}

impl DispatchNames {
    pub fn new(number: u64, title: &str) -> Self {
        let (slug, words) = cut_title(title);
        let label = if words.is_empty() {
            format!("T{number}")
        } else {
            format!("T{number} {words}")
        };
        Self { slug, label }
    }

    /// `tsk/t<n>-<slug>`, or `tsk/t<n>` for an empty slug; `attempt` above 1 appends `-<attempt>`.
    pub fn branch(&self, number: u64, attempt: u32) -> String {
        let mut branch = format!("tsk/t{number}");
        if !self.slug.is_empty() {
            branch.push('-');
            branch.push_str(&self.slug);
        }
        if attempt > 1 {
            branch.push_str(&format!("-{attempt}"));
        }
        branch
    }
}

/// The low 24 bits of the FNV-1a hash of `input`, in six hex digits.
pub(super) fn short_hash_hex(input: &str) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in input.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("{:06x}", hash & 0x00ff_ffff)
}

/// The number of the task that a dispatch named `branch` for.
pub(super) fn task_of_branch(branch: &str) -> Option<u64> {
    let number = branch.strip_prefix("tsk/t")?.split('-').next()?;
    number.parse().ok()
}

/// Label for a dispatch whose branch already exists (a cleaned record recreated by `--again`).
pub fn workspace_label(number: u64, title: &str) -> String {
    DispatchNames::new(number, title).label
}

/// Cuts the title into a slug and a label from one word list. Words are runs of alphanumeric
/// characters (any script); everything else separates them and becomes one `-`. Whole words are
/// kept while the lowercased slug stays within `SLUG_MAX` characters; a first word longer than
/// that is hard-cut at a character boundary. The label is the original title up to the end of
/// the last kept character, whitespace collapsed, with `…` only when something was cut.
pub(in crate::dispatch) fn cut_title(title: &str) -> (String, String) {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut slug = String::new();
    let mut slug_chars = 0;
    // Byte offset in `title` just past the last kept character.
    let mut kept_end = 0;
    let mut cut = false;
    for (start, word) in alphanumeric_words(&title) {
        let lower: String = word.chars().flat_map(char::to_lowercase).collect();
        let joined = slug_chars + usize::from(slug_chars > 0) + lower.chars().count();
        if joined <= SLUG_MAX {
            if slug_chars > 0 {
                slug.push('-');
            }
            slug.push_str(&lower);
            slug_chars = joined;
            kept_end = start + word.len();
            continue;
        }
        if slug_chars == 0 {
            for (offset, character) in word.char_indices() {
                let lowered: String = character.to_lowercase().collect();
                let width = lowered.chars().count();
                if slug_chars + width > SLUG_MAX {
                    break;
                }
                slug.push_str(&lowered);
                slug_chars += width;
                kept_end = start + offset + character.len_utf8();
            }
        }
        cut = true;
        break;
    }
    let label = if cut {
        format!("{}…", title[..kept_end].trim_end())
    } else {
        title
    };
    (slug, label)
}

/// Maximal runs of alphanumeric characters with their byte offsets.
fn alphanumeric_words(text: &str) -> Vec<(usize, &str)> {
    let mut words = Vec::new();
    let mut start = None;
    for (offset, character) in text.char_indices() {
        match (character.is_alphanumeric(), start) {
            (true, None) => start = Some(offset),
            (false, Some(begin)) => {
                words.push((begin, &text[begin..offset]));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(begin) = start {
        words.push((begin, &text[begin..]));
    }
    words
}

/// Collision suffixes tried before dispatch gives up (`-2` through this).
const MAX_NAME_ATTEMPT: u32 = 99;

/// First of `tsk/t<n>-<slug>`, `…-2`, `…-3` that no branch or worktree holds. A failed check
/// refuses: guessing could hand the agent someone else's branch.
pub(super) fn free_branch(
    host: &mut impl caps::GitBackend,
    project: &Path,
    names: &DispatchNames,
    number: u64,
) -> Result<String, DispatchError> {
    for attempt in 1..=MAX_NAME_ATTEMPT {
        let branch = names.branch(number, attempt);
        if !host
            .branch_taken(project, &branch)
            .map_err(DispatchError::Host)?
        {
            return Ok(branch);
        }
    }
    Err(DispatchError::Host(format!(
        "no free branch name: {} through -{MAX_NAME_ATTEMPT} exist",
        names.branch(number, 1)
    )))
}
