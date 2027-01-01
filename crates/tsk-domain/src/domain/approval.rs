//! What the owner signs before an agent on another machine is launched, prompted, cleaned up after
//! or has its pull request merged.
//!
//! The words here say what is allowed, once and for one machine. Whether the owner really signed
//! them is for whoever holds the keys (`tsk_store::signing`): the machine that acts, always, by the
//! key it was given there. Home only passes them on.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    Artifact, CheckoutMode, Dispatch, DomainError, DomainState, EnvId, HumanStatus,
    ProvenanceOrigin, Step, TargetEnv, Task, TaskEventKind, TaskScope,
};

/// Raised for a manifest that an older runner would misread.
pub const MANIFEST_VERSION: u32 = 1;

/// The task as the owner approved it. The agent is prompted with this and with nothing newer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Brief {
    pub title: String,
    pub notes: Option<String>,
    pub steps: Vec<Step>,
    pub artifacts: Vec<Artifact>,
    pub after: Vec<u64>,
}

impl Brief {
    pub fn of(task: &Task) -> Self {
        Self {
            title: task.title.clone(),
            notes: task.notes.clone(),
            steps: task.steps.clone(),
            artifacts: task.artifacts.clone(),
            after: task.after.clone(),
        }
    }
}

/// How a pull request is merged, in the words of `config.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MergeWay {
    Merge,
    Squash,
    Rebase,
}

/// What may be done. A dispatch is named by the request that made it: only the machine it is on
/// says where that is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ApprovedAction {
    Launch {
        base: Option<String>,
        /// The commit `base` was at. Absent when the machine could not be asked.
        base_commit: Option<String>,
        brief: Brief,
    },
    Relaunch {
        dispatch: Uuid,
        brief: Brief,
    },
    Deliver {
        dispatch: Uuid,
        text: String,
    },
    Clean {
        dispatch: Uuid,
    },
    MergePr {
        dispatch: Uuid,
        pr: u64,
        /// The commit that is merged, and no later one.
        head: String,
        way: MergeWay,
    },
}

impl ApprovedAction {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Launch { .. } => "launch",
            Self::Relaunch { .. } => "relaunch",
            Self::Deliver { .. } => "deliver",
            Self::Clean { .. } => "clean",
            Self::MergePr { .. } => "merge_pr",
        }
    }

    /// The dispatch it is about, by the request that made it. A first launch has none.
    pub fn dispatch(&self) -> Option<Uuid> {
        match self {
            Self::Launch { .. } => None,
            Self::Relaunch { dispatch, .. }
            | Self::Deliver { dispatch, .. }
            | Self::Clean { dispatch }
            | Self::MergePr { dispatch, .. } => Some(*dispatch),
        }
    }

    /// The task it launches an agent with, when it launches one.
    pub fn brief(&self) -> Option<&Brief> {
        match self {
            Self::Launch { brief, .. } | Self::Relaunch { brief, .. } => Some(brief),
            Self::Deliver { .. } | Self::Clean { .. } | Self::MergePr { .. } => None,
        }
    }
}

/// One approval: one action, once, on one machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchManifest {
    pub version: u32,
    /// Used up by the first request that comes with it.
    pub approval_id: Uuid,
    /// That request. The same one sent again is answered again, and does nothing twice.
    pub operation_id: Uuid,
    /// Which history of which board it was given on.
    pub board_generation: Uuid,
    pub task_id: Uuid,
    pub number: u64,
    pub execution_generation: u64,
    pub runner_device_id: Uuid,
    /// What the board calls the project. Never a place: the machine has a list of its own.
    pub project_id: String,
    pub profile_name: String,
    pub action: ApprovedAction,
}

impl LaunchManifest {
    /// The one text of this manifest, which is what gets signed: compact JSON with the fields in
    /// the order they are declared in, and no maps.
    pub fn canonical(&self) -> String {
        serde_json::to_string(self).expect("a manifest is serializable")
    }

