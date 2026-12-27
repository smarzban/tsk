//! Where the board gets the owner's signature for what it asks of another machine.

use std::path::PathBuf;

use uuid::Uuid;

use crate::domain::{ApprovedAction, Brief, LaunchManifest, SignedManifest, Task};
use crate::signing::OwnerKey;
use crate::store::TaskStore;

use super::super::DispatchError;

/// Why nothing is asked of the other machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotApproved {
    /// Only the owner can say so. The text says how.
    Needed(String),
    Failed(String),
}

impl From<NotApproved> for DispatchError {
    fn from(why: NotApproved) -> Self {
        match why {
            NotApproved::Needed(message) => Self::Elsewhere {
                code: "not-approved",
                message,
            },
            NotApproved::Failed(message) => Self::Host(message),
        }
    }
}

/// An approval on its way to the machine it is for.
#[derive(Debug, Clone)]
pub struct Approved {
    pub manifest: LaunchManifest,
    pub signed: SignedManifest,
    /// The generation that the task is of on the board now, whatever the approval names.
    pub execution_generation: u64,
}

/// Has the owner's signature, or gets it.
pub trait Approver: Send + Sync + 'static {
    /// The signature for `action`: one made now when the owner themselves asks for it
    /// (`in_person`), or the one that is on the task. The task is `task`, or else the one that has
    /// the dispatch `action` is about.
    fn approve(
        &self,
        task: Option<Uuid>,
        action: ApprovedAction,
        in_person: bool,
    ) -> Result<Approved, NotApproved>;

    /// The approval of `task` for the request `operation` does nothing any more. When it is the one
    /// on the task it goes, so that the owner is asked for another.
    fn is_over(&self, task: Uuid, operation: Uuid);
}

/// The approvals on the tasks of the store, and the key beside it when the owner keeps it there.
#[derive(Debug, Clone)]
pub struct OwnerApprovals {
    state_dir: PathBuf,
    /// Whoever gives the commands is the owner, and no agent of theirs.
    is_owner: bool,
}

impl OwnerApprovals {
    pub fn new(state_dir: impl Into<PathBuf>, is_owner: bool) -> Self {
        Self {
            state_dir: state_dir.into(),
            is_owner,
        }
    }
}

impl Approver for OwnerApprovals {
    fn approve(
        &self,
        task: Option<Uuid>,
        action: ApprovedAction,
        in_person: bool,
    ) -> Result<Approved, NotApproved> {
        let failed = |error: String| NotApproved::Failed(error);
        // As it is saved, and not as whoever asks has it.
        let state = TaskStore::new(&self.state_dir).load();
        let state = state.map_err(|error| failed(error.to_string()))?;
        let has_it = |task: &&Task| {
            let dispatched = task.dispatch.as_ref().and_then(|run| run.operation_id);
            dispatched.is_some() && dispatched == action.dispatch()
        };
        let stored = match task {
            Some(task) => state.get(task),
            None => state.tasks().iter().map(AsRef::as_ref).find(has_it),
        };
        let stored =
            stored.ok_or_else(|| failed("the task is not on the board any more".into()))?;
        if action
            .brief()
            .is_some_and(|brief| *brief != Brief::of(stored))
        {
            return Err(failed(
                "the task was edited just before its launch; nothing launched".into(),
            ));
        }
        let in_person = in_person && self.is_owner;
        if in_person {
            let key = OwnerKey::read(&self.state_dir).map_err(|error| failed(error.to_string()))?;
            if let Some(key) = key {
                let manifest = state
                    .manifest_for(stored.id, action)
                    .map_err(|reason| failed(reason.into()))?;
                return Ok(Approved {
                    signed: key.sign(&manifest),
                    manifest,
                    execution_generation: stored.execution_generation,
                });
            }
        }
        // It holds for one request, so one that is asked for in person never uses it up.
        let given = state.approval_of(stored.id).zip(stored.approval.clone());
        if let Some((manifest, signed)) = given {
            if allows(&manifest.action, &action) {
                return Ok(Approved {
                    manifest,
                    signed,
                    execution_generation: stored.execution_generation,
                });
            }
        }
        let number = stored.number.unwrap_or_default();
        let why = match in_person {
            true => "needs your signature, and your key is not on this machine",
            false => "needs the owner's approval",
        };
        Err(NotApproved::Needed(match approve_flag(&action) {
            Some(flag) => {
                format!("T{number} is for another machine and {why}: tsk approve T{number}{flag}")
            }
            None => format!("a message to an agent on another machine {why}"),
        }))
    }

    fn is_over(&self, task: Uuid, operation: Uuid) {
        // It is refused again next time when this could not be saved.
        let _ = TaskStore::new(&self.state_dir).locked_transition_if_changed(|state| {
            let stored = state.get(task).and_then(|task| task.approval.as_ref());
            let approved = stored.and_then(|stored| LaunchManifest::parse(&stored.manifest).ok());
            let is_it = approved.is_some_and(|approved| approved.operation_id == operation);
            let changed = is_it && state.set_approval(task, None).is_ok();
            Ok(((), changed))
        });
    }
}

/// What `tsk approve` takes for such an action. A message is approved as it is sent only.
fn approve_flag(action: &ApprovedAction) -> Option<&'static str> {
    match action {
        ApprovedAction::Launch { .. } => Some(""),
        ApprovedAction::Relaunch { .. } => Some(" --again"),
        ApprovedAction::Clean { .. } => Some(" --clean"),
        ApprovedAction::MergePr { .. } => Some(" --merge"),
        ApprovedAction::Deliver { .. } => None,
    }
}

/// Whether an approval of `given` is one of `asked`. The commit a base was at is only known when
/// the machine could be asked.
fn allows(given: &ApprovedAction, asked: &ApprovedAction) -> bool {
    match (given, asked) {
        (
            ApprovedAction::Launch { base, brief, .. },
            ApprovedAction::Launch {
                base: asked_base,
                brief: asked_brief,
                ..
            },
        ) => base == asked_base && brief == asked_brief,
        _ => given == asked,
    }
}
