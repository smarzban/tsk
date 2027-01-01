//! Closing messages, reply delivery, agent-name healing, and batch reply jobs.

use serde::{Deserialize, Serialize};
use std::path::Path;

use crate::domain::{AgentHost, Dispatch, EnvId, HumanStatus, Task};

use super::{
    caps,
    exec::AgentMessage,
    naming::agent_name,
    route::{ask_after_agent, other_host, AgentCheck, NO_LAUNCH_NO_HOST},
    system::git::normalize_windows_path,
    DispatchHost, HostKind, PaneAgent, PromptError, RenameError,
};

/// One message owed to a running agent, with what sending it needs, so it can be sent off the
/// board's event loop.
#[derive(Debug, Clone)]
pub struct ReplyJob {
    /// The task as saved by the change that closed its record.
    pub task: Task,
    /// What the start route found before that save; `None` asks right before sending.
    pub check: Option<AgentCheck>,
    pub message: ClosingMessage,
    /// The status the status-row line names: `started` or `ready`.
    pub status: &'static str,
    pub host_kind: HostKind,
}

impl ReplyJob {
    /// The joined machine the agent runs on, `None` for this one.
    pub fn env(&self) -> Option<&EnvId> {
        self.task.dispatch.as_ref()?.env.as_ref()
    }
}

/// How one [`ReplyJob`] went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyOutcome {
    pub status: &'static str,
    pub assignee: String,
    pub message: ClosingMessage,
    pub delivery: Delivery,
}

/// Send one job. With nothing to send (no live dispatch) it has no outcome.
pub fn run_reply_job(job: &ReplyJob, host: &mut impl DispatchHost) -> Option<ReplyOutcome> {
    let assignee = job.task.agent_assignee()?.to_string();
    let elsewhere = job.env().is_some();
    let check = match &job.check {
        // The board only looked at a link that was open. Here there is time to open one.
        Some(AgentCheck::Unreachable { .. }) if elsewhere => None,
        check => check.clone(),
    };
    let check = check.unwrap_or_else(|| ask_after_agent(&job.task, job.host_kind, host).1);
    let text = job.message.text.as_deref();
    let delivery = deliver_reply(&job.task, &check, job.message.label, text, host)?;
    Some(ReplyOutcome {
        status: job.status,
        assignee,
        message: job.message.clone(),
        delivery,
    })
}

/// How a reply delivery ended. Nothing here changes the task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Delivery {
    Sent,
    /// The agent waits on a permission prompt or question; nothing was sent.
    AgentWaiting,
    /// Herdr failed, before or during the send.
    Unreachable(String),
    /// The pane's agent is not the one tsk dispatched (another agent, or an unnamed one not in
    /// the pane labelled `t<n>-<profile>` inside the worktree); nothing was sent.
    NotInPane,
    /// tsk runs outside any host; nothing was sent.
    NoHost,
    /// The dispatch belongs to another host; nothing was sent.
    OtherHost(AgentHost),
    /// The owner did not approve it, or the machine of the agent refused, and why; nothing was sent.
    Refused(String),
}

/// The message a reply delivery submits: `[tsk T<n> <label>]`, then the reply this action
/// stored, if any. Multi-line text stays intact; Herdr submits it as one message.
pub fn delivery_text(number: u64, label: &str, reply: Option<&str>) -> String {
    match reply.map(str::trim).filter(|reply| !reply.is_empty()) {
        Some(reply) => format!("[tsk T{number} {label}] {reply}"),
        None => format!("[tsk T{number} {label}]"),
    }
}

/// Deliver `reply` (the text this action stored, or nothing) to `task`'s dispatched agent,
/// when `check` found one. The live agent must carry the name dispatch gave it
/// ([`agent_name`]), both in `check` and again just before the send, so an answer never
/// reaches another agent that took over the pane. A Herdr agent that lost its name (a server
/// restart clears it) is named again first, only when [`heal_agent_name`] finds it in the
/// pane labelled for this dispatch, inside its worktree. `None` when no delivery applies (no live dispatch). Sends at most once and
/// never retries.
pub fn deliver_reply(
    task: &Task,
    check: &AgentCheck,
    label_text: &str,
    reply: Option<&str>,
    host: &mut impl DispatchHost,
) -> Option<Delivery> {
    let number = task.number?;
    let expected = agent_name(number, task.agent_assignee()?);
    let record = task.dispatch.as_ref();
    let herdr = record.is_some_and(|record| record.host == AgentHost::Herdr);
    match check {
        AgentCheck::NotChecked => None,
        AgentCheck::NoHost => Some(Delivery::NoHost),
        AgentCheck::OtherHost(host) => Some(Delivery::OtherHost(*host)),
        AgentCheck::Unreachable { reason } => Some(Delivery::Unreachable(reason.clone())),
        AgentCheck::Running {
            name: Some(name), ..
        } if *name != expected => Some(Delivery::NotInPane),
        AgentCheck::Running { name: None, .. } if !herdr => Some(Delivery::NotInPane),
        AgentCheck::Running { pane, label, .. } => {
            let record = record?;
            let message = AgentMessage {
                record: record.clone(),
                agent: expected,
                pane: pane.clone(),
                label: label.clone(),
                text: delivery_text(number, label_text, reply),
            };
            let mut machine =
                host.router()
                    .on(record.env.as_ref(), host, HostKind::of(record.host));
            Some(machine.deliver(&message))
        }
    }
}

