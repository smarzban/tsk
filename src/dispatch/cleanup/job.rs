//! Background cleanup job state and per-row runner.

use std::path::{Path, PathBuf};

use crate::app::worker_hub::{WorkerEvent, WorkerWaker};

use super::super::{DispatchHost, HostKind};
use super::{clean_planned_with_host, CleanupError, CleanupPlanRow, CleanupResult};

/// Where one row of a background cleanup stands. A handful per card, so the outcome is
/// held inline rather than boxed.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CleanupSlot {
    Queued,
    Running,
    Done(Result<CleanupResult, CleanupError>),
}

#[derive(Debug, Default)]
struct CleanupJobState {
    rows: Vec<CleanupSlot>,
    /// Rows the board withdrew because their task's dispatch changed: never touched.
    cancelled: Vec<bool>,
    /// Every row's git and Herdr work has landed.
    settled: bool,
    /// Told whenever a row moves or the job settles.
    waker: WorkerWaker,
}

/// A board cleanup's host work running off the event loop, one slot per planned row. The
/// worker fills it; the board polls it each frame and never waits on it.
#[derive(Debug, Clone, Default)]
pub struct CleanupJob {
    state: std::sync::Arc<std::sync::Mutex<CleanupJobState>>,
    /// The state dir whose `tsk.json` the worker rereads right before each row's host work.
    store: Option<PathBuf>,
}

/// Identity, not content: two handles are equal when they watch the same job.
impl PartialEq for CleanupJob {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.state, &other.state)
    }
}

impl Eq for CleanupJob {}

impl CleanupJob {
    pub fn new(rows: usize) -> Self {
        let job = Self::default();
        if let Ok(mut state) = job.state.lock() {
            state.rows = vec![CleanupSlot::Queued; rows];
            state.cancelled = vec![false; rows];
            state.settled = rows == 0;
        }
        job
    }

    /// Bind each row to its task's dispatch as `tsk.json` in `state_dir` records it: the
    /// worker rereads the store right before a row's host work and skips a row whose dispatch
    /// another board or process relaunched or cleaned meanwhile.
    pub fn bound_to_store(mut self, state_dir: &Path) -> Self {
        self.store = Some(state_dir.to_path_buf());
        self
    }

    /// Withdraw row `index` before the worker reaches it: it lands as `dispatch-changed`.
    pub fn cancel(&self, index: usize) {
        if let Ok(mut state) = self.state.lock() {
            if let Some(flag) = state.cancelled.get_mut(index) {
                *flag = true;
            }
        }
    }

    /// Whether row `index` still names its task's current dispatch: not withdrawn by the
    /// board, and (when bound) still the record on disk.
    pub fn row_current(&self, index: usize, row: &CleanupPlanRow) -> bool {
        let cancelled = self
            .state
            .lock()
            .map(|state| state.cancelled.get(index).copied().unwrap_or(true))
            .unwrap_or(true);
        if cancelled {
            return false;
        }
        let Some(dir) = &self.store else {
            return true;
        };
        crate::store::TaskStore::new(dir).load().is_ok_and(|state| {
            state
                .get(row.task_id)
                .and_then(|task| task.dispatch.as_ref())
                == Some(&row.record)
        })
    }

    /// Wake the board through `waker` whenever a row moves or the job settles.
    pub fn wake_with(&self, waker: WorkerWaker) {
        if let Ok(mut state) = self.state.lock() {
            state.waker = waker;
        }
    }

    fn set(&self, index: usize, slot: CleanupSlot) {
        let waker = self.state.lock().ok().map(|mut state| {
            if let Some(row) = state.rows.get_mut(index) {
                *row = slot;
            }
            state.waker.clone()
        });
        waker.inspect(|waker| waker.wake(WorkerEvent::CleanupRow));
    }

    pub fn start(&self, index: usize) {
        self.set(index, CleanupSlot::Running);
    }

    pub fn finish(&self, index: usize, result: Result<CleanupResult, CleanupError>) {
        self.set(index, CleanupSlot::Done(result));
    }

    pub fn settle(&self) {
        let waker = self.state.lock().ok().map(|mut state| {
            state.settled = true;
            state.waker.clone()
        });
        waker.inspect(|waker| waker.wake(WorkerEvent::CleanupRow));
    }

    /// Every row's slot and whether the job settled; `None` while the worker holds the lock.
    pub fn snapshot(&self) -> Option<(Vec<CleanupSlot>, bool)> {
        self.state
            .try_lock()
            .ok()
            .map(|state| (state.rows.clone(), state.settled))
    }
}

/// Run every planned row in order; a refusal on one never stops the others.
pub fn run_cleanup_job(
    job: &CleanupJob,
    plan: &[CleanupPlanRow],
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) {
    for (index, row) in plan.iter().enumerate() {
        run_cleanup_row(job, index, row, host_kind, host);
    }
    job.settle();
}

/// One row of [`run_cleanup_job`].
pub fn run_cleanup_row(
    job: &CleanupJob,
    index: usize,
    row: &CleanupPlanRow,
    host_kind: HostKind,
    host: &mut impl DispatchHost,
) {
    job.start(index);
    // Checked right before the host work, not only when `y` planned the row: the board
    // stays interactive meanwhile, so the task may have been relaunched since.
    let result = if job.row_current(index, row) {
        clean_planned_with_host(row, host_kind, host)
    } else {
        Err(CleanupError::DispatchChanged)
    };
    job.finish(index, result);
}