    /// The task that an agent is launched with, `dispatch` being the one it takes up again: what
    /// was approved and nothing else.
    pub fn task(&self, dispatch: Option<Dispatch>) -> Task {
        let path = self.project_id.clone();
        let mut board = DomainState::new();
        let made = board.create(
            "approved",
            None,
            TaskScope::Project { path },
            ProvenanceOrigin::Manual,
            None,
        );
        let made = made.expect("it has a title");
        let mut task = board.get(made).expect("just made").clone();
        task.id = self.task_id;
        task.number = Some(self.number);
        task.dispatch = dispatch;
        if let Some(brief) = self.action.brief().cloned() {
            task.title = brief.title;
            task.notes = brief.notes;
            task.steps = brief.steps;
            task.artifacts = brief.artifacts;
            task.after = brief.after;
        }
        if let ApprovedAction::Launch { base, .. } = &self.action {
            task.base = base.clone();
        }
        task
    }

    /// Read a manifest back. Any other spelling of the same is refused, or two texts could pass
    /// for one approval.
    pub fn parse(text: &str) -> Result<Self, &'static str> {
        #[derive(Deserialize)]
        struct AnyVersion {
            version: u32,
        }
        let malformed = "the approval is malformed";
        let any: AnyVersion = serde_json::from_str(text).map_err(|_| malformed)?;
        if any.version != MANIFEST_VERSION {
            return Err("the approval was made by a tsk of another version; update the older one");
        }
        let manifest: Self = serde_json::from_str(text).map_err(|_| malformed)?;
        match manifest.canonical() == text {
            true => Ok(manifest),
            false => Err(malformed),
        }
    }
}

/// A manifest and the owner's signature of it. Nothing here says that the signature is good.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedManifest {
    /// [`LaunchManifest::canonical`], as it was signed.
    pub manifest: String,
    /// 128 hex digits.
    pub signature: String,
}

/// Why no other machine launches a task that asks for a branch in the project folder.
pub const BRANCH_ELSEWHERE: &str = "the task asks for a branch in the project folder, and on another machine an agent always gets a \
     worktree; clear that with tsk edit --clear-checkout";

/// The project of `task` as a manifest names it. The desk has none, and nothing launches there.
fn project_id(task: &Task) -> Option<&str> {
    match &task.scope {
        TaskScope::Project { path } => Some(path),
        TaskScope::Global => None,
    }
}

/// The agent that the dispatch of `task` was launched with, whoever the task was given to since.
fn dispatched_agent(task: &Task) -> &str {
    let mut history = task.history.iter().rev();
    let launched = history.find(|event| event.kind == TaskEventKind::Dispatched);
    let agent = launched.and_then(|event| event.detail.as_ref()?.assignee.as_deref());
    agent.unwrap_or_else(|| task.agent_assignee().unwrap_or_default())
}

impl Task {
    /// Take the approval away. What the owner signs from here on is of a later generation.
    pub(super) fn end_approval(&mut self) {
        if self.approval.take().is_some() {
            self.execution_generation = self.execution_generation.saturating_add(1);
        }
    }
}

impl LaunchManifest {
    /// Whether `other` approves the same in the same words. Each has ids of its own.
    pub fn says_the_same(&self, other: &Self) -> bool {
        let other = Self {
            approval_id: self.approval_id,
            operation_id: self.operation_id,
            ..other.clone()
        };
        *self == other
    }
}

