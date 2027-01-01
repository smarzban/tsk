//! Board model submodule: `runs`.

use std::rc::Rc;
use std::time::{Duration, Instant};

use uuid::Uuid;

use crate::dispatch::{ClosedWorkspace, WorkspaceCleanup};
use crate::domain::AgentHost;
use crate::ui::mouse::BoardPopup;

use super::*;

/// A launch recorded on its task whose save has not been confirmed yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingLaunch {
    pub task_id: Uuid,
    pub identifier: String,
    pub assignee: String,
    pub record: crate::domain::Dispatch,
    pub naming: Option<crate::dispatch::AgentNaming>,
    /// The human status kept instead of `started`, when it changed after `y`.
    pub kept_status: Option<String>,
    /// Holds the task until the save is confirmed. Dropped uncleared, it leaves the launch for
    /// the next dispatch to record.
    pub claim: crate::dispatch::LaunchClaim,
}

/// The cursor task's own launch (`ctrl+s`, the relaunch card, **dispatch again**), landing as a
/// one-row run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SingleDispatch {
    pub identifier: String,
    pub assignee: String,
    /// The status the start moves the task from, for its `ctrl+u`; `None` when it was started
    /// already.
    pub previous: Option<crate::domain::HumanStatus>,
}

/// Dispatches in flight: a marked set, or one cursor task. Launches run off the event loop;
/// each outcome is recorded and saved as it lands.
#[derive(Debug, Clone)]
pub struct BulkDispatchRun {
    pub batch: crate::dispatch::LaunchBatch,
    /// Every task `y` confirmed, including any a recheck refused before launching.
    pub total: usize,
    /// Board identifiers of launched tasks whose record is saved, with their assignee.
    pub launched: Vec<(String, String)>,
    /// Saved launches whose task kept a status the human set after `y`.
    pub kept_status: Vec<(String, String)>,
    /// Recorded launches waiting on a save (a failed one is in save recovery).
    pub pending: Vec<PendingLaunch>,
    /// Launched agents whose record was discarded (a cancelled save): identifier, workspace.
    pub unrecorded: Vec<(String, String)>,
    /// Board identifiers of tasks whose launch or record failed, with the reason.
    pub failed: Vec<(String, String)>,
    /// Fetch fallbacks reported by launches (cached refs used).
    pub warnings: Vec<String>,
    /// `Some` when this run is one cursor task's launch.
    pub single: Option<SingleDispatch>,
    /// Non-empty when this run launches tasks a completion released: their landing records
    /// each dispatch or puts its task back to ready, without a `ctrl+u` of their own.
    pub released: Vec<crate::dispatch::ReleasedLaunch>,
}

impl BulkDispatchRun {
    pub fn new(batch: crate::dispatch::LaunchBatch, total: usize) -> Self {
        Self {
            batch,
            total,
            launched: Vec::new(),
            kept_status: Vec::new(),
            pending: Vec::new(),
            unrecorded: Vec::new(),
            failed: Vec::new(),
            warnings: Vec::new(),
            single: None,
            released: Vec::new(),
        }
    }

    /// The launches of tasks a completion released.
    pub fn released(
        batch: crate::dispatch::LaunchBatch,
        released: Vec<crate::dispatch::ReleasedLaunch>,
    ) -> Self {
        let total = released.len();
        Self {
            released,
            ..Self::new(batch, total)
        }
    }

    /// Whether this run is a marked set's, which `y` on a card started.
    pub fn marked_set(&self) -> bool {
        self.single.is_none() && self.released.is_empty()
    }

    /// One cursor task's launch.
    pub fn single(batch: crate::dispatch::LaunchBatch, single: SingleDispatch) -> Self {
        Self {
            single: Some(single),
            ..Self::new(batch, 1)
        }
    }

    /// The single launch's line: in flight, then what happened, a failure as its bare reason.
    fn single_message(&self, single: &SingleDispatch) -> String {
        let landed = self.launched.len() + self.failed.len() + self.unrecorded.len();
        if landed == 0 {
            return format!("dispatching {} to @{}…", single.identifier, single.assignee);
        }
        let mut parts = Vec::new();
        for (identifier, assignee) in &self.launched {
            parts.push(format!("dispatched {identifier} to @{assignee}"));
        }
        for (identifier, status) in &self.kept_status {
            parts.push(format!("{identifier} kept {status} (changed meanwhile)"));
        }
        for (identifier, workspace) in &self.unrecorded {
            parts.push(format!(
                "launched but not recorded: {identifier} (agent running in {} {workspace})",
                crate::domain::AgentHost::noun_of(workspace)
            ));
        }
        parts.extend(self.failed.iter().map(|(_, reason)| reason.clone()));
        let mut warnings = self.warnings.clone();
        warnings.dedup();
        parts.extend(warnings);
        parts.join(" · ")
    }

    /// Every launch has landed and its record is saved or reported.
    pub fn settled(&self) -> bool {
        self.batch.finished() && self.pending.is_empty()
    }

