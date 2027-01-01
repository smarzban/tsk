//! The board of Home as this device sees it, made into one that the verbs and the TUI can work on
//! in memory. It is never written to a store.

use std::collections::BTreeMap;

use super::HomeError;
use crate::cli::serve::rpc::view::{
    BoardView, CheckoutView, DeviceView, DispatchView, MachineView, ProjectView, TaskView, UndoView,
};
use crate::domain::{
    BoardParts, Checkout, Dispatch, DomainState, EnvId, Notice, ProjectOrigin, ProjectRecord, Task,
};

/// One state of the board, with what Home sends beside it.
#[derive(Debug, Clone)]
pub struct HomeBoard {
    pub state: DomainState,
    pub(crate) version: String,
    pub(crate) you: DeviceView,
    /// Who Home says a change is by that a person makes here.
    pub(super) signs: String,
    /// The agent profiles at Home, which are the ones a task can be assigned to.
    pub agents: Vec<String>,
    /// How the owner's handle reads there. `None` for `you`.
    pub owner: Option<String>,
    /// What the owner can take back, the latest last.
    pub(crate) undo: Vec<UndoView>,
}

impl HomeBoard {
    /// What tasks, checkouts and dispatches call this device.
    pub fn machine(&self) -> &EnvId {
        &self.you.machine
    }

    pub(in crate::cli) fn of(view: BoardView) -> Self {
        let BoardView {
            version,
            revision: _,
            generation,
            you,
            signs,
            owner,
            tasks,
            next_number,
            projects,
            machines,
            agents,
            hidden_assignees,
            undo,
        } = view;
        let named = |MachineView { id, name }| (id, name);
        let state = DomainState::of_parts(BoardParts {
            // Whoever may not add a task gets none, and Home gives out the numbers.
            next_number: next_number.unwrap_or(1),
            tasks: tasks.into_iter().map(task).collect(),
            projects: projects.into_iter().map(project).collect(),
            environments: machines.into_iter().map(named).collect(),
            hidden_assignees: hidden_assignees.into_iter().collect(),
            generation,
            told_approvals: you.role == crate::device::Role::Owner,
        });
        Self {
            state,
            version,
            you,
            signs,
            agents,
            owner,
            undo,
        }
    }

    /// The board of `generation` that `version` names, with `changed` tasks in place of the ones
    /// it had.
    pub(super) fn with_tasks(&self, changed: Vec<TaskView>) -> Self {
        let mut next = self.clone();
        for view in changed {
            next.state.put_task(task(view));
        }
        next
    }
}

pub(super) fn read(answer: serde_json::Value) -> Result<HomeBoard, HomeError> {
    let view = serde_json::from_value(answer).map_err(|_| other_version())?;
    Ok(HomeBoard::of(view))
}

pub(super) fn other_version() -> HomeError {
    HomeError::refused(
        "protocol-mismatch",
        "this machine and Home run different versions of tsk; update the older one",
    )
}

fn task(view: TaskView) -> Task {
    let TaskView {
        id,
        number,
        notice,
        revision,
        title,
        notes,
        thread,
        assignee,
        assignee_kind,
        base,
        machine,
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
        archived,
        execution_generation,
        paused_after,
        approval,
        created_at,
        updated_at,
    } = view;
    Task {
        id,
        number,
        // Of the device's own making, once it has all the tasks.
        handle: None,
        // Which one of the catalog it is matters only where it was seeded.
        notice: notice.map(|number| Notice {
            catalog_id: String::new(),
            number: Some(number),
        }),
        revision,
        merge_base_revision: None,
        title,
        notes,
        thread,
        assignee,
        assignee_kind,
        base,
        env: machine,
        checkout,
        due,
        dispatch: dispatch.map(record),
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
        soft_deleted: false,
        archived,
        execution_generation,
        paused_after,
        approval,
        created_at,
        updated_at,
    }
}

/// A dispatch without what only the board's machine knows of it.
fn record(view: DispatchView) -> Dispatch {
    let DispatchView {
        branch,
        base,
        base_commit,
        host,
        at,
        cleaned,
        machine,
        worktree,
        operation_id,
    } = view;
    Dispatch {
        argv: Vec::new(),
        worktree: worktree.unwrap_or_default(),
        branch,
        base,
        base_ref: None,
        base_commit,
        base_remote: None,
        host,
        session: String::new(),
        at,
        cleaned,
        env: machine,
        operation_id,
    }
}

fn project(view: ProjectView) -> (String, ProjectRecord) {
    let ProjectView {
        key,
        name: _,
        title,
        archived,
        origin,
        runs_on,
        checkouts: shown,
    } = view;
    let mut checkouts: BTreeMap<EnvId, Vec<Checkout>> = BTreeMap::new();
    let mut local_checkouts = Vec::new();
    for CheckoutView { machine, path } in shown {
        // Without a path only that there is one is known.
        let checkout = Checkout {
            path: path.unwrap_or_default(),
        };
        match machine {
            Some(machine) => checkouts.entry(machine).or_default().push(checkout),
            None => local_checkouts.push(checkout),
        }
    }
    let record = ProjectRecord {
        archived,
        title,
        checkouts,
        local_checkouts,
        origin: origin.map(|repository| ProjectOrigin {
            repository,
            by_hand: false,
        }),
        default_env: runs_on,
    };
    (key, record)
}
