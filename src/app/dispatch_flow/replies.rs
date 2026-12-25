use crate::dispatch::{self, DispatchHost, HostKind};
use crate::domain::{DomainState, HumanStatus};
use crate::ui::board::BoardModel;

use crate::app::cleanup::plural;

/// How the reply box's `ctrl+s` starts its task: `None` for an unassigned (or archived) task,
/// which unblocks to ready as before.
pub(in crate::app) fn reply_unblock_route(
    domain: &DomainState,
    model: &BoardModel,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Option<(uuid::Uuid, dispatch::StartRoute, dispatch::AgentCheck)> {
    let id = model.reply_task_id()?;
    let task = domain.get(id)?;
    if task.agent_assignee().is_none() || task.archived {
        return None;
    }
    let (route, check) =
        dispatch::start_route_checked(domain, task, crate::domain::OWNER, host_kind, host);
    Some((id, route, check))
}

/// Send `id`'s dispatched agent what the record this `ctrl+s` closed owes it, once the start
/// is durable: every reply (or feedback entry) you left on that block or review round, the
/// one just saved included, then a round's failed checks. An empty record sends the unblock
/// or send-back alone. Says on the status row how it went; nothing is sent when `check` found
/// no live dispatch.
pub(in crate::app) fn deliver_reply_after_start(
    domain: &DomainState,
    model: &mut BoardModel,
    id: uuid::Uuid,
    check: &dispatch::AgentCheck,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) {
    let Some(task) = domain.get(id) else {
        return;
    };
    if task.agent_assignee().is_none() {
        return;
    }
    let message = dispatch::closing_message(task).unwrap_or(dispatch::ClosingMessage {
        label: "unblocked",
        noun: "reply".to_string(),
        text: None,
        entries: 0,
    });
    let job = dispatch::ReplyJob {
        task: task.clone(),
        check: Some(check.clone()),
        message,
        status: "started",
        host_kind,
    };
    if let Some(line) = begin_deliveries(model, vec![job], false, host) {
        model.set_message(line);
    }
}

/// Hand `jobs` to the host's delivery worker. A host that sends inline has the status-row line
/// now; otherwise the board tracks the deliveries until [`land_replies`] posts it.
fn begin_deliveries(
    model: &mut BoardModel,
    jobs: Vec<dispatch::ReplyJob>,
    closing: bool,
    host: &mut impl DispatchHost,
) -> Option<String> {
    if jobs.is_empty() {
        return None;
    }
    let batch = host.begin_replies(jobs);
    let (landed, finished) = batch.take_landed();
    let line = delivery_line(&landed, closing);
    if !finished {
        model.begin_replies(crate::ui::board::ReplyRun {
            batch,
            closing,
            landed,
        });
    }
    line
}

/// The status-row line for deliveries that ran: a reply's own line, or for closing messages
/// one line each, counted together when there are several.
fn delivery_line(outcomes: &[dispatch::ReplyOutcome], closing: bool) -> Option<String> {
    let line = |outcome: &dispatch::ReplyOutcome| {
        dispatch::delivery_message(
            outcome.status,
            &outcome.assignee,
            &outcome.message.noun,
            &outcome.delivery,
        )
    };
    match outcomes {
        [] => None,
        [one] => Some(line(one)),
        [first, ..] if !closing => Some(line(first)),
        many => {
            let mut summary = crate::app::ClosingSummary::default();
            for outcome in many {
                summary.add(outcome.status, &outcome.message, &outcome.delivery);
            }
            Some(summary.line())
        }
    }
}

/// Post the line of each delivery that landed off the event loop. One of several says how all
/// that landed so far went.
pub(in crate::app) fn land_replies(model: &mut BoardModel) {
    for (outcomes, closing) in model.take_landed_replies() {
        if let Some(line) = delivery_line(&outcomes, closing) {
            model.input_target_mut().set_message(line);
        }
    }
}

/// The tasks among `ids` that hold an open record and a dispatched agent, each with how many
/// records it has closed so far, so a delivery after the save knows this change closed one.
pub(in crate::app) fn closing_candidates(
    domain: &DomainState,
    ids: impl IntoIterator<Item = uuid::Uuid>,
) -> Vec<(uuid::Uuid, usize)> {
    ids.into_iter()
        .filter_map(|id| domain.get(id))
        .filter(|task| {
            task.block.is_some() && task.agent_assignee().is_some() && task.dispatch.is_some()
        })
        .map(|task| (task.id, task.past_blocks.len()))
        .collect()
}

/// After a status change outside the reply box lands: send each `candidates` task whose open
/// record this change closed what that record owes its running agent
/// ([`dispatch::closing_message`]). A block left for ready sends only when it holds replies;
/// a start always sends, as the box's `ctrl+s` does. Returns the status-row line saying how
/// it went, if anything was tried and the host sent inline; otherwise the line follows once
/// the sends land.
pub(in crate::app) fn deliver_closed_records(
    domain: &DomainState,
    model: &mut BoardModel,
    candidates: &[(uuid::Uuid, usize)],
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) -> Option<String> {
    let mut jobs = Vec::new();
    for (id, closed_before) in candidates {
        let Some(task) = domain.get(*id) else {
            continue;
        };
        let closed_now = task.past_blocks.len() == closed_before + 1
            && task
                .past_blocks
                .last()
                .is_some_and(|record| record.closed_by.as_deref() == Some(crate::domain::OWNER));
        let Some(message) = closed_now
            .then(|| dispatch::closing_message(task))
            .flatten()
        else {
            continue;
        };
        if task.status == HumanStatus::Ready && message.entries == 0 {
            continue;
        }
        if task.agent_assignee().is_none() {
            continue;
        }
        let status = if task.status == HumanStatus::Ready {
            "ready"
        } else {
            "started"
        };
        jobs.push(dispatch::ReplyJob {
            task: task.clone(),
            check: None,
            message,
            status,
            host_kind,
        });
    }
    begin_deliveries(model, jobs, true, host)
}

/// Several closing deliveries at once, counted for one status-row line.
#[derive(Default)]
pub(in crate::app) struct ClosingSummary {
    pub(in crate::app) status: &'static str,
    /// Agents a send-back reached, and the feedback entries it carried.
    pub(in crate::app) sent_back: (usize, usize),
    /// Agents an unblock reached, and the replies it carried.
    pub(in crate::app) unblocked: (usize, usize),
    pub(in crate::app) not_sent: usize,
}

impl ClosingSummary {
    pub(in crate::app) fn add(
        &mut self,
        status: &'static str,
        message: &dispatch::ClosingMessage,
        delivery: &dispatch::Delivery,
    ) {
        if self.status.is_empty() {
            self.status = status;
        }
        let kind = if message.label == "sent back" {
            &mut self.sent_back
        } else {
            &mut self.unblocked
        };
        if *delivery == dispatch::Delivery::Sent {
            kind.0 += 1;
            kind.1 += message.entries;
        } else {
            self.not_sent += 1;
        }
    }

    /// `started · sent back to 2 agents with 3 feedback entries · 2 replies sent to 1 agent ·
    /// 1 not sent, kept on its task`.
    pub(in crate::app) fn line(&self) -> String {
        let mut parts = vec![self.status.to_string()];
        let (agents, entries) = self.sent_back;
        if agents > 0 {
            parts.push(match entries {
                0 => format!("sent back to {}", plural(agents, "agent")),
                1 => format!(
                    "sent back to {} with 1 feedback entry",
                    plural(agents, "agent")
                ),
                entries => format!(
                    "sent back to {} with {entries} feedback entries",
                    plural(agents, "agent")
                ),
            });
        }
        let (agents, entries) = self.unblocked;
        if agents > 0 {
            parts.push(match entries {
                0 => format!("unblocked {}", plural(agents, "agent")),
                1 => format!("1 reply sent to {}", plural(agents, "agent")),
                entries => format!("{entries} replies sent to {}", plural(agents, "agent")),
            });
        }
        match self.not_sent {
            0 => {}
            1 => parts.push("1 not sent, kept on its task".to_string()),
            count => parts.push(format!("{count} not sent, kept on their tasks")),
        }
        parts.join(" · ")
    }
}