    /// The status row while launches land, and the outcome once all have.
    pub fn message(&self) -> String {
        if let Some(single) = &self.single {
            return self.single_message(single);
        }
        let total = self.total;
        let settled =
            self.launched.len() + self.failed.len() + self.unrecorded.len() + self.pending.len();
        let mut parts = Vec::new();
        if settled < total {
            parts.push(format!("dispatching {}/{total}…", settled + 1));
        }
        if !self.launched.is_empty() {
            let launched = self
                .launched
                .iter()
                .map(|(identifier, assignee)| format!("{identifier} to @{assignee}"))
                .collect::<Vec<_>>()
                .join(", ");
            parts.push(format!("dispatched {launched}"));
        }
        for (identifier, status) in &self.kept_status {
            parts.push(format!("{identifier} kept {status} (changed meanwhile)"));
        }
        if !self.unrecorded.is_empty() {
            let unrecorded = self
                .unrecorded
                .iter()
                .map(|(identifier, workspace)| {
                    format!(
                        "{identifier} (agent running in {} {workspace})",
                        crate::domain::AgentHost::noun_of(workspace)
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            parts.push(format!("launched but not recorded: {unrecorded}"));
        }
        for (identifier, reason) in &self.failed {
            parts.push(format!("{identifier} failed: {reason}"));
        }
        let mut warnings = self.warnings.clone();
        warnings.dedup();
        parts.extend(warnings);
        parts.join(" · ")
    }
}

/// The refusal when no marked task can be dispatched: one shared reason, or each task's own.
pub fn nothing_to_dispatch(skipped: &[(String, String)]) -> String {
    let shared = skipped
        .first()
        .filter(|(_, first)| skipped.iter().all(|(_, reason)| reason == first));
    match shared {
        Some((_, reason)) => format!("nothing to dispatch: {reason}"),
        None => format!(
            "nothing to dispatch: {}",
            skipped
                .iter()
                .map(|(identifier, reason)| format!("{identifier} {reason}"))
                .collect::<Vec<_>>()
                .join(" · ")
        ),
    }
}

/// The running bulk dispatch slot, shared between a board and its project preview.
#[derive(Debug, Clone, Default)]
pub struct SharedBulkDispatch(std::rc::Rc<std::cell::RefCell<Option<BulkDispatchRun>>>);

/// Which `ctrl+d` a cleanup check runs for: the cursor task, a marked set (the tasks it would
/// complete), or the review box's approval of a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CleanupCheckFor {
    Cursor(Uuid),
    Marked(Vec<Uuid>),
    Approve(Uuid),
}

/// One dispatch's card inspection: its task, the inspection (or why it was refused), and the
/// background merged check started before it.
pub type Inspection = (
    Uuid,
    Result<crate::dispatch::CleanupPreview, crate::dispatch::CleanupError>,
    Option<crate::dispatch::MergeCheck>,
);

/// A `ctrl+d` whose cleanup card waits on inspections running off the event loop.
#[derive(Debug, Clone)]
pub struct CleanupCheck {
    pub what: CleanupCheckFor,
    /// The input mode and popup `ctrl+d` was pressed on: the card opens only over the same.
    pub surface: (BoardInputMode, BoardPopup),
    /// The dispatches inspected, as planned when `ctrl+d` was pressed.
    pub plans: Vec<crate::dispatch::CleanupPlanRow>,
    pub batch: crate::dispatch::InspectionBatch,
    /// Per plan, the background merged check started before its inspection.
    pub merge_checks: Vec<Option<crate::dispatch::MergeCheck>>,
    /// Targets refused before any host work.
    pub refused: Vec<Inspection>,
}

/// Inspections that landed for one `ctrl+d`.
#[derive(Debug, Clone)]
pub struct LandedInspections {
    pub what: CleanupCheckFor,
    /// The dispatches inspected: the card opens only while each is still the task's.
    pub plans: Vec<crate::dispatch::CleanupPlanRow>,
    pub inspections: Vec<Inspection>,
}

/// Deliveries to running agents in flight. `closing` deliveries are counted together on one
/// line when there are several; a reply's is its own line.
#[derive(Debug, Clone)]
pub struct ReplyRun {
    pub batch: crate::dispatch::ReplyBatch,
    pub closing: bool,
    /// The outcomes so far. The status row counts them all each time another lands.
    pub landed: Vec<crate::dispatch::ReplyOutcome>,
}

/// The deliveries in flight, shared between a board and its project preview.
#[derive(Debug, Clone, Default)]
pub struct SharedReplies(Rc<std::cell::RefCell<Vec<ReplyRun>>>);

/// The workspaces of worktrees that were gone already, closing after a done was saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceCloseRun {
    pub job: crate::dispatch::CloseJob,
    /// The status row's line, without what became of the workspaces.
    pub line: ConvergedLine,
}

/// The parts of the status row's line for a done whose worktrees were gone already.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConvergedLine {
    /// Said before the workspaces, and after.
    pub before: Vec<String>,
    pub after: Vec<String>,
    /// `workspace`, or what the agent's host calls it.
    pub noun: &'static str,
    /// A marked set's says how many were closed.
    pub counted: bool,
    /// What the done started.
    pub released: Option<String>,
}

/// The closes in flight, shared between a board and its project preview.
#[derive(Debug, Clone, Default)]
pub struct SharedWorkspaceCloses(Rc<std::cell::RefCell<Vec<WorkspaceCloseRun>>>);