/// Send `message` to its agent on this machine, once its pane still holds it.
pub(super) fn deliver_here(message: &AgentMessage, host: &mut impl DispatchHost) -> Delivery {
    let AgentMessage {
        record,
        agent: expected,
        pane,
        label,
        text,
    } = message;
    let herdr = record.host == AgentHost::Herdr;
    // The route was read before the save: confirm the pane still holds this agent. A host that
    // reads the name with the agent's state right before its send does both in that one read.
    if !herdr {
        if let Some(sent) = host.prompt_if_named(pane, expected, text) {
            return prompt_delivery(sent);
        }
    }
    let healed = match host.pane_agent(pane) {
        Ok(PaneAgent::Present { name: Some(name) }) if name == *expected => false,
        Ok(PaneAgent::Present { name: None }) if herdr => {
            match heal_agent_name(record, pane, expected, host) {
                Ok(()) => true,
                Err(delivery) => return delivery,
            }
        }
        Ok(_) => return Delivery::NotInPane,
        Err(reason) => return Delivery::Unreachable(reason),
    };
    let delivery = prompt_delivery(host.prompt_named(pane, expected, text));
    // The route's pane list already showed a label: no pane to label.
    if delivery == Delivery::Sent && herdr && !healed && label.is_none() {
        backfill_pane_label(pane, expected, host);
    }
    delivery
}

/// What a prompt's outcome means for a delivery.
fn prompt_delivery(sent: Result<(), PromptError>) -> Delivery {
    match sent {
        Ok(()) => Delivery::Sent,
        Err(PromptError::AgentBlocked) => Delivery::AgentWaiting,
        Err(PromptError::NotInPane) => Delivery::NotInPane,
        Err(PromptError::Failed(reason)) => Delivery::Unreachable(reason),
    }
}

/// Whether the unnamed Herdr agent in `pane` is where the agent of `record` was: the pane has the
/// label `expected` and works inside the recorded worktree. See [`heal_agent_name`].
pub(super) fn sits_where_dispatched(
    record: &Dispatch,
    pane: &str,
    expected: &str,
    host: &mut impl DispatchHost,
) -> Result<bool, String> {
    let anchor = host.pane_anchor(pane)?;
    let inside = anchor
        .cwd
        .as_deref()
        .is_some_and(|cwd| path_within(Path::new(cwd), Path::new(&record.worktree)));
    Ok(inside && anchor.label.as_deref() == Some(expected))
}

/// Name the unnamed Herdr agent in `pane` `expected` again, after a server restart cleared
/// the name, only when it sits where this dispatch's agent was: its pane carries the label
/// `expected`, which tsk sets only once the agent held that name, and works inside the
/// recorded worktree. Like Rex's block label, this trusts the labelled pane: it cannot tell
/// the resumed agent from another unnamed agent started by hand in that same pane. The rename is one attempt (a name another agent holds refuses), and
/// the pane is read once more to confirm the name before anything is sent.
fn heal_agent_name(
    record: &Dispatch,
    pane: &str,
    expected: &str,
    host: &mut impl DispatchHost,
) -> Result<(), Delivery> {
    if !sits_where_dispatched(record, pane, expected, host).map_err(Delivery::Unreachable)? {
        return Err(Delivery::NotInPane);
    }
    match host.rename_agent(pane, expected) {
        Ok(()) => {}
        Err(RenameError::Refused(_)) => return Err(Delivery::NotInPane),
        Err(RenameError::Failed(reason)) => return Err(Delivery::Unreachable(reason)),
    }
    match host.pane_agent(pane) {
        Ok(PaneAgent::Present { name: Some(name) }) if name == expected => Ok(()),
        Ok(_) => Err(Delivery::NotInPane),
        Err(reason) => Err(Delivery::Unreachable(reason)),
    }
}

/// After a send to the Herdr agent named `expected`, label its pane `expected` when it has no
/// label yet: a dispatch from before tsk labelled panes gains the label a later server restart
/// needs. A pane labelled otherwise keeps its label. Best effort.
fn backfill_pane_label(pane: &str, expected: &str, host: &mut impl caps::TerminalHost) {
    if host
        .pane_anchor(pane)
        .is_ok_and(|anchor| anchor.label.is_none())
    {
        let _ = host.label_pane(pane, expected);
    }
}

