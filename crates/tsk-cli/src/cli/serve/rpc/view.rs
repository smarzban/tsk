//! What a device gets to see. Nothing of the store crosses as it is: each view names what it takes
//! from a record and what it leaves out, so a new field does not compile before that is decided.
//!
//! Left out for everyone, the owner too: how an agent was started (its command line, which holds
//! the prompt), where it runs in the terminal host, and every value of `config.toml` but names.

use std::collections::{BTreeSet, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::device::Role;
use crate::devices::Device;
use crate::dispatch::{released_message, Released, ReleasedStart};
use crate::domain::{
    AgentHost, Artifact, AssigneeKind, Block, BlockOn, Checkout, CheckoutMode, Dispatch,
    DomainState, EnvId, EnvRecord, HumanStatus, ProjectRecord, ProvenanceOrigin, RepositoryOrigin,
    SignedManifest, Step, Task, TaskEvent, TaskScope, UndoEntry,
};

/// Who looks: what they may see depends on nothing they say.
#[derive(Debug, Clone)]
pub(super) struct Viewer {
    pub(super) role: Role,
    /// The machine the device is on the board.
    pub(super) machine: EnvId,
}

impl Viewer {
    pub(super) fn of(device: &Device) -> Self {
        Self {
            role: device.role,
            machine: device.machine(),
        }
    }

    /// Whether `task` is this device's to work on: its agent runs there, or it is sent there. A
    /// project that is only on that machine does not make its tasks the device's.
    pub(super) fn works_on(&self, task: &Task) -> bool {
        let on = match &task.dispatch {
            Some(run) if !run.cleaned => &run.env,
            _ => &task.env,
        };
        on.as_ref() == Some(&self.machine)
    }

    /// The tasks it may see. A worker sees what its own wait for as well, and changes only its own.
    pub(super) fn sees(&self, state: &DomainState) -> Seen {
        if self.role != Role::Worker {
            return Seen::Board {
                notices: self.role == Role::Owner,
            };
        }
        let mut seen = HashSet::new();
        for task in state.tasks() {
            if !is_live(task) || task.is_notice() || !self.works_on(task) {
                continue;
            }
            seen.insert(task.id);
            let numbered = task.after.iter().filter_map(|n| state.task_by_number(*n));
            let named = task.after_ids.iter().filter_map(|id| state.get(*id));
            let waited_on = numbered.chain(named).filter(|task| is_live(task));
            seen.extend(waited_on.map(|task| task.id));
        }
        let shown = state.tasks().iter().filter(|task| seen.contains(&task.id));
        Seen::Only {
            numbers: shown.filter_map(|task| task.number).collect(),
            ids: seen,
        }
    }
}

/// Which tasks there are for someone.
pub(super) enum Seen {
    Board {
        notices: bool,
    },
    Only {
        ids: HashSet<Uuid>,
        numbers: HashSet<u64>,
    },
}

impl Seen {
    pub(super) fn has(&self, task: &Task) -> bool {
        is_live(task)
            && match self {
                Self::Board { notices } => *notices || !task.is_notice(),
                Self::Only { ids, .. } => ids.contains(&task.id),
            }
    }

    /// Whether the task `number` may be named. One that is not on the board says nothing.
    fn has_number(&self, number: u64) -> bool {
        match self {
            Self::Board { .. } => true,
            Self::Only { numbers, .. } => numbers.contains(&number),
        }
    }

    fn has_id(&self, state: &DomainState, id: Uuid) -> bool {
        self.is_whole_board() || state.get(id).is_some_and(|task| self.has(task))
    }

    pub(super) fn is_whole_board(&self) -> bool {
        matches!(self, Self::Board { .. })
    }
}

fn is_live(task: &Task) -> bool {
    !task.soft_deleted
}

/// The board as one device sees it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BoardView {
    /// Names this state of the board. It says nothing about which of two is newer.
    pub(crate) version: String,
    /// Its place among the copies that were made for this device: of two, the higher one is newer.
    /// 0 when Home could not number it, which is older than any other.
    pub(crate) revision: u64,
    /// Which history of the board it is part of.
    pub(crate) generation: Uuid,
    pub(crate) you: DeviceView,
    /// Who a change of this device is recorded as made by, when no agent makes it.
    pub(crate) signs: String,
    /// How the owner's handle reads. Absent for `you`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) owner: Option<String>,
    pub(crate) tasks: Vec<TaskView>,
    /// The number the next new task gets. For whoever may add one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) next_number: Option<u64>,
    pub(crate) projects: Vec<ProjectView>,
    /// The machines the board knows.
    pub(crate) machines: Vec<MachineView>,
    /// The names of the agent profiles a task can be assigned to. None for a worker.
    pub(crate) agents: Vec<String>,
    /// For the owner only, like `undo`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) hidden_assignees: Vec<String>,
    /// What can be undone, the latest last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) undo: Vec<UndoView>,
}

