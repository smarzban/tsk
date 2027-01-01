//! What can be changed from another machine, and by which role. A change is typed: a field or a
//! kind of change that is not named here is refused before anything looks at the board.
//!
//! Nothing here launches an agent, prompts one or cleans up after one, whoever asks.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

use super::merge::TaskBase;
use crate::device::Role;
use crate::domain::{CheckState, CheckoutMode, EnvId, HumanStatus, SignedManifest};
use crate::transport::RpcError;

/// The most changes that are made at once, while the store waits for them.
pub(crate) const MAX_CHANGES: usize = 256;

/// The most entries of one list in a change, and the most checks and steps that are ticked at once.
pub(crate) const MAX_ITEMS: usize = 256;

/// The most entries of all lists together in the tasks that a change was made on. A task may have more
/// of one than a change may name at once: its steps and replies come one by one, over months.
pub(crate) const MAX_BASE_ITEMS: usize = 64 * MAX_CHANGES;

/// Changes to make together: all of them in one save, or none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Changes {
    /// The agent that makes them, when it is not a person. Home adds which device it is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) agent: Option<String>,
    /// The revision each of these tasks must still have. A position among checks, say, means
    /// something else once the task moved on.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) expect: BTreeMap<Uuid, Uuid>,
    pub(crate) changes: Vec<Change>,
}

/// Changes that a device made while Home was away, sent once it is there again. The same one may
/// come more than once, when its answer was lost: it is made once.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Replay {
    pub(crate) operation_id: Uuid,
    /// Its place among those of the device, which sends the oldest first.
    pub(crate) seq: u64,
    /// The board it was made on, and by which device. All three are proven by the link as well: a
    /// change for any other board is never made on this one.
    pub(crate) home_id: EnvId,
    pub(crate) board_generation: Uuid,
    pub(crate) device_id: Uuid,
    /// The tasks that it changes, as they were before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) base: Vec<TaskBase>,
    pub(crate) changes: Changes,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Change {
    Add(NewTask),
    Edit(EditTask),
    Status(SetStatus),
    Steps(ChangeSteps),
    Checks(SetChecks),
    Artifact(ChangeArtifact),
    Reply(NewReply),
    Archive(SetArchived),
    /// Where this device has a project.
    Checkout(NewCheckout),
    Delete(OneTask),
    EditReply(EditReply),
    DeleteReply(OldReply),
    ProjectTitle(ProjectTitle),
    ProjectArchive(ProjectArchive),
    HideAssignee(HideAssignee),
    /// The owner signed what may be done for a task on another machine.
    Approve(Approve),
    Undo(Undo),
}

/// A task by its number or its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum TaskRef {
    Number(u64),
    Id(Uuid),
}

impl std::fmt::Display for TaskRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Number(number) => write!(f, "T{number}"),
            Self::Id(id) => write!(f, "{id}"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub(crate) struct NewTask {
    /// The id it has on the device, which may have named it already.
    pub(crate) id: Option<Uuid>,
    /// The number the device told people. Home gives numbers out: with another one it refuses,
    /// and the device asks again.
    pub(crate) number: Option<u64>,
    pub(crate) title: String,
    pub(crate) notes: Option<String>,
    /// The key of a project of the board. Without one it goes on the desk.
    pub(crate) project: Option<String>,
    pub(crate) thread: Option<String>,
    pub(crate) assignee: Option<String>,
    pub(crate) base: Option<String>,
    /// The machine it is for, by its name or its id.
    pub(crate) machine: Option<String>,
    /// Where its agent works.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) checkout: Option<CheckoutMode>,
    pub(crate) due: Option<String>,
    pub(crate) after: Vec<u64>,
    /// The tasks it runs after that the device knows no number of, by their ids.
    pub(crate) after_ids: Vec<Uuid>,
    pub(crate) steps: Vec<String>,
    /// The ids of its steps on the device, one for each. None at all leaves them to Home.
    pub(crate) step_ids: Vec<Uuid>,
    /// Whether it is ready at once.
    pub(crate) ready: bool,
    /// Give back the task that says the same instead of adding another one.
    pub(crate) once: bool,
}

/// A field that is absent stays as it is, and one that is `null` is cleared.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EditTask {
    pub(crate) task: TaskRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    #[serde(
        default,
        deserialize_with = "given",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) notes: Option<Option<String>>,
    /// Goes below the notes there are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) append_notes: Option<String>,
    /// `null` is the desk.
    #[serde(
        default,
        deserialize_with = "given",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) project: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "given",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) thread: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "given",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) assignee: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "given",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) base: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "given",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) machine: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "given",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) checkout: Option<Option<CheckoutMode>>,
    #[serde(
        default,
        deserialize_with = "given",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) due: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) after: Option<Vec<u64>>,
    /// Those it runs after that have no number on the device, by their ids. Absent leaves the ones
    /// there are, unless `after` takes every number away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) after_ids: Option<Vec<Uuid>>,
    /// Who its open block or review waits on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) on: Option<String>,
}