/// One reviewer launch in flight off the event loop (`ctrl+w`).
#[derive(Debug, Clone)]
pub struct ReviewLaunchRun {
    pub number: u64,
    pub reviewer: String,
    pub job: crate::dispatch::ReviewLaunchJob,
}

/// The running reviewer launch slot, shared between a board and its project preview.
#[derive(Debug, Clone, Default)]
pub struct SharedReviewLaunch(Rc<std::cell::RefCell<Option<ReviewLaunchRun>>>);

/// The agent being gone to, shared between a board and its project preview.
#[derive(Debug, Clone, Default)]
pub struct SharedFocus(Rc<std::cell::RefCell<Option<(u64, crate::dispatch::FocusJob)>>>);

impl SharedBulkDispatch {
    /// A dispatch is still landing.
    pub fn running(&self) -> bool {
        self.0.borrow().is_some()
    }

    pub fn begin(&self, run: BulkDispatchRun) {
        *self.0.borrow_mut() = Some(run);
    }
}

/// Longest a quit waits for a running cleanup's git and Herdr steps before exiting anyway. A
/// row cut off here is never marked cleaned, and its dispatch converges on the next cleanup.
pub const QUIT_CLEANUP_BOUND: Duration = Duration::from_secs(30);

/// `ctrl+d` while a confirmed cleanup still runs.
pub const CLEANUP_BUSY: &str = "cleanup still running; try again when it finishes";

/// The status row while quit waits on a running cleanup.
pub const FINISHING_CLEANUP: &str = "finishing cleanup…";

/// How long a clean cleanup outcome stays on the status row.
pub const CLEANUP_SUMMARY_TTL: Duration = Duration::from_secs(4);

/// Longest status-row summary a cleanup names tasks in; past it, only counts.
const CLEANUP_SUMMARY_WIDTH: usize = 72;

/// The running cleanup, shared between a board and its project preview: dropping or rebinding
/// the preview never loses the worker's handle, its cleaned markers, or the busy and quit
/// guards.
#[derive(Debug, Clone, Default)]
pub struct SharedCleanupRun(std::rc::Rc<std::cell::RefCell<Option<CleanupRun>>>);

/// What one row of a confirmed cleanup shows on its card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CleanupRowState {
    /// Its merged check is still running: the worker starts once every check lands.
    Checking,
    Queued,
    Removing,
    /// Removed. `branch_kept` holds the short and full reason the branch stayed, if it did.
    Cleaned {
        branch_kept: Option<(String, String)>,
        /// What became of the workspace, when the worktree was already gone as the worker reached it.
        workspace: Option<ClosedWorkspace>,
        /// The cleanup's fetch warning.
        warning: Option<String>,
    },
    /// Left in place, with a short reason for the status row and a full one for the card.
    Kept {
        short: String,
        full: String,
    },
}

impl CleanupRowState {
    /// Removed, with nothing else to say but the branch.
    pub fn cleaned(branch_kept: Option<(String, String)>) -> Self {
        Self::Cleaned {
            branch_kept,
            workspace: None,
            warning: None,
        }
    }

    /// A worktree the cleanup left in place. The card leads with `kept:`, so the full reason
    /// is the bare one, never the CLI line that already carries it.
    pub fn kept(error: &crate::dispatch::CleanupError) -> Self {
        Self::Kept {
            short: error.short().into(),
            full: error.reason(),
        }
    }

    pub fn landed(&self) -> bool {
        matches!(self, Self::Cleaned { .. } | Self::Kept { .. })
    }

    /// Anything the user should not miss: a kept worktree, branch, or workspace, or a warning.
    fn exception(&self) -> bool {
        matches!(
            self,
            Self::Kept { .. }
                | Self::Cleaned {
                    branch_kept: Some(_),
                    ..
                }
                | Self::Cleaned {
                    workspace: Some((_, Some(_))),
                    ..
                }
                | Self::Cleaned {
                    warning: Some(_),
                    ..
                }
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupRunRow {
    pub task_id: Uuid,
    pub number: u64,
    /// This row's slot in the job; `None` for a row kept before any host work (dirty, or
    /// changed since the card opened).
    pub slot: Option<usize>,
    /// The dispatch the card inspected: the cleaned marker lands only while it is current.
    pub inspected: Option<crate::domain::Dispatch>,
    pub state: CleanupRowState,
}

/// A confirmed cleanup: completion is already saved, and the host work runs off the event
/// loop while the board keeps painting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupRun {
    pub job: crate::dispatch::CleanupJob,
    pub rows: Vec<CleanupRunRow>,
    /// A marked set's card: how many tasks it completed and how many worktrees were
    /// already gone. `None` for the single cursor card.
    pub bulk: Option<(usize, usize)>,
    /// A marked set's dispatched targets the card could not inspect: identifier and reason.
    pub refused: Vec<(String, String)>,
    /// The job reported every row's git and Herdr work done.
    pub settled: bool,
    /// The card rows the worker will clean, in job-slot order, with their merged checks.
    /// Completion is saved at `y`; the worker starts once every check lands or at
    /// `start_deadline`, cleaning each row with the refs its check confirmed.
    pub waiting: Vec<CleanupRow>,
    /// One plan row per job slot; refs are filled in when the worker starts.
    pub plan: Vec<crate::dispatch::CleanupPlanRow>,
    pub start_deadline: Instant,
    pub started: bool,
    /// `m`: each merged task, its PR, and what became of the remote branch.
    pub merged: Vec<MergedPr>,
    /// Tasks the card left exactly as they were, with why (gh's reason, uncommitted files,
    /// not merged under `m`).
    pub unmerged: Vec<(String, String)>,
    /// A marked set's tasks whose worktree was already gone and whose workspace was still
    /// open: what became of it once the completion saved.
    pub workspaces: Vec<(String, ClosedWorkspace)>,
    /// Those that are still being closed, by identifier.
    pub closing: Option<(Vec<String>, crate::dispatch::CloseJob)>,
}

/// What `records` ran in: a Herdr `workspace`, or a Rex `tab` or `pane`. A cleanup only touches records
/// of the host it runs in. With one agent in a pane that shares its tab, none is called a tab.
pub fn agents_noun<'a>(records: impl Iterator<Item = &'a crate::domain::Dispatch>) -> &'static str {
    let nouns = records.map(|record| AgentHost::noun_of(&record.session));
    nouns
        .reduce(|first, next| if next == "pane" { next } else { first })
        .unwrap_or("workspace")
}