/// The device that asks, as Home has it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeviceView {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) role: Role,
    pub(crate) runner: bool,
    /// What it is called where a task, a checkout or a dispatch names a machine.
    pub(crate) machine: EnvId,
}

impl DeviceView {
    pub(super) fn of(device: &Device) -> Self {
        let Device {
            id,
            name,
            role,
            runner,
            digest: _,
            runner_digest: _,
            runner_link: _,
            generation: _,
            created: _,
            last_seen: _,
            revoked: _,
        } = device;
        Self {
            id: *id,
            name: name.clone(),
            role: *role,
            runner: *runner,
            machine: device.machine(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MachineView {
    pub(crate) id: EnvId,
    pub(crate) name: String,
}

/// One task. Its parts hold what people and agents wrote on it, and nothing of a launch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TaskView {
    pub(crate) id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) number: Option<u64>,
    /// The number of a notice, which has no `number`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) notice: Option<u64>,
    /// Moves with every change of the task. A change may say which one it was made on.
    pub(crate) revision: Uuid,
    pub(crate) title: String,
    pub(crate) notes: Option<String>,
    pub(crate) thread: Option<String>,
    pub(crate) assignee: Option<String>,
    pub(crate) assignee_kind: AssigneeKind,
    pub(crate) base: Option<String>,
    /// The machine it is sent to. Absent leaves it to its project.
    pub(crate) machine: Option<EnvId>,
    /// Where its agent works. Absent leaves it to the settings of the machine that launches it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) checkout: Option<CheckoutMode>,
    pub(crate) due: Option<String>,
    pub(crate) dispatch: Option<DispatchView>,
    pub(crate) after: Vec<u64>,
    pub(crate) after_ids: Vec<Uuid>,
    pub(crate) status: HumanStatus,
    pub(crate) block: Option<Block>,
    pub(crate) past_blocks: Vec<Block>,
    pub(crate) scope: TaskScope,
    pub(crate) provenance: ProvenanceOrigin,
    pub(crate) history: Vec<TaskEvent>,
    pub(crate) steps: Vec<Step>,
    pub(crate) artifacts: Vec<Artifact>,
    pub(crate) archived: bool,
    /// Moves up with every change to what an agent would be launched with.
    #[serde(default)]
    pub(crate) execution_generation: u64,
    /// The prerequisite after which it waits for the owner's approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) paused_after: Option<u64>,
    /// For the owner only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) approval: Option<SignedManifest>,
    #[serde(with = "crate::domain::time_serde")]
    pub(crate) created_at: SystemTime,
    #[serde(with = "crate::domain::time_serde")]
    pub(crate) updated_at: SystemTime,
}

impl TaskView {
    /// `task` of `state` as `viewer` sees it, who sees `seen` of the board.
    pub(super) fn of(task: &Task, viewer: &Viewer, state: &DomainState, seen: &Seen) -> Self {
        let mut view = Self::whole(task, viewer);
        view.leave_out_hidden(state, seen);
        view
    }

    /// Name no task that is hidden: neither what it runs after nor whom it waits on, now or before.
    fn leave_out_hidden(&mut self, state: &DomainState, seen: &Seen) {
        if seen.is_whole_board() {
            return;
        }
        self.after.retain(|number| seen.has_number(*number));
        self.paused_after = self.paused_after.filter(|number| seen.has_number(*number));
        self.after_ids.retain(|id| seen.has_id(state, *id));
        let details = self.history.iter_mut();
        let details = details.filter_map(|event| event.detail.as_mut());
        let mut on: Vec<&mut BlockOn> = Vec::new();
        for detail in details {
            detail.after = detail.after.filter(|number| seen.has_number(*number));
            on.extend(detail.on_from.iter_mut().chain(&mut detail.on_to));
        }
        let records = self.past_blocks.iter_mut().chain(&mut self.block);
        on.extend(records.map(|record| &mut record.on));
        for on in on {
            if matches!(on, BlockOn::Task(number) if !seen.has_number(*number)) {
                *on = BlockOn::Other("another task".into());
            }
        }
    }

    fn whole(task: &Task, viewer: &Viewer) -> Self {
        let Task {
            id,
            number,
            // Home has numbers.
            handle: _,
            notice,
            revision,
            merge_base_revision: _,
            title,
            notes,
            thread,
            assignee,
            assignee_kind,
            base,
            env,
            checkout,
            due,
            dispatch,
            after,
            after_ids,
            status,
            block,
            past_blocks,
            scope,
            provenance,
            history,
            steps,
            artifacts,
            // A deleted task is not shown at all.
            soft_deleted: _,
            archived,
            execution_generation,
            paused_after,
            approval,
            created_at,
            updated_at,
        } = task;
        Self {
            id: *id,
            number: *number,
            notice: notice.as_ref().and_then(|notice| notice.number),
            revision: *revision,
            title: title.clone(),
            notes: notes.clone(),
            thread: thread.clone(),
            assignee: assignee.clone(),
            assignee_kind: *assignee_kind,
            base: base.clone(),
            machine: env.clone(),
            checkout: *checkout,
            due: due.clone(),
            dispatch: dispatch.as_ref().map(|run| DispatchView::of(run, viewer)),
            after: after.clone(),
            after_ids: after_ids.clone(),
            status: *status,
            block: block.clone(),
            past_blocks: past_blocks.clone(),
            scope: scope.clone(),
            provenance: *provenance,
            history: history.clone(),
            steps: steps.clone(),
            artifacts: artifacts.clone(),
            archived: *archived,
            execution_generation: *execution_generation,
            paused_after: *paused_after,
            approval: approval.clone().filter(|_| viewer.role == Role::Owner),
            created_at: *created_at,
            updated_at: *updated_at,
        }
    }
}

/// `task`, which the device `you` keeps, with no more than Home shows it now. `board` is the last one
/// that came from there: the role of the device may have been another one when the task was kept.
pub(in crate::cli) fn as_seen_by(
    you: &DeviceView,
    board: &DomainState,
    mut task: TaskView,
) -> TaskView {
    let viewer = Viewer {
        role: you.role,
        machine: you.machine.clone(),
    };
    task.leave_out_hidden(board, &viewer.sees(board));
    if let Some(run) = &mut task.dispatch {
        if !viewer.may_know(run.machine.as_ref()) {
            run.worktree = None;
        }
    }
    task
}

/// That an agent was launched, and what it works on. Not how.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DispatchView {
    pub(crate) branch: String,
    pub(crate) base: Option<String>,
    pub(crate) base_commit: Option<String>,
    pub(crate) host: AgentHost,
    #[serde(with = "crate::domain::time_serde")]
    pub(crate) at: SystemTime,
    pub(crate) cleaned: bool,
    /// The machine it runs on, absent for Home.
    pub(crate) machine: Option<EnvId>,
    /// For the machine it is on, and for the owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) worktree: Option<String>,
    /// The request that launched it, by which the owner approves what is done to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) operation_id: Option<Uuid>,
}

impl DispatchView {
    fn of(run: &Dispatch, viewer: &Viewer) -> Self {
        let Dispatch {
            // The command line, with the prompt and whatever the profile puts there.
            argv: _,
            worktree,
            branch,
            base,
            // How Home finds the base again, and its agent.
            base_ref: _,
            base_commit,
            base_remote: _,
            host,
            session: _,
            at,
            cleaned,
            env,
            operation_id,
        } = run;
        Self {
            branch: branch.clone(),
            base: base.clone(),
            base_commit: base_commit.clone(),
            host: *host,
            at: *at,
            cleaned: *cleaned,
            machine: env.clone(),
            worktree: viewer.may_know(env.as_ref()).then(|| worktree.clone()),
            operation_id: operation_id.filter(|_| viewer.role == Role::Owner),
        }
    }
}

impl Viewer {
    /// Whether it may know a path on the machine `on`, `None` being Home.
    fn may_know(&self, on: Option<&EnvId>) -> bool {
        self.role == Role::Owner || on == Some(&self.machine)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectView {
    /// What tasks and changes call it.
    pub(crate) key: String,
    /// What people call it.
    pub(crate) name: String,
    pub(crate) title: Option<String>,
    pub(crate) archived: bool,
    /// What it is a clone of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) origin: Option<RepositoryOrigin>,
    /// Where its tasks run when they name no machine. Absent for Home.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) runs_on: Option<EnvId>,
    pub(crate) checkouts: Vec<CheckoutView>,
}

/// A machine that has the project, absent for Home.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckoutView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) machine: Option<EnvId>,
    /// For that machine, and for the owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) path: Option<String>,
}

impl ProjectView {
    pub(super) fn of(state: &DomainState, key: &str, viewer: &Viewer) -> Self {
        let nothing = ProjectRecord::default();
        let record = state.projects().get(key).unwrap_or(&nothing);
        let ProjectRecord {
            archived,
            title,
            checkouts,
            local_checkouts,
            origin,
            default_env,
        } = record;
        let all = |on: Option<&EnvId>, there: &[Checkout]| -> Vec<CheckoutView> {
            let there = there.iter().map(|checkout| CheckoutView {
                machine: on.cloned(),
                path: viewer.may_know(on).then(|| checkout.path.clone()),
            });
            there.collect()
        };
        let mut shown = all(None, local_checkouts);
        for (on, there) in checkouts {
            if viewer.role != Role::Worker || *on == viewer.machine {
                shown.extend(all(Some(on), there));
            }
        }
        // One without its path says only that the project is there. Once is enough.
        let mut seen = Vec::new();
        shown.retain(|checkout| {
            let new = !seen.contains(checkout);
            seen.push(checkout.clone());
            new
        });
        Self {
            key: key.to_string(),
            name: state.project_name(key),
            title: title.clone(),
            archived: *archived,
            origin: origin.as_ref().map(|it| it.repository.clone()),
            runs_on: default_env.clone(),
            checkouts: shown,
        }
    }
}

/// One thing the owner can take back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UndoView {
    /// Names it for whoever takes it back.
    pub(crate) entry: String,
    /// What was done, one word for each part of it.
    pub(crate) what: Vec<String>,
    pub(crate) tasks: Vec<Uuid>,
}

impl UndoView {
    /// All that can be undone, the latest last.
    pub(super) fn all(state: &DomainState) -> Vec<Self> {
        let entries = state.undo_entries();
        let named = entries.iter().enumerate().map(|(at, entry)| {
            // Which of several that are the same: a name hidden twice is hidden twice.
            let same = entries[..at].iter().filter(|before| *before == entry);
            let mut digest = DefaultHasher::new();
            (json!(entry).to_string(), same.count()).hash(&mut digest);
            Self::of(entry, format!("{:016x}", digest.finish()))
        });
        named.collect()
    }