/// Whether `inner` is `outer` or inside it, both existing directories, resolved first (Herdr
/// reports a canonical cwd, while the record keeps the path as dispatch made it). A path that
/// is gone, such as a deleted worktree a stale cwd still names, is never inside.
pub(super) fn path_within(inner: &Path, outer: &Path) -> bool {
    let resolve = |path: &Path| {
        path.canonicalize()
            .ok()
            .filter(|resolved| resolved.is_dir())
    };
    let (Some(inner), Some(outer)) = (resolve(inner), resolve(outer)) else {
        return false;
    };
    if cfg!(windows) {
        let (inner, outer) = (
            normalize_windows_path(&inner.to_string_lossy()),
            normalize_windows_path(&outer.to_string_lossy()),
        );
        inner == outer || inner.starts_with(&format!("{}\\", outer.trim_end_matches('\\')))
    } else {
        inner.starts_with(&outer)
    }
}

/// The status-row line for a reply-and-start (or an unblock to ready) that delivered, or
/// tried to. `status` is the task's new status; `noun` names what was sent: `reply` for an
/// unblock, `feedback` for a send-back, counted when there was more than one
/// ([`ClosingMessage::noun`]).
pub fn delivery_message(status: &str, assignee: &str, noun: &str, delivery: &Delivery) -> String {
    match delivery {
        Delivery::Sent => format!("{status} · {noun} sent to @{assignee}"),
        Delivery::AgentWaiting => {
            format!("{status} · @{assignee} is waiting on a prompt; {noun} kept on the task")
        }
        Delivery::Unreachable(_) => {
            format!("{status} · could not reach @{assignee}; {noun} kept on the task")
        }
        Delivery::NotInPane => format!(
            "{status} · {noun} not sent: @{assignee} is not in its pane; {noun} kept on the task"
        ),
        Delivery::NoHost => format!("{status} · {noun} not sent: {NO_LAUNCH_NO_HOST}"),
        Delivery::OtherHost(host) => {
            format!("{status} · {noun} not sent: {}", other_host(*host, "reply"))
        }
        Delivery::Refused(why) => format!("{status} · {noun} kept on the task, not sent: {why}"),
    }
}

/// What a status change that closed a task's block or review round sends its running agent:
/// oldest first, saved feedback on a block, or maintainer feedback and reviewer replies on a
/// sent-back review round. Each record closes once, so each entry is delivered once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosingMessage {
    /// `sent back` or `unblocked`.
    pub label: &'static str,
    /// `feedback` or `reply`, counted when there is more than one: `2 feedback entries`,
    /// `3 replies`.
    pub noun: String,
    /// The body after `[tsk T<n> <label>]`, if any.
    pub text: Option<String>,
    /// How many entries `text` carries.
    pub entries: usize,
}

/// The message owed for the record `task` last closed: a review round sent back (it went to
/// started), or a block that went to started or ready. `None` while a record is open, or when
/// the last one closed some other way. The caller makes sure its own action closed it.
pub fn closing_message(task: &Task) -> Option<ClosingMessage> {
    if task.block.is_some() {
        return None;
    }
    let record = task.past_blocks.last()?;
    if record.is_review() {
        (record.resolution == Some(crate::domain::Resolution::SentBack)).then(|| {
            let entries = record.send_back_entries(task.agent_assignee());
            let refs: Vec<&str> = entries.iter().map(String::as_str).collect();
            let count = entries.len();
            let noun = match count {
                0 | 1 => "feedback".to_string(),
                count => format!("{count} feedback entries"),
            };
            ClosingMessage {
                label: "sent back",
                noun,
                text: send_back_text(&refs, &record.failed_checks()),
                entries: count,
            }
        })
    } else {
        let entries = record.owner_entries();
        let count = entries.len();
        let noun = match count {
            0 | 1 => "reply".to_string(),
            count => format!("{count} replies"),
        };
        matches!(task.status, HumanStatus::Started | HumanStatus::Ready).then(|| ClosingMessage {
            label: "unblocked",
            noun,
            text: numbered_entries(&entries),
            entries: count,
        })
    }
}

/// One entry as is; several numbered, one per line: `1. …` then `2. …`.
fn numbered_entries(entries: &[&str]) -> Option<String> {
    let entries = entries
        .iter()
        .map(|entry| entry.trim())
        .filter(|entry| !entry.is_empty())
        .collect::<Vec<_>>();
    match entries.as_slice() {
        [] => None,
        [entry] => Some(entry.to_string()),
        entries => Some(
            entries
                .iter()
                .enumerate()
                .map(|(index, entry)| format!("{}. {entry}", index + 1))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
    }
}

/// The message a send-back delivers: the round's feedback entries, then its failed checks.
pub fn send_back_text(feedback: &[&str], failed: &[&str]) -> Option<String> {
    let numbered = feedback
        .iter()
        .filter(|entry| !entry.trim().is_empty())
        .count()
        > 1;
    let feedback = numbered_entries(feedback);
    let failed = (!failed.is_empty()).then(|| format!("Failed checks: {}", failed.join("; ")));
    match (feedback, failed) {
        // Numbered entries end on their own line; one entry runs on as before.
        (Some(feedback), Some(failed)) if numbered => Some(format!("{feedback}\n{failed}")),
        (Some(feedback), Some(failed)) => Some(format!("{feedback} {failed}")),
        (Some(feedback), None) => Some(feedback),
        (None, failed) => failed,
    }
}