/// What closing the workspace of `record`, whose worktree was gone, did, and what stayed open beside
/// it. One that was closed before leaves nothing to tell.
pub fn closed_parts(
    record: Option<&crate::domain::Dispatch>,
    (did, why): &ClosedWorkspace,
) -> Vec<String> {
    let closed = (*did == WorkspaceCleanup::Removed)
        .then(|| format!("{} closed", agents_noun(record.into_iter())));
    closed.into_iter().chain(why.clone()).collect()
}

/// One pull request a cleanup card's `m` merged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedPr {
    /// `T12`.
    pub identifier: String,
    /// `PR #7 (squash)`.
    pub pr: String,
    /// Whether the PR's branch was still on the remote after the merge; `None`: unknown.
    pub remote_left: Option<bool>,
}

impl MergedPr {
    /// What became of the remote branch, when known. tsk never deletes it.
    pub fn remote_note(&self) -> Option<&'static str> {
        match self.remote_left {
            Some(true) => Some("remote branch kept"),
            Some(false) => Some("remote branch deleted by GitHub"),
            None => None,
        }
    }
}

impl CleanupRun {
    pub fn finished(&self) -> bool {
        self.started
            && self.settled
            && self.closing.is_none()
            && self.rows.iter().all(|row| row.state.landed())
    }

    /// Note what became of the workspaces that were being closed, once it is known.
    pub fn poll_closing(&mut self) {
        let landed = self.closing.as_ref().and_then(|(_, job)| job.take());
        let Some(landed) = landed else {
            return;
        };
        let (identifiers, _) = self.closing.take().expect("they were being closed");
        self.workspaces.extend(identifiers.into_iter().zip(landed));
    }

    /// Apply landed merged checks to the rows still waiting. True when the worker may start:
    /// every check landed, or the bound passed (unconfirmed rows then keep their branch).
    pub fn poll_checks(&mut self) -> bool {
        for (slot, row) in self.waiting.iter_mut().enumerate() {
            if !row.apply_landed_check() {
                continue;
            }
            if let Some(run_row) = self
                .rows
                .iter_mut()
                .find(|run_row| run_row.slot == Some(slot))
            {
                if run_row.state == CleanupRowState::Checking {
                    run_row.state = CleanupRowState::Queued;
                }
            }
        }
        !self.waiting.iter().any(CleanupRow::checking) || Instant::now() >= self.start_deadline
    }

    /// Rows the worker handles, and how many of them have landed.
    pub fn progress(&self) -> (usize, usize) {
        let worked = self.rows.iter().filter(|row| row.slot.is_some());
        let total = worked.clone().count();
        (worked.filter(|row| row.state.landed()).count(), total)
    }

    pub fn progress_message(&self) -> String {
        if !self.started {
            return "cleanup waits for merge checks…".into();
        }
        let (landed, total) = self.progress();
        format!("cleaning {} of {total}…", (landed + 1).min(total.max(1)))
    }