    fn of(entry: &UndoEntry, name: String) -> Self {
        let word = |leaf: &UndoEntry| match leaf {
            UndoEntry::SoftDelete { .. } => "delete",
            UndoEntry::Complete { .. } => "done",
            UndoEntry::Assign { .. } => "assign",
            UndoEntry::SetBase { .. } => "base",
            UndoEntry::SetEnv { .. } => "machine",
            UndoEntry::SetCheckout { .. } => "checkout",
            UndoEntry::Block { .. } => "hand-back",
            UndoEntry::Start { .. } => "start",
            UndoEntry::Status { .. } => "status",
            UndoEntry::Steps { .. } => "steps",
            UndoEntry::Artifacts { .. } => "artifacts",
            UndoEntry::EditRecord { .. } => "record",
            UndoEntry::Archive { .. } => "archive",
            UndoEntry::SetAfter { .. } => "after",
            UndoEntry::SetOn { .. } => "on",
            UndoEntry::HideAssignee { .. } => "hide-assignee",
            UndoEntry::ShowAssignee { .. } => "show-assignee",
            UndoEntry::ProjectTitle { .. } => "project-title",
            UndoEntry::Batch { .. } => "batch",
        };
        let leaves = entry.leaf_entries();
        let mut tasks: Vec<Uuid> = Vec::new();
        for (id, _) in entry.targets() {
            if !tasks.contains(&id) {
                tasks.push(id);
            }
        }
        Self {
            entry: name,
            what: leaves.into_iter().map(|leaf| word(leaf).into()).collect(),
            tasks,
        }
    }
}

/// What goes with the board from beside its store.
pub(super) struct Beside<'a> {
    pub(super) version: String,
    pub(super) revision: u64,
    pub(super) generation: Uuid,
    pub(super) signs: String,
    pub(super) owner: Option<String>,
    pub(super) agents: Vec<String>,
    pub(super) device: &'a Device,
}