impl DomainState {
    /// A manifest for `action` on task `id` as it is now, to be signed. Says why there is none.
    pub fn manifest_for(
        &self,
        id: Uuid,
        action: ApprovedAction,
    ) -> Result<LaunchManifest, &'static str> {
        let task = self.get(id).ok_or("no such task")?;
        let number = task.number.ok_or("the task has no number yet")?;
        let project_id = project_id(task).ok_or("a desk task has no repository")?;
        let profile_name = match action.brief() {
            Some(_) => task.agent_assignee().ok_or("the task has no agent")?,
            None => dispatched_agent(task),
        };
        let runner = self.runner_of(task, &action);
        let runner_device_id = runner.ok_or("the task does not run on a paired machine")?;
        let board_generation = self
            .board_generation()
            .ok_or("no machine was ever paired with this board")?;
        // It is no part of a manifest: another machine has nothing else to offer.
        if action.brief().is_some() && task.checkout == Some(CheckoutMode::Branch) {
            return Err(BRANCH_ELSEWHERE);
        }
        if action.brief().is_some() && !task.after_ids.is_empty() {
            return Err("the task runs after one that is not on the board yet");
        }
        Ok(LaunchManifest {
            version: MANIFEST_VERSION,
            approval_id: Uuid::new_v4(),
            operation_id: Uuid::new_v4(),
            board_generation,
            task_id: id,
            number,
            execution_generation: task.execution_generation,
            runner_device_id,
            project_id: project_id.to_string(),
            profile_name: profile_name.to_string(),
            action,
        })
    }

    /// [`Self::manifest_for`], for an approval that [`Self::set_approval`] keeps on the task. In place
    /// of another it is of the generation after that one.
    pub fn manifest_to_keep(
        &self,
        id: Uuid,
        action: ApprovedAction,
    ) -> Result<LaunchManifest, &'static str> {
        let mut manifest = self.manifest_for(id, action)?;
        if self.get(id).is_some_and(|task| task.approval.is_some()) {
            manifest.execution_generation = manifest.execution_generation.saturating_add(1);
        }
        Ok(manifest)
    }

    /// The paired machine that `action` on `task` is for: the one its dispatch is on, or for a
    /// first launch the one it is sent to.
    fn runner_of(&self, task: &Task, action: &ApprovedAction) -> Option<Uuid> {
        let env = match action {
            ApprovedAction::Launch { .. } => match self.resolve_target_env(task) {
                TargetEnv::Remote(env) => Some(env),
                TargetEnv::Local | TargetEnv::Ambiguous(_) => None,
            },
            _ => task.dispatch.as_ref().and_then(|run| run.env.clone()),
        };
        env.as_ref().and_then(EnvId::device)
    }

    /// The approval that task `id` carries, when it still says what the task says: nothing that an
    /// agent is launched with changed since, not even back again, and it still goes to the same
    /// machine. Whether the owner signed it is not looked at here.
    pub fn approval_of(&self, id: Uuid) -> Option<LaunchManifest> {
        let task = self.get(id)?;
        let manifest = LaunchManifest::parse(&task.approval.as_ref()?.manifest).ok()?;
        let dispatched = task.dispatch.as_ref().and_then(|run| run.operation_id);
        let on_it = match &manifest.action {
            ApprovedAction::Launch { base, .. } => task.dispatch.is_none() && *base == task.base,
            other => other.dispatch() == dispatched,
        };
        let brief = manifest.action.brief();
        let agent = match brief {
            Some(_) => task.agent_assignee().unwrap_or_default(),
            None => dispatched_agent(task),
        };
        let holds = on_it
            && manifest.task_id == id
            && task.number == Some(manifest.number)
            && manifest.execution_generation == task.execution_generation
            && self.board_generation() == Some(manifest.board_generation)
            && self.runner_of(task, &manifest.action) == Some(manifest.runner_device_id)
            && project_id(task) == Some(&manifest.project_id)
            && agent == manifest.profile_name
            && task.after_ids.is_empty()
            && brief.is_none_or(|brief| *brief == Brief::of(task));
        holds.then_some(manifest)
    }

    /// Whether the owner approved the launch of task `id` on another machine as the task is now.
    /// `None` where no such launch is ahead: its agent runs here, or was launched already. Also on a
    /// copy of the board that says nothing about approvals.
    pub fn launch_approved(&self, id: Uuid) -> Option<bool> {
        let task = self.get(id)?;
        let ahead = task.dispatch.is_none()
            && task.agent_assignee().is_some()
            && task.status != HumanStatus::Done
            && !task.soft_deleted
            && project_id(task).is_some();
        if !ahead || self.approvals_untold {
            return None;
        }
        let TargetEnv::Remote(env) = self.resolve_target_env(task) else {
            return None;
        };
        env.device()?;
        Some(self.approval_of(id).is_some())
    }

    /// Keep `approval` on task `id`, in place of any other. It is no change to the task that could
    /// be undone: what the owner did last stays theirs to undo.
    ///
    /// One that goes, also for another, moves the task on: it may be out there still, and is out of
    /// date for a machine that has seen a later one.
    pub fn set_approval(
        &mut self,
        id: Uuid,
        approval: Option<SignedManifest>,
    ) -> Result<bool, DomainError> {
        let task = self.task_mut(id)?;
        if task.approval == approval {
            return Ok(false);
        }
        task.end_approval();
        task.approval = approval;
        self.moved_on(id)?;
        let task = self.get(id).ok_or(DomainError::UnknownId(id))?;
        if task.paused_after.is_some() && self.approval_of(id).is_some() {
            self.approved.push(id);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{ArtifactDraft, Assignee, TaskEdit};

    const APP: &str = "/w/app";

    struct Rig {
        state: DomainState,
        id: Uuid,
        runner: EnvId,
    }

    fn rig() -> Rig {
        let mut state = DomainState::new();
        state.set_board_generation(Uuid::new_v4());
        let runner = EnvId::of_device(Uuid::new_v4());
        state.register_environment(&runner, "mini").expect("env");
        let mut add = |title: &str| {
            let path = APP.to_string();
            let scope = TaskScope::Project { path };
            let origin = ProvenanceOrigin::Manual;
            state.create(title, None, scope, origin, None).expect("add")
        };
        let [_, id] = ["first", "second"].map(&mut add);
        state.assign_numbers_for_persistence();
        let agent = Some(Assignee::agent("claude"));
        state.assign(id, agent).expect("assign");
        state.set_task_env(id, Some(runner.clone())).expect("env");
        state.add_step(id, "a step").expect("step");
        Rig { state, id, runner }
    }

    impl Rig {
        fn task(&self) -> &Task {
            self.state.get(self.id).expect("task")
        }

        fn launch(&self) -> ApprovedAction {
            ApprovedAction::Launch {
                base: self.task().base.clone(),
                base_commit: None,
                brief: Brief::of(self.task()),
            }
        }

        fn approve(&mut self, action: ApprovedAction) -> LaunchManifest {
            let manifest = self.state.manifest_to_keep(self.id, action);
            let manifest = manifest.expect("manifest");
            let signed = SignedManifest {
                manifest: manifest.canonical(),
                signature: "00".repeat(64),
            };
            self.state.set_approval(self.id, Some(signed)).expect("set");
            assert_eq!(self.state.approval_of(self.id), Some(manifest.clone()));
            manifest
        }
    }

    #[test]
    fn a_manifest_has_one_spelling() {
        let mut rig = rig();
        let manifest = rig.approve(rig.launch());
        let text = manifest.canonical();
        assert_eq!(LaunchManifest::parse(&text), Ok(manifest));
        let spaced = text.replacen(':', ": ", 1);
        let unknown = text.replacen('{', "{\"more\":1,", 1);
        let later = text.replacen("\"version\":1", "\"version\":2", 1);
        for other in [spaced, unknown, later, String::new()] {
            assert!(LaunchManifest::parse(&other).is_err(), "{other}");
        }
    }

    /// The one before may be out there still. A machine that saw the later one takes it no more.
    #[test]
    fn an_approval_that_goes_is_of_an_earlier_generation_than_the_next() {
        let mut rig = rig();
        let first = rig.approve(rig.launch());
        assert_eq!(rig.task().execution_generation, first.execution_generation);
        let second = rig.approve(rig.launch());
        assert!(second.execution_generation > first.execution_generation);
        rig.state.set_approval(rig.id, None).expect("withdraw");
        assert_eq!(rig.state.approval_of(rig.id), None);
        let third = rig.approve(rig.launch());
        assert!(third.execution_generation > second.execution_generation);
        // Nothing went, so nothing is out of date.
        let before = rig.task().execution_generation;
        let same = rig.task().approval.clone();
        assert_eq!(rig.state.set_approval(rig.id, same), Ok(false));
        assert_eq!(rig.task().execution_generation, before);
        // The owner launched it in person, and what was on the task was never used.
        let run = dispatched(&rig);
        rig.state.record_dispatch(rig.id, run).expect("dispatch");
        assert!(rig.task().execution_generation > third.execution_generation);
    }

    /// Whoever has the task by now, what is done to a dispatch is approved for the agent it is of.
    #[test]
    fn an_approval_of_a_dispatch_names_the_agent_that_was_launched() {
        let mut rig = rig();
        let run = dispatched(&rig);
        let dispatch = run.operation_id.expect("id");
        rig.state.record_dispatch(rig.id, run).expect("dispatch");
        for given_to in [Some(Assignee::agent("pi")), None] {
            rig.state.assign(rig.id, given_to.clone()).expect("assign");
            let clean = rig.approve(ApprovedAction::Clean { dispatch });
            assert_eq!(clean.profile_name, "claude");
            if given_to.is_some() {
                let brief = Brief::of(rig.task());
                let again = rig.approve(ApprovedAction::Relaunch { dispatch, brief });
                assert_eq!(again.profile_name, "pi");
            }
        }
    }

    fn dispatched(rig: &Rig) -> Dispatch {
        let record = serde_json::json!({
            "argv": [], "worktree": "/src/tree", "branch": "tsk/t2", "session": "w1",
            "at": [1, 0], "host": "herdr", "cleaned": false,
        });
        Dispatch {
            env: Some(rig.runner.clone()),
            operation_id: Some(Uuid::new_v4()),
            ..serde_json::from_value(record).expect("record")
        }
    }

    /// Every way to change what an agent is launched with, and the undo of each: the approval is
    /// over for good, also once the task reads as it did when it was approved.
    #[test]
    fn a_change_to_what_is_launched_ends_the_approval_also_once_it_is_undone() {
        type Change = fn(&mut DomainState, Uuid);
        let changes: [(&str, Change); 16] = [
            ("add a step", |state, id| {
                let added = state.with_steps_undo(id, |state| state.add_step(id, "more"));
                added.expect("step");
            }),
            ("tick a step", |state, id| {
                let step = state.get(id).expect("task").steps[0].id;
                let ticked = state.with_steps_undo(id, |state| state.toggle_step(id, step));
                ticked.expect("tick");
            }),
            ("rename a step", |state, id| {
                let step = state.get(id).expect("task").steps[0].id;
                let named = state.with_steps_undo(id, |state| state.rename_step(id, step, "b"));
                named.expect("rename");
            }),
            ("remove a step", |state, id| {
                let step = state.get(id).expect("task").steps[0].id;
                let gone = state.with_steps_undo(id, |state| state.remove_step(id, step));
                gone.expect("remove");
            }),
            ("add an artifact", |state, id| {
                let url = "https://example.com/a";
                state.add_artifact(id, url, None, 0, "you").expect("add");
            }),
            ("an artifact with a review", |state, id| {
                let draft = ArtifactDraft::from_input("https://example.com/b", None);
                let draft = crate::domain::ReviewDraft {
                    artifacts: vec![draft.expect("draft")],
                    ..Default::default()
                };
                state.review_batch(&[id], &draft, "you").expect("review");
            }),
            ("another agent", |state, id| {
                let other = Some(Assignee::agent("pi"));
                state.assign(id, other).expect("assign");
            }),
            ("a base", |state, id| {
                state.set_base(id, Some("release".into())).expect("base");
            }),
            ("a checkout", |state, id| {
                let worktree = Some(CheckoutMode::Worktree);
                state.set_checkout_batch(&[id], worktree).expect("checkout");
            }),
            ("a checkout of an edit", |state, id| {
                for checkout in [Some(CheckoutMode::Worktree), None] {
                    let edit = TaskEdit {
                        checkout: Some(checkout),
                        ..Default::default()
                    };
                    state.edit_task(id, &edit).expect("edit");
                }
            }),
            ("no machine of its own", |state, id| {
                state.set_task_env(id, None).expect("env");
            }),
            ("a prerequisite", |state, id| {
                state.set_after(id, &[1]).expect("after");
            }),
            // These have no undo of their own: they are edited back.
            ("a title", |state, id| {
                for title in ["other", "second"] {
                    let title = Some(title.to_string());
                    let edit = TaskEdit {
                        title,
                        ..Default::default()
                    };
                    state.edit_task(id, &edit).expect("edit");
                }
            }),
            ("notes", |state, id| {
                for notes in [Some("do harm".to_string()), None] {
                    let notes = Some(notes);
                    let edit = TaskEdit {
                        notes,
                        ..Default::default()
                    };
                    state.edit_task(id, &edit).expect("edit");
                }
            }),
            ("another project", |state, id| {
                for path in ["/w/other", APP] {
                    let scope = Some(TaskScope::Project { path: path.into() });
                    let edit = TaskEdit {
                        scope,
                        ..Default::default()
                    };
                    state.edit_task(id, &edit).expect("edit");
                }
            }),
            ("the steps of an edit", |state, id| {
                let step_adds = vec!["sneaked in".to_string()];
                let edit = TaskEdit {
                    step_adds,
                    ..Default::default()
                };
                state.edit_task(id, &edit).expect("edit");
                let step = state.get(id).expect("task").steps[1].id;
                let step_removals = vec![step];
                let edit = TaskEdit {
                    step_removals,
                    ..Default::default()
                };
                state.edit_task(id, &edit).expect("edit");
            }),
        ];
        for (what, change) in changes {
            let mut rig = rig();
            let action = rig.launch();
            let approved = rig.approve(action);
            let before = Brief::of(rig.task());
            let undoable = rig.state.undo_len();
            assert_eq!(rig.state.launch_approved(rig.id), Some(true), "{what}");
            change(&mut rig.state, rig.id);
            assert!(
                rig.task().execution_generation > approved.execution_generation,
                "{what}"
            );
            assert_eq!(rig.state.approval_of(rig.id), None, "{what}");
            let changed = rig.task().execution_generation;
            if rig.state.undo_len() > undoable {
                rig.state.undo().expect("undo");
                assert!(rig.task().execution_generation > changed, "{what}, undone");
            }
            assert_eq!(Brief::of(rig.task()), before, "{what}: as it was approved");
            assert_eq!(rig.task().env, Some(rig.runner.clone()), "{what}");
            assert_eq!(rig.state.approval_of(rig.id), None, "{what}, undone");
            assert_eq!(rig.state.launch_approved(rig.id), Some(false), "{what}");
        }
    }

    /// A deleted prerequisite is dropped from what the task runs after.
    #[test]
    fn deleting_a_prerequisite_ends_the_approval() {
        let mut rig = rig();
        rig.state.set_after(rig.id, &[1]).expect("after");
        rig.approve(rig.launch());
        let first = rig.state.task_by_number(1).expect("first").id;
        rig.state.soft_delete(first).expect("delete");
        assert_eq!(rig.state.approval_of(rig.id), None);
        rig.state.undo().expect("undo");
        assert_eq!(rig.task().after, [1]);
        assert_eq!(rig.state.approval_of(rig.id), None);
    }

    /// Another machine makes a worktree whatever it is asked for, so nobody signs for a branch.
    #[test]
    fn a_task_that_asks_for_the_project_folder_is_not_approved_for_another_machine() {
        let mut rig = rig();
        let branch = Some(CheckoutMode::Branch);
        rig.state
            .set_checkout_batch(&[rig.id], branch)
            .expect("checkout");
        let refused = rig.state.manifest_for(rig.id, rig.launch());
        assert_eq!(refused, Err(BRANCH_ELSEWHERE));
        rig.state
            .set_checkout_batch(&[rig.id], None)
            .expect("checkout");
        assert!(rig.state.manifest_for(rig.id, rig.launch()).is_ok());
    }

    #[test]
    fn what_launches_nothing_else_keeps_the_approval() {
        let mut rig = rig();
        rig.approve(rig.launch());
        let (thread, due) = (Some(Some("ui".into())), Some(Some("2027-01-31".into())));
        let edit = TaskEdit {
            thread,
            due,
            ..Default::default()
        };
        rig.state.edit_task(rig.id, &edit).expect("edit");
        rig.state
            .set_status(rig.id, HumanStatus::Ready)
            .expect("ready");
        assert!(rig.state.approval_of(rig.id).is_some());
    }

    /// Nothing about the task itself has to change for it to go elsewhere.
    #[test]
    fn an_approval_is_for_one_machine_one_board_and_one_dispatch() {
        let mut rig = rig();
        rig.approve(rig.launch());
        let mut restored = rig.state.clone();
        restored.set_board_generation(Uuid::new_v4());
        assert_eq!(restored.approval_of(rig.id), None);

        let operation = Uuid::new_v4();
        let run = Dispatch {
            argv: Vec::new(),
            worktree: String::new(),
            branch: "tsk/t2".into(),
            base: None,
            base_ref: None,
            base_commit: None,
            base_remote: None,
            host: crate::domain::AgentHost::Herdr,
            session: String::new(),
            at: std::time::SystemTime::now(),
            cleaned: false,
            env: Some(rig.runner.clone()),
            operation_id: Some(operation),
        };
        rig.state
            .record_dispatch(rig.id, run.clone())
            .expect("dispatch");
        assert_eq!(rig.task().approval, None, "it is used up");
        assert_eq!(rig.state.launch_approved(rig.id), None, "nor needed");
        rig.approve(ApprovedAction::Clean {
            dispatch: operation,
        });
        let again = Dispatch {
            operation_id: Some(Uuid::new_v4()),
            ..run
        };
        let approval = rig.task().approval.clone();
        rig.state.record_dispatch(rig.id, again).expect("dispatch");
        rig.state.set_approval(rig.id, approval).expect("put back");
        assert_eq!(rig.state.approval_of(rig.id), None, "of the one before");
    }

    #[test]
    fn an_approval_leaves_the_undo_of_the_owner_alone() {
        let mut rig = rig();
        rig.state
            .set_base(rig.id, Some("dev".into()))
            .expect("base");
        rig.approve(rig.launch());
        rig.state.undo().expect("still theirs");
        assert_eq!(rig.task().base, None);
    }

    /// An approval starts what waited for it, and nothing that has moved on since.
    #[test]
    fn an_approval_releases_a_paused_task_only_while_it_still_waits_for_that() {
        let mut rig = rig();
        rig.state.set_after(rig.id, &[1]).expect("after");
        rig.state
            .set_status(rig.id, HumanStatus::Ready)
            .expect("ready");
        let first = rig.state.task_by_number(1).expect("first").id;
        rig.state.complete(first).expect("done");
        rig.approve(rig.launch());
        assert_eq!(rig.state.take_approved(), [], "it was not paused");

        rig.state.pause_released(rig.id, 1).expect("pause");
        rig.state.set_approval(rig.id, None).expect("take back");
        assert_eq!(rig.state.take_approved(), []);
        rig.approve(rig.launch());
        assert_eq!(rig.state.take_approved(), [(rig.id, 1)]);

        // Its prerequisite is open again, or someone else decided about it.
        rig.state.set_approval(rig.id, None).expect("take back");
        rig.approve(rig.launch());
        rig.state.reopen(first).expect("reopen");
        assert_eq!(rig.state.take_approved(), []);
        rig.state.complete(first).expect("done");
        rig.state
            .set_status(rig.id, HumanStatus::Open)
            .expect("open");
        assert_eq!(rig.task().paused_after, None);
        rig.state.set_approval(rig.id, None).expect("take back");
        rig.approve(rig.launch());
        assert_eq!(rig.state.take_approved(), []);
    }
}