/// Tells `null` from a field that is not there.
fn given<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    from: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::deserialize(from).map(Some)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetStatus {
    pub(crate) task: TaskRef,
    pub(crate) status: HumanStatus,
    /// Start it although it still waits for others.
    #[serde(default)]
    pub(crate) force: bool,
    /// The id that the block or review has on the device, when this opens one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) record: Option<Uuid>,
    /// Why it is blocked, or what is up for review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) words: Option<Words>,
    /// These three would have Home work on the agent of the task. They are only here to be
    /// refused by name.
    #[serde(default)]
    pub(crate) again: bool,
    #[serde(default)]
    pub(crate) clean: bool,
    #[serde(default)]
    pub(crate) merge: bool,
}

/// What is absent stays as it is on a record that is open already.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub(crate) struct Words {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) why: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) needs: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) options: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) done: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) checks: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) next: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) on: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) artifacts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChangeSteps {
    pub(crate) task: TaskRef,
    pub(crate) step: StepChange,
}

/// Steps go by their ids, positions count from 0.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum StepChange {
    /// Tick them, or with `done` false untick them.
    Check {
        steps: Vec<Uuid>,
        done: bool,
    },
    Toggle {
        step: Uuid,
    },
    Add {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<usize>,
        /// The id it has on the device.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<Uuid>,
    },
    Rename {
        step: Uuid,
        text: String,
    },
    Move {
        step: Uuid,
        to: usize,
    },
    Remove {
        step: Uuid,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetChecks {
    pub(crate) task: TaskRef,
    /// Each check by its position from 1, as people see it.
    pub(crate) set: Vec<(usize, CheckState)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChangeArtifact {
    pub(crate) task: TaskRef,
    pub(crate) artifact: ArtifactChange,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum ArtifactChange {
    /// A path is one of the device that sends it.
    Add {
        target: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    Remove {
        target: String,
        /// The machine a path is on, absent for Home.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        machine: Option<EnvId>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewReply {
    pub(crate) task: TaskRef,
    /// The id it has on the device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) id: Option<Uuid>,
    pub(crate) text: String,
    /// Give it to the agent now. Only here to be refused by name.
    #[serde(default)]
    pub(crate) send: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetArchived {
    pub(crate) task: TaskRef,
    pub(crate) archived: bool,
}

/// This device has a project at `path`. Which one it is comes from the first of these that says
/// so: what the board knows of the path, `project`, `origin`, and last a new one named `title`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewCheckout {
    pub(crate) path: String,
    /// The key of a project, when a person said which.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) project: Option<String>,
    /// The address its repository was cloned from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) origin: Option<String>,
    /// What a project is called that is made of it. Another one may have the name already: without
    /// `new` it then gets a number after it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    /// A person asked for a new project by the name `title`, and for no other.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) new: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OneTask {
    pub(crate) task: TaskRef,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EditReply {
    pub(crate) task: TaskRef,
    /// Its place on the open record, from 0.
    pub(crate) reply: usize,
    pub(crate) text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OldReply {
    pub(crate) task: TaskRef,
    pub(crate) reply: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectTitle {
    pub(crate) project: String,
    /// The title it was seen with. When it has another one by now, that stays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) was: Option<String>,
    /// Absent takes the title away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    /// The [`BoardState::version`](super::BoardState) it was seen on, when it is sent again. A
    /// title that was changed and changed back looks as if nothing had happened: once the board
    /// is another one, it stays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) board_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectArchive {
    pub(crate) project: String,
    pub(crate) archived: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HideAssignee {
    pub(crate) name: String,
}

/// Home keeps it and passes it on. Whether it is the owner's is for the machine that acts on it.
/// `None` takes back the one that is there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Approve {
    pub(crate) task: TaskRef,
    pub(crate) approval: Option<SignedManifest>,
}

/// Take back the last thing that can be. It goes alone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Undo {
    /// The [`UndoView::entry`](super::view::UndoView) that was seen as the last one. When another
    /// one is by now, nothing is taken back.
    pub(crate) entry: String,
}

impl Change {
    /// What it is called in a message.
    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::Add(_) => "add",
            Self::Edit(_) => "edit",
            Self::Status(_) => "status",
            Self::Steps(_) => "steps",
            Self::Checks(_) => "checks",
            Self::Artifact(_) => "artifact",
            Self::Reply(_) => "reply",
            Self::Archive(_) => "archive",
            Self::Checkout(_) => "checkout",
            Self::Delete(_) => "delete",
            Self::EditReply(_) => "edit-reply",
            Self::DeleteReply(_) => "delete-reply",
            Self::ProjectTitle(_) => "project-title",
            Self::ProjectArchive(_) => "project-archive",
            Self::HideAssignee(_) => "hide-assignee",
            Self::Approve(_) => "approve",
            Self::Undo(_) => "undo",
        }
    }

    /// What it is called when it cannot wait for Home. `None` for one that can: what it is made on
    /// is then still the same thing, or is seen to be another.
    pub(crate) fn cannot_wait(&self) -> Option<&'static str> {
        Some(match self {
            Self::Add(_)
            | Self::Edit(_)
            | Self::Status(_)
            | Self::Steps(_)
            | Self::Checks(_)
            | Self::Artifact(_)
            | Self::Reply(_)
            | Self::EditReply(_)
            | Self::DeleteReply(_)
            | Self::Archive(_) => return None,
            Self::Checkout(_) => "noting a checkout",
            Self::Delete(_) => "a delete",
            Self::ProjectTitle(_) | Self::ProjectArchive(_) => "a change to a project",
            Self::HideAssignee(_) => "hiding a name",
            Self::Approve(_) => "an approval",
            Self::Undo(_) => "an undo",
        })
    }

    /// The least role that may make it, whatever the task. No role below `Worker` changes
    /// anything.
    fn needs(&self) -> Role {
        match self {
            Self::Status(set) => match set.status {
                HumanStatus::Blocked | HumanStatus::Review => Role::Worker,
                HumanStatus::Open
                | HumanStatus::Ready
                | HumanStatus::Started
                | HumanStatus::Done => Role::Editor,
            },
            Self::Steps(change) => match change.step {
                StepChange::Check { .. } | StepChange::Toggle { .. } => Role::Worker,
                StepChange::Add { .. }
                | StepChange::Rename { .. }
                | StepChange::Move { .. }
                | StepChange::Remove { .. } => Role::Editor,
            },
            Self::Artifact(change) => match change.artifact {
                ArtifactChange::Add { .. } => Role::Worker,
                ArtifactChange::Remove { .. } => Role::Editor,
            },
            Self::Checks(_) | Self::Reply(_) => Role::Worker,
            Self::Add(_) | Self::Edit(_) | Self::Archive(_) | Self::Checkout(_) => Role::Editor,
            Self::Delete(_)
            | Self::EditReply(_)
            | Self::DeleteReply(_)
            | Self::ProjectTitle(_)
            | Self::ProjectArchive(_)
            | Self::HideAssignee(_)
            | Self::Approve(_)
            | Self::Undo(_) => Role::Owner,
        }
    }

    /// Whether it would have Home reach for an agent.
    fn reaches_an_agent(&self) -> bool {
        match self {
            Self::Status(set) => set.again || set.clean || set.merge,
            Self::Reply(reply) => reply.send,
            _ => false,
        }
    }

    /// What it would attach.
    fn attaches(&self) -> &[String] {
        match self {
            Self::Status(set) => set.words.as_ref().map_or(&[], |words| &words.artifacts),
            Self::Artifact(ChangeArtifact {
                artifact: ArtifactChange::Add { target, .. },
                ..
            }) => std::slice::from_ref(target),
            _ => &[],
        }
    }

    /// Whether its lists are of a length that people and agents need, and name each thing once.
    /// Every entry is an event on the task, which stays there.
    pub(super) fn is_bounded(&self) -> Result<(), RpcError> {
        let (longest, repeats) = match self {
            Self::Add(new) => {
                let steps = new.steps.len().max(new.step_ids.len());
                let after = new.after.len() + new.after_ids.len();
                (after.max(steps), repeats(&new.step_ids))
            }
            Self::Edit(edit) => {
                let numbers = edit.after.as_ref().map_or(0, Vec::len);
                let ids = edit.after_ids.as_ref().map_or(0, Vec::len);
                (numbers + ids, false)
            }
            Self::Status(set) => {
                let words = set.words.as_ref();
                let longest = words.map_or(0, |words| {
                    let said = [&words.options, &words.checks].into_iter().flatten();
                    let said = said.map(Vec::len).max().unwrap_or_default();
                    said.max(words.artifacts.len())
                });
                (longest, false)
            }
            Self::Steps(ChangeSteps {
                step: StepChange::Check { steps, .. },
                ..
            }) => (steps.len(), repeats(steps)),
            Self::Checks(checks) => {
                let places = checks.set.iter().map(|(place, _)| place);
                (checks.set.len(), repeats(places))
            }
            _ => (0, false),
        };
        let refused = |why: String| Err(RpcError::new("invalid-params", why));
        if longest > MAX_ITEMS {
            let name = self.name();
            return refused(format!("{name}: a list has {MAX_ITEMS} entries at most"));
        }
        if repeats {
            return refused(format!("{}: each one is named once", self.name()));
        }
        Ok(())
    }

    /// How many checks and steps it ticks. Each is an event, and costs next to nothing to ask for.
    pub(super) fn ticks(&self) -> usize {
        match self {
            Self::Checks(checks) => checks.set.len(),
            Self::Steps(change) => match &change.step {
                StepChange::Check { steps, .. } => steps.len(),
                StepChange::Toggle { .. } => 1,
                _ => 0,
            },
            _ => 0,
        }
    }

    /// Whether a device with `role` may make it on a task it sees.
    pub(super) fn allowed(&self, role: Role) -> Result<(), RpcError> {
        let refused = |why: String| Err(RpcError::new("role-refused", why));
        if role < Role::Worker || role < self.needs() {
            return refused(format!("a {} device may not {}", role.key(), self.asks()));
        }
        if self.reaches_an_agent() {
            let why = "an agent is reached only from the board's own machine";
            return match role {
                Role::Owner => Err(RpcError::new("home-only", why)),
                _ => refused(why.into()),
            };
        }
        if role == Role::Worker && !self.attaches().iter().all(|target| is_https(target)) {
            return refused("a worker device attaches only https:// addresses".into());
        }
        Ok(())
    }

    /// The end of "may not …".
    fn asks(&self) -> String {
        match self {
            Self::Status(set) => {
                format!(
                    "set a task {}",
                    crate::domain::status_word(set.status).to_lowercase()
                )
            }
            _ => format!("change this ({})", self.name()),
        }
    }
}

pub(super) fn repeats<T: std::hash::Hash + Eq>(entries: impl IntoIterator<Item = T>) -> bool {
    let mut seen = HashSet::new();
    !entries.into_iter().all(|entry| seen.insert(entry))
}

/// Whether `target` is an `https://` address. Nothing else will do: `http://` can be read and
/// changed on the way, and a path is one of the worker's own disk.
fn is_https(target: &str) -> bool {
    let scheme = target.trim().get(.."https://".len());
    scheme.is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"))
}