pub(super) fn board(state: &DomainState, viewer: &Viewer, beside: Beside<'_>) -> BoardView {
    let seen = viewer.sees(state);
    let is_owner = viewer.role == Role::Owner;
    let machines = state.environments().iter();
    let machines = machines.filter(|(id, _)| seen.is_whole_board() || **id == viewer.machine);
    let hidden = state.hidden_assignees().iter().filter(|_| is_owner);
    BoardView {
        version: beside.version,
        revision: beside.revision,
        generation: beside.generation,
        you: DeviceView::of(beside.device),
        signs: beside.signs,
        owner: beside.owner,
        tasks: state
            .tasks()
            .iter()
            .filter(|task| seen.has(task))
            .map(|task| TaskView::of(task, viewer, state, &seen))
            .collect(),
        next_number: (viewer.role >= Role::Editor).then(|| state.next_task_number()),
        projects: projects(state, viewer),
        machines: machines
            .map(|(id, record)| {
                let EnvRecord {
                    name,
                    applied_seq: _,
                    link: _,
                    last: _,
                } = record;
                MachineView {
                    id: id.clone(),
                    name: name.clone(),
                }
            })
            .collect(),
        agents: match seen.is_whole_board() {
            true => beside.agents,
            false => Vec::new(),
        },
        hidden_assignees: hidden.cloned().collect(),
        undo: match is_owner {
            true => UndoView::all(state),
            false => Vec::new(),
        },
    }
}