    /// What this run's agents ran in, for a line about all of them.
    fn noun(&self) -> &'static str {
        let rows = self.rows.iter().filter_map(|row| row.inspected.as_ref());
        agents_noun(self.plan.iter().map(|row| &row.record).chain(rows))
    }

    /// The merge `m` made for a task, if any.
    pub fn merged_for(&self, identifier: &str) -> Option<&MergedPr> {
        self.merged
            .iter()
            .find(|merged| merged.identifier == identifier)
    }

    /// One task's outcome after `Done T7 · ` or `T7  `: what merged, what was cleaned, what
    /// stayed. `None` while its row still works.
    pub fn row_outcome(&self, row: &CleanupRunRow) -> Option<String> {
        let identifier = format!("T{}", row.number);
        let merged = self.merged_for(&identifier);
        let mut parts = Vec::new();
        if let Some(merged) = merged {
            parts.push(format!("merged {}", merged.pr));
        }
        match &row.state {
            CleanupRowState::Cleaned {
                branch_kept,
                workspace,
                warning,
            } => {
                if self.bulk.is_some() {
                    parts.push("done".into());
                }
                parts.push(if workspace.is_some() {
                    "worktree already gone".into()
                } else {
                    "cleaned".into()
                });
                parts.extend(
                    workspace
                        .iter()
                        .flat_map(|closed| closed_parts(row.inspected.as_ref(), closed)),
                );
                match branch_kept {
                    Some(_) if workspace.is_some() => parts.push("branch kept".into()),
                    Some((short, _)) => parts.push(format!("branch kept ({short})")),
                    None => {}
                }
                parts.extend(warning.clone());
            }
            CleanupRowState::Kept { full, .. } => {
                if self.bulk.is_some() {
                    parts.push("done".into());
                }
                parts.push(format!("cleanup refused: {full}"));
            }
            CleanupRowState::Checking | CleanupRowState::Queued | CleanupRowState::Removing => {
                return None
            }
        }
        if let Some(note) = merged.and_then(MergedPr::remote_note) {
            parts.push(note.into());
        }
        Some(parts.join(" · "))
    }

    /// The status-row outcome: counts, naming only the tasks that kept something. The bool
    /// is true when nothing was kept, so the line may expire on its own.
    pub fn summary(&self) -> (String, bool) {
        let (text, clean) = self.cleanup_summary();
        let clean = clean && self.unmerged.is_empty();
        if self.bulk.is_none() {
            return (text, clean);
        }
        let mut parts = Vec::new();
        if !self.merged.is_empty() {
            parts.push(format!("merged {}", self.merged.len()));
        }
        parts.push(text);
        match self
            .merged
            .iter()
            .filter(|merged| merged.remote_left == Some(true))
            .count()
        {
            0 => {}
            1 => parts.push("1 remote branch kept".into()),
            kept => parts.push(format!("{kept} remote branches kept")),
        }
        if !self.unmerged.is_empty() {
            parts.push(format!("unchanged {}", self.unmerged.len()));
        }
        (parts.join(" · "), clean)
    }

    pub(super) fn cleanup_summary(&self) -> (String, bool) {
        let clean = self.refused.is_empty()
            && !self.rows.iter().any(|row| row.state.exception())
            && self.workspaces.iter().all(|(_, (_, why))| why.is_none());
        let Some((done, missing)) = self.bulk else {
            let Some(row) = self.rows.first() else {
                return ("done".into(), true);
            };
            let text = match &row.state {
                CleanupRowState::Kept { short, .. } => {
                    format!("done T{} · kept ({short})", row.number)
                }
                _ => match self.row_outcome(row) {
                    Some(outcome) => format!("done T{} · {outcome}", row.number),
                    None => format!("done T{}", row.number),
                },
            };
            return (text, clean);
        };
        let cleaned = self
            .rows
            .iter()
            .filter(|row| matches!(row.state, CleanupRowState::Cleaned { .. }))
            .count();
        let kept = self
            .rows
            .iter()
            .filter_map(|row| match &row.state {
                CleanupRowState::Kept { short, .. } => Some(format!("T{} ({short})", row.number)),
                _ => None,
            })
            .chain(
                self.refused
                    .iter()
                    .map(|(identifier, _)| format!("{identifier} (can't inspect)")),
            )
            .collect::<Vec<_>>();
        let branches = self
            .rows
            .iter()
            .filter_map(|row| match &row.state {
                CleanupRowState::Cleaned {
                    branch_kept: Some((short, _)),
                    ..
                } => Some(format!("T{} ({short})", row.number)),
                _ => None,
            })
            .collect::<Vec<_>>();
        // Gone worktrees' workspaces: the card's missing rows, then rows the worker found gone.
        let gone = self
            .workspaces
            .iter()
            .map(|(identifier, (did, _))| (identifier.clone(), *did))
            .chain(self.rows.iter().filter_map(|row| match &row.state {
                CleanupRowState::Cleaned {
                    workspace: Some((did, _)),
                    ..
                } => Some((format!("T{}", row.number), *did)),
                _ => None,
            }))
            .collect::<Vec<_>>();
        let closed = gone
            .iter()
            .filter(|(_, did)| *did == WorkspaceCleanup::Removed)
            .count();
        let open = gone
            .iter()
            .filter(|(_, did)| *did == WorkspaceCleanup::Kept)
            .map(|(identifier, _)| identifier.as_str())
            .collect::<Vec<_>>();
        let build = |named: bool| {
            let mut parts = vec![format!("done {done}")];
            if cleaned > 0 {
                parts.push(format!("cleaned {cleaned}"));
            }
            if !kept.is_empty() {
                parts.push(if named {
                    format!("kept {}", kept.join(", "))
                } else {
                    format!("kept {}", kept.len())
                });
            }
            if !branches.is_empty() {
                parts.push(if named {
                    format!("branch kept {}", branches.join(", "))
                } else {
                    format!("branch kept {}", branches.len())
                });
            }
            if missing > 0 {
                parts.push(format!("{missing} already gone"));
            }
            if closed > 0 {
                parts.push(format!(
                    "{closed} {}{} closed",
                    self.noun(),
                    if closed == 1 { "" } else { "s" }
                ));
            }
            if !open.is_empty() {
                parts.push(if named {
                    format!("{} kept {}", self.noun(), open.join(", "))
                } else {
                    format!("{} kept {}", self.noun(), open.len())
                });
            }
            parts.join(" · ")
        };
        let named = build(true);
        let text = if named.chars().count() <= CLEANUP_SUMMARY_WIDTH {
            named
        } else {
            build(false)
        };
        (text, clean)
    }
}