/// The projects of the tasks it sees, and all the others for whoever sees the whole board.
pub(super) fn projects(state: &DomainState, viewer: &Viewer) -> Vec<ProjectView> {
    let seen = viewer.sees(state);
    let tasks = state.tasks().iter().filter(|task| seen.has(task));
    let mut keys: BTreeSet<&str> = tasks
        .filter_map(|task| match &task.scope {
            TaskScope::Project { path } => Some(path.as_str()),
            TaskScope::Global => None,
        })
        .collect();
    if seen.is_whole_board() {
        keys.extend(state.projects().keys().map(String::as_str));
    }
    let keys = keys.into_iter();
    keys.map(|key| ProjectView::of(state, key, viewer))
        .collect()
}

/// Who is connected.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PresentView {
    /// These are all of them. Not so where one is asked that knows of its own link only, or that
    /// does not tell of the others.
    pub(crate) complete: bool,
    pub(crate) here: Vec<PresenceView>,
}

/// A device that is connected.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PresenceView {
    pub(crate) device: DeviceView,
    /// The version of tsk it says it runs.
    pub(crate) tsk: String,
    /// When it last sent anything, in Unix seconds.
    pub(crate) last_seen: u64,
}

/// A task that a completion moved on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReleasedView {
    pub(crate) number: u64,
    /// The one whose completion did.
    pub(crate) after: u64,
    /// False when it stays ready: its agent starts only from Home, by the owner.
    pub(crate) started: bool,
    /// It stays ready until the owner approves it for the machine its agent runs on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) needs_approval: bool,
}

/// Where a released task runs, for who is not told which one that is.
pub(crate) const ANOTHER_MACHINE: &str = "another machine";

/// What a completion moved on, and one line that says so.
pub(super) fn released(all: &[Released]) -> (Vec<ReleasedView>, Option<String>) {
    let views = all.iter().map(|released| ReleasedView {
        number: released.number,
        after: released.after,
        started: matches!(
            released.start,
            ReleasedStart::Started
                | ReleasedStart::NoLaunch(_)
                | ReleasedStart::AgentGone(_)
                | ReleasedStart::Launching(_)
        ),
        needs_approval: matches!(released.start, ReleasedStart::NeedsApproval(_)),
    });
    // Which machine a task goes to is told with the task, to who may see that.
    let told = all.iter().cloned().map(|released| match released.start {
        ReleasedStart::NeedsApproval(_) => Released {
            start: ReleasedStart::NeedsApproval(ANOTHER_MACHINE.into()),
            ..released
        },
        _ => released,
    });
    (views.collect(), released_message(&told.collect::<Vec<_>>()))
}