impl BoardModel {
    pub fn cleanup_run(&self) -> Option<std::cell::Ref<'_, CleanupRun>> {
        std::cell::Ref::filter_map(self.cleanup_run.0.borrow(), Option::as_ref).ok()
    }

    pub fn cleanup_run_mut(&self) -> Option<std::cell::RefMut<'_, CleanupRun>> {
        std::cell::RefMut::filter_map(self.cleanup_run.0.borrow_mut(), Option::as_mut).ok()
    }

    /// Show a confirmed cleanup's progress on the card that confirmed it.
    pub fn begin_cleanup_run(&mut self, run: CleanupRun) {
        if let Some(prompt) = self.cleanup_prompt_mut() {
            prompt.scroll = 0;
        }
        self.cleanup_max_scroll.set(usize::MAX);
        *self.cleanup_run.0.borrow_mut() = Some(run);
    }

    /// A confirmed cleanup is running on this board or its project preview (one shared slot).
    pub fn cleanup_running(&self) -> bool {
        self.cleanup_run.0.borrow().is_some()
    }

    /// Drop a finished run and its card. Returns the status-row summary to post.
    pub fn finish_cleanup_run(&mut self) -> Option<(String, bool)> {
        let run = self.cleanup_run.0.borrow_mut().take()?;
        if matches!(self.ui.modal, Some(ActiveModal::Cleanup(_))) {
            self.close_popup();
        }
        if let Some(seat) = self.right_seat.as_deref_mut() {
            if matches!(seat.ui.modal, Some(ActiveModal::Cleanup(_))) {
                seat.close_popup();
            }
        }
        self.chrome.cleanup_status = None;
        Some(run.summary())
    }

    /// A cleanup outcome on the status row: a clean one expires on its own, one that kept
    /// anything stays until the next action so it is not missed.
    pub fn post_cleanup_summary(&mut self, summary: String, clean: bool) {
        // A refusal that only said the cleanup was still running is obsolete now: it must
        // neither stay up nor come back when an expiring summary restores what it covered.
        self.drop_cleanup_refusals();
        let summary = match self.released_note.take() {
            Some(note) => format!("{summary} · {note}"),
            None => summary,
        };
        if clean {
            self.set_ephemeral_message(summary, CLEANUP_SUMMARY_TTL);
        } else {
            self.set_message(summary);
        }
    }

    /// No cleanup runs: a "still running" refusal on this board or its preview is obsolete.
    /// The preview cannot reach the outer board, so the outer loop clears both.
    pub fn drop_cleanup_refusals(&mut self) {
        self.drop_cleanup_refusal();
        if let Some(seat) = self.right_seat.as_deref_mut() {
            seat.drop_cleanup_refusal();
        }
    }

    pub(super) fn drop_cleanup_refusal(&mut self) {
        if self.chrome.message.as_deref() == Some(CLEANUP_BUSY) {
            self.chrome.message = None;
            self.chrome.expires_at = None;
            self.chrome.restore = None;
        }
        if self.chrome.restore.as_deref() == Some(CLEANUP_BUSY) {
            self.chrome.restore = None;
        }
    }

    /// Point the hidden-cleanup status slot at `status` (`None` clears it).
    pub fn set_cleanup_status(&mut self, status: Option<String>) {
        self.chrome.cleanup_status = status;
    }

    /// Rows a cleanup card's `m` is still merging, on this board and its project preview.
    pub(super) fn merging_rows(&self) -> usize {
        let own = self
            .cleanup_prompt()
            .and_then(|prompt| prompt.merging.as_ref())
            .map_or(0, |(_, ids)| ids.len());
        own + self
            .right_seat
            .as_deref()
            .map_or(0, BoardModel::merging_rows)
    }

    /// A cleanup card's `m` is merging here or in the project preview: quit waits for it.
    pub fn merge_running(&self) -> bool {
        self.merging_rows() > 0
    }

    /// Quit with a cleanup still running, or a card's `m` still merging: hide the card and
    /// wait, visibly and bounded, for its git and Herdr steps to land. A merging card stays
    /// (its merges land on it), and the bound grows by the gh bound of each merging row, so
    /// the merge lands, done saves, and its cleanup runs before the board exits.
    pub fn begin_quit_after_cleanup(&mut self) {
        if self.quit_after_cleanup.is_none() {
            let merges = crate::dispatch::pr::MERGE_ROW_BOUND
                * u32::try_from(self.merging_rows()).unwrap_or(u32::MAX);
            self.quit_after_cleanup = Some(Instant::now() + QUIT_CLEANUP_BOUND + merges);
        }
        let merging =
            |board: &BoardModel| board.cleanup_prompt().is_some_and(CleanupPrompt::merging);
        if matches!(self.ui.modal, Some(ActiveModal::Cleanup(_))) && !merging(self) {
            self.close_popup();
        }
        if let Some(seat) = self.right_seat.as_deref_mut() {
            if matches!(seat.ui.modal, Some(ActiveModal::Cleanup(_))) && !merging(seat) {
                seat.close_popup();
                seat.clear_message();
            }
        }
        self.clear_message();
        self.chrome.cleanup_status = Some(FINISHING_CLEANUP.into());
    }

    pub fn quitting_after_cleanup(&self) -> bool {
        self.quit_after_cleanup.is_some()
    }

    /// A quit that waited on cleanup may exit: the merges landed and the run finished, or its
    /// bound passed. A launch or a reply the done started on the way never gets cut short by
    /// that bound: an agent would lose its record, a reply its send.
    pub fn quit_after_cleanup_due(&self) -> bool {
        self.quit_after_cleanup.is_some_and(|deadline| {
            ((!self.cleanup_running() && !self.merge_running()) || Instant::now() >= deadline)
                && !self.bulk_dispatch_running()
                && !self.replies_running()
                && !self.workspace_closes_running()
                && !self.review_launch_running()
        })
    }

    /// Hand the running batch to the board and its project preview (one shared slot).
    pub fn begin_bulk_dispatch(&mut self, run: BulkDispatchRun) {
        *self.bulk_dispatch.0.borrow_mut() = Some(run);
    }

    /// Take the running batch out to land outcomes; put it back unless it has settled.
    pub fn take_bulk_dispatch(&mut self) -> Option<BulkDispatchRun> {
        self.bulk_dispatch.0.borrow_mut().take()
    }

    /// A bulk dispatch started on this board or its project preview is still landing.
    pub fn bulk_dispatch_running(&self) -> bool {
        self.bulk_dispatch.0.borrow().is_some()
    }

    /// The dispatch still landing is a marked set's.
    pub fn marked_set_dispatch_running(&self) -> bool {
        self.bulk_dispatch
            .0
            .borrow()
            .as_ref()
            .is_some_and(BulkDispatchRun::marked_set)
    }

    /// Wait on a `ctrl+d`'s inspections; the background step opens its card once they land.
    pub fn begin_cleanup_check(&mut self, check: CleanupCheck) {
        self.cleanup_check = Some(check);
    }

    /// A `ctrl+d` waits on its inspections.
    pub fn cleanup_check_pending(&self) -> bool {
        self.cleanup_check.is_some()
    }

    /// Drop the waiting `ctrl+d`: its inspections, when they land, open nothing.
    pub fn cancel_cleanup_check(&mut self) -> bool {
        self.cleanup_check.take().is_some()
    }

    /// The waiting `ctrl+d` once all its inspections landed.
    pub fn take_landed_cleanup_check(&mut self) -> Option<CleanupCheck> {
        if self
            .cleanup_check
            .as_ref()
            .is_some_and(|check| check.batch.results().is_some())
        {
            return self.cleanup_check.take();
        }
        None
    }

    /// Hand landed inspections to the `ctrl+d` they ran for.
    pub fn set_landed_inspections(&mut self, landed: Option<LandedInspections>) {
        self.landed_inspections = landed;
    }

    /// The landed inspections, when they ran for `what`.
    pub fn take_landed_inspections(&mut self, what: &CleanupCheckFor) -> Option<LandedInspections> {
        if self
            .landed_inspections
            .as_ref()
            .is_some_and(|landed| &landed.what == what)
        {
            return self.landed_inspections.take();
        }
        None
    }

    /// A `ctrl+d` for `what` already waits on its inspections.
    pub fn cleanup_check_pending_for(&self, what: &CleanupCheckFor) -> bool {
        self.cleanup_check
            .as_ref()
            .is_some_and(|check| &check.what == what)
    }

    /// Track deliveries sent off the event loop until they land; quit waits for them.
    pub fn begin_replies(&mut self, run: ReplyRun) {
        self.replies.0.borrow_mut().push(run);
    }

    /// A reply or closing message is still being sent.
    pub fn replies_running(&self) -> bool {
        !self.replies.0.borrow().is_empty()
    }

    /// Track workspaces being closed off the event loop until they are; quit waits for them.
    pub fn begin_workspace_closes(&mut self, run: WorkspaceCloseRun) {
        self.workspace_closes.0.borrow_mut().push(run);
    }

    /// A workspace of a worktree that was gone is still being closed.
    pub fn workspace_closes_running(&self) -> bool {
        !self.workspace_closes.0.borrow().is_empty()
    }

    /// The closes that landed since the last call, with the line that each belongs to.
    pub fn take_landed_closes(
        &mut self,
    ) -> Vec<(ConvergedLine, Vec<crate::dispatch::ClosedWorkspace>)> {
        let mut landed = Vec::new();
        self.workspace_closes.0.borrow_mut().retain_mut(|run| {
            let Some(closed) = run.job.take() else {
                return true;
            };
            landed.push((std::mem::take(&mut run.line), closed));
            false
        });
        landed
    }

    /// Track a focus of task `number`'s agent on its way off the event loop. Quit does not wait for
    /// it: nothing is recorded.
    pub fn begin_focus(&mut self, number: u64, job: crate::dispatch::FocusJob) {
        *self.focus.0.borrow_mut() = Some((number, job));
    }

    /// An agent asked for on this board or its project preview has yet to come to the front.
    pub fn focus_running(&self) -> bool {
        self.focus.0.borrow().is_some()
    }

    /// Take what came of the focus, once it landed.
    pub fn take_focus(
        &mut self,
    ) -> Option<(
        u64,
        Result<crate::dispatch::PaneFocus, crate::dispatch::FocusError>,
    )> {
        let mut slot = self.focus.0.borrow_mut();
        let result = slot.as_ref()?.1.take()?;
        let (number, _) = slot.take()?;
        Some((number, result))
    }

    /// Track a reviewer launch running off the event loop until it settles; quit waits for it.
    pub fn begin_review_launch(&mut self, run: ReviewLaunchRun) {
        *self.review_launch.0.borrow_mut() = Some(run);
    }

    /// A reviewer launch started on this board or its project preview is still running.
    pub fn review_launch_running(&self) -> bool {
        self.review_launch.0.borrow().is_some()
    }

    /// Take the finished reviewer launch result, if it has settled.
    pub fn take_review_launch(
        &mut self,
    ) -> Option<(
        u64,
        Result<crate::dispatch::ReviewLaunch, crate::dispatch::ReviewLaunchError>,
    )> {
        let mut slot = self.review_launch.0.borrow_mut();
        let result = slot.as_ref()?.job.take()?;
        let run = slot.take()?;
        Some((run.number, result))
    }

    /// Every outcome so far of the deliveries where one landed since the last call, each with
    /// whether they were closing ones.
    pub fn take_landed_replies(&mut self) -> Vec<(Vec<crate::dispatch::ReplyOutcome>, bool)> {
        let mut landed = Vec::new();
        self.replies.0.borrow_mut().retain_mut(|run| {
            let (outcomes, finished) = run.batch.take_landed();
            if !outcomes.is_empty() {
                run.landed.extend(outcomes);
                landed.push((run.landed.clone(), run.closing));
            }
            !finished
        });
        landed
    }

    /// The running dispatch slot this board shares with its project preview, for a save that
    /// starts launches while the board itself is borrowed.
    pub fn bulk_dispatch_slot(&self) -> SharedBulkDispatch {
        self.bulk_dispatch.clone()
    }

    /// Apply a landed git check to the open bulk dispatch card (this board's or its project
    /// preview's): tasks outside a git repository move to the skipped rows. A card left with
    /// nothing to launch closes with the refusal, keeping the marks. True when anything changed.
    pub fn poll_dispatch_checks(&mut self) -> bool {
        let changed = self.poll_dispatch_checks_inner();
        if changed {
            self.request_repaint();
        }
        changed
    }

    pub(super) fn poll_dispatch_checks_inner(&mut self) -> bool {
        let nested = self
            .right_seat
            .as_deref_mut()
            .is_some_and(BoardModel::poll_dispatch_checks);
        let Some(ActiveModal::Dispatch(prompt)) = self.ui.modal.as_mut() else {
            return nested;
        };
        let Some(results) = prompt.git_checks.as_ref().and_then(|checks| checks.take()) else {
            return nested;
        };
        prompt.git_checks = None;
        let (launch, outside): (Vec<_>, Vec<_>) = std::mem::take(&mut prompt.launch)
            .into_iter()
            .partition(|eligible| {
                // The machine it runs on checks its own disk, as it launches.
                eligible.env().is_some()
                    || results.get(eligible.project()).copied().unwrap_or(false)
            });
        prompt.launch = launch;
        for eligible in outside {
            prompt.skipped.push((
                format!("T{}", eligible.number),
                "not a project in a git repo".into(),
            ));
        }
        prompt.skipped.sort_by_key(|(identifier, _)| {
            identifier
                .strip_prefix('T')
                .and_then(|number| number.parse::<u64>().ok())
        });
        // With nothing left to launch, the card stays only for what `y` still starts.
        if prompt.launch.is_empty() && prompt.start_only.is_empty() {
            let message = nothing_to_dispatch(&prompt.skipped);
            self.close_popup();
            self.set_message(message);
        }
        true
    }

    /// Apply a finished background merged check to the open cleanup card (this board's or its
    /// project preview's). A check whose card was closed is dropped with it, so a late result
    /// never reaches another prompt.
    pub fn poll_cleanup_check(&mut self) -> bool {
        let changed = self.poll_cleanup_check_inner();
        if changed {
            self.request_repaint();
        }
        changed
    }

    pub(super) fn poll_cleanup_check_inner(&mut self) -> bool {
        let nested = self
            .right_seat
            .as_deref_mut()
            .is_some_and(BoardModel::poll_cleanup_check);
        let Some(prompt) = self.cleanup_prompt_mut() else {
            return nested;
        };
        let mut landed = false;
        for row in &mut prompt.rows {
            landed |= row.apply_landed_check();
            landed |= row.poll_pr();
        }
        landed || nested
    }
}
